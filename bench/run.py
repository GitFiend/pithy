#!/usr/bin/env python3
"""Runs the benchmarks: each directory in bench/ with a main.pithy and a
main.rs, the same program in Pithy and in Rust.

Each program is built three ways: Pithy with `pithy build --release`, Rust
with `rustc -C opt-level=3`, as Cargo's release profile does, and Rust
again with overflow checks on, since Pithy always traps on overflow. Each
is run once to count its allocations and check that the three print the
same, then timed over several runs.

    bench/run.py                 every benchmark, 5 timed runs each
    bench/run.py nbody sieve     only these
    bench/run.py --runs 10
    bench/run.py --no-record     do not add the results to results.csv

The table gives the median and fastest run, the median against plain
Rust's, peak memory, the number of allocations and the median CPU time,
which is more than the wall time in a program with threads. Results are added to
bench/results.csv with the date and commit, so that a change shows up
against the runs before it.
"""

import argparse
import csv
import datetime
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

BENCH = Path(__file__).resolve().parent
ROOT = BENCH.parent
BUILD = BENCH / "build"
IMPLS = ["pithy", "rust", "rust-checked"]


def sh(*cmd, **kw):
    subprocess.run(cmd, check=True, **kw)


def compiler():
    """The C compiler for Pithy's builds, chosen as `compiler` in src/cc.rs
    does. Passed on as $CC, so that the one recorded is the one used."""
    return os.environ.get("CC") or ("clang" if shutil.which("clang") else "cc")


def build(names):
    sh("cargo", "build", "--quiet", "--release", cwd=ROOT)
    pithy = ROOT / "target" / "release" / "pithy"
    BUILD.mkdir(exist_ok=True)
    shim = BUILD / ("alloc_count.dylib" if sys.platform == "darwin" else "alloc_count.so")
    sh("cc", "-O2", "-shared", "-fPIC", "-o", shim, BENCH / "alloc_count.c")
    for name in names:
        src, out = BENCH / name, BUILD / name
        out.mkdir(exist_ok=True)
        sh(pithy, "build", "--release", src / "main.pithy", "-o", out / "pithy", env=dict(os.environ, CC=compiler()))
        rustc = ["rustc", "--edition", "2024", "-C", "opt-level=3", src / "main.rs"]
        sh(*rustc, "-o", out / "rust")
        sh(*rustc, "-C", "overflow-checks=on", "-o", out / "rust-checked")
    return shim


def run_once(exe, env=None):
    """Runs the program, giving its output, wall time, CPU time and peak memory."""
    start = time.perf_counter()
    proc = subprocess.Popen([exe], stdout=subprocess.PIPE, env=env)
    out = proc.stdout.read()
    _, status, usage = os.wait4(proc.pid, 0)
    elapsed = time.perf_counter() - start
    proc.returncode = os.waitstatus_to_exitcode(status)
    if proc.returncode != 0:
        sys.exit(f"{exe} exited with status {proc.returncode}")
    # Bytes on macOS, kilobytes on Linux.
    peak = usage.ru_maxrss if sys.platform == "darwin" else usage.ru_maxrss * 1024
    return out, elapsed, usage.ru_utime + usage.ru_stime, peak


def allocations(exe, shim):
    with tempfile.NamedTemporaryFile(mode="r") as f:
        env = dict(os.environ, BENCH_ALLOCS=f.name)
        env["DYLD_INSERT_LIBRARIES" if sys.platform == "darwin" else "LD_PRELOAD"] = str(shim)
        out, _, _, _ = run_once(exe, env)
        text = f.read().strip()
    return out, int(text) if text else None


def commit():
    rev = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(["git", "diff", "--quiet", "HEAD"], cwd=ROOT).returncode != 0
    return rev + ("+" if dirty else "")


def machine():
    """The system, the architecture and the CPU model, such as `Linux x86_64
    AMD Ryzen 7 7800X3D 8-Core Processor`, so that times from different
    machines are not compared. Without the model where it cannot be read."""
    cpu = ""
    if platform.system() == "Darwin":
        cpu = subprocess.run(
            ["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True
        ).stdout.strip()
    else:
        try:
            with open("/proc/cpuinfo") as f:
                for line in f:
                    if line.startswith("model name"):
                        cpu = line.split(":", 1)[1].strip()
                        break
        except OSError:
            pass
    return " ".join(p for p in (platform.system(), platform.machine(), cpu) if p)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("names", nargs="*", help="benchmarks to run (default: all)")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--no-record", action="store_true")
    args = parser.parse_args()

    found = sorted(
        d.name for d in BENCH.iterdir() if (d / "main.pithy").exists() and (d / "main.rs").exists()
    )
    names = args.names or found
    for name in names:
        if name not in found:
            sys.exit(f"no benchmark {name!r}; there are {', '.join(found)}")
    shim = build(names)

    rows = []
    for name in names:
        outputs, allocs, times, cpus, peaks = {}, {}, {}, {}, {}
        for impl in IMPLS:
            exe = BUILD / name / impl
            outputs[impl], allocs[impl] = allocations(exe, shim)
            runs = [run_once(exe) for _ in range(args.runs)]
            times[impl] = [t for _, t, _, _ in runs]
            cpus[impl] = [c for _, _, c, _ in runs]
            peaks[impl] = max(p for _, _, _, p in runs)
        if len(set(outputs.values())) != 1:
            for impl in IMPLS:
                print(f"--- {name} {impl}:\n{outputs[impl].decode()}", file=sys.stderr)
            sys.exit(f"{name}: the programs print different things")
        base = statistics.median(times["rust"])
        for impl in IMPLS:
            median = statistics.median(times[impl])
            rows.append(
                {
                    "bench": name,
                    "impl": impl,
                    "median_s": f"{median:.3f}",
                    "min_s": f"{min(times[impl]):.3f}",
                    "vs_rust": f"{median / base:.2f}",
                    "peak_mb": f"{peaks[impl] / 1e6:.1f}",
                    "allocs": "" if allocs[impl] is None else str(allocs[impl]),
                    "cpu_s": f"{statistics.median(cpus[impl]):.3f}",
                }
            )
        print(f"{name}: done", file=sys.stderr)

    cols = ["bench", "impl", "median_s", "min_s", "vs_rust", "peak_mb", "allocs", "cpu_s"]
    widths = {c: max(len(c), *(len(r[c]) for r in rows)) for c in cols}
    print("  ".join(c.ljust(widths[c]) for c in cols))
    for r in rows:
        print("  ".join(r[c].rjust(widths[c]) if c not in ("bench", "impl") else r[c].ljust(widths[c]) for c in cols))

    if not args.no_record:
        path = BENCH / "results.csv"
        new = not path.exists()
        stamp = datetime.datetime.now().isoformat(timespec="minutes")
        where = machine()
        version = subprocess.run([compiler(), "--version"], capture_output=True, text=True)
        cc = version.stdout.partition("\n")[0]
        with path.open("a", newline="") as f:
            w = csv.writer(f)
            if new:
                w.writerow(["date", "commit", "machine", "runs", *cols, "cc"])
            for r in rows:
                w.writerow([stamp, commit(), where, args.runs, *(r[c] for c in cols), cc if r["impl"] == "pithy" else ""])
        print(f"added to {path.relative_to(ROOT)}", file=sys.stderr)


if __name__ == "__main__":
    main()
