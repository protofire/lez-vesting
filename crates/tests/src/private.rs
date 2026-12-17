//! Claiming to a private account.
//!
//! The beneficiary signs a privacy-preserving transaction whose root is public: their usual claim,
//! with 'to' set to an alias (blinded address) of the private account, plus a recovery binding
//! that lets the owner of that account find the credit. The native credit stays pending, published
//! in clear to the alias. The owner later spends it into their private account with a second,
//! signer-less transaction. The beneficiary and the owner may be the same person or not: the owner
//! only hands out 'PrivateRecipient' (npk, vpk), which never reaches the chain in clear.
//!
//! Fees are not modelled: 'V03State' does not charge them. A sequencer additionally needs a
//! 'FeeDeclaration' signed by the beneficiary on the claim and an in-proof 'FeeTransfer' on the
//! receipt.

use std::collections::{BTreeMap, BTreeSet};

use lee::error::LeeError;
use lee::privacy_preserving_transaction::circuit::ProgramCatalog;
use lee::privacy_preserving_transaction::{Message as PpMessage, WitnessSet as PpWitnessSet};
use lee::program::Program;
use lee::{
    AccountId, DummyOutput, MessageBody, MessageWitness, PrivacyPreservingTransaction,
    ProvingInput, PublicExecutionContext, Publication, PublicationMode, Recipient,
    RecipientEncryption, RootCall, SenderPresentation, Simulation, TransactionEntry, V03State,
    ValidatedStateDiff,
};
use lee_core::account::Account;
use lee_core::encryption::ViewingPublicKey;
use lee_core::native_token::{
    decode_balance, encode_balance, Message as Native, NATIVE_TOKEN_PROGRAM_ID,
};
use lee_core::{
    AuthorizationSecretKey, Commitment, CommitmentPosition, EphemeralSecretKey, Nullifier,
    NullifierPublicKey, NullifierSecretKey, NullifierWitness, PrivateAccountKind, PrivateWitness,
    RegularKey, WitnessKind, DUMMY_COMMITMENT_HASH,
};
use vesting::host::Call;
use vesting::{Error, Event};

use crate::{account, authorities, Chain, Fail, Receipt, VESTING_ELF};
use lee::signature::{PublicAccountSecret, Signer};
use lee_core::signing_key::KeyType;

/// Keys of a regular private account: 'ask' authorizes and nullifies, '(d, z)' seed the viewing key.
pub struct PrivateOwner {
    pub ask: AuthorizationSecretKey,
    pub d: [u8; 32],
    pub z: [u8; 32],
}

/// What a private-account owner hands to a payer. Only ever goes on chain encrypted.
#[derive(Clone)]
pub struct PrivateRecipient {
    pub npk: NullifierPublicKey,
    pub vpk: ViewingPublicKey,
}

/// A fresh alias of a private account and the recovery binding that announces it to its owner.
#[derive(Clone)]
pub struct ClaimTarget {
    pub alias: AccountId,
    pub recovery: RecipientEncryption,
}

/// A clear credit pending at one of the owner's aliases.
#[derive(Debug, Clone)]
pub struct Pending {
    pub position: CommitmentPosition,
    pub body: MessageBody,
    pub opening: [u8; 32],
    pub amount: u128,
}

/// Why a target cannot take a private claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    /// No opening: the address is the canonical private account id, which the claim would publish.
    NotBlinded,
    /// The alias already has a binding; a binding is accepted once, so the claim would be refused.
    AlreadyBound,
    /// A public account lives at the address.
    PublicAccount,
}

impl PrivateOwner {
    pub fn new(ask: [u8; 32], d: [u8; 32], z: [u8; 32]) -> Self {
        Self {
            ask: AuthorizationSecretKey(ask),
            d,
            z,
        }
    }

    pub fn nsk(&self) -> NullifierSecretKey {
        NullifierSecretKey::from(&self.ask)
    }

    pub fn recipient(&self) -> PrivateRecipient {
        PrivateRecipient {
            npk: NullifierPublicKey::from(&self.nsk()),
            vpk: ViewingPublicKey::from_seed(&self.d, &self.z),
        }
    }

    /// The private account id. Never put it on chain.
    pub fn id(&self) -> AccountId {
        let r = self.recipient();
        AccountId::for_regular_private_account(&r.npk, &r.vpk)
    }

    /// The account after receiving 'amount' natively into 'prev' ('None': first touch).
    pub fn after_receipt(&self, prev: Option<&Account>, amount: u128) -> Account {
        let prev = prev.cloned().unwrap_or_default();
        let balance = decode_balance(prev.data.actor_state(NATIVE_TOKEN_PROGRAM_ID))
            .expect("native balance")
            + amount;
        Account {
            nonce: prev.nonce.private_account_nonce_increment(&self.nsk()),
            ..prev.with_actor_state(NATIVE_TOKEN_PROGRAM_ID, encode_balance(balance))
        }
    }

    /// Witness of the account ('prev' as last committed, or 'None' to initialize it), reachable at
    /// the aliases 'openings' select.
    pub fn witness(
        &self,
        state: &V03State,
        prev: Option<&Account>,
        openings: impl IntoIterator<Item = [u8; 32]>,
        random_seed: [u8; 32],
    ) -> PrivateWitness {
        let nullifier = match prev {
            None => NullifierWitness::Init {
                commitment_root: DUMMY_COMMITMENT_HASH,
            },
            Some(acc) => NullifierWitness::Update {
                account: acc.clone(),
                membership_proof: state
                    .get_proof_for_commitment(&Commitment::new(&self.id(), acc))
                    .expect("the previous account is committed"),
            },
        };
        PrivateWitness {
            vpk: self.recipient().vpk,
            random_seed,
            kind: WitnessKind::Regular(RegularKey::Authorized(self.ask)),
            nullifier,
            address_openings: openings.into_iter().collect(),
            signer_programs: BTreeSet::new(),
        }
    }
}

impl PrivateRecipient {
    /// The alias 'opening' selects and its recovery binding encrypted under 'esk'. Both must be
    /// fresh random values per claim: an address is bound once, and the note is deterministic in 'esk'.
    pub fn alias(&self, opening: [u8; 32], esk: [u8; 32]) -> ClaimTarget {
        let recipient = Recipient {
            npk: self.npk.clone(),
            vpk: self.vpk.clone(),
            kind: PrivateAccountKind::Regular,
            opening: Some(opening),
        };
        ClaimTarget {
            alias: recipient.address(),
            recovery: RecipientEncryption {
                recipient,
                esk: EphemeralSecretKey(esk),
            },
        }
    }
}

/// The check an SDK runs before submitting a private claim. It takes recipient material rather than
/// an 'AccountId', so an arbitrary id cannot reach the private path. It refuses an unblinded
/// recipient, an alias that is already bound, and an address held by a public account.
pub fn check_private_target(
    state: &V03State,
    recovery: &RecipientEncryption,
) -> Result<AccountId, TargetError> {
    if recovery.recipient.opening.is_none() {
        return Err(TargetError::NotBlinded);
    }
    let alias = recovery.recipient.address();
    if state.recovery_binding(alias).is_some() {
        return Err(TargetError::AlreadyBound);
    }
    if state.get_account_by_id_ref(alias).is_some() {
        return Err(TargetError::PublicAccount);
    }
    Ok(alias)
}

/// Rejects every durable async message of private execution; the claim and the receipt send none.
fn no_private_async(bodies: &[MessageBody]) -> Result<Vec<PublicationMode>, LeeError> {
    if bodies.is_empty() {
        Ok(vec![])
    } else {
        Err(LeeError::InvalidInput(
            "unexpected private async message".into(),
        ))
    }
}

impl Chain {
    /// 'vesting::host::claim' to an alias: the alias is not declared as a public actor, so the
    /// credit stays a pending publication instead of executing.
    pub fn private_claim_call(
        &self,
        beneficiary: AccountId,
        schedule: AccountId,
        alias: AccountId,
        now: u64,
    ) -> Call {
        vesting::host::claim_to_alias(self.program, beneficiary, schedule, alias, now)
    }

    /// Proves 'call' as a privacy-preserving transaction with a public root signed by 'signer'.
    /// 'recoveries' bind the aliases it pays. 'witnesses' and 'promote' are for the one-transaction
    /// variant, where the credit runs at once inside the witnessed private account.
    pub fn prove_claim(
        &self,
        signer: &PublicAccountSecret,
        call: &Call,
        recoveries: Vec<RecipientEncryption>,
        witnesses: Vec<PrivateWitness>,
        promote: bool,
    ) -> Result<PrivacyPreservingTransaction, LeeError> {
        let id = account(signer);
        assert_eq!(
            id, call.to.account_id,
            "a call is signed by its seat's account"
        );
        let nonces = BTreeMap::from([(id, self.state.get_account_by_id(id).nonce)]);
        let simulation = Simulation {
            public_actor_states: call
                .actors
                .iter()
                .map(|a| {
                    (
                        *a,
                        self.state
                            .get_account_by_id(a.account_id)
                            .data
                            .actor_state(a.program_account_id)
                            .clone(),
                    )
                })
                .collect(),
            admitted_accounts: None,
        };
        let input = ProvingInput {
            root: TransactionEntry::Sync(RootCall {
                to: call.to,
                message: borsh::to_vec(&call.msg).expect("borsh"),
            }),
            claims: vec![],
            fee: None,
            public_context: PublicExecutionContext::new(
                authorities(call.actors.iter().copied(), &nonces),
                [id],
            ),
            private_witnesses: witnesses,
            dummy_inputs: vec![],
            ciphertext_padding: None,
            recoveries,
            private_promotions: BTreeSet::new(),
        };
        let catalog = ProgramCatalog::from([(
            self.program,
            Program::new(VESTING_ELF.into()).expect("vesting ELF"),
        )]);
        let (output, proof) = lee::execute_and_prove(
            input,
            &simulation,
            &catalog,
            |_| SenderPresentation::Canonical,
            |_, _| promote,
            no_private_async,
        )?;
        let message = PpMessage::from_circuit_output(nonces, output);
        let nonce = self.state.get_account_by_id(id).nonce;
        let signers = [Signer::new(
            signer,
            nonce,
            KeyType::Schnorr,
            KeyType::Schnorr,
        )];
        let witness_set = PpWitnessSet::sign(&message, proof, &self.state.zone(), &signers);
        Ok(PrivacyPreservingTransaction::new(message, witness_set))
    }

    /// The owner's unspent clear credits, found by opening the recovery bindings of the published
    /// messages with the owner's viewing key.
    pub fn pending_for(&self, owner: &PrivateOwner) -> Vec<Pending> {
        let page = self.state.publications_page(0, usize::MAX);
        page.publications
            .into_iter()
            .filter_map(|(position, publication)| {
                let Publication::Clear(body) = publication else {
                    return None;
                };
                let note = page.recovery_bindings.get(&body.to.account_id)?;
                let recipient = Recipient::recover(body.to.account_id, note, &owner.d, &owner.z)?;
                let spent =
                    Nullifier::for_message(&owner.nsk(), &Commitment::for_message(&body), position);
                if self.state.is_spent(&spent)
                    || body.to.program_account_id != NATIVE_TOKEN_PROGRAM_ID
                {
                    return None;
                }
                let Ok(Native::Credit(amount)) = borsh::from_slice(&body.message) else {
                    return None;
                };
                Some(Pending {
                    position,
                    body,
                    opening: recipient.opening?,
                    amount,
                })
            })
            .collect()
    }

    /// Proves the owner's receipt of 'pending' into the account last committed as 'prev'
    /// ('None': first touch). No signer, no public part.
    pub fn prove_receive(
        &self,
        owner: &PrivateOwner,
        pending: &Pending,
        prev: Option<&Account>,
        random_seed: [u8; 32],
        filler_seed: [u8; 32],
    ) -> Result<PrivacyPreservingTransaction, LeeError> {
        let input = ProvingInput {
            root: TransactionEntry::Async(MessageWitness {
                body: pending.body.clone(),
                rho: None,
                membership_proof: self
                    .state
                    .get_proof_for_position(pending.position)
                    .expect("published message"),
                filler: DummyOutput {
                    commitment_seed: filler_seed,
                    ..DummyOutput::default()
                },
            }),
            claims: vec![],
            fee: None,
            public_context: PublicExecutionContext::default(),
            private_witnesses: vec![owner.witness(
                &self.state,
                prev,
                [pending.opening],
                random_seed,
            )],
            dummy_inputs: vec![],
            ciphertext_padding: None,
            recoveries: vec![],
            private_promotions: BTreeSet::new(),
        };
        let (output, proof) = lee::execute_and_prove(
            input,
            &Simulation::default(),
            &ProgramCatalog::default(),
            |_| SenderPresentation::Canonical,
            |_, _| false,
            no_private_async,
        )?;
        let message = PpMessage::from_circuit_output(BTreeMap::new(), output);
        let witness_set = PpWitnessSet::sign(&message, proof, &self.state.zone(), &[]);
        Ok(PrivacyPreservingTransaction::new(message, witness_set))
    }

    /// Validates and applies a privacy-preserving transaction in the next block at 'self.now'.
    /// 'Receipt::cycles' is what its public part ran. A reverted transaction is an error.
    pub fn settle_private(&mut self, tx: &PrivacyPreservingTransaction) -> Result<Receipt, Fail> {
        self.block += 1;
        match ValidatedStateDiff::from_privacy_preserving_transaction_metered(
            tx,
            &self.state,
            self.block,
            self.now,
            self.budget,
        ) {
            Ok((_, charge)) if charge.revert.is_some() => Err(Fail::Other(charge.revert.unwrap())),
            Ok((diff, charge)) => {
                let events = self
                    .state
                    .apply_state_diff(diff)
                    .map_err(|e| Fail::Other(e.to_string()))?;
                Ok(Receipt {
                    cycles: charge.cycles,
                    events: events
                        .iter()
                        .filter(|e| e.account_id == self.program)
                        .map(|e| {
                            Event::from_program_event(&e.event).expect("a vesting event decodes")
                        })
                        .collect(),
                    tx_bytes: borsh::to_vec(tx).expect("borsh").len(),
                })
            }
            Err(LeeError::ProgramExitedWithCode { code, .. }) => Err(Error::from_exit(code)
                .map_or(Fail::Other(format!("exit code {code}")), Fail::Program)),
            Err(e) => Err(Fail::Other(e.to_string())),
        }
    }

    /// Whether the private account 'id' is committed holding exactly 'account'.
    pub fn holds(&self, id: AccountId, account: &Account) -> bool {
        self.state
            .get_proof_for_commitment(&Commitment::new(&id, account))
            .is_some()
    }

    /// Bytes of every publication so far, for leak scans.
    pub fn publication_bytes(&self) -> Vec<u8> {
        self.state
            .publications_from(0)
            .flat_map(|(_, p)| borsh::to_vec(&p).expect("borsh"))
            .collect()
    }
}
