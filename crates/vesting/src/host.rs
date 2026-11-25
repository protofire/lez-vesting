//! Transaction builders: for each operation, the message, the seat it goes to, every public actor
//! the transaction reaches and the seeds of the schedule accounts it may create.

use crate::{schedule_id, schedule_seed, Asset, Msg, Params};
use lee_core::account::{AccountId, Actor};

/// A public transaction ready to sign: 'msg' to 'to', signed by 'to.account_id'.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub to: Actor,
    /// Every public actor the transaction reaches, 'to' included.
    pub actors: Vec<Actor>,
    /// PDA seeds (under the vesting program) of accounts the transaction creates.
    pub new_pda_seeds: Vec<[u8; 32]>,
    pub msg: Msg,
}

fn forwarded(
    asset: Asset,
    program: AccountId,
    signer: AccountId,
    schedule: AccountId,
    extra: &[AccountId],
    msg: Msg,
) -> Call {
    let to = Actor::new(signer, program);
    let mut actors = vec![to, Actor::new(schedule, program)];
    if !extra.is_empty() {
        actors.push(asset.actor(schedule));
        actors.extend(extra.iter().map(|a| asset.actor(*a)));
    }
    Call {
        to,
        actors,
        new_pda_seeds: vec![],
        msg,
    }
}

/// Creates and funds one schedule per item; the creator's native balance or token holding (per
/// item's 'asset') pays every 'total'.
pub fn create(program: AccountId, creator: AccountId, items: Vec<Params>) -> Call {
    let to = Actor::new(creator, program);
    let mut actors = vec![to];
    let mut add = |a: Actor| {
        if !actors.contains(&a) {
            actors.push(a);
        }
    };
    let mut new_pda_seeds = vec![];
    for p in &items {
        let id = schedule_id(&program, &creator, p.salt);
        add(p.asset.actor(creator));
        add(Actor::new(id, program));
        add(p.asset.actor(id));
        if let Asset::Token {
            program: token,
            definition,
        } = p.asset
        {
            // initializing the escrow holding asks the definition
            add(Actor::new(definition, token));
        }
        new_pda_seeds.push(schedule_seed(&creator, p.salt));
    }
    Call {
        to,
        actors,
        new_pda_seeds,
        msg: Msg::Create(items),
    }
}

/// Pays everything vested at 'now' (ms) to 'to'. Not valid in a block earlier than 'now'.
pub fn claim(
    program: AccountId,
    beneficiary: AccountId,
    schedule: AccountId,
    to: AccountId,
    now: u64,
) -> Call {
    claim_in(Asset::Native, program, beneficiary, schedule, to, now)
}

/// [`claim`] of a schedule whose escrow is 'asset' (the schedule's 'asset'). For a token, 'to'
/// must already have a holding of the same definition.
pub fn claim_in(
    asset: Asset,
    program: AccountId,
    beneficiary: AccountId,
    schedule: AccountId,
    to: AccountId,
    now: u64,
) -> Call {
    forwarded(
        asset,
        program,
        beneficiary,
        schedule,
        &[to],
        Msg::Claim { schedule, to, now },
    )
}

/// [`claim`] to an alias of a private account. The alias is not a public actor, so the credit is
/// published to it instead of being applied; this call goes into a privacy-preserving transaction
/// that carries the alias's recovery binding.
pub fn claim_to_alias(
    program: AccountId,
    beneficiary: AccountId,
    schedule: AccountId,
    alias: AccountId,
    now: u64,
) -> Call {
    let mut call = claim(program, beneficiary, schedule, alias, now);
    call.actors.retain(|a| *a != Actor::native_balance(alias));
    call
}

/// Cancels as of 'not_after' (ms); the unvested part returns to 'creator'. Not valid in a block
/// later than 'not_after', so pass the current time plus the delay you tolerate.
pub fn cancel(
    program: AccountId,
    authority: AccountId,
    schedule: AccountId,
    creator: AccountId,
    not_after: u64,
) -> Call {
    cancel_in(
        Asset::Native,
        program,
        authority,
        schedule,
        creator,
        not_after,
    )
}

/// [`cancel`] of a schedule whose escrow is 'asset'.
pub fn cancel_in(
    asset: Asset,
    program: AccountId,
    authority: AccountId,
    schedule: AccountId,
    creator: AccountId,
    not_after: u64,
) -> Call {
    forwarded(
        asset,
        program,
        authority,
        schedule,
        &[creator],
        Msg::Cancel {
            schedule,
            not_after,
        },
    )
}

pub fn make_irrevocable(program: AccountId, authority: AccountId, schedule: AccountId) -> Call {
    forwarded(
        Asset::Native,
        program,
        authority,
        schedule,
        &[],
        Msg::MakeIrrevocable { schedule },
    )
}

pub fn signal_milestone(
    program: AccountId,
    authority: AccountId,
    schedule: AccountId,
    index: u8,
) -> Call {
    forwarded(
        Asset::Native,
        program,
        authority,
        schedule,
        &[],
        Msg::SignalMilestone { schedule, index },
    )
}

pub fn transfer_beneficiary(
    program: AccountId,
    beneficiary: AccountId,
    schedule: AccountId,
    to: AccountId,
) -> Call {
    forwarded(
        Asset::Native,
        program,
        beneficiary,
        schedule,
        &[],
        Msg::TransferBeneficiary { schedule, to },
    )
}
