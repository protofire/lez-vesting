//! Pre-creation squatting of a schedule PDA via async receives admitted with free Pda evidence.

use std::collections::BTreeMap;

use lee::public_transaction::Message;
use lee::signature::PublicAccountSecret;
use lee::{AccountId, PublicAccountEvidence, PublicTransaction};
use lee_core::account::Actor;
use lee_core::native_token::Message as Native;
use lee_core::program::PdaSeed;
use token_core::Message as Token;
use vesting::host;
use vesting::{schedule_id, schedule_seed, Asset, Curve, Params};
use vesting_tests::{account, authorities, key, Chain, Fail};

/// 'attacker' sends 'msg' to its own 'to', declaring 'victim' as a public actor admitted via the
/// vesting program's Pda evidence for 'seed'.
fn squat<M: borsh::BorshSerialize>(
    chain: &mut Chain,
    attacker: &PublicAccountSecret,
    to: Actor,
    victim: Actor,
    seed: [u8; 32],
    msg: &M,
) -> Result<(), Fail> {
    let id = account(attacker);
    let nonces: BTreeMap<_, _> = [(id, chain.state.get_account_by_id(id).nonce)].into();
    let mut m = Message::try_new(to, authorities([to, victim], &nonces), nonces, msg).unwrap();
    m.admission_evidence = vec![PublicAccountEvidence::Pda {
        program: chain.program,
        seed: PdaSeed::new(seed),
    }];
    let w = chain.witness(&m, &[attacker]);
    chain.apply(&PublicTransaction::new(m, w)).map(|_| ())
}

fn params(ben: AccountId, now: u64, asset: Asset) -> Params {
    Params {
        beneficiary: ben,
        total: 1_000,
        curve: Curve::Linear {
            start: now,
            cliff: now,
            end: now + 1_000,
        },
        cancelable: true,
        transferable: false,
        cancel_authority: None,
        milestone_authority: None,
        salt: 0,
        asset,
    }
}

#[test]
fn squat_native_precredit_does_not_block_create() {
    let (creator, ben, attacker) = (key(1), key(2), key(3));
    let mut chain = Chain::new([
        (account(&creator), 1_000_000),
        (account(&ben), 1),
        (account(&attacker), 10),
    ]);
    let (prog, c) = (chain.program, account(&creator));
    let id = schedule_id(&prog, &c, 0);
    let seed = schedule_seed(&c, 0);
    let from = Actor::native_balance(account(&attacker));
    for amount in [0, 1] {
        let r = squat(
            &mut chain,
            &attacker,
            from,
            Actor::native_balance(id),
            seed,
            &Native::Transfer { to: id, amount },
        );
        r.unwrap_or_else(|e| panic!("native pre-credit {amount} should land: {e:?}"));
    }
    assert_eq!(
        chain.balance(id),
        1,
        "the attacker's pre-credit sits at the schedule address"
    );
    let p = params(account(&ben), chain.now, Asset::Native);
    chain
        .send(&creator, &host::create(prog, c, vec![p]))
        .expect("create after native squat");
    assert!(chain.schedule(id).is_some());
}

#[test]
fn squat_token_zero_transfer_does_not_block_create() {
    let (creator, ben, attacker, def) = (key(1), key(2), key(3), key(9));
    let mut chain = Chain::new([
        (account(&creator), 1),
        (account(&ben), 1),
        (account(&attacker), 1),
        (account(&def), 1),
    ]);
    let tp = chain.token;
    let (d, c, a) = (account(&def), account(&creator), account(&attacker));
    chain
        .call(
            &[&def, &creator],
            Actor::new(d, tp),
            &[Actor::new(c, tp)],
            &Token::NewDefinition {
                name: "VEST".into(),
                total_supply: 1_000_000,
                mint_authority: None,
                holding: c,
            },
        )
        .unwrap();
    chain
        .call(
            &[&attacker],
            Actor::new(a, tp),
            &[Actor::new(d, tp)],
            &Token::InitializeHolding { definition: d },
        )
        .unwrap();
    let prog = chain.program;
    let id = schedule_id(&prog, &c, 0);
    let seed = schedule_seed(&c, 0);
    let r = squat(
        &mut chain,
        &attacker,
        Actor::new(a, tp),
        Actor::new(id, tp),
        seed,
        &Token::Transfer { to: id, amount: 0 },
    );
    assert!(
        matches!(&r, Err(Fail::Other(e)) if e.contains("recipient has no token holding")),
        "a credit to an uninitialized holding must fail: {r:?}"
    );
    assert_eq!(chain.holding(id), None);
    // and with InitializeHolding directly at the escrow (unauthorized PDA)
    let r = squat(
        &mut chain,
        &attacker,
        Actor::new(id, tp),
        Actor::new(d, tp),
        seed,
        &Token::InitializeHolding { definition: d },
    );
    assert!(
        matches!(&r, Err(Fail::Other(e)) if e.contains("holding account must authorize its initialization")),
        "{r:?}"
    );
    let asset = Asset::Token {
        program: tp,
        definition: d,
    };
    chain
        .send(
            &creator,
            &host::create(prog, c, vec![params(account(&ben), chain.now, asset)]),
        )
        .expect("create after token squat");
    assert_eq!(chain.holding(id).map(|h| h.balance), Some(1_000));
}
