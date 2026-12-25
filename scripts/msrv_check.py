"""Validate the recorded Linux x86_64 MSRV candidate evidence."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[1]
EXPECTED = "1.97.1"


def inspect(evidence):
    path = Path(evidence)
    report = json.loads(path.read_text())
    target_ok = report.get("target") == "linux-x86_64" and report.get("host") == "x86_64-unknown-linux-gnu"
    tools = report.get("tools", {})
    versions_ok = all(str(tools.get(name, "")).startswith(f"{name} {EXPECTED}")
                      for name in ("rustc", "cargo"))
    stages = report.get("stages", {})
    stages_ok = bool(stages) and all(s.get("status") == "passed" and s.get("exit_code") == 0
                                    for s in stages.values())
    return {"format": "omega-msrv-candidate-v1", "checked_at": datetime.now(timezone.utc).isoformat(),
            "candidate": EXPECTED, "target": "linux-x86_64", "evidence": str(path),
            "target_ok": target_ok, "tool_versions_ok": versions_ok, "stages_ok": stages_ok,
            "tests": report.get("stages", {}).get("workspace-test", {}).get("tests", {}),
            "status": "passed" if target_ok and versions_ok and stages_ok else "failed",
            "policy_status": "candidate_pending_policy_approval",
            "scope": "Linux x86_64 only. This report does not establish other platform support."}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path,
                        default=ROOT / "evidence/1.14.0-linux-x86_64/toolchain/report.json", nargs="?")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    report = inspect(args.evidence)
    data = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(data)
    print(data, end="")
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
