import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from rc_support import collect_artifacts, export_source, run_stage, save_report
import rc_check


CARGO_OVERRIDES = {
    'RUSTC_WRAPPER': '/wrong/wrapper',
    'RUSTC_WORKSPACE_WRAPPER': '/wrong/workspace-wrapper',
    'CARGO_BUILD_RUSTC_WRAPPER': '/wrong/build-wrapper',
    'CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER': '/wrong/build-workspace-wrapper',
    'CARGO_BUILD_TARGET': 'wrong-target',
    'CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER': '/wrong/linux-runner',
    'CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER': '/wrong/darwin-runner',
}


class ExportTests(unittest.TestCase):
    def test_manifest_covers_project_sources_and_fixtures(self):
        root = Path(__file__).resolve().parents[2]
        listed = set((root / 'scripts/rc-source-files.txt').read_text().splitlines())
        suffixes = {'.rs', '.toml', '.lock', '.md', '.py', '.sh', '.json', '.txt', '.css', '.png'}
        required = {'Cargo.toml', 'Cargo.lock', 'README.md', 'CHANGELOG.md', '.gitignore', 'book.toml', '.cargo/config.toml',
                    'assets/omega-256.png'}
        for directory in ['apps', 'crates', 'examples', 'scripts', 'docs']:
            for path in (root / directory).rglob('*'):
                relative = path.relative_to(root)
                if any(part in {'target', '__pycache__', '.git'} for part in relative.parts):
                    continue
                if path.is_file() and path.suffix in suffixes:
                    required.add(relative.as_posix())
        self.assertFalse(required - listed, f'Unlisted source files: {sorted(required - listed)}')

    def test_exports_only_manifest_files_including_untracked_sources(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder) / 'repo'
            root.mkdir()
            (root / 'Cargo.toml').write_text('[workspace]\n')
            (root / 'private.env').write_text('secret')
            manifest = root / 'files.txt'
            manifest.write_text('Cargo.toml\n')
            destination = Path(folder) / 'source'
            entries = export_source(root, manifest, destination)
            self.assertEqual(list(destination.iterdir()), [destination / 'Cargo.toml'])
            self.assertEqual(entries, [{
                'path': 'Cargo.toml', 'bytes': 12,
                'sha256': hashlib.sha256(b'[workspace]\n').hexdigest(),
            }])

    def test_rejects_escape_sensitive_paths_duplicates_and_missing_files(self):
        for name in ['../outside.rs', '/tmp/outside.rs', 'target/file.rs',
                     '.env', 'apps/cli/secret.env', 'runs.db', 'Cargo.toml\nCargo.toml',
                     'missing.rs']:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as folder:
                root = Path(folder)
                (root / 'Cargo.toml').write_text('[workspace]\n')
                manifest = root / 'files.txt'
                manifest.write_text(name + '\n')
                with self.assertRaises((ValueError, FileNotFoundError)):
                    export_source(root, manifest, root / 'output')
                self.assertFalse((root / 'output').exists())

    def test_rejects_symlink_file_and_symlink_parent(self):
        for linked_parent in [False, True]:
            with self.subTest(parent=linked_parent), tempfile.TemporaryDirectory() as folder:
                root = Path(folder) / 'repo'
                root.mkdir()
                outside = Path(folder) / 'outside'
                outside.mkdir()
                (outside / 'file.rs').write_text('sensitive')
                if linked_parent:
                    (root / 'crates').symlink_to(outside, target_is_directory=True)
                    name = 'crates/file.rs'
                else:
                    (root / 'file.rs').symlink_to(outside / 'file.rs')
                    name = 'file.rs'
                manifest = root / 'files.txt'
                manifest.write_text(name + '\n')
                with self.assertRaises(ValueError):
                    export_source(root, manifest, root / 'output')
                self.assertFalse((root / 'output').exists())


class StageTests(unittest.TestCase):
    def stage(self, code, timeout=5):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        result = run_stage('probe', [sys.executable, '-c', code], root,
                           dict(os.environ), timeout, root / 'probe.log')
        return result, root

    def test_success_records_command_exit_status_and_log(self):
        result, root = self.stage('print("checked")')
        self.assertEqual(result['status'], 'passed')
        self.assertEqual(result['exit_code'], 0)
        self.assertEqual(result['cwd'], str(root))
        self.assertIn('checked', (root / 'probe.log').read_text())

    def test_failure_preserves_exit_code(self):
        result, _ = self.stage('raise SystemExit(73)')
        self.assertEqual(result['status'], 'failed')
        self.assertEqual(result['exit_code'], 73)

    def test_timeout_is_failure_and_cleans_process_group(self):
        with patch('rc_support.os.killpg', wraps=os.killpg) as kill:
            result, _ = self.stage('import time; time.sleep(10)', timeout=0.1)
        self.assertEqual(result['status'], 'failed')
        self.assertEqual(result['exit_code'], 124)
        self.assertTrue(result['timed_out'])
        self.assertTrue(kill.called)

    def test_spawn_failure_is_reported(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            result = run_stage('missing', ['/no/such/rc-command'], root,
                               dict(os.environ), 1, root / 'missing.log')
            self.assertEqual(result['status'], 'failed')
            self.assertEqual(result['exit_code'], 127)

    def test_success_also_cleans_background_descendants(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            marker = root / 'leaked-child'
            child = f'import time; from pathlib import Path; time.sleep(0.5); Path({str(marker)!r}).write_text("leaked")'
            parent = f'import subprocess, sys; subprocess.Popen([sys.executable, "-c", {child!r}])'
            result = run_stage('descendant', [sys.executable, '-c', parent], root,
                               dict(os.environ), 5, root / 'descendant.log')
            self.assertEqual(result['status'], 'passed')
            time.sleep(0.7)
            self.assertFalse(marker.exists())

    def test_report_is_complete_json_after_each_save(self):
        with tempfile.TemporaryDirectory() as folder:
            report = Path(folder) / 'report.json'
            save_report(report, {'status': 'unverified'})
            save_report(report, {'status': 'passed'})
            self.assertEqual(json.loads(report.read_text()), {'status': 'passed'})


class ArtifactTests(unittest.TestCase):
    def test_missing_or_outside_build_artifacts_cannot_pass(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            log = root / 'build.log'
            log.write_text('not an artifact\n')
            with self.assertRaises(ValueError):
                collect_artifacts(log, ['omega'], root / 'build', root / 'artifacts')
            binary = root / 'outside'
            binary.write_text('#!/bin/sh\nexit 0\n')
            binary.chmod(0o755)
            log.write_text(json.dumps({
                'reason': 'compiler-artifact', 'executable': str(binary),
                'target': {'name': 'omega', 'kind': ['bin']},
            }))
            with self.assertRaises(ValueError):
                collect_artifacts(log, ['omega'], root / 'build', root / 'artifacts')
            self.assertFalse((root / 'artifacts').exists())


class DriverTests(unittest.TestCase):
    def test_standalone_gate_removes_wrappers_and_target_runners(self):
        script = Path(__file__).resolve().parents[1] / 'release-check.sh'
        with tempfile.TemporaryDirectory() as folder:
            cargo = Path(folder) / 'cargo'
            cargo.write_text(
                '#!/usr/bin/env python3\n'
                'import os, sys\n'
                f'leaked = set(os.environ) & {set(CARGO_OVERRIDES)!r}\n'
                'with open(os.environ["LOG"], "a") as log:\n'
                '    print(sys.argv[1], *sorted(leaked), file=log)\n'
            )
            cargo.chmod(0o755)
            log = Path(folder) / 'commands'
            environment = dict(os.environ, **CARGO_OVERRIDES, LOG=str(log),
                               PATH=folder + os.pathsep + os.environ['PATH'])
            result = subprocess.run(['sh', str(script)], cwd=folder, env=environment,
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(log.read_text().splitlines(), ['fmt', 'clippy', 'test'])

    def test_interruption_keeps_later_stages_unverified(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / 'run'
            with patch.object(sys, 'argv', ['rc_check.py', '--output', str(output)]), \
                    patch('rc_check.run_stage', side_effect=KeyboardInterrupt), \
                    patch('rc_check.shutil.which', return_value='/mock/tool'), \
                    patch('rc_check.signal.signal'):
                self.assertEqual(rc_check.main(), 130)
            report = json.loads((output / 'report.json').read_text())
            self.assertEqual(report['status'], 'failed')
            self.assertEqual(report['stages']['cargo_version']['exit_code'], 130)
            self.assertEqual(report['stages']['gate']['status'], 'unverified')

    def test_success_checks_copied_artifacts_and_keeps_publication_unverified(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder).resolve() / 'run'
            calls = {}

            def fake_stage(name, command, cwd, environment, timeout, log):
                calls[name] = (command, cwd, environment)
                self.assertFalse(CARGO_OVERRIDES.keys() & environment.keys())
                self.assertEqual(environment['CARGO_TARGET_DIR'], str(output / 'build'))
                self.assertEqual(environment['CARGO_NET_OFFLINE'], 'true')
                contents = 'fixture tool version\n'
                if name in ['build', 'sdk_build']:
                    names = ['omega', 'omega-acp', 'omega-tui', 'omega-evals'] if name == 'build' else ['omega-rc-host']
                    entries = []
                    for binary in names:
                        artifact = output / 'build/release' / binary
                        artifact.parent.mkdir(parents=True, exist_ok=True)
                        artifact.write_text('#!/bin/sh\nexit 0\n')
                        artifact.chmod(0o755)
                        entries.append(json.dumps({
                            'reason': 'compiler-artifact', 'executable': str(artifact),
                            'target': {'name': binary, 'kind': ['bin']},
                        }))
                    contents = '\n'.join(entries)
                Path(log).write_text(contents)
                return {'status': 'passed', 'exit_code': 0, 'log': str(log)}

            with patch.object(sys, 'argv', ['rc_check.py', '--output', str(output)]), \
                    patch.dict(os.environ, CARGO_OVERRIDES), \
                    patch('rc_check.run_stage', side_effect=fake_stage), \
                    patch('rc_check.shutil.which', return_value='/mock/tool'), \
                    patch('rc_check.signal.signal'):
                self.assertEqual(rc_check.main(), 0)
            report = json.loads((output / 'report.json').read_text())
            self.assertEqual(report['status'], 'passed')
            self.assertTrue(all(stage['status'] == 'passed' for stage in report['stages'].values()))
            self.assertFalse(report['publication_ready'])
            self.assertTrue(report['unverified'])
            self.assertEqual(calls['cli'][2]['OMEGA_TEST_CLI_BIN'], str(output / 'artifacts/omega'))
            self.assertEqual(calls['acp'][2]['OMEGA_TEST_ACP_BIN'], str(output / 'artifacts/omega-acp'))
            self.assertEqual(calls['sdk_first'][0], calls['sdk_replay'][0])
            self.assertEqual(set(report['artifacts']), {'omega', 'omega-acp', 'omega-tui', 'omega-evals', 'omega-rc-host'})

    def test_existing_output_is_not_overwritten(self):
        with tempfile.TemporaryDirectory() as folder:
            marker = Path(folder) / 'report.json'
            marker.write_text('existing')
            with patch.object(sys, 'argv', ['rc_check.py', '--output', folder]):
                self.assertEqual(rc_check.main(), 1)
            self.assertEqual(marker.read_text(), 'existing')

    def test_failed_gate_stops_build_and_preserves_report(self):
        root = Path(__file__).resolve().parents[2]
        with tempfile.TemporaryDirectory() as folder:
            bin_dir = Path(folder) / 'bin'
            bin_dir.mkdir()
            cargo = bin_dir / 'cargo'
            cargo.write_text('#!/bin/sh\nif [ "$1" = "--version" ]; then echo "cargo test"; else exit 73; fi\n')
            cargo.chmod(0o755)
            rustc = bin_dir / 'rustc'
            rustc.write_text('#!/bin/sh\necho "rustc test"\n')
            rustc.chmod(0o755)
            output = Path(folder) / 'run'
            environment = dict(os.environ, PATH=str(bin_dir) + os.pathsep + os.environ['PATH'])
            result = subprocess.run(
                [sys.executable, '-B', str(root / 'scripts/rc_check.py'),
                 '--output', str(output), '--timeout', '30'],
                env=environment, capture_output=True, timeout=60,
            )
            self.assertEqual(result.returncode, 73, result.stderr.decode())
            report = json.loads((output / 'report.json').read_text())
            self.assertEqual(report['status'], 'failed')
            self.assertEqual(report['stages']['gate']['exit_code'], 73)
            self.assertEqual(report['stages']['build']['status'], 'unverified')
            self.assertTrue((output / 'source/Cargo.lock').is_file())
            self.assertFalse((output / 'source/.git').exists())
            self.assertFalse((output / 'source/target').exists())


if __name__ == '__main__':
    unittest.main()
