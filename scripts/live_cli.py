import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys

from live_support import PROTOCOLS, provider_endpoint
from rc_support import save_report


def calls_in(events):
    return [call for event in events for call in event.get('Assistant', {}).get('calls', [])]


def verify_waiting(events, ticket, tool):
    calls = calls_in(events)
    if (len(calls) != 1 or calls[0].get('name') != tool or calls[0].get('args') != {}
            or not isinstance(calls[0].get('id'), str) or not calls[0]['id'].strip()
            or ticket.get('call') != calls[0] or ticket.get('principal') != 'local'
            or not isinstance(ticket.get('key'), str) or not ticket['key']
            or any('ToolResult' in event or 'Ended' in event for event in events)):
        raise ValueError('Expected one matching approval ticket before any tool execution')
    return ticket['key']


def verify_completed(events, tool, receipt, allow):
    calls = calls_in(events)
    results = [event['ToolResult'] for event in events if 'ToolResult' in event]
    if (len(calls) != 1 or calls[0].get('name') != tool or calls[0].get('args') != {}
            or len(results) != 1 or results[0].get('id') != calls[0].get('id')
            or not events or not isinstance(events[-1].get('Ended', {}).get('Completed'), str)):
        raise ValueError('CLI did not complete with exactly one matching tool call/result')
    output = results[0].get('output', {})
    if allow:
        if ('Ok' not in output or 'Err' in output or receipt not in json.dumps(output['Ok'])
                or receipt not in events[-1]['Ended']['Completed']):
            raise ValueError('CLI completion lacks a successful tool result and its tracking code')
    elif output != {'Err': 'rejected'}:
        raise ValueError('Rejected CLI action must produce an error tool result')


def accept_cli(binary, source, endpoint, model, protocol, work, timeout):
    endpoint = provider_endpoint(endpoint)
    if protocol not in PROTOCOLS:
        raise ValueError('Unsupported live protocol')
    environment = os.environ.copy()
    if endpoint.startswith('http://'):
        environment.pop('OMEGA_API_KEY', None)
    api_key = environment.get('OMEGA_API_KEY')

    def redact(value):
        return value.replace(api_key, '[redacted]') if api_key else value

    work = Path(work)
    work.mkdir(parents=True, exist_ok=False)
    results = {}
    for scenario in ['lookup', 'allow', 'deny']:
        directory = work / scenario
        directory.mkdir()
        receipt = 'OMEGA-' + secrets.token_hex(12)
        mode = 'lookup' if scenario == 'lookup' else 'write'
        tool = 'remote__lookup' if scenario == 'lookup' else 'remote__write_note'
        prompt = (f'Use {tool} once with empty arguments now. After receiving a successful result, '
                  'include its tracking code in the final answer. Never guess the code. '
                  'If the tool is denied, do not retry or call any tool again; explain the denial.')
        command = [str(binary), '--no-config', '--no-workspace', '--json',
                   '--endpoint', endpoint, '--model', model, '--protocol', protocol,
                   '--session-dir', str(directory / 'sessions'), '--id', 'live-1', '--mcp', sys.executable,
                   '--arg', str(source / 'scripts/live_mcp.py'), '--arg', str(directory),
                   '--arg', mode, '--arg', receipt]
        command.append(prompt)

        def invoke(label, extra=()):
            try:
                result = subprocess.run(command + list(extra), cwd=directory, env=environment, capture_output=True,
                                        text=True, timeout=timeout)
            except subprocess.TimeoutExpired as error:
                for suffix, contents in [('stdout', error.stdout), ('stderr', error.stderr)]:
                    if isinstance(contents, bytes):
                        contents = contents.decode(errors='replace')
                    (directory / f'{label}.{suffix}').write_text(redact(contents or ''))
                save_report(work / 'timeout.json', {'timed_out': True, 'exit_code': 124,
                                                   'scenario': scenario, 'command': label})
                raise SystemExit(124) from error
            (directory / f'{label}.stdout').write_text(redact(result.stdout))
            (directory / f'{label}.stderr').write_text(redact(result.stderr))
            events = [json.loads(line) for line in result.stdout.splitlines()]
            return result, events

        waiting, pending_events = invoke('pending')
        if waiting.returncode != 20:
            raise ValueError(f'{scenario}: CLI must request approval, got exit {waiting.returncode}')
        ticket_key = verify_waiting(pending_events, json.loads(waiting.stderr), tool)
        if any((directory / name).exists() for name in ['note.txt', 'calls.txt']):
            raise ValueError('Tool side effect occurred before approval')
        allow = scenario != 'deny'
        completed, events = invoke('decision', ['--approve' if allow else '--reject', ticket_key])
        if completed.returncode != 0:
            raise ValueError(f'{scenario}: CLI decision did not complete, got exit {completed.returncode}')
        if events[:len(pending_events)] != pending_events:
            raise ValueError('CLI decision changed the pending approval history')
        verify_completed(events, tool, receipt, allow)
        expected_calls = 'lookup\n' if mode == 'lookup' else 'write_note\n'
        if allow:
            if (directory / 'calls.txt').read_text() != expected_calls:
                raise ValueError('Unexpected CLI tool execution count')
        elif (directory / 'calls.txt').exists():
            raise ValueError('Rejected CLI action executed a tool')
        note = directory / 'note.txt'
        if scenario == 'allow':
            if note.read_text() != receipt + '\n':
                raise ValueError('Approved note content differs from the tool receipt')
        elif note.exists():
            raise ValueError('Read-only or rejected CLI action created a note')
        replay, replay_events = invoke('replay')
        if replay.returncode != 0 or replay.stdout != completed.stdout:
            raise ValueError('Completed CLI replay changed its event history')
        verify_completed(replay_events, tool, receipt, allow)
        if allow and (directory / 'calls.txt').read_text() != expected_calls:
            raise ValueError('CLI replay changed the tool call log')
        if not allow and (directory / 'calls.txt').exists():
            raise ValueError('CLI replay executed a rejected tool')
        if (scenario == 'allow' and note.read_text() != receipt + '\n') or (scenario != 'allow' and note.exists()):
            raise ValueError('CLI replay changed file side effects')
        results[scenario] = {'status': 'passed', 'tool_calls': int(allow), 'replay_events_unchanged': True}
    return results


def main():
    parser = argparse.ArgumentParser(description='Bounded live CLI acceptance; only synthetic temporary data.')
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--source', type=Path, required=True)
    parser.add_argument('--endpoint', required=True)
    parser.add_argument('--model', required=True)
    parser.add_argument('--protocol', choices=PROTOCOLS, required=True)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--timeout', type=int, default=90)
    options = parser.parse_args()
    print(json.dumps(accept_cli(options.binary, options.source, options.endpoint, options.model,
                                options.protocol, options.work, options.timeout)))


if __name__ == '__main__':
    main()
