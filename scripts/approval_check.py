"""Check the candidate-release approval checklist and preserve missing approvals."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re


REQUIRED = ("technical_acceptance", "clean_checkout", "dependency_audit", "msrv",
            "license", "public_channel", "distribution", "signing", "r1", "r2", "r3")


def verified_publication(directory, version):
    """Cross-check the GitHub download record against the local signing record."""
    if not isinstance(version, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        return False
    try:
        record = json.loads((directory / "publication.json").read_text())
        plan = json.loads((directory / "release-signing-plan.json").read_text())
        if not isinstance(record, dict) or not isinstance(plan, dict):
            return False
        published = datetime.fromisoformat(record.get("published_at", ""))
    except (OSError, ValueError, TypeError):
        return False
    tag = f"v{version}"
    names = {f"omega-{version}-source.tar.gz", f"omega-{version}-linux-x86_64.tar.gz",
             f"omega-{version}-public.pem", f"omega-{version}-linux-x86_64.release.sig.json",
             "SHA256SUMS"}
    assets = record.get("assets")
    return (
        record.get("format") == "omega-publication-v1"
        and record.get("tag") == tag
        and record.get("url") == f"https://github.com/zhubby/Omega/releases/tag/{tag}"
        and published.tzinfo == timezone.utc
        and isinstance(record.get("commit"), str)
        and re.fullmatch(r"[0-9a-f]{40}", record["commit"]) is not None
        and record.get("draft") is False and record.get("prerelease") is False
        and record.get("signature_verified") is True
        and isinstance(record.get("key_id"), str)
        and re.fullmatch(r"sha256:[0-9a-f]{64}", record["key_id"]) is not None
        and record["key_id"] == plan.get("key_id")
        and isinstance(assets, dict) and set(assets) == names
        and assets == plan.get("assets")
        and all(isinstance(item, dict) and type(item.get("bytes")) is int and item["bytes"] > 0
                and isinstance(item.get("sha256"), str) and re.fullmatch(r"[0-9a-f]{64}", item["sha256"])
                for item in assets.values())
    )


def inspect(path):
    data = json.loads(Path(path).read_text())
    technical_missing = [name for name in REQUIRED
                         if data.get("checks", {}).get(name, {}).get("status") != "passed"]
    candidate = data.get("candidate_approval", {})
    publication = data.get("publication_approval", {})
    signing = data.get("signing_approval", {})
    maintainer = data.get("maintainer_approval", {})
    personal_project = data.get("approval_model") == "personal_project_single_maintainer"
    approval_blockers = []
    if personal_project:
        if (not maintainer.get("approved_by")
                or not maintainer.get("approved_at")
                or not maintainer.get("approval_reference")):
            approval_blockers.append("maintainer_release_attestation")
    else:
        if data.get("checks", {}).get("license", {}).get("approval"):
            approval_blockers.append("license_legal_approval")
        if data.get("checks", {}).get("public_channel", {}).get("approval"):
            approval_blockers.append("public_channel_owner_approval")
        if data.get("checks", {}).get("msrv", {}).get("approval"):
            approval_blockers.append("msrv_policy_approval")
        if not candidate.get("approved_by") or not candidate.get("approved_at") or not candidate.get("approval_reference"):
            approval_blockers.append("candidate_approval")
        if not publication.get("approved_by") or not publication.get("approved_at") or not publication.get("approval_reference"):
            approval_blockers.append("publication_approval")
        if not signing.get("approved_by") or not signing.get("approved_at") or not signing.get("approval_reference"):
            approval_blockers.append("production_signing_authorization")
    approval_granted = (
        all(maintainer.get(field) for field in
            ("approved_by", "approved_at", "approval_reference"))
        if personal_project else (
            bool(candidate.get("approved_by"))
            and bool(publication.get("approved_by"))
            and bool(signing.get("approved_by"))
        )
    )
    pending_state = (data.get("candidate_status") == "pending_approval"
                     and data.get("publication_ready") is False
                     and data.get("release_status") == "blocked")
    approved_personal = (
        personal_project
        and approval_granted
        and not technical_missing
        and data.get("candidate_status") == "approved"
    )
    awaiting_publication = (
        data.get("publication_ready") is False
        and data.get("release_status") == "approved_pending_publication"
    )
    released = (
        data.get("release_status") == "released"
        and data.get("publication_ready") is True
        and data.get("blocking_reasons") == []
        and maintainer.get("status", "approved") == "approved"
        and verified_publication(Path(path).parent, data.get("product_version"))
    )
    valid_state = pending_state or (approved_personal and (awaiting_publication or released))
    return {"format": "omega-release-approval-check-v1", "checked_at": datetime.now(timezone.utc).isoformat(),
            "candidate_status": data.get("candidate_status"), "publication_ready": data.get("publication_ready"),
            "release_status": data.get("release_status"), "checks": data.get("checks", {}),
            "approval_model": data.get("approval_model"),
            "missing_or_pending": technical_missing,
            "technical_missing": technical_missing,
            "approval_blockers": approval_blockers,
            "candidate_approval": candidate,
            "publication_approval": publication,
            "signing_approval": signing,
            "maintainer_approval": maintainer,
            "state_valid": valid_state,
            "status": "passed" if valid_state else "failed",
            "approval_granted": approval_granted}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checklist", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    report = inspect(args.checklist)
    text = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text)
    print(text, end="")
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
