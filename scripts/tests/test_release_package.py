import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from dist_check import STAGES
from dist_support import create_packages, load_policy, validate_rc
from release_package import package, validate_changes
from test_dist_check import fixture, POLICY, write_json


class ReleasePackageTests(unittest.TestCase):
    def test_changed_build_inputs_and_missing_files_require_rebuild(self):
        for path in ['Cargo.lock', 'apps/cli/src/main.rs', 'crates/omega-mcp/README.md',
                     'scripts/install.py', 'LICENSE', '.cargo/config.toml']:
            with self.subTest(path=path), self.assertRaises(ValueError):
                validate_changes([{'path': path}], [{'path': path, 'sha256': 'different'}])
        with self.assertRaises(ValueError):
            validate_changes([{'path': 'README.md'}], [])

    def test_release_reuses_rc_programs_and_includes_notices(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            rc = root / 'rc'
            original = fixture(rc)
            policy = load_policy(POLICY)
            dist = root / 'dist'
            packages = create_packages(validate_rc(rc, policy), dist / 'packages')
            write_json(dist / 'report.json', {
                'format': 'omega-dist-report-v1', 'status': 'passed', 'publication_ready': False,
                'source_identity': original['source_identity'], 'source_files': original['source_files'],
                'environment': original['environment'], 'policy': policy, 'packages': packages,
                'stages': {name: {'status': 'passed', 'exit_code': 0} for name in STAGES},
            })
            import shutil
            source = root / 'checkout'
            shutil.copytree(rc / 'source', source)
            (source / 'README.md').write_text('Release guide')
            (source / 'THIRD-PARTY-NOTICES.txt').write_text('Notices')
            (source / 'scripts/release-policy.json').write_bytes(POLICY.read_bytes())
            with (source / 'scripts/rc-source-files.txt').open('a') as stream:
                stream.write('THIRD-PARTY-NOTICES.txt\nscripts/release-policy.json\n')
            result = package(rc, dist, root / 'release', source)
            binary = root / 'release/unpacked/binaries'
            self.assertEqual((binary / 'THIRD-PARTY-NOTICES.txt').read_text(), 'Notices')
            self.assertEqual((binary / 'LICENSE').read_bytes(), (source / 'LICENSE').read_bytes())
            self.assertEqual(json.loads((binary / 'BUILD-INFO.json').read_text())['license'], 'Apache-2.0')
            self.assertNotIn('rehearsal', (binary / 'GUIDE.md').read_text())
            self.assertNotEqual(result['source_identity'], result['accepted_source_identity'])
            self.assertEqual(set(result['programs']), {'omega'})
            self.assertEqual([file.name for file in (binary / 'bin').iterdir()], ['omega'])
            self.assertEqual((binary / 'bin/omega').read_bytes(), (rc / 'artifacts/omega').read_bytes())
            (source / 'Cargo.lock').write_text('changed')
            with self.assertRaisesRegex(ValueError, 'Rebuild'):
                package(rc, dist, root / 'changed', source)
