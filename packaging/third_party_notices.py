#!/usr/bin/env python3
"""Write THIRD-PARTY-NOTICES.txt: the licence texts of everything compiled into Pneumatic's binaries.

    python packaging/third_party_notices.py            write the file
    python packaging/third_party_notices.py --check    fail when it is out of date (CI)

Run it after Cargo.lock changes. It needs only Python 3.9+ and cargo, and reads the licence files
that each crate ships in its own package. Covered: every crate the workspace links on Windows and
Linux with all features on (no build or test tools), axe-core and the Rust standard library.

Which text is shown: where a crate lets the user choose, its MIT text if it has one; otherwise
every licence file it ships. NOTICE files are always included, as Apache-2.0 asks.
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD-PARTY-NOTICES.txt"
TARGETS = ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]
LICENCE_FILE = re.compile(r"^(un)?licen[sc]e|^copying|^copyright|^notice", re.I)
RULE = "=" * 80

MIT_TERMS = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def linked_crates():
    """Registry packages reachable over normal dependencies on any of TARGETS."""
    found = {}
    for target in TARGETS:
        meta = json.loads(
            subprocess.run(
                ["cargo", "metadata", "--locked", "--all-features", "--format-version", "1",
                 "--filter-platform", target],
                cwd=ROOT, check=True, stdout=subprocess.PIPE,
            ).stdout
        )
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        todo, seen = list(meta["workspace_members"]), set()
        while todo:
            pid = todo.pop()
            if pid in seen:
                continue
            seen.add(pid)
            for dep in nodes[pid]["deps"]:
                if any(k["kind"] is None for k in dep["dep_kinds"]):
                    todo.append(dep["pkg"])
        found.update({p: packages[p] for p in seen if packages[p]["source"]})
    return sorted(found.values(), key=lambda p: (p["name"].lower(), p["version"]))


def read(path):
    text = path.read_bytes().decode("utf-8", errors="replace").lstrip("\ufeff")
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\f", "\n").split("\n")]
    return "\n".join(lines).strip("\n")


def licence_files(crate):
    folder = Path(crate["manifest_path"]).parent
    names = [f for f in folder.iterdir() if LICENCE_FILE.match(f.name)]
    files = []
    for f in sorted(names, key=lambda f: f.name.lower()):
        files += sorted(x for x in f.rglob("*") if x.is_file()) if f.is_dir() else [f]
    named = crate.get("license_file")
    if named and (folder / named).is_file() and (folder / named) not in files:
        files.append(folder / named)
    return [f for f in files if f.suffix.lower() not in (".rs", ".py", ".json", ".html")]


def texts(crate, siblings):
    """The licence texts to show for one crate."""
    spdx = (crate["license"] or "").replace("/", " OR ")
    choice = " OR " in spdx and " AND " not in spdx
    files = licence_files(crate)
    notices = [f for f in files if f.name.lower().startswith("notice")]
    licences = [f for f in files if f not in notices]
    if choice:
        mit = [f for f in licences if re.search(r"mit(?!-0)", f.name, re.I)]
        licences = mit or licences
    if licences:
        return [read(f) for f in licences + notices]
    # nothing in the package: another crate of the same project, else the standard MIT text
    for other in siblings:
        if other is not crate and other["license"] == crate["license"] and licence_files(other):
            return texts(other, [])
    if "MIT" in re.split(r"[ ()]+", spdx):
        who = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in crate["authors"])
        return [f"MIT License\n\nCopyright (c) {who or 'the ' + crate['name'] + ' authors'}\n\n{MIT_TERMS}"]
    sys.exit(f"{crate['name']} {crate['version']} ({spdx}) ships no licence file: add its text by hand")


def build():
    crates = linked_crates()
    by_repo = {}
    for c in crates:
        if c["repository"]:
            by_repo.setdefault(re.sub(r"(\.git)?/?$|/tree/.*$", "", c["repository"]), []).append(c)
    groups = {}
    for c in crates:
        repo = re.sub(r"(\.git)?/?$|/tree/.*$", "", c["repository"] or "")
        for text in texts(c, by_repo.get(repo, [])):
            key = re.sub(r"\s+", " ", text)
            groups.setdefault(key, (text, []))[1].append(f"{c['name']} {c['version']}")

    axe = (ROOT / "vendor/axe.min.js").read_text(encoding="utf-8")
    axe_version = re.search(r"axe v([\d.]+)", axe).group(1)
    axe_notice = re.search(r"Copyright \(c\) .*Deque.*", axe).group(0)

    out = [
        "THIRD-PARTY SOFTWARE IN PNEUMATIC",
        "",
        "Pneumatic itself is licensed under MIT or Apache-2.0, at your option (LICENSE-MIT,",
        "LICENSE-APACHE). Its programs also contain the software below, each part under its own",
        "licence. This one file covers every Pneumatic program on Windows and Linux, so a single",
        "program may contain fewer parts than are listed.",
        "",
        "Written by packaging/third_party_notices.py from Cargo.lock. Do not edit by hand.",
        "",
        "  1. axe-core (Mozilla Public License 2.0)",
        "  2. The Rust standard library",
        f"  3. Rust crates ({len(crates)})",
        "  4. Licence texts of the crates",
        "",
        RULE,
        "1. axe-core",
        RULE,
        "",
        f"axe-core {axe_version}",
        axe_notice,
        "Mozilla Public License 2.0. Included unmodified.",
        "",
        "Source code: https://github.com/dequelabs/axe-core/tree/v" + axe_version,
        "The file as included: vendor/axe.min.js in the Pneumatic source.",
        "",
        read(ROOT / "vendor/axe-core-LICENSE"),
        "",
        RULE,
        "2. The Rust standard library",
        RULE,
        "",
        "Copyright (c) The Rust Project contributors. Used under the MIT licence:",
        "https://github.com/rust-lang/rust/blob/master/COPYRIGHT lists the parts of it that others",
        "wrote and their licences.",
        "",
        MIT_TERMS,
        "",
        RULE,
        "3. Rust crates",
        RULE,
        "",
        "Name, version, licence as its authors declare it, and where the source is.",
        "",
    ]
    for c in crates:
        where = c["repository"] or f"https://crates.io/crates/{c['name']}"
        out.append(f"{c['name']} {c['version']}  |  {c['license'] or 'see text'}  |  {where}")
    out += ["", RULE, "4. Licence texts of the crates", RULE]
    for text, users in sorted(groups.values(), key=lambda g: g[1][0].lower()):
        out += ["", "-" * 80, "Applies to: " + ", ".join(users), "-" * 80, "", text]
    return "\n".join(out) + "\n", len(crates), len(groups)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--check", action="store_true", help="compare with the file, write nothing")
    args = ap.parse_args()
    text, crates, distinct = build()
    if args.check:
        old = OUT.read_text(encoding="utf-8") if OUT.is_file() else ""
        if old != text:
            sys.exit(f"{OUT.name} is out of date: run python packaging/third_party_notices.py")
        print(f"{OUT.name} is up to date ({crates} crates)")
        return
    OUT.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {OUT.name}: {crates} crates, {distinct} different texts, {len(text) // 1024} KB")


if __name__ == "__main__":
    main()
