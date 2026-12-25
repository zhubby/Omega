import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / 'extension_packages.py'


class ExtensionPackages(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name).resolve()
        self.prefix = self.folder / 'packages'
        self.source = self.folder / 'source'
        self.source.mkdir()
        (self.source / 'bin').mkdir()
        self.program = self.source / 'bin' / 'review'
        self.program.write_text('#!/bin/sh\ntouch should-not-execute\n')
        self.program.chmod(0o755)
        self.manifest = {
            'version': '1.0.0', 'permissions': ['read'],
            'extension': {'program': 'bin/review', 'namespace': 'review', 'tools': [],
                          'protocol': 2, 'commands': [{'name': 'diff', 'shortcut': 'alt+r',
                                                      'template': 'Examine {{input}}'}]},
        }
        self.write_manifest()

    def write_manifest(self):
        (self.source / 'omega-extension.json').write_text(json.dumps(self.manifest))

    def run_cli(self, *args, success=True):
        result = subprocess.run([sys.executable, '-B', str(SCRIPT), '--prefix', self.prefix, *args],
                                cwd=self.folder, text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode == 0, success, result)
        self.assertFalse((self.folder / 'should-not-execute').exists())
        if not success:
            self.assertNotIn('Traceback', result.stderr)
            return
        return json.loads(result.stdout)

    def inspect(self, *extra):
        return self.run_cli('inspect', self.source, *extra)['sha256']

    def install(self):
        digest = self.inspect()
        self.run_cli('install', self.source, '--sha256', digest)
        return digest

    def config(self):
        return json.loads((self.prefix / 'current/extensions.json').read_text())['extensions']

    def test_inspect_requires_explicit_pin_and_never_launches_a_process(self):
        digest = self.inspect()
        self.assertFalse(self.prefix.exists())
        self.run_cli('install', self.source, success=False)
        self.manifest['permissions'].append('network')
        self.write_manifest()
        self.run_cli('install', self.source, '--sha256', digest, success=False)
        self.assertFalse((self.prefix / 'current').exists())

    def test_upgrade_disable_rollback_remove_and_offline_restore(self):
        first = self.install()
        plugin = self.config()[0]
        self.assertEqual(plugin['namespace'], 'review')
        self.assertTrue(Path(plugin['program']).is_absolute())
        self.assertEqual(Path(plugin['program']).read_bytes(), self.program.read_bytes())
        lock = self.folder / 'locked.json'
        shutil.copyfile(self.prefix / 'current/lock.json', lock)
        self.manifest['version'] = '1.1.0'
        self.write_manifest()
        second = self.inspect()
        self.run_cli('upgrade', 'review', self.source, '--sha256', first, success=False)
        self.assertEqual(self.config()[0], plugin)
        self.run_cli('upgrade', 'review', self.source, '--sha256', second)
        self.assertNotEqual(self.config()[0]['program'], plugin['program'])
        self.run_cli('disable', 'review')
        self.assertEqual(self.config(), [])
        self.run_cli('enable', 'review')
        self.assertEqual(self.run_cli('list')['review']['version'], '1.1.0')
        self.run_cli('rollback', 'review')
        self.assertEqual(self.config()[0], plugin)
        self.run_cli('remove', 'review')
        self.assertEqual(self.run_cli('list'), {})
        shutil.rmtree(self.source)
        pin = hashlib.sha256(lock.read_bytes()).hexdigest()
        self.run_cli('restore', lock, '--sha256', '0' * 64, success=False)
        self.run_cli('restore', lock, '--sha256', pin)
        self.assertEqual(self.config()[0], plugin)
        self.run_cli('verify')

    def test_corrupted_cache_blocks_enable_and_keeps_old_selection(self):
        self.install()
        binary = Path(self.config()[0]['program'])
        self.run_cli('disable', 'review')
        binary.chmod(0o755)
        binary.write_text('changed')
        self.run_cli('enable', 'review', success=False)
        self.run_cli('verify', success=False)
        self.assertEqual(self.config(), [])
        self.run_cli('remove', 'review')
        self.assertEqual(self.run_cli('list'), {})

    def test_relocated_cache_reproduces_a_locked_package_without_the_source(self):
        self.install()
        old = self.prefix
        lock = old / 'current/lock.json'
        self.prefix = self.folder / 'relocated'
        shutil.rmtree(self.source)
        digest = hashlib.sha256(lock.read_bytes()).hexdigest()
        self.run_cli('restore', lock, '--sha256', digest, success=False)
        self.assertFalse((self.prefix / 'current').exists())
        shutil.copytree(old / 'objects', self.prefix / 'objects', dirs_exist_ok=True)
        self.run_cli('restore', lock, '--sha256', digest)
        self.assertTrue(Path(self.config()[0]['program']).is_relative_to(self.prefix))
        self.assertEqual((self.prefix / 'current/lock.json').read_bytes(), lock.read_bytes())

    def test_strengthened_review_for_a_changed_program_or_permission_declaration(self):
        digest = self.install()
        self.program.write_text('new bytes')
        self.run_cli('upgrade', 'review', self.source, '--sha256', self.inspect(), success=False)
        self.manifest['version'] = '2.0.0'
        self.manifest['permissions'].append('network')
        self.write_manifest()
        self.run_cli('disable', 'review')
        self.run_cli('upgrade', 'review', self.source, '--sha256', digest, success=False)
        self.assertEqual(self.run_cli('list')['review']['permissions'], ['read'])
        self.run_cli('upgrade', 'review', self.source, '--sha256', self.inspect())
        self.assertEqual(self.config(), [])
        self.assertEqual(self.run_cli('list')['review']['permissions'], ['read', 'network'])
        self.run_cli('verify')

    def test_only_explicit_files_are_installed_and_paths_must_be_local(self):
        (self.source / 'ignored.tmp').write_text('ignored')
        (self.source / 'data').write_text('required')
        self.manifest['files'] = ['data']
        self.write_manifest()
        self.install()
        obj = Path(self.config()[0]['program']).parents[1]
        self.assertFalse((obj / 'ignored.tmp').exists())
        self.assertEqual((obj / 'data').read_text(), 'required')
        for path in ('../outside', '/usr/bin/make', './bin/review', 'bin/../data', 'bin/review'):
            self.manifest['files'] = [path]
            self.write_manifest()
            self.run_cli('inspect', self.source, success=False)
        self.manifest['files'] = []
        self.write_manifest()
        self.program.unlink()
        self.program.symlink_to('/usr/bin/true')
        self.run_cli('inspect', self.source, success=False)

    @unittest.skipUnless(shutil.which('git'), 'git required')
    def test_git_pin_ignores_uncommitted_edits_and_rejects_floating_refs(self):
        def git(*args):
            return subprocess.check_output(['git', '-C', self.source, '-c', 'user.name=Test',
                                            '-c', 'user.email=test@example.invalid', *args],
                                           text=True).strip()
        git('init', '-q')
        git('add', '.')
        git('commit', '--no-gpg-sign', '-qm', 'test fixture')
        commit = git('rev-parse', 'HEAD')
        digest = self.inspect()
        self.program.write_text('uncommitted')
        self.assertEqual(self.inspect('--commit', commit), digest)
        self.run_cli('inspect', self.source, '--commit', 'HEAD', success=False)
        self.run_cli('install', self.source, '--commit', commit, '--sha256', digest)
        self.assertEqual(self.run_cli('list')['review']['commit'], commit)
        self.assertNotEqual(Path(self.config()[0]['program']).read_bytes(), self.program.read_bytes())

    def test_invalid_manifest_and_cross_package_shortcuts_leave_old_profile_active(self):
        self.install()
        old = self.config()
        self.manifest['extension']['namespace'] = 'another'
        self.write_manifest()
        self.run_cli('install', self.source, '--sha256', self.inspect(), success=False)
        self.assertEqual(self.config(), old)
        self.manifest['extension']['program'] = '/usr/bin/true'
        self.write_manifest()
        self.run_cli('inspect', self.source, success=False)
        self.assertEqual(self.config(), old)
