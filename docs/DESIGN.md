# Design

Status: prototype on LEZ `6aaabe5` (v0.4.0-rc3 plus the risc0 3.1.0 bump). Not audited. Not deployed on a public testnet.

## Accounts

There is one guest program and no program-wide state.

- **Schedule**: a public PDA of the program, seed `sha256("vesting/schedule/v1" || creator || salt_le_u64)`. The account holds two things: the schedule state (the program's actor state, `vesting::Schedule`) and the escrow (the account's own native balance, or its holding under a token program; see `Asset`).
- **Seat**: the actor of a user's own account under the program. A user signs a transaction to their seat; the seat forwards the message to the schedule. The schedule accepts messages only from actors of this program and treats the sending account as the caller. A message sent straight to a schedule account is refused, because a PDA has no key and nobody is authenticated.

Two claims on different schedules touch disjoint accounts (`claims_on_independent_schedules_in_one_block_do_not_interfere`).

## Escrow and LP-0013

The RFP text names LP-0013 (token transfer authorities) as a hard dependency. The prototype does not use it.

What works today, on `6aaabe5`:

- The asset is chosen per schedule (`Params.asset`, stored in `Schedule.asset`): `Native` (the native LEZ token) or `Token { program, definition }`, a fungible token of the `logos-blockchain/lez-programs` token program (actor-model port, branch `refactor/lez-v0.4.x`, vendored for tests under `vendor/lez-programs-token`).
- `Create` moves `total` from the creator's native balance to the schedule account in the same transaction that writes the schedule. The creator's signature on the transaction authorizes the debit. If the creator cannot pay for every item, the whole transaction fails (`create_fails_whole_when_the_creator_cannot_fund_it`).
- Payouts (claim, cancellation refund) use `lee_core::native_token::custody_transfer` with the schedule's PDA seed. Only this program can produce that seed for that account, so only this program moves the escrow.
- Token escrow: the schedule account's actor under the token program. `Create` sends `InitializeHolding` to it with the schedule's PDA seed, then `Transfer { to: schedule, amount: total }` to the creator's own token actor (authorized by the creator's signature). Payouts send `Transfer` to the schedule's token actor with the PDA seed. `program.rs::payout` is the one place that picks native or token. Tests: `crates/tests/tests/token.rs`.
- A token transfer or refund destination must already have a holding of the same definition. Otherwise the token program refuses, the whole transaction fails and nothing changes.
- One `Create` names one asset. A `Create` whose items name different assets is refused (`one_create_cannot_mix_assets`).

Trust in the token program. The creator names the token program and the definition, and nothing in the program restricts that choice yet. A token schedule is as trustworthy as the token program it names:

- With an honest token program, the escrow is exactly `total` of the stated definition, only the vesting program can move it, and only by a claim or a cancellation refund. Each payout either completes or changes nothing.
- With a dishonest token program, the beneficiary can lose the whole schedule: the program can pretend it was funded and withhold or redirect payouts. It gains no authority over vesting state, over other schedules or over other users.
- A creator who names a dishonest token program signs a transaction that runs that program with the authority of the creator's account. It can take whatever of the creator's assets that transaction declares. On a sequencer this includes the native balance that pays the fee.

So a client must show the token program and definition, and a user should accept only the canonical token program. An allowlist of token programs enforced by the vesting program is not implemented.

What is not in the prototype:

- Private claims of token schedules. `6aaabe5` ships no general token program; the token program used here is from an unreleased branch.

## Time

The program does not read the clock program. The caller states a timestamp and the program pins it with a LEZ timestamp validity window:

- `Claim { now }` computes the vested amount at `now` and is valid only in blocks with timestamp >= `now`. A claim can therefore never pay more than has vested at the block it lands in. A claim that states a future time is not valid yet and changes nothing; the same transaction becomes valid when the chain reaches that time (`a_claim_stating_a_future_time_is_not_valid_yet_and_changes_nothing`).
- `Cancel { not_after }` computes the vested amount at `not_after` and is valid only in blocks with timestamp <= `not_after`. The beneficiary keeps at least what had vested at the block the cancellation lands in; a cancellation computed for an earlier time is refused (`cancel_returns_the_unvested_part_and_the_vested_part_stays_claimable`). A client passes the current chain time plus the delay it tolerates; the beneficiary keeps what vests during that slack.

Why not a clock read: the clock answers with a message to the reader, which costs a second handler run and an intermediate state per operation, and a private transaction that reads the clock expires as soon as the rounded value changes. The window is checked by the same chain timestamp, costs nothing in the guest and works the same in public and privacy-preserving transactions.

Milestone schedules and cancelled schedules do not depend on time and set no window.

All timestamps are milliseconds.

## Claiming to a private account

Two variants work, on the executor (`crates/tests/tests/private.rs`, no fees; dev-mode proofs in CI, and both were run once with real proofs, below) and on a sequencer through the CLI (further below). Neither needed a change to the program: `Claim { to }` is the same message as on the public path.

1. **Any private account** (`claim_to_a_private_account_pays_an_alias_and_the_owner_receives_it_privately`). The owner of the private account gives the beneficiary their nullifier public key and viewing public key. The beneficiary signs a privacy-preserving transaction with a public root: the usual claim with `to` set to a fresh alias (blinded address) of the private account, plus a recovery binding that only the owner can open. The escrow is debited and the schedule updated in that transaction. The credit is published to the alias. The owner later moves it into the private account with a transaction that has no public part. A second claim to a fresh alias lands in the same private account (`a_second_private_claim_lands_in_the_same_private_account`).
2. **The beneficiary's own private account, one transaction** (`one_transaction_claim_into_the_beneficiarys_own_private_account`). The private account is a witness of the claim transaction and the credit is applied inside it. Nothing is left pending. This needs the private account's keys at claim time, so it fits only when the beneficiary owns the private account.

What an observer sees in a private claim: the schedule, the beneficiary's public account and signature, the amount, and (variant 1) the alias. The tests scan the claim transaction, the receiving transaction and every publication for the private account id, the nullifier public key and the viewing public key, and find none of them.

A claim to a private account id that has no binding is refused; the schedule and the escrow do not change and the full amount stays claimable (`a_claim_to_an_unbound_private_address_is_refused_and_keeps_the_tokens_claimable`). The client-side check takes recipient key material, not an account id, so an arbitrary address cannot reach the private path; it refuses an unblinded target, an alias that is already bound and an address held by a public account (`the_private_target_check_refuses_a_raw_or_reused_address`).

Real proofs (risc0 3.1.0, CPU proving on an Apple M2 Max, the final program, logs in `evidence/`):

| Test | What is proven | Wall time | Peak memory | Transaction size |
|---|---|---|---|---|
| `one_transaction_claim_into_the_beneficiarys_own_private_account` | one claim transaction | 176 s | 6.0 GB | 225,108 bytes |
| `claim_to_a_private_account_pays_an_alias_and_the_owner_receives_it_privately` | the claim transaction and the receiving transaction | 284 s | 8.2 GB | 224,869 bytes (claim) |

Earlier runs of the same tests on the same machine, with other builds running at the same time, took 206 to 226 s and 290 to 383 s.

On a sequencer (standalone LEZ sequencer, fees charged, dev-mode proofs; `vest e2e --local`): both variants run through the CLI. The same run was also done once with dev mode off on both the client and the sequencer (`evidence/e2e-real-proofs.log`).

- `vest claim --private-own` is variant 2. The beneficiary's public key signs and pays the fee. The run checks that the escrow dropped by the claimable amount, that the schedule recorded it, that the beneficiary paid exactly the fee in the receipt, and that the private balance is in the owner's wallet state and committed on chain.
- `vest claim --private-to <npk> <vpk>` and `vest receive` are variant 1. The receiving transaction pays its fee inside the proof, out of the credit, so a credit smaller than that fee cannot be collected.
- Before any private claim is proven or sent, `vesting_sdk::check_private_target` checks the alias against the sequencer.

Not done yet:

- A byte scan for leaks on the sequencer path. It exists only in the executor tests.
- Real proofs on a sequencer. Real proofs were run on the executor only.
- Padding of the receiving transaction. The time between a claim and the receiving transaction can also link them.
- Private claims of token schedules.
- The executor tests use their own copy of the private-claim builders (`crates/tests/src/private.rs`); the CLI uses `crates/sdk`.

## Operations

| Message | Signer | Effect |
|---|---|---|
| `Create(Vec<Params>)` | creator | Funds and creates one schedule per item. Batch creation is this message with several items. |
| `Claim { schedule, to, now }` | beneficiary | Pays everything vested and unclaimed at `now` to `to`. |
| `Cancel { schedule, not_after }` | cancel authority | Returns the unvested part to the creator. What vested stays claimable. |
| `MakeIrrevocable { schedule }` | cancel authority | Gives up cancellation. One way. |
| `SignalMilestone { schedule, index }` | milestone authority | Unlocks tranche `index`. A second signal for the same index fails with `AlreadySignalled`. |
| `TransferBeneficiary { schedule, to }` | beneficiary | Only if the schedule was created `transferable`. |

`cancelable` and `transferable` are set in `Params`. `transferable` never changes. `cancelable` only ever goes from true to false. The cancel authority and the milestone authority default to the creator and can be set to other accounts at creation.

Every operation is one transaction. A failed transaction changes no state: the guest exits with an error code before any response is committed, or the transaction is not valid in the block.

## Schedule types

- **Cliff + linear**: `Curve::Linear { start, cliff, end }`. Nothing before `cliff`; at `cliff` the amount accrued since `start` unlocks at once; then linear until `end`.
- **Fully linear**: the same with `cliff == start`.
- **Milestones**: `Curve::Milestones { amounts }`, 1 to 64 tranches that sum to `total`.

## Events

One event per state transition, emitted with the LEZ event mechanism (`Response::event`, LP-0012).

`ProgramEvent.selector` is the first 8 bytes of `sha256("vesting::<Variant>")`. `ProgramEvent.data` is `borsh(vesting::Event)`: a one-byte variant index, then the fields in order. `AccountId` is 32 bytes, integers are little-endian.

| # | Variant | Selector | Fields |
|---|---|---|---|
| 0 | `ScheduleCreated` | `68ee839f2ce9efac` | schedule, creator, params: `Params` |
| 1 | `Claimed` | `aa25b4641ce8cb29` | schedule, beneficiary, to, amount: u128, at: u64 |
| 2 | `Cancelled` | `fee82a2f47263d1f` | schedule, refunded: u128, vested: u128 |
| 3 | `MadeIrrevocable` | `b1ee48fe41415029` | schedule |
| 4 | `MilestoneSignalled` | `0882439381b3eec9` | schedule, index: u8, amount: u128 |
| 5 | `BeneficiaryTransferred` | `3edd69d43332bdb2` | schedule, from, to |

The machine-readable schema is `idl/vesting.idl.json`; `python3 idl/gen_idl.py --check` fails if it drifts from the Rust types or if a selector does not match its derivation.

## Errors

The guest exits with one of these codes (`vesting::Error`); the client maps the code to the message.

| Code | Name | Meaning |
|---|---|---|
| 1 | Malformed | The message does not decode or was sent to the wrong account. |
| 2 | Unauthorized | The signer is not allowed to do this on this schedule. |
| 3 | AlreadyExists | A schedule with this creator and salt exists. |
| 4 | NotFound | No schedule at this address. |
| 5 | NothingClaimable | Nothing is claimable yet. The client adds the next unlock time (`Schedule::next_unlock`). |
| 6 | NotCancelable | Created or made irrevocable, or already cancelled. |
| 7 | NotTransferable | The schedule was created non-transferable. |
| 8 | AlreadySignalled | This milestone was already signalled. |
| 9 | NoSuchMilestone | No milestone with this index. |
| 10 | InvalidParams | The schedule parameters are not valid. |
| 11 | Cancelled | The schedule was cancelled. |

## Cost and limits

### On the executor

Measured on the LEZ executor (`V03State`, risc0 dev mode, guest built with the local toolchain), by `cargo test -p vesting-tests --release -- --nocapture`.

| Operation | Native: cycles | Native: transaction bytes | Token: cycles | Token: transaction bytes |
|---|---|---|---|---|
| Create, one schedule | 32,027 | 681 | 88,132 | 809 |
| Claim to a public account | 30,742 | 598 | 55,102 | 598 |
| Cancel | 29,379 | 566 | 53,675 | 566 |
| Make irrevocable | 24,086 | | | |
| Signal milestone | 24,810 | | | |
| Transfer beneficiary | 25,588 | | | |

The public part of a private claim costs the same as a public claim (30,742 cycles).

**Batch creation**: at most 398 recipients in one transaction for the native token and 122 for a token. The limit is the per-transaction cycle cap of 10,000,000 (9,915,458 cycles at 398, about 24,900 per recipient; 9,965,951 at 122 token schedules, about 81,700 per recipient), not the transaction size (111,444 and 42,312 bytes). One more recipient makes the whole transaction fail and nothing is created (`batch_create_is_one_transaction_and_its_maximum_is_measured`, `batch_token_create_is_one_transaction_and_its_maximum_is_measured`).

### On a sequencer

From the transaction receipts of `vest e2e --local` (standalone LEZ sequencer at `6aaabe5`, dev-mode proofs, log in `evidence/e2e-local.log`). This is not a public testnet.

| Operation | gas_exec | gas_stor | fee_base |
|---|---|---|---|
| Create, linear | 32,027 | 746 | 262,184 |
| Create, milestones | 32,564 | 758 | 266,576 |
| Create, batch of 3 | 81,821 | 1,304 | 665,000 |
| Claim, linear | 30,232 | 872 | 248,832 |
| Claim, milestone | 29,884 | 839 | 245,784 |
| Signal milestone | 24,634 | 496 | 201,040 |
| Cancel | 28,811 | 631 | 235,536 |
| Make irrevocable | 24,086 | 495 | 196,648 |
| Transfer beneficiary | 25,588 | 703 | 210,328 |
| Claim into own private account | 439,996 | 235,836 | 5,406,656 |
| Claim to an alias of a private account | 441,099 | 236,926 | 5,424,200 |
| Receive (owner of the private account) | 409,764 | 236,515 | 5,170,232 |
| Token: new definition | 20,051 | 696 | 165,976 |
| Token: create, linear | 88,132 | 874 | 712,048 |
| Token: create, batch of 2 | 169,809 | 1,217 | 1,368,208 |
| Token: initialize a recipient holding | 26,892 | 671 | 220,504 |
| Token: claim | 54,592 | 839 | 443,448 |
| Token: cancel | 53,171 | 631 | 430,416 |
| A claim that reverts on chain | 21,826 | 839 | 181,320 |

A private claim costs about 22 times a public one: the sequencer verifies a proof and stores the transaction that carries it. The client simulates every transaction before sending it, so a refusal by the program normally costs nothing; a transaction sent anyway is included, reverted, and pays its fee.

## Reproducible build

`RISC0_USE_DOCKER=1 cargo run --release --locked -p methods --example image_ids` builds the guest with risc0's Docker builder (pinned by digest in `crates/methods/build.rs`) and prints its ImageID. The ELF then does not depend on the host or the checkout path: two builds on an aarch64 Mac, from two different directories, gave the same ImageID. A build on x86_64 Linux has not been compared.

| Guest | ImageID |
|---|---|
| vesting | `67ffcc5e12fc73da8a8a7610fcdc1e3c9f6e3d1e402581d7d803fbedbf9db627` |
