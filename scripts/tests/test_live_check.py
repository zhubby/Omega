from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from dist_check import STAGES as DIST_STAGES
from dist_support import create_packages, load_policy, validate_rc
from rc_support import fingerprint
from test_dist_check import POLICY, fixture, write_json
from test_rc_check import CARGO_OVERRIDES
from live_support import acp_template, live_environment, local_endpoint, provider_endpoint, unpack_distribution, validate_acp_evidence
from live_cli import verify_completed, verify_waiting
import live_cli
import live_check


class EndpointTests(unittest.TestCase):
    def test_only_explicit_plain_http_loopback_is_accepted(self):
        for address in ['http://127.0.0.1:18991', 'http://localhost:18991/v1', 'http://[::1]:18991/']:
            self.assertTrue(local_endpoint(address).startswith('http://'))
        for address in ['https://provider.example', 'http://provider.example',
                        'http://127.0.0.1.evil:1', 'http://user:secret@localhost:1',
                        'http://localhost:1?key=secret', 'http://localhost:1/#secret',
                        'http://localhost:bad', 'http://localhost:1/private',
                        'http://localhost:0', 'http://localhost:1\n', 'http://localhost:1?']:
            with self.subTest(address=address), self.assertRaises(ValueError):
                local_endpoint(address)

    def test_proxy_tokens_and_compiler_overrides_do_not_leak_into_children(self):
        overrides = {'OMEGA_API_KEY': 'secret', 'https_proxy': 'private',
                     'ALL_PROXY': 'private', **CARGO_OVERRIDES}
        with patch.dict(os.environ, overrides, clear=True):
            environment = live_environment(Path('/tmp/fresh-target'))
        self.assertFalse(overrides.keys() & environment.keys())
        self.assertEqual(environment['CARGO_NET_OFFLINE'], 'true')
        self.assertEqual(environment['CARGO_TARGET_DIR'], '/tmp/fresh-target')
        self.assertIn('127.0.0.1', environment['NO_PROXY'])

    def test_https_provider_endpoints_allow_paths_but_never_inline_credentials(self):
        self.assertEqual(
            provider_endpoint('https://dashscope.aliyuncs.com/compatible-mode/v1'),
            'https://dashscope.aliyuncs.com/compatible-mode/v1')
        self.assertEqual(
            provider_endpoint('http://127.0.0.1:18991/v1/'),
            'http://127.0.0.1:18991')
        for address in ['https://user:secret@example.test/v1', 'https://example.test/v1?key=secret',
                        'https://example.test/v1#secret', 'https://example.test:0/v1',
                        'ftp://example.test/v1']:
            with self.subTest(address=address), self.assertRaises(ValueError):
                provider_endpoint(address)

    def test_api_key_is_opt_in_and_only_preserved_for_live_provider_stages(self):
        with patch.dict(os.environ, {'OMEGA_API_KEY': 'secret'}, clear=True):
            self.assertNotIn('OMEGA_API_KEY', live_environment(Path('/tmp/fresh-target')))
            self.assertEqual(live_environment(Path('/tmp/fresh-target'), include_api_key=True)['OMEGA_API_KEY'], 'secret')


class DistributionTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        rc = self.root / 'rc'
        original = fixture(rc)
        policy = load_policy(POLICY)
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        packages = create_packages(validate_rc(rc, policy), self.dist / 'packages')
        self.report = {
            'format': 'omega-dist-report-v1', 'status': 'passed', 'publication_ready': False,
            'source_identity': original['source_identity'], 'source_files': original['source_files'],
            'environment': original['environment'], 'policy': policy, 'packages': packages,
            'stages': {name: {'status': 'passed', 'exit_code': 0} for name in DIST_STAGES},
        }
        write_json(self.dist / 'report.json', self.report)

    def test_roundtrip_uses_only_packages_and_binds_source_and_binary(self):
        result = unpack_distribution(self.dist, self.root / 'unpacked')
        self.assertEqual(result['source_identity'], self.report['source_identity'])
        self.assertEqual((result['binaries'] / 'omega').read_text(), '#!/bin/sh\nexit 0\n')
        self.assertEqual(result['acp_sha256'], fingerprint(result['binaries'] / 'omega-acp')['sha256'])
        self.assertEqual((result['source'] / 'README.md').read_text(), 'original SDK documentation\n')

    def test_failed_missing_or_contradictory_distribution_cannot_be_used(self):
        for index, changes in enumerate([{'status': 'failed'}, {'publication_ready': True}, {'stages': {}},
                        {'stages': self.report['stages'] | {'gate': {'status': 'passed', 'exit_code': 9}}},
                        {'stages': self.report['stages'] | {'cli': {'status': 'passed', 'exit_code': 0, 'timed_out': True}}},
                        {'source_identity': '0' * 64}, {'source_files': 0}]):
            with self.subTest(changes=changes):
                write_json(self.dist / 'report.json', self.report | changes)
                with self.assertRaises(ValueError):
                    unpack_distribution(self.dist, self.root / f'rejected-{index}')
        write_json(self.dist / 'report.json', self.report)

    def test_package_tamper_and_foreign_package_path_are_rejected(self):
        package = self.report['packages']['binaries']
        original = Path(package['path']).read_bytes()
        Path(package['path']).write_bytes(original + b'changed')
        with self.assertRaises(ValueError):
            unpack_distribution(self.dist, self.root / 'tampered')
        Path(package['path']).write_bytes(original)
        foreign = self.root / 'foreign.tar.gz'
        foreign.write_bytes(original)
        package['path'] = str(foreign)
        write_json(self.dist / 'report.json', self.report)
        with self.assertRaises(ValueError):
            unpack_distribution(self.dist, self.root / 'foreign')

    def test_without_opt_in_no_build_or_live_process_runs_and_report_remains_blocked(self):
        output = self.root / 'dry-run'
        with patch('live_check.run_stage') as execute:
            code = live_check.main(['--dist', str(self.dist), '--output', str(output)])
        self.assertEqual(code, 2)
        execute.assert_not_called()
        report = json.loads((output / 'report.json').read_text())
        self.assertEqual(report['technical_status'], 'blocked')
        self.assertFalse(report['publication_ready'])
        self.assertEqual(report['stages']['acp_external']['status'], 'blocked')
        self.assertEqual(report['stages']['sdk_chat_first']['status'], 'unverified')
        config = json.loads((output / 'acp-config.json').read_text())
        self.assertEqual(Path(config['command']).name, 'omega-acp')
        self.assertTrue(Path(config['command']).is_relative_to(output))
        with patch('live_check.run_stage') as execute:
            self.assertEqual(live_check.main(['--dist', str(self.dist), '--output', str(output)]), 1)
        execute.assert_not_called()

    def test_live_failure_preserves_exit_and_leaves_later_stages_unverified(self):
        output = self.root / 'failed-run'
        versions = {'cargo_version': 'cargo 1.98.1 (test)', 'rustc_version': 'rustc 1.98.1 (test)',
                    'python_version': 'Python 3.15.2'}

        def execute(name, command, cwd, environment, timeout, log):
            if name in versions:
                Path(log).write_text(versions[name])
                return {'status': 'passed', 'exit_code': 0, 'timed_out': False}
            return {'status': 'failed', 'exit_code': 124, 'timed_out': True}

        with patch('live_check.run_stage', side_effect=execute), \
                patch('live_check.platform.system', return_value='Darwin'), \
                patch('live_check.platform.machine', return_value='arm64'):
            code = live_check.main(['--dist', str(self.dist), '--output', str(output),
                                    '--enable-live', '--model', 'test-model', '--provider-label', 'test-only'])
        self.assertEqual(code, 124)
        report = json.loads((output / 'report.json').read_text())
        self.assertEqual(report['technical_status'], 'failed')
        self.assertTrue(report['stages']['gate']['timed_out'])
        self.assertEqual(report['stages']['sdk_build']['status'], 'unverified')
        self.assertFalse(report['publication_ready'])

    def test_summary_never_counts_unverified_or_manual_blocked_as_passed(self):
        stages = {name: {'status': 'passed'} for name in live_check.STAGES}
        self.assertEqual(live_check.technical_status(stages), 'passed')
        for status in ['blocked', 'unverified', 'failed']:
            selected = stages | {'acp_external': {'status': status}}
            self.assertEqual(live_check.technical_status(selected), 'failed' if status == 'failed' else 'blocked')


class ManualEvidenceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.binding = {'source_identity': 'a' * 64, 'acp_sha256': 'b' * 64}

    def evidence(self):
        evidence = acp_template(self.binding)
        evidence.update(status='passed', observer='local operator',
                        observed_at=datetime.now(timezone.utc).isoformat(),
                        client={'name': 'operator-selected-editor', 'version': '1.2.3'},
                        external_client=True)
        for name in evidence['scenarios']:
            log = self.root / f'{name}.txt'
            log.write_text('Observed interaction with the selected external client.\n')
            evidence['scenarios'][name] = {'status': 'passed', 'evidence': log.name, **fingerprint(log)}
        return evidence

    def test_absent_or_unfilled_template_is_blocked_not_passed(self):
        self.assertEqual(validate_acp_evidence(None, self.binding)['status'], 'blocked')
        path = self.root / 'evidence.json'
        write_json(path, acp_template(self.binding))
        self.assertEqual(validate_acp_evidence(path, self.binding)['status'], 'blocked')

    def test_manual_attestation_is_labelled_manual_and_checks_all_evidence_hashes(self):
        path = self.root / 'evidence.json'
        evidence = self.evidence()
        write_json(path, evidence)
        result = validate_acp_evidence(path, self.binding)
        self.assertEqual(result['status'], 'passed')
        self.assertEqual(result['verification'], 'operator-attestation')
        self.assertEqual(result['client']['version'], '1.2.3')
        (self.root / 'initialize.txt').write_text('changed')
        with self.assertRaises(ValueError):
            validate_acp_evidence(path, self.binding)

    def test_wrong_binding_missing_client_scenario_or_evidence_cannot_pass(self):
        path = self.root / 'evidence.json'
        evidence = self.evidence()
        for changes in [{'source_identity': 'c' * 64}, {'acp_sha256': 'd' * 64},
                        {'client': {'name': 'client', 'version': ''}}, {'external_client': False},
                        {'observer': ''}, {'observed_at': 'yesterday'}, {'scenarios': {}}]:
            with self.subTest(changes=changes):
                write_json(path, evidence | changes)
                with self.assertRaises(ValueError):
                    validate_acp_evidence(path, self.binding)
        evidence['scenarios']['initialize']['evidence'] = '../escape'
        write_json(path, evidence)
        with self.assertRaises(ValueError):
            validate_acp_evidence(path, self.binding)


class McpToolTests(unittest.TestCase):
    def invoke(self, root, mode, calls):
        requests = [{'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {}},
                    {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/list'}]
        requests += [{'jsonrpc': '2.0', 'id': index + 3, 'method': 'tools/call',
                      'params': {'name': name, 'arguments': arguments}}
                     for index, (name, arguments) in enumerate(calls)]
        result = subprocess.run([sys.executable, '-B', str(Path(__file__).resolve().parents[1] / 'live_mcp.py'),
                                 str(root), mode, 'synthetic-receipt'],
                                input=''.join(json.dumps(item) + '\n' for item in requests),
                                text=True, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        return [json.loads(line) for line in result.stdout.splitlines()]

    def test_read_tool_returns_receipt_without_creating_note(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            replies = self.invoke(root, 'lookup', [('lookup', {})])
            self.assertIn('synthetic-receipt', replies[-1]['result']['content'][0]['text'])
            self.assertEqual((root / 'calls.txt').read_text(), 'lookup\n')
            self.assertFalse((root / 'note.txt').exists())

    def test_write_tool_is_fixed_path_create_new_and_rejects_duplicate_calls(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            replies = self.invoke(root, 'write', [('write_note', {}), ('write_note', {})])
            self.assertFalse(replies[-2]['result'].get('isError', False))
            self.assertTrue(replies[-1]['result']['isError'])
            self.assertEqual((root / 'note.txt').read_text(), 'synthetic-receipt\n')
            self.assertEqual((root / 'calls.txt').read_text(), 'write_note\n' * 2)
            replay = self.invoke(root, 'write', [('write_note', {})])
            self.assertTrue(replay[-1]['result']['isError'])
            self.assertEqual((root / 'calls.txt').read_text(), 'write_note\n' * 3)
            self.assertEqual((root / 'note.txt').read_text(), 'synthetic-receipt\n')

    def test_unknown_tool_arguments_and_symlink_never_write_outside(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'work'
            root.mkdir()
            outside = Path(temporary) / 'outside'
            for name, arguments in [('lookup', {}), ('write_note', {'path': '../outside'})]:
                reply = self.invoke(root, 'write', [(name, arguments)])[-1]
                self.assertTrue(reply['result']['isError'])
                self.assertFalse((root / 'note.txt').exists())
                self.assertFalse(outside.exists())
                (root / 'calls.txt').unlink()
            for filename in ['calls.txt', 'note.txt']:
                link = root / filename
                link.symlink_to(outside)
                reply = self.invoke(root, 'write', [('write_note', {})])[-1]
                self.assertTrue(reply['result']['isError'])
                self.assertFalse(outside.exists())
                link.unlink()

    def test_existing_log_cannot_append_to_another_file_via_hard_link(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'work'
            root.mkdir()
            outside = Path(temporary) / 'outside'
            outside.write_text('untouched')
            (root / 'calls.txt').hardlink_to(outside)
            reply = self.invoke(root, 'write', [('write_note', {})])[-1]
            self.assertTrue(reply['result']['isError'])
            self.assertEqual(outside.read_text(), 'untouched')
            self.assertFalse((root / 'note.txt').exists())


class CliTranscriptTests(unittest.TestCase):
    def events(self, allow=True, receipt='receipt-42'):
        return [
            {'Started': 'query'},
            {'Assistant': {'text': '', 'calls': [{'id': 'call-1', 'name': 'remote__write_note', 'args': {}}]}},
            {'ToolResult': {'id': 'call-1', 'output': {'Ok': {'tracking': receipt}} if allow else {'Err': 'rejected'}}},
            {'Assistant': {'text': receipt if allow else 'Denied', 'calls': []}},
            {'Ended': {'Completed': receipt if allow else 'Denied'}},
        ]

    def test_approval_ticket_must_match_the_observed_call(self):
        events = self.events()[:2]
        ticket = {'key': 'ticket-1', 'principal': 'local', 'call': events[1]['Assistant']['calls'][0]}
        self.assertEqual(verify_waiting(events, ticket, 'remote__write_note'), 'ticket-1')
        with self.assertRaises(ValueError):
            verify_waiting(events, ticket | {'call': ticket['call'] | {'name': 'other'}}, 'remote__write_note')
        with self.assertRaises(ValueError):
            verify_waiting(self.events(), ticket, 'remote__write_note')

    def test_completion_needs_matching_tool_result_not_just_final_text(self):
        verify_completed(self.events(), 'remote__write_note', 'receipt-42', True)
        for index in [1, 2]:
            events = self.events()
            del events[index]
            with self.assertRaises(ValueError):
                verify_completed(events, 'remote__write_note', 'receipt-42', True)
        events = self.events()
        events[2]['ToolResult']['id'] = 'unrelated'
        with self.assertRaises(ValueError):
            verify_completed(events, 'remote__write_note', 'receipt-42', True)
        with self.assertRaises(ValueError):
            verify_completed(self.events(), 'remote__write_note', 'another-token', True)

    def test_rejection_requires_error_result_and_no_successful_tool_result(self):
        verify_completed(self.events(False), 'remote__write_note', 'receipt-42', False)
        with self.assertRaises(ValueError):
            verify_completed(self.events(), 'remote__write_note', 'receipt-42', False)

    def test_unrelated_mcp_failures_cannot_be_counted_as_approval_rejection(self):
        for message in ['MCP unavailable', 'MCP tool changed', 'MCP tool failed', 'denied']:
            events = self.events(False)
            events[2]['ToolResult']['output']['Err'] = message
            with self.subTest(message=message), self.assertRaises(ValueError):
                verify_completed(events, 'remote__write_note', 'receipt-42', False)

    def test_decision_and_replay_must_preserve_pending_call_and_attempt_count(self):
        for change, error in [('id', 'pending approval history'), ('input', 'pending approval history'),
                              ('duplicate', 'tool call log')]:
            with self.subTest(change=change), tempfile.TemporaryDirectory() as temporary:
                def invoke(command, cwd, **kwargs):
                    events = self.events(receipt='OMEGA-42')
                    call = events[1]['Assistant']['calls'][0]
                    call['name'] = 'remote__lookup'
                    log = cwd / 'calls.txt'
                    if '--approve' not in command and not log.exists():
                        ticket = {'principal': 'local', 'key': 'ticket', 'call': call}
                        return subprocess.CompletedProcess(command, 20, '\n'.join(map(json.dumps, events[:2])),
                                                           json.dumps(ticket))
                    if change == 'id':
                        call['id'] = events[2]['ToolResult']['id'] = 'replacement'
                    elif change == 'input':
                        events[0]['Started'] = 'different query'
                    with log.open('a') as stream:
                        stream.write('lookup\n')
                    return subprocess.CompletedProcess(command, 0, '\n'.join(map(json.dumps, events)), '')

                with patch('live_cli.subprocess.run', side_effect=invoke), \
                        patch('live_cli.secrets.token_hex', return_value='42'), \
                        self.assertRaisesRegex(ValueError, error):
                    live_cli.accept_cli(Path('/test-cli'), Path('/source'), 'http://localhost:1',
                                        'test-model', 'chat', Path(temporary) / 'work', 1)

    def test_inner_cli_timeout_preserves_partial_output_and_124_classification(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            expired = subprocess.TimeoutExpired(['test-cli'], 0.01, output=b'partial stdout', stderr=b'partial stderr')
            with patch('live_cli.subprocess.run', side_effect=expired), self.assertRaises(SystemExit) as failure:
                live_cli.accept_cli(Path('/test-cli'), Path('/source'), 'http://localhost:1', 'test-model',
                                    'chat', root / 'work', 0.01)
            self.assertEqual(failure.exception.code, 124)
            self.assertEqual((root / 'work/lookup/pending.stdout').read_text(), 'partial stdout')
            self.assertEqual((root / 'work/lookup/pending.stderr').read_text(), 'partial stderr')
            report = json.loads((root / 'work/timeout.json').read_text())
            self.assertTrue(report['timed_out'])
            self.assertEqual(report['exit_code'], 124)
            result = live_check.annotate_cli_timeout({'status': 'failed', 'exit_code': 124, 'timed_out': False},
                                                     root / 'work/timeout.json')
            self.assertTrue(result['timed_out'])
            self.assertEqual(result['timeout_scope'], 'inner-cli')


if __name__ == '__main__':
    unittest.main()
