"""Summarize a Pithy diagnostics log: per session, per kind of error, and the
tests that compiled but failed.

usage: python3 tools/diagsum.py <log dir> [session prefix] [--diffs]

--diffs shows, for each test failure episode, the edits between its first
failing run and the run where it passed.
"""
import collections, difflib, json, os, re, sys
from pathlib import Path

args = [a for a in sys.argv[1:] if not a.startswith("--")]
show_diffs = "--diffs" in sys.argv[1:]
d = Path(args[0])
prefix = args[1] if len(args) > 1 else ""
lines = [json.loads(l) for l in (d / "log.jsonl").read_text().splitlines() if l.strip()]
lines = [l for l in lines if (l.get("session") or "").startswith(prefix)]


def kind(diag):
    """An error's message without the names in it. The `id` names a line of the
    compiler, which moves as the compiler changes. What follows a `;` is
    advice, which also changes and depends on the program."""
    msg = re.sub(r"`[^`]*`", "`_`", diag["msg"])
    return re.split(r"; ", msg)[0][:150]


def distinct(diags):
    """The errors of one command, each once. `pithy check` used to log an error
    of a shared package again for every package that imports it."""
    return list({(x["file"], x["line"], x["col"], x["id"]): x for x in diags}.values())


by_session = collections.defaultdict(list)
for l in lines:
    l["diags"] = distinct(l["diags"])
    by_session[l["session"]].append(l)

# `check` stops before C, so its stage is "check" whether it worked or not.
compiling = {"build", "run", "test", "emit-c", "check"}
ids = collections.Counter()
id_sessions = collections.defaultdict(set)
id_examples = collections.defaultdict(list)
# An "episode" for a kind of error: consecutive compiles in a session where it appears.
id_streak_max = collections.Counter()

for s, ls in by_session.items():
    comp = [l for l in ls if l["args"] and l["args"][0] in compiling]
    docs = [l for l in ls if l["args"] and l["args"][0] == "doc"]
    # A build ends at `cc` when it works too, so there only its exit says.
    fails = [l for l in comp
             if l["stage"] in ("load", "compile")
             or (l["stage"] in ("cc", "check") and l["exit"] != 0)]
    ok = any(l["stage"] == "run" and l["exit"] == 0 for l in comp)
    test_runs = [l for l in ls if l.get("tests")]
    test_fails = sum(not t["ok"] for l in test_runs for t in l["tests"])
    print(f"{s}: {len(comp)} compiles, {len(fails)} failed, {len(docs)} doc lookups, "
          f"{len(test_runs)} test runs with {test_fails} failing tests, "
          f"ended {'ok' if comp and comp[-1]['exit'] == 0 else 'NOT ok'}")
    streak = collections.Counter()
    for l in comp:
        here = {kind(x) for x in l["diags"]}
        for x in l["diags"]:
            k = kind(x)
            ids[k] += 1
            id_sessions[k].add(s)
            if len(id_examples[k]) < 4 and x["msg"] not in id_examples[k]:
                id_examples[k].append(x["msg"])
        for i in list(streak):
            if i not in here:
                streak[i] = 0
        for i in here:
            streak[i] += 1
            id_streak_max[i] = max(id_streak_max[i], streak[i])
        for e in l["errors"]:
            if l["stage"] == "cc":
                print(f"  C COMPILE ERROR (compiler bug?): {e[:300]!r}")

print("\nerrors by message, most frequent first (count, sessions, longest run of consecutive compiles):")
for i, n in ids.most_common():
    print(f"  {n:3} {len(id_sessions[i])} {id_streak_max[i]:2}  {i}")
    for m in id_examples[i]:
        print(f"         - {m[:160]}")


# Tests that compiled but failed. An episode is a test failing in one or more
# runs of a session, until it passes or the session ends. What changed from
# its first failing run to the run where it passed says whether the code was
# wrong, or the test's idea of what the code does. An episode either starts
# at the test's first run in the session, which for a test just written
# means it never passed, or after it passed, which means an edit broke it.


def test_key(l, t):
    # `pithy test` of one file runs the tests of that file in its package.
    pkg = t["package"]
    if pkg.endswith(".pithy"):
        pkg = os.path.dirname(pkg)
    return os.path.normpath(os.path.join(l["cwd"], pkg)), t["name"]


def trap_kind(t):
    if t.get("trap"):
        return t["trap"]
    return f"killed by signal {t['signal']}" if t.get("signal") else "failed without a trap"


def changed(a, b):
    """The names of the files that differ between two log lines."""
    fa = {f["name"]: f["hash"] for f in a["files"]}
    fb = {f["name"]: f["hash"] for f in b["files"]}
    return sorted(n for n in fa.keys() | fb.keys() if fa.get(n) != fb.get(n))


def blob(h):
    if h is None:
        return []
    try:
        return (d / "blobs" / h).read_text(errors="replace").splitlines()
    except OSError:
        return []


def diff(a, b, limit=60):
    fa = {f["name"]: f["hash"] for f in a["files"]}
    fb = {f["name"]: f["hash"] for f in b["files"]}
    out = []
    for n in changed(a, b):
        out += difflib.unified_diff(blob(fa.get(n)), blob(fb.get(n)), n, n, lineterm="", n=1)
    return out[:limit] + ([f"... {len(out) - limit} more lines"] if len(out) > limit else [])


FIXED = {"test": "fixed by changing the test", "code": "fixed by changing the code",
         "both": "fixed by changing the test and the code",
         "nothing": "passed with no file changed (flaky?)"}

episodes = []
for s, ls in by_session.items():
    seen = set()
    open_eps = {}
    for l in ls:
        filtered = any(a == "--filter" or a.endswith(".pithy") for a in l["args"] or [])
        ran = set()
        for t in l.get("tests") or []:
            k = test_key(l, t)
            ran.add(k)
            if not t["ok"]:
                ep = open_eps.get(k)
                if ep is None:
                    ep = open_eps[k] = {"session": s, "key": k, "first_run": k not in seen,
                                        "first": l, "result": t, "runs": 0, "traps": set()}
                ep["runs"] += 1
                ep["traps"].add(trap_kind(t))
            elif k in open_eps:
                ep = open_eps.pop(k)
                files = changed(ep["first"], l)
                tests = any(f.endswith("_test.pithy") for f in files)
                code = any(not f.endswith("_test.pithy") for f in files)
                ep["end"] = {(True, False): "test", (False, True): "code",
                             (True, True): "both"}.get((tests, code), "nothing")
                ep["last"] = l
                episodes.append(ep)
            seen.add(k)
        # A test missing from an unfiltered run of its package was removed
        # or renamed.
        if not filtered and l.get("tests"):
            packages = {k[0] for k in ran}
            for k in [k for k in open_eps if k[0] in packages and k not in ran]:
                ep = open_eps.pop(k)
                ep["end"] = "removed"
                episodes.append(ep)
    for ep in open_eps.values():
        ep["end"] = "still failing"
        episodes.append(ep)

if episodes:
    traps = collections.Counter()
    trap_tests = collections.defaultdict(set)
    trap_sessions = collections.defaultdict(set)
    for ep in episodes:
        for k in ep["traps"]:
            traps[k] += 1
            trap_tests[k].add(ep["key"])
            trap_sessions[k].add(ep["session"])
    print("\ntest failure kinds, most frequent first (episodes, tests, sessions):")
    for k, n in traps.most_common():
        print(f"  {n:3} {len(trap_tests[k]):3} {len(trap_sessions[k]):3}  {k}")

    ends = collections.Counter((ep["end"], ep["first_run"]) for ep in episodes)
    print("\nepisodes by how they ended (fixed by changing the test, the code, both...),"
          " for tests that failed on their first run in the session / broke after passing:")
    for end in ["test", "code", "both", "nothing", "removed", "still failing"]:
        new, old = ends[(end, True)], ends[(end, False)]
        if new or old:
            print(f"  {end:14} {new:3} first run {old:3} after passing")

    print("\ntest failure episodes:")
    for ep in episodes:
        pkg, name = ep["key"]
        t = ep["result"]
        print(f"  {ep['session']}: {os.path.relpath(pkg, ep['first']['cwd'])} {name}"
              f"{' (first run)' if ep['first_run'] else ' (after passing)'}: failed {ep['runs']} run(s), "
              f"{FIXED.get(ep['end'], ep['end'])}")
        print(f"      {trap_kind(t)}{' at ' + t['loc'] if t.get('loc') else ''}")
        for line in t.get("output", "").splitlines()[-4:]:
            if not line.startswith("trap: "):
                print(f"      | {line[:160]}")
        if show_diffs and "last" in ep:
            for line in diff(ep["first"], ep["last"]):
                print(f"      {line}")
