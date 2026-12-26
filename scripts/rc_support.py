import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import signal
import subprocess
import time


def cargo_overrides(environment):
    # Keep runner selection out of acceptance. A runner can return success
    # without ever starting the compiled test binary.
    for key in environment:
        if key in {'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'CARGO_BUILD_TARGET',
                   'CARGO_BUILD_RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER'} or (
                key.startswith('CARGO_TARGET_') and key.endswith('_RUNNER')):
            yield key


def build_environment(target):
    environment = {key: value for key, value in os.environ.items() if not key.startswith('OMEGA_')}
    for key in list(cargo_overrides(environment)):
        del environment[key]
    environment.update(CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE='true',
                       CARGO_INCREMENTAL='0', PYTHONDONTWRITEBYTECODE='1')
    return environment


def fingerprint(path):
    contents = Path(path).read_bytes()
    return {'bytes': len(contents), 'sha256': hashlib.sha256(contents).hexdigest()}


def allowed_source_file(relative):
    return relative.as_posix() in {'.gitignore', 'LICENSE', 'assets/omega-256.png'} or relative.suffix in {
        '.rs', '.toml', '.lock', '.md', '.py', '.sh', '.json', '.txt', '.css', '.png',
    }


def export_source(root, manifest, destination):
    root = Path(root).resolve()
    destination = Path(destination)
    selected = []
    seen = set()
    for name in Path(manifest).read_text().splitlines():
        if not name or name.startswith('#'):
            continue
        relative = PurePosixPath(name)
        if (relative.is_absolute() or '..' in relative.parts or '\\' in name
                or relative.as_posix() != name or name in seen):
            raise ValueError(f'Invalid or duplicate source path: {name}')
        if any(part in {'.git', 'target', '__pycache__', 'node_modules'}
               or (part.startswith('.') and name not in {'.gitignore', '.cargo/config.toml'})
               for part in relative.parts):
            raise ValueError(f'Excluded source path: {name}')
        if not allowed_source_file(relative):
            raise ValueError(f'Unexpected source file type: {name}')
        source = root
        for part in relative.parts:
            source = source / part
            if source.is_symlink():
                raise ValueError(f'Symlink in source path: {name}')
        if not source.is_file():
            raise FileNotFoundError(f'Missing source file: {name}')
        seen.add(name)
        selected.append((name, source))
    if not selected:
        raise ValueError('Empty source manifest')
    destination.mkdir(parents=True, exist_ok=False)
    entries = []
    for name, source in selected:
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        entries.append({'path': name, **fingerprint(target)})
    return entries


def save_report(path, report):
    path = Path(path)
    temporary = path.with_suffix('.tmp')
    temporary.write_text(json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + '\n')
    temporary.replace(path)


def stop_process_group(process):
    for action in [signal.SIGTERM, signal.SIGKILL]:
        try:
            os.killpg(process.pid, action)
        except ProcessLookupError:
            pass
        if action == signal.SIGTERM:
            try:
                process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                pass
    process.wait()


def run_stage(name, command, cwd, environment, timeout, log):
    started = time.monotonic()
    result = {
        'name': name, 'command': list(map(str, command)), 'cwd': str(cwd),
        'log': str(log), 'status': 'failed', 'exit_code': 127, 'timed_out': False,
    }
    process = None
    with Path(log).open('wb') as stream:
        try:
            process = subprocess.Popen(command, cwd=cwd, env=environment,
                                       stdout=stream, stderr=subprocess.STDOUT,
                                       start_new_session=True)
            code = process.wait(timeout=timeout)
            result['exit_code'] = code if code >= 0 else 128 - code
            result['status'] = 'passed' if code == 0 else 'failed'
        except subprocess.TimeoutExpired:
            result.update(exit_code=124, timed_out=True)
            stream.write(b'\nRC stage timed out\n')
        except KeyboardInterrupt:
            result.update(exit_code=130, interrupted=True)
            stream.write(b'\nRC stage interrupted\n')
        except OSError as error:
            stream.write(f'\n{error}\n'.encode())
        finally:
            if process is not None:
                stop_process_group(process)
    result['seconds'] = round(time.monotonic() - started, 3)
    return result


def check_omega(execute, source, binary):
    """Exercise every entry point on the same copied or unpacked executable."""
    binary = str(binary)
    tests = ['cargo', 'test', '--offline', '--locked', '--manifest-path', str(source / 'Cargo.toml'),
             '-p', 'omega-cli']
    execute('cli', tests + ['--test', 'entrypoint', '--test', 'host', '--test', 'json_contract',
                            '--test', 'reconciliation_contract', '--test', 'workflow'],
            {'OMEGA_TEST_CLI_BIN': binary})
    execute('acp', tests + ['--test', 'stdio', '--test', 'protocol_contract'],
            {'OMEGA_TEST_ACP_BIN': binary})
    execute('tui', [binary, 'tui', '--help'])
    execute('evals', [binary, 'evals', '--trials', '1'])


def collect_artifacts(log, names, target_directory, destination):
    found = {}
    for line in Path(log).read_text(errors='replace').splitlines():
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if item.get('reason') != 'compiler-artifact' or not item.get('executable'):
            continue
        name = item['target']['name']
        if name not in names or 'bin' not in item['target']['kind']:
            continue
        source = Path(item['executable'])
        if source.is_symlink() or not source.resolve().is_relative_to(target_directory.resolve()):
            raise ValueError(f'Artifact outside isolated build directory: {source}')
        if not source.is_file() or not os.access(source, os.X_OK):
            raise ValueError(f'Artifact is not executable: {source}')
        destination.mkdir(parents=True, exist_ok=True)
        target = destination / name
        shutil.copy2(source, target)
        found[name] = {'path': str(target), 'built_from': str(source), **fingerprint(target)}
    if set(found) != set(names):
        raise ValueError(f'Missing artifacts: {sorted(set(names) - set(found))}')
    return found
