//! Claims to a private account (LEZ executor, dev-mode proofs, no fees).

use lee::error::{InvalidProgramBehaviorError, LeeError};
use lee::{AccountId, Actor, PrivacyPreservingTransaction, Publication, ValidatedStateDiff};
use lee_core::account::Account;
use lee_core::execution_state::ExecutionError;
use vesting::host;
use vesting::{schedule_id, Asset, Curve, Event, Params};
use vesting_tests::private::{check_private_target, ClaimTarget, PrivateOwner, TargetError};
use vesting_tests::{account, key, Chain, Fail};

const FUNDS: u128 = 1_000_000;
const STEP: u64 = 250_000;

struct Fx {
    chain: Chain,
    ben: lee::signature::PublicAccountSecret,
    schedule: AccountId,
    owner: PrivateOwner,
}

/// A linear schedule of 1000 over 1000 s for 'ben', created publicly; 250 vest per STEP.
fn fx() -> Fx {
    let (creator, ben) = (key(1), key(2));
    let mut chain = Chain::new([(account(&creator), FUNDS), (account(&ben), 1)]);
    let (prog, c, now) = (chain.program, account(&creator), chain.now);
    let p = Params {
        beneficiary: account(&ben),
        total: 1_000,
        curve: Curve::Linear {
            start: now,
            cliff: now,
            end: now + 4 * STEP,
        },
        cancelable: true,
        transferable: false,
        cancel_authority: None,
        milestone_authority: None,
        salt: 0,
        asset: Asset::Native,
    };
    chain
        .send(&creator, &host::create(prog, c, vec![p]))
        .unwrap();
    Fx {
        chain,
        ben,
        schedule: schedule_id(&prog, &c, 0),
        owner: PrivateOwner::new([0x51; 32], [0x52; 32], [0x53; 32]),
    }
}

impl Fx {
    /// A fresh alias of the owner's account (fixed test openings and ephemeral keys).
    fn target(&self, n: u8) -> ClaimTarget {
        self.owner.recipient().alias([0xA0 + n; 32], [0xE0 + n; 32])
    }

    /// The beneficiary's private-path claim at the current time; returns the tx and the receipt.
    fn claim(
        &mut self,
        target: &ClaimTarget,
    ) -> (PrivacyPreservingTransaction, vesting_tests::Receipt) {
        let alias = check_private_target(&self.chain.state, &target.recovery).unwrap();
        let call =
            self.chain
                .private_claim_call(account(&self.ben), self.schedule, alias, self.chain.now);
        let tx = self
            .chain
            .prove_claim(
                &self.ben,
                &call,
                vec![target.recovery.clone()],
                vec![],
                false,
            )
            .unwrap();
        let r = self.chain.settle_private(&tx).unwrap();
        (tx, r)
    }

    /// The owner receives its single pending credit into 'prev'; returns the tx and the new account.
    fn receive(
        &mut self,
        prev: Option<&Account>,
        n: u8,
    ) -> (PrivacyPreservingTransaction, Account) {
        let pending = self.chain.pending_for(&self.owner);
        assert_eq!(pending.len(), 1, "exactly one credit pending for the owner");
        let rx = self
            .chain
            .prove_receive(
                &self.owner,
                &pending[0],
                prev,
                [0x50 + n; 32],
                [0xF0 + n; 32],
            )
            .unwrap();
        let r = self.chain.settle_private(&rx).unwrap();
        assert!(r.events.is_empty());
        assert!(
            self.chain.pending_for(&self.owner).is_empty(),
            "the credit is spent"
        );
        (rx, self.owner.after_receipt(prev, pending[0].amount))
    }

    /// Fails if the private account id, npk or vpk occur in 'hay'.
    fn assert_no_leak(&self, what: &str, hay: &[u8]) {
        let r = self.owner.recipient();
        for (name, needle) in [
            ("private account id", self.owner.id().value().to_vec()),
            ("npk", r.npk.0.to_vec()),
            ("vpk", r.vpk.to_bytes()[..64].to_vec()),
        ] {
            assert!(
                !hay.windows(needle.len()).any(|w| w == needle),
                "{name} leaked in {what}"
            );
        }
    }
}

#[test]
fn claim_to_a_private_account_pays_an_alias_and_the_owner_receives_it_privately() {
    let mut fx = fx();
    let b = account(&fx.ben);
    fx.chain.now += STEP;
    let target = fx.target(1);
    let (tx, r) = fx.claim(&target);
    println!(
        "private claim: {} cycles, {} tx bytes",
        r.cycles, r.tx_bytes
    );

    // public effects: escrow debited, the event names the alias, the credit is pending (no balance anywhere public)
    assert_eq!(fx.chain.balance(fx.schedule), 750);
    assert_eq!(
        r.events,
        vec![Event::Claimed {
            schedule: fx.schedule,
            beneficiary: b,
            to: target.alias,
            amount: 250,
            at: fx.chain.now
        }]
    );
    assert!(fx.chain.state.get_account_by_id_ref(target.alias).is_none());
    assert!(fx.chain.state.recovery_binding(target.alias).is_some());
    let pubs: Vec<_> = fx.chain.state.publications_from(0).collect();
    assert!(
        matches!(&pubs[..], [(_, Publication::Clear(body))] if body.to == Actor::native_balance(target.alias))
    );
    assert_eq!(
        fx.chain
            .pending_for(&fx.owner)
            .iter()
            .map(|p| p.amount)
            .collect::<Vec<_>>(),
        vec![250]
    );
    // another key holder finds nothing
    assert!(fx
        .chain
        .pending_for(&PrivateOwner::new([0x61; 32], [0x62; 32], [0x63; 32]))
        .is_empty());

    let (rx, acc) = fx.receive(None, 1);
    assert!(fx.chain.holds(fx.owner.id(), &acc));
    assert_eq!(acc.data.native_balance(), Ok(250));

    fx.assert_no_leak("claim tx", &borsh::to_vec(&tx).unwrap());
    fx.assert_no_leak("receive tx", &borsh::to_vec(&rx).unwrap());
    fx.assert_no_leak("publications", &fx.chain.publication_bytes());
    // what the claim does reveal: the alias, the beneficiary's account and the amount
    let claim_bytes = borsh::to_vec(&tx).unwrap();
    assert!(claim_bytes.windows(32).any(|w| w == target.alias.value()));
    assert!(claim_bytes.windows(32).any(|w| w == b.value()));
}

#[test]
fn a_second_private_claim_lands_in_the_same_private_account() {
    let mut fx = fx();
    fx.chain.now += STEP;
    let first = fx.target(1);
    fx.claim(&first);
    let (_, acc1) = fx.receive(None, 1);

    fx.chain.now += STEP;
    let second = fx.target(2);
    assert_ne!(first.alias, second.alias);
    let (tx, _) = fx.claim(&second);
    let (rx, acc2) = fx.receive(Some(&acc1), 2);
    assert!(fx.chain.holds(fx.owner.id(), &acc2));
    assert_eq!(acc2.data.native_balance(), Ok(500));
    assert_eq!(fx.chain.balance(fx.schedule), 500);
    fx.assert_no_leak("second claim tx", &borsh::to_vec(&tx).unwrap());
    fx.assert_no_leak("update receive tx", &borsh::to_vec(&rx).unwrap());
    fx.assert_no_leak("publications", &fx.chain.publication_bytes());
}

#[test]
fn a_claim_to_an_unbound_private_address_is_refused_and_keeps_the_tokens_claimable() {
    let mut fx = fx();
    let (prog, b, raw) = (fx.chain.program, account(&fx.ben), fx.owner.id());
    fx.chain.now += STEP;
    let before = (
        fx.chain.schedule(fx.schedule),
        fx.chain.balance(fx.schedule),
    );

    // plain public claim, 'to' = the raw private id, undeclared: no binding, so nothing may publish
    let undeclared = fx
        .chain
        .private_claim_call(b, fx.schedule, raw, fx.chain.now);
    let Err(Fail::Other(e)) = fx.chain.send(&fx.ben, &undeclared) else {
        panic!("an unbound destination must fail")
    };
    assert!(e.contains("without a recovery binding"), "{e}");
    // the same id declared as a public actor (what host::claim does): not an admitted public account
    let declared = fx.chain.tx(
        &fx.ben,
        &host::claim(prog, b, fx.schedule, raw, fx.chain.now),
    );
    let Err(e) = ValidatedStateDiff::from_public_transaction(
        &declared,
        &fx.chain.state,
        fx.chain.block + 1,
        fx.chain.now,
    ) else {
        panic!("a private id declared public must fail")
    };
    assert!(
        matches!(&e, LeeError::InvalidProgramBehavior(InvalidProgramBehaviorError::Execution(ExecutionError::UnadmittedPublicActor { actor }))
            if *actor == Actor::native_balance(raw)),
        "{e:?}"
    );
    assert_eq!(
        (
            fx.chain.schedule(fx.schedule),
            fx.chain.balance(fx.schedule)
        ),
        before
    );
    assert_eq!(fx.chain.state.publications_from(0).count(), 0);

    // retry on the private path later: everything vested by then is paid
    fx.chain.now += STEP;
    let (_, r) = fx.claim(&fx.target(1));
    assert!(matches!(r.events[..], [Event::Claimed { amount: 500, .. }]));
    let (_, acc) = fx.receive(None, 1);
    assert_eq!(acc.data.native_balance(), Ok(500));
}

#[test]
fn the_private_target_check_refuses_a_raw_or_reused_address() {
    let mut fx = fx();
    let mut raw = fx.target(1).recovery;
    raw.recipient.opening = None;
    assert_eq!(raw.recipient.address(), fx.owner.id());
    assert_eq!(
        check_private_target(&fx.chain.state, &raw),
        Err(TargetError::NotBlinded)
    );

    fx.chain.now += STEP;
    let target = fx.target(1);
    assert_eq!(
        check_private_target(&fx.chain.state, &target.recovery),
        Ok(target.alias)
    );
    fx.claim(&target);
    assert_eq!(
        check_private_target(&fx.chain.state, &target.recovery),
        Err(TargetError::AlreadyBound)
    );
    // a second binding of the same alias is refused by the chain too, and nothing moves
    fx.chain.now += STEP;
    let call =
        fx.chain
            .private_claim_call(account(&fx.ben), fx.schedule, target.alias, fx.chain.now);
    let tx = fx
        .chain
        .prove_claim(&fx.ben, &call, vec![target.recovery.clone()], vec![], false)
        .unwrap();
    assert!(fx.chain.settle_private(&tx).is_err());
    assert_eq!(fx.chain.balance(fx.schedule), 750);
}

#[test]
fn one_transaction_claim_into_the_beneficiarys_own_private_account() {
    let mut fx = fx();
    fx.chain.now += STEP;
    let target = fx.target(1);
    let call =
        fx.chain
            .private_claim_call(account(&fx.ben), fx.schedule, target.alias, fx.chain.now);
    let witness = fx
        .owner
        .witness(&fx.chain.state, None, [[0xA1; 32]], [0x55; 32]);
    let tx = fx
        .chain
        .prove_claim(&fx.ben, &call, vec![], vec![witness], true)
        .unwrap();
    let r = fx.chain.settle_private(&tx).unwrap();
    println!(
        "one-tx private claim: {} cycles, {} tx bytes",
        r.cycles, r.tx_bytes
    );
    assert_eq!(fx.chain.balance(fx.schedule), 750);
    assert_eq!(
        fx.chain.state.publications_from(0).count(),
        0,
        "nothing left pending"
    );
    let acc = fx.owner.after_receipt(None, 250);
    assert!(fx.chain.holds(fx.owner.id(), &acc));
    fx.assert_no_leak("one-tx claim", &borsh::to_vec(&tx).unwrap());
}
