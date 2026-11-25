// Pure vesting math for the LEZ vesting mini-app. No state, no I/O.
// Integers only: amounts are Numbers in base units and must stay below 2^53
// (shortcut: the real program uses u64/u128; BigInt is not available in the QML JS engine).
// Loaded both by QML (via VestingBackend.js) and by node (tests/vesting_math.test.js).

// Curve kinds, as in the SDK's Params.curve: Linear{start, cliff, end} | Milestones{amounts}.
// "Fully linear" is Linear with cliff == start.
var LINEAR = "linear";
var MILESTONES = "milestones";

// floor(total * elapsed / duration) without leaving the safe-integer range for realistic inputs.
function mulDiv(total, elapsed, duration) {
    var q = Math.floor(total / duration);
    var r = total - q * duration;
    var part = r * elapsed;
    if (!Number.isSafeInteger(part))
        throw new Error("mulDiv overflow: amounts/durations exceed the mock's safe-integer range");
    return q * elapsed + Math.floor(part / duration);
}

function linearVested(total, start, end, t) {
    if (t <= start) return 0;
    if (t >= end) return total;
    return mulDiv(total, t - start, end - start);
}

function isCancelled(s) {
    return s.cancelledAt !== null && s.cancelledAt !== undefined;
}

// Amount vested at time t. A cancelled schedule is frozen at its cancel time.
// A schedule record is { total, claimed, cancelledAt, signalled[], curve }.
function vestedAt(s, t) {
    if (isCancelled(s)) t = Math.min(t, s.cancelledAt);
    var c = s.curve;
    if (c.kind === MILESTONES) {
        var sum = 0;
        for (var i = 0; i < c.amounts.length; i++)
            if (s.signalled[i]) sum += c.amounts[i];
        return sum;
    }
    if (c.kind === LINEAR) {
        if (t < c.cliff) return 0;
        return linearVested(s.total, c.start, c.end, t);
    }
    throw new Error("unknown curve kind: " + c.kind);
}

function claimableAt(s, t) {
    return vestedAt(s, t) - s.claimed;
}

// Tokens that return to the creator on cancel at time t (total minus what vested by then).
function unvestedAt(s, t) {
    return s.total - vestedAt(s, t);
}

// Next unlock event, or null when nothing further will unlock.
// Linear accrual is continuous, so once it runs the "next unlock" is the full vest at end.
function nextUnlock(s, now) {
    if (isCancelled(s) || vestedAt(s, now) >= s.total) return null;
    var vested = vestedAt(s, now), c = s.curve;
    if (c.kind === MILESTONES) {
        for (var i = 0; i < c.amounts.length; i++)
            if (!s.signalled[i])
                return { kind: "milestone", index: i, time: null, amount: c.amounts[i] };
        return null;
    }
    if (now < c.cliff) {
        if (c.cliff > c.start) return { kind: "cliff", time: c.cliff, amount: vestedAt(s, c.cliff) - vested };
        return { kind: "start", time: c.start, amount: 0 };
    }
    return { kind: "end", time: c.end, amount: s.total - vested, continuous: true };
}

function pad2(n) { return (n < 10 ? "0" : "") + n; }

// "2026-11-25 17:30 UTC"
function fmtTime(sec) {
    if (sec === null || sec === undefined) return "-";
    var d = new Date(sec * 1000);
    return d.getUTCFullYear() + "-" + pad2(d.getUTCMonth() + 1) + "-" + pad2(d.getUTCDate())
        + " " + pad2(d.getUTCHours()) + ":" + pad2(d.getUTCMinutes()) + " UTC";
}

// 1234567 -> "1,234,567"
function fmtAmount(n) {
    return String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
}

function typeLabel(s) {
    if (s.curve.kind === MILESTONES) return "milestones";
    return s.curve.cliff > s.curve.start ? "cliff + linear" : "linear";
}

// Human text for a nextUnlock() result.
function describeNext(n) {
    if (!n) return "none";
    if (n.kind === "milestone") return "milestone #" + n.index + ": " + fmtAmount(n.amount) + " (when signalled)";
    if (n.kind === "cliff") return fmtTime(n.time) + ": " + fmtAmount(n.amount) + " (cliff)";
    if (n.kind === "start") return fmtTime(n.time) + ": vesting starts";
    return fmtTime(n.time) + ": remaining " + fmtAmount(n.amount) + " (accrues continuously until then)";
}

// "YYYY-MM-DD" or "YYYY-MM-DD HH:MM" (UTC) -> seconds, or NaN
function parseTime(text) {
    var m = /^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2}))?$/.exec(String(text).trim());
    if (!m) return NaN;
    return Date.UTC(+m[1], +m[2] - 1, +m[3], +(m[4] || 0), +(m[5] || 0)) / 1000;
}

if (typeof module !== "undefined" && module.exports) {
    module.exports = { LINEAR: LINEAR, MILESTONES: MILESTONES, mulDiv: mulDiv,
        isCancelled: isCancelled, vestedAt: vestedAt, claimableAt: claimableAt, unvestedAt: unvestedAt, nextUnlock: nextUnlock,
        typeLabel: typeLabel, describeNext: describeNext, fmtTime: fmtTime, fmtAmount: fmtAmount, parseTime: parseTime };
}
