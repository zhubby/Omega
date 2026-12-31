import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from dist_support import create_packages, load_policy, unpack_bundle, validate_rc
from rc_check import STAGES
from rc_support import fingerprint
from test_rc_check import CARGO_OVERRIDES
import dist_check


POLICY = Path(__file__).resolve().parents[1] / 'release-policy.json'
VERSION = '1.14.0'


def write_json(path, value):
    path.write_text(json.dumps(value))


def fixture(root):
    root.mkdir()
    source = root / 'source'
    files = {
        'Cargo.toml': f'[workspace.package]\nversion = "{VERSION}"\n',
        'Cargo.lock': 'version = 4\n',
        'LICENSE': 'test license',
        'README.md': 'original SDK documentation\n',
        'scripts/release-check.sh': '#!/bin/sh\nexit 0\n',
        'examples/rc_host/Cargo.toml': '[workspace]\n',
    }
    names = [*files, 'scripts/rc-source-files.txt']
    files[names[-1]] = '\n'.join(names) + '\n'
    entries = []
    for name, contents in files.items():
        path = source / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)
        entries.append({'path': name, **fingerprint(path)})
    artifacts = {}
    (root / 'artifacts').mkdir()
    for name in ['omega', 'omega-rc-host']:
        path = root / 'artifacts' / name
        path.write_text('#!/bin/sh\nexit 0\n')
        path.chmod(0o755)
        artifacts[name] = {'path': str(path), 'built_from': str(root / 'build/release' / name),
                           **fingerprint(path)}
    write_json(root / 'source-manifest.json', entries)
    report = {
        'format': 'omega-rc-report-v1', 'status': 'passed', 'publication_ready': False,
        'stages': {name: {'status': 'passed', 'exit_code': 0} for name in STAGES},
        'source_manifest': str(root / 'source-manifest.json'), 'source_files': len(entries),
        'source_identity': hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest(),
        'environment': {'system': 'Linux', 'machine': 'x86_64', 'tools': {
            'rustc': 'rustc 1.100.1 (test)', 'cargo': 'cargo 1.100.1 (test)', 'python': 'Python 3.13.16',
        }},
        'artifacts': artifacts,
    }
    write_json(root / 'report.json', report)
    return report


class FixtureCase(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name).resolve()
        self.root = self.directory / 'rc'
        self.report = fixture(self.root)
        self.policy = load_policy(POLICY)


class InputTests(FixtureCase):
    def test_valid_input_binds_source_version_target_and_all_artifacts(self):
        result = validate_rc(self.root, self.policy)
        self.assertEqual(result['version'], VERSION)
        self.assertEqual(result['source_identity'], self.report['source_identity'])
        self.assertEqual(set(result['artifacts']), {'omega', 'omega-rc-host'})

    def test_modified_or_missing_source_and_artifacts_are_rejected(self):
        for name in ['source/README.md', 'artifacts/omega', 'artifacts/omega-rc-host']:
            path = self.root / name
            contents = path.read_bytes()
            for replacement in [b'changed', None]:
                with self.subTest(name=name, replacement=replacement):
                    if replacement is None:
                        path.unlink()
                    else:
                        path.write_bytes(replacement)
                    with self.assertRaises((ValueError, FileNotFoundError)):
                        validate_rc(self.root, self.policy)
                    path.write_bytes(contents)
                    if name.startswith('artifacts/'):
                        path.chmod(0o755)

    def test_report_failures_missing_stages_and_wrong_identity_cannot_pass(self):
        variants = [
            {'status': 'failed'}, {'format': 'future-report'}, {'publication_ready': True},
            {'source_identity': '0' * 64}, {'source_files': 0},
            {'stages': {'gate': {'status': 'passed'}}},
            {'stages': {name: {'status': 'unverified'} for name in STAGES}},
            {'source_manifest': '/tmp/foreign-manifest.json'},
        ]
        for changes in variants:
            with self.subTest(changes=changes):
                write_json(self.root / 'report.json', self.report | changes)
                with self.assertRaises(ValueError):
                    validate_rc(self.root, self.policy)

    def test_wrong_target_version_toolchain_and_source_manifest_are_rejected(self):
        for key, value in [('machine', 'arm64'), ('system', 'OtherOS'),
                           ('tools', {'rustc': 'rustc 0.0.0'})]:
            write_json(self.root / 'report.json', self.report | {
                'environment': self.report['environment'] | {key: value},
            })
            with self.assertRaises(ValueError):
                validate_rc(self.root, self.policy)
        write_json(self.root / 'report.json', self.report)
        manifest = self.root / 'source-manifest.json'
        entries = json.loads(manifest.read_text())
        write_json(manifest, entries + [entries[0]])
        with self.assertRaises(ValueError):
            validate_rc(self.root, self.policy)
        write_json(manifest, entries)
        policy_path = self.directory / 'policy.json'
        write_json(policy_path, self.policy | {'product_version': '0.2.2'})
        with self.assertRaises(ValueError):
            validate_rc(self.root, load_policy(policy_path))

    def test_symlink_components_and_foreign_artifact_paths_are_rejected(self):
        artifact = self.root / 'artifacts/omega'
        outside = self.directory / 'outside'
        outside.write_bytes(artifact.read_bytes())
        artifact.unlink()
        artifact.symlink_to(outside)
        with self.assertRaises(ValueError):
            validate_rc(self.root, self.policy)
        artifact.unlink()
        artifact.write_bytes(outside.read_bytes())
        artifact.chmod(0o755)
        self.report['artifacts']['omega']['path'] = str(outside)
        write_json(self.root / 'report.json', self.report)
        with self.assertRaises(ValueError):
            validate_rc(self.root, self.policy)

    def test_policy_rejects_unsafe_labels_and_invented_public_release_approval(self):
        for policy in [self.policy | {'target': self.policy['target'] | {'label': '../outside'}},
                       self.policy | {'decisions': self.policy['decisions'] | {'license': 'approved'}}]:
            path = self.directory / 'policy.json'
            write_json(path, policy)
            with self.assertRaises(ValueError):
                load_policy(path)

    def test_passed_status_cannot_hide_a_failed_timed_out_or_interrupted_command(self):
        for changes in [{'exit_code': 73}, {'exit_code': None}, {'timed_out': True}, {'interrupted': True}]:
            with self.subTest(changes=changes):
                stages = self.report['stages'] | {'gate': self.report['stages']['gate'] | changes}
                write_json(self.root / 'report.json', self.report | {'stages': stages})
                with self.assertRaises(ValueError):
                    validate_rc(self.root, self.policy)

    def test_source_symlink_and_non_executable_artifact_are_rejected(self):
        path = self.root / 'source/README.md'
        outside = self.directory / 'original.md'
        path.rename(outside)
        path.symlink_to(outside)
        with self.assertRaises(ValueError):
            validate_rc(self.root, self.policy)
        path.unlink()
        outside.rename(path)
        (self.root / 'artifacts/omega').chmod(0o644)
        with self.assertRaises(ValueError):
            validate_rc(self.root, self.policy)


class BundleTests(FixtureCase):
    def packages(self):
        return create_packages(validate_rc(self.root, self.policy), self.directory / 'packages')

    def test_roundtrip_uses_only_snapshot_and_excludes_host_logs_and_sdk_binary(self):
        (self.root / 'work').mkdir()
        (self.root / 'work/private.jsonl').write_text('private')
        packages = self.packages()
        self.assertEqual(set(packages), {'source', 'binaries'})
        for kind, package in packages.items():
            destination = self.directory / kind
            unpack_bundle(package, destination)
            build_info = (destination / 'BUILD-INFO.json').read_text()
            self.assertNotIn(str(self.root), build_info)
            self.assertFalse(json.loads(build_info)['publication_ready'])
            self.assertTrue((destination / 'BUNDLE-MANIFEST.json').is_file())
            self.assertFalse((destination / 'report.json').exists())
            self.assertFalse(list(destination.rglob('private.jsonl')))
            self.assertFalse((destination / 'bin/omega-rc-host').exists())
        self.assertEqual((self.directory / 'source/source/README.md').read_text(),
                         'original SDK documentation\n')
        self.assertTrue(os.access(self.directory / 'binaries/bin/omega', os.X_OK))
        self.assertEqual([file.name for file in (self.directory / 'binaries/bin').iterdir()], ['omega'])
        self.assertFalse((self.directory / 'source/source/target').exists())
        self.assertNotIn('./bin/omega', (self.directory / 'source/GUIDE.md').read_text())
        self.assertNotIn('source/scripts/', (self.directory / 'binaries/GUIDE.md').read_text())

    def test_changes_after_input_validation_are_not_silently_packaged(self):
        validated = validate_rc(self.root, self.policy)
        (self.root / 'source/README.md').write_text('changed after validation')
        with self.assertRaises(ValueError):
            create_packages(validated, self.directory / 'packages')

    def rewrite(self, package, mutation):
        path = Path(package['path'])
        with tarfile.open(path, 'r:gz') as archive:
            members = [(member, archive.extractfile(member).read()) for member in archive]
        with tarfile.open(path, 'w:gz') as archive:
            for member, contents in mutation(members):
                archive.addfile(member, io.BytesIO(contents) if member.isfile() else None)
        package.update(fingerprint(path))

    def test_checksum_or_member_content_change_is_rejected_before_writing(self):
        package = self.packages()['binaries']
        path = Path(package['path'])
        original = path.read_bytes()
        path.write_bytes(original + b'changed')
        destination = self.directory / 'unpacked'
        with self.assertRaises(ValueError):
            unpack_bundle(package, destination)
        path.write_bytes(original)

        def change(members):
            member, contents = members[0]
            return [(member, b'x' * len(contents)), *members[1:]]

        self.rewrite(package, change)
        with self.assertRaises(ValueError):
            unpack_bundle(package, destination)
        self.assertFalse(destination.exists())

    def test_unsafe_unknown_duplicate_and_special_members_are_rejected(self):
        packages = self.packages()
        package = packages['binaries']
        original = Path(package['path']).read_bytes()
        for name, kind in [('../escape', tarfile.REGTYPE), ('/escape', tarfile.REGTYPE),
                           ('./bin/omega', tarfile.REGTYPE), ('C:\\escape', tarfile.REGTYPE),
                           ('.env', tarfile.REGTYPE), ('unexpected.txt', tarfile.REGTYPE),
                           ('bin/omega', tarfile.REGTYPE), ('link', tarfile.SYMTYPE),
                           ('hardlink', tarfile.LNKTYPE), ('pipe', tarfile.FIFOTYPE),
                           ('directory', tarfile.DIRTYPE)]:
            with self.subTest(name=name, kind=kind):
                Path(package['path']).write_bytes(original)
                package.update(fingerprint(package['path']))

                def append(members):
                    member = tarfile.TarInfo(name)
                    member.type = kind
                    member.linkname = '../outside'
                    member.mode = 0o644
                    return [*members, (member, b'')]

                self.rewrite(package, append)
                destination = self.directory / 'unpacked'
                with self.assertRaises(ValueError):
                    unpack_bundle(package, destination)
                self.assertFalse(destination.exists())

    def test_mode_limits_and_existing_destination_are_enforced(self):
        package = self.packages()['binaries']
        destination = self.directory / 'unpacked'
        destination.mkdir()
        (destination / 'keep').write_text('keep')
        with self.assertRaises((ValueError, FileExistsError)):
            unpack_bundle(package, destination)
        self.assertEqual((destination / 'keep').read_text(), 'keep')
        with patch('dist_support.MAX_TOTAL_BYTES', 1):
            with self.assertRaises(ValueError):
                unpack_bundle(package, self.directory / 'limited')
        with patch('dist_support.MAX_MEMBERS', 1):
            with self.assertRaises(ValueError):
                unpack_bundle(package, self.directory / 'limited')

        def change_mode(members):
            members[0][0].mode = 0o777
            return members

        self.rewrite(package, change_mode)
        with self.assertRaises(ValueError):
            unpack_bundle(package, self.directory / 'bad-mode')

    def test_missing_member_or_conflicting_internal_manifest_is_rejected(self):
        package = self.packages()['source']
        path = Path(package['path'])
        original = path.read_bytes()
        self.rewrite(package, lambda members: members[1:])
        with self.assertRaises(ValueError):
            unpack_bundle(package, self.directory / 'missing-member')
        path.write_bytes(original)
        package.update(fingerprint(path))
        contents = b'{"format":"omega-bundle-v1","kind":"wrong","files":[]}'

        def change_manifest(members):
            member = members[-1][0]
            member.size = len(contents)
            return [*members[:-1], (member, contents)]

        self.rewrite(package, change_manifest)
        package['files'][-1].update(bytes=len(contents), sha256=hashlib.sha256(contents).hexdigest())
        with self.assertRaises(ValueError):
            unpack_bundle(package, self.directory / 'conflicting-manifest')


class DriverTests(FixtureCase):
    def run_driver(self, operation, extra_environment=None):
        output = self.directory / 'distribution'
        with patch.object(sys, 'argv', ['dist_check.py', '--rc', str(self.root),
                                       '--output', str(output)]), \
                patch('dist_check.run_stage', side_effect=operation), \
                patch('dist_check.shutil.which', return_value='/mock/tool'), \
                patch('dist_check.platform.system', return_value='Linux'), \
                patch('dist_check.platform.machine', return_value='x86_64'), \
                patch('dist_check.signal.signal'), \
                patch.dict(os.environ, extra_environment or {}):
            code = dist_check.main()
        return code, output, json.loads((output / 'report.json').read_text())

    def passing_stage(self, name, command, cwd, environment, timeout, log):
        contents = ''
        if name.endswith('_version'):
            contents = self.report['environment']['tools'][name.removesuffix('_version')]
        if name == 'sdk_build':
            binary = Path(environment['CARGO_TARGET_DIR']) / 'release/omega-rc-host'
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_text('#!/bin/sh\nexit 0\n')
            binary.chmod(0o755)
            contents = json.dumps({'reason': 'compiler-artifact', 'executable': str(binary),
                                   'target': {'name': 'omega-rc-host', 'kind': ['bin']}})
        Path(log).write_text(contents)
        return {'status': 'passed', 'exit_code': 0, 'log': str(log)}

    def test_success_runs_unpacked_source_and_only_unpacked_host_binaries(self):
        calls = {}

        def operation(name, command, cwd, environment, timeout, log):
            calls[name] = (command, cwd, environment)
            return self.passing_stage(name, command, cwd, environment, timeout, log)

        code, output, report = self.run_driver(operation, {
            'OMEGA_TEST_CLI_BIN': '/wrong/old/binary', 'OMEGA_API_KEY': 'not-for-tests',
            **CARGO_OVERRIDES,
        })
        self.assertEqual(code, 0)
        self.assertEqual(report['status'], 'passed')
        self.assertFalse(report['publication_ready'])
        self.assertEqual(len(report['blockers']), 4)
        self.assertTrue(all(stage['status'] == 'passed' for stage in report['stages'].values()))
        binary = str(output / 'unpacked/binaries/bin/omega')
        self.assertEqual(calls['cli'][2]['OMEGA_TEST_CLI_BIN'], binary)
        self.assertEqual(calls['acp'][2]['OMEGA_TEST_ACP_BIN'], binary)
        self.assertIn('omega-cli', calls['acp'][0])
        self.assertEqual(calls['tui'][0], [binary, 'tui', '--help'])
        self.assertEqual(calls['evals'][0], [binary, 'evals', '--trials', '1'])
        for name, (command, cwd, environment) in calls.items():
            self.assertEqual(environment['CARGO_TARGET_DIR'], str(output / 'build'))
            self.assertEqual(cwd, output / 'work')
            self.assertNotIn('OMEGA_API_KEY', environment)
            self.assertFalse(CARGO_OVERRIDES.keys() & environment.keys())
            if name not in ['cli', 'acp']:
                self.assertNotIn('OMEGA_TEST_CLI_BIN', environment)
        self.assertIn(str(output / 'unpacked/source/source/scripts/release-check.sh'),
                      calls['gate'][0])
        self.assertEqual(calls['sdk_first'][0], calls['sdk_replay'][0])
        self.assertTrue((output / 'unpacked/source/source/README.md').exists())

    def test_failure_timeout_and_interruption_stop_later_stages(self):
        from rc_support import run_stage

        for mode, expected in [('failure', 73), ('timeout', 124), ('interrupt', 130)]:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as folder:
                self.directory = Path(folder).resolve()
                self.root = self.directory / 'rc'
                self.report = fixture(self.root)

                def operation(name, command, cwd, environment, timeout, log):
                    if name == 'gate':
                        if mode == 'interrupt':
                            raise KeyboardInterrupt
                        code = 'raise SystemExit(73)' if mode == 'failure' else 'import time; time.sleep(5)'
                        # Only the timeout case should race interpreter startup.
                        deadline = 0.05 if mode == 'timeout' else timeout
                        return run_stage(name, [sys.executable, '-c', code], cwd,
                                         environment, deadline, log)
                    return self.passing_stage(name, command, cwd, environment, timeout, log)

                code, output, report = self.run_driver(operation)
                self.assertEqual(code, expected)
                self.assertEqual(report['status'], 'failed')
                self.assertEqual(report['stages']['gate']['status'], 'failed')
                self.assertEqual(report['stages']['sdk_build']['status'], 'unverified')
                self.assertEqual(report['stages']['acp']['status'], 'unverified')
                self.assertTrue((output / f'packages/omega-{VERSION}-source.tar.gz').is_file())

    def test_invalid_input_missing_tools_and_existing_output_cannot_pass(self):
        self.report['status'] = 'failed'
        write_json(self.root / 'report.json', self.report)
        code, output, report = self.run_driver(self.passing_stage)
        self.assertEqual(code, 1)
        self.assertEqual(report['stages']['input']['status'], 'failed')
        self.assertEqual(report['stages']['packages']['status'], 'unverified')
        with patch.object(sys, 'argv', ['dist_check.py', '--rc', str(self.root),
                                       '--output', str(output)]):
            self.assertEqual(dist_check.main(), 1)
        self.assertEqual(json.loads((output / 'report.json').read_text()), report)
        missing = self.directory / 'missing-tools'
        with patch.object(sys, 'argv', ['dist_check.py', '--rc', str(self.root),
                                       '--output', str(missing)]), \
                patch('dist_check.shutil.which', return_value=None), \
                patch('dist_check.signal.signal'):
            self.assertEqual(dist_check.main(), 1)
        missing_report = json.loads((missing / 'report.json').read_text())
        self.assertEqual(missing_report['stages']['preflight']['status'], 'failed')
        self.assertEqual(missing_report['stages']['packages']['status'], 'unverified')


if __name__ == '__main__':
    unittest.main()
