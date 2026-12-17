//! Vesting with a fungible-token escrow: the token program deployed next to vesting, the escrow
//! is the schedule account's holding under it.

use lee::AccountId;
use lee_core::account::Actor;
use token_core::{Message as Token, TokenHolding};
use vesting::host;
use vesting::{schedule_id, Asset, Curve, Params};
use vesting_tests::{account, key, Chain, Fail};

const SUPPLY: u128 = 1_000_000;

struct Fx {
    chain: Chain,
    creator: lee::signature::PublicAccountSecret,
    ben: lee::signature::PublicAccountSecret,
    other: lee::signature::PublicAccountSecret,
    asset: Asset,
}

fn holding(definition: AccountId, balance: u128) -> Option<TokenHolding> {
    Some(TokenHolding {
        definition_id: definition,
        balance,
    })
}

/// A token of 'supply' defined by 'def', all of it in 'owner's holding.
fn new_token(
    chain: &mut Chain,
    def: &lee::signature::PublicAccountSecret,
    owner: &lee::signature::PublicAccountSecret,
    supply: u128,
) -> AccountId {
    let (tp, d, o) = (chain.token, account(def), account(owner));
    chain
        .call(
            &[def, owner],
            Actor::new(d, tp),
            &[Actor::new(o, tp)],
            &Token::NewDefinition {
                name: "VEST".into(),
                total_supply: supply,
                mint_authority: None,
                holding: o,
            },
        )
        .unwrap();
    d
}

fn init_holding(
    chain: &mut Chain,
    who: &lee::signature::PublicAccountSecret,
    definition: AccountId,
) {
    let tp = chain.token;
    chain
        .call(
            &[who],
            Actor::new(account(who), tp),
            &[Actor::new(definition, tp)],
            &Token::InitializeHolding { definition },
        )
        .unwrap();
}

fn fx_with(supply: u128) -> Fx {
    let (creator, ben, other, def) = (key(1), key(2), key(3), key(9));
    let mut chain = Chain::new([
        (account(&creator), 1),
        (account(&ben), 1),
        (account(&other), 1),
        (account(&def), 1),
    ]);
    let definition = new_token(&mut chain, &def, &creator, supply);
    let asset = Asset::Token {
        program: chain.token,
        definition,
    };
    Fx {
        chain,
        creator,
        ben,
        other,
        asset,
    }
}

fn fx() -> Fx {
    fx_with(SUPPLY)
}

impl Fx {
    fn definition(&self) -> AccountId {
        match self.asset {
            Asset::Token { definition, .. } => definition,
            Asset::Native => unreachable!(),
        }
    }

    /// Linear over 1000 s from now, no cliff, cancelable.
    fn params(&self, total: u128, salt: u64) -> Params {
        let now = self.chain.now;
        Params {
            beneficiary: account(&self.ben),
            total,
            curve: Curve::Linear {
                start: now,
                cliff: now,
                end: now + 1_000_000,
            },
            cancelable: true,
            transferable: false,
            cancel_authority: None,
            milestone_authority: None,
            salt,
            asset: self.asset,
        }
    }

    fn create(&mut self, total: u128) -> AccountId {
        let (prog, c) = (self.chain.program, account(&self.creator));
        let p = self.params(total, 0);
        let r = self
            .chain
            .send(&self.creator, &host::create(prog, c, vec![p]))
            .unwrap();
        println!("token create: {} cycles, {} tx bytes", r.cycles, r.tx_bytes);
        schedule_id(&prog, &c, 0)
    }
}

#[test]
fn create_moves_the_creators_tokens_into_the_schedule_holding() {
    let mut fx = fx();
    let (d, c) = (fx.definition(), account(&fx.creator));
    let id = fx.create(1_000);
    assert_eq!(fx.chain.holding(c), holding(d, SUPPLY - 1_000));
    assert_eq!(fx.chain.holding(id), holding(d, 1_000));
    // the native balance of the schedule account is not the escrow
    assert_eq!(fx.chain.balance(id), 0);
    let s = fx.chain.schedule(id).unwrap();
    assert_eq!((s.total, s.asset), (1_000, fx.asset));
}

#[test]
fn claim_pays_the_vested_tokens_to_an_existing_holding() {
    let mut fx = fx();
    let d = fx.definition();
    let id = fx.create(1_000);
    init_holding(&mut fx.chain, &fx.other, d);
    let (prog, b, dest) = (fx.chain.program, account(&fx.ben), account(&fx.other));
    fx.chain.now += 250_000;
    let r = fx
        .chain
        .send(
            &fx.ben,
            &host::claim_in(fx.asset, prog, b, id, dest, fx.chain.now),
        )
        .unwrap();
    assert_eq!(fx.chain.holding(dest), holding(d, 250));
    assert_eq!(fx.chain.holding(id), holding(d, 750));
    assert_eq!(fx.chain.schedule(id).unwrap().claimed, 250);
    println!("token claim: {} cycles, {} tx bytes", r.cycles, r.tx_bytes);
}

#[test]
fn cancel_refunds_the_unvested_tokens_to_the_creator() {
    let mut fx = fx();
    let (d, c) = (fx.definition(), account(&fx.creator));
    let id = fx.create(1_000);
    let prog = fx.chain.program;
    fx.chain.now += 250_000;
    let r = fx
        .chain
        .send(
            &fx.creator,
            &host::cancel_in(fx.asset, prog, c, id, c, fx.chain.now),
        )
        .unwrap();
    assert_eq!(fx.chain.holding(c), holding(d, SUPPLY - 250));
    assert_eq!(fx.chain.holding(id), holding(d, 250));
    let s = fx.chain.schedule(id).unwrap();
    assert_eq!((s.cancelled, s.total, s.refunded), (true, 250, 750));
    println!("token cancel: {} cycles, {} tx bytes", r.cycles, r.tx_bytes);
    // the vested part is still claimable, into the beneficiary's own holding
    init_holding(&mut fx.chain, &fx.ben, d);
    let b = account(&fx.ben);
    fx.chain
        .send(
            &fx.ben,
            &host::claim_in(fx.asset, prog, b, id, b, fx.chain.now),
        )
        .unwrap();
    assert_eq!(fx.chain.holding(b), holding(d, 250));
    assert_eq!(fx.chain.holding(id), holding(d, 0));
}

#[test]
fn create_fails_whole_when_the_creator_lacks_tokens() {
    let mut fx = fx();
    let (prog, c, d) = (fx.chain.program, account(&fx.creator), fx.definition());
    // the first item is fundable, the second is not: nothing at all happens
    let items = vec![fx.params(SUPPLY - 10, 0), fx.params(11, 1)];
    assert!(fx
        .chain
        .send(&fx.creator, &host::create(prog, c, items))
        .is_err());
    assert_eq!(fx.chain.holding(c), holding(d, SUPPLY));
    for salt in [0, 1] {
        let id = schedule_id(&prog, &c, salt);
        assert!(fx.chain.schedule(id).is_none());
        assert!(fx.chain.holding(id).is_none());
    }
    // a creator with no holding of the token at all
    let (prog, o) = (fx.chain.program, account(&fx.other));
    let p = fx.params(1, 0);
    assert!(fx
        .chain
        .send(&fx.other, &host::create(prog, o, vec![p]))
        .is_err());
    assert!(fx.chain.schedule(schedule_id(&prog, &o, 0)).is_none());
}

#[test]
fn a_claim_to_a_holding_of_another_token_or_to_no_holding_fails_and_changes_nothing() {
    let mut fx = fx();
    let d = fx.definition();
    let id = fx.create(1_000);
    // 'other' holds a different token; 'ben' holds none
    let other_def = new_token(&mut fx.chain, &key(8), &fx.other, 5);
    let (prog, b, o) = (fx.chain.program, account(&fx.ben), account(&fx.other));
    fx.chain.now += 250_000;
    let before = (
        fx.chain.schedule(id),
        fx.chain.holding(id),
        fx.chain.holding(o),
        fx.chain.holding(b),
    );
    assert_eq!(before.2, holding(other_def, 5));
    for dest in [o, b] {
        let r = fx.chain.send(
            &fx.ben,
            &host::claim_in(fx.asset, prog, b, id, dest, fx.chain.now),
        );
        assert!(matches!(r, Err(Fail::Other(_))), "{r:?}");
        let after = (
            fx.chain.schedule(id),
            fx.chain.holding(id),
            fx.chain.holding(o),
            fx.chain.holding(b),
        );
        assert_eq!(after, before);
    }
    assert_eq!(fx.chain.holding(id), holding(d, 1_000));
}

#[test]
fn batch_token_create_is_one_transaction_and_its_maximum_is_measured() {
    let batch = |n: u64| {
        let mut fx = fx_with(u128::MAX / 2);
        let (prog, c) = (fx.chain.program, account(&fx.creator));
        let items = (0..n)
            .map(|i| {
                let mut p = fx.params(1_000 + i as u128, i);
                p.beneficiary = AccountId::new([(i % 251) as u8 + 1; 32]);
                p
            })
            .collect();
        let r = fx.chain.send(&fx.creator, &host::create(prog, c, items));
        (fx, r)
    };
    let (mut lo, mut hi) = (1u64, 1_000u64);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if batch(mid).1.is_ok() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let (fx, r) = batch(lo);
    let r = r.unwrap();
    let (prog, c, d) = (fx.chain.program, account(&fx.creator), fx.definition());
    assert_eq!(r.events.len() as u64, lo);
    for i in [0, lo - 1] {
        let id = schedule_id(&prog, &c, i);
        assert_eq!(fx.chain.holding(id), holding(d, 1_000 + i as u128));
    }
    let (fx, over) = batch(lo + 1);
    assert!(over.is_err());
    assert_eq!(fx.chain.holding(c), holding(d, u128::MAX / 2));
    assert!(fx.chain.schedule(schedule_id(&prog, &c, 0)).is_none());
    println!(
        "batch token create: max {lo} recipients in one transaction ({} cycles of {}, {} tx bytes, {:.0} cycles per recipient)",
        r.cycles,
        vesting_tests::MAX_GAS_EXEC,
        r.tx_bytes,
        r.cycles as f64 / lo as f64
    );
}

#[test]
fn one_create_cannot_mix_assets() {
    let mut fx = fx();
    let (d, c) = (fx.definition(), account(&fx.creator));
    let prog = fx.chain.program;
    let token_item = fx.params(1_000, 0);
    let mut native_item = fx.params(1, 1);
    native_item.asset = Asset::Native;
    let before = fx.chain.balance(c);
    let r = fx.chain.send(
        &fx.creator,
        &host::create(prog, c, vec![token_item, native_item]),
    );
    assert_eq!(r.unwrap_err(), Fail::Program(vesting::Error::InvalidParams));
    // nothing moved, nothing was created
    assert_eq!(fx.chain.holding(c), holding(d, SUPPLY));
    assert_eq!(fx.chain.balance(c), before);
    assert!(fx.chain.schedule(schedule_id(&prog, &c, 0)).is_none());
}
