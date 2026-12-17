//! Executor harness: the vesting guest on a LEZ 'V03State', every transaction under the LEZ
//! per-transaction action cap.

use std::collections::BTreeMap;

use borsh::BorshSerialize;
use lee::error::LeeError;
use lee::program::Program;
use lee::public_transaction::{Message, WitnessSet};
use lee::signature::{public_account_id, PublicAccountSecret, Signer};
use lee::{AccountId, PublicAccountEvidence, PublicTransaction, V03State, ValidatedStateDiff};
use lee_core::account::{Account, Actor};
use lee_core::execution_state::Authority;
use lee_core::program::PdaSeed;
use lee_core::signing_key::KeyType;
use vesting::host::Call;
use vesting::{Error, Event, Schedule};

pub use methods::{TOKEN_ELF, TOKEN_ID, VESTING_ELF, VESTING_ID};

pub mod private;

/// 'MAX_GAS_EXEC' (lez/programs/fee/core/src/market.rs): per-transaction action-phase cap.
pub const MAX_GAS_EXEC: u64 = 10_000_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    Program(Error),
    Other(String),
}

/// What an applied transaction did.
#[derive(Debug)]
pub struct Receipt {
    pub cycles: u64,
    pub events: Vec<Event>,
    pub tx_bytes: usize,
}

pub struct Chain {
    pub state: V03State,
    pub program: AccountId,
    /// The fungible token program (vendor/lez-programs-token), deployed next to vesting.
    pub token: AccountId,
    pub block: u64,
    pub now: u64,
    pub budget: u64,
}

pub fn key(b: u8) -> PublicAccountSecret {
    PublicAccountSecret::new([b; 32])
}

/// Declares each actor; a signature authorizes every actor of the signer's account.
pub fn authorities(
    actors: impl IntoIterator<Item = Actor>,
    nonces: &BTreeMap<AccountId, lee_core::account::Nonce>,
) -> Vec<(Actor, Authority)> {
    let mut declared = BTreeMap::new();
    for actor in actors {
        let authority = if nonces.contains_key(&actor.account_id) {
            Authority::Signer
        } else {
            Authority::None
        };
        declared.insert(actor, authority);
    }
    declared.into_iter().collect()
}

pub fn account(key: &PublicAccountSecret) -> AccountId {
    public_account_id(key)
}

impl Chain {
    /// A chain with the vesting and token programs deployed and the given native balances.
    pub fn new(balances: impl IntoIterator<Item = (AccountId, u128)>) -> Self {
        let program = AccountId::new([0x7E; 32]);
        let token = AccountId::new([0x70; 32]);
        let state = lee::GenesisBuilder::new()
            .with_public_accounts(balances.into_iter().map(|(a, b)| (a, Account::funded(b))))
            .with_programs_at([
                (program, Program::new(VESTING_ELF.into()).unwrap(), true),
                (token, Program::new(TOKEN_ELF.into()).unwrap(), true),
            ])
            .build();
        Self {
            state,
            program,
            token,
            block: 1,
            now: 1_800_000_000_000,
            budget: MAX_GAS_EXEC,
        }
    }

    pub fn balance(&self, id: AccountId) -> u128 {
        self.state
            .get_account_by_id(id)
            .data
            .native_balance()
            .unwrap()
    }

    pub fn schedule(&self, id: AccountId) -> Option<Schedule> {
        let acct = self.state.get_account_by_id(id);
        let bytes = acct.data.actor_state(self.program);
        (!bytes.is_empty()).then(|| borsh::from_slice(bytes).unwrap())
    }

    /// The token holding on 'id' under the token program, if any.
    pub fn holding(&self, id: AccountId) -> Option<token_core::TokenHolding> {
        let acct = self.state.get_account_by_id(id);
        match token_core::TokenState::decode(acct.data.actor_state(self.token))? {
            token_core::TokenState::Holding(h) => Some(h),
            token_core::TokenState::Definition(_) => None,
        }
    }

    /// Any message to any actor, signed by every key in 'signers'.
    pub fn call<M: BorshSerialize>(
        &mut self,
        signers: &[&PublicAccountSecret],
        to: Actor,
        actors: &[Actor],
        msg: &M,
    ) -> Result<Receipt, Fail> {
        let nonces: BTreeMap<_, _> = signers
            .iter()
            .map(|k| {
                let id = account(k);
                (id, self.state.get_account_by_id(id).nonce)
            })
            .collect();
        let m = Message::try_new(
            to,
            authorities(std::iter::once(to).chain(actors.iter().copied()), &nonces),
            nonces,
            msg,
        )
        .unwrap();
        let w = self.witness(&m, signers);
        self.apply(&PublicTransaction::new(m, w))
    }

    /// 'signers' sign 'm' at their current nonces, bound to this chain's zone.
    pub fn witness(&self, m: &Message, signers: &[&PublicAccountSecret]) -> WitnessSet {
        let signers: Vec<Signer> = signers
            .iter()
            .map(|k| {
                let nonce = self.state.get_account_by_id(account(k)).nonce;
                Signer::new(k, nonce, KeyType::Schnorr, KeyType::Schnorr)
            })
            .collect();
        WitnessSet::sign(m, &self.state.zone(), &signers)
    }

    /// The signed public transaction of 'call'.
    pub fn tx(&self, signer: &PublicAccountSecret, call: &Call) -> PublicTransaction {
        let id = account(signer);
        assert_eq!(
            id, call.to.account_id,
            "a call is signed by its seat's account"
        );
        let nonces: BTreeMap<_, _> = [(id, self.state.get_account_by_id(id).nonce)].into();
        let mut m = Message::try_new(
            call.to,
            authorities(call.actors.iter().copied(), &nonces),
            nonces,
            &call.msg,
        )
        .unwrap();
        m.admission_evidence = call
            .new_pda_seeds
            .iter()
            .map(|seed| PublicAccountEvidence::Pda {
                program: self.program,
                seed: PdaSeed::new(*seed),
            })
            .collect();
        let w = self.witness(&m, &[signer]);
        PublicTransaction::new(m, w)
    }

    /// Runs 'call' signed by 'signer' in the next block at 'self.now'. A failed transaction
    /// leaves the state untouched.
    pub fn send(&mut self, signer: &PublicAccountSecret, call: &Call) -> Result<Receipt, Fail> {
        let tx = self.tx(signer, call);
        self.apply(&tx)
    }

    pub fn apply(&mut self, tx: &PublicTransaction) -> Result<Receipt, Fail> {
        self.block += 1;
        match ValidatedStateDiff::from_public_transaction_with_cycle_budget(
            tx,
            &self.state,
            self.block,
            self.now,
            self.budget,
        ) {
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
                    tx_bytes: borsh::to_vec(tx).unwrap().len(),
                })
            }
            Err(LeeError::ProgramExitedWithCode { code, .. }) => Err(Error::from_exit(code)
                .map_or(Fail::Other(format!("exit code {code}")), Fail::Program)),
            Err(e) => Err(Fail::Other(e.to_string())),
        }
    }
}
