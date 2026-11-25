//! Token vesting for LEZ.
//!
//! One guest program. Every schedule is a public PDA of the program; the PDA account's own native
//! balance is the escrow, so there is no shared pool and no global state. A user calls the actor
//! of their own account under the program (the "seat", signed), which forwards the message to the
//! schedule PDA; the schedule authenticates the caller as the seat's account.
//!
//! Time is not read from the clock program. The caller states a timestamp and the program pins it
//! with a LEZ timestamp validity window: a claim computed at 'now' is only valid in blocks at or
//! after 'now' (so it can never over-vest), a cancellation computed at 'not_after' is only valid
//! in blocks at or before it (so it can never under-vest the beneficiary).
//!
//! All timestamps are LEZ timestamps: milliseconds.

use borsh::{BorshDeserialize, BorshSerialize};
use lee_core::account::{AccountId, Actor};
use lee_core::program::{PdaSeed, ProgramEvent};
use sha2::{Digest, Sha256};

pub mod host;
#[cfg(feature = "guest")]
pub mod program;

pub const MAX_MILESTONES: usize = 64;

/// Guest exit codes. A failed transaction changes no state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Error {
    Malformed = 1,
    Unauthorized = 2,
    AlreadyExists = 3,
    NotFound = 4,
    NothingClaimable = 5,
    NotCancelable = 6,
    NotTransferable = 7,
    AlreadySignalled = 8,
    NoSuchMilestone = 9,
    InvalidParams = 10,
    Cancelled = 11,
}

impl Error {
    pub const ALL: [Error; 11] = [
        Error::Malformed,
        Error::Unauthorized,
        Error::AlreadyExists,
        Error::NotFound,
        Error::NothingClaimable,
        Error::NotCancelable,
        Error::NotTransferable,
        Error::AlreadySignalled,
        Error::NoSuchMilestone,
        Error::InvalidParams,
        Error::Cancelled,
    ];

    /// The error behind a LEZ 'ProgramExitedWithCode { code }'.
    pub fn from_exit(code: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|e| *e as u32 == code)
    }

    pub fn message(self) -> &'static str {
        match self {
            Error::Malformed => "the message does not decode or was sent to the wrong account",
            Error::Unauthorized => "the signer is not allowed to do this on this schedule",
            Error::AlreadyExists => "a schedule with this creator and salt already exists; pick another salt",
            Error::NotFound => "no schedule at this address",
            Error::NothingClaimable => "nothing is claimable yet",
            Error::NotCancelable => "the schedule is not cancelable (created or made irrevocable, or already cancelled)",
            Error::NotTransferable => "the schedule was created non-transferable",
            Error::AlreadySignalled => "this milestone was already signalled",
            Error::NoSuchMilestone => "the schedule has no milestone with this index",
            Error::InvalidParams => "invalid schedule: need total > 0, start <= cliff <= end, start < end, or 1-64 non-zero milestones summing to total",
            Error::Cancelled => "the schedule was cancelled",
        }
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Curve {
    /// Nothing before 'cliff'; at 'cliff' everything accrued since 'start' unlocks at once, then
    /// linear until 'end'. 'cliff == start' is fully linear vesting.
    Linear { start: u64, cliff: u64, end: u64 },
    /// Tranche 'i' unlocks when the milestone authority signals index 'i'.
    Milestones { amounts: Vec<u128> },
}

/// What the creator chooses. Everything here is public on-chain state.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Params {
    pub beneficiary: AccountId,
    pub total: u128,
    pub curve: Curve,
    pub cancelable: bool,
    /// Fixed at creation.
    pub transferable: bool,
    /// Defaults to the creator.
    pub cancel_authority: Option<AccountId>,
    /// Defaults to the creator.
    pub milestone_authority: Option<AccountId>,
    /// Distinguishes schedules of one creator: the schedule address is derived from (creator, salt).
    pub salt: u64,
    /// What is vested. Last field: appended to the original layout.
    pub asset: Asset,
}

/// What a schedule escrows, held by the schedule account itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Asset {
    /// The schedule account's native balance.
    Native,
    /// The schedule account's holding of 'definition' under the fungible token program deployed at
    /// 'program'. The creator chooses both; the beneficiary trusts that choice.
    Token {
        program: AccountId,
        definition: AccountId,
    },
}

impl Asset {
    /// The actor that holds this asset on 'account'.
    pub fn actor(&self, account: AccountId) -> Actor {
        match self {
            Asset::Native => Actor::native_balance(account),
            Asset::Token { program, .. } => Actor::new(account, *program),
        }
    }
}

/// The token program messages this program sends, with the token program's borsh layout
/// ('token_core::Message': variant index, then fields). 'token_msg_layout' pins it.
#[derive(BorshSerialize)]
#[cfg_attr(not(feature = "guest"), allow(dead_code))]
pub(crate) enum TokenMsg {
    /// Index 0, never sent.
    _NewDefinition,
    InitializeHolding {
        definition: AccountId,
    },
    Transfer {
        to: AccountId,
        amount: u128,
    },
}

impl Params {
    pub fn validate(&self) -> Result<(), Error> {
        let ok = self.total > 0
            && match &self.curve {
                Curve::Linear { start, cliff, end } => {
                    start <= cliff && cliff <= end && start < end
                }
                Curve::Milestones { amounts } => {
                    (1..=MAX_MILESTONES).contains(&amounts.len())
                        && amounts.iter().all(|a| *a > 0)
                        && amounts.iter().try_fold(0u128, |s, a| s.checked_add(*a))
                            == Some(self.total)
                }
            };
        if ok {
            Ok(())
        } else {
            Err(Error::InvalidParams)
        }
    }
}

/// State of a schedule PDA.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Schedule {
    pub creator: AccountId,
    pub salt: u64,
    pub beneficiary: AccountId,
    /// Amount the beneficiary can ever receive. Cancellation lowers it to the vested amount.
    pub total: u128,
    pub claimed: u128,
    pub curve: Curve,
    /// Bit 'i' is set once milestone 'i' was signalled.
    pub signalled: u64,
    pub cancelable: bool,
    pub transferable: bool,
    pub cancel_authority: AccountId,
    pub milestone_authority: AccountId,
    pub cancelled: bool,
    /// Returned to the creator at cancellation.
    pub refunded: u128,
    /// Last field: appended to the original layout.
    pub asset: Asset,
}

/// 'a * b / c' for 'b <= c', without overflow.
fn mul_div(a: u128, b: u128, c: u128) -> u128 {
    debug_assert!(b <= c && c > 0 && c <= u64::MAX as u128);
    // (a / c) * b <= a, and (a % c) * b < 2^64 * 2^64
    (a / c) * b + (a % c) * b / c
}

impl Schedule {
    pub fn new(creator: AccountId, p: Params) -> Result<Self, Error> {
        p.validate()?;
        Ok(Self {
            creator,
            salt: p.salt,
            beneficiary: p.beneficiary,
            total: p.total,
            claimed: 0,
            curve: p.curve,
            signalled: 0,
            cancelable: p.cancelable,
            transferable: p.transferable,
            cancel_authority: p.cancel_authority.unwrap_or(creator),
            milestone_authority: p.milestone_authority.unwrap_or(creator),
            cancelled: false,
            refunded: 0,
            asset: p.asset,
        })
    }

    pub fn seed(&self) -> [u8; 32] {
        schedule_seed(&self.creator, self.salt)
    }

    /// Whether vesting depends on time (and so on the caller's stated timestamp).
    pub fn timed(&self) -> bool {
        !self.cancelled && matches!(self.curve, Curve::Linear { .. })
    }

    /// Vested amount at 'now' (claimed or not).
    pub fn vested(&self, now: u64) -> u128 {
        if self.cancelled {
            return self.total;
        }
        match &self.curve {
            Curve::Linear { start, cliff, end } => {
                if now < *cliff {
                    0
                } else if now >= *end {
                    self.total
                } else {
                    mul_div(self.total, (now - start) as u128, (end - start) as u128)
                }
            }
            Curve::Milestones { amounts } => amounts
                .iter()
                .enumerate()
                .filter(|(i, _)| self.signalled >> i & 1 == 1)
                .map(|(_, a)| *a)
                .sum(),
        }
    }

    pub fn claimable(&self, now: u64) -> u128 {
        // saturating: block timestamps are not guaranteed to increase
        self.vested(now).saturating_sub(self.claimed)
    }

    /// When more becomes claimable, if that is a known time: the cliff before it, the next
    /// millisecond while vesting linearly, 'None' for milestones or once fully vested.
    pub fn next_unlock(&self, now: u64) -> Option<u64> {
        match &self.curve {
            Curve::Linear { cliff, end, .. } if !self.cancelled && now < *end => {
                Some(if now < *cliff { *cliff } else { now + 1 })
            }
            _ => None,
        }
    }

    /// Marks everything claimable at 'now' as claimed and returns it.
    pub fn claim(&mut self, now: u64) -> Result<u128, Error> {
        let amount = self.claimable(now);
        if amount == 0 {
            return Err(Error::NothingClaimable);
        }
        self.claimed += amount;
        Ok(amount)
    }

    /// Cancels as of 'not_after' and returns the unvested amount that goes back to the creator.
    /// What vested by then stays claimable.
    pub fn cancel(&mut self, not_after: u64) -> Result<u128, Error> {
        if !self.cancelable || self.cancelled {
            return Err(Error::NotCancelable);
        }
        // never below what was already paid out
        let vested = self.vested(not_after).max(self.claimed);
        let refund = self.total - vested;
        self.total = vested;
        self.refunded = refund;
        self.cancelled = true;
        self.cancelable = false;
        Ok(refund)
    }

    pub fn make_irrevocable(&mut self) -> Result<(), Error> {
        if !self.cancelable {
            return Err(Error::NotCancelable);
        }
        self.cancelable = false;
        Ok(())
    }

    /// Unlocks milestone 'index' and returns its amount.
    pub fn signal(&mut self, index: u8) -> Result<u128, Error> {
        if self.cancelled {
            return Err(Error::Cancelled);
        }
        let Curve::Milestones { amounts } = &self.curve else {
            return Err(Error::NoSuchMilestone);
        };
        let amount = *amounts.get(index as usize).ok_or(Error::NoSuchMilestone)?;
        if self.signalled >> index & 1 == 1 {
            return Err(Error::AlreadySignalled);
        }
        self.signalled |= 1 << index;
        Ok(amount)
    }

    pub fn transfer(&mut self, to: AccountId) -> Result<(), Error> {
        if !self.transferable {
            return Err(Error::NotTransferable);
        }
        self.beneficiary = to;
        Ok(())
    }
}

/// Messages of the program. A user sends them to the actor of their own account under the program
/// (signed); that actor forwards everything except 'Create' unchanged to the schedule PDA.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Msg {
    /// Creator: creates and funds one schedule per item in a single transaction. Each item moves
    /// 'total' of its asset from the creator to the new schedule account. All items must name the
    /// same asset.
    Create(Vec<Params>),
    /// Internal: seat to a fresh schedule PDA, sent together with the funding transfer.
    Init(Params),
    /// Beneficiary: pays everything vested at 'now' to 'to' (any account or private-account
    /// alias). Valid only in blocks with timestamp >= 'now'.
    Claim {
        schedule: AccountId,
        to: AccountId,
        now: u64,
    },
    /// Cancel authority: returns what is unvested at 'not_after' to the creator. Valid only in
    /// blocks with timestamp <= 'not_after'.
    Cancel { schedule: AccountId, not_after: u64 },
    /// Cancel authority: gives up cancellation for good.
    MakeIrrevocable { schedule: AccountId },
    /// Milestone authority: unlocks tranche 'index'.
    SignalMilestone { schedule: AccountId, index: u8 },
    /// Beneficiary of a transferable schedule: hands the position to 'to'.
    TransferBeneficiary { schedule: AccountId, to: AccountId },
}

impl Msg {
    /// The schedule a forwarded message is for.
    pub fn schedule(&self) -> Option<AccountId> {
        match self {
            Msg::Create(_) | Msg::Init(_) => None,
            Msg::Claim { schedule, .. }
            | Msg::Cancel { schedule, .. }
            | Msg::MakeIrrevocable { schedule }
            | Msg::SignalMilestone { schedule, .. }
            | Msg::TransferBeneficiary { schedule, .. } => Some(*schedule),
        }
    }
}

/// Events, one per state transition. 'ProgramEvent.selector' is the first 8 bytes of
/// 'sha256("vesting::<Variant>")', 'ProgramEvent.data' is 'borsh(Event)' (1-byte variant index,
/// then the fields in order).
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Event {
    ScheduleCreated {
        schedule: AccountId,
        creator: AccountId,
        params: Params,
    },
    Claimed {
        schedule: AccountId,
        beneficiary: AccountId,
        to: AccountId,
        amount: u128,
        /// The timestamp the claim was computed at (0 for milestone and cancelled schedules).
        at: u64,
    },
    Cancelled {
        schedule: AccountId,
        refunded: u128,
        /// Vested at cancellation; still claimable minus what was already claimed.
        vested: u128,
    },
    MadeIrrevocable {
        schedule: AccountId,
    },
    MilestoneSignalled {
        schedule: AccountId,
        index: u8,
        amount: u128,
    },
    BeneficiaryTransferred {
        schedule: AccountId,
        from: AccountId,
        to: AccountId,
    },
}

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Event::ScheduleCreated { .. } => "ScheduleCreated",
            Event::Claimed { .. } => "Claimed",
            Event::Cancelled { .. } => "Cancelled",
            Event::MadeIrrevocable { .. } => "MadeIrrevocable",
            Event::MilestoneSignalled { .. } => "MilestoneSignalled",
            Event::BeneficiaryTransferred { .. } => "BeneficiaryTransferred",
        }
    }

    /// Pinned literals so the guest never hashes; 'selectors_match_their_derivation' checks them.
    pub fn selector(&self) -> [u8; 8] {
        match self {
            Event::ScheduleCreated { .. } => [0x68, 0xee, 0x83, 0x9f, 0x2c, 0xe9, 0xef, 0xac],
            Event::Claimed { .. } => [0xaa, 0x25, 0xb4, 0x64, 0x1c, 0xe8, 0xcb, 0x29],
            Event::Cancelled { .. } => [0xfe, 0xe8, 0x2a, 0x2f, 0x47, 0x26, 0x3d, 0x1f],
            Event::MadeIrrevocable { .. } => [0xb1, 0xee, 0x48, 0xfe, 0x41, 0x41, 0x50, 0x29],
            Event::MilestoneSignalled { .. } => [0x08, 0x82, 0x43, 0x93, 0x81, 0xb3, 0xee, 0xc9],
            Event::BeneficiaryTransferred { .. } => {
                [0x3e, 0xdd, 0x69, 0xd4, 0x33, 0x32, 0xbd, 0xb2]
            }
        }
    }

    pub fn to_program_event(&self) -> ProgramEvent {
        ProgramEvent {
            selector: self.selector(),
            data: borsh::to_vec(self).expect("borsh"),
        }
    }

    pub fn from_program_event(e: &ProgramEvent) -> Option<Self> {
        let ev: Self = borsh::from_slice(&e.data).ok()?;
        (ev.selector() == e.selector).then_some(ev)
    }
}

/// PDA seed of the schedule '(creator, salt)'.
pub fn schedule_seed(creator: &AccountId, salt: u64) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"vesting/schedule/v1");
    h.update(creator.value());
    h.update(salt.to_le_bytes());
    h.finalize().into()
}

/// Address of the schedule '(creator, salt)' of the vesting program deployed at 'program'.
pub fn schedule_id(program: &AccountId, creator: &AccountId, salt: u64) -> AccountId {
    AccountId::for_public_pda(program, &PdaSeed::new(schedule_seed(creator, salt)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400_000;

    fn id(b: u8) -> AccountId {
        AccountId::new([b; 32])
    }

    fn params(curve: Curve, total: u128) -> Params {
        Params {
            beneficiary: id(2),
            total,
            curve,
            cancelable: true,
            transferable: false,
            cancel_authority: None,
            milestone_authority: None,
            salt: 0,
            asset: Asset::Native,
        }
    }

    /// 'TokenMsg' must encode exactly like the token program's own 'Message'.
    #[test]
    fn token_msg_layout() {
        use token_core::Message as T;
        let (definition, to, amount) = (id(7), id(8), 123_456_789u128);
        assert_eq!(
            borsh::to_vec(&TokenMsg::InitializeHolding { definition }).unwrap(),
            borsh::to_vec(&T::InitializeHolding { definition }).unwrap()
        );
        assert_eq!(
            borsh::to_vec(&TokenMsg::Transfer { to, amount }).unwrap(),
            borsh::to_vec(&T::Transfer { to, amount }).unwrap()
        );
    }

    fn linear(start: u64, cliff: u64, end: u64, total: u128) -> Schedule {
        Schedule::new(id(1), params(Curve::Linear { start, cliff, end }, total)).unwrap()
    }

    #[test]
    fn cliff_unlocks_the_accrued_lump_then_vests_linearly() {
        let s = linear(0, 365 * DAY, 4 * 365 * DAY, 4_000);
        assert_eq!(s.vested(365 * DAY - 1), 0);
        assert_eq!(s.vested(365 * DAY), 1_000);
        assert_eq!(s.vested(2 * 365 * DAY), 2_000);
        assert_eq!(s.vested(4 * 365 * DAY), 4_000);
        assert_eq!(s.vested(u64::MAX), 4_000);
        assert_eq!(s.next_unlock(0), Some(365 * DAY));
        assert_eq!(s.next_unlock(4 * 365 * DAY), None);
    }

    #[test]
    fn fully_linear_accrues_from_start() {
        let s = linear(1_000, 1_000, 2_000, 1_000);
        assert_eq!(s.vested(999), 0);
        assert_eq!(s.vested(1_000), 0);
        assert_eq!(s.vested(1_001), 1);
        assert_eq!(s.vested(1_500), 500);
    }

    #[test]
    fn vested_never_overflows_or_exceeds_total() {
        let s = linear(0, 0, u64::MAX, u128::MAX);
        assert_eq!(
            s.vested(u64::MAX - 1),
            u128::MAX - u128::MAX.div_ceil(u64::MAX as u128)
        );
        let mut prev = 0;
        for now in (0..=u64::MAX).step_by((u64::MAX / 997) as usize) {
            let v = s.vested(now);
            assert!(v >= prev && v <= s.total);
            prev = v;
        }
    }

    #[test]
    fn claims_never_exceed_vested_and_a_second_claim_at_the_same_time_is_refused() {
        let mut s = linear(0, 0, 1_000, 1_000);
        assert_eq!(s.claim(0), Err(Error::NothingClaimable));
        assert_eq!(s.claim(400), Ok(400));
        assert_eq!(s.claim(400), Err(Error::NothingClaimable));
        assert_eq!(s.claim(5_000), Ok(600));
        assert_eq!(s.claimed, s.total);
    }

    #[test]
    fn cancel_refunds_the_unvested_part_and_keeps_the_vested_part_claimable() {
        let mut s = linear(0, 0, 1_000, 1_000);
        s.claim(100).unwrap();
        assert_eq!(s.cancel(250), Ok(750));
        assert_eq!(
            (s.total, s.refunded, s.cancelled, s.cancelable),
            (250, 750, true, false)
        );
        assert_eq!(s.cancel(250), Err(Error::NotCancelable));
        // the remaining vested part does not depend on time any more
        assert_eq!(s.claim(0), Ok(150));
        assert_eq!(s.claim(u64::MAX), Err(Error::NothingClaimable));
    }

    #[test]
    fn cancel_never_takes_back_what_was_claimed() {
        // a cancellation computed for an earlier time than a past claim (only possible if block
        // timestamps went backwards) keeps the claimed amount with the beneficiary
        let mut s = linear(0, 0, 1_000, 1_000);
        s.claim(600).unwrap();
        assert_eq!(s.cancel(500), Ok(400));
        assert_eq!((s.total, s.claimed), (600, 600));
        assert_eq!(s.claim(u64::MAX), Err(Error::NothingClaimable));
    }

    #[test]
    fn irrevocable_is_one_way() {
        let mut s = linear(0, 0, 1_000, 1_000);
        s.make_irrevocable().unwrap();
        assert_eq!(s.cancel(1), Err(Error::NotCancelable));
        assert_eq!(s.make_irrevocable(), Err(Error::NotCancelable));
        let mut p = params(
            Curve::Linear {
                start: 0,
                cliff: 0,
                end: 1,
            },
            1,
        );
        p.cancelable = false;
        assert_eq!(
            Schedule::new(id(1), p).unwrap().cancel(0),
            Err(Error::NotCancelable)
        );
    }

    #[test]
    fn milestones_unlock_once_each() {
        let mut s = Schedule::new(
            id(1),
            params(
                Curve::Milestones {
                    amounts: vec![10, 20, 30],
                },
                60,
            ),
        )
        .unwrap();
        assert_eq!(s.claim(u64::MAX), Err(Error::NothingClaimable));
        assert_eq!(s.signal(1), Ok(20));
        assert_eq!(s.signal(1), Err(Error::AlreadySignalled));
        assert_eq!(s.signal(3), Err(Error::NoSuchMilestone));
        assert_eq!(s.claim(0), Ok(20));
        assert_eq!(s.cancel(0), Ok(40));
        assert_eq!(s.signal(0), Err(Error::Cancelled));
        assert_eq!(linear(0, 0, 1, 1).signal(0), Err(Error::NoSuchMilestone));
    }

    #[test]
    fn transfer_needs_the_creation_time_flag() {
        let mut s = linear(0, 0, 1, 1);
        assert_eq!(s.transfer(id(9)), Err(Error::NotTransferable));
        let mut p = params(
            Curve::Linear {
                start: 0,
                cliff: 0,
                end: 1,
            },
            1,
        );
        p.transferable = true;
        let mut s = Schedule::new(id(1), p).unwrap();
        s.transfer(id(9)).unwrap();
        assert_eq!(s.beneficiary, id(9));
    }

    #[test]
    fn invalid_params_are_refused() {
        for curve in [
            Curve::Linear {
                start: 5,
                cliff: 4,
                end: 10,
            },
            Curve::Linear {
                start: 5,
                cliff: 11,
                end: 10,
            },
            Curve::Linear {
                start: 5,
                cliff: 5,
                end: 5,
            },
            Curve::Milestones { amounts: vec![] },
            Curve::Milestones {
                amounts: vec![0, 60],
            },
            Curve::Milestones {
                amounts: vec![10, 20],
            },
            Curve::Milestones {
                amounts: vec![1; 65],
            },
        ] {
            assert_eq!(params(curve, 60).validate(), Err(Error::InvalidParams));
        }
        assert_eq!(
            params(
                Curve::Linear {
                    start: 0,
                    cliff: 0,
                    end: 1
                },
                0
            )
            .validate(),
            Err(Error::InvalidParams)
        );
    }

    #[test]
    fn selectors_match_their_derivation() {
        let p = params(Curve::Milestones { amounts: vec![1] }, 1);
        for e in [
            Event::ScheduleCreated {
                schedule: id(0),
                creator: id(0),
                params: p,
            },
            Event::Claimed {
                schedule: id(0),
                beneficiary: id(0),
                to: id(0),
                amount: 0,
                at: 0,
            },
            Event::Cancelled {
                schedule: id(0),
                refunded: 0,
                vested: 0,
            },
            Event::MadeIrrevocable { schedule: id(0) },
            Event::MilestoneSignalled {
                schedule: id(0),
                index: 0,
                amount: 0,
            },
            Event::BeneficiaryTransferred {
                schedule: id(0),
                from: id(0),
                to: id(0),
            },
        ] {
            let h = Sha256::digest(format!("vesting::{}", e.name()));
            assert_eq!(e.selector(), h[..8], "{}", e.name());
            assert_eq!(Event::from_program_event(&e.to_program_event()), Some(e));
        }
    }

    #[test]
    fn exit_codes_round_trip() {
        for e in Error::ALL {
            assert_eq!(Error::from_exit(e as u32), Some(e));
        }
        assert_eq!(Error::from_exit(0), None);
    }
}
