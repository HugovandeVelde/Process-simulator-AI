#!/usr/bin/env python3
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

BOLD = "\033[1m"
DIM = "\033[2m"
RED = "\033[31m"
YELLOW = "\033[33m"
GREEN = "\033[32m"
RESET = "\033[0m"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Render a compact Rust LCOV table.")
    parser.add_argument("project_root", type=Path)
    parser.add_argument("lcov_path", type=Path)
    parser.add_argument(
        "--color",
        choices=("auto", "always", "never"),
        default="auto",
        help="Color percentage cells by coverage threshold.",
    )
    parser.add_argument(
        "--max-file-width",
        type=int,
        default=40,
        help="Maximum width for the File column before left-side shortening.",
    )
    parser.add_argument(
        "--gaps",
        action="store_true",
        help="Show only files BELOW --threshold branch coverage, worst-first "
        "(the gap worklist). Default (no flag) lists every file grouped by crate.",
    )
    parser.add_argument(
        "--threshold",
        type=float,
        default=80.0,
        help="Branch-coverage cutoff (percent) for --gaps. Default: 80.",
    )
    parser.add_argument(
        "--show-all",
        action="store_true",
        help="Flat full table (every file, no per-crate grouping). Overrides the "
        "default grouped-by-crate view; ignored when --gaps is set.",
    )
    return parser.parse_args()


def normalize_path(raw: str, project_root: Path) -> str:
    raw = raw.strip().replace("\\", "/")
    if not raw:
        return raw

    path = Path(raw)
    if path.is_absolute():
        try:
            return path.resolve().relative_to(project_root).as_posix()
        except ValueError:
            pass

    if raw.startswith("./"):
        raw = raw[2:]

    project_marker = f"{project_root.name}/"
    marker_index = raw.find(project_marker)
    if marker_index >= 0:
        raw = raw[marker_index + len(project_marker) :]

    # Collapse `crates/<crate>/src/<rest>` → `<crate>/<rest>` so the File column
    # is compact and stops truncating (e.g. engines/graph_executor.rs). Paths
    # that don't match the workspace layout are left untouched.
    crate_match = re.match(r"^crates/([^/]+)/src/(.+)$", raw)
    if crate_match:
        raw = f"{crate_match.group(1)}/{crate_match.group(2)}"

    return raw


def empty_record() -> dict:
    return {
        "path": "",
        "line_hits": {},
        "lf": None,
        "lh": None,
        "fn_names": set(),
        "fn_hits": {},
        "fnf": None,
        "fnh": None,
        "branches": [],
        "brf": None,
        "brh": None,
    }


def parse_int(value: str) -> int:
    return int(float(value.strip()))


def finalize(record: dict, rows: list[dict]) -> None:
    path = record["path"]
    if not path or not path.endswith(".rs"):
        return

    line_hits = record["line_hits"]
    if line_hits:
        line_total = len(line_hits)
        line_covered = sum(1 for hits in line_hits.values() if hits > 0)
    else:
        line_total = record["lf"] if record["lf"] is not None else 0
        line_covered = record["lh"] if record["lh"] is not None else 0

    fn_total = record["fnf"] if record["fnf"] is not None else len(record["fn_names"])
    fn_covered = (
        record["fnh"]
        if record["fnh"] is not None
        else sum(1 for hits in record["fn_hits"].values() if hits > 0)
    )

    branch_total = record["brf"] if record["brf"] is not None else len(record["branches"])
    branch_covered = (
        record["brh"]
        if record["brh"] is not None
        else sum(1 for hits in record["branches"] if hits > 0)
    )

    rows.append(
        {
            "path": path,
            "line_total": line_total,
            "line_covered": line_covered,
            "fn_total": fn_total,
            "fn_covered": fn_covered,
            "branch_total": branch_total,
            "branch_covered": branch_covered,
            "line_missed": line_total - line_covered,
        }
    )


def parse_lcov(project_root: Path, lcov_path: Path) -> list[dict]:
    rows: list[dict] = []
    current = empty_record()

    with lcov_path.open("r", encoding="utf-8") as lcov:
        for raw_line in lcov:
            line = raw_line.strip()
            if not line:
                continue

            if line == "end_of_record":
                finalize(current, rows)
                current = empty_record()
                continue

            if line.startswith("SF:"):
                if current["path"] or current["line_hits"]:
                    finalize(current, rows)
                current = empty_record()
                current["path"] = normalize_path(line[3:], project_root)
                continue

            if line.startswith("DA:"):
                parts = line[3:].split(",", 2)
                if len(parts) >= 2:
                    current["line_hits"][parse_int(parts[0])] = parse_int(parts[1])
                continue

            if line.startswith("LF:"):
                current["lf"] = parse_int(line[3:])
                continue

            if line.startswith("LH:"):
                current["lh"] = parse_int(line[3:])
                continue

            if line.startswith("FN:"):
                parts = line[3:].split(",", 1)
                if len(parts) == 2:
                    current["fn_names"].add(parts[1])
                continue

            if line.startswith("FNDA:"):
                parts = line[5:].split(",", 1)
                if len(parts) == 2:
                    current["fn_hits"][parts[1]] = parse_int(parts[0])
                continue

            if line.startswith("FNF:"):
                current["fnf"] = parse_int(line[4:])
                continue

            if line.startswith("FNH:"):
                current["fnh"] = parse_int(line[4:])
                continue

            if line.startswith("BRDA:"):
                parts = line[5:].split(",", 3)
                if len(parts) == 4:
                    taken = parts[3]
                    current["branches"].append(0 if taken == "-" else parse_int(taken))
                continue

            if line.startswith("BRF:"):
                current["brf"] = parse_int(line[4:])
                continue

            if line.startswith("BRH:"):
                current["brh"] = parse_int(line[4:])
                continue

    finalize(current, rows)
    rows.sort(key=lambda row: row["path"])
    return rows


def pct(covered: int, total: int) -> float | None:
    if total <= 0:
        return None
    return (covered / total) * 100.0


def fmt_pct(value: float | None) -> str:
    return "n/a" if value is None else f"{value:.2f}"


def shorten_path(path: str, width: int) -> str:
    if len(path) <= width:
        return path

    marker = "..."
    return marker + path[-(width - len(marker)) :]


def color_cell(match: re.Match[str]) -> str:
    text = match.group(0)
    if text in {"n/a", "none"}:
        return f"{DIM}{text}{RESET}"

    value = float(text)
    if value < 40:
        color = RED
    elif value <= 80:
        color = YELLOW
    else:
        color = GREEN
    return f"{color}{text}{RESET}"


def colorize(line: str) -> str:
    stripped = line.strip()
    if not stripped:
        return line
    if set(stripped) <= {"-", "=", "|", "+"}:
        return f"{BOLD}{line}{RESET}"
    return re.sub(r"(?<!\S)(?:\d+\.\d{2}|n/a|none)(?!\S)", color_cell, line)


def branch_pct_of(row: dict) -> float | None:
    """Branch coverage % for a row, or None when the file has no branch counters."""
    if row["branch_total"] <= 0:
        return None
    return pct(row["branch_covered"], row["branch_total"])


def aggregate_by_crate(rows: list[dict]) -> list[dict]:
    """Roll every file up into one aggregate row per crate (first path segment)."""
    fields = (
        "line_total",
        "line_covered",
        "fn_total",
        "fn_covered",
        "branch_total",
        "branch_covered",
        "line_missed",
    )
    crates: dict[str, dict] = {}
    for row in rows:
        crate = row["path"].split("/", 1)[0]
        agg = crates.setdefault(crate, {"path": crate, **{f: 0 for f in fields}})
        for f in fields:
            agg[f] += row[f]
    return sorted(crates.values(), key=lambda agg: agg["path"])


def render_by_crate(rows: list[dict], max_file_width: int, use_color: bool) -> list[str]:
    """One aggregate row per crate, rendered in the standard bordered table."""
    return render_table(
        aggregate_by_crate(rows),
        max_file_width,
        use_color,
        branch_threshold=0.0,
        show_all=True,
        file_header="Crate",
    )


def render_table(
    rows: list[dict],
    max_file_width: int,
    use_color: bool,
    branch_threshold: float,
    show_all: bool,
    file_header: str = "File",
) -> list[str]:
    if not rows:
        return ["No Rust coverage records found in LCOV.", ""]

    totals = {
        "path": "All Rust files",
        "line_total": sum(row["line_total"] for row in rows),
        "line_covered": sum(row["line_covered"] for row in rows),
        "fn_total": sum(row["fn_total"] for row in rows),
        "fn_covered": sum(row["fn_covered"] for row in rows),
        "branch_total": sum(row["branch_total"] for row in rows),
        "branch_covered": sum(row["branch_covered"] for row in rows),
        "line_missed": sum(row["line_missed"] for row in rows),
    }

    caption: str | None = None
    if show_all:
        file_rows = rows  # already sorted by path in parse_lcov
    else:
        # Gap worklist: only files with a numeric branch % below the threshold,
        # worst-first. Files at/above it (or with no branch counters) are omitted
        # and summarised in the caption.
        gap_rows = [
            row
            for row in rows
            if (bp := branch_pct_of(row)) is not None and bp < branch_threshold
        ]
        gap_rows.sort(key=lambda row: branch_pct_of(row))
        omitted = len(rows) - len(gap_rows)
        file_rows = gap_rows
        caption = (
            f"Rust files below {branch_threshold:.0f}% branch coverage (worst first) — "
            f"{omitted} of {len(rows)} files omitted (>= threshold or no branch counters). "
            f"Use --show-all for the full table."
        )

    display_rows = [totals] + file_rows
    # Clamp `file_width` so it never drops below the header text or the "..."
    # truncation marker. A user-passed `--max-file-width=2` previously made the
    # column narrower than the header, which broke table alignment AND made
    # `shorten_path` slice with a non-positive width.
    min_file_width = max(len(file_header), len("..."))
    content_file_width = max(len(file_header), *(len(row["path"]) for row in display_rows))
    file_width = min(max(max_file_width, min_file_width), content_file_width)
    line_width = len("% Lines")
    func_width = len("% Funcs")
    branch_width = len("% Branch")
    missed_width = max(len("Missed"), *(len(str(row["line_missed"])) for row in display_rows))

    widths = [file_width, line_width, func_width, branch_width, missed_width]

    def border(fill: str = "-") -> str:
        return "+" + "+".join(fill * (width + 2) for width in widths) + "+"

    def row(
        file_text: str,
        lines_text: str,
        funcs_text: str,
        branch_text: str,
        missed_text: str,
    ) -> str:
        return (
            f"| {file_text:<{file_width}} "
            f"| {lines_text:>{line_width}} "
            f"| {funcs_text:>{func_width}} "
            f"| {branch_text:>{branch_width}} "
            f"| {missed_text:>{missed_width}} |"
        )

    lines = [
        border("-"),
        row(file_header, "% Lines", "% Funcs", "% Branch", "Missed"),
        border("="),
    ]

    for index, coverage_row in enumerate(display_rows):
        lines_pct = fmt_pct(pct(coverage_row["line_covered"], coverage_row["line_total"]))
        funcs_pct = fmt_pct(pct(coverage_row["fn_covered"], coverage_row["fn_total"]))
        branch_pct = (
            fmt_pct(pct(coverage_row["branch_covered"], coverage_row["branch_total"]))
            if coverage_row["branch_total"] > 0
            else "none"
        )

        lines.append(
            row(
                shorten_path(coverage_row["path"], file_width),
                lines_pct,
                funcs_pct,
                branch_pct,
                str(coverage_row["line_missed"]),
            )
        )
        if index == 0:
            lines.append(border("-"))

    lines.append(border("-"))

    if caption is not None:
        lines = [caption, ""] + lines

    if totals["branch_total"] == 0:
        lines.extend(["", "Branch coverage: n/a because the Rust LCOV report has no branch records."])
    elif show_all and any(row["branch_total"] == 0 for row in rows):
        lines.extend(["", "Branch coverage: 'none' means LLVM emitted no branch counters for that file."])

    if use_color:
        return [colorize(line) for line in lines]
    return lines


def main() -> int:
    args = parse_args()
    project_root = args.project_root.resolve()
    lcov_path = args.lcov_path.resolve()
    use_color = args.color == "always" or (args.color == "auto" and sys.stdout.isatty())

    rows = parse_lcov(project_root, lcov_path)
    if args.gaps:
        # Worklist: only files below the branch threshold, worst-first.
        output = render_table(rows, args.max_file_width, use_color, args.threshold, show_all=False)
    elif args.show_all:
        # Flat full table (no grouping).
        output = render_table(rows, args.max_file_width, use_color, args.threshold, show_all=True)
    else:
        # Default: one aggregate row per crate.
        output = render_by_crate(rows, args.max_file_width, use_color)
    for line in output:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
