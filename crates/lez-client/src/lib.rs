//! LEZ client for the vesting CLI, over the LEZ wallet stack at v0.4.1 (in-memory wallet: keys
//! are imported from the caller, never persisted). Reads account state and block time, sends
//! signed public transactions (simulated first, so a reverting action is refused with the
//! program's exit code before it pays a fee), deploys a guest through the program loader, and
//! returns what the sequencer reports for an included transaction (receipt: success + fee).
use std::path::PathBuf;

use anyhow::{anyhow, Result};
pub use common::block::TransactionReceipt;
use key_protocol::key_management::secret_holders::SecretSpendingKey;
use key_protocol::key_management::KeyChain;
use lee::privacy_preserving_transaction::circuit::ProgramCatalog;
use lee::signature::public_account_id;
use lee::signature::PublicAccountSecret;
use lee::{AccountId, Actor};
use lee_core::program::PdaSeed;
use lee_core::signing_key::SigningKeyState;
use program_loader_core::MAX_SEGMENT_DATA_LEN;
use sequencer_service_rpc::RpcClient as _;
use wallet::account::AccountIdWithPrivacy;
use wallet::program_facades::program_loader::ProgramLoader;
pub use wallet::DryRunReport;
use wallet::{
    AccountIdentity, AccountMention, AsyncDelivery, ExecutionFailureKind, FeeParams, WalletCore,
};

pub type Wallet = WalletCore<sequencer_service_rpc::SequencerClient>;

/// An included transaction and what the sequencer reports about it.
#[derive(Debug, Clone)]
pub struct TxOut {
    pub hash: String,
    pub block: u64,
    /// Timestamp (ms) of the including block.
    pub block_ts: u64,
    /// `getTransactionReceipt`; `None` if the sequencer has none for it.
    pub receipt: Option<TransactionReceipt>,
}

impl TxOut {
    pub fn ok(&self) -> bool {
        self.receipt.is_some_and(|r| r.success)
    }

    /// One line: hash, block and the sequencer's receipt (charged gas and fee), as reported.
    pub fn line(&self) -> String {
        let r = match self.receipt {
            Some(r) => format!(
                "success={} gas_exec={} gas_stor={} fee_base={} tip={} refund={}",
                r.success, r.fee.gas_exec, r.fee.gas_stor, r.fee.fee_base, r.fee.tip, r.fee.refund
            ),
            None => "no receipt reported".into(),
        };
        format!(
            "tx {} block {} (ts {}) {r}",
            self.hash, self.block, self.block_ts
        )
    }
}

/// A private account the wallet holds: its id (never on chain in clear) and public key material.
pub struct HeldPrivate {
    pub id: AccountId,
    pub npk: lee_core::NullifierPublicKey,
    pub vpk: lee_core::encryption::ViewingPublicKey,
}

/// Outcome of [`Lez::send_private`].
#[derive(Debug)]
pub enum PrivateSent {
    Tx {
        tx: TxOut,
        /// Wall time of proving (locally) and sending, up to the sequencer's tx hash.
        prove_and_send: std::time::Duration,
    },
    DryRun(Box<DryRunReport>),
}

/// How a send failed.
#[derive(Debug)]
pub enum SendError {
    /// The simulation reverted: the guest exited with `code` (when the reason names one).
    Reverted {
        code: Option<u32>,
        reason: String,
    },
    Other(anyhow::Error),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Reverted { reason, .. } => write!(f, "reverts: {reason}"),
            SendError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for SendError {}

impl From<anyhow::Error> for SendError {
    fn from(e: anyhow::Error) -> Self {
        SendError::Other(e)
    }
}

/// The guest exit code in a LEE revert reason ("Program exited with non-zero code N after ...").
pub fn exit_code(reason: &str) -> Option<u32> {
    let rest = &reason[reason.find("non-zero code ")? + "non-zero code ".len()..];
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn ef(e: impl std::fmt::Debug) -> anyhow::Error {
    anyhow!("{e:?}")
}

/// Base58 account id, with or without the wallet's `Public/` prefix.
pub fn account_id(s: &str) -> Result<AccountId> {
    s.trim_start_matches("Public/")
        .parse()
        .map_err(|e| anyhow!("account id {s}: {e:?}"))
}

/// A sequencer on this machine (fast blocks) rather than a remote one.
pub fn is_local(url: &str) -> bool {
    url.contains("127.0.0.1") || url.contains("localhost")
}

pub fn key_account(k: &PublicAccountSecret) -> AccountId {
    public_account_id(k)
}

/// One public actor of a transaction, as the wallet must mention it.
pub enum Mention {
    /// An account whose key the wallet holds (signs).
    Signer(Actor),
    /// An actor on a PDA (of `program`, from `seed`) the transaction creates: admission evidence.
    NewPda {
        actor: Actor,
        program: AccountId,
        seed: [u8; 32],
    },
    /// A public account known by its public key (not held): admission evidence, so a fresh
    /// account can receive.
    Foreign { actor: Actor, key: SigningKeyState },
    /// The native balance of a private account the wallet holds, witnessed by the transaction
    /// and reachable at its alias 'opening' (a credit to the alias is applied inside the proof).
    PrivateOwned { id: AccountId, opening: [u8; 32] },
    /// Any other account (not signing).
    Other(Actor),
}

impl Mention {
    fn wallet(self) -> AccountMention {
        match self {
            Mention::Signer(a) => AccountIdentity::Public(a.account_id)
                .select_program_actor_state(a.program_account_id),
            Mention::NewPda {
                actor,
                program,
                seed,
            } => AccountIdentity::PublicPda {
                program,
                seed: PdaSeed::new(seed),
            }
            .select_program_actor_state(actor.program_account_id),
            Mention::Foreign { actor, key } => AccountIdentity::public_foreign(key)
                .expect("a schnorr initial key has an account id")
                .select_program_actor_state(actor.program_account_id),
            Mention::PrivateOwned { id, opening } => {
                let mut m = AccountIdentity::PrivateOwned(id).balance();
                m.address_openings.insert(opening);
                m
            }
            Mention::Other(a) => AccountIdentity::PublicNoSign(a.account_id)
                .select_program_actor_state(a.program_account_id),
        }
    }
}

pub struct Lez {
    pub w: Wallet,
    dir: PathBuf,
    /// VEST_SYNC_FROM=tip: the first private-state sync starts at the chain tip, not block 1.
    sync_from_tip: bool,
}

impl Drop for Lez {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Lez {
    /// In-memory wallet on `url` holding `keys`. Its config (no secrets) lives in a temp
    /// dir removed on drop; the storage is never written.
    pub fn open(url: &str, keys: &[PublicAccountSecret]) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "vest-wallet-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        std::fs::create_dir_all(&dir)?;
        // the wallet otherwise prints every included tx in full
        std::env::set_var(wallet::SUPPRESS_VERBOSE_PRINTS, "1");
        // inclusion poll: local sequencer every 1 s up to 180 s; remote (blocks ~60 s apart, gaps
        // of 6-13 min) every 10 s up to 150 blocks, ~25 min, and few retries to spare the RPC
        let (every, blocks, retries) = if is_local(url) {
            ("1s", 180, 10)
        } else {
            ("10s", 150, 2)
        };
        let cfg = serde_json::json!({
            "sequencer": { "sequencer_addr": url },
            "seq_poll_timeout": every,
            "seq_tx_poll_max_blocks": blocks,
            "seq_poll_max_retries": retries,
            "seq_block_poll_max_amount": 100
        });
        std::fs::write(dir.join("wallet_config.json"), cfg.to_string())?;
        let (mut w, _) = WalletCore::new_init_storage(
            dir.join("wallet_config.json"),
            dir.join("storage.json"),
            None,
            "",
        )
        .map_err(ef)?;
        for k in keys {
            w.storage_mut()
                .key_chain_mut()
                .add_imported_public_account(k.clone());
        }
        let sync_from_tip = std::env::var("VEST_SYNC_FROM").is_ok_and(|v| v == "tip");
        Ok(Self {
            w,
            dir,
            sync_from_tip,
        })
    }

    pub async fn healthy(&self) -> bool {
        self.w.client_owned().check_health().await.is_ok()
    }

    /// Latest block id and its timestamp (ms).
    pub async fn head(&self) -> Result<(u64, u64)> {
        let id = self.w.get_last_block_id().await.map_err(ef)?;
        Ok((id, self.block_ts(id).await?))
    }

    pub async fn block_ts(&self, id: u64) -> Result<u64> {
        Ok(self
            .w
            .get_block(id)
            .await
            .map_err(ef)?
            .ok_or_else(|| anyhow!("no block {id}"))?
            .header
            .timestamp)
    }

    /// The state `a.program_account_id` keeps in account `a.account_id` (empty if none).
    pub async fn state(&self, a: Actor) -> Result<Vec<u8>> {
        Ok(self
            .w
            .get_account_view(a)
            .await
            .map_err(ef)?
            .map(|acc| acc.data.actor_state(a.program_account_id).to_vec())
            .unwrap_or_default())
    }

    /// Native balance.
    pub async fn balance(&self, id: AccountId) -> Result<u128> {
        self.w
            .client_owned()
            .get_account_balance(id)
            .await
            .map_err(ef)
    }

    /// Signed public tx: root message `msg` (borsh) to `actors[0]`, over `actors`. `payer` (a
    /// held key) pays the fee and co-signs; `None`: the signer pays. Simulated first: a reverting
    /// action is refused (`SendError::Reverted`) unless `allow_revert`. Waits for inclusion.
    pub async fn send(
        &mut self,
        actors: Vec<Mention>,
        msg: Vec<u8>,
        payer: Option<AccountId>,
        allow_revert: bool,
    ) -> Result<TxOut, SendError> {
        self.w.set_allow_revert(allow_revert);
        let mentions = actors.into_iter().map(Mention::wallet).collect();
        let r = self.w.send_pub_tx_paid_by(mentions, 0, msg, payer).await;
        self.w.set_allow_revert(false);
        let hash = match r {
            Ok(h) => h,
            Err(ExecutionFailureKind::SimulatedRevert(reason)) => {
                return Err(SendError::Reverted {
                    code: exit_code(&reason),
                    reason,
                })
            }
            Err(e) => return Err(SendError::Other(anyhow!("{e:#}"))),
        };
        Ok(self.included(hash).await?)
    }

    /// Simulates a public tx (nothing is sent): measured cycles, the fee at the current base fees,
    /// the reserve admission holds from the payer, and why it would revert, as the wallet reports.
    pub async fn dry_run(
        &mut self,
        actors: Vec<Mention>,
        msg: Vec<u8>,
        payer: Option<AccountId>,
    ) -> Result<Box<DryRunReport>, SendError> {
        self.w.set_dry_run(true);
        let mentions = actors.into_iter().map(Mention::wallet).collect();
        let r = self.w.send_pub_tx_paid_by(mentions, 0, msg, payer).await;
        self.w.set_dry_run(false);
        match r {
            Err(ExecutionFailureKind::DryRun(report)) => Ok(report),
            Err(ExecutionFailureKind::SimulatedRevert(reason)) => Err(SendError::Reverted {
                code: exit_code(&reason),
                reason,
            }),
            Err(e) => Err(SendError::Other(anyhow!("{e:#}"))),
            Ok(h) => Err(SendError::Other(anyhow!("dry run sent tx {h}"))),
        }
    }

    /// Imports (in memory) the regular private account of secret spending key `ssk`, as the LEZ
    /// wallet derives it. Its id must never go on chain in clear.
    pub fn import_private(&mut self, ssk: [u8; 32]) -> HeldPrivate {
        let secret_spending_key = SecretSpendingKey(ssk);
        let private_key_holder = secret_spending_key.produce_private_key_holder(None);
        let kc = KeyChain {
            nullifier_public_key: private_key_holder.generate_nullifier_public_key(),
            viewing_public_key: private_key_holder.generate_viewing_public_key(),
            secret_spending_key,
            private_key_holder,
        };
        let held = HeldPrivate {
            id: AccountId::for_regular_private_account(
                &kc.nullifier_public_key,
                &kc.viewing_public_key,
            ),
            npk: kc.nullifier_public_key,
            vpk: kc.viewing_public_key.clone(),
        };
        self.w
            .storage_mut()
            .key_chain_mut()
            .add_imported_private_account(kc, None, lee_core::account::Account::default());
        held
    }

    /// What the chain says about `address` for the private-target check: (has a recovery
    /// binding, a public account lives there).
    pub async fn target_status(&self, address: AccountId) -> Result<(bool, bool)> {
        let c = self.w.client_owned();
        let bound = c.get_recovery_binding(address).await.map_err(ef)?.is_some();
        let public = c
            .get_account(address)
            .await
            .map_err(ef)?
            .is_some_and(|a| a != lee_core::account::Account::default());
        Ok((bound, public))
    }

    /// Receives every pending native credit of the held private account `id` (found by opening
    /// recovery bindings with its viewing key), one privacy-preserving tx each with no public part;
    /// the fee is paid inside the proof out of the credit. Returns (tx, amount, prove+send time).
    pub async fn receive(
        &mut self,
        id: AccountId,
    ) -> Result<Vec<(TxOut, u128, std::time::Duration)>> {
        // before the first tx: with VEST_SYNC_FROM=tip the first sync sets the start height
        self.sync().await?;
        let pending = self.w.owned_pending_messages().await.map_err(ef)?;
        let mut out = vec![];
        for p in pending {
            if p.body.to.program_account_id != lee_core::native_token::NATIVE_TOKEN_PROGRAM_ID {
                continue;
            }
            let Ok(lee_core::native_token::Message::Credit(amount)) =
                borsh::from_slice(&p.body.message)
            else {
                continue;
            };
            let me = AccountIdentity::PrivateOwned(id).balance();
            let t = std::time::Instant::now();
            let (hash, _) = self
                .w
                .receive_pending_message_with(
                    p,
                    vec![me],
                    &ProgramCatalog::default(),
                    None,
                    AsyncDelivery::default(),
                )
                .await
                .map_err(|e| anyhow!("receive: {e:#}"))?;
            let took = t.elapsed();
            let tx = self.included(hash).await?;
            self.sync().await?;
            out.push((tx, amount, took));
        }
        Ok(out)
    }

    /// Native balance of a held private account, as the wallet's local state has it (after
    /// `sync`): the account the last commitment it found opens to.
    pub fn private_balance(&self, id: AccountId) -> Option<u128> {
        self.w
            .get_account_private(id)
            .and_then(|a| a.data.native_balance().ok())
    }

    /// Whether the wallet's local state of `id` has a commitment.
    pub fn private_committed(&self, id: AccountId) -> bool {
        self.w.get_private_account_commitment(id).is_some()
    }

    /// Scans new blocks for the held private accounts' notes.
    /// With VEST_SYNC_FROM=tip the first sync skips the history: only for private accounts first
    /// used after the tip (the wallet API offers no other start height).
    pub async fn sync(&mut self) -> Result<u64> {
        if std::mem::take(&mut self.sync_from_tip) {
            self.w.start_at_chain_tip().await.map_err(ef)?;
        }
        self.w.sync_to_latest_block().await.map_err(ef)
    }

    /// Privacy-preserving tx with a public root (`actors[0]`, signed) proven locally
    /// (RISC0_DEV_MODE decides real or dev proofs); the fee is declared by the public signer
    /// `payer`. With `dry_run` nothing is proven or sent and the wallet's report comes back.
    /// Returns the included tx and the time spent proving and sending.
    pub async fn send_private(
        &mut self,
        actors: Vec<Mention>,
        msg: Vec<u8>,
        programs: &ProgramCatalog,
        payer: AccountId,
        recoveries: Vec<lee::RecipientEncryption>,
        dry_run: bool,
    ) -> Result<PrivateSent, SendError> {
        self.sync().await?;
        self.w.set_fee_params(FeeParams {
            payer: Some(AccountIdWithPrivacy::Public(payer)),
            ..FeeParams::default()
        });
        self.w.set_dry_run(dry_run);
        let mentions = actors.into_iter().map(Mention::wallet).collect();
        let t = std::time::Instant::now();
        let r = self
            .w
            .send_tx(
                mentions,
                0,
                msg,
                programs,
                None,
                AsyncDelivery {
                    recoveries,
                    ..AsyncDelivery::default()
                },
            )
            .await;
        let prove_and_send = t.elapsed();
        self.w.set_dry_run(false);
        self.w.set_fee_params(FeeParams::default());
        let hash = match r {
            Ok((h, _)) => h,
            Err(ExecutionFailureKind::DryRun(report)) => return Ok(PrivateSent::DryRun(report)),
            Err(ExecutionFailureKind::SimulatedRevert(reason)) => {
                return Err(SendError::Reverted {
                    code: exit_code(&reason),
                    reason,
                })
            }
            Err(e) => return Err(SendError::Other(anyhow!("{e:#}"))),
        };
        let tx = self.included(hash).await?;
        self.sync().await?;
        Ok(PrivateSent::Tx { tx, prove_and_send })
    }

    async fn included(&self, hash: common::HashType) -> Result<TxOut> {
        let (_, block) = self.w.poll_transaction(hash).await.map_err(ef)?;
        let receipt = self
            .w
            .client_owned()
            .get_transaction_receipt(hash)
            .await
            .map_err(ef)?;
        Ok(TxOut {
            hash: hash.to_string(),
            block,
            block_ts: self.block_ts(block).await?,
            receipt,
        })
    }

    /// Immutable deploy of `elf` through the program loader, the fee paid by `payer` (a held
    /// key). The header and segment accounts get fresh in-memory keys. Returns the program id.
    pub async fn deploy(&mut self, elf: &[u8], payer: AccountId) -> Result<AccountId> {
        let user_elf = risc0_binfmt::ProgramBinary::decode(elf)
            .map_err(ef)?
            .user_elf;
        let header = self.w.create_new_account_public(None).0;
        let segs: Vec<AccountId> =
            std::iter::repeat_with(|| self.w.create_new_account_public(None).0)
                .take(user_elf.len().div_ceil(MAX_SEGMENT_DATA_LEN))
                .collect();
        ProgramLoader(&self.w)
            .deploy(header, &segs, elf.to_vec(), true, Some(payer))
            .await
            .map_err(ef)?;
        Ok(header)
    }

    /// A fresh public key held in memory only (e.g. a new account that must sign once).
    pub fn new_key(&mut self) -> AccountId {
        self.w.create_new_account_public(None).0
    }

    /// Whether a program is deployed at `header`.
    pub async fn deployed(&self, header: AccountId) -> Result<bool> {
        Ok(ProgramLoader(&self.w)
            .program(header)
            .await
            .map_err(ef)?
            .is_some())
    }
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_from_revert_reason() {
        assert_eq!(
            exit_code("Execution failed: Program exited with non-zero code 5 after 12345 cycles"),
            Some(5)
        );
        assert_eq!(
            exit_code("Program exited with non-zero code 11 after 1 cycles"),
            Some(11)
        );
        assert_eq!(exit_code("out of gas"), None);
    }
}
