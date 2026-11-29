"""Summarize a Pithy diagnostics log: per session, and per error id.

usage: python3 tools/diagsum.py <log dir> [session prefix]
"""
import collections, json, sys
from pathlib import Path

d = Path(sys.argv[1])
prefix = sys.argv[2] if len(sys.argv) > 2 else ""
lines = [json.loads(l) for l in (d / "log.jsonl").read_text().splitlines() if l.strip()]
lines = [l for l in lines if (l.get("session") or "").startswith(prefix)]
by_session = collections.defaultdict(list)
for l in lines:
    by_session[l["session"]].append(l)

compiling = {"build", "run", "test", "emit-c"}
ids = collections.Counter()
id_sessions = collections.defaultdict(set)
id_examples = collections.defaultdict(list)
# An "episode" for an id: consecutive compiles in a session where it appears.
id_streak_max = collections.Counter()

for s, ls in by_session.items():
    comp = [l for l in ls if l["args"] and l["args"][0] in compiling]
    docs = [l for l in ls if l["args"] and l["args"][0] == "doc"]
    # A build ends at `cc` when it works too, so there only its exit says.
    fails = [l for l in comp
             if l["stage"] in ("load", "compile") or (l["stage"] == "cc" and l["exit"] != 0)]
    ok = any(l["stage"] == "run" and l["exit"] == 0 for l in comp)
    print(f"{s}: {len(comp)} compiles, {len(fails)} failed, {len(docs)} doc lookups, "
          f"ended {'ok' if comp and comp[-1]['exit'] == 0 else 'NOT ok'}")
    streak = collections.Counter()
    for l in comp:
        here = {x["id"] for x in l["diags"]}
        for x in l["diags"]:
            ids[x["id"]] += 1
            id_sessions[x["id"]].add(s)
            if len(id_examples[x["id"]]) < 4 and x["msg"] not in id_examples[x["id"]]:
                id_examples[x["id"]].append(x["msg"])
        for i in list(streak):
            if i not in here:
                streak[i] = 0
        for i in here:
            streak[i] += 1
            id_streak_max[i] = max(id_streak_max[i], streak[i])
        for e in l["errors"]:
            if l["stage"] == "cc":
                print(f"  C COMPILE ERROR (compiler bug?): {e[:300]!r}")

print("\nerror ids, most frequent first (count, sessions, longest run of consecutive compiles):")
for i, n in ids.most_common():
    print(f"  {n:3} {len(id_sessions[i])} {id_streak_max[i]:2}  {i}")
    for m in id_examples[i]:
        print(f"         - {m[:160]}")
