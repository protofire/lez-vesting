//! `vest`: the vesting program over a live LEZ sequencer (LEZ v0.4.1), and the local end-to-end run.
//!
//! vest deploy
//! vest create --beneficiary A --total N (--start T --end T [--cliff T] | --milestones a,b,..)
//!             [--non-cancelable] [--transferable] [--cancel-authority A] [--milestone-authority A] [--salt S]
//! vest claim --schedule S (--to A | --to-pk HEX) [--now MS] [--dry-run]
//! vest claim --schedule S --private-to NPK VPK [--now MS] [--dry-run]
//!     --private-to: pays a fresh alias of a private account known by its key material (hex, from
//!     'vest private-address') with a recovery binding; its owner takes it with 'vest receive'.
//! vest receive              owner (VEST_PRIVATE_KEY): receive every pending credit privately
//! vest private-address      owner (VEST_PRIVATE_KEY): print npk/vpk to hand to a payer
//! vest claim --schedule S --private-own [--now MS] [--dry-run]
//!     --private-own: one privacy-preserving tx into the beneficiary's own private account (its
//!     secret spending key in VEST_PRIVATE_KEY, hex); the beneficiary signs and pays the fee.
//!     --dry-run: claimable now, the fee estimate from the wallet's simulation, and whether the
//!     fee payer's balance covers the reserve; nothing is sent.   (--to-pk: a recipient not yet on chain)
//! vest cancel --schedule S [--not-after MS]
//! vest make-irrevocable --schedule S
//! vest signal --schedule S --index I
//! vest transfer-beneficiary --schedule S --to A
//! vest show --schedule S                    (asset, escrow balance in the asset)
//! vest create ... [--token-program P --token-definition D]   token escrow; native otherwise
//! vest token deploy | new --name N --supply S | init-holding --definition D
//!            | balance --definition D [--account A]      (--token-program or VEST_TOKEN_PROGRAM)
//! vest image-id            ImageID of the vesting guest this binary deploys
//! vest whoami               VEST_KEY's account id and initial key (hex, for --to-pk / auth-transfer)
//! vest e2e --local
//!
//! Env: VEST_SEQUENCER (default http://127.0.0.1:3040), VEST_PROGRAM (or --program), VEST_KEY (hex
//! secret key of the signer), VEST_PAYER_KEY (hex, optional: pays the fee and co-signs; default the
//! signer). Keys are read from the environment only, never printed or written.
//! Times are LEZ timestamps in ms, or +<n>s|m|h|d from the latest block's timestamp. 'now' defaults
//! to the latest block's timestamp, 'not_after' to that plus 5 min on a remote sequencer, 2 min on
//! a local one (the refund is what is unvested at 'not_after'; a remote block may be late, then
//! the cancel lapses: retry or pass a later --not-after). VEST_SYNC_FROM=tip: private syncs start at the chain
//! tip instead of block 1 (only for private accounts first used after it).

mod e2e;

use anyhow::{anyhow, bail, Context, Result};
use lee::privacy_preserving_transaction::circuit::ProgramCatalog;
use lee::program::Program;
use lee::signature::PublicAccountSecret;
use lee::{AccountId, Actor};
use lee_core::signing_key::SigningKeyState;
use lez_client::{DryRunReport, HeldPrivate, Lez, Mention, PrivateSent, SendError, TxOut};
use token_core::{Message as TokenMsg, TokenHolding, TokenState};
use vesting::Asset;
use vesting::{host, schedule_id, Curve, Error, Params, Schedule};
use vesting_sdk::{check_private_target, PrivateRecipient};

/// Why an operation did not go through.
#[derive(Debug)]
pub enum Failure {
    /// The program refuses it (the simulation exited with this code).
    Program(Error),
    Other(anyhow::Error),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Program(e) => write!(f, "vesting error {} ({e:?}): {e}", *e as u8),
            Failure::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Failure::Other(e)
    }
}

pub struct Vest {
    pub lez: Lez,
    pub program: AccountId,
    /// Fee payer (a held key) for every tx; 'None': each signer pays its own.
    pub payer: Option<AccountId>,
    /// Public keys of recipients that may not exist on chain yet (admission evidence).
    pub recipients: Vec<SigningKeyState>,
}

impl Vest {
    pub async fn schedule(&self, id: AccountId) -> Result<Option<Schedule>> {
        let b = self.lez.state(Actor::new(id, self.program)).await?;
        if b.is_empty() {
            return Ok(None);
        }
        Ok(Some(borsh::from_slice(&b).context("schedule state")?))
    }

    /// Escrow of schedule 'id' in its asset: the native balance, or the holding under the token
    /// program.
    pub async fn escrow(&self, id: AccountId, asset: Asset) -> Result<u128> {
        match asset {
            Asset::Native => self.lez.balance(id).await,
            Asset::Token { program, .. } => Ok(token_holding(&self.lez, program, id)
                .await?
                .map_or(0, |h| h.balance)),
        }
    }

    /// A token claim pays only into an existing holding of the same definition. Checked here
    /// because a refusal inside the token program comes back as a bare exit code.
    pub async fn check_destination(&self, asset: Asset, to: AccountId) -> Result<()> {
        if let Asset::Token {
            program,
            definition,
        } = asset
        {
            let h = token_holding(&self.lez, program, to).await?;
            anyhow::ensure!(
                h.is_some_and(|h| h.definition_id == definition),
                "{to} has no holding of token {definition}: run 'vest token init-holding --definition {definition}' as that account first"
            );
        }
        Ok(())
    }

    /// The wallet mentions of 'call' signed by 'signer'.
    fn mentions(&self, signer: AccountId, call: &host::Call) -> Vec<Mention> {
        let new: Vec<(AccountId, [u8; 32])> = call
            .new_pda_seeds
            .iter()
            .map(|s| {
                (
                    AccountId::for_public_pda(&self.program, &lee_core::program::PdaSeed::new(*s)),
                    *s,
                )
            })
            .collect();
        call.actors
            .iter()
            .map(|a| match new.iter().find(|(id, _)| *id == a.account_id) {
                Some((_, seed)) => Mention::NewPda {
                    actor: *a,
                    program: self.program,
                    seed: *seed,
                },
                None if a.account_id == signer => Mention::Signer(*a),
                None => match self
                    .recipients
                    .iter()
                    .find(|k| AccountId::for_initial_key(k) == Some(a.account_id))
                {
                    Some(k) => Mention::Foreign { actor: *a, key: *k },
                    None => Mention::Other(*a),
                },
            })
            .collect()
    }

    /// Simulates, signs (by 'signer') and sends 'call'; waits for inclusion. With 'allow_revert' a
    /// reverting call is sent anyway (it is included, reverted, and pays its fee).
    pub async fn submit(
        &mut self,
        signer: AccountId,
        call: &host::Call,
        allow_revert: bool,
    ) -> Result<TxOut, Failure> {
        let mentions = self.mentions(signer, call);
        let msg = borsh::to_vec(&call.msg).map_err(|e| anyhow!("{e}"))?;
        self.lez
            .send(mentions, msg, self.payer, allow_revert)
            .await
            .map_err(failure)
    }

    /// Simulates 'call' (nothing is sent): what the wallet reports about cycles and fees.
    pub async fn dry_run(
        &mut self,
        signer: AccountId,
        call: &host::Call,
    ) -> Result<Box<DryRunReport>, Failure> {
        let mentions = self.mentions(signer, call);
        let msg = borsh::to_vec(&call.msg).map_err(|e| anyhow!("{e}"))?;
        self.lez
            .dry_run(mentions, msg, self.payer)
            .await
            .map_err(failure)
    }

    /// Claims everything vested at 'now' into the beneficiary's own private account 'private'
    /// (held by the wallet) in one privacy-preserving transaction: the claim pays a fresh alias of
    /// the account, which the transaction witnesses, so the credit is applied inside the proof
    /// and nothing is left pending. The account id never goes on chain; the beneficiary (signer)
    /// declares and pays the fee.
    pub async fn claim_private_own(
        &mut self,
        beneficiary: AccountId,
        schedule: AccountId,
        private: &HeldPrivate,
        now: u64,
        dry_run: bool,
    ) -> Result<PrivateSent, Failure> {
        let opening: [u8; 32] = rand::random();
        let target = PrivateRecipient {
            npk: private.npk,
            vpk: private.vpk.clone(),
        }
        .at(opening);
        let alias = self.checked_target(&target).await?;
        self.claim_private(
            beneficiary,
            schedule,
            alias,
            Some((private.id, opening)),
            vec![],
            now,
            dry_run,
        )
        .await
    }

    /// Claims everything vested at 'now' to a private account known only by its key material:
    /// pays a fresh alias of it and publishes a recovery binding only its owner can open. The
    /// credit stays pending until the owner receives it ('vest receive').
    pub async fn claim_private_to(
        &mut self,
        beneficiary: AccountId,
        schedule: AccountId,
        to: &PrivateRecipient,
        now: u64,
        dry_run: bool,
    ) -> Result<PrivateSent, Failure> {
        let t = to.alias(rand::random(), rand::random());
        let alias = self.checked_target(&t.recovery.recipient).await?;
        self.claim_private(
            beneficiary,
            schedule,
            alias,
            None,
            vec![t.recovery],
            now,
            dry_run,
        )
        .await
    }

    /// The SDK check of a private target against what the sequencer says about its address.
    async fn checked_target(&self, target: &lee::Recipient) -> Result<AccountId, Failure> {
        let (bound, public) = self.lez.target_status(target.address()).await?;
        check_private_target(target, bound, public)
            .map_err(|e| Failure::Other(anyhow!("private target refused: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    async fn claim_private(
        &mut self,
        beneficiary: AccountId,
        schedule: AccountId,
        alias: AccountId,
        witness: Option<(AccountId, [u8; 32])>,
        recoveries: Vec<lee::RecipientEncryption>,
        now: u64,
        dry_run: bool,
    ) -> Result<PrivateSent, Failure> {
        let call = host::claim_to_alias(self.program, beneficiary, schedule, alias, now);
        let mut mentions = self.mentions(beneficiary, &call);
        // the payer's balance must be a mention: the wallet checks the fee reserve against it
        mentions.push(Mention::Signer(Actor::native_balance(beneficiary)));
        if let Some((id, opening)) = witness {
            mentions.push(Mention::PrivateOwned { id, opening });
        }
        let msg = borsh::to_vec(&call.msg).map_err(|e| anyhow!("{e}"))?;
        let catalog = ProgramCatalog::from([(
            self.program,
            Program::new(methods::VESTING_ELF.into()).map_err(|e| anyhow!("vesting ELF: {e:?}"))?,
        )]);
        self.lez
            .send_private(mentions, msg, &catalog, beneficiary, recoveries, dry_run)
            .await
            .map_err(failure)
    }
}

fn failure(e: SendError) -> Failure {
    match e {
        SendError::Reverted {
            code: Some(c),
            reason,
        } => Error::from_exit(c).map_or_else(
            || Failure::Other(anyhow!("reverts: {reason}")),
            Failure::Program,
        ),
        e => Failure::Other(anyhow!("{e}")),
    }
}

/// One line from a dry-run report, and whether 'balance' covers the reserve admission holds.
pub fn fee_summary(r: &DryRunReport, balance: u128) -> (String, bool) {
    let (cycles, fee, reserve, revert) = match r {
        DryRunReport::Public {
            cycles,
            fee_at_head,
            reserve_at_head,
            revert_reason,
            ..
        } => (
            *cycles,
            *fee_at_head,
            *reserve_at_head,
            revert_reason.clone(),
        ),
        DryRunReport::Private {
            cycles,
            fee_at_head,
            headroom_reserve,
            ..
        } => (*cycles, *fee_at_head, *headroom_reserve, None),
    };
    let ok = balance >= reserve && revert.is_none();
    let mut s = format!(
        "fee estimate (wallet simulation at the sequencer's current base fees): cycles {cycles}, fee {fee}, reserve held at admission {reserve}; payer balance {balance} ({})",
        if balance >= reserve { "sufficient" } else { "INSUFFICIENT" }
    );
    if let Some(r) = revert {
        s += &format!(
            "; would revert: {}",
            match lez_client::exit_code(&r).and_then(Error::from_exit) {
                Some(e) => Failure::Program(e).to_string(),
                None => r,
            }
        );
    }
    (s, ok)
}

/// '--private-to <npk hex> <vpk hex>': the recipient's key material.
fn recipient_arg(npk: Option<&String>, vpk: Option<&String>) -> Result<PrivateRecipient> {
    let (npk, vpk) = npk
        .zip(vpk)
        .ok_or_else(|| anyhow!("--private-to <npk hex> <vpk hex>"))?;
    let npk: [u8; 32] = hex::decode(npk)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("--private-to: npk must be 32-byte hex"))?;
    let vpk = hex::decode(vpk)
        .ok()
        .and_then(|b| lee_core::encryption::ViewingPublicKey::from_bytes(b).ok())
        .ok_or_else(|| anyhow!("--private-to: vpk must be the hex of a viewing public key"))?;
    Ok(PrivateRecipient {
        npk: lee_core::NullifierPublicKey(npk),
        vpk,
    })
}

/// A claim stated at a time after the latest block is not valid until the chain reaches it: the
/// wallet's simulation does not see the timestamp window, so the sequencer would include it,
/// revert it and charge its fee.
/// Default cancel deadline: the program refunds what is unvested at 'not_after', so a long
/// window gifts the beneficiary that much more vesting. Remote blocks are minutes apart.
fn default_not_after(head: u64, local: bool) -> u64 {
    head + if local { 2 } else { 5 } * 60_000
}

fn ensure_not_future(at: u64, head: u64) -> Result<()> {
    anyhow::ensure!(
        at <= head,
        "--now {at} is after the latest block timestamp {head}: the claim would revert and still pay its fee; retry once the chain reaches it"
    );
    Ok(())
}

/// The token holding of 'id' under the token program 'program', if any.
pub async fn token_holding(
    lez: &Lez,
    program: AccountId,
    id: AccountId,
) -> Result<Option<TokenHolding>> {
    let b = lez.state(Actor::new(id, program)).await?;
    Ok(match TokenState::decode(&b) {
        Some(TokenState::Holding(h)) => Some(h),
        _ => None,
    })
}

/// A signed public tx of a token-program message to 'to' over 'actors'; every account in
/// 'signers' is a held key and signs. Fees from 'payer' (a held key), else the first signer.
pub async fn token_send(
    lez: &mut Lez,
    payer: Option<AccountId>,
    signers: &[AccountId],
    to: Actor,
    actors: &[Actor],
    msg: &TokenMsg,
) -> Result<TxOut, Failure> {
    let mentions = std::iter::once(to)
        .chain(actors.iter().copied())
        .map(|a| {
            if signers.contains(&a.account_id) {
                Mention::Signer(a)
            } else {
                Mention::Other(a)
            }
        })
        .collect();
    let msg = borsh::to_vec(msg).map_err(|e| anyhow!("{e}"))?;
    lez.send(mentions, msg, payer, false)
        .await
        .map_err(|e| Failure::Other(anyhow!("{e}")))
}

fn env_bytes(name: &str) -> Result<[u8; 32]> {
    let s = std::env::var(name).map_err(|_| anyhow!("set {name} (32-byte hex)"))?;
    let b =
        hex::decode(s.trim().trim_start_matches("0x")).map_err(|_| anyhow!("{name}: not hex"))?;
    b.try_into()
        .map_err(|_| anyhow!("{name}: expected 32 bytes"))
}

fn env_key(name: &str) -> Result<PublicAccountSecret> {
    let s = std::env::var(name).map_err(|_| anyhow!("set {name} to the hex secret key"))?;
    let b =
        hex::decode(s.trim().trim_start_matches("0x")).map_err(|_| anyhow!("{name}: not hex"))?;
    let b: [u8; 32] = b
        .try_into()
        .map_err(|_| anyhow!("{name}: expected 32 bytes"))?;
    Ok(PublicAccountSecret::new(b))
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn req(args: &[String], name: &str) -> Result<String> {
    flag(args, name).ok_or_else(|| anyhow!("missing {name}"))
}

fn has(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn acct(s: &str) -> Result<AccountId> {
    lez_client::account_id(s)
}

/// ms timestamp: absolute, or '+<n>s|m|h|d' from 'now'.
fn time(s: &str, now: u64) -> Result<u64> {
    let Some(rel) = s.strip_prefix('+') else {
        return s
            .parse()
            .map_err(|_| anyhow!("time {s}: expected ms or +<n>s|m|h|d"));
    };
    let (n, unit) = rel.split_at(rel.len().saturating_sub(1));
    let ms = match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => bail!("time {s}: expected +<n>s|m|h|d"),
    };
    let n: u64 = n.parse().map_err(|_| anyhow!("time {s}: bad number"))?;
    n.checked_mul(ms)
        .and_then(|d| now.checked_add(d))
        .ok_or_else(|| anyhow!("time {s}: out of range"))
}

fn fmt_unlock(s: &Schedule, now: u64) -> String {
    match s.next_unlock(now) {
        Some(t) => format!("{t} (in {} s)", t.saturating_sub(now).div_ceil(1000)),
        None => "none (milestones unlock on signal, or fully vested / cancelled)".into(),
    }
}

/// Prints a refused operation; for 'NothingClaimable' also when more unlocks.
async fn explain(v: &Vest, f: &Failure, schedule: Option<AccountId>, now: u64) -> String {
    let mut s = format!("failed: {f}");
    if let (Failure::Program(Error::NothingClaimable), Some(id)) = (f, schedule) {
        if let Ok(Some(sc)) = v.schedule(id).await {
            s += &format!("; next unlock: {}", fmt_unlock(&sc, now));
        }
    }
    s
}

fn show(id: AccountId, s: &Schedule, now: u64, escrow: u128) -> String {
    let asset = match s.asset {
        Asset::Native => "native".to_string(),
        Asset::Token {
            program,
            definition,
        } => format!("token {definition} (token program {program})"),
    };
    let curve = match &s.curve {
        Curve::Linear { start, cliff, end } => {
            format!("linear start {start} cliff {cliff} end {end}")
        }
        Curve::Milestones { amounts } => format!(
            "milestones {amounts:?} signalled {:?}",
            (0..amounts.len())
                .filter(|i| s.signalled >> i & 1 == 1)
                .collect::<Vec<_>>()
        ),
    };
    format!(
        "schedule {id}\n  asset {asset}\n  creator {}\n  beneficiary {}\n  total {} claimed {} refunded {}\n  curve {curve}\n  cancelable {} transferable {} cancelled {}\n  cancel authority {}\n  milestone authority {}\n  at {now}: vested {} claimable {}\n  next unlock {}\n  escrow balance {escrow} (in the asset)",
        s.creator,
        s.beneficiary,
        s.total,
        s.claimed,
        s.refunded,
        s.cancelable,
        s.transferable,
        s.cancelled,
        s.cancel_authority,
        s.milestone_authority,
        s.vested(now),
        s.claimable(now),
        fmt_unlock(s, now),
    )
}

async fn cli(cmd: &str, args: &[String]) -> Result<()> {
    const CMDS: [&str; 12] = [
        "whoami",
        "deploy",
        "create",
        "claim",
        "cancel",
        "make-irrevocable",
        "signal",
        "transfer-beneficiary",
        "show",
        "receive",
        "private-address",
        "token",
    ];
    if !CMDS.contains(&cmd) {
        bail!("unknown command {cmd}\n{USAGE}");
    }
    let url = std::env::var("VEST_SEQUENCER").unwrap_or_else(|_| "http://127.0.0.1:3040".into());
    let program = || -> Result<AccountId> {
        acct(
            &flag(args, "--program")
                .or_else(|| std::env::var("VEST_PROGRAM").ok())
                .ok_or_else(|| anyhow!("set --program or VEST_PROGRAM"))?,
        )
    };
    if cmd == "show" {
        let id = acct(&req(args, "--schedule")?)?;
        let v = Vest {
            lez: Lez::open(&url, &[])?,
            program: program()?,
            payer: None,
            recipients: vec![],
        };
        let (_, now) = v.lez.head().await?;
        let s = v
            .schedule(id)
            .await?
            .ok_or_else(|| anyhow!("{}", Error::NotFound))?;
        let escrow = v.escrow(id, s.asset).await?;
        println!("{}", show(id, &s, now, escrow));
        return Ok(());
    }
    if cmd == "private-address" || cmd == "receive" {
        let mut lez = Lez::open(&url, &[])?;
        let p = lez.import_private(env_bytes("VEST_PRIVATE_KEY")?);
        if cmd == "private-address" {
            // public key material to hand to a payer (never the account id)
            println!("npk {}", hex::encode(p.npk.0));
            println!("vpk {}", hex::encode(p.vpk.to_bytes()));
            return Ok(());
        }
        let got = lez.receive(p.id).await?;
        for (tx, amount, took) in &got {
            println!(
                "received {amount}: {} prove+send {:.1} s",
                tx.line(),
                took.as_secs_f64()
            );
            anyhow::ensure!(tx.ok(), "receive: not applied (or no receipt)");
        }
        if got.is_empty() {
            println!("no pending credit for this private account");
        }
        println!(
            "private balance (local wallet state): {:?}",
            lez.private_balance(p.id)
        );
        return Ok(());
    }
    let key = env_key("VEST_KEY")?;
    let signer = lez_client::key_account(&key);
    if cmd == "whoami" {
        // public data only: the account id and the initial key a payer funds a fresh account by
        println!("account {signer}");
        println!("initial-key {}", lee::signature::initial_key(&key));
        return Ok(());
    }
    let payer_key = std::env::var("VEST_PAYER_KEY")
        .is_ok()
        .then(|| env_key("VEST_PAYER_KEY"))
        .transpose()?;
    let payer = payer_key.as_ref().map(lez_client::key_account);
    let keys: Vec<PublicAccountSecret> = std::iter::once(key).chain(payer_key).collect();
    let mut lez = Lez::open(&url, &keys)?;
    if cmd == "token" {
        return token_cmd(&mut lez, signer, payer, args).await;
    }
    if cmd == "deploy" {
        let id = lez
            .deploy(methods::VESTING_ELF, payer.unwrap_or(signer))
            .await?;
        anyhow::ensure!(
            lez.deployed(id).await?,
            "program {id} not found after deploy"
        );
        println!("program {id}");
        return Ok(());
    }
    let program = program()?;
    let (_, now) = lez.head().await?;
    let mut v = Vest {
        lez,
        program,
        payer,
        recipients: vec![],
    };
    // '--to-pk': the recipient by public key, so a fresh account can be admitted; '--to': by id
    let to = |v: &mut Vest| -> Result<AccountId> {
        if let Some(pk) = flag(args, "--to-pk") {
            let k: SigningKeyState = pk
                .trim_start_matches("0x")
                .parse()
                .map_err(|_| anyhow!("--to-pk: expected the hex of a 33-byte initial key state"))?;
            let id = AccountId::for_initial_key(&k)
                .ok_or_else(|| anyhow!("--to-pk: key type not allowed as an initial key"))?;
            v.recipients.push(k);
            return Ok(id);
        }
        acct(&req(args, "--to")?)
    };
    let schedule = flag(args, "--schedule").map(|s| acct(&s)).transpose()?;
    let sched = || schedule.ok_or_else(|| anyhow!("missing --schedule"));
    let private_to = args.iter().position(|a| a == "--private-to");
    if cmd == "claim"
        && (has(args, "--private-own") || private_to.is_some() || has(args, "--dry-run"))
    {
        let id = sched()?;
        let at = flag(args, "--now")
            .map(|t| time(&t, now))
            .transpose()?
            .unwrap_or(now);
        ensure_not_future(at, now)?;
        let s = v
            .schedule(id)
            .await?
            .ok_or_else(|| anyhow!("{}", Error::NotFound))?;
        println!(
            "claimable at {at}: {} (next unlock {})",
            s.claimable(at),
            fmt_unlock(&s, at)
        );
        let dry = has(args, "--dry-run");
        if s.asset != Asset::Native && (has(args, "--private-own") || private_to.is_some()) {
            bail!("private claims of token schedules are not supported; claim to a public account with a holding");
        }
        let (r, fee_payer, private) = if has(args, "--private-own") {
            let private = v.lez.import_private(env_bytes("VEST_PRIVATE_KEY")?);
            let r = v.claim_private_own(signer, id, &private, at, dry).await;
            (r, signer, Some(private.id))
        } else if let Some(i) = private_to {
            let to = recipient_arg(args.get(i + 1), args.get(i + 2))?;
            (
                v.claim_private_to(signer, id, &to, at, dry).await,
                signer,
                None,
            )
        } else {
            let to = to(&mut v)?;
            v.check_destination(s.asset, to).await?;
            let call = host::claim_in(s.asset, program, signer, id, to, at);
            (
                v.dry_run(signer, &call).await.map(PrivateSent::DryRun),
                payer.unwrap_or(signer),
                None,
            )
        };
        match r {
            Ok(PrivateSent::DryRun(rep)) => {
                let bal = v.lez.balance(fee_payer).await?;
                let (line, ok) = fee_summary(&rep, bal);
                println!("{line}");
                anyhow::ensure!(ok, "claim would not go through: fund the fee payer {fee_payer} or wait for the next unlock");
            }
            Ok(PrivateSent::Tx { tx, prove_and_send }) => {
                println!(
                    "claim (private): {} prove+send {:.1} s",
                    tx.line(),
                    prove_and_send.as_secs_f64()
                );
                anyhow::ensure!(
                    tx.receipt.is_some(),
                    "claim: no receipt from the sequencer for tx {}; outcome unknown",
                    tx.hash
                );
                anyhow::ensure!(tx.ok(), "claim: included but reverted");
                if let Some(p) = private {
                    println!(
                        "private balance (local wallet state): {:?}",
                        v.lez.private_balance(p)
                    );
                }
            }
            Err(f) => bail!("claim {}", explain(&v, &f, Some(id), at).await),
        }
        return Ok(());
    }
    let claim_at = flag(args, "--now")
        .map(|t| time(&t, now))
        .transpose()?
        .unwrap_or(now);
    if cmd == "claim" {
        ensure_not_future(claim_at, now)?;
    }
    let mut created = None;
    let call = match cmd {
        "create" => {
            let curve = match flag(args, "--milestones") {
                Some(m) => Curve::Milestones {
                    amounts: m
                        .split(',')
                        .map(|a| {
                            a.trim()
                                .parse()
                                .map_err(|_| anyhow!("--milestones: bad amount {a}"))
                        })
                        .collect::<Result<_>>()?,
                },
                None => {
                    let start = time(&req(args, "--start")?, now)?;
                    let cliff = flag(args, "--cliff")
                        .map(|c| time(&c, now))
                        .transpose()?
                        .unwrap_or(start);
                    Curve::Linear {
                        start,
                        cliff,
                        end: time(&req(args, "--end")?, now)?,
                    }
                }
            };
            let p = Params {
                beneficiary: acct(&req(args, "--beneficiary")?)?,
                total: req(args, "--total")?
                    .parse()
                    .map_err(|_| anyhow!("--total: bad amount"))?,
                curve,
                cancelable: !has(args, "--non-cancelable"),
                transferable: has(args, "--transferable"),
                cancel_authority: flag(args, "--cancel-authority")
                    .map(|a| acct(&a))
                    .transpose()?,
                milestone_authority: flag(args, "--milestone-authority")
                    .map(|a| acct(&a))
                    .transpose()?,
                salt: flag(args, "--salt")
                    .map(|s| s.parse())
                    .transpose()
                    .map_err(|_| anyhow!("--salt: bad number"))?
                    .unwrap_or(0),
                asset: match (
                    flag(args, "--token-program"),
                    flag(args, "--token-definition"),
                ) {
                    (Some(p), Some(d)) => Asset::Token {
                        program: acct(&p)?,
                        definition: acct(&d)?,
                    },
                    (None, None) => Asset::Native,
                    _ => bail!("--token-program and --token-definition go together"),
                },
            };
            if let Err(e) = p.validate() {
                bail!("{}", Failure::Program(e));
            }
            created = Some(schedule_id(&program, &signer, p.salt));
            host::create(program, signer, vec![p])
        }
        "claim" => {
            let id = sched()?;
            let s = v
                .schedule(id)
                .await?
                .ok_or_else(|| anyhow!("{}", Error::NotFound))?;
            let to = to(&mut v)?;
            v.check_destination(s.asset, to).await?;
            host::claim_in(s.asset, program, signer, id, to, claim_at)
        }
        "cancel" => {
            let id = sched()?;
            let s = v
                .schedule(id)
                .await?
                .ok_or_else(|| anyhow!("{}", Error::NotFound))?;
            let not_after = flag(args, "--not-after")
                .map(|t| time(&t, now))
                .transpose()?
                .unwrap_or_else(|| default_not_after(now, lez_client::is_local(&url)));
            match s.clone().cancel(not_after) {
                Ok(refund) => println!(
                    "cancel as of not_after {not_after}: refunds {refund} to {}, {} more stays claimable by the beneficiary (valid in blocks up to that time; --not-after to change)",
                    s.creator,
                    s.vested(not_after).max(s.claimed) - s.claimed
                ),
                Err(e) => bail!("cancel failed: {}", Failure::Program(e)),
            }
            host::cancel_in(s.asset, program, signer, id, s.creator, not_after)
        }
        "make-irrevocable" => host::make_irrevocable(program, signer, sched()?),
        "signal" => host::signal_milestone(
            program,
            signer,
            sched()?,
            req(args, "--index")?
                .parse()
                .map_err(|_| anyhow!("--index: 0-63"))?,
        ),
        "transfer-beneficiary" => {
            host::transfer_beneficiary(program, signer, sched()?, acct(&req(args, "--to")?)?)
        }
        _ => bail!("unknown command {cmd}\n{USAGE}"),
    };
    match v.submit(signer, &call, false).await {
        Ok(t) => {
            println!("{cmd}: {}", t.line());
            anyhow::ensure!(
                t.receipt.is_some(),
                "{cmd}: no receipt from the sequencer for tx {}; outcome unknown",
                t.hash
            );
            anyhow::ensure!(t.ok(), "{cmd}: included but reverted");
            if let Some(id) = created {
                println!("schedule {id}");
            }
            Ok(())
        }
        Err(f) => bail!("{cmd} {}", explain(&v, &f, schedule, claim_at).await),
    }
}

/// 'vest token deploy | new --name N --supply S | init-holding --definition D | balance --definition D [--account A]'
async fn token_cmd(
    lez: &mut Lez,
    signer: AccountId,
    payer: Option<AccountId>,
    args: &[String],
) -> Result<()> {
    let sub = args.first().map(String::as_str).unwrap_or_default();
    if sub == "deploy" {
        let id = lez
            .deploy(methods::TOKEN_ELF, payer.unwrap_or(signer))
            .await?;
        anyhow::ensure!(
            lez.deployed(id).await?,
            "token program {id} not found after deploy"
        );
        println!("token program {id}");
        return Ok(());
    }
    let tp = acct(
        &flag(args, "--token-program")
            .or_else(|| std::env::var("VEST_TOKEN_PROGRAM").ok())
            .ok_or_else(|| anyhow!("set --token-program or VEST_TOKEN_PROGRAM"))?,
    )?;
    match sub {
        "new" => {
            // the definition account gets a fresh key, held in memory for this one signature
            let def = lez.new_key();
            let t = token_send(
                lez,
                payer,
                &[def, signer],
                Actor::new(def, tp),
                &[Actor::new(signer, tp)],
                &TokenMsg::NewDefinition {
                    name: req(args, "--name")?,
                    total_supply: req(args, "--supply")?
                        .parse()
                        .map_err(|_| anyhow!("--supply: bad amount"))?,
                    mint_authority: None,
                    holding: signer,
                },
            )
            .await
            .map_err(|f| anyhow!("token new {f}"))?;
            println!("token new: {}", t.line());
            anyhow::ensure!(t.ok(), "token new: not applied (or no receipt)");
            println!("definition {def} (supply held by {signer})");
        }
        "init-holding" => {
            let definition = acct(&req(args, "--definition")?)?;
            let t = token_send(
                lez,
                payer,
                &[signer],
                Actor::new(signer, tp),
                &[Actor::new(definition, tp)],
                &TokenMsg::InitializeHolding { definition },
            )
            .await
            .map_err(|f| anyhow!("token init-holding {f}"))?;
            println!("token init-holding: {}", t.line());
            anyhow::ensure!(t.ok(), "token init-holding: not applied (or no receipt)");
        }
        "balance" => {
            let definition = acct(&req(args, "--definition")?)?;
            let who = flag(args, "--account").map(|a| acct(&a)).transpose()?.unwrap_or(signer);
            let h = token_holding(lez, tp, who).await?.filter(|h| h.definition_id == definition);
            match h {
                Some(h) => println!("{who}: {} of {definition}", h.balance),
                None => println!("{who}: no holding of {definition}"),
            }
        }
        _ => bail!("vest token deploy | new --name N --supply S | init-holding --definition D | balance --definition D [--account A]  (--token-program or VEST_TOKEN_PROGRAM)"),
    }
    Ok(())
}

const USAGE: &str = "usage: vest image-id | deploy | create | claim | cancel | make-irrevocable | signal | transfer-beneficiary | show | e2e --local  (see the crate docs for flags and env)";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().cloned() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let r = if cmd == "e2e" {
        if !has(&args, "--local") {
            eprintln!("only 'vest e2e --local' is supported");
            std::process::exit(2);
        }
        e2e::run().await
    } else if cmd == "image-id" {
        // the ImageID of the guest this binary deploys (as methods' 'image_ids' example prints it)
        let id: Vec<u8> = methods::VESTING_ID
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        println!("vesting {}", hex::encode(id));
        Ok(())
    } else {
        cli(&cmd, &args[1..]).await
    };
    if let Err(e) = r {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_absolute_or_relative_to_chain_now() {
        assert_eq!(time("1700", 5).unwrap(), 1700);
        assert_eq!(time("+30s", 1_000).unwrap(), 31_000);
        assert_eq!(time("+2h", 0).unwrap(), 7_200_000);
        assert!(time("+3x", 0).is_err());
        assert!(time("soon", 0).is_err());
    }

    #[test]
    fn cancel_defaults_to_a_short_window_after_the_latest_block() {
        assert_eq!(default_not_after(1_000, false), 1_000 + 5 * 60_000);
        assert_eq!(default_not_after(1_000, true), 1_000 + 2 * 60_000);
    }
}
