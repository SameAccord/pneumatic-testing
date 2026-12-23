"""The comparison workload on Python Playwright. `examples/bench_flow.rs` does the same steps
with pneumatic's Rust API and writes the same JSON, so the comparison is the driver and nothing
else.

    python bench/compare_flow.py --url http://127.0.0.1:8099/ \
        --exe PATH_TO_CHROME [--actions 50] [--contexts 4] [--loops 2] [--json out.json]

Phases, each timed:
  startup  import, start the driver, launch the browser, open a context and page, load /bench
  actions  on the fixture's /bench page (nothing on it waits), --actions rounds of: goto, fill,
           click, text_content, input_value, is_visible, evaluate, a 50-row table read, and a
           screenshot every 5th round
  flows    --loops x --contexts sign-in-and-search flows, one at a time, each in a fresh context
           (the fixture's flow has about 2.1 s of deliberate delays: login render, overlays,
           search; both drivers wait them out)
"""
import argparse, json, sys, time

perf = time.perf_counter

RECORDS = {"REC-0042": "Example, Alice", "REC-0043": "Sample, Bruno", "REC-0044": "Demo, Chandra"}


def flow(page, base, rid):
    page.goto(base)
    page.fill("#username", "qa.user")
    page.fill("#password", "fixture-password")
    page.click("#signin")
    page.fill("#record", rid)
    page.click("#go")
    shown = page.text_content("#result .name")
    assert shown == RECORDS[rid], f"{rid}: page shows {shown!r}, expected {RECORDS[rid]!r}"
    return page.evaluate("document.querySelectorAll('#activity tbody tr').length")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--exe", required=True, help="the browser binary, the same for both drivers")
    ap.add_argument("--actions", type=int, default=50)
    ap.add_argument("--contexts", type=int, default=4)
    ap.add_argument("--loops", type=int, default=2)
    ap.add_argument("--json")
    a = ap.parse_args()
    base = a.url if a.url.endswith("/") else a.url + "/"
    bench = base + "bench"
    out = {"driver": "playwright", "exe": a.exe, "startup_ms": {}, "actions_ms": {}, "flows_s": []}
    st = out["startup_ms"]

    t = perf()
    from playwright.sync_api import sync_playwright
    st["import"] = (perf() - t) * 1000

    t = perf()
    p = sync_playwright().start()
    st["start_driver"] = (perf() - t) * 1000
    t = perf()
    browser = p.chromium.launch(headless=True, executable_path=a.exe)
    st["launch_browser"] = (perf() - t) * 1000
    t = perf()
    ctx = browser.new_context(viewport={"width": 1280, "height": 720})
    page = ctx.new_page()
    st["new_context_and_page"] = (perf() - t) * 1000
    t = perf()
    page.goto(bench)
    page.wait_for_selector("#rows tbody tr")
    st["first_page"] = (perf() - t) * 1000
    st["total"] = sum(st.values())

    acts = out["actions_ms"]

    def timed(name, fn):
        s = perf()
        r = fn()
        acts.setdefault(name, []).append((perf() - s) * 1000)
        return r

    table_js = "[...document.querySelectorAll('#rows tbody tr')].map(r => r.innerText)"
    for i in range(a.actions):
        timed("goto", lambda: page.goto(bench))
        timed("fill", lambda: page.fill("#name", f"Name {i}"))
        timed("click", lambda: page.click("#inc"))
        got = timed("text_content", lambda: page.text_content("#count"))
        assert got == "1", f"click did not register: count is {got!r}"
        assert timed("input_value", lambda: page.input_value("#name")) == f"Name {i}"
        assert timed("is_visible", lambda: page.is_visible("#inc"))
        assert timed("evaluate", lambda: page.evaluate("1 + 1")) == 2
        assert len(timed("table_read_50_rows", lambda: page.evaluate(table_js))) == 50
        if i % 5 == 0:
            timed("screenshot", lambda: page.screenshot())
    ctx.close()

    ids = list(RECORDS)
    for lp in range(a.loops):
        for i in range(a.contexts):
            s = perf()
            c = browser.new_context(viewport={"width": 1280, "height": 720})
            flow(c.new_page(), base, ids[i % len(ids)])
            c.close()
            out["flows_s"].append(perf() - s)

    t = perf()
    browser.close()
    p.stop()
    st["shutdown"] = (perf() - t) * 1000
    text = json.dumps(out, indent=1)
    if a.json:
        open(a.json, "w", encoding="utf-8").write(text)
    else:
        print(text)


if __name__ == "__main__":
    sys.exit(main())
