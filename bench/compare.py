"""Python Playwright vs pneumatic's Rust API on the same browser binaries.

Runs `bench/compare_flow.py` (Playwright) and `examples/bench_flow.rs` (pneumatic, one flow at a
time and all at once) several times each, in rotating order, while sampling the
whole process tree every 50 ms with psutil. Memory and CPU are split into the driver side
(python, node, the Rust binary) and the browser side (chrome / chrome-headless-shell).

    cargo build --release --example fixture_server --example bench_flow
    target/release/examples/fixture_server 127.0.0.1:8099 &
    pip install playwright psutil
    python bench/compare.py --url http://127.0.0.1:8099/ --browser chrome=PATH [--browser shell=PATH] \
        [--reps 3] [--out bench/compare-results]

Writes raw.json (every run) and summary.md (medians) to --out.

Memory: RSS double-counts pages Chromium's processes share; USS (private bytes) does not, so the
USS sum is the fairer total. CPU: user + system seconds per process, last value seen before it
exited, so up to 50 ms per process may be missed (the same for every driver).
"""
import argparse, json, os, statistics, subprocess, sys, time
from pathlib import Path

import psutil

ROOT = Path(__file__).resolve().parent.parent


def side(name):
    n = name.lower()
    return "browser" if ("chrom" in n or "headless" in n or "msedge" in n) else "driver"


def measure(cmd):
    """Run cmd; return (exit code, wall s, peak memory per side, CPU s per side, peak processes)."""
    t0 = time.perf_counter()
    proc = subprocess.Popen(cmd, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    root = psutil.Process(proc.pid)
    peak = {k: {"rss": 0.0, "uss": 0.0} for k in ("driver", "browser", "total")}
    cpu = {}  # pid -> (side, seconds)
    nprocs = 0
    while proc.poll() is None:
        try:
            procs = [root] + root.children(recursive=True)
        except psutil.Error:
            procs = []
        sums = {"driver": [0.0, 0.0], "browser": [0.0, 0.0]}
        n = 0
        for p in procs:
            try:
                s = side(p.name())
                m = p.memory_full_info()
                t = p.cpu_times()
                cpu[p.pid] = (s, t.user + t.system)
                sums[s][0] += m.rss / 2**20
                sums[s][1] += m.uss / 2**20
                n += 1
            except psutil.Error:
                pass
        nprocs = max(nprocs, n)
        for s in ("driver", "browser"):
            peak[s]["rss"] = max(peak[s]["rss"], sums[s][0])
            peak[s]["uss"] = max(peak[s]["uss"], sums[s][1])
        peak["total"]["rss"] = max(peak["total"]["rss"], sums["driver"][0] + sums["browser"][0])
        peak["total"]["uss"] = max(peak["total"]["uss"], sums["driver"][1] + sums["browser"][1])
        time.sleep(0.05)
    out = proc.stdout.read()
    wall = time.perf_counter() - t0
    cpu_side = {"driver": 0.0, "browser": 0.0}
    for s, v in cpu.values():
        cpu_side[s] += v
    if proc.returncode != 0:
        print(out[-3000:], file=sys.stderr)
    return proc.returncode, wall, peak, cpu_side, nprocs


def pct(xs, q):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(round(q * (len(xs) - 1))))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--browser", action="append", required=True, help="label=path, repeatable")
    ap.add_argument("--reps", type=int, default=3)
    ap.add_argument("--actions", type=int, default=50)
    ap.add_argument("--contexts", type=int, default=4)
    ap.add_argument("--loops", type=int, default=2)
    ap.add_argument("--out", default="bench/compare-results")
    a = ap.parse_args()
    out = ROOT / a.out
    out.mkdir(parents=True, exist_ok=True)
    py = sys.executable
    rust = str(ROOT / "target" / "release" / "examples" / ("bench_flow.exe" if os.name == "nt" else "bench_flow"))
    common = ["--url", a.url, "--actions", str(a.actions), "--contexts", str(a.contexts), "--loops", str(a.loops)]
    drivers = {
        "playwright-python": lambda exe, j: [py, "bench/compare_flow.py", "--exe", exe, "--json", j] + common,
        "pneumatic-rust": lambda exe, j: [rust, "--exe", exe, "--json", j] + common,
        "pneumatic-rust-concurrent": lambda exe, j: [rust, "--exe", exe, "--json", j, "--concurrent"] + common,
    }
    browsers = [b.split("=", 1) for b in a.browser]
    runs = []
    names = list(drivers)
    for rep in range(a.reps):
        order = names[rep % len(names):] + names[:rep % len(names)]  # rotate so no driver always goes first
        for blabel, exe in browsers:
            for d in order:
                j = str(out / f"run-{d}-{blabel}-{rep}.json")
                code, wall, peak, cpu, nprocs = measure(drivers[d](exe, j))
                rec = {"driver": d, "browser": blabel, "rep": rep, "exit": code, "wall_s": wall,
                       "peak_mb": peak, "cpu_s": cpu, "max_processes": nprocs}
                if code == 0:
                    rec["workload"] = json.load(open(j, encoding="utf-8"))
                os.remove(j) if os.path.exists(j) else None
                runs.append(rec)
                print(f"{blabel:7} {d:21} rep {rep}: exit {code}, {wall:5.1f}s, "
                      f"driver {peak['driver']['uss']:6.1f} MB, browser {peak['browser']['uss']:6.1f} MB (USS), "
                      f"CPU driver {cpu['driver']:.2f}s browser {cpu['browser']:.2f}s", flush=True)
    meta = {"when": time.strftime("%Y-%m-%d %H:%M"), "os": f"{sys.platform} {os.cpu_count()} CPUs",
            "memory_gb": round(psutil.virtual_memory().total / 2**30, 1), "browsers": dict(browsers),
            "args": vars(a)}
    try:
        import importlib.metadata as m
        meta["playwright"] = m.version("playwright")
    except Exception:
        pass
    json.dump({"meta": meta, "runs": runs}, open(out / "raw.json", "w", encoding="utf-8"), indent=1)
    write_summary(out, meta, runs, names, [b for b, _ in browsers])


def write_summary(out, meta, runs, names, blabels):
    med = statistics.median
    lines = [f"# Python Playwright vs pneumatic ({meta['when']})", "",
             f"{meta['os']}, {meta['memory_gb']} GB; Playwright {meta.get('playwright', '?')}; "
             f"medians of {meta['args']['reps']} runs; {meta['args']['actions']} action rounds, "
             f"{meta['args']['loops']} x {meta['args']['contexts']} flows.", ""]
    for b in blabels:
        ok = {d: [r for r in runs if r["driver"] == d and r["browser"] == b and r["exit"] == 0] for d in names}
        lines += [f"## {b}: `{meta['browsers'][b]}`", "",
                  "| | " + " | ".join(names) + " |", "|---|" + "---|" * len(names)]

        def row(label, f, fmt="{:.1f}"):
            cells = []
            for d in names:
                rs = ok[d]
                cells.append(fmt.format(med([f(r) for r in rs])) if rs else "failed")
            lines.append(f"| {label} | " + " | ".join(cells) + " |")

        row("Driver peak memory, USS MB", lambda r: r["peak_mb"]["driver"]["uss"])
        row("Driver peak memory, RSS MB", lambda r: r["peak_mb"]["driver"]["rss"])
        row("Browser peak memory, USS MB", lambda r: r["peak_mb"]["browser"]["uss"])
        row("Total peak memory, USS MB", lambda r: r["peak_mb"]["total"]["uss"])
        row("Driver CPU s", lambda r: r["cpu_s"]["driver"], "{:.2f}")
        row("Browser CPU s", lambda r: r["cpu_s"]["browser"], "{:.2f}")
        row("Wall time s", lambda r: r["wall_s"])
        row("Startup to first page, ms", lambda r: r["workload"]["startup_ms"]["total"], "{:.0f}")
        row("  of which launch browser, ms", lambda r: r["workload"]["startup_ms"]["launch_browser"], "{:.0f}")
        row("Shutdown, ms", lambda r: r["workload"]["startup_ms"]["shutdown"], "{:.0f}")
        row("Sign-in-and-search flow, s (median)", lambda r: med(r["workload"]["flows_s"]), "{:.2f}")
        row("All flows, s", lambda r: sum(r["workload"]["flows_s"]), "{:.2f}")
        acts = sorted({k for d in names for r in ok[d] for k in r["workload"]["actions_ms"]})
        lines += ["", "Per action, ms: median / p95 over every call in every run", "",
                  "| Action | " + " | ".join(names) + " |", "|---|" + "---|" * len(names)]
        for act in acts:
            cells = []
            for d in names:
                xs = [x for r in ok[d] for x in r["workload"]["actions_ms"].get(act, [])]
                cells.append(f"{med(xs):.2f} / {pct(xs, 0.95):.2f}" if xs else "-")
            lines.append(f"| {act} | " + " | ".join(cells) + " |")
        failed = [r for r in runs if r["browser"] == b and r["exit"] != 0]
        if failed:
            lines += ["", "Failed runs: " + ", ".join(f"{r['driver']} rep {r['rep']}" for r in failed)]
        lines.append("")
    (out / "summary.md").write_text("\n".join(lines), encoding="utf-8")
    print("\n".join(lines))


if __name__ == "__main__":
    main()
