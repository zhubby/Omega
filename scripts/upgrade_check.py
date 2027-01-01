"""Check upgrade, rollback and offline backup between two JSONL-capable Omega versions."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from install import LEGACY_TOOLS, install, select, verify
from rc_support import fingerprint


def backup_sessions(source, destination):
    """Copy session logs only after the demo process has exited."""
    logs = sorted(source.glob('*.jsonl'))
    if not logs:
        raise ValueError('Expected at least one JSONL session')
    destination.mkdir(mode=0o700)
    files = {}
    for log in logs:
        if log.is_symlink() or not log.is_file():
            raise ValueError(f'Expected a regular session file at {log}')
        copied = destination / log.name
        shutil.copy2(log, copied)
        files[log.name] = fingerprint(copied)
        if fingerprint(log) != files[log.name]:
            raise ValueError('Session changed while creating backup')
    return files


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

    def tui(sessions, prompt, required):
        program = 'omega-tui' if (active / 'omega-tui').is_file() else 'omega'
        # Older builds predate --no-config.
        environment = dict(os.environ, HOME=str(output), XDG_CONFIG_HOME=str(output / '.config'))
        text = subprocess.run([active / program, '--demo', '--session-dir', sessions], cwd=output, input=prompt+'\n/quit\n',
                              env=environment, text=True, capture_output=True, timeout=30, check=True).stdout
        if not all(marker in text for marker in required):
            raise ValueError('Expected conversation missing from terminal')

    legacy = (old / 'omega-tui').is_file()
    first, second = version(old, legacy=legacy), version(new)
    if first == second:
        raise ValueError('Expected two different versions')
    install(prefix, old, first, legacy=legacy)
    original = output / 'before'
    tui(original, 'before', ['Echo before'])
    copy = output / 'before-backup'
    backup = backup_sessions(original, copy)
    upgraded = output / 'upgraded'
    backup_sessions(copy, upgraded)
    install(prefix, new, second)
    if version(active) != second:
        raise ValueError('New binaries not active')
    tui(upgraded, '/resume\nafter\n/history', ['Echo before', 'Echo after'])
    subprocess.run([active / 'omega', '--session-dir', upgraded, '--session', 'terminal',
                    'sessions', 'verify'], check=True, timeout=15, capture_output=True)
    select(prefix, first)
    if version(active, legacy=legacy) != first:
        raise ValueError('Previous binaries not active')
    restored = output / 'restored'
    if backup_sessions(copy, restored) != backup:
        raise ValueError('Rollback backup changed during upgrade')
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
                backup=backup, upgrade=True, rollback=True, restored=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ['old', 'new', 'output']:
        parser.add_argument('--' + key, type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(check(args.old.absolute(), args.new.absolute(), args.output.absolute()), indent=2))
