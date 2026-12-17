//! Guest handler.
//!
//! Two hops. Seat: a top-level, signed message at the caller's own account; 'Create' funds and
//! initializes the schedule PDAs, everything else is forwarded to the schedule. Schedule: accepts
//! messages only from actors of this program and treats the sending account as the caller.
//! The escrow is the schedule account's native balance or its holding under a token program
//! ('Asset'); either only moves with this program's PDA seed.

use crate::*;
use lee_core::account::Actor;
use lee_core::native_token::{custody_transfer, Message as Native};
use lee_core::program::{ReceiveInput, Response, SyncMessage};
use risc0_zkvm::guest::env;

fn fail(e: Error) -> ! {
    env::exit(e as u8)
}

fn ok<T>(r: Result<T, Error>) -> T {
    r.unwrap_or_else(|e| fail(e))
}

pub fn handle(input: &ReceiveInput) -> Response {
    let msg: Msg = borsh::from_slice(&input.message).unwrap_or_else(|_| fail(Error::Malformed));
    let me = input.receiver.program_account_id;
    let at = input.receiver.account_id;
    match input.from {
        None => seat(input, me, at, msg),
        Some(from) if from.program_account_id == me => {
            schedule(input, me, at, from.account_id, msg)
        }
        Some(_) => fail(Error::Unauthorized),
    }
}

fn seat(input: &ReceiveInput, me: AccountId, signer: AccountId, msg: Msg) -> Response {
    if !input.is_authorized() {
        fail(Error::Unauthorized);
    }
    match msg {
        Msg::Create(items) => {
            // One asset per transaction: the creator's signature authorizes every actor of their
            // account the transaction declares, so a token program named in one item must not run
            // next to the funding of items in other assets.
            if items.windows(2).any(|w| w[0].asset != w[1].asset) {
                fail(Error::InvalidParams);
            }
            create(me, signer, items)
        }
        Msg::Init(_) => fail(Error::Malformed),
        m => {
            let id = m.schedule().unwrap();
            Response::keep_state().send(SyncMessage::new(Actor::new(id, me), &m))
        }
    }
}

fn create(me: AccountId, signer: AccountId, items: Vec<Params>) -> Response {
    items.into_iter().fold(Response::keep_state(), |r, p| {
        let seed = schedule_seed(&signer, p.salt);
        let id = AccountId::for_public_pda(&me, &PdaSeed::new(seed));
        // funding first: if the creator cannot pay, the whole transaction fails
        let r = match p.asset {
            Asset::Native => r.send(
                SyncMessage::new(
                    Actor::native_balance(signer),
                    &Native::Transfer {
                        to: id,
                        amount: p.total,
                    },
                )
                .with_grants([Actor::native_balance(signer)]),
            ),
            // the escrow holding must exist before the token program credits it
            Asset::Token {
                program,
                definition,
            } => r
                .send(
                    SyncMessage::new(
                        Actor::new(id, program),
                        &TokenMsg::InitializeHolding { definition },
                    )
                    .with_pda_seeds([PdaSeed::new(seed)]),
                )
                .send(
                    SyncMessage::new(
                        Actor::new(signer, program),
                        &TokenMsg::Transfer {
                            to: id,
                            amount: p.total,
                        },
                    )
                    .with_grants([Actor::new(signer, program)]),
                ),
        };
        r.send(
            SyncMessage::new(Actor::new(id, me), &Msg::Init(p))
                .with_pda_seeds([PdaSeed::new(seed)]),
        )
    })
}

fn schedule(
    input: &ReceiveInput,
    me: AccountId,
    at: AccountId,
    caller: AccountId,
    msg: Msg,
) -> Response {
    if let Msg::Init(p) = msg {
        if at != schedule_id(&me, &caller, p.salt) {
            fail(Error::Malformed);
        }
        if !input.pre_state.is_empty() {
            fail(Error::AlreadyExists);
        }
        if matches!(p.asset, Asset::Token { program, .. } if program == me) {
            fail(Error::InvalidParams);
        }
        let s = ok(Schedule::new(caller, p.clone()));
        return save(&s).event(
            Event::ScheduleCreated {
                schedule: at,
                creator: caller,
                params: p,
            }
            .to_program_event(),
        );
    }
    if msg.schedule() != Some(at) {
        fail(Error::Malformed);
    }
    if input.pre_state.is_empty() {
        fail(Error::NotFound);
    }
    let mut s: Schedule =
        borsh::from_slice(&input.pre_state).unwrap_or_else(|_| fail(Error::Malformed));
    let auth = |who: AccountId| {
        if caller != who {
            fail(Error::Unauthorized);
        }
    };
    let pay = |s: &Schedule, to: AccountId, amount: u128| payout(at, s, to, amount);
    match msg {
        Msg::Claim { to, now, .. } => {
            auth(s.beneficiary);
            let timed = s.timed();
            let amount = ok(s.claim(now));
            let r = save(&s).send(pay(&s, to, amount)).event(
                Event::Claimed {
                    schedule: at,
                    beneficiary: caller,
                    to,
                    amount,
                    at: if timed { now } else { 0 },
                }
                .to_program_event(),
            );
            if timed {
                r.timestamp_window(now..)
            } else {
                r
            }
        }
        Msg::Cancel { not_after, .. } => {
            auth(s.cancel_authority);
            let timed = s.timed();
            let refund = ok(s.cancel(not_after));
            let mut r = save(&s).event(
                Event::Cancelled {
                    schedule: at,
                    refunded: refund,
                    vested: s.total,
                }
                .to_program_event(),
            );
            if refund > 0 {
                r = r.send(pay(&s, s.creator, refund));
            }
            if timed {
                // valid while timestamp <= not_after (the window's end is exclusive)
                let end = not_after
                    .checked_add(1)
                    .unwrap_or_else(|| fail(Error::Malformed));
                r.timestamp_window(..end)
            } else {
                r
            }
        }
        Msg::MakeIrrevocable { .. } => {
            auth(s.cancel_authority);
            ok(s.make_irrevocable());
            save(&s).event(Event::MadeIrrevocable { schedule: at }.to_program_event())
        }
        Msg::SignalMilestone { index, .. } => {
            auth(s.milestone_authority);
            let amount = ok(s.signal(index));
            save(&s).event(
                Event::MilestoneSignalled {
                    schedule: at,
                    index,
                    amount,
                }
                .to_program_event(),
            )
        }
        Msg::TransferBeneficiary { to, .. } => {
            auth(s.beneficiary);
            ok(s.transfer(to));
            save(&s).event(
                Event::BeneficiaryTransferred {
                    schedule: at,
                    from: caller,
                    to,
                }
                .to_program_event(),
            )
        }
        Msg::Create(_) | Msg::Init(_) => fail(Error::Malformed),
    }
}

/// The one place escrow leaves a schedule: 'amount' from schedule 'at' to 'to', with its PDA seed.
fn payout(at: AccountId, s: &Schedule, to: AccountId, amount: u128) -> SyncMessage {
    let seed = PdaSeed::new(s.seed());
    match s.asset {
        Asset::Native => custody_transfer(at, seed, to, amount),
        Asset::Token { program, .. } => {
            SyncMessage::new(Actor::new(at, program), &TokenMsg::Transfer { to, amount })
                .with_pda_seeds([seed])
        }
    }
}

fn save(s: &Schedule) -> Response {
    Response::set_state(borsh::to_vec(s).expect("borsh"))
}
