"""Check a local version upgrade, binary rollback and independent SQLite backup restore."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from install import install, select, TOOLS, verify
from rc_support import fingerprint


def check(old, new, output):
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    prefix = output / 'installed'
    prefix.mkdir(mode=0o700)
    active = prefix / 'bin'

    def version(directory):
        versions = {subprocess.check_output([directory / name, '--version'], text=True, timeout=10)
                    .strip().split()[-1] for name in TOOLS if name != 'omega-acp'}
        subprocess.run([directory / 'omega-acp', '--help'], capture_output=True, check=True, timeout=10)
        if len(versions) != 1:
            raise ValueError('Version mismatch in installed programs')
        return versions.pop()

    def tui(db, prompt, required):
        text = subprocess.run([active / 'omega-tui', '--demo', '--db', db], cwd=output, input=prompt+'\n/quit\n',
                              text=True, capture_output=True, timeout=30, check=True).stdout
        if not all(marker in text for marker in required):
            raise ValueError('Expected conversation missing from terminal')

    def backup(db, destination):
        with sqlite3.connect(db) as source, sqlite3.connect(destination) as target:
            source.backup(target)

    first, second = version(old), version(new)
    if first == second:
        raise ValueError('Expected two different versions')
    install(prefix, old, first)
    original = output / 'before.db'
    tui(original, 'before', ['Echo before'])
    copy = output / 'before-backup.db'
    backup(original, copy)
    upgraded = output / 'upgraded.db'
    backup(copy, upgraded)
    install(prefix, new, second)
    if version(active) != second:
        raise ValueError('New binaries not active')
    tui(upgraded, '/resume\nafter\n/history', ['Echo before', 'Echo after'])
    subprocess.run([active / 'omega', '--db', upgraded, '--session', 'terminal',
                    'sessions', 'verify'], check=True, timeout=15, capture_output=True)
    select(prefix, first)
    if version(active) != first:
        raise ValueError('Previous binaries not active')
    restored = output / 'restored.db'
    backup(copy, restored)
    tui(restored, '/resume', ['Echo before'])
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        try:
            install(prefix, Path(tmp), second)
        except ValueError:
            pass
        else:
            raise ValueError('Missing product accepted')
    if version(active) != first:
        raise ValueError('Failed install changed the active release')
    select(prefix, second)
    return dict(old=first, active=version(active), binaries=verify(active.resolve()),
                backup=fingerprint(copy), upgrade=True, rollback=True, restored=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ['old', 'new', 'output']:
        parser.add_argument('--' + key, type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(check(args.old.absolute(), args.new.absolute(), args.output.absolute()), indent=2))
