"""Run release checks from a clean temporary checkout of the current tree.

The current repository is left untouched.  The snapshot includes tracked
changes and non-ignored untracked files, records a local temporary commit, and
proves that the resulting checkout has no pending Git changes before running
the requested checks.  The temporary commit is evidence of the tested tree,
not a project commit and is never pushed.
"""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run(command, cwd, *, check=True):
    return subprocess.run(command, cwd=cwd, check=check, capture_output=True, text=True)


def git_paths(root):
    tracked = run(["git", "ls-files", "-z"], root).stdout.split("\0")
    untracked = run(["git", "ls-files", "--others", "--exclude-standard", "-z"], root).stdout.split("\0")
    return sorted({path for path in tracked + untracked if path and
                   not any(part == "__pycache__" or part.endswith(".pyc")
                           for part in Path(path).parts)})


def copy_entry(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if source.is_symlink():
        destination.unlink(missing_ok=True)
        destination.symlink_to(os.readlink(source))
    elif source.is_file():
        shutil.copyfile(source, destination)
        destination.chmod(source.stat().st_mode & 0o7777)
    else:
        raise ValueError(f"unsupported source entry: {source}")


def snapshot(root, destination):
    paths = git_paths(root)
    destination.mkdir(parents=True, exist_ok=False)
    for relative in paths:
        source = root / relative
        if source.exists() or source.is_symlink():
            copy_entry(source, destination / relative)
    run(["git", "init", "--quiet"], destination)
    run(["git", "config", "user.name", "Omega clean-checkout"], destination)
    run(["git", "config", "user.email", "clean-checkout@invalid"], destination)
    run(["git", "add", "--all"], destination)
    if not run(["git", "diff", "--cached", "--quiet"], destination, check=False).returncode:
        raise ValueError("snapshot unexpectedly contains no files")
    run(["git", "commit", "--quiet", "-m", "clean-checkout snapshot"], destination)
    status = run(["git", "status", "--porcelain=v1"], destination).stdout
    if status:
        raise ValueError(f"snapshot is not clean: {status}")
    head = run(["git", "rev-parse", "HEAD"], destination).stdout.strip()
    return {"head": head, "files": len(paths), "status": "clean", "paths": paths}


def command_stage(name, command, cwd, logs):
    started = datetime.now(timezone.utc).isoformat()
    result = subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True)
    log = logs / f"{name}.log"
    log.write_text(result.stdout)
    return {"name": name, "command": command, "cwd": str(cwd), "log": str(log),
            "started_at": started, "exit_code": result.returncode,
            "status": "passed" if result.returncode == 0 else "failed"}


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="new output directory")
    parser.add_argument("--skip-cargo", action="store_true", help="only create and verify the clean snapshot")
    options = parser.parse_args(arguments)
    root = Path(__file__).resolve().parents[1]
    output = options.output.expanduser().absolute() if options.output else Path(
        tempfile.mkdtemp(prefix="omega-clean-checkout-"))
    if options.output:
        output.mkdir(parents=True, exist_ok=False)
    snapshot_root = output / "checkout"
    logs = output / "logs"
    logs.mkdir()
    report = {"format": "omega-clean-checkout-v1", "status": "failed",
              "source_root": str(root), "output": str(output),
              "started_at": datetime.now(timezone.utc).isoformat(), "stages": {}}
    try:
        report["snapshot"] = snapshot(root, snapshot_root)
        python_version = subprocess.run([sys.executable, "--version"], capture_output=True,
                                        text=True, check=True)
        report["environment"] = {
            "system": os.uname().sysname,
            "machine": os.uname().machine,
            "python": (python_version.stdout or python_version.stderr).strip(),
            "cargo": subprocess.run(["cargo", "--version"], capture_output=True,
                                     text=True, check=True).stdout.strip(),
            "rustc": subprocess.run(["rustc", "--version"], capture_output=True,
                                     text=True, check=True).stdout.strip(),
        }
        if not options.skip_cargo:
            environment = os.environ.copy()
            environment["CARGO_NET_OFFLINE"] = "true"
            environment["CARGO_TARGET_DIR"] = str(output / "target")
            stages = [
                ("release_check", ["sh", "scripts/release-check.sh"]),
                ("docs_check", ["sh", "scripts/docs-check.sh"]),
                ("python_tests", [sys.executable, "-B", "-m", "unittest", "discover", "-s", "scripts/tests", "-q"]),
            ]
            for name, command in stages:
                started = datetime.now(timezone.utc).isoformat()
                result = subprocess.run(command, cwd=snapshot_root, env=environment,
                                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
                log = logs / f"{name}.log"
                log.write_text(result.stdout)
                report["stages"][name] = {"command": command, "cwd": str(snapshot_root),
                    "log": str(log), "started_at": started, "exit_code": result.returncode,
                    "status": "passed" if result.returncode == 0 else "failed"}
                if result.returncode:
                    raise RuntimeError(f"{name} failed with exit code {result.returncode}")
        report["status"] = "passed"
        return_code = 0
    except (OSError, ValueError, RuntimeError) as error:
        report["error"] = str(error)
        return_code = 1
    report["finished_at"] = datetime.now(timezone.utc).isoformat()
    report_path = output / "report.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
    print(json.dumps({"status": report["status"], "report": str(report_path),
                      "checkout": str(snapshot_root)}))
    return return_code


if __name__ == "__main__":
    raise SystemExit(main())
