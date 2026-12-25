import argparse
from datetime import datetime, timezone
import os
from pathlib import Path
import platform
import shutil
import signal
import sys
import tempfile

from dist_support import create_packages, load_policy, unpack_bundle, validate_rc, validate_tools
from rc_check import CheckFailure, positive_timeout
from rc_support import build_environment, collect_artifacts, run_stage, save_report


STAGES = [
    'preflight', 'cargo_version', 'rustc_version', 'python_version', 'policy', 'baseline',
    'input', 'packages', 'unpack', 'gate', 'sdk_format', 'sdk_build', 'sdk_artifact',
    'sdk_first', 'sdk_replay', 'cli', 'acp', 'tui', 'evals',
]


def main():
    parser = argparse.ArgumentParser(description='Local source/binary package rehearsal; never publishes.')
    parser.add_argument('--rc', type=Path, required=True, help='Trusted, fully passed M20 output directory')
    parser.add_argument('--output', type=Path, help='New output directory; must not exist')
    parser.add_argument('--timeout', type=positive_timeout, default=1800, help='Timeout per command in seconds')
    options = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    try:
        if options.output is None:
            output = Path(tempfile.mkdtemp(prefix='omega-dist-')).resolve()
        else:
            output = options.output.expanduser().absolute()
            output.mkdir(parents=True, exist_ok=False)
            output = output.resolve()
    except OSError as error:
        print(f'Cannot create a new distribution output directory: {error}', file=sys.stderr)
        return 1
    logs = output / 'logs'
    logs.mkdir()
    work = output / 'work'
    work.mkdir()
    target = output / 'build'
    report_path = output / 'report.json'
    report = {
        'format': 'omega-dist-report-v1', 'status': 'unverified', 'publication_ready': False,
        'started_at': datetime.now(timezone.utc).isoformat(), 'output': str(output),
        'rc_input': str(options.rc.expanduser().resolve()),
        'environment': {'system': platform.system(), 'machine': platform.machine()},
        'stages': {name: {'status': 'unverified'} for name in STAGES},
        'blockers': [
            'License decision unresolved', 'Public distribution channel unresolved',
            'Live host/provider acceptance unverified', 'Other platforms unverified; MSRV not promised',
        ],
    }
    save_report(report_path, report)
    environment = build_environment(target)
    current = 'preflight'

    def action(name, operation):
        nonlocal current
        current = name
        print(f'[{name}]', flush=True)
        value = operation()
        report['stages'][name] = {'status': 'passed'}
        save_report(report_path, report)
        return value

    def execute(name, command, extra_environment=None):
        nonlocal current
        current = name
        print(f'[{name}]', flush=True)
        report['stages'][name] = run_stage(
            name, command, work, environment | (extra_environment or {}),
            options.timeout, logs / f'{name}.log',
        )
        save_report(report_path, report)
        if report['stages'][name]['status'] != 'passed':
            raise CheckFailure(report['stages'][name]['exit_code'])

    def interrupted(_signal, _frame):
        raise KeyboardInterrupt

    def baseline(policy, tools):
        if any(report['environment'][name] != policy['target'][name] for name in ['system', 'machine']):
            raise ValueError('This delivery rehearsal requires a matching native target')
        return validate_tools(tools, policy)

    if os.name == 'posix':
        signal.signal(signal.SIGTERM, interrupted)
    code = 1
    try:
        if os.name != 'posix':
            raise ValueError('Distribution process-group runner requires POSIX')
        for tool in ['cargo', 'rustc', 'python3', 'sh']:
            if shutil.which(tool, path=environment.get('PATH')) is None:
                raise ValueError(f'Required tool not found: {tool}')
        report['stages']['preflight'] = {'status': 'passed'}
        for tool in ['cargo', 'rustc', 'python3']:
            execute(f'{tool if tool != "python3" else "python"}_version', [tool, '--version'])
        policy = action('policy', lambda: load_policy(root / 'scripts/release-policy.json', report['environment']))
        report['policy'] = policy
        tools = {name: (logs / f'{name}_version.log').read_text().strip()
                 for name in ['cargo', 'rustc', 'python']}
        report['environment']['tools'] = action('baseline', lambda: baseline(policy, tools))
        validated = action('input', lambda: validate_rc(options.rc.expanduser(), policy))
        report['source_identity'] = validated['source_identity']
        report['source_files'] = len(validated['source_entries'])
        report['packages'] = action('packages', lambda: create_packages(validated, output / 'packages'))

        def unpack():
            for kind, package in report['packages'].items():
                unpack_bundle(package, output / 'unpacked' / kind)

        action('unpack', unpack)
        source = output / 'unpacked/source/source'
        binaries = output / 'unpacked/binaries/bin'
        if (source / '.cargo/config.toml').is_file():
            (work / '.cargo').mkdir()
            shutil.copyfile(source / '.cargo/config.toml', work / '.cargo/config.toml')
        execute('gate', ['sh', str(source / 'scripts/release-check.sh')])
        sdk_manifest = source / 'examples/rc_host/Cargo.toml'
        execute('sdk_format', ['cargo', 'fmt', '--manifest-path', str(sdk_manifest), '--', '--check'])
        execute('sdk_build', ['cargo', 'build', '--offline', '--locked', '--release',
                              '--message-format=json', '--manifest-path', str(sdk_manifest)])
        report['validation_artifacts'] = action('sdk_artifact', lambda: collect_artifacts(
            logs / 'sdk_build.log', ['omega-rc-host'], target, output / 'validation-artifacts'))
        sdk = report['validation_artifacts']['omega-rc-host']['path']
        execute('sdk_first', [sdk, str(work / 'sdk')])
        execute('sdk_replay', [sdk, str(work / 'sdk')])
        tests = ['cargo', 'test', '--offline', '--locked', '--manifest-path', str(source / 'Cargo.toml')]
        execute('cli', tests + ['-p', 'omega-cli', '--test', 'host', '--test', 'json_contract',
                                '--test', 'reconciliation_contract', '--test', 'workflow'],
                {'OMEGA_TEST_CLI_BIN': str(binaries / 'omega')})
        execute('acp', tests + ['-p', 'omega-acp', '--test', 'stdio', '--test', 'protocol_contract'],
                {'OMEGA_TEST_ACP_BIN': str(binaries / 'omega-acp')})
        execute('tui', [str(binaries / 'omega-tui'), '--help'])
        execute('evals', [str(binaries / 'omega-evals'), '--trials', '1'])
        report['status'] = 'passed'
        code = 0
    except CheckFailure as error:
        report['status'] = 'failed'
        code = error.code
    except (Exception, KeyboardInterrupt) as error:
        code = 130 if isinstance(error, KeyboardInterrupt) else 1
        report['status'] = 'failed'
        report['stages'][current] = {'status': 'failed', 'exit_code': code, 'error': str(error)}
    finally:
        report['finished_at'] = datetime.now(timezone.utc).isoformat()
        save_report(report_path, report)
        print(f'Distribution rehearsal {report["status"]}; report: {report_path}', flush=True)
    return code


if __name__ == '__main__':
    raise SystemExit(main())
