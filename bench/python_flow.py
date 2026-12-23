"""The same flow as examples/test_flow.rs, written with Python Playwright (sync API), so the two
can be measured side by side against the same local fixture and the same Chromium binary.

    python bench/python_flow.py --url http://127.0.0.1:8099/ [--contexts N] [--loops N] [--block-images]

Chromium: PNEUMATIC_CHROME if set (use the same binary for both runs), else Playwright's own.
"""
import argparse, os, time
from playwright.sync_api import sync_playwright

RECORDS = {"REC-0042": "Example, Alice", "REC-0043": "Sample, Bruno", "REC-0044": "Demo, Chandra"}

def flow(page, base, id):
    page.goto(base)
    page.fill("#username", "qa.user")
    page.fill("#password", "fixture-password")
    page.click("#signin")
    page.fill("#record", id)
    page.click("#go")
    shown = page.text_content("#result .name")
    want = RECORDS[id]
    assert shown == want, f"{id}: page shows {shown!r}, expected {want!r}"
    return page.evaluate("document.querySelectorAll('#activity tbody tr').length")

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--contexts", type=int, default=1)
    ap.add_argument("--loops", type=int, default=1)
    ap.add_argument("--block-images", action="store_true")
    ap.add_argument("--no-sandbox", action="store_true")
    a = ap.parse_args()
    exe = os.environ.get("PNEUMATIC_CHROME") or None
    args = ["--no-sandbox"] if a.no_sandbox else []
    t0 = time.time()
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, executable_path=exe, args=args)
        print("Chromium", browser.version, f"{a.contexts} context(s), {a.loops} loop(s)")
        ids = list(RECORDS)
        for lp in range(a.loops):
            # sync API is one thread: run the contexts' steps interleaved by opening them all first
            ctxs = []
            for i in range(a.contexts):
                ctx = browser.new_context(viewport={"width": 1280, "height": 720})
                if a.block_images:
                    ctx.route("**/*", lambda r: r.abort() if r.request.resource_type in ("image", "font") else r.continue_())
                ctxs.append((i, ctx, ctx.new_page()))
            for i, ctx, page in ctxs:
                s = time.time()
                rows = flow(page, a.url, ids[i % len(ids)])
                print(f"loop {lp} context {i}: pass in {time.time()-s:.2f}s, activity rows {rows}")
            for _, ctx, _ in ctxs:
                ctx.close()
        browser.close()
    print(f"done in {time.time()-t0:.2f}s")

if __name__ == "__main__":
    main()
