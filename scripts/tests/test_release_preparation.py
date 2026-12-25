import json
from pathlib import Path
import tempfile
import unittest

import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from approval_check import inspect as inspect_approval
from channel_check import inspect as inspect_channel
from license_check import dependency_audit, inspect as inspect_license
from msrv_check import inspect as inspect_msrv


class ReleasePreparationTests(unittest.TestCase):
    def test_license_precheck_keeps_cache_blocker_explicit(self):
        report = inspect_license()
        self.assertIn(report['status'], {'passed', 'blocked'})
        self.assertEqual(report['candidate'], 'Apache-2.0')
        self.assertEqual(report['license_file']['apache_text'], True)
        if report['status'] == 'blocked':
            self.assertEqual(report['dependency_audit']['status'], 'blocked')
        else:
            self.assertEqual(report['dependency_audit']['packages'], 741)

    def test_dependency_audit_binds_metadata_and_security_evidence(self):
        root = Path(__file__).resolve().parents[2]
        report = inspect_license()
        audit = dependency_audit(
            report,
            root / 'evidence/1.14.0-linux-x86_64/engineering/dependency-license-audit.json',
        )
        self.assertEqual(audit['status'], 'passed')
        self.assertIn(
            'python3 -B scripts/license_check.py --output',
            audit['commands'][0],
        )
        self.assertEqual(audit['metadata_audit']['packages'], 741)
        self.assertEqual(
            audit['metadata_audit']['scopes']['workspace']['lockfile'],
            'Cargo.lock',
        )
        self.assertEqual(audit['security_audit']['status'], 'passed')
        self.assertEqual(
            audit['security_audit']['scopes']['workspace']['vulnerability_count'],
            0,
        )
        self.assertEqual(audit['approval']['status'], 'accepted_by_maintainer')

    def test_dependency_audit_marks_missing_security_summary_blocked(self):
        root = Path(__file__).resolve().parents[2]
        report = inspect_license()
        audit = dependency_audit(report, root / 'target/v14/r3-audit/no-such-summary.json')
        self.assertEqual(audit['status'], 'blocked')
        self.assertEqual(audit['security_audit']['status'], 'unavailable')

    def test_msrv_candidate_accepts_recorded_linux_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'msrv.json'
            path.write_text(json.dumps({
                'target': 'linux-x86_64',
                'host': 'x86_64-unknown-linux-gnu',
                'tools': {'rustc': 'rustc 1.97.1', 'cargo': 'cargo 1.97.1'},
                'stages': {'workspace-test': {'status': 'passed', 'exit_code': 0}},
            }))
            report = inspect_msrv(path)
        self.assertEqual(report['status'], 'passed')
        self.assertEqual(report['candidate'], '1.97.1')
        self.assertEqual(report['target'], 'linux-x86_64')

    def test_channel_precheck_uses_maintainer_acceptance_for_personal_project(self):
        root = Path(__file__).resolve().parents[2]
        with tempfile.TemporaryDirectory() as directory:
            distribution = Path(directory)
            signing_plan = distribution / 'signing-plan.json'
            signing_plan.write_text(json.dumps({'status': 'implemented_and_tested'}))
            (distribution / 'report.json').write_text(json.dumps({
                'status': 'passed',
                'environment': {'system': 'Linux', 'machine': 'x86_64'},
                'packages': {
                    'source': {'path': 'packages/omega-1.14.0-source.tar.gz', 'bytes': 1, 'sha256': 'a'},
                    'binaries': {'path': 'packages/omega-1.14.0-linux-x86_64.tar.gz', 'bytes': 1, 'sha256': 'b'},
                },
            }))
            report = inspect_channel(root / 'scripts/release-policy.json',
                                     distribution,
                                     signing_plan)
        self.assertEqual(report['status'], 'passed')
        self.assertEqual(report['publication_status'], 'approved_pending_publication')
        self.assertEqual(report['blocking_reasons'], ['production signature and upload have not been authorized'])
        self.assertFalse(report['publication_ready'])

    def test_approval_check_preserves_pending_state_and_reports_missing_approvals(self):
        root = Path(__file__).resolve().parents[2]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'approval.json'
            path.write_text(json.dumps({
                'approval_model': 'personal_project_single_maintainer',
                'candidate_status': 'pending_approval',
                'publication_ready': False,
                'release_status': 'blocked',
                'checks': {name: {'status': 'passed'} for name in (
                    'technical_acceptance', 'clean_checkout', 'dependency_audit',
                    'msrv', 'license', 'public_channel', 'distribution',
                    'signing', 'r1', 'r2', 'r3')},
                'maintainer_approval': {},
            }))
            report = inspect_approval(path)
        self.assertEqual(report['status'], 'passed')
        self.assertTrue(report['state_valid'])
        self.assertFalse(report['approval_granted'])
        self.assertEqual(report['missing_or_pending'], [])
        self.assertEqual(report['approval_model'], 'personal_project_single_maintainer')
        self.assertEqual(report['approval_blockers'], ['maintainer_release_attestation'])
        self.assertIn('maintainer_approval', report)

    def test_personal_project_maintainer_attestation_unblocks_prepared_release(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'approval.json'
            path.write_text(json.dumps({
                'approval_model': 'personal_project_single_maintainer',
                'candidate_status': 'approved',
                'publication_ready': False,
                'release_status': 'approved_pending_publication',
                'checks': {name: {'status': 'passed'} for name in (
                    'technical_acceptance', 'clean_checkout', 'dependency_audit',
                    'msrv', 'license', 'public_channel', 'distribution',
                    'signing', 'r1', 'r2', 'r3')},
                'maintainer_approval': {
                    'approved_by': 'test-maintainer',
                    'approved_at': '2026-12-25T00:00:00Z',
                    'approval_reference': 'test-attestation',
                },
            }))
            report = inspect_approval(path)
        self.assertEqual(report['status'], 'passed')
        self.assertTrue(report['state_valid'])
        self.assertTrue(report['approval_granted'])
        self.assertEqual(report['approval_blockers'], [])
        self.assertEqual(report['candidate_status'], 'approved')
        self.assertFalse(report['publication_ready'])
        self.assertEqual(report['release_status'], 'approved_pending_publication')

    def test_released_state_requires_matching_publication_and_signing_evidence(self):
        checklist = {
            'product_version': '1.14.0',
            'approval_model': 'personal_project_single_maintainer',
            'candidate_status': 'approved', 'publication_ready': True,
            'release_status': 'released', 'blocking_reasons': [],
            'checks': {name: {'status': 'passed'} for name in (
                'technical_acceptance', 'clean_checkout', 'dependency_audit',
                'msrv', 'license', 'public_channel', 'distribution',
                'signing', 'r1', 'r2', 'r3')},
            'maintainer_approval': {'approved_by': 'maintainer', 'status': 'approved',
                                    'approved_at': '2026-12-25T00:00:00Z',
                                    'approval_reference': 'test-attestation'},
        }
        assets = {name: {'sha256': 'a' * 64, 'bytes': 123} for name in (
            'omega-1.14.0-source.tar.gz', 'omega-1.14.0-linux-x86_64.tar.gz',
            'omega-1.14.0-public.pem', 'omega-1.14.0-linux-x86_64.release.sig.json',
            'SHA256SUMS')}
        plan = {'key_id': 'sha256:' + 'b' * 64, 'assets': assets}
        record = plan | {
            'format': 'omega-publication-v1', 'tag': 'v1.14.0',
            'url': 'https://github.com/zhubby/Omega/releases/tag/v1.14.0',
            'commit': 'c' * 40, 'published_at': '2026-12-25T01:00:00Z',
            'draft': False, 'prerelease': False, 'signature_verified': True,
        }
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'approval.json'
            publication = path.with_name('publication.json')
            signing = path.with_name('release-signing-plan.json')
            path.write_text(json.dumps(checklist))
            self.assertFalse(inspect_approval(path)['state_valid'])
            publication.write_text(json.dumps(record))
            self.assertFalse(inspect_approval(path)['state_valid'])
            signing.write_text(json.dumps(plan))
            self.assertTrue(inspect_approval(path)['state_valid'])
            for change in ({'draft': True}, {'prerelease': True}, {'signature_verified': False},
                           {'tag': 'v1.13.0'}, {'url': ''}, {'published_at': 'unknown'},
                           {'commit': 'xyz'}, {'key_id': 'sha256:' + 'd' * 64},
                           {'assets': assets | {'SHA256SUMS': {'bytes': 123, 'sha256': 'e' * 64}}}):
                with self.subTest(change=change):
                    publication.write_text(json.dumps(record | change))
                    self.assertFalse(inspect_approval(path)['state_valid'])
            publication.write_text(json.dumps(record))
            for change in ({'blocking_reasons': ['pending']}, {'checks': {}},
                           {'maintainer_approval': {}}, {'publication_ready': False}):
                with self.subTest(change=change):
                    path.write_text(json.dumps(checklist | change))
                    self.assertFalse(inspect_approval(path)['state_valid'])
            path.write_text(json.dumps(checklist))
            del assets['SHA256SUMS']
            signing.write_text(json.dumps(plan))
            publication.write_text(json.dumps(record))
            self.assertFalse(inspect_approval(path)['state_valid'])

    def test_approval_check_rejects_invented_publication_ready_state(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'approval.json'
            path.write_text(json.dumps({'candidate_status': 'approved', 'publication_ready': True,
                                        'release_status': 'released', 'checks': {}}))
            report = inspect_approval(path)
            self.assertEqual(report['status'], 'failed')
            self.assertFalse(report['state_valid'])


if __name__ == '__main__':
    unittest.main()
