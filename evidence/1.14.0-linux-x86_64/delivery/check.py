"""Rehearse native, unpublished Omega packages in a fresh private directory."""
import argparse
from contextlib import closing
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import shutil
import sqlite3
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'scripts'))
from install import TOOLS, digest, verify
from live_support import unpack_distribution
from rc_support import fingerprint


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def now():
    return datetime.now(timezone.utc).isoformat()


def run(*args, data=b'', directory=None):
    return subprocess.run(args, cwd=directory, input=data, capture_output=True,
                          timeout=120, check=True).stdout


def versions(binaries, workspace, expected):
    request = dict(jsonrpc='2.0', id=1, method='initialize',
                   params=dict(protocolVersion=1, clientCapabilities={}))
    hello = json.loads(run(binaries / 'omega-acp', '--db', workspace / 'hello.db',
                           data=(json.dumps(request) + '\n').encode(), directory=workspace))['result']
    require(hello['protocolVersion'] == 1 and hello['agentInfo']['name'] == 'omega',
            'Unexpected ACP identity')
    found = {'omega-acp': hello['agentInfo']['version']}
    for tool in TOOLS:
        if tool != 'omega-acp':
            found[tool] = run(binaries / tool, '--version', directory=workspace).decode().split()[-1]
    require(set(found.values()) == {expected}, 'Mixed product versions')
    return found


def session(path):
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
        require(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)], 'SQLite integrity')
        (name, revision, body, version), = db.execute('SELECT id,revision,body,version FROM sessions')
        current = json.loads(body)
        archived = [json.loads(row[0]) for row in db.execute(
            'SELECT body FROM session_runs WHERE session_id=? ORDER BY ordinal', (name,))]
        require(name == 'terminal' and len(archived) == current.get('archived', 0)
                and revision == current['revision'], 'Unexpected database layout')
        history = [(r['command'], r['events']) for r in archived + current['runs']]
    return dict(version=version, revision=revision, runs=len(history),
                events=sum(len(events) for _, events in history), integrity='ok'), history


def validate_database(cli, db, expected_runs):
    result = json.loads(run(cli, '--db', db, '--session', 'terminal', 'sessions', 'verify'))
    require(result['valid'] and result['runs'] == expected_runs and result['status'] == 'completed',
            'CLI session verification failed')
    return {k: result[k] for k in ('events', 'runs', 'revision', 'status', 'valid')}


def check_history(upgrade, tools, source):
    snapshots = {}
    histories = {}
    for key in ('before', 'before-backup', 'upgraded', 'restored'):
        snapshots[key], histories[key] = session(upgrade / (key + '.db'))
    require(histories['before'] == histories['before-backup'] == histories['restored']
            == histories['upgraded'][:1], 'Rollback lost original history')
    require(len(histories['upgraded']) == 2 and histories['upgraded'][0][1][-1] ==
            {'Ended': {'Completed': 'Echo before'}} and histories['upgraded'][1][1][-1] ==
            {'Ended': {'Completed': 'Echo after'}}, 'Missing upgraded session')
    snapshots['verified_upgrade'] = validate_database(tools / 'omega', upgrade / 'upgraded.db', 2)

    # The 1.9 TUI already stores v3. Exercise a genuine format change separately.
    fixture = source / 'crates/omega-sqlite/tests/fixtures/release-snapshots.json'
    case, = [row for row in json.loads(fixture.read_bytes()) if row['name'] == 'legacy-v1-completed']
    legacy = upgrade / 'legacy.db'
    with closing(sqlite3.connect(legacy)) as db:
        db.execute('CREATE TABLE sessions (id TEXT PRIMARY KEY, revision INTEGER NOT NULL, '
                   'body TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1)')
        db.execute('INSERT INTO sessions VALUES (?, ?, ?, ?)',
                   ('terminal', case['session']['revision'], json.dumps(case['session']), case['version']))
        db.commit()
    run(tools / 'omega-tui', '--demo', '--db', legacy, data=b'/resume\nafter\n/history\n/quit\n',
        directory=upgrade)
    migrated, history = session(legacy)
    original, = case['session']['runs']
    require(case['version'] == 1 and migrated['version'] == 3 and len(history) == 2 and
            history[0] == (original['command'], original['events']) and history[1][1][-1] ==
            {'Ended': {'Completed': 'Echo after'}}, 'Legacy migration lost history')
    snapshots['legacy_migration'] = dict(fixture=case['name'], fixture_file=fingerprint(fixture),
                                         original_version=case['version'], after=migrated,
                                         verified=validate_database(tools / 'omega', legacy, 2))
    return snapshots


def signatures(packages, scripts, evidence):
    cmd = [sys.executable, '-B', scripts / 'integrity.py']
    payload = run(*cmd, packages)
    public, signature = evidence / 'test-public.pem', evidence / 'test.sig'
    (evidence / 'manifest.json').write_bytes(payload)
    with tempfile.TemporaryDirectory(dir=evidence.parent) as temp:
        scratch = Path(temp)
        key = scratch / 'one-time.pem'
        run('openssl', 'genrsa', '-out', key, '2048')
        run('openssl', 'rsa', '-in', key, '-pubout', '-out', public)
        run('openssl', 'dgst', '-sha256', '-sign', key, '-out', signature, data=payload)
        key.unlink()
        verify_args = ['--public-key', public, '--signature', signature]
        run(*cmd, packages, *verify_args)
        changed = shutil.copytree(packages, scratch / 'changed')
        rejected = []
        for name in json.loads(payload)['archives']:
            with (changed / name).open('ab') as output:
                output.write(b'altered')
            bad = subprocess.run([*cmd, changed, *verify_args], capture_output=True, timeout=30)
            require(bad.returncode == 1 and bad.stderr.strip() == b'Archive signature verification failed',
                    'Modified archive unexpectedly passed or failed for unrelated reasons')
            rejected.append(name)
            shutil.copyfile(packages / name, changed / name)
        run(*cmd, changed, *verify_args)
    return dict(scope='Ephemeral RSA-2048/SHA-256 verification exercise only. No release authorization.',
                openssl=run('openssl', 'version').decode().strip(), public_key=fingerprint(public),
                signature=fingerprint(signature), manifest=fingerprint(evidence / 'manifest.json'),
                verified=True, changed_archives_rejected=rejected)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dist', type=Path, required=True, help='Successful native dist-check directory')
    parser.add_argument('--old', type=Path, required=True, help='Trusted 1.9.0 directory with all four executables')
    parser.add_argument('--output', type=Path, required=True, help='New private output directory')
    args = parser.parse_args()
    started = now()
    os.umask(0o077)
    output = args.output.absolute()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    for name in ('HOME', 'TMPDIR'):
        path = output / name.lower()
        path.mkdir()
        os.environ[name] = str(path)
    for name in tuple(os.environ):
        if name.startswith('OMEGA_'):
            del os.environ[name]
    evidence = output / 'evidence'
    evidence.mkdir()
    binding = unpack_distribution(args.dist, output / 'unpacked')
    policy = binding.pop('policy')
    source, current = binding.pop('source'), binding.pop('binaries')
    target = policy['target']
    require((platform.system(), platform.machine()) == (target['system'], target['machine']),
            'A native host is required')
    require(policy['product_version'] == '1.14.0', 'Wrong product version')
    old = args.old.resolve()
    old_hashes = {name: digest(old / name) for name in TOOLS}
    if (old / 'checksums.json').exists():
        require(verify(old) == old_hashes, 'Previous binary verification failed')
    old_versions = versions(old, output, '1.9.0')
    scripts = source / 'scripts'
    upgrade = output / 'upgrade'
    result = json.loads(run(sys.executable, '-B', scripts / 'upgrade_check.py',
                            '--old', old, '--new', current, '--output', upgrade, directory=output))
    installed = upgrade / 'installed'
    active = installed / 'bin'
    require(result['old'] == '1.9.0' and result['active'] == '1.14.0'
            and result['upgrade'] and result['rollback'] and result['restored'], 'Upgrade failed')
    require(result['binaries'] == verify(active.resolve()) == {n: digest(current / n) for n in TOOLS}
            and old_hashes == verify(installed / 'versions/1.9.0'), 'Wrong installed binaries')
    current_versions = versions(active, output, '1.14.0')
    databases = check_history(upgrade, active, source)
    signature = signatures(args.dist.resolve() / 'packages', scripts, evidence)
    report = dict(format='omega-native-delivery-v1', target=target, started_at=started,
                  finished_at=now(), status='passed', publication_ready=False,
                  binding=binding, python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                  previous=dict(versions=old_versions, binaries=old_hashes),
                  installed=current_versions, upgrade=result, databases=databases, test_signature=signature)
    (evidence / 'report.json').write_text(json.dumps(report, indent=2, sort_keys=True) + '\n')
    print('Native upgrade, rollback, restore, migration and test signature passed.', target['label'])


if __name__ == '__main__':
    main()
