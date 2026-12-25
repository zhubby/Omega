import argparse
from install import BUILD_ARGS, TOOLS
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import signal
import sys
import tempfile

from rc_support import build_environment, collect_artifacts, export_source, run_stage, save_report


STAGES = [
    'preflight', 'cargo_version', 'rustc_version', 'python_version', 'source',
    'gate', 'build', 'artifacts', 'sdk_format', 'sdk_build', 'sdk_artifact',
    'sdk_first', 'sdk_replay', 'cli', 'acp', 'tui', 'evals',
]


class CheckFailure(Exception):
    def __init__(self, code):
        self.code = code


def positive_timeout(value):
    timeout = int(value)
    if timeout <= 0:
        raise argparse.ArgumentTypeError('timeout must be positive')
    return timeout


def main():
    parser = argparse.ArgumentParser(description='Offline, isolated Omega RC rehearsal; never publishes.')
    parser.add_argument('--output', type=Path, help='New output directory; must not exist')
    parser.add_argument('--timeout', type=positive_timeout, default=1800, help='Timeout per stage in seconds')
    options = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    try:
        if options.output is None:
            output = Path(tempfile.mkdtemp(prefix='omega-rc-')).resolve()
        else:
            output = options.output.expanduser().absolute()
            output.mkdir(parents=True, exist_ok=False)
            output = output.resolve()
    except OSError as error:
        print(f'Cannot create a new RC output directory: {error}', file=sys.stderr)
        return 1
    logs = output / 'logs'
    logs.mkdir()
    source = output / 'source'
    target = output / 'build'
    work = output / 'work'
    work.mkdir()
    report_path = output / 'report.json'
    report = {
        'format': 'omega-rc-report-v1', 'status': 'unverified', 'publication_ready': False,
        'source_root': str(root), 'output': str(output),
        'started_at': datetime.now(timezone.utc).isoformat(),
        'environment': {'system': platform.system(), 'machine': platform.machine()},
        'stages': {name: {'status': 'unverified'} for name in STAGES},
        'unverified': [
            'Live model and cloud provider acceptance', 'Additional operating systems and MSRV',
            'License, registry/package names and public release decision',
        ],
    }
    save_report(report_path, report)
    environment = build_environment(target)
    current = 'preflight'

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

    def action(name, operation):
        nonlocal current
        current = name
        print(f'[{name}]', flush=True)
        value = operation()
        report['stages'][name] = {'status': 'passed'}
        save_report(report_path, report)
        return value

    def interrupted(_signal, _frame):
        raise KeyboardInterrupt

    if os.name == 'posix':
        signal.signal(signal.SIGTERM, interrupted)
    code = 1
    try:
        if os.name != 'posix':
            raise ValueError('RC process-group runner currently requires POSIX')
        for tool in ['cargo', 'rustc', 'python3', 'sh']:
            if shutil.which(tool, path=environment.get('PATH')) is None:
                raise ValueError(f'Required tool not found: {tool}')
        report['stages']['preflight'] = {'status': 'passed'}
        for tool in ['cargo', 'rustc', 'python3']:
            execute(f'{tool if tool != "python3" else "python"}_version', [tool, '--version'])
        report['environment']['tools'] = {
            tool: (logs / f'{tool}_version.log').read_text().strip()
            for tool in ['cargo', 'rustc', 'python']
        }
        entries = action('source', lambda: export_source(root, root / 'scripts/rc-source-files.txt', source))
        save_report(output / 'source-manifest.json', entries)
        report['source_identity'] = hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest()
        report['source_files'] = len(entries)
        report['source_manifest'] = str(output / 'source-manifest.json')
        if (source / '.cargo/config.toml').is_file():
            (work / '.cargo').mkdir()
            shutil.copyfile(source / '.cargo/config.toml', work / '.cargo/config.toml')
        execute('gate', ['sh', str(source / 'scripts/release-check.sh')])
        cargo = ['cargo', 'build', '--offline', '--locked', '--release', '--message-format=json']
        execute('build', cargo + ['--manifest-path', str(source / 'Cargo.toml'),
                                  *BUILD_ARGS, '--bins'])
        report['artifacts'] = action('artifacts', lambda: collect_artifacts(
            logs / 'build.log', TOOLS, target, output / 'artifacts'))
        sdk_manifest = source / 'examples/rc_host/Cargo.toml'
        execute('sdk_format', ['cargo', 'fmt', '--manifest-path', str(sdk_manifest), '--', '--check'])
        execute('sdk_build', cargo + ['--manifest-path', str(sdk_manifest)])
        report['artifacts'].update(action('sdk_artifact', lambda: collect_artifacts(
            logs / 'sdk_build.log', ['omega-rc-host'], target, output / 'artifacts')))
        sdk = report['artifacts']['omega-rc-host']['path']
        execute('sdk_first', [sdk, str(work / 'sdk')])
        execute('sdk_replay', [sdk, str(work / 'sdk')])
        tests = ['cargo', 'test', '--offline', '--locked', '--manifest-path', str(source / 'Cargo.toml')]
        execute('cli', tests + ['-p', 'omega-cli', '--test', 'host', '--test', 'json_contract',
                                '--test', 'reconciliation_contract', '--test', 'workflow'],
                {'OMEGA_TEST_CLI_BIN': report['artifacts']['omega']['path']})
        execute('acp', tests + ['-p', 'omega-acp', '--test', 'stdio', '--test', 'protocol_contract'],
                {'OMEGA_TEST_ACP_BIN': report['artifacts']['omega-acp']['path']})
        execute('tui', [str(output / 'artifacts' / 'omega-tui'), '--help'])
        execute('evals', [str(output / 'artifacts' / 'omega-evals'), '--trials', '1'])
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
        print(f'RC rehearsal {report["status"]}; report: {report_path}', flush=True)
    return code


if __name__ == '__main__':
    raise SystemExit(main())
