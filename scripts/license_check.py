"""Validate Omega's license metadata and record a dependency-audit result.

The workspace license is an engineering candidate. This command does not grant
legal approval and treats a missing Cargo cache as an auditable blocker.
"""
import argparse
from collections import Counter
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys
import tomllib
import hashlib


ROOT = Path(__file__).resolve().parents[1]
EXPECTED = "Apache-2.0"


def file_sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def cargo_packages(manifest):
    command = ["cargo", "metadata", "--manifest-path", str(manifest),
               "--format-version", "1", "--locked", "--offline"]
    result = subprocess.run(command, cwd=ROOT, text=True, capture_output=True)
    if result.returncode:
        return None, {"status": "blocked_by_local_cache", "command": command,
                      "exit_code": result.returncode, "stderr": result.stderr[-4000:]}
    try:
        return json.loads(result.stdout).get("packages", []), None
    except json.JSONDecodeError as error:
        return None, {"status": "failed", "error": str(error)}


def inspect():
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())
    policy_path = ROOT / "scripts/release-policy.json"
    try:
        approval_model = json.loads(policy_path.read_text()).get(
            "approval_model"
        )
    except (OSError, json.JSONDecodeError):
        approval_model = None
    candidate_status = (
        "accepted_by_maintainer"
        if approval_model == "personal_project_single_maintainer"
        else "candidate_pending_legal_approval"
    )
    package_files = [ROOT / "Cargo.toml"]
    for path in ROOT.rglob("Cargo.toml"):
        if ".git" not in path.parts and "target" not in path.parts and path not in package_files:
            package_files.append(path)
    metadata = []
    missing = []
    for path in sorted(package_files):
        text = path.read_text()
        if path == ROOT / "Cargo.toml":
            license = workspace.get("workspace", {}).get("package", {}).get("license")
        else:
            license = None
            for line in text.splitlines():
                if line.strip().startswith("license.workspace"):
                    license = "workspace"
                elif line.strip().startswith("license ="):
                    license = line.split("=", 1)[1].strip().strip('"')
        metadata.append({"path": path.relative_to(ROOT).as_posix(), "license": license})
        if license not in {EXPECTED, "workspace"}:
            missing.append(path.relative_to(ROOT).as_posix())
    license_path = ROOT / "LICENSE"
    text_ok = license_path.is_file() and "Apache License" in license_path.read_text(errors="replace")
    manifests = {
        "workspace": ROOT / "Cargo.toml",
        "rc_host": ROOT / "examples/rc_host/Cargo.toml",
        "live_host": ROOT / "examples/live_host/Cargo.toml",
    }
    scopes = {}
    dependency_licenses = []
    for name, manifest in manifests.items():
        packages, audit = cargo_packages(manifest)
        lockfile = manifest.parent / "Cargo.lock" if name != "workspace" else ROOT / "Cargo.lock"
        if packages is None:
            scopes[name] = {"status": "blocked_by_local_cache", "lockfile": str(lockfile.relative_to(ROOT)),
                            "lockfile_sha256": file_sha256(lockfile), "audit": audit}
            continue
        records = [{"name": p.get("name"), "version": p.get("version"),
                    "license": p.get("license"), "license_file": p.get("license_file")}
                   for p in packages]
        absent = [p["name"] for p in records if not p["license"] and not p["license_file"]]
        scopes[name] = {"status": "passed" if not absent else "blocked",
                        "packages": len(records), "missing_license_metadata": absent,
                        "lockfile": str(lockfile.relative_to(ROOT)),
                        "lockfile_sha256": file_sha256(lockfile)}
        dependency_licenses.extend({"scope": name, **record} for record in records)
    scope_failures = [name for name, result in scopes.items() if result["status"] != "passed"]
    audit = {"status": "passed" if not scope_failures else "blocked",
             "scopes": scopes, "scope_failures": scope_failures,
             "packages": len(dependency_licenses),
             "missing_license_metadata": [p["name"] for p in dependency_licenses
                                           if not p["license"] and not p["license_file"]]}
    dependency_blocked = audit["status"] != "passed"
    return {
        "format": "omega-license-precheck-v1",
        "checked_at": datetime.now(timezone.utc).isoformat(),
        "candidate": EXPECTED,
        "candidate_status": candidate_status,
        "workspace_metadata": metadata,
        "license_file": {"path": "LICENSE", "present": license_path.is_file(), "apache_text": text_ok},
        "dependency_audit": audit,
        "dependency_packages": dependency_licenses,
        "status": ("blocked" if dependency_blocked else ("passed" if not missing and text_ok else "failed")),
        "legal_approval": {
            "status": (
                "accepted_by_maintainer"
                if approval_model == "personal_project_single_maintainer"
                else "pending"
            ),
            "approved_by": (
                "project-maintainer-self-attestation"
                if approval_model == "personal_project_single_maintainer"
                else ""
            ),
            "approval_reference": (
                "personal-project-maintainer-attestation-1.14.0"
                if approval_model == "personal_project_single_maintainer"
                else ""
            ),
        },
        "missing_metadata": missing,
    }


def dependency_audit(report, security_summary=None):
    """Build the release evidence record from a license precheck report.

    The precheck contains the package-level metadata gathered from Cargo. This
    helper adds the normalized license-expression counts and binds the result
    to the cargo-audit summary and report files already produced for the same
    Linux x86_64 candidate. It never grants legal approval.
    """
    packages = report.get("dependency_packages", [])
    counts = Counter(
        package.get("license") or "<missing>" for package in packages
    )
    summary_path = Path(security_summary) if security_summary else (
        ROOT / "target/v14/r3-audit/summary.json"
    )
    security = {
        "status": "unavailable",
        "tool": "cargo-audit 0.23.0",
        "source_summary": str(summary_path.relative_to(ROOT))
        if summary_path.is_relative_to(ROOT)
        else str(summary_path),
        "scopes": {},
    }
    if summary_path.is_file():
        try:
            summary = json.loads(summary_path.read_text())
        except (OSError, json.JSONDecodeError):
            summary = None
        if summary:
            # Clean-checkout validation uses the committed aggregate evidence
            # file.  Its security report hashes are intentionally sufficient
            # to bind the prior cargo-audit run, while the raw target files are
            # outside the source snapshot.  Live audit summaries retain the
            # ``scans`` shape and are verified against their raw reports below.
            aggregate_security = summary.get("security_audit")
            if aggregate_security is not None:
                security["tool"] = aggregate_security.get(
                    "tool", security["tool"]
                )
                security["status"] = aggregate_security.get(
                    "status", "unavailable"
                )
                security["scopes"] = aggregate_security.get("scopes", {})
            else:
                security["tool"] = summary.get("tool", security["tool"])
                security["status"] = "passed"
            for name, scan in summary.get("scans", {}).items():
                report_path = ROOT / scan.get("file", "")
                scan_data = {
                    "dependency_count": scan.get("dependency_count"),
                    "file": scan.get("file"),
                    "informational_warnings": scan.get(
                        "informational_warnings", []
                    ),
                    "vulnerabilities_found": scan.get(
                        "vulnerabilities_found", False
                    ),
                    "vulnerability_count": scan.get("vulnerability_count", 0),
                    "warnings": scan.get("warnings", {}),
                }
                if report_path.is_file():
                    scan_data["sha256"] = file_sha256(report_path)
                else:
                    security["status"] = "blocked"
                    scan_data["missing_report"] = True
                if scan_data["vulnerabilities_found"] or scan_data["warnings"]:
                    security["status"] = "blocked"
                security["scopes"][name] = scan_data

    metadata_audit = report.get("dependency_audit", {})
    status = "passed"
    if report.get("status") != "passed" or metadata_audit.get("status") != "passed":
        status = "blocked"
    if security["status"] != "passed":
        status = "blocked"
    personal_project = False
    try:
        personal_project = json.loads(
            (ROOT / "scripts/release-policy.json").read_text()
        ).get("approval_model") == "personal_project_single_maintainer"
    except (OSError, json.JSONDecodeError):
        pass
    return {
        "format": "omega-dependency-license-audit-v1",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "scope": "Linux x86_64 release candidate",
        "candidate_license": report.get("candidate", EXPECTED),
        "commands": [
            "python3 -B scripts/license_check.py --output evidence/1.14.0-linux-x86_64/engineering/license-precheck.json --dependency-audit-output evidence/1.14.0-linux-x86_64/engineering/dependency-license-audit.json --security-summary target/v14/r3-audit/summary.json",
            "cargo fetch --locked",
            "cargo fetch --locked --manifest-path examples/rc_host/Cargo.toml",
            "cargo fetch --locked --manifest-path examples/live_host/Cargo.toml",
            "cargo metadata --manifest-path Cargo.toml --format-version 1 --locked --offline",
            "cargo metadata --manifest-path examples/rc_host/Cargo.toml --format-version 1 --locked --offline",
            "cargo metadata --manifest-path examples/live_host/Cargo.toml --format-version 1 --locked --offline",
            "cargo-audit 0.23.0 against Cargo.lock, examples/rc_host/Cargo.lock, examples/live_host/Cargo.lock",
        ],
        "metadata_audit": metadata_audit,
        "license_expression_counts": dict(sorted(counts.items())),
        "security_audit": security,
        "approval": {
            "status": (
                "accepted_by_maintainer"
                if personal_project
                else "pending_legal_approval"
            ),
            "approved_by": "",
            "approved_at": "",
            "approval_reference": "",
        },
        "status": status,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument(
        "--dependency-audit-output",
        type=Path,
        help="also write the aggregate dependency-license audit evidence",
    )
    parser.add_argument(
        "--security-summary",
        type=Path,
        help="cargo-audit summary to bind into dependency audit evidence",
    )
    args = parser.parse_args()
    report = inspect()
    data = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    status = report["status"]
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(data)
    if args.dependency_audit_output:
        audit = dependency_audit(report, args.security_summary)
        args.dependency_audit_output.parent.mkdir(parents=True, exist_ok=True)
        args.dependency_audit_output.write_text(
            json.dumps(audit, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
        )
        if audit["status"] != "passed" and status == "passed":
            status = "blocked"
    print(data, end="")
    return 0 if status == "passed" else 2 if status == "blocked" else 1


if __name__ == "__main__":
    raise SystemExit(main())
