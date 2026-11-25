# LEZ Vesting mini-app (skeleton)

Logos Basecamp UI module for the privacy-preserving token-vesting program on LEZ (RFP-017, Usability 2, 4, 5, 7 and "+ Privacy").

**Status: skeleton on a MOCK backend. No chain calls are made. It has not been loaded in Basecamp.**
The UI shows a "MOCK DATA" banner at all times.

## Layout

```
miniapp/
  vesting-ui/                the ui_qml module (same shape as lez-faucet's faucet-ui/)
    metadata.json            type "ui_qml", view "qml/Main.qml"
    flake.nix                logos-module-builder mkLogosQmlModule
    src/icons/icon.png       256x256 PNG (LGX packaging requires exactly that size)
    src/qml/
      Main.qml               entry: mock banner, "acting as" switch, Recipient / Creator tabs
      RecipientView.qml      positions, claim, transfer
      ClaimDialog.qml        destination, pre-claim summary, privacy disclosure, gas + private-account checks
      CreatorView.qml        schedule list, cancel, make irrevocable, signal milestone, transfer
      CreateScheduleForm.qml all create parameters
      ConfirmDialog.qml TransferDialog.qml Notice.qml qmldir
      VestingBackend.js      THE ONLY backend interface (mock today)
      VestingMath.js         vesting math (integer) and formatting helpers
    tests/
      vesting_math.test.js   node self-check: math + mock backend rules (19 checks)
      smoke.qml              qml-runtime load check
```

## Backend interface (`VestingBackend.js`)

Names follow the vesting SDK surface as relayed by the project lead (not read from SDK source: none exists in this repo yet).

| Writes | Reads |
|---|---|
| `create(paramsList)` (batch; one schedule = list of one) | `listPositions(beneficiary)`, `listCreated(creator)` |
| `claim(schedule, to, now)` (valid only if chain time >= now) | `claimable(schedule, now)`, `chainTime()` |
| `cancel(schedule, notAfter)` (valid only if chain time <= notAfter) | `estimateClaimFee(schedule, destKind)`, `gasBalance(account)` |
| `makeIrrevocable(schedule)`, `signalMilestone(schedule, index)` | `isPrivateAccount(id)`, `validatePrivateTarget(id)` |
| `transferBeneficiary(schedule, to)` | |

`Params { beneficiary, total, curve: Linear{start, cliff, end} | Milestones{amounts}, cancelable, transferable, cancelAuthority?, milestoneAuthority?, salt }`. Fully linear is Linear with cliff == start. The prototype asset is native LEZ only; token-program assets are planned (the form shows a fixed "Native LEZ" label).

All results are `{ok: true, value}` or `{ok: false, code, message, data}`. Error codes (`ERR`), event names (`EVENTS`, 6 entries) and user-facing messages (`MESSAGES`) each live in one map at the top of the file; the names are mock names and are meant to be renamed there once the program's real names are known.

Because `claim` takes only `to`, the private path is guarded in the UI: `ClaimDialog` calls `validatePrivateTarget` and shows `NOT_PRIVATE_ACCOUNT` before submitting. Whether the SDK performs this check itself (RFP "+ Privacy" 3) is not something this mock can show.

## Local checks (no Nix or Qt needed for the first)

```bash
cd miniapp/vesting-ui
node tests/vesting_math.test.js                     # math + backend rules
QT_QPA_PLATFORM=offscreen qml tests/smoke.qml       # needs a Qt 6 qml runtime; prints "SMOKE OK"
qmllint src/qml/*.qml                               # needs Qt 6 declarative tools
```

Edit-and-reload with Basecamp (from the Logos docs, untested here): `nix build .#ui-dev && ./result/bin/run-logos-standalone-ui` from `vesting-ui/`.

## Build

The flake is a git flake: new files must be `git add`-ed before `nix build` sees them.

```bash
cd miniapp/vesting-ui
nix build .#default                  # lib/: metadata.json, qml/, src/icons/icon.png
nix build .#lgx                      # dev package (needs the Nix store at runtime)
nix build .#lgx-portable             # portable package for end users
nix run .                            # runs the module in Basecamp's standalone mode
```

On a machine without Nix, the build also runs in Docker (`nixos/nix`; set `build-users-group =` in NIX_CONFIG or the build fails with "group 'nixbld' does not exist").

## Load in Basecamp

Confirmed ways (documentation only; none was run against a Basecamp instance):

1. Local package: build `.lgx`, then Basecamp sidebar > Package Manager > Install Local Package (logos-docs, install-and-load-module-in-basecamp.md). Restart Basecamp after installing (lez-faucet docs/community-install.md).
2. Git repo as a catalogue, the lez-faucet way: Settings > Repositories > add `https://raw.githubusercontent.com/<owner>/lez-vesting/main/logos-repo.json`. `logos-repo.json` is at the repository root. This path also needs a release workflow that publishes `index.json` to a release named `index`; lez-faucet has `.github/workflows/rebuild-index.yml` and `release-*.yml` for that, **not copied here**, so the catalogue path does not work yet.
3. Developer run: `nix run github:<owner>/lez-vesting?dir=miniapp/vesting-ui` (standard flake syntax; not tried).

Whether RFP-017's "loadable in Basecamp via git repo" means 2 or 3 is not stated in anything I read.

## Real vs mock

| Part | State |
|---|---|
| `metadata.json`, `flake.nix`, directory layout, `.lgx` build | real; builds in Docker (see log) |
| QML views, claim/cancel/create flows, privacy disclosure, error display | real UI code |
| Vesting math (cliff+linear, linear, milestones, cancel freeze, integer arithmetic) | real, in `VestingMath.js`; limited to amounts < 2^53 (QML's JS engine has no BigInt) |
| All state, accounts, gas balances, fees, private-account rule (`priv_` prefix), clock, batch limit (8) | **mock** |
| Calls to a vesting core module / SDK | **absent**; `vesting_module` does not exist yet |

### Swapping the mock for the real module

Only `VestingBackend.js` changes. The format-confirmed options are in its header comment. Per the builder's own skill doc, `logos.callModuleAsync` from a QML-only module is deprecated ("QML will lose core access in the next breaking release"); the recommended shape is a view with a `.rep` backend (`"backend": "module"`) or a view plugin over a core module like lez-faucet's `lez_faucet_ui` over `lez_faucet`. That means adding C++ (`src/*.cpp`, `.rep`, `CMakeLists.txt`) and `"dependencies": ["vesting_module"]` plus a matching flake input; none of that is in this skeleton. Real calls are asynchronous (`logos.watch(...)`), so the views would need to handle pending results; the mock answers synchronously.

## Format sources

Read via `gh api` on 2026-11-25. Commit = default-branch HEAD at read time.

| Source | Commit | Used for |
|---|---|---|
| https://github.com/logos-co/logos-module-builder `templates/ui-qml/{metadata.json,flake.nix,Main.qml}` | c1572d8fab858151e2547c752a856dc96215c290 (2026-11-24) | minimal ui_qml module: `type: "ui_qml"`, `view`, `icon`, `dependencies`, `mkLogosQmlModule` |
| same repo `skills/create-qml-module.md` | same | QML-only vs backend modules, `logos` bridge, deprecation of QML-side core calls, `nix run`, `ui-dev` |
| same repo `lib/mkLogosQmlModule.nix` | same | view dir handling (copies `src/<viewDir>` or `<viewDir>`; author `qmldir` is kept; icon copied to `lib/<icon>`; outputs `default`, `lgx`, `lgx-portable`, `ui-dev`) |
| same repo `templates/ui-qml-backend/{metadata.json,src/qml/Main.qml,src/ui_example.rep}` | same | `"backend": "module"`, `logos.module("name")` typed replica, `logos.watch` |
| https://github.com/logos-co/lez-faucet `logos-repo.json`, `faucet-ui/{metadata.json,flake.nix,ATTRIBUTION.md}`, `faucet-ui/src/FaucetBackend.rep`, `docs/community-install.md` | 37c2ccb1b3aeca75bbba2ebccdee40f5d539e3fd (2026-10-26) | reference mini-app layout, `interface: "universal"`, `nix-bundle-lgx` input and `app` alias in flake, catalogue descriptor, install steps |
| https://github.com/logos-co/logos-tutorial `outputs/tutorial-qml-ui-app.md`, `outputs/tutorial-lgx-packages.md` | f3fc2880f445fc0459dd02f26901193bfb6424d8 (2026-11-24) | `logos.callModule`, metadata fields, 256x256 icon rule, lgx packaging |
| https://github.com/logos-co/logos-basecamp `README.md` | 24a2348329f4502d3443ee59659a993f1eb9509f 2026-11-25T16:42:22Z | `nix run .#dev`, `--module`, local-vs-portable packages |
| https://github.com/logos-co/logos-docs `docs/basecamp/install-and-load-module-in-basecamp.md` | 26ebfbbf59d4f2c115be08463df84c71a96e4b6f (2026-11-24) | install from catalogue or local .lgx; apps appear in sidebar |
| https://github.com/logos-co/logos-bitcoin-wallet-ui `metadata.json`, `flake.nix` | a1aa335e1e09bd702439b7271f880b7a61216e1d (2026-11-09) | a shipped ui_qml module for comparison only |

### Not confirmed

- Whether Basecamp renders plain `QtQuick.Controls` views acceptably. Every Logos example imports `Logos.Theme`, `Logos.Controls`, `Logos.Layouts` (provided by the host); this skeleton deliberately does not, so it can run under a bare Qt runtime. Restyling onto the design system is a view-only change.
- The `qmldir` module name (`com.logos.module.vesting_ui`) mirrors what the builder auto-generates; I supplied it because the QML files import each other as types.
- `vesting_module` / SDK method names, argument encodings, the 11 error codes and 6 events of the real program.
- How RFP "loadable via git repo" is meant to be satisfied (see above).
- The exact `logos.watch`/replica semantics for a real vesting backend; only the template usage was read.

## Verification log

Run 2026-11-25 on macOS (Apple Silicon). Host has no qmllint/qml/qmltestrunner/nix; Docker 29.9.3 is present. Qt tools ran inside throwaway `ubuntu:24.04` containers (Qt 6.4 from apt, source mounted read-only), Nix inside `nixos/nix:latest` on a copy of `vesting-ui/` in a scratch directory (git-initialised there, not in this repo). Nothing was installed on the host.

| Check | Command | Result |
|---|---|---|
| Math + mock backend rules | `node tests/vesting_math.test.js` | pass: 19 checks passed |
| qmllint, all QML | `qmllint src/qml/*.qml` (Qt 6.4, container) | pass with 6 warnings, no errors: "Unqualified access" for `root`/dialog ids used from Repeater delegates (CreatorView.qml 131,139,144,149; RecipientView.qml 102,107). Left as is; the ids resolve at runtime. |
| Load Main.qml + exercise ClaimDialog | `QT_QPA_PLATFORM=offscreen qml tests/smoke.qml` (container) | pass: `SMOKE OK: Main.qml loaded; low-gas claim rejected, state unchanged`, exit 0, no TypeError/ReferenceError in output |
| Run Main.qml directly | `QT_QPA_PLATFORM=offscreen timeout 5 qml src/qml/Main.qml` | pass: stays up until timeout (exit 124), no errors printed |
| Nix build of the module | `nix build .#default` (container, scratch copy) | pass: lib/ has metadata.json, qml/*, src/icons/icon.png; "Author-provided qmldir at qml/qmldir preserved" |
| LGX package | `nix build .#lgx` | pass: `logos-vesting_ui-module.lgx` 14121 bytes, variant linux-arm64-dev |
| Portable LGX, darwin variants | `nix build .#lgx-portable` | not verified: not run (Docker builds linux only; macOS variant needs a macOS Nix) |
| Load in Basecamp | n/a | not verified: Basecamp was not available or started; nothing here was loaded in Basecamp |
| Screenshots / visual check | n/a | not verified: offscreen runs only, no rendering was inspected |

Not covered by any check: the views' pixel layout, dialogs' real interaction (clicks were not simulated except calling `submit()`), `logos` bridge behaviour.

