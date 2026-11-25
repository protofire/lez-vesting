// Self-check for the vesting math and the mock backend rules. Run: node tests/vesting_math.test.js
// Loads the real src/qml/*.js files; VestingBackend.js is evaluated in a vm with the QML-only
// ".pragma"/".import" lines replaced.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const qml = path.join(__dirname, "..", "src", "qml");
const VM = require(path.join(qml, "VestingMath.js"));
const src = fs.readFileSync(path.join(qml, "VestingBackend.js"), "utf8")
  .replace(/^\.pragma library$/m, "").replace(/^\.import .*$/m, "");
const B = vm.createContext({ VM, JSON, Math, Date, Number, String });
vm.runInContext(src, B);

const DAY = 86400, T0 = 1_800_000_000; // fixed "now" for determinism
let passed = 0;
const test = (name, fn) => { fn(); passed++; console.log("ok - " + name); };
const plain = (x) => JSON.parse(JSON.stringify(x)); // vm values have another realm's prototypes
const lin = (start, cliff, end) => ({ kind: "linear", start, cliff, end });
const ms = (...amounts) => ({ kind: "milestones", amounts });
const sched = (o) => Object.assign({ total: 1000, claimed: 0, cancelledAt: null, signalled: [] }, o);

test("linear (cliff == start): 0 before start, proportional, full at end, integer floor", () => {
  const s = sched({ curve: lin(100, 100, 200) });
  assert.equal(VM.vestedAt(s, 99), 0);
  assert.equal(VM.vestedAt(s, 100), 0);
  assert.equal(VM.vestedAt(s, 150), 500);
  assert.equal(VM.vestedAt(s, 133), 330);
  assert.equal(VM.vestedAt(sched({ total: 10, curve: lin(0, 0, 3) }), 1), 3); // floor(10/3)
  assert.equal(VM.vestedAt(s, 200), 1000);
  assert.equal(VM.vestedAt(s, 10_000), 1000);
  assert.equal(VM.typeLabel(s), "linear");
});

test("cliff + linear: 0 before cliff, catches up from start at cliff", () => {
  const s = sched({ curve: lin(0, 250, 1000) });
  assert.equal(VM.vestedAt(s, 249), 0);
  assert.equal(VM.vestedAt(s, 250), 250);
  assert.equal(VM.vestedAt(s, 500), 500);
  assert.equal(VM.vestedAt(s, 1000), 1000);
  assert.equal(VM.typeLabel(s), "cliff + linear");
});

test("large amounts stay exact (no float drift)", () => {
  const s = sched({ total: 4_000_000_000_000_000, curve: lin(0, 0, 126_230_400) });
  assert.equal(VM.vestedAt(s, 126_230_400), 4_000_000_000_000_000);
  assert.equal(VM.vestedAt(s, 63_115_200), 2_000_000_000_000_000);
});

test("milestones: only signalled tranches vest", () => {
  const s = sched({ curve: ms(300, 300, 400), signalled: [true, false, true] });
  assert.equal(VM.vestedAt(s, T0), 700);
  assert.deepEqual(VM.nextUnlock(s, T0), { kind: "milestone", index: 1, time: null, amount: 300 });
});

test("claimable = vested - claimed", () => {
  const s = sched({ curve: lin(0, 0, 100), claimed: 200 });
  assert.equal(VM.claimableAt(s, 50), 300);
});

test("cancel freezes vesting at cancel time; unvested returns, vested stays claimable", () => {
  const s = sched({ curve: lin(0, 0, 100), claimed: 100, cancelledAt: 40 });
  assert.equal(VM.vestedAt(s, 40), 400);
  assert.equal(VM.vestedAt(s, 90), 400);
  assert.equal(VM.claimableAt(s, 90), 300);
  assert.equal(VM.unvestedAt(s, 90), 600);
  assert.equal(VM.nextUnlock(s, 90), null);
});

test("nextUnlock: cliff, start, continuous end", () => {
  const c = sched({ curve: lin(0, 250, 1000) });
  assert.deepEqual(VM.nextUnlock(c, 10), { kind: "cliff", time: 250, amount: 250 });
  assert.deepEqual(VM.nextUnlock(c, 500), { kind: "end", time: 1000, amount: 500, continuous: true });
  const l = sched({ curve: lin(100, 100, 200) });
  assert.deepEqual(VM.nextUnlock(l, 50), { kind: "start", time: 100, amount: 0 });
  assert.equal(VM.nextUnlock(l, 200), null);
});

test("formatting helpers", () => {
  assert.equal(VM.fmtAmount(1234567), "1,234,567");
  assert.equal(VM.fmtTime(0), "1970-01-01 00:00 UTC");
  assert.equal(VM.parseTime("2026-11-25"), Date.UTC(2026, 10, 25) / 1000);
  assert.ok(Number.isNaN(VM.parseTime("25/11/2026")));
});

// ---- backend rules, against the seeded mock at a fixed clock ----
const fresh = () => { B.reset(T0); B.setActor("lez_me"); };
const now = () => B.chainTime().value;

test("backend: seeded positions and creator list", () => {
  fresh();
  assert.deepEqual(plain(B.listPositions("lez_me").value.map(p => p.id)), ["S-1", "S-3"]);
  assert.deepEqual(plain(B.listCreated("lez_me").value.map(p => p.id)), ["S-5", "S-6", "S-7"]);
});

test("backend: claim public succeeds, updates claimed and gas, emits event", () => {
  fresh();
  const before = B.listPositions("lez_me").value[0];
  const r = B.claim("S-1", "lez_me", now());
  assert.ok(r.ok);
  assert.equal(r.value.destKind, "public");
  assert.equal(r.value.amount, before.claimable);
  assert.equal(r.value.claimedTotal, 100000 + before.claimable);
  assert.equal(B.gasBalance("lez_me").value, 500 - r.value.fee);
  assert.equal(B.claim("S-1", "lez_me", now()).code, B.ERR.NOTHING_CLAIMABLE);
  assert.equal(B.events()[0].name, B.EVENTS.CLAIMED);
});

test("backend: claim time must not be ahead of chain time", () => {
  fresh();
  const r = B.claim("S-1", "lez_me", now() + 10);
  assert.equal(r.code, B.ERR.CLAIM_TIME_IN_FUTURE);
  assert.equal(B.listPositions("lez_me").value[0].claimed, 100000);
});

test("backend: private target validation, private fee higher", () => {
  fresh();
  assert.equal(B.validatePrivateTarget("lez_me").code, B.ERR.NOT_PRIVATE_ACCOUNT);
  assert.ok(B.validatePrivateTarget("priv_me_a").ok);
  const r = B.claim("S-1", "priv_me_a", now());
  assert.ok(r.ok);
  assert.equal(r.value.destKind, "private");
  assert.ok(B.estimateClaimFee("S-1", "private").value > B.estimateClaimFee("S-1", "public").value);
});

test("backend: insufficient gas is actionable and leaves claim intact", () => {
  fresh(); B.setActor("lez_me_low");
  // S-4 is cancelled with vested-unclaimed tokens; beneficiary lez_me_low holds 3 gas
  const r = B.claim("S-4", "priv_me_a", now());
  assert.equal(r.code, B.ERR.INSUFFICIENT_GAS);
  assert.match(r.message, /Top it up with at least 9/);
  assert.equal(B.listPositions("lez_me_low").value.find(p => p.id === "S-4").claimed, 0);
});

test("backend: nothing claimable shows next unlock time", () => {
  fresh(); B.setActor("lez_me_low");
  const r = B.claim("S-2", "lez_me_low", now());
  assert.equal(r.code, B.ERR.NOTHING_CLAIMABLE);
  assert.match(r.message, /next unlock is at \d{4}-\d{2}-\d{2}/);
});

test("backend: milestone signalling rejects duplicates and checks authority", () => {
  fresh();
  assert.equal(B.signalMilestone("S-6", 0).ok, true);
  assert.equal(B.signalMilestone("S-6", 0).code, B.ERR.MILESTONE_ALREADY_SIGNALLED);
  assert.equal(B.signalMilestone("S-6", 9).code, B.ERR.INVALID_PARAMS);
  assert.equal(B.signalMilestone("S-5", 0).code, B.ERR.WRONG_CURVE);
  assert.equal(B.signalMilestone("S-3", 1).code, B.ERR.UNAUTHORIZED); // authority is lez_other
});

test("backend: cancel rules, notAfter bound and amounts", () => {
  fresh();
  assert.equal(B.cancel("S-6", now() + 60).code, B.ERR.NOT_CANCELABLE);   // created irrevocable
  assert.equal(B.cancel("S-5", now() + 60).code, B.ERR.UNAUTHORIZED);     // cancel authority is lez_other
  assert.equal(B.cancel("S-7", now() - 1).code, B.ERR.CANCEL_AFTER_DEADLINE);
  assert.equal(B.listCreated("lez_me").value.find(s => s.id === "S-7").cancelled, false);
  const r = B.cancel("S-7", now() + 60);
  assert.ok(r.ok);
  assert.equal(r.value.returnedToCreator, 240000);                         // before cliff: nothing vested
  assert.equal(B.cancel("S-7", now() + 60).code, B.ERR.ALREADY_CANCELLED);
  assert.equal(B.makeIrrevocable("S-7").code, B.ERR.ALREADY_CANCELLED);
});

test("backend: make irrevocable is one-way", () => {
  fresh();
  assert.ok(B.makeIrrevocable("S-7").ok);
  assert.equal(B.cancel("S-7", now() + 60).code, B.ERR.NOT_CANCELABLE);
  assert.equal(B.makeIrrevocable("S-7").code, B.ERR.NOT_CANCELABLE);
});

test("backend: transfer beneficiary", () => {
  fresh();
  assert.equal(B.transferBeneficiary("S-1", "lez_other").code, B.ERR.NOT_TRANSFERABLE);
  assert.equal(B.transferBeneficiary("S-5", "lez_x").code, B.ERR.UNAUTHORIZED); // beneficiary is lez_other
  B.setActor("lez_other");
  assert.ok(B.transferBeneficiary("S-5", "lez_x").ok);
  assert.equal(B.listPositions("lez_x").value.length, 1);
});

test("backend: create validation, defaults and batch", () => {
  fresh();
  const base = { beneficiary: "lez_b", total: 1000, salt: "a", curve: lin(T0, T0, T0 + DAY) };
  const r = B.create([base]);
  assert.ok(r.ok);
  const made = B.listCreated("lez_me").value.find(s => s.id === r.value.scheduleIds[0]);
  assert.equal(made.cancelable, true);        // cancelable defaults to true
  assert.equal(made.transferable, false);
  assert.equal(B.create([Object.assign({}, base, { curve: lin(T0, T0, T0) })]).code, B.ERR.INVALID_PARAMS);
  assert.equal(B.create([Object.assign({}, base, { curve: lin(T0, T0 - 1, T0 + DAY) })]).code, B.ERR.INVALID_PARAMS);
  assert.equal(B.create([Object.assign({}, base, { salt: "" })]).code, B.ERR.INVALID_PARAMS);
  assert.equal(B.create([{ beneficiary: "x", total: 10, salt: "m", curve: ms(4, 5) }]).code, B.ERR.INVALID_PARAMS);
  assert.ok(B.create([base, base]).ok);
  assert.equal(B.create(new Array(9).fill(base)).code, B.ERR.BATCH_TOO_LARGE);
  const n = B.listCreated("lez_me").value.length;
  assert.equal(B.create([base, Object.assign({}, base, { total: 0 })]).data.entry, 1);
  assert.equal(B.listCreated("lez_me").value.length, n); // a bad entry creates nothing
});

console.log("\n" + passed + " checks passed");
