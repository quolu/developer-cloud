#!/usr/bin/env python3
"""Fails if any dependency (for the three release targets) is not usable under permissive terms.
SPDX precedence: AND binds tighter than OR, parentheses group. A dual license passes when at least one alternative is fully permissive
(e.g. "Apache-2.0 OR GPL-2.0-only" is used under Apache-2.0); "A AND B" needs both.
OFL-1.1 and Ubuntu-font-1.0 (the egui default fonts) are allowed because the packages ship their verbatim texts (packaging/notices/); this script fails if those files are missing."""
import json, re, subprocess, sys
from pathlib import Path

ALLOWED = {"MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "Unlicense", "CC0-1.0", "0BSD", "BSL-1.0", "Unicode-3.0", "Unicode-DFS-2016", "LLVM-exception", "OFL-1.1", "Ubuntu-font-1.0"}
NOTICE_FILES = ["OFL.txt", "UFL.txt", "Hack-LICENSE.txt", "emoji-icon-font-LICENSE.txt", "THIRD_PARTY_NOTICES.txt"]
COPYRIGHT_FILES = ["OFL.txt", "UFL.txt", "THIRD_PARTY_NOTICES.txt"] # a bare licence template without its copyright line does not satisfy OFL-1.1 / UFL-1.0
TARGETS = ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc", "aarch64-apple-darwin"]

def ok(expr: str) -> bool:
    toks = re.findall(r"\(|\)|[^\s()]+", expr.replace("/", " OR "))
    pos = 0
    def peek(): return toks[pos] if pos < len(toks) else None
    def take():
        nonlocal pos; pos += 1; return toks[pos - 1]
    def atom():
        t = take()
        if t == "(":
            v = or_(); take(); return v  # closing paren
        v = t in ALLOWED
        if peek() == "WITH": take(); take()  # exceptions only widen what a licence allows
        return v
    def and_():
        v = atom()
        while peek() == "AND": take(); v = atom() and v  # evaluate both sides: pos must advance
        return v
    def or_():
        v = and_()
        while peek() == "OR": take(); v = and_() or v
        return v
    return bool(toks) and or_()

assert ok("MIT OR Apache-2.0") and ok("Apache-2.0 OR GPL-2.0-only") and ok("MIT/Apache-2.0") and ok("Apache-2.0 WITH LLVM-exception")
assert not ok("(MIT OR Apache-2.0) AND GPL-2.0-only"), "AND must bind tighter than OR"
assert not ok("GPL-3.0-only") and not ok("") and ok("(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0")
assert ok("MIT AND GPL-3.0-only OR Apache-2.0") and not ok("MIT AND (GPL-3.0-only OR AGPL-3.0)")

bad, seen = {}, {}
for t in TARGETS:
    meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", t], check=True, capture_output=True, text=True).stdout)
    for p in meta["packages"]:
        lic = p.get("license") or ""
        seen[p["name"]] = lic
        if not ok(lic): bad[p["name"] + " " + p["version"]] = lic or "(none declared)"
for k, v in sorted(bad.items()): print(f"NOT PERMISSIVE: {k}: {v}")
if any(re.search(r"OFL-1\.1|Ubuntu-font", v) for v in seen.values()):
    for f in NOTICE_FILES:
        if not (Path(__file__).resolve().parent.parent / "packaging" / "notices" / f).is_file(): bad["notice " + f] = "a bundled font licence needs its notice file in packaging/notices/"; print(f"MISSING NOTICE: packaging/notices/{f}")
    for f in COPYRIGHT_FILES:
        p = Path(__file__).resolve().parent.parent / "packaging" / "notices" / f
        if p.is_file() and "Copyright" not in p.read_text(encoding="utf-8"): bad["notice " + f] = "no copyright line"; print(f"NO COPYRIGHT LINE: packaging/notices/{f}")
print(f"{len(seen)} crates checked, {len(bad)} problem(s)")
sys.exit(1 if bad else 0)
