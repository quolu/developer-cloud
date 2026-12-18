#!/usr/bin/env python3
"""Fails if any dependency (for the three release targets) is not usable under permissive terms.
A dual license passes when at least one alternative is fully permissive (e.g. "Apache-2.0 OR GPL-2.0-only" is used under Apache-2.0)."""
import json, re, subprocess, sys

ALLOWED = {"MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "Unlicense", "CC0-1.0", "0BSD", "BSL-1.0", "Unicode-3.0", "Unicode-DFS-2016", "LLVM-exception"}
TARGETS = ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc", "aarch64-apple-darwin"]

def ok(expr: str) -> bool:
    expr = expr.replace("/", " OR ").replace("(", " ").replace(")", " ")
    expr = re.sub(r"\s+WITH\s+\S+", "", expr)
    return any(all(t in ALLOWED for t in alt.split() if t != "AND") for alt in re.split(r"\s+OR\s+", expr.strip()))

bad, seen = {}, {}
for t in TARGETS:
    meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", t], check=True, capture_output=True, text=True).stdout)
    for p in meta["packages"]:
        lic = p.get("license") or ""
        seen[p["name"]] = lic
        if not ok(lic): bad[p["name"] + " " + p["version"]] = lic or "(none declared)"
for k, v in sorted(bad.items()): print(f"NOT PERMISSIVE: {k}: {v}")
print(f"{len(seen)} crates checked, {len(bad)} problem(s)")
sys.exit(1 if bad else 0)
