#!/usr/bin/env python3
"""Merge multiple LCOV files into one.

Combines per-package LCOV outputs from cargo-llvm-cov when running the
coverage pipeline in multi-pass mode (one `cargo llvm-cov --package <X>`
per workspace member). Multi-pass is the workaround for a libLLVM segfault
in `CoverageMapping::getInstantiationGroups` that triggers when too many
object files are passed to `llvm-cov export` in a single invocation.

Per source file, hit counts are summed across input files for DA, FNDA,
and BRDA records. Summary lines (LF/LH/FNF/FNH/BRF/BRH) are recomputed
from the merged data so they are internally consistent.

Usage:
  python3 lcov_merge.py file1.info file2.info ... > merged.info
"""

import sys


def parse_lcov(path):
    """Return {sf: {da, fn, fnda, brda}} from one LCOV file.

    `fn` maps function name → line. Keying by name (not line) is critical:
    a single source line can legitimately host multiple function entries —
    generic monomorphizations, closures, async state machines. Keying by
    line would silently drop all but one per line and cause FNH > FNF
    after merging across per-package LCOVs.
    """
    records = {}
    current = None
    with open(path, "r", encoding="utf-8") as f:
        for raw in f:
            line = raw.rstrip("\n")
            if line.startswith("SF:"):
                sf = line[3:]
                if sf not in records:
                    records[sf] = {"da": {}, "fn": {}, "fnda": {}, "brda": {}}
                current = records[sf]
                continue
            if line == "end_of_record":
                current = None
                continue
            if current is None:
                continue
            if line.startswith("DA:"):
                ln, cnt = line[3:].split(",", 1)
                current["da"][int(ln)] = current["da"].get(int(ln), 0) + int(cnt)
            elif line.startswith("FN:"):
                ln, name = line[3:].split(",", 1)
                current["fn"][name] = int(ln)
            elif line.startswith("FNDA:"):
                cnt, name = line[5:].split(",", 1)
                current["fnda"][name] = current["fnda"].get(name, 0) + int(cnt)
            elif line.startswith("BRDA:"):
                parts = line[5:].split(",", 3)
                if len(parts) != 4:
                    continue
                ln, block, branch, taken = parts
                key = (int(ln), block, branch)
                count = 0 if taken == "-" else int(taken)
                current["brda"][key] = current["brda"].get(key, 0) + count
            # TN, LF, LH, FNF, FNH, BRF, BRH ignored — recomputed below
    return records


def merge_records(file_paths):
    merged = {}
    for fp in file_paths:
        for sf, rec in parse_lcov(fp).items():
            dst = merged.setdefault(
                sf, {"da": {}, "fn": {}, "fnda": {}, "brda": {}}
            )
            for k, v in rec["da"].items():
                dst["da"][k] = dst["da"].get(k, 0) + v
            for k, v in rec["fn"].items():
                dst["fn"][k] = v
            for k, v in rec["fnda"].items():
                dst["fnda"][k] = dst["fnda"].get(k, 0) + v
            for k, v in rec["brda"].items():
                dst["brda"][k] = dst["brda"].get(k, 0) + v
    return merged


def emit_lcov(merged, out):
    out.write("TN:\n")
    for sf in sorted(merged.keys()):
        rec = merged[sf]
        out.write(f"SF:{sf}\n")
        for name in sorted(rec["fn"].keys()):
            out.write(f"FN:{rec['fn'][name]},{name}\n")
        for name in sorted(rec["fnda"].keys()):
            out.write(f"FNDA:{rec['fnda'][name]},{name}\n")
        # FNF/FNH are counted by SOURCE LINE, not by mangled symbol name.
        # Multi-pass per-package compilation generates package-specific
        # monomorphizations of the same generic function — counting each
        # mono as a distinct function inflates FNF and tanks FNH/FNF in
        # a way that doesn't match user-facing function-coverage semantics.
        # "fn process<T>" should count as one function, not N monos.
        unique_lines = set(rec["fn"].values())
        hit_lines = {
            ln for name, ln in rec["fn"].items()
            if rec["fnda"].get(name, 0) > 0
        }
        out.write(f"FNF:{len(unique_lines)}\nFNH:{len(hit_lines)}\n")
        for key in sorted(rec["brda"].keys()):
            ln, block, branch = key
            c = rec["brda"][key]
            taken = "-" if c == 0 else str(c)
            out.write(f"BRDA:{ln},{block},{branch},{taken}\n")
        brf = len(rec["brda"])
        brh = sum(1 for c in rec["brda"].values() if c > 0)
        out.write(f"BRF:{brf}\nBRH:{brh}\n")
        for ln in sorted(rec["da"].keys()):
            out.write(f"DA:{ln},{rec['da'][ln]}\n")
        lf = len(rec["da"])
        lh = sum(1 for c in rec["da"].values() if c > 0)
        out.write(f"LF:{lf}\nLH:{lh}\n")
        out.write("end_of_record\n")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("usage: lcov_merge.py file1.info file2.info ... > merged.info")
    merged = merge_records(sys.argv[1:])
    emit_lcov(merged, sys.stdout)
