"""Check the archived records offline, optionally against the original local run."""
import argparse
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / 'scripts'))

from dist_check import STAGES as DIST_STAGES
from live_check import STAGES as LIVE_STAGES
from live_support import PROTOCOLS, validate_acp_evidence
from rc_check import STAGES as RC_STAGES
from rc_support import fingerprint


def check(condition, label):
    if not condition:
        raise ValueError(f'Acceptance evidence mismatch in {label}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--live', type=Path, help='Original live report.json')
    parser.add_argument('--packages', type=Path, help='Directory containing both archives')
    args = parser.parse_args()

    summary = json.loads((HERE / 'summary.json').read_text())
    binding = summary['binding']
    for name, stages in [('rc', RC_STAGES), ('dist', DIST_STAGES), ('live', LIVE_STAGES)]:
        record = summary[name]
        check(record['status'] == 'passed' and record['finished_at'], name)
        check(record['stages'] == dict.fromkeys(stages, 'passed'), name)
    check(summary['technical_status'] == 'passed' and not summary['missing_protocols'], 'protocols')
    check(summary['publication_ready'] is False and summary['release_status'] == 'blocked', 'release')
    acp = validate_acp_evidence(HERE / 'acp/evidence.json', binding)
    check(acp['status'] == 'passed' and acp == summary['acp_external'], 'external ACP')
    observations = {name: json.loads((HERE / 'acp' / f'{name}.json').read_text())
                    for name in acp['scenarios']}
    initial = observations['initialize']['negotiation']
    resumed = observations['reconnect_no_replay']
    check(all(item['session_id'] == initial['session'] and item['scenario'] == name
              for name, item in observations.items()), 'ACP session')
    check(resumed['reconnected']['session'] == initial['session']
          and all(initial[key] != resumed['reconnected'][key] for key in ('pid', 'neovim'))
          and resumed['tool_executions_after_restart'] == resumed['load_trace_bytes'] == 0,
          'ACP reconnect')
    buffers = json.loads((HERE / 'acp/buffers.json').read_text())
    check(initial['session'] in buffers['after_restart']
          and resumed['continuation'] in buffers['after_restart'], 'restored editor buffer')
    providers = json.loads((HERE / 'providers.json').read_text())
    check(set(providers) == set(summary['providers']) == set(PROTOCOLS), 'providers')
    for protocol in PROTOCOLS:
        expected = dict(providers[protocol], version_verification='operator-supplied')
        check(summary['providers'][protocol] == expected, protocol)
        measurements = summary['measurements']
        for phase, requests in [('first', 2), ('replay', 0)]:
            check(measurements[f'sdk_{protocol}_{phase}'] == {
                'model_requests': requests, 'tool_calls': 1, 'replay': phase == 'replay'
            }, f'SDK {protocol} {phase}')
        check(measurements[f'cli_{protocol}'] == {
            case: {'status': 'passed', 'tool_calls': calls, 'replay_events_unchanged': True}
            for case, calls in [('lookup', 1), ('allow', 1), ('deny', 0)]
        }, f'CLI {protocol}')
    wire = json.loads((HERE / 'gemini-wire.json').read_text())
    check(wire['live_report_sha256'] == summary['live']['report']['sha256'], 'Gemini report')
    check(wire['status'] == 'passed' and wire['requests'] == wire['schemas_checked'] ==
          wire['sse_events_matched'] == wire['persisted_responses_checked'] == 8, 'Gemini records')
    check(set(wire['scenarios']) == {'sdk', 'lookup', 'allow', 'deny'}
          and all(item['status'] == 'passed' and item['requests'] == 2
                  for item in wire['scenarios'].values()), 'Gemini scenarios')
    check(fingerprint(HERE / 'gemini_bridge.py') == summary['local_model']['bridge'], 'bridge')
    if args.live:
        check(fingerprint(args.live) == summary['live']['report'], 'original live report')
        live = json.loads(args.live.read_text())
        for key in ('technical_status', 'publication_ready', 'release_status', 'missing_protocols',
                    'release_blockers', 'environment', 'providers'):
            check(live[key] == summary[key], key)
        check(live['live_enabled'] and live['status'] == 'passed'
              and {k: v['status'] for k, v in live['stages'].items()} == summary['live']['stages'],
              'original live stages')
        check(live['binding']['distribution_report'] == summary['dist']['report'], 'distribution')
        for key, value in binding.items():
            check(live['binding'][key] == value, key)
        check(live['stages']['acp_external'] == acp, 'original ACP attestation')
        check({k: v['measurements'] for k, v in live['stages'].items() if 'measurements' in v}
              == summary['measurements'], 'original measurements')
    if args.packages:
        check(set(binding['packages']) == {'source', 'binaries'}, 'archives')
        for package in binding['packages'].values():
            check(fingerprint(args.packages / package['name']) ==
                  {k: package[k] for k in ('bytes', 'sha256')}, package['name'])
    print('Evidence consistent. Local technical acceptance only. Publication remains blocked.')


if __name__ == '__main__':
    main()
