# LEZ Vesting

Token vesting for the Logos Execution Zone (LEZ): cliff + linear, fully linear and milestone schedules, with claims to a public account or to a private account. Prototype for [RFP-017](https://github.com/logos-co/rfp/blob/master/RFPs/RFP-017-token-vesting.md).

## Status

- Built against LEZ `v0.4.1`. Runs on the LEZ executor, on a local standalone LEZ sequencer and on the public Logos testnet (deployed 2026-12-17, full lifecycle with a real-proof private claim, see "Public testnet" below). Not audited.
- A schedule escrows the native LEZ token or a fungible token of the `logos-blockchain/lez-programs` token program (its actor-model port from the unreleased branch `lez-v0.4.x/lez-core-pin`, commit `b6a47a1`, vendored under `vendor/lez-programs-token`). The creator picks the token program; nothing restricts that choice yet ([docs/DESIGN.md](docs/DESIGN.md), "Escrow and LP-0013").
- Claims to a private account work in two variants, on the executor (also with real proofs) and on a standalone sequencer with fees (dev-mode proofs, and one run with real proofs). Token schedules cannot be claimed privately yet.
- The mini-app in `miniapp/` runs on a mock backend. It has not been loaded in Basecamp.
- CI (`.github/workflows/ci.yml`) runs on every push to any branch and on pull requests.

Design, event schema, error codes and measurements: [docs/DESIGN.md](docs/DESIGN.md).

## Public testnet

Deployed on 2026-12-17 to https://testnet.lez.logos.co by `scripts/testnet-demo.sh` (vesting ImageID `23005e8c…d604`, Docker build, as in DESIGN.md; token program: Logos's `FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y`). The run funded two fresh keys, deployed the program, created a native and a token schedule, claimed both, made a private claim with a real proof (prove + send 271 s), and cancelled the native schedule. Wall time 27 min. Transcript: [evidence/testnet-2026-12-17-transcript.txt](evidence/testnet-2026-12-17-transcript.txt) (the local wallet path in it was later shortened to `wallet`; nothing else changed).

| | id | explorer |
|---|---|---|
| vesting program | `CqqBjcBi8RaqZ6pCL7NXxPhmoRbGWx242cUwCZFtqfXn` | [account](https://explorer.testnet.lez.logos.co/account/CqqBjcBi8RaqZ6pCL7NXxPhmoRbGWx242cUwCZFtqfXn) |
| native schedule (cancelled) | `HfvrVteF7hVMCo5k5Jy3xxdMnLRm4XDusuSgtinPWDfj` | [account](https://explorer.testnet.lez.logos.co/account/HfvrVteF7hVMCo5k5Jy3xxdMnLRm4XDusuSgtinPWDfj) |
| token schedule | `3d4WyGanzVLB3gHytLVVdwhAGZwDvFevGKTHv6gA9ioZ` | [account](https://explorer.testnet.lez.logos.co/account/3d4WyGanzVLB3gHytLVVdwhAGZwDvFevGKTHv6gA9ioZ) |
| private claim tx | `b03b91fd…a898` | [tx](https://explorer.testnet.lez.logos.co/transaction/b03b91fd70d618d5bd113ffaef5b94c660516504982064fb87a498102b51a898) |

Note: as of 2026-12-18 the testnet explorer shows no blocks; the links above are where these accounts and transactions appear once it serves data. The same data is available from the sequencer RPC, for example:

```
curl -s -X POST https://testnet.lez.logos.co -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"getTransactionReceipt","params":{"tx_hash":"b03b91fd70d618d5bd113ffaef5b94c660516504982064fb87a498102b51a898"}}'
```

## Layout

- `crates/vesting`: formats and schedule math (`lib.rs`), the guest handler (`program.rs`, feature `guest`), transaction builders (`host.rs`).
- `crates/sdk`: client side of claims to a private account (recipient key material, aliases, the target check).
- `crates/methods`: builds the guests (`VESTING_ELF`, `VESTING_ID`; `TOKEN_ELF` for tests).
- `crates/tests`: the program on the LEZ executor: `tests/vesting.rs`, `tests/private.rs`, `tests/token.rs`.
- `crates/lez-client`: reads state, simulates, signs and submits transactions to a LEZ sequencer through the LEZ wallet library.
- `crates/cli`: the `vest` binary and the local end-to-end run.
- `idl/`: SPEL-format IDL generated from the Rust types (`gen_idl.py`, `vesting.idl.json`).
- `miniapp/`: Logos mini-app (QML); `logos-repo.json` is its catalogue descriptor.
- `vendor/lez-programs-token`: the token program used by the token tests (MIT, see its `NOTICE`).
- `evidence/`: logs of the runs quoted in the docs.

## Prerequisites

The Rust toolchain in `rust-toolchain.toml` (1.98.1) and the RISC0 toolchain (`rzup install rust 1.97.0`, `cpp 2024.1.5`, `cargo-risczero 3.1.0`, `r0vm 3.1.0`). On macOS only, the cc crate needs the RISC0 cross archiver:

```
export AR_riscv32im_risc0_zkvm_elf=$HOME/.risc0/toolchains/v2024.1.5-cpp-aarch64-apple-darwin/riscv32im-osx-arm64/bin/riscv32-unknown-elf-ar
```

The sequencer runs need a LEZ checkout with the standalone sequencer built:

```
git init lez
git -C lez fetch --depth 1 https://github.com/logos-blockchain/logos-execution-zone 347821138182b9daf09b5a8472ef003d959f51b2
git -C lez checkout --detach FETCH_HEAD
(cd lez && cargo build --release --features standalone -p sequencer_service)
```

`scripts/testnet-demo.sh` also needs the LEZ v0.4.1 `wallet` binary from the same checkout, `(cd lez && cargo build --release -p wallet)` (pass it as `WALLET_BIN=lez/target/release/wallet` or put it on `PATH`), and a wallet home (`LEE_WALLET_HOME_DIR`) whose `wallet_config.json` points at the network and waits long enough for a block; the script header lists the poll settings.

## Tests

```
cargo test -p vesting -p vesting-sdk                                             # schedule math, formats, selectors, private-target check
RISC0_DEV_MODE=1 cargo test -p vesting-tests --release -- --nocapture            # the guest on the LEZ executor; prints cycles and the batch maximums
python3 idl/gen_idl.py --check                                                   # IDL matches the Rust types
cargo build --release -p cli
RISC0_DEV_MODE=1 VEST_LEZ_VENDOR=lez ./target/release/vest e2e --local           # fresh standalone sequencer, full lifecycle
RISC0_USE_DOCKER=1 cargo run --release --locked -p methods --example image_ids   # reproducible guest build, prints the ImageID
```

Without `RISC0_DEV_MODE` the private-claim tests produce real proofs (timings measured at 6aaabe5: about 3 and 5 minutes and up to 8.2 GB on an Apple M2 Max; use `--test-threads=1`). The two batch tests take about 2.5 and 3.5 minutes (measured at 6aaabe5).

`vest e2e --local` starts the sequencer with the environment it was given. Without `RISC0_DEV_MODE`, neither the client nor the sequencer runs in dev mode: the three private steps carry real proofs and the sequencer verifies them. One such run, measured at 6aaabe5 (not re-run at v0.4.1), is in [evidence/e2e-real-proofs.log](evidence/e2e-real-proofs.log) (Apple M2 Max, CPU only; 41 steps, 673 s, peak 7.6 GB): claim into the beneficiary's own private account 162.4 s to prove and send, fee_base 5,406,656; claim to another private account 155.9 s, fee_base 5,424,200; receipt by the owner 265.6 s, fee_base 5,170,232.

`vest e2e --local` covers: deploy; create (linear, milestones, a batch); a claim before the cliff, refused with the next unlock time; claim to a public account; milestone signal and claim; cancel with refund and the claim of the vested remainder; make-irrevocable; transfer of the beneficiary; the pre-claim dry run; a claim into the beneficiary's own private account; a claim to another private account and its receipt by the owner; token schedules (create, batch, claim, cancel).

## Using the CLI

`vest` talks to a LEZ sequencer. Environment:

- `VEST_SEQUENCER`: sequencer RPC URL (default `http://127.0.0.1:3040`).
- `VEST_KEY`: hex secret key of the signer. Keys are read from the environment only, never printed or written.
- `VEST_PAYER_KEY`: optional second key that pays the fee.
- `VEST_PROGRAM`: address of the deployed vesting program.
- `VEST_PRIVATE_KEY`: hex secret spending key of a private account, for the private-claim commands.
- `VEST_TOKEN_PROGRAM`: address of the token program, for token schedules.

Times are LEZ timestamps in milliseconds, or `+<n>s|m|h|d` from the latest block's timestamp.

1. **Deploy.** `vest deploy` deploys the guest and prints the program address. Set `VEST_PROGRAM` to it. There is no fixed program address: the address is chosen at deployment. The public testnet deployment of 2026-12-17 is listed under "Public testnet" above. `vest image-id` prints the ImageID of the guest the binary deploys; only a `RISC0_USE_DOCKER=1` build reproduces the published ImageID.
2. **Create a schedule** (as the creator). The schedule address is printed.
   ```
   vest create --beneficiary <account> --total 4000000 --start +0s --cliff +365d --end +1460d
   vest create --beneficiary <account> --total 600 --milestones 100,200,300
   ```
   A schedule is cancelable unless `--non-cancelable` is given. Add `--transferable`, `--cancel-authority <account>`, `--milestone-authority <account>` or `--salt <n>` as needed. The total moves from the creator into the schedule account in the same transaction.
3. **Inspect.** `vest show --schedule <schedule>` prints the schedule, its asset, the escrow balance, the amount claimable now and the next unlock.
4. **Claim** (as the beneficiary).
   ```
   vest claim --schedule <schedule> --to <account>
   vest claim --schedule <schedule> --to-pk <initial key, 33 bytes hex>          # a recipient account that does not exist on chain yet
   vest claim --schedule <schedule> --to <account> --dry-run     # claimable now, fee estimate, whether the payer can cover it; sends nothing
   ```
   `--to-pk` takes the recipient's 33-byte initial key (hex), which the recipient prints with `vest whoami` (line `initial-key`). If nothing is claimable, the command prints the reason and the next unlock time and exits with 1.
5. **Claim to a private account.**
   ```
   vest claim --schedule <schedule> --private-own                # into the beneficiary's own private account, one transaction
   vest private-address                                          # the owner of a private account prints the keys to hand out
   vest claim --schedule <schedule> --private-to <npk> <vpk>     # to someone's private account
   vest receive                                                  # the owner collects what was claimed to them
   ```
   An observer sees the schedule, the beneficiary, the amount and a one-time alias, not the private account. `vest receive` pays its fee out of the received amount.
6. **Signal a milestone** (as the milestone authority). `vest signal --schedule <schedule> --index 1`
7. **Cancel** (as the cancel authority). `vest cancel --schedule <schedule> [--not-after <time>]` returns the unvested part to the creator. What vested stays claimable by the beneficiary. The refund is what is unvested at `not_after`, and the transaction is valid only in blocks up to that time: the default is the latest block's timestamp plus 5 minutes on a remote sequencer (2 minutes on a local one), so the beneficiary keeps what vests in that window. A later `--not-after` hands the beneficiary more; one earlier than the block the cancel lands in is refused. Before sending, the command prints the `not_after` it uses and the amount it will refund. If no block arrives by then (remote blocks can be minutes apart), the cancel lands reverted and still pays its fee; run it again. `vest make-irrevocable --schedule <schedule>` gives up cancellation for good.
8. **Transfer the position** (as the beneficiary, only for a schedule created with `--transferable`). `vest transfer-beneficiary --schedule <schedule> --to <account>`
9. **Token schedules.** `vest create ... --token-program <program> --token-definition <definition>` escrows a token instead of the native token; claim, cancel and show then work on the token. A recipient needs a holding of that token first (`vest token init-holding --definition <definition>`). For a local run, `vest token deploy` and `vest token new --name <name> --supply <n>` set up a token program and a token.

Every transaction is simulated before it is sent, so a refusal by the program costs nothing and is reported with its error name and message.

## Mini-app

See [miniapp/](miniapp/). The views (recipient, creator, claim dialog with the pre-claim summary and the privacy disclosure) run against a mock backend in `miniapp/vesting-ui/src/qml/VestingBackend.js`; they do not call the chain yet.

## Licence

See [LICENSE](LICENSE). The repository is shared for the evaluation of Protofire's RFP-017 proposal; on award the code is released under MIT and Apache-2.0. `vendor/lez-programs-token` keeps its own MIT licence.
