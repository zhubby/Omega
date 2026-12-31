import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import secrets
import shutil
import signal
import sys
import tempfile

from dist_support import validate_tools
from live_support import (PROTOCOLS, acp_template, check_label, live_environment, load_providers,
                          provider_endpoint, unpack_distribution, validate_acp_evidence)
from rc_check import CheckFailure, positive_timeout
from rc_support import collect_artifacts, run_stage, save_report


STAGES = [
    'preflight', 'input', 'handoff', 'cargo_version', 'rustc_version', 'python_version', 'baseline',
    'gate', 'sdk_format', 'sdk_tests', 'sdk_clippy', 'sdk_build', 'sdk_artifact',
    *(f'sdk_{protocol}_{phase}' for protocol in PROTOCOLS for phase in ('first', 'replay')),
    *(f'cli_{protocol}' for protocol in PROTOCOLS), 'acp_external',
]


def technical_status(stages):
    if any(stage['status'] == 'failed' for stage in stages.values()):
        return 'failed'
    if set(stages) == set(STAGES) and all(stage['status'] == 'passed' for stage in stages.values()):
        return 'passed'
    return 'blocked'


def select_providers(options):
    legacy = (options.endpoint, options.model, options.provider_label)
    if options.providers is not None:
        if any(value is not None for value in legacy):
            raise ValueError('--providers cannot be combined with --endpoint, --model or --provider-label')
        profiles = load_providers(options.providers.expanduser())
    else:
        if options.enable_live and (not options.model or not options.provider_label):
            raise ValueError('--enable-live requires --providers or both --model and --provider-label')
        for value in legacy[1:]:
            if value is not None:
                check_label(value)
        endpoint = provider_endpoint(options.endpoint if options.endpoint is not None else 'http://127.0.0.1:18991')
        profile = {'endpoint': endpoint, 'model': options.model, 'provider_label': options.provider_label}
        if endpoint.startswith('https://'):
            profile['key_env'] = 'OMEGA_API_KEY'
        profiles = {protocol: profile for protocol in ('chat', 'messages')}
    for protocol, profile in profiles.items():
        if options.enable_live and 'key_env' in profile:
            key = os.environ.get(profile['key_env'], '')
            if not key or not key.isascii() or not key.isprintable() or ' ' in key:
                raise ValueError(f'{protocol} requires a nonempty HTTPS credential in the selected environment')
    return profiles


def annotate_cli_timeout(result, path):
    if result.get('exit_code') == 124 and Path(path).is_file():
        details = json.loads(Path(path).read_text())
        if details.get('exit_code') == 124 and details.get('timed_out') is True:
            result.update(timed_out=True, timeout_scope='inner-cli', timeout_details=details)
    return result


def verify_measurements(name, log):
    """Record only expected counters, even if a child prints extra provider data."""
    summary = json.loads(log.read_text())
    if name.startswith('sdk_'):
        _, protocol, phase = name.split('_')
        requests = summary.get('model_requests')
        replay = phase == 'replay'
        if (summary.get('status') != 'passed' or summary.get('protocol') != protocol
                or summary.get('replay') is not replay or type(requests) is not int
                or requests not in ((0,) if replay else (2, 3, 4))
                or type(summary.get('tool_calls')) is not int or summary['tool_calls'] != 1):
            raise ValueError('SDK measurement did not match the required protocol, phase or request counts')
        return {'model_requests': requests, 'tool_calls': 1, 'replay': replay}
    expected = {scenario: {'status': 'passed', 'tool_calls': int(scenario != 'deny'),
                           'replay_events_unchanged': True} for scenario in ('lookup', 'allow', 'deny')}
    if summary != expected:
        raise ValueError('Missing or contradictory CLI approval/replay measurements')
    return expected


def main(arguments=None):
    parser = argparse.ArgumentParser(description='Opt-in local live acceptance, not release authorization.')
    parser.add_argument('--dist', type=Path, required=True, help='Trusted, fully passed M21 directory')
    parser.add_argument('--output', type=Path, help='New output directory; never overwritten')
    parser.add_argument('--enable-live', action='store_true', help='Explicitly enable real model requests')
    parser.add_argument('--providers', type=Path, help='Trusted JSON object of per-protocol provider settings')
    parser.add_argument('--endpoint', help='Legacy Chat and Messages endpoint (default http://127.0.0.1:18991)')
    parser.add_argument('--model', help='Explicit model identifier for live requests')
    parser.add_argument('--provider-label', help='Operator supplied server/model version label')
    parser.add_argument('--acp-evidence', type=Path, help='Completed external-client manual evidence JSON')
    parser.add_argument('--timeout', type=positive_timeout, default=1800, help='Build/gate timeout seconds')
    parser.add_argument('--live-timeout', type=positive_timeout, default=120, help='Timeout per live process')
    options = parser.parse_args(arguments)
    try:
        profiles = select_providers(options)
    except (ValueError, OSError) as error:
        parser.error(str(error))
    first_protocol = next(iter(profiles))
    first = profiles[first_protocol]
    try:
        if options.output is None:
            output = Path(tempfile.mkdtemp(prefix='omega-live-')).resolve()
        else:
            output = options.output.expanduser().absolute()
            output.mkdir(mode=0o700, parents=True, exist_ok=False)
            output = output.resolve()
    except OSError as error:
        print(f'Cannot create a new live output directory: {error}', file=sys.stderr)
        return 1
    logs, work, target = output / 'logs', output / 'work', output / 'build'
    logs.mkdir()
    work.mkdir()
    report_path = output / 'report.json'
    report = {
        'format': 'omega-live-report-v1', 'status': 'blocked', 'technical_status': 'blocked',
        'publication_ready': False, 'release_status': 'blocked',
        'started_at': datetime.now(timezone.utc).isoformat(),
        'environment': {'system': platform.system(), 'machine': platform.machine()},
        'live_enabled': options.enable_live,
        'providers': {protocol: {'endpoint': profile['endpoint'], 'model': profile['model'],
                      'provider_label': profile['provider_label'], 'version_verification': 'operator-supplied'}
                      for protocol, profile in profiles.items()},
        'missing_protocols': [protocol for protocol in PROTOCOLS if protocol not in profiles
                              or not profiles[protocol]['model'] or not profiles[protocol]['provider_label']],
        'stages': {name: {'status': 'unverified'} for name in STAGES},
        'release_blockers': [
            'Clean Git checkout acceptance unverified', 'License decision unresolved',
            'Public/internal delivery channel decision unresolved',
            'Final supported platform/toolchain declaration pending; no MSRV or other-platform promise',
            'Candidate and publication approval not granted',
        ],
    }
    if options.providers is None:
        report['model'] = {'endpoint': first['endpoint'], 'name': first['model'],
                           'provider_label': first['provider_label'], 'version_verification': 'operator-supplied'}
    save_report(report_path, report)
    environment = live_environment(target, key_envs={p['key_env'] for p in profiles.values() if 'key_env' in p})
    current = 'preflight'

    def action(name, operation):
        nonlocal current
        current = name
        print(f'[{name}]', flush=True)
        result = operation()
        report['stages'][name] = {'status': 'passed'}
        save_report(report_path, report)
        return result

    def execute(name, command, timeout=None, provider=None):
        nonlocal current
        current = name
        print(f'[{name}]', flush=True)
        child = environment.copy()
        if provider and 'key_env' in provider:
            child['OMEGA_API_KEY'] = os.environ[provider['key_env']]
        log = logs / f'{name}.log'
        try:
            report['stages'][name] = run_stage(name, command, work, child, timeout or options.timeout, log)
        finally:
            if 'OMEGA_API_KEY' in child and log.is_file():
                contents = log.read_bytes()
                key = child['OMEGA_API_KEY'].encode()
                if key in contents:
                    log.write_bytes(contents.replace(key, b'[redacted]'))
        if name.startswith('cli_'):
            annotate_cli_timeout(report['stages'][name], work / f'cli-{name[4:]}' / 'timeout.json')
        if provider and report['stages'][name]['status'] == 'passed':
            report['stages'][name]['measurements'] = verify_measurements(name, log)
        save_report(report_path, report)
        if report['stages'][name]['status'] != 'passed':
            raise CheckFailure(report['stages'][name]['exit_code'])

    def interrupted(_signal, _frame):
        raise KeyboardInterrupt

    previous_signal = None
    if os.name == 'posix':
        previous_signal = signal.signal(signal.SIGTERM, interrupted)
    code = 1
    try:
        if os.name != 'posix':
            raise ValueError('Live process-group acceptance requires POSIX')
        report['stages']['preflight'] = {'status': 'passed'}
        binding = action('input', lambda: unpack_distribution(options.dist.expanduser(), output / 'unpacked'))
        report['binding'] = {key: value for key, value in binding.items() if key not in {'source', 'binaries'}}
        source, binaries = binding['source'], binding['binaries']

        def handoff():
            directory = work / 'acp'
            directory.mkdir()
            (directory / 'workspace').mkdir()
            config = {'command': str(binaries / 'omega'), 'args': [
                'acp', '--session-dir', str(directory / 'sessions'), '--workspace-root', str(directory / 'workspace'),
                '--allow-write', '--endpoint', first['endpoint'], '--model', first['model'] or 'SELECT_MODEL',
                '--protocol', first_protocol,
            ], 'environment': {}, 'source_identity': binding['source_identity'],
                'acp_sha256': binding['acp_sha256'], 'warning': 'Select a real client; unverified template is not evidence'}
            save_report(output / 'acp-config.json', config)
            save_report(output / 'acp-evidence-template.json', acp_template(binding))

        action('handoff', handoff)
        current = 'acp_external'
        report['stages']['acp_external'] = validate_acp_evidence(options.acp_evidence, binding)
        save_report(report_path, report)
        if options.enable_live:
            current = 'preflight'
            if (source / '.cargo/config.toml').is_file():
                (work / '.cargo').mkdir()
                shutil.copyfile(source / '.cargo/config.toml', work / '.cargo/config.toml')
            for tool in ['cargo', 'rustc', 'python3', 'sh']:
                if shutil.which(tool, path=environment.get('PATH')) is None:
                    raise ValueError(f'Required tool not found: {tool}')
            for tool in ['cargo', 'rustc', 'python3']:
                execute(f'{tool if tool != "python3" else "python"}_version', [tool, '--version'])

            def baseline():
                policy = binding['policy']
                if any(report['environment'][key] != policy['target'][key] for key in ['system', 'machine']):
                    raise ValueError('Live binary acceptance requires the native platform in the package policy')
                tools = {name: (logs / f'{name}_version.log').read_text().strip()
                         for name in ['cargo', 'rustc', 'python']}
                report['environment']['tools'] = validate_tools(tools, policy)

            action('baseline', baseline)
            execute('gate', ['sh', str(source / 'scripts/release-check.sh')])
            manifest = source / 'examples/live_host/Cargo.toml'
            cargo = ['cargo', '--offline', '--locked']
            execute('sdk_format', ['cargo', 'fmt', '--manifest-path', str(manifest), '--', '--check'])
            execute('sdk_tests', cargo[:1] + ['test'] + cargo[1:] + ['--manifest-path', str(manifest)])
            execute('sdk_clippy', cargo[:1] + ['clippy'] + cargo[1:] + [
                '--manifest-path', str(manifest), '--all-targets', '--', '-D', 'warnings'])
            execute('sdk_build', cargo[:1] + ['build'] + cargo[1:] + [
                '--manifest-path', str(manifest), '--release', '--message-format=json'])
            report['sdk_artifact'] = action('sdk_artifact', lambda: collect_artifacts(
                logs / 'sdk_build.log', ['omega-live-host'], target, output / 'validation-artifacts'))
            sdk = report['sdk_artifact']['omega-live-host']['path']
            for protocol, profile in profiles.items():
                command = [sdk, str(work / f'sdk-{protocol}'), profile['endpoint'], profile['model'],
                           protocol, 'OMEGA-' + secrets.token_hex(12)]
                execute(f'sdk_{protocol}_first', command, options.live_timeout, provider=profile)
                execute(f'sdk_{protocol}_replay', command, options.live_timeout, provider=profile)
            for protocol, profile in profiles.items():
                execute(f'cli_{protocol}', [sys.executable, '-B', str(source / 'scripts/live_cli.py'),
                    '--binary', str(binaries / 'omega'), '--source', str(source), '--endpoint', profile['endpoint'],
                    '--model', profile['model'], '--protocol', protocol, '--work', str(work / f'cli-{protocol}'),
                    '--timeout', str(options.live_timeout)], options.live_timeout * 9 + 30,
                        provider=profile)
            code = 0 if technical_status(report['stages']) == 'passed' else 2
        else:
            report['live_blocker'] = 'No model requests or builds: explicitly select --enable-live and model/version'
            code = 2
    except CheckFailure as error:
        code = error.code
    except (Exception, KeyboardInterrupt) as error:
        code = 130 if isinstance(error, KeyboardInterrupt) else 1
        report['stages'][current] = {'status': 'failed', 'exit_code': code, 'error': str(error)}
    finally:
        if previous_signal is not None:
            signal.signal(signal.SIGTERM, previous_signal)
        report['technical_status'] = technical_status(report['stages'])
        report['status'] = report['technical_status']
        report['finished_at'] = datetime.now(timezone.utc).isoformat()
        save_report(report_path, report)
        print(f'Live acceptance {report["status"]}; publication remains blocked; report: {report_path}', flush=True)
    return code


if __name__ == '__main__':
    raise SystemExit(main())
