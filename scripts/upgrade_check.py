"""Check a local version upgrade, binary rollback and independent SQLite backup restore."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from install import LEGACY_TOOLS, install, select, verify
from rc_support import fingerprint


def check(old, new, output):
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    prefix = output / 'installed'
    prefix.mkdir(mode=0o700)
    active = prefix / 'bin'

    def version(directory, *, legacy=False):
        def read_version(name):
            return subprocess.check_output([directory / name, '--version'], text=True,
                                           timeout=10).strip().split()[-1]

        current = read_version('omega')
        if legacy:
            for name in LEGACY_TOOLS:
                if name not in ('omega', 'omega-acp') and read_version(name) != current:
                    raise ValueError('Version mismatch in installed programs')
        acp = [directory / 'omega-acp'] if legacy else [directory / 'omega', 'acp']
        subprocess.run([*acp, '--help'], capture_output=True, check=True, timeout=10)
        return current

    def tui(db, prompt, required):
        program = 'omega-tui' if (active / 'omega-tui').is_file() else 'omega'
        text = subprocess.run([active / program, '--demo', '--db', db], cwd=output, input=prompt+'\n/quit\n',
                              text=True, capture_output=True, timeout=30, check=True).stdout
        if not all(marker in text for marker in required):
            raise ValueError('Expected conversation missing from terminal')

    def backup(db, destination):
        with sqlite3.connect(db) as source, sqlite3.connect(destination) as target:
            source.backup(target)

    legacy = (old / 'omega-tui').is_file()
    first, second = version(old, legacy=legacy), version(new)
    if first == second:
        raise ValueError('Expected two different versions')
    install(prefix, old, first, legacy=legacy)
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
    if version(active, legacy=legacy) != first:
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
    if version(active, legacy=legacy) != first:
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
