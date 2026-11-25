.pragma library
.import "VestingMath.js" as VM

// ============================================================================
// MOCK BACKEND - no chain calls.
// ============================================================================
// This is the ONLY file the views use to reach the vesting program. Everything
// below is in-memory data plus the real vesting math (VestingMath.js).
//
// Function names and argument order follow the vesting SDK surface as relayed by the
// project lead (not read from SDK source, which does not exist in this repo yet):
//   create(paramsList), claim(schedule, to, now), cancel(schedule, notAfter),
//   makeIrrevocable(schedule), signalMilestone(schedule, index), transferBeneficiary(schedule, to)
//   Params { beneficiary, total, curve: Linear{start, cliff, end} | Milestones{amounts},
//            cancelable, transferable, cancelAuthority?, milestoneAuthority?, salt }
// Time semantics: claim passes 'now' and is valid only when chain time >= now;
// cancel passes 'notAfter', an upper bound on the chain time at which it may execute.
// The prototype asset is the native LEZ token only; token-program assets are planned.
//
// Swapping in the real program means rewriting the bodies of the functions in the
// "API" section and deleting the mock state; views stay unchanged. In the Logos format
// confirmed in README "Format sources", the real call for a QML-only module would be
//
//     // deprecated by logos-module-builder for QML-only modules:
//     var raw = logos.callModule("vesting_module", "claim", [scheduleId, to, now])
//
// and in the recommended form (a C++ backend declared in a .rep file, "backend": "module"
// or, as lez-faucet does, a view plugin over a core module) the QML talks to a typed replica:
//
//     var backend = logos.module("vesting_ui")
//     logos.watch(backend.claim(scheduleId, to, now), onOk, onError)
//
// Both are asynchronous or can fail in transit; this mock answers synchronously with
// { ok: true, value } or { ok: false, code, message, data }. The vesting_module method
// names, JSON encoding and the real error/event names are NOT confirmed.

// ---- Error codes. Values in CamelCase are vesting::Error names of the program (docs/DESIGN.md, Errors);
// the UPPER_CASE values are client-side or mock-only conditions with no program code. ----
var ERR = {
    NOTHING_CLAIMABLE: "NothingClaimable",
    INSUFFICIENT_GAS: "INSUFFICIENT_GAS",
    NOT_PRIVATE_ACCOUNT: "NOT_PRIVATE_ACCOUNT",
    MILESTONE_ALREADY_SIGNALLED: "AlreadySignalled",
    NOT_CANCELABLE: "NotCancelable",
    NOT_TRANSFERABLE: "NotTransferable",
    UNAUTHORIZED: "Unauthorized",
    ALREADY_CANCELLED: "ALREADY_CANCELLED",
    NOT_FOUND: "NotFound",
    WRONG_CURVE: "WRONG_CURVE",
    INVALID_PARAMS: "InvalidParams",
    BATCH_TOO_LARGE: "BATCH_TOO_LARGE",
    CLAIM_TIME_IN_FUTURE: "CLAIM_TIME_IN_FUTURE",
    CANCEL_AFTER_DEADLINE: "CANCEL_AFTER_DEADLINE"
};

// ---- Event names (single map; the real program emits 6, names unconfirmed) ----
var EVENTS = {
    CREATED: "ScheduleCreated",
    CLAIMED: "Claimed",
    CANCELLED: "Cancelled",
    MILESTONE_SIGNALLED: "MilestoneSignalled",
    BENEFICIARY_TRANSFERRED: "BeneficiaryTransferred",
    MADE_IRREVOCABLE: "MadeIrrevocable"
};

// ---- User-facing messages, keyed by error code (single place) ----
var MESSAGES = {};
MESSAGES[ERR.NOTHING_CLAIMABLE] = function (d) {
    var next = d && d.nextUnlock;
    if (!next) return "Nothing is claimable and no further unlocks are scheduled.";
    if (next.time === null)
        return "Nothing is claimable yet. The next unlock is milestone #" + next.index
            + " (" + VM.fmtAmount(next.amount) + " LEZ) once the milestone authority signals it.";
    return "Nothing is claimable yet. The next unlock is at " + VM.fmtTime(next.time) + ".";
};
MESSAGES[ERR.INSUFFICIENT_GAS] = function (d) {
    return "The beneficiary account " + d.account + " holds " + VM.fmtAmount(d.balance)
        + " gas but the claim needs " + VM.fmtAmount(d.fee) + ". Top it up with at least "
        + VM.fmtAmount(d.fee - d.balance) + " and retry. Your vested tokens are untouched.";
};
MESSAGES[ERR.NOT_PRIVATE_ACCOUNT] = function (d) {
    return "'" + d.dest + "' is not a private (shielded) account. Choose one of your private accounts,"
        + " or switch the destination type to public.";
};
MESSAGES[ERR.MILESTONE_ALREADY_SIGNALLED] = function (d) {
    return "Milestone #" + d.index + " was already signalled. Nothing changed.";
};
MESSAGES[ERR.NOT_CANCELABLE] = function () {
    return "This schedule is not cancelable (it was created non-cancelable or made irrevocable later).";
};
MESSAGES[ERR.NOT_TRANSFERABLE] = function () {
    return "This schedule is not transferable. Transferability is fixed at creation.";
};
MESSAGES[ERR.UNAUTHORIZED] = function (d) {
    return "Account " + d.actor + " is not allowed to " + d.action + " on this schedule.";
};
MESSAGES[ERR.ALREADY_CANCELLED] = function () { return "This schedule is already cancelled."; };
MESSAGES[ERR.NOT_FOUND] = function (d) { return "Schedule '" + d.scheduleId + "' does not exist."; };
MESSAGES[ERR.WRONG_CURVE] = function (d) { return "This action does not apply to a " + d.curve + " schedule."; };
MESSAGES[ERR.INVALID_PARAMS] = function (d) { return "Invalid input: " + d.reason; };
MESSAGES[ERR.BATCH_TOO_LARGE] = function (d) {
    return "A batch holds at most " + d.max + " recipients in this mock (the real limit depends on the LEZ transaction size).";
};
MESSAGES[ERR.CLAIM_TIME_IN_FUTURE] = function (d) {
    return "The claim time " + VM.fmtTime(d.now) + " is ahead of chain time " + VM.fmtTime(d.chainTime) + ". Retry in a moment.";
};
MESSAGES[ERR.CANCEL_AFTER_DEADLINE] = function (d) {
    return "Chain time " + VM.fmtTime(d.chainTime) + " is past the cancel deadline " + VM.fmtTime(d.notAfter)
        + ". Nothing changed; retry to get a fresh deadline.";
};

function fail(code, data) {
    return { ok: false, code: code, message: MESSAGES[code](data || {}), data: data || {} };
}
function ok(value) { return { ok: true, value: value }; }

// ---- Mock state --------------------------------------------------------------
var ASSET = "LEZ";                  // prototype: native token only (token-program assets are planned)
var MAX_BATCH = 8;                  // mock value, not measured
var FEE_PUBLIC = 5, FEE_PRIVATE = 12;  // mock fee units, not real LEZ fees
var ACCOUNTS = ["lez_me", "lez_me_low"];            // accounts the UI can act as
var PRIVATE_ACCOUNTS = ["priv_me_a", "priv_me_b"];  // mock rule: private iff id starts with "priv_"

var clock = function () { return Math.floor(Date.now() / 1000); };
var actor = "lez_me";
var gas = {};
var schedules = [];
var eventLog = [];
var seq = 0;

// Mock-only controls (not part of the real API).
function setActor(id) { actor = id; }
function setClock(fn) { clock = fn; }
function events() { return eventLog.slice(); }

function emit(name, data) { eventLog.push({ name: name, data: data, at: clock() }); }

function seed(p) {
    seq += 1;
    var s = {
        id: "S-" + seq, creator: p.creator, beneficiary: p.beneficiary, total: p.total, curve: p.curve,
        cancelable: p.cancelable !== false, transferable: !!p.transferable,
        cancelAuthority: p.cancelAuthority || null, milestoneAuthority: p.milestoneAuthority || null,
        salt: p.salt || ("seed" + seq), claimed: p.claimed || 0,
        cancelledAt: p.cancelledAt === undefined ? null : p.cancelledAt,
        signalled: (p.signalled || []).slice()
    };
    if (s.curve.kind === VM.MILESTONES)
        while (s.signalled.length < s.curve.amounts.length) s.signalled.push(false);
    schedules.push(s);
    return s;
}

function linear(start, cliff, end) { return { kind: VM.LINEAR, start: start, cliff: cliff, end: end }; }

function reset(nowSec) {
    var DAY = 86400;
    if (nowSec !== undefined) clock = function () { return nowSec; };
    var t = clock();
    seq = 0; schedules = []; eventLog = [];
    gas = { lez_me: 500, lez_me_low: 3, lez_other: 500, priv_me_a: 0, priv_me_b: 0 };
    seed({ creator: "lez_other", beneficiary: "lez_me", total: 1200000, claimed: 100000,
           curve: linear(t - 200 * DAY, t - 110 * DAY, t + 165 * DAY) });                       // S-1 cliff + linear
    seed({ creator: "lez_other", beneficiary: "lez_me_low", total: 50000, transferable: true,
           curve: linear(t + 10 * DAY, t + 10 * DAY, t + 100 * DAY) });                        // S-2 linear, not started
    seed({ creator: "lez_other", beneficiary: "lez_me", total: 1000000, milestoneAuthority: "lez_other",
           curve: { kind: VM.MILESTONES, amounts: [300000, 300000, 400000] },
           signalled: [true, false, false] });                                                  // S-3 milestones
    seed({ creator: "lez_other", beneficiary: "lez_me_low", total: 800000, cancelledAt: t - 20 * DAY,
           curve: linear(t - 100 * DAY, t - 50 * DAY, t + 100 * DAY) });                        // S-4 cancelled
    seed({ creator: "lez_me", beneficiary: "lez_other", total: 600000, transferable: true, cancelAuthority: "lez_other",
           curve: linear(t - 30 * DAY, t - 30 * DAY, t + 150 * DAY) });                         // S-5 created by me
    seed({ creator: "lez_me", beneficiary: "lez_other", total: 900000, cancelable: false, milestoneAuthority: "lez_me",
           curve: { kind: VM.MILESTONES, amounts: [400000, 500000] } });                        // S-6 irrevocable milestones
    seed({ creator: "lez_me", beneficiary: "lez_me_low", total: 240000,
           curve: linear(t - 10 * DAY, t + 20 * DAY, t + 350 * DAY) });                         // S-7 cliff + linear
}

function find(id) {
    for (var i = 0; i < schedules.length; i++) if (schedules[i].id === id) return schedules[i];
    return null;
}

// Copy with derived fields; views never see the mutable internal record.
function view(s, t) {
    var v = JSON.parse(JSON.stringify(s));
    v.label = VM.typeLabel(s);
    v.isMilestones = s.curve.kind === VM.MILESTONES;
    v.vested = VM.vestedAt(s, t);
    v.claimable = VM.claimableAt(s, t);
    v.unvested = VM.unvestedAt(s, t);
    v.cancelled = VM.isCancelled(s);
    v.nextUnlock = VM.nextUnlock(s, t);
    return v;
}

function cancelAuthorityOf(s) { return s.cancelAuthority || s.creator; }
function milestoneAuthorityOf(s) { return s.milestoneAuthority || s.creator; }

function validateParams(p) {
    function bad(reason) { return fail(ERR.INVALID_PARAMS, { reason: reason }); }
    if (!p.beneficiary) return bad("beneficiary is required.");
    if (!p.salt) return bad("salt is required.");
    if (!(p.total > 0) || !Number.isSafeInteger(p.total)) return bad("total amount must be a positive whole number.");
    var c = p.curve;
    if (!c) return bad("a curve is required.");
    if (c.kind === VM.MILESTONES) {
        if (!c.amounts || c.amounts.length === 0) return bad("a milestone schedule needs at least one tranche.");
        var sum = 0;
        for (var i = 0; i < c.amounts.length; i++) {
            if (!(c.amounts[i] > 0) || !Number.isSafeInteger(c.amounts[i])) return bad("tranche #" + i + " must be a positive whole number.");
            sum += c.amounts[i];
        }
        if (sum !== p.total) return bad("tranches add up to " + VM.fmtAmount(sum) + " but the total is " + VM.fmtAmount(p.total) + ".");
        return null;
    }
    if (c.kind !== VM.LINEAR) return bad("unknown curve '" + c.kind + "'.");
    if (isNaN(c.start) || isNaN(c.cliff) || isNaN(c.end)) return bad("start, cliff and end dates are required (cliff = start for no cliff).");
    if (!(c.end > c.start)) return bad("end must be after start.");
    if (c.cliff < c.start || c.cliff > c.end) return bad("cliff must lie between start and end.");
    return null;
}

// ---- API (the surface the views use) -----------------------------------------

// Reads -----------------------------------------------------------------------

function chainTime() { return ok(clock()); }

// Positions where `beneficiary` is the beneficiary.
function listPositions(beneficiary) {
    var t = clock(), out = [];
    for (var i = 0; i < schedules.length; i++)
        if (schedules[i].beneficiary === beneficiary) out.push(view(schedules[i], t));
    return ok(out);
}

// Schedules created by `creator`.
function listCreated(creator) {
    var t = clock(), out = [];
    for (var i = 0; i < schedules.length; i++)
        if (schedules[i].creator === creator) out.push(view(schedules[i], t));
    return ok(out);
}

function claimable(scheduleId, now) {
    var s = find(scheduleId);
    if (!s) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    return ok(VM.claimableAt(s, now));
}

function estimateClaimFee(scheduleId, destKind) {
    if (!find(scheduleId)) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    if (destKind !== "public" && destKind !== "private")
        return fail(ERR.INVALID_PARAMS, { reason: "destination kind must be 'public' or 'private'." });
    return ok(destKind === "private" ? FEE_PRIVATE : FEE_PUBLIC);
}

function gasBalance(account) { return ok(gas[account] || 0); }

function isPrivateAccount(id) { return ok(typeof id === "string" && id.indexOf("priv_") === 0); }

// The private-path guard: the claim target must be a private (shielded) account.
// claim() takes only 'to', so the UI calls this before submitting when the user chose the private path.
function validatePrivateTarget(id) {
    return isPrivateAccount(id).value ? ok({}) : fail(ERR.NOT_PRIVATE_ACCOUNT, { dest: id });
}

// Writes ----------------------------------------------------------------------

// Batch create; a single schedule is a list of one. All-or-nothing, like one transaction.
function create(paramsList) {
    if (paramsList.length > MAX_BATCH) return fail(ERR.BATCH_TOO_LARGE, { max: MAX_BATCH });
    for (var i = 0; i < paramsList.length; i++) {
        var bad = validateParams(paramsList[i]);
        if (bad) {
            bad.data.entry = i;
            if (paramsList.length > 1) bad.message = "Entry #" + i + ": " + bad.message;
            return bad;
        }
    }
    var ids = [];
    for (var j = 0; j < paramsList.length; j++) {
        var p = JSON.parse(JSON.stringify(paramsList[j]));
        p.creator = actor;
        var s = seed(p);
        ids.push(s.id);
        emit(EVENTS.CREATED, { scheduleId: s.id, beneficiary: s.beneficiary, total: s.total });
    }
    return ok({ scheduleIds: ids });
}

function claim(scheduleId, to, now) {
    var s = find(scheduleId);
    if (!s) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    if (actor !== s.beneficiary) return fail(ERR.UNAUTHORIZED, { actor: actor, action: "claim" });
    if (!to) return fail(ERR.INVALID_PARAMS, { reason: "a destination account is required." });
    var chain = clock();
    if (now > chain) return fail(ERR.CLAIM_TIME_IN_FUTURE, { now: now, chainTime: chain });
    var amount = VM.claimableAt(s, now);
    if (amount <= 0) return fail(ERR.NOTHING_CLAIMABLE, { nextUnlock: VM.nextUnlock(s, now) });
    var destKind = isPrivateAccount(to).value ? "private" : "public";
    var fee = estimateClaimFee(scheduleId, destKind).value, balance = gasBalance(s.beneficiary).value;
    if (balance < fee) return fail(ERR.INSUFFICIENT_GAS, { account: s.beneficiary, balance: balance, fee: fee });
    // all checks passed: mutate (a failed claim above leaves state untouched)
    s.claimed += amount;
    gas[s.beneficiary] = balance - fee;
    emit(EVENTS.CLAIMED, { scheduleId: s.id, amount: amount, destKind: destKind });
    return ok({ amount: amount, fee: fee, to: to, destKind: destKind, claimedTotal: s.claimed });
}

function cancel(scheduleId, notAfter) {
    var s = find(scheduleId);
    if (!s) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    if (actor !== cancelAuthorityOf(s)) return fail(ERR.UNAUTHORIZED, { actor: actor, action: "cancel" });
    if (VM.isCancelled(s)) return fail(ERR.ALREADY_CANCELLED);
    if (!s.cancelable) return fail(ERR.NOT_CANCELABLE);
    var t = clock();
    if (t > notAfter) return fail(ERR.CANCEL_AFTER_DEADLINE, { chainTime: t, notAfter: notAfter });
    var vested = VM.vestedAt(s, t);
    s.cancelledAt = t;   // freezes vesting; the unvested part returns to the creator
    emit(EVENTS.CANCELLED, { scheduleId: s.id, returned: s.total - vested });
    return ok({ returnedToCreator: s.total - vested, vestedUnclaimed: vested - s.claimed });
}

function makeIrrevocable(scheduleId) {
    var s = find(scheduleId);
    if (!s) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    if (actor !== s.creator) return fail(ERR.UNAUTHORIZED, { actor: actor, action: "make it irrevocable" });
    if (VM.isCancelled(s)) return fail(ERR.ALREADY_CANCELLED);
    if (!s.cancelable) return fail(ERR.NOT_CANCELABLE);
    s.cancelable = false;
    emit(EVENTS.MADE_IRREVOCABLE, { scheduleId: s.id });
    return ok({});
}

function signalMilestone(scheduleId, index) {
    var s = find(scheduleId);
    if (!s) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    if (s.curve.kind !== VM.MILESTONES) return fail(ERR.WRONG_CURVE, { curve: s.curve.kind });
    if (actor !== milestoneAuthorityOf(s)) return fail(ERR.UNAUTHORIZED, { actor: actor, action: "signal milestones" });
    if (VM.isCancelled(s)) return fail(ERR.ALREADY_CANCELLED);
    var n = s.curve.amounts.length;
    if (!(index >= 0 && index < n && Math.floor(index) === index))
        return fail(ERR.INVALID_PARAMS, { reason: "milestone index must be 0.." + (n - 1) + "." });
    if (s.signalled[index]) return fail(ERR.MILESTONE_ALREADY_SIGNALLED, { index: index });
    s.signalled[index] = true;
    emit(EVENTS.MILESTONE_SIGNALLED, { scheduleId: s.id, index: index });
    return ok({ unlocked: s.curve.amounts[index] });
}

function transferBeneficiary(scheduleId, to) {
    var s = find(scheduleId);
    if (!s) return fail(ERR.NOT_FOUND, { scheduleId: scheduleId });
    if (!s.transferable) return fail(ERR.NOT_TRANSFERABLE);
    if (actor !== s.beneficiary) return fail(ERR.UNAUTHORIZED, { actor: actor, action: "transfer the beneficiary" });
    if (!to || to === s.beneficiary)
        return fail(ERR.INVALID_PARAMS, { reason: "enter a new beneficiary different from the current one." });
    s.beneficiary = to;
    emit(EVENTS.BENEFICIARY_TRANSFERRED, { scheduleId: s.id, to: to });
    return ok({});
}

reset();
