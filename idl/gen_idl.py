#!/usr/bin/env python3
"""Generate / check the SPEL-format IDL of the vesting program.

Types, variants, field order, error codes/messages, event selectors and the seed tag are PARSED from
crates/vesting/src/lib.rs; the signer/account tables below are hand-written from program.rs.
`--check` regenerates, diffs, and verifies selectors (sha256) and error codes (enum vs Error::ALL).

    python3 idl/gen_idl.py           # rewrite idl/vesting.idl.json
    python3 idl/gen_idl.py --check   # exit 1 on drift
Only the Python 3 stdlib is used.
"""
import hashlib, json, re, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEXT = re.sub(r"//[^\n]*", "", (ROOT / "crates/vesting/src/lib.rs").read_text())
TEXT = TEXT.split("#[cfg(test)]")[0]
PRIM = {"u8", "u16", "u32", "u64", "u128", "bool"}
CONSTS = dict(re.findall(r"^pub const (\w+): usize = (\d+);$", TEXT, re.M))
ITEMS = {n: (k, b) for k, n, b in re.findall(r"^pub (struct|enum) (\w+) \{(.*?)^\}", TEXT, re.S | re.M)}


def split_top(s):
    out, d, cur = [], 0, ""
    for ch in s:
        d += ch in "<([{"
        d -= ch in ">)]}"
        if ch == "," and d == 0:
            out.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        out.append(cur.strip())
    return out


def strip_attrs(s):
    return re.sub(r"#\[[^\]]*\]", "", s).strip()


types = {}
TAG = re.search(r'b"(vesting/schedule/v1)"', TEXT).group(1)


def ty(r):
    r = r.replace(" ", "")
    if r.startswith("Vec<"):
        return {"vec": ty(r[4:-1])}
    if r.startswith("Option<"):
        return {"option": ty(r[7:-1])}
    if r == "AccountId":  # 32-byte account id, borsh = raw bytes
        return {"array": ["u8", 32]}
    if r in PRIM:
        return r
    if r in ITEMS:
        define(r)
        return {"defined": r}
    raise SystemExit(f"unknown type {r!r}")


def fields(body):
    out = []
    for f in split_top(strip_attrs(body)):
        n, t = strip_attrs(f).removeprefix("pub ").split(":", 1)
        out.append({"name": n.strip(), "type": ty(t)})
    return out


def define(name):
    if name in types:
        return
    types[name] = None
    kind, body = ITEMS[name]
    if kind == "struct":
        types[name] = {"name": name, "kind": "struct", "fields": fields(body)}
        return
    vs = []
    for v in split_top(strip_attrs(body)):
        m = re.fullmatch(r"(\w+)\s*(\{(.*)\}|\((.*)\))?", strip_attrs(v), re.S)
        n, _, sf, tf = m.groups()
        fs = fields(sf) if sf is not None else [{"name": str(i), "type": ty(t)} for i, t in enumerate(split_top(tf))] if tf is not None else []
        vs.append({"name": n, "fields": fs})
    types[name] = {"name": name, "kind": "enum", "variants": vs}


def sel(name):
    return hashlib.sha256(f"vesting::{name}".encode()).digest()[:8].hex()


def errors():
    body = re.search(r"pub enum Error \{(.*?)\}", TEXT, re.S).group(1)
    codes = {n: int(c) for n, c in re.findall(r"(\w+) = (\d+)", body)}
    allv = re.findall(r"Error::(\w+)", re.search(r"ALL: \[Error; (\d+)\] = \[(.*?)\]", TEXT, re.S).group(2))
    assert list(codes) == allv, "Error::ALL does not list the enum variants in order"
    assert int(re.search(r"ALL: \[Error; (\d+)\]", TEXT).group(1)) == len(codes)
    msgs = dict(re.findall(r'Error::(\w+) =>\s*\{?\s*"([^"]*)"', TEXT))
    assert set(msgs) == set(codes), "Error::message arms differ from the enum"
    return [{"code": c, "name": n, "msg": msgs[n]} for n, c in codes.items()]


def events(problems):
    out = []
    lits = dict(re.findall(r"Event::(\w+) \{ \.\. \} =>\s*\{?\s*\[([^\]]*)\]", TEXT))
    for i, v in enumerate(types["Event"]["variants"]):
        got = bytes(int(b, 16) for b in lits[v["name"]].split(",")).hex()
        if got != sel(v["name"]):
            problems.append(f"event {v['name']}: selector {got} != sha256('vesting::{v['name']}')[:8] = {sel(v['name'])}")
        out.append({"name": v["name"], "selector": got, "variant_index": i, "data": {"defined": "Event"}, "fields": v["fields"], "doc": EVENT_DOC[v["name"]]})
    return out


SEAT = {"name": "seat", "writable": False, "signer": True, "init": False, "visibility": ["public"],
        "doc": "The signer's own account actor under this program; state is kept, the message is forwarded to the schedule PDA."}


def sched(path, init=False, writable=True):
    a = {"name": "schedule", "writable": writable, "signer": False, "init": init, "visibility": ["public"]}
    a["pda"] = {"seeds": [{"kind": "const", "value": TAG}, {"kind": "account", "path": "creator"}, {"kind": "arg", "path": path, "encoding": "u64_le"}]} if init else {"address": {"kind": "arg", "path": "schedule"}}
    return a


def other(name, kind, path, doc):
    return {"name": name, "writable": True, "signer": False, "init": False, "visibility": ["public"], "address": {"kind": kind, "path": path}, "doc": doc}


# variant -> (arg names, sender, signer role, accounts, doc)
CREATE = sched("items[].salt", True)
CREATE["name"] = "schedule_per_item"
CREATE["pda"]["seeds"][1] = {"kind": "account", "path": "seat"}
CREATE["doc"] = "One schedule PDA per item; funded with item.total from the creator's native balance in the same transaction."
INIT = sched("params.salt", True)
INIT["pda"]["seeds"][1] = {"kind": "sender"}
IX = {
    "Create": (["items"], None, "creator", [SEAT, CREATE], "Creator -> own seat. Creates and funds one schedule per item (native transfer creator -> PDA, then Init to the PDA); any failure fails the whole transaction. Invalid params fail with InvalidParams."),
    "Init": (["params"], "seat of the creator", None, [INIT], "Internal: seat -> fresh schedule PDA, sent with the funding transfer. The PDA must equal the (sender, salt) derivation and be empty (AlreadyExists); sender becomes creator. Emits ScheduleCreated."),
    "Claim": (None, None, "beneficiary", [SEAT, sched("schedule"), other("to", "arg", "to", "Receives the claimed native amount (any account or private-account alias).")], "Beneficiary -> own seat -> schedule. Pays everything vested at 'now' to 'to'. Timed schedules are valid only in blocks with timestamp >= now. Emits Claimed."),
    "Cancel": (None, None, "cancel authority", [SEAT, sched("schedule"), other("creator", "state", "creator", "Receives the unvested refund (omitted when it is 0).")], "Cancel authority -> own seat -> schedule. Returns what is unvested at 'not_after' to the creator; the vested part stays claimable. Timed schedules are valid only in blocks with timestamp <= not_after. Emits Cancelled."),
    "MakeIrrevocable": (None, None, "cancel authority", [SEAT, sched("schedule")], "Cancel authority -> own seat -> schedule. Gives up cancellation for good. Emits MadeIrrevocable."),
    "SignalMilestone": (None, None, "milestone authority", [SEAT, sched("schedule")], "Milestone authority -> own seat -> schedule. Unlocks tranche 'index' of a Milestones schedule. Emits MilestoneSignalled."),
    "TransferBeneficiary": (None, None, "beneficiary", [SEAT, sched("schedule")], "Beneficiary of a transferable schedule -> own seat -> schedule. Hands the position to 'to'. Emits BeneficiaryTransferred."),
}
EVENT_DOC = {
    "ScheduleCreated": "Init: schedule created and funded.",
    "Claimed": "Claim: 'at' is the stated timestamp (0 for milestone and cancelled schedules).",
    "Cancelled": "Cancel: refunded = unvested part returned to the creator, vested = new total.",
    "MadeIrrevocable": "MakeIrrevocable.",
    "MilestoneSignalled": "SignalMilestone: tranche index unlocked, amount = its size.",
    "BeneficiaryTransferred": "TransferBeneficiary.",
}
NOTES = (
    "Hand-written signer/account tables, parsed types. Follows the SPEL JSON shape; the SPEL tool itself is pinned "
    "to an older LEZ and cannot parse this program. One borsh Msg enum, tag = variant_index (u8). Users send every Msg except Init to "
    "their own account actor under the program (the 'seat', signed); the seat forwards it (Create: Init) to the schedule PDA, which "
    "treats the sending account as the caller. Schedule address = AccountId::for_public_pda(program, seed), "
    "seed = sha256('vesting/schedule/v1' || creator (32 bytes) || salt u64 LE). The schedule PDA's native balance is the escrow. "
    "Timestamps are LEZ milliseconds. Extra keys (variant_index, doc, internal, sender, signer_role, address, events, notes) are outside SPEL's schema."
)


def build(problems):
    m = re.search(r"pub fn schedule_seed\(creator: &AccountId, salt: u64\)[^{]*\{(.*?)^\}", TEXT, re.S | re.M).group(1)
    assert re.findall(r"update\((.*?)\);", m) == ['b"vesting/schedule/v1"', "creator.value()", "salt.to_le_bytes()"], "schedule_seed changed: update gen_idl.py"
    for t in ("Schedule", "Params", "Curve", "Msg", "Event"):
        define(t)
    assert [v["name"] for v in types["Msg"]["variants"]] == list(IX), "Msg variants changed: update IX in gen_idl.py"
    ins = []
    for i, v in enumerate(types["Msg"]["variants"]):
        names, sender, role, accs, doc = IX[v["name"]]
        args = [{"name": (names[j] if names else f["name"]), "type": f["type"]} for j, f in enumerate(v["fields"])]
        paths = {a["name"] for a in args}
        for a in accs:
            for s in a.get("pda", {}).get("seeds", []) + [a.get("address", {})]:
                if s.get("kind") == "arg":
                    head = s["path"].split("[")[0].split(".")[0]
                    assert head in paths, f"{v['name']}: {s['path']} is not an argument"
        x = {"name": re.sub(r"(?<!^)(?=[A-Z])", "_", v["name"]).lower(), "accounts": accs, "args": args,
             "execution": {"public": True, "private_owned": False}, "variant": v["name"], "variant_index": i, "doc": doc}
        if sender:
            x["internal"] = True
            x["sender"] = sender
        else:
            x["signer_role"] = role
        ins.append(x)
    evs = events(problems)
    sch = {k: v for k, v in types["Schedule"].items() if k != "name"}
    return {
        "version": "0.1.0", "name": "vesting", "instructions": ins,
        "accounts": [{"name": "Schedule", "type": sch, "doc": "schedule PDA: seed sha256('vesting/schedule/v1' || creator || salt u64 LE); state = borsh(Schedule); native balance = escrow."}],
        "types": [types[k] for k in sorted(types)], "errors": errors(), "spec": "0.1.0",
        "metadata": {"name": "vesting", "version": "0.1.0"}, "instruction_type": "vesting::Msg",
        "events": evs, "notes": NOTES,
    }


def main():
    problems = []
    out = json.dumps(build(problems), indent=2) + "\n"
    p = ROOT / "idl" / "vesting.idl.json"
    if "--check" not in sys.argv:
        p.write_text(out)
        print(f"wrote {p}")
    elif not p.exists() or p.read_text() != out:
        problems.append(f"DRIFT: {p} differs from the Rust source; run python3 idl/gen_idl.py")
    for s in problems:
        print(s)
    if "--check" in sys.argv and not problems:
        print("ok: vesting.idl.json (selectors, error codes, seed tag verified)")
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
