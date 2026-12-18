use lee::AccountId;
use vesting::host;
use vesting::{schedule_id, Asset, Curve, Error, Event, Params};
use vesting_tests::{account, key, Chain, Fail};

const FUNDS: u128 = 1_000_000;

struct Fx {
    chain: Chain,
    creator: lee::signature::PublicAccountSecret,
    ben: lee::signature::PublicAccountSecret,
    other: lee::signature::PublicAccountSecret,
}

fn fx() -> Fx {
    let (creator, ben, other) = (key(1), key(2), key(3));
    let chain = Chain::new([
        (account(&creator), FUNDS),
        (account(&ben), 1),
        (account(&other), 1),
    ]);
    Fx {
        chain,
        creator,
        ben,
        other,
    }
}

fn params(fx: &Fx, curve: Curve, total: u128, salt: u64) -> Params {
    Params {
        beneficiary: account(&fx.ben),
        total,
        curve,
        cancelable: true,
        transferable: false,
        cancel_authority: None,
        milestone_authority: None,
        salt,
        asset: Asset::Native,
    }
}

impl Fx {
    fn create(&mut self, p: Params) -> AccountId {
        let (prog, c) = (self.chain.program, account(&self.creator));
        let id = schedule_id(&prog, &c, p.salt);
        self.chain
            .send(&self.creator, &host::create(prog, c, vec![p]))
            .unwrap();
        id
    }

    /// Linear schedule of 1000 over 1000 s from now, no cliff.
    fn linear(&mut self) -> AccountId {
        let now = self.chain.now;
        let p = params(
            self,
            Curve::Linear {
                start: now,
                cliff: now,
                end: now + 1_000_000,
            },
            1_000,
            0,
        );
        self.create(p)
    }
}

#[test]
fn create_escrows_the_total_in_the_schedule_account() {
    let mut fx = fx();
    let (prog, c) = (fx.chain.program, account(&fx.creator));
    let now = fx.chain.now;
    let p = params(
        &fx,
        Curve::Linear {
            start: now,
            cliff: now + 100,
            end: now + 1_000,
        },
        4_000,
        7,
    );
    let id = schedule_id(&prog, &c, 7);
    let r = fx
        .chain
        .send(&fx.creator, &host::create(prog, c, vec![p.clone()]))
        .unwrap();
    assert_eq!(fx.chain.balance(id), 4_000);
    assert_eq!(fx.chain.balance(c), FUNDS - 4_000);
    assert_eq!(
        r.events,
        vec![Event::ScheduleCreated {
            schedule: id,
            creator: c,
            params: p.clone()
        }]
    );
    let s = fx.chain.schedule(id).unwrap();
    assert_eq!(
        (s.creator, s.beneficiary, s.total, s.claimed),
        (c, account(&fx.ben), 4_000, 0)
    );
    // same (creator, salt) again: refused, nothing moves
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::create(prog, c, vec![p]))
            .unwrap_err(),
        Fail::Program(Error::AlreadyExists)
    );
    assert_eq!(fx.chain.balance(c), FUNDS - 4_000);
    println!("create: {} cycles, {} tx bytes", r.cycles, r.tx_bytes);
}

#[test]
fn create_fails_whole_when_the_creator_cannot_fund_it() {
    let mut fx = fx();
    let (prog, c) = (fx.chain.program, account(&fx.creator));
    let now = fx.chain.now;
    let items = vec![
        params(
            &fx,
            Curve::Linear {
                start: now,
                cliff: now,
                end: now + 1,
            },
            FUNDS - 10,
            0,
        ),
        params(
            &fx,
            Curve::Linear {
                start: now,
                cliff: now,
                end: now + 1,
            },
            11,
            1,
        ),
    ];
    assert!(fx
        .chain
        .send(&fx.creator, &host::create(prog, c, items))
        .is_err());
    assert_eq!(fx.chain.balance(c), FUNDS);
    assert!(fx.chain.schedule(schedule_id(&prog, &c, 0)).is_none());
}

#[test]
fn claim_pays_the_vested_amount_to_a_public_account() {
    let mut fx = fx();
    let id = fx.linear();
    let (prog, b, dest) = (fx.chain.program, account(&fx.ben), account(&fx.other));
    let t0 = fx.chain.now;
    // nothing vested yet
    assert_eq!(
        fx.chain
            .send(&fx.ben, &host::claim(prog, b, id, dest, t0))
            .unwrap_err(),
        Fail::Program(Error::NothingClaimable)
    );
    fx.chain.now = t0 + 250_000;
    let r = fx
        .chain
        .send(&fx.ben, &host::claim(prog, b, id, dest, fx.chain.now))
        .unwrap();
    assert_eq!(
        r.events,
        vec![Event::Claimed {
            schedule: id,
            beneficiary: b,
            to: dest,
            amount: 250,
            at: t0 + 250_000
        }]
    );
    assert_eq!(
        (fx.chain.balance(dest), fx.chain.balance(id)),
        (1 + 250, 750)
    );
    // someone else cannot claim
    assert_eq!(
        fx.chain
            .send(&fx.other, &host::claim(prog, dest, id, dest, fx.chain.now))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    fx.chain.now = t0 + 2_000_000;
    fx.chain
        .send(&fx.ben, &host::claim(prog, b, id, b, fx.chain.now))
        .unwrap();
    assert_eq!((fx.chain.balance(b), fx.chain.balance(id)), (1 + 750, 0));
    println!("claim: {} cycles, {} tx bytes", r.cycles, r.tx_bytes);
}

#[test]
fn a_claim_stating_a_future_time_is_not_valid_yet_and_changes_nothing() {
    let mut fx = fx();
    let id = fx.linear();
    let (prog, b) = (fx.chain.program, account(&fx.ben));
    let future = fx.chain.now + 500_000;
    let before = fx.chain.schedule(id);
    assert!(matches!(
        fx.chain.send(&fx.ben, &host::claim(prog, b, id, b, future)),
        Err(Fail::Other(_))
    ));
    assert_eq!(
        (fx.chain.schedule(id), fx.chain.balance(id)),
        (before, 1_000)
    );
    // the same claim is valid once the chain reaches that time (retry without loss)
    fx.chain.now = future;
    fx.chain
        .send(&fx.ben, &host::claim(prog, b, id, b, future))
        .unwrap();
    assert_eq!(fx.chain.balance(b), 1 + 500);
}

#[test]
fn cancel_returns_the_unvested_part_and_the_vested_part_stays_claimable() {
    let mut fx = fx();
    let id = fx.linear();
    let (prog, c, b) = (fx.chain.program, account(&fx.creator), account(&fx.ben));
    let t0 = fx.chain.now;
    fx.chain.now = t0 + 400_000;
    // only the cancel authority (the creator by default)
    assert_eq!(
        fx.chain
            .send(&fx.ben, &host::cancel(prog, b, id, c, fx.chain.now))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    // a cancellation computed for an earlier time than the block's is not valid
    assert!(matches!(
        fx.chain
            .send(&fx.creator, &host::cancel(prog, c, id, c, t0)),
        Err(Fail::Other(_))
    ));
    assert_eq!(fx.chain.balance(id), 1_000);
    let r = fx
        .chain
        .send(&fx.creator, &host::cancel(prog, c, id, c, fx.chain.now))
        .unwrap();
    assert_eq!(
        r.events,
        vec![Event::Cancelled {
            schedule: id,
            refunded: 600,
            vested: 400
        }]
    );
    assert_eq!(
        (fx.chain.balance(c), fx.chain.balance(id)),
        (FUNDS - 1_000 + 600, 400)
    );
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::cancel(prog, c, id, c, fx.chain.now))
            .unwrap_err(),
        Fail::Program(Error::NotCancelable)
    );
    fx.chain
        .send(&fx.ben, &host::claim(prog, b, id, b, 0))
        .unwrap();
    assert_eq!((fx.chain.balance(b), fx.chain.balance(id)), (1 + 400, 0));
    println!("cancel: {} cycles, {} tx bytes", r.cycles, r.tx_bytes);
}

#[test]
fn an_irrevocable_schedule_cannot_be_cancelled() {
    let mut fx = fx();
    let id = fx.linear();
    let (prog, c) = (fx.chain.program, account(&fx.creator));
    let r = fx
        .chain
        .send(&fx.creator, &host::make_irrevocable(prog, c, id))
        .unwrap();
    assert_eq!(r.events, vec![Event::MadeIrrevocable { schedule: id }]);
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::cancel(prog, c, id, c, fx.chain.now))
            .unwrap_err(),
        Fail::Program(Error::NotCancelable)
    );
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::make_irrevocable(prog, c, id))
            .unwrap_err(),
        Fail::Program(Error::NotCancelable)
    );
    println!("make_irrevocable: {} cycles", r.cycles);
}

#[test]
fn milestones_unlock_on_signal_and_a_repeated_signal_is_refused() {
    let mut fx = fx();
    let p = params(
        &fx,
        Curve::Milestones {
            amounts: vec![100, 200, 300],
        },
        600,
        0,
    );
    let id = fx.create(p);
    let (prog, c, b) = (fx.chain.program, account(&fx.creator), account(&fx.ben));
    assert_eq!(
        fx.chain
            .send(&fx.ben, &host::claim(prog, b, id, b, 0))
            .unwrap_err(),
        Fail::Program(Error::NothingClaimable)
    );
    assert_eq!(
        fx.chain
            .send(&fx.ben, &host::signal_milestone(prog, b, id, 1))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    let r = fx
        .chain
        .send(&fx.creator, &host::signal_milestone(prog, c, id, 1))
        .unwrap();
    assert_eq!(
        r.events,
        vec![Event::MilestoneSignalled {
            schedule: id,
            index: 1,
            amount: 200
        }]
    );
    let before = fx.chain.schedule(id);
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::signal_milestone(prog, c, id, 1))
            .unwrap_err(),
        Fail::Program(Error::AlreadySignalled)
    );
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::signal_milestone(prog, c, id, 3))
            .unwrap_err(),
        Fail::Program(Error::NoSuchMilestone)
    );
    assert_eq!(fx.chain.schedule(id), before);
    fx.chain
        .send(&fx.ben, &host::claim(prog, b, id, b, 0))
        .unwrap();
    assert_eq!(fx.chain.balance(b), 1 + 200);
    println!("signal_milestone: {} cycles", r.cycles);
}

#[test]
fn beneficiary_transfer_follows_the_creation_time_flag() {
    let mut fx = fx();
    let id = fx.linear();
    let (prog, b, o) = (fx.chain.program, account(&fx.ben), account(&fx.other));
    assert_eq!(
        fx.chain
            .send(&fx.ben, &host::transfer_beneficiary(prog, b, id, o))
            .unwrap_err(),
        Fail::Program(Error::NotTransferable)
    );
    let now = fx.chain.now;
    let mut p = params(
        &fx,
        Curve::Linear {
            start: now,
            cliff: now,
            end: now + 1_000,
        },
        1_000,
        1,
    );
    p.transferable = true;
    let id = fx.create(p);
    let r = fx
        .chain
        .send(&fx.ben, &host::transfer_beneficiary(prog, b, id, o))
        .unwrap();
    assert_eq!(
        r.events,
        vec![Event::BeneficiaryTransferred {
            schedule: id,
            from: b,
            to: o
        }]
    );
    fx.chain.now += 1_000;
    assert_eq!(
        fx.chain
            .send(&fx.ben, &host::claim(prog, b, id, b, fx.chain.now))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    fx.chain
        .send(&fx.other, &host::claim(prog, o, id, o, fx.chain.now))
        .unwrap();
    assert_eq!(fx.chain.balance(o), 1 + 1_000);
    println!("transfer_beneficiary: {} cycles", r.cycles);
}

#[test]
fn separate_cancel_and_milestone_authorities() {
    let mut fx = fx();
    let (prog, c, o) = (fx.chain.program, account(&fx.creator), account(&fx.other));
    let mut p = params(
        &fx,
        Curve::Milestones {
            amounts: vec![5, 5],
        },
        10,
        0,
    );
    p.cancel_authority = Some(o);
    p.milestone_authority = Some(o);
    let id = fx.create(p);
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::signal_milestone(prog, c, id, 0))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    assert_eq!(
        fx.chain
            .send(&fx.creator, &host::cancel(prog, c, id, c, 0))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    fx.chain
        .send(&fx.other, &host::signal_milestone(prog, o, id, 0))
        .unwrap();
    fx.chain
        .send(&fx.other, &host::cancel(prog, o, id, c, 0))
        .unwrap();
    // the refund goes to the creator, not to the authority
    assert_eq!(
        (
            fx.chain.balance(c),
            fx.chain.balance(o),
            fx.chain.balance(id)
        ),
        (FUNDS - 5, 1, 5)
    );
}

#[test]
fn a_funding_transfer_the_creator_did_not_authorize_is_refused() {
    // The guest grants the creator's balance actor to the funding transfer. The grant passes on
    // only the authority the transaction carries: with the creator's balance actor declared but
    // not authorized, the transfer is refused and nothing is created.
    let mut fx = fx();
    let (prog, c) = (fx.chain.program, account(&fx.creator));
    let p = params(
        &fx,
        Curve::Linear {
            start: fx.chain.now,
            cliff: fx.chain.now,
            end: fx.chain.now + 1_000_000,
        },
        1_000,
        0,
    );
    let call = host::create(prog, c, vec![p]);
    let funding = lee::Actor::native_balance(c);
    // the same tx with the creator's balance actor authorized ('strip' false) or not
    let tx = |chain: &Chain, strip: bool| {
        let nonces: std::collections::BTreeMap<_, _> =
            [(c, chain.state.get_account_by_id(c).nonce)].into();
        let mut authorities = vesting_tests::authorities(call.actors.iter().copied(), &nonces);
        for (actor, authority) in authorities.iter_mut() {
            if strip && *actor == funding {
                *authority = lee_core::execution_state::Authority::None;
            }
        }
        let mut m =
            lee::public_transaction::Message::try_new(call.to, authorities, nonces, &call.msg)
                .unwrap();
        m.admission_evidence = call
            .new_pda_seeds
            .iter()
            .map(|seed| lee::PublicAccountEvidence::Pda {
                program: prog,
                seed: lee_core::program::PdaSeed::new(*seed),
            })
            .collect();
        let w = chain.witness(&m, &[&fx.creator]);
        lee::PublicTransaction::new(m, w)
    };
    let r = fx.chain.apply(&tx(&fx.chain, true));
    // the executor's generic rule violation (an unauthorized debit), not a program error code
    assert!(
        matches!(&r, Err(Fail::Other(e)) if e.contains("violated execution rules")),
        "{r:?}"
    );
    assert_eq!(fx.chain.balance(c), FUNDS);
    assert!(fx.chain.schedule(schedule_id(&prog, &c, 0)).is_none());
    // positive twin: the identical tx with the authority applies
    let ok = tx(&fx.chain, false);
    fx.chain
        .apply(&ok)
        .expect("the same create with the creator's authority");
    assert!(fx.chain.schedule(schedule_id(&prog, &c, 0)).is_some());
}

#[test]
fn messages_that_skip_the_seat_are_refused() {
    let mut fx = fx();
    let id = fx.linear();
    let (prog, b, o) = (fx.chain.program, account(&fx.ben), account(&fx.other));
    // a top-level claim addressed straight to the schedule account: the PDA has no key, so the
    // seat branch finds it unauthorized whoever signs the transaction
    let mut direct = host::claim(prog, o, id, o, fx.chain.now);
    direct.to = lee::Actor::new(id, prog);
    let tx = {
        let signer = account(&fx.other);
        let nonces: std::collections::BTreeMap<_, _> =
            [(signer, fx.chain.state.get_account_by_id(signer).nonce)].into();
        let m = lee::public_transaction::Message::try_new(
            direct.to,
            vesting_tests::authorities(direct.actors.iter().copied(), &nonces),
            nonces,
            &direct.msg,
        )
        .unwrap();
        let w = fx.chain.witness(&m, &[&fx.other]);
        lee::PublicTransaction::new(m, w)
    };
    assert_eq!(
        fx.chain.apply(&tx).unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    // 'other' forwards a claim for a schedule it is not the beneficiary of
    assert_eq!(
        fx.chain
            .send(&fx.other, &host::claim(prog, o, id, o, fx.chain.now))
            .unwrap_err(),
        Fail::Program(Error::Unauthorized)
    );
    // an Init straight from a signer never reaches a schedule
    let p = params(
        &fx,
        Curve::Linear {
            start: 0,
            cliff: 0,
            end: 1,
        },
        1,
        9,
    );
    let mut init = host::make_irrevocable(prog, b, id);
    init.msg = vesting::Msg::Init(p);
    assert_eq!(
        fx.chain.send(&fx.ben, &init).unwrap_err(),
        Fail::Program(Error::Malformed)
    );
    assert_eq!(fx.chain.balance(id), 1_000);
}

#[test]
fn batch_create_is_one_transaction_and_its_maximum_is_measured() {
    let creator = key(1);
    let c = account(&creator);
    let batch = |n: u64| -> (Chain, Result<vesting_tests::Receipt, Fail>) {
        let mut chain = Chain::new([(c, u128::MAX / 2)]);
        let now = chain.now;
        let items = (0..n)
            .map(|i| Params {
                beneficiary: AccountId::new([(i % 251) as u8 + 1; 32]),
                total: 1_000 + i as u128,
                curve: Curve::Linear {
                    start: now,
                    cliff: now + 1_000,
                    end: now + 10_000,
                },
                cancelable: true,
                transferable: false,
                cancel_authority: None,
                milestone_authority: None,
                salt: i,
                asset: Asset::Native,
            })
            .collect();
        let call = host::create(chain.program, c, items);
        let r = chain.send(&creator, &call);
        (chain, r)
    };
    // largest batch that fits the per-transaction cycle cap
    let (mut lo, mut hi) = (1u64, 2_000u64);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if batch(mid).1.is_ok() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let (chain, r) = batch(lo);
    let r = r.unwrap();
    assert_eq!(r.events.len() as u64, lo);
    for i in [0, lo - 1] {
        let id = schedule_id(&chain.program, &c, i);
        assert_eq!(chain.balance(id), 1_000 + i as u128);
        assert_eq!(chain.schedule(id).unwrap().total, 1_000 + i as u128);
    }
    // one more recipient: the whole transaction fails, no schedule is created, nothing is debited
    let (chain, over) = batch(lo + 1);
    assert!(over.is_err());
    assert_eq!(chain.balance(c), u128::MAX / 2);
    assert!(chain.schedule(schedule_id(&chain.program, &c, 0)).is_none());
    println!(
        "batch create: max {lo} recipients in one transaction ({} cycles of {}, {} tx bytes, {:.0} cycles and {:.0} bytes per recipient)",
        r.cycles,
        vesting_tests::MAX_GAS_EXEC,
        r.tx_bytes,
        r.cycles as f64 / lo as f64,
        r.tx_bytes as f64 / lo as f64
    );
    assert!(lo >= 50, "batch maximum regressed: {lo}");
}

#[test]
fn claims_on_independent_schedules_in_one_block_do_not_interfere() {
    let mut fx = fx();
    let (prog, c, b, o) = (
        fx.chain.program,
        account(&fx.creator),
        account(&fx.ben),
        account(&fx.other),
    );
    let now = fx.chain.now;
    let mut pa = params(
        &fx,
        Curve::Linear {
            start: now,
            cliff: now,
            end: now + 1_000,
        },
        1_000,
        0,
    );
    let mut pb = params(
        &fx,
        Curve::Linear {
            start: now,
            cliff: now,
            end: now + 2_000,
        },
        1_000,
        1,
    );
    pa.beneficiary = b;
    pb.beneficiary = o;
    fx.chain
        .send(&fx.creator, &host::create(prog, c, vec![pa, pb]))
        .unwrap();
    let (ia, ib) = (schedule_id(&prog, &c, 0), schedule_id(&prog, &c, 1));
    fx.chain.now = now + 500;
    // both transactions are built against the same state, then applied one after the other
    let call_a = host::claim(prog, b, ia, b, fx.chain.now);
    let call_b = host::claim(prog, o, ib, o, fx.chain.now);
    // the two claims share no account: no program-wide state exists
    assert!(call_a.actors.iter().all(|x| !call_b.actors.contains(x)));
    let (ta, tb) = (
        fx.chain.tx(&fx.ben, &call_a),
        fx.chain.tx(&fx.other, &call_b),
    );
    fx.chain.apply(&tb).unwrap();
    fx.chain.apply(&ta).unwrap();
    assert_eq!(
        (fx.chain.balance(b), fx.chain.balance(o)),
        (1 + 500, 1 + 250)
    );
    assert_eq!((fx.chain.balance(ia), fx.chain.balance(ib)), (500, 750));
    // replaying a claim transaction pays nothing twice
    assert!(fx.chain.apply(&ta).is_err());
    assert_eq!(fx.chain.balance(b), 1 + 500);
}
