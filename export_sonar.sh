#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CALL_DIR="$(pwd)"

ENV_FILE="$SCRIPT_DIR/.env"
if [[ ! -f "$ENV_FILE" ]]; then
  echo "Missing .env file: $ENV_FILE" >&2
  echo "Create it with SONAR_TOKEN, SONAR_ADMIN_USER, SONAR_ADMIN_PASS." >&2
  exit 1
fi
# shellcheck source=.env
source "$ENV_FILE"

TOKEN="$SONAR_TOKEN"
ADMIN_USER="$SONAR_ADMIN_USER"
ADMIN_PASS="$SONAR_ADMIN_PASS"
HOST="http://localhost:9001"
PROJECT="Simulator"
OUT="$CALL_DIR/sonar_issues.txt"
REPORT_TASK="$SCRIPT_DIR/.sonar-report-task.txt"
SONAR_PROPS="$SCRIPT_DIR/sonar-project.properties"
RUST_LCOV_REL="coverage/rust-lcov.info"
RUST_LCOV="$SCRIPT_DIR/$RUST_LCOV_REL"

run_fresh_scan() {
  echo "Running fresh SonarQube scan for $PROJECT..."
  local wrapper="$SCRIPT_DIR/sonarqube"
  if [[ ! -x "$wrapper" ]]; then
    cat >&2 <<EOF
Missing or non-executable SonarQube wrapper: $wrapper
This is a local, gitignored helper script that should invoke sonar-scanner
against the SonarQube instance at $HOST. See CLAUDE.md for the expected
local setup (running SonarQube, .env with SONAR_TOKEN / SONAR_ADMIN_USER /
SONAR_ADMIN_PASS). Create the wrapper or install sonar-scanner manually.
EOF
    exit 1
  fi
  "$wrapper"
  if [[ ! -s "$RUST_LCOV" ]]; then
    echo "Rust coverage file is missing after the scan: $RUST_LCOV" >&2
    echo "The SonarQube wrapper should leave coverage/rust-lcov.info in place for import." >&2
    exit 1
  fi
}

ensure_rust_coverage_included() {
  if [[ ! -f "$SONAR_PROPS" ]]; then
    echo "Missing SonarQube properties file: $SONAR_PROPS" >&2
    exit 1
  fi

  if ! grep -Eq '^[[:space:]]*sonar\.rust\.lcov\.reportPaths[[:space:]]*=[[:space:]]*coverage/rust-lcov\.info[[:space:]]*$' "$SONAR_PROPS"; then
    cat >&2 <<EOF
Rust coverage is not configured for SonarQube.
Expected this line in $SONAR_PROPS:
  sonar.rust.lcov.reportPaths=$RUST_LCOV_REL
EOF
    exit 1
  fi

  echo "Rust Sonar coverage config: sonar.rust.lcov.reportPaths=$RUST_LCOV_REL"
}

wait_for_analysis() {
  if [[ ! -f "$REPORT_TASK" ]]; then
    echo "Missing Sonar scanner task report: $REPORT_TASK" >&2
    exit 1
  fi

  local ce_task_id
  ce_task_id="$(awk -F= '$1=="ceTaskId"{print $2}' "$REPORT_TASK" | tr -d '\r')"
  if [[ -z "$ce_task_id" ]]; then
    echo "Could not determine SonarQube background task ID from $REPORT_TASK" >&2
    exit 1
  fi

  local ce_task_url="$HOST/api/ce/task?id=$ce_task_id"

  echo "Waiting for SonarQube analysis to finish..."
  while true; do
    local response status
    if ! response="$(curl -fsS -u "$TOKEN:" "$ce_task_url" 2>/dev/null)"; then
      response="$(curl -fsS -u "$ADMIN_USER:$ADMIN_PASS" "$ce_task_url")"
    fi

    status="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["task"]["status"])' <<< "$response")"
    case "$status" in
      SUCCESS)
        return 0
        ;;
      PENDING|IN_PROGRESS)
        sleep 2
        ;;
      FAILED|CANCELED)
        echo "SonarQube analysis did not complete successfully: $status" >&2
        python3 -c 'import json,sys; task=json.load(sys.stdin)["task"]; print(task.get("errorMessage","No error message provided."))' <<< "$response" >&2
        exit 1
        ;;
      *)
        echo "Unexpected SonarQube task status: $status" >&2
        exit 1
        ;;
    esac
  done
}

write_issues() {
  {
    echo "# SonarQube Issues - $PROJECT"
    echo
    echo "## ISSUES (Bugs / Vulnerabilities / Code Smells)"
  } > "$OUT"

  local issues_json
  issues_json="$(mktemp)"
  curl -fsS -u "$TOKEN:" \
    "$HOST/api/issues/search?projectKeys=$PROJECT&types=BUG,VULNERABILITY,CODE_SMELL&resolved=false&ps=500" \
    -o "$issues_json"

  python3 - "$issues_json" <<'PY' >> "$OUT"
import json
import sys

def normalize_path(component: str) -> str:
    path = component.split(":", 1)[-1].strip()
    if path.startswith("./"):
        path = path[2:]
    if path.startswith("Simulator/"):
        path = path[len("Simulator/") :]
    return path

def include_path(path: str) -> bool:
    allowed_files = {"export_sonar.sh", "sonarqube", "sonar-project.properties"}
    return path.startswith("crates/app/src/") or path.startswith("static/") or path in allowed_files

with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
for issue in data.get("issues", []):
    component = issue.get("component", "?")
    path = normalize_path(component)
    if not include_path(path):
        continue
    print(f"[{issue.get('type', '?')}] {issue.get('message', '')}")
    print(f"  File: {path}:{issue.get('line', '?')}")
    print(f"  Severity: {issue.get('severity', '?')}")
    print()
PY
  rm -f "$issues_json"
}

write_hotspots() {
  echo "## SECURITY HOTSPOTS" >> "$OUT"

  local hotspots_json
  hotspots_json="$(mktemp)"
  curl -fsS -u "$ADMIN_USER:$ADMIN_PASS" \
    "$HOST/api/hotspots/search?projectKey=$PROJECT&status=TO_REVIEW&ps=500" \
    -o "$hotspots_json"

  python3 - "$hotspots_json" <<'PY' >> "$OUT"
import json
import sys

def normalize_path(component: str) -> str:
    path = component.split(":", 1)[-1].strip()
    if path.startswith("./"):
        path = path[2:]
    if path.startswith("Simulator/"):
        path = path[len("Simulator/") :]
    return path

def include_path(path: str) -> bool:
    allowed_files = {"export_sonar.sh", "sonarqube", "sonar-project.properties"}
    return path.startswith("crates/app/src/") or path.startswith("static/") or path in allowed_files

with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
for hotspot in data.get("hotspots", []):
    component = hotspot.get("component", "?")
    path = normalize_path(component)
    if not include_path(path):
        continue
    print(f"[HOTSPOT] {hotspot.get('message', '')}")
    print(f"  File: {path}:{hotspot.get('line', '?')}")
    print(f"  Category: {hotspot.get('securityCategory', '?')}")
    print()
PY
  rm -f "$hotspots_json"
}

write_coverage() {
  echo "## COVERAGE METRICS" >> "$OUT"

  local metrics_json
  metrics_json="$(mktemp)"
  local metric_keys="coverage,line_coverage,branch_coverage,lines_to_cover,uncovered_lines"

  if ! curl -fsS -u "$TOKEN:" \
    "$HOST/api/measures/component?component=$PROJECT&metricKeys=$metric_keys" \
    -o "$metrics_json" 2>/dev/null; then
    # Fallback to admin credentials
    curl -fsS -u "$ADMIN_USER:$ADMIN_PASS" \
      "$HOST/api/measures/component?component=$PROJECT&metricKeys=$metric_keys" \
      -o "$metrics_json"
  fi

  python3 - "$metrics_json" <<'PY' >> "$OUT"
import json
import sys

LABELS = {
    "coverage": "Overall Coverage",
    "line_coverage": "Line Coverage",
    "branch_coverage": "Branch Coverage",
    "lines_to_cover": "Lines to Cover",
    "uncovered_lines": "Uncovered Lines",
}

with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)

measures = data.get("component", {}).get("measures", [])
if not measures:
    print("No coverage data available (coverage report may not have been imported).\n")
else:
    for m in measures:
        key = m.get("metric", "?")
        val = m.get("value", "?")
        label = LABELS.get(key, key)
        suffix = "%" if key.endswith("_coverage") or key == "coverage" else ""
        print(f"  {label}: {val}{suffix}")
    print()
PY
  rm -f "$metrics_json"
}

write_rust_coverage_summary() {
  echo "## RUST COVERAGE" >> "$OUT"

  local rust_json
  rust_json="$(mktemp)"

  if ! curl -fsS -u "$TOKEN:" \
    "$HOST/api/measures/component_tree?component=$PROJECT&metricKeys=coverage,line_coverage,lines_to_cover,uncovered_lines&qualifiers=FIL&ps=500" \
    -o "$rust_json" 2>/dev/null; then
    curl -fsS -u "$ADMIN_USER:$ADMIN_PASS" \
      "$HOST/api/measures/component_tree?component=$PROJECT&metricKeys=coverage,line_coverage,lines_to_cover,uncovered_lines&qualifiers=FIL&ps=500" \
      -o "$rust_json"
  fi

  python3 - "$rust_json" <<'PY' >> "$OUT"
import json
import sys

def normalize_path(component: str, path: str | None) -> str:
    raw = path or component.split(":", 1)[-1].strip()
    if raw.startswith("./"):
        raw = raw[2:]
    if raw.startswith("Simulator/"):
        raw = raw[len("Simulator/"):]
    return raw

with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)

lines_to_cover = 0.0
uncovered_lines = 0.0
found = False

for component in data.get("components", []):
    path = normalize_path(component.get("key", ""), component.get("path"))
    if not (path.startswith("crates/app/src/") and path.endswith(".rs")):
        continue
    found = True
    measures = {m.get("metric"): m.get("value", "0") for m in component.get("measures", [])}
    try:
        lines_to_cover += float(measures.get("lines_to_cover", 0) or 0)
        uncovered_lines += float(measures.get("uncovered_lines", 0) or 0)
    except ValueError:
        pass

if not found or lines_to_cover <= 0:
    print("  No Rust coverage data found in SonarQube.\n")
else:
    covered = lines_to_cover - uncovered_lines
    coverage = (covered / lines_to_cover) * 100.0
    print(f"  Overall Rust Line Coverage: {coverage:.1f}%")
    print(f"  Rust Lines to Cover: {int(lines_to_cover)}")
    print(f"  Rust Uncovered Lines: {int(uncovered_lines)}")
    print()
PY

  rm -f "$rust_json"
}

write_rust_coverage_table() {
  echo "## RUST COVERAGE BY FILE" >> "$OUT"

  if [[ ! -s "$RUST_LCOV" ]]; then
    echo "  No Rust LCOV file found at $RUST_LCOV." >> "$OUT"
    echo >> "$OUT"
    return
  fi

  python3 "$SCRIPT_DIR/scripts/rust_coverage_table.py" "$SCRIPT_DIR" "$RUST_LCOV" --color never >> "$OUT"
  echo >> "$OUT"
}

ensure_rust_coverage_included
run_fresh_scan
wait_for_analysis
write_issues
write_hotspots
write_coverage
write_rust_coverage_summary
write_rust_coverage_table

echo "Done! Output: $OUT"
