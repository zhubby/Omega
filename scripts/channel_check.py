"""Validate the proposed Linux x86_64 publication channel without publishing."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
from approval_check import verified_publication
from rc_support import fingerprint
from release_sign import verify_signature


ROOT = Path(__file__).resolve().parents[1]


def inspect(policy_path, distribution=None, signing_plan=None):
    policy = json.loads(Path(policy_path).read_text())
    candidate = policy.get("public_channel_candidate", {})
    personal_project = policy.get("approval_model") == "personal_project_single_maintainer"
    required = {"name", "status", "target", "artifacts", "signature_required",
                "public_key_distribution", "rollback", "approved_by", "approved_at",
                "approval_reference"}
    missing = sorted(required - set(candidate))
    target = candidate.get("target") == "linux-x86_64"
    artifacts = candidate.get("artifacts") == ["source", "binaries"]
    packages = []
    if distribution:
        report = json.loads((Path(distribution) / "report.json").read_text())
        packages = [{"name": v["path"].split("/")[-1], "bytes": v["bytes"], "sha256": v["sha256"]}
                    for v in report.get("packages", {}).values()]
        target = target and report.get("environment", {}).get("system") == "Linux" \
            and report.get("environment", {}).get("machine") == "x86_64"
        artifacts = artifacts and report.get("status") == "passed" and len(packages) == 2
    plan = json.loads(Path(signing_plan).read_text()) if signing_plan else {}
    signed = plan.get("status") == "signed_and_verified"
    signing_ok = plan.get("status") == "implemented_and_tested"
    approved = personal_project and all(candidate.get(field) for field in
                                        ("approved_by", "approved_at", "approval_reference"))
    ready = released = False
    if signed and distribution:
        version = policy["product_version"]
        folder = Path(distribution)
        public = f"omega-{version}-public.pem"
        envelope = f"omega-{version}-linux-x86_64.release.sig.json"
        archives = {f"omega-{version}-{label}.tar.gz" for label in ("source", "linux-x86_64")}
        assets = plan.get("assets", {})
        try:
            verified = verify_signature(folder / "packages", folder / envelope, folder / public)
            signing_ok = (verified["key_id"] == plan.get("key_id") and
                          verified["manifest"]["version"] == version and
                          set(assets) == archives | {public, envelope, "SHA256SUMS"} and
                          all(fingerprint((folder / "packages" if name in archives else folder) / name)
                              == item for name, item in assets.items()))
            artifacts = (artifacts and {p["name"] for p in packages} == archives and
                         all(assets.get(p["name"]) == {"sha256": p["sha256"], "bytes": p["bytes"]}
                             for p in packages))
        except (OSError, ValueError, KeyError):
            signing_ok = False
        ready = bool(approved and signing_ok and artifacts and target and not missing
                     and candidate.get("signature_required") is True)
        released = ready and verified_publication(Path(signing_plan).parent, version)
    status = "passed" if not missing and target and artifacts and signing_ok else "failed"
    reasons = []
    if not approved:
        reasons.append("channel approval is pending")
    if signed and not ready:
        reasons.append("production verification failed")
    elif not signed:
        reasons.append("production signature and upload have not been authorized")
    publication_status = ("released" if released else "ready_for_upload" if ready else
                          "approved_pending_publication" if approved else "pending_approval")
    return {"format": "omega-channel-precheck-v1", "checked_at": datetime.now(timezone.utc).isoformat(),
            "channel": candidate, "target_ok": target, "artifacts_ok": artifacts,
            "signing_procedure_ok": signing_ok, "packages": packages,
            "status": status, "publication_status": publication_status,
            "publication_ready": ready, "blocking_reasons": reasons}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--policy", type=Path, default=ROOT / "scripts/release-policy.json")
    parser.add_argument("--distribution", type=Path)
    parser.add_argument("--signing-plan", type=Path,
                        default=ROOT / "evidence/1.14.0-linux-x86_64/engineering/release-signing-plan.json")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    report = inspect(args.policy, args.distribution, args.signing_plan)
    data = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(data)
    print(data, end="")
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
