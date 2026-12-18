#!/usr/bin/env bash
# Runbook: the whole vesting lifecycle on a LEZ v0.4.1 network, one command, no prompts, stops on the
# first error. Sends REAL transactions: run it against the public testnet only on purpose.
#
# Steps: fund two fresh demo keys (auth-transfer from the deployer wallet) -> deploy vesting
# (program-loader deploy, via 'vest deploy') -> native schedule (+60 s) -> token definition +
# holdings -> token schedule -> claim -> claim the token -> private claim (real proof) -> cancel.
#
# Env (read, never printed; demo keys are generated in memory and never written):
#   LEE_WALLET_HOME_DIR   deployer wallet home (its config points at the network)          required
#   LEE_WALLET_PASSWORD   its storage password                                              required
#   DEPLOYER_ACCOUNT      the funded account in that wallet, as 'wallet' takes it
#                         (e.g. Public/<base58 id>)                                          required
#   TOKEN_PROGRAM         id of the token program: on the testnet Logos's
#                         FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y; locally your own
#                         'vest token deploy'                                                required
#   VEST_SEQUENCER        RPC url                          (default https://testnet.lez.logos.co)
#   VEST_BIN, WALLET_BIN  binaries      (default target/release/vest, 'wallet' from PATH)
#   DEMO_FUND             native units sent to each demo key (default 25000000: deploy ~2.3M, schedule principal 6M, fees and a private claim ~6M, margin)
#   EVIDENCE_OUT          transcript path (default evidence/testnet-<date>-transcript.txt)
#   EXPLORER              default https://explorer.testnet.lez.logos.co
# The deployer wallet's config must wait long enough for a block (testnet gaps reach 13 min), e.g.
# seq_poll_timeout "60s", seq_tx_poll_max_blocks 30, seq_poll_max_retries 30; the defaults give up after ~1 min.
# RISC0_DEV_MODE must be unset on a remote network (the private claim needs a real proof).
# Expected wall time on the testnet: about 1-1.5 h (about 25 txs at ~60 s blocks with 6-13 min gaps,
# a few minutes of proving, the 60 s vesting wait). Locally: a few minutes.
set -Eeuo pipefail
cd "$(dirname "$0")/.."

: "${LEE_WALLET_HOME_DIR:?}" "${LEE_WALLET_PASSWORD:?}" "${DEPLOYER_ACCOUNT:?}" "${TOKEN_PROGRAM:?}"
export LEE_WALLET_HOME_DIR LEE_WALLET_PASSWORD
export VEST_SEQUENCER="${VEST_SEQUENCER:-https://testnet.lez.logos.co}"
VEST_BIN="${VEST_BIN:-target/release/vest}"
WALLET_BIN="${WALLET_BIN:-wallet}"
DEMO_FUND="${DEMO_FUND:-25000000}"
EXPLORER="${EXPLORER:-https://explorer.testnet.lez.logos.co}"
OUT="${EVIDENCE_OUT:-evidence/testnet-$(date +%F)-transcript.txt}"
case "$VEST_SEQUENCER" in
  *127.0.0.1*|*localhost*) ;;
  *) [ -z "${RISC0_DEV_MODE:-}" ] || { echo "unset RISC0_DEV_MODE for a remote network" >&2; exit 2; } ;;
esac
mkdir -p "$(dirname "$OUT")"
: >"$OUT"

log() { printf '%s\n' "$*" | tee -a "$OUT"; }
# Appends explorer links for every 'tx <hash> block <n>' in the text.
links() {
  local x="${EXPLORER//\//\\/}"
  sed -nE -e 's/.*tx ([0-9a-fA-F]{64}) block ([0-9]+).*/  explorer: '"$x"'\/transaction\/\1  block: '"$x"'\/block\/\2/p' \
    -e 's/^Transaction hash is ([0-9a-fA-F]{64}).*/  explorer: '"$x"'\/transaction\/\1/p'
}
die() { trap - ERR; log "FAILED at: $STEP"; exit 1; }
STEP=start
trap die ERR
# the secrets are never logged: they are replaced by their names in every line written; the
# wallet and vest binaries show as their basenames (no home path in the transcript)
redact() {
  local t="$1" k
  for k in CREATOR_KEY BEN_KEY PRIV_KEY LEE_WALLET_PASSWORD; do [ -z "${!k:-}" ] || t="${t//"${!k}"/<$k>}"; done
  t="${t//"$WALLET_BIN"/${WALLET_BIN##*/}}"
  t="${t//"$VEST_BIN"/${VEST_BIN##*/}}"
  printf '%s' "$t"
}

# run <label> <command...>: logs the command (its env holds the secrets, never shown) and its output.
run() {
  STEP="$1"; shift
  log ""; log "## $STEP  [$(date -u +%FT%TZ)]"; log "$(redact "\$ $*")"
  local out; out="$("$@" 2>&1)" || { log "$(redact "$out")"; die; }
  log "$(redact "$out")"; printf '%s\n' "$out" | links | tee -a "$OUT"
  LAST="$out"
}
field() { printf '%s\n' "$LAST" | sed -nE "s/^$1 ([^ ]+).*/\1/p" | head -1; }
need() { [ -n "$2" ] || { STEP="no '$1' in the last output"; die; }; }

log "# lez-vesting testnet demo  $(date -u +%FT%TZ)"
log "sequencer: $VEST_SEQUENCER  explorer: $EXPLORER  token program: $TOKEN_PROGRAM"

# fresh demo keys, in memory only
CREATOR_KEY="$(openssl rand -hex 32)"; BEN_KEY="$(openssl rand -hex 32)"; PRIV_KEY="$(openssl rand -hex 32)"
vest() { VEST_KEY="$1" VEST_PROGRAM="${PROGRAM:-}" VEST_TOKEN_PROGRAM="$TOKEN_PROGRAM" "$VEST_BIN" "${@:2}"; }
vwho() { VEST_KEY="$1" "$VEST_BIN" whoami; }

run "creator account" vwho "$CREATOR_KEY"; CREATOR="$(field account)"; CREATOR_IK="$(field initial-key)"
run "beneficiary account" vwho "$BEN_KEY"; BEN="$(field account)"; BEN_IK="$(field initial-key)"
need creator "$CREATOR"; need beneficiary "$BEN"

# 1. fund (the wallet blocks until the transfer is included)
run "fund creator" "$WALLET_BIN" auth-transfer send --from "$DEPLOYER_ACCOUNT" --to-initial-key "$CREATOR_IK" --amount "$DEMO_FUND"
run "fund beneficiary" "$WALLET_BIN" auth-transfer send --from "$DEPLOYER_ACCOUNT" --to-initial-key "$BEN_IK" --amount "$DEMO_FUND"

# 2. deploy vesting (immutable program-loader deploy, fee from the creator key); the ImageID of
#    the guest this vest binary deploys goes into the transcript
run "vesting ImageID" "$VEST_BIN" image-id
run "deploy vesting" vest "$CREATOR_KEY" deploy
PROGRAM="$(field program)"; need program "$PROGRAM"

# 3. native schedule, starts 60 s after the latest block
run "create native schedule" vest "$CREATOR_KEY" create --beneficiary "$BEN" --total 6000000 \
  --start +60s --end +1h --salt 1
NATIVE="$(field schedule)"; need schedule "$NATIVE"

# 4. token definition (supply held by the creator) + the beneficiary's holding, on TOKEN_PROGRAM
run "token new definition" vest "$CREATOR_KEY" token new --name DEMO --supply 1000000
DEF="$(field definition)"; need definition "$DEF"
run "token init-holding (beneficiary)" vest "$BEN_KEY" token init-holding --definition "$DEF"

# 5. token schedule
run "create token schedule" vest "$CREATOR_KEY" create --beneficiary "$BEN" --total 600000 \
  --start +60s --end +1h --salt 2 --token-program "$TOKEN_PROGRAM" --token-definition "$DEF"
TOKSCHED="$(field schedule)"; need schedule "$TOKSCHED"

# waits until 'claim --dry-run' reports something claimable (the chain's clock is its latest block)
claimable() {
  STEP="wait claimable $1"
  local i n
  for i in $(seq 1 240); do
    n="$(vest "$BEN_KEY" claim --schedule "$1" --to "$BEN" --dry-run 2>&1 | sed -nE 's/^claimable at [0-9]+: ([0-9]+).*/\1/p' | head -1 || true)"
    [ -n "$n" ] && [ "$n" -gt 0 ] && { log "claimable: $n"; return 0; }
    sleep 15
  done
  die
}

# 6. claim, claim the token
claimable "$NATIVE"
run "claim native" vest "$BEN_KEY" claim --schedule "$NATIVE" --to "$BEN"
claimable "$TOKSCHED"
run "claim token" vest "$BEN_KEY" claim --schedule "$TOKSCHED" --to "$BEN"
run "token balance (beneficiary)" vest "$BEN_KEY" token balance --definition "$DEF"

# 7. private claim of the native schedule into the beneficiary's private account, real proof;
#    the history before the tip holds nothing of this fresh private account
claimable "$NATIVE"
run "private claim (own)" env VEST_PRIVATE_KEY="$PRIV_KEY" VEST_SYNC_FROM=tip \
  VEST_KEY="$BEN_KEY" VEST_PROGRAM="$PROGRAM" "$VEST_BIN" claim --schedule "$NATIVE" --private-own

# 8. cancel the native schedule: the unvested rest goes back to the creator
run "cancel native schedule" vest "$CREATOR_KEY" cancel --schedule "$NATIVE"
run "show native schedule" vest "$CREATOR_KEY" show --schedule "$NATIVE"

log ""; log "DONE  program $PROGRAM  native $NATIVE  token-schedule $TOKSCHED  definition $DEF"
log "explorer: $EXPLORER/account/$PROGRAM  $EXPLORER/account/$NATIVE  $EXPLORER/account/$TOKSCHED"
