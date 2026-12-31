import hashlib
from install import TOOLS
import io
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import tarfile

from rc_check import STAGES as RC_STAGES
from rc_support import allowed_source_file, fingerprint


MAX_MEMBERS = 4096
MAX_TOTAL_BYTES = 256 * 1024 * 1024
BINARY_GUIDE = (
    'Run `./bin/omega` to open the terminal or `./bin/omega tui --demo` to try it offline.\n'
    'Use `./bin/omega --help` for all options, `./bin/omega acp` for editors '
    'and `./bin/omega evals` for evaluations.\n'
)
DECISIONS = {
    'license': 'unresolved', 'public_channel': 'unresolved',
    'live_host_acceptance': 'unverified', 'other_platforms': 'unverified',
}


def json_bytes(value):
    return (json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + '\n').encode()


def safe_relative(name):
    if not isinstance(name, str) or not name or '\\' in name or ':' in name:
        raise ValueError(f'Invalid relative path: {name!r}')
    path = PurePosixPath(name)
    if path.is_absolute() or '..' in path.parts or path.as_posix() != name or not path.parts:
        raise ValueError(f'Invalid relative path: {name}')
    for part in path.parts:
        if (part in {'target', '__pycache__', 'node_modules'}
                or (part.startswith('.') and name not in {'.gitignore', 'source/.gitignore',
                                                             '.cargo/config.toml', 'source/.cargo/config.toml'})):
            raise ValueError(f'Excluded path: {name}')
    return path


def checked_file(root, name):
    path = Path(root)
    if path.is_symlink():
        raise ValueError(f'Symlink root: {path}')
    for part in safe_relative(name).parts:
        path = path / part
        if path.is_symlink():
            raise ValueError(f'Symlink component: {path}')
    if not path.is_file():
        raise FileNotFoundError(f'Missing regular file: {path}')
    if path.stat().st_size > MAX_TOTAL_BYTES:
        raise ValueError(f'Input file exceeds size limit: {path}')
    return path


NATIVE_TARGETS = (
    {'system': 'Linux', 'machine': 'x86_64', 'label': 'linux-x86_64'},
)


def load_policy(path, native=None):
    policy = json.loads(Path(path).read_text())
    if native and native['system'] == 'Linux':
        policy = policy | policy['linux']
    if (policy.get('format') != 'omega-delivery-policy-v1'
            or not re.fullmatch(r'\d+\.\d+\.\d+', policy.get('product_version', ''))
            or policy.get('target') not in NATIVE_TARGETS
            or policy.get('deliverables') != ['source', 'binaries']
            or policy.get('sdk_installation') != 'source-path'
            or policy.get('msrv') != 'unverified' or policy.get('decisions') != DECISIONS):
        raise ValueError('Unsupported delivery policy or unapproved publication decision')
    versions = policy.get('tool_versions', {})
    if (set(versions) != {'rustc', 'cargo', 'python'}
            or any(not re.fullmatch(r'\d+\.\d+\.\d+', value) for value in versions.values())):
        raise ValueError('Explicit tested tool versions are required')
    return policy


def validate_tools(tools, policy):
    selected = {}
    for name, version in policy['tool_versions'].items():
        text = tools.get(name, '')
        prefix = 'Python' if name == 'python' else name
        if (not isinstance(text, str) or len(text) > 256 or '/' in text or '\\' in text
                or '\n' in text or '\r' in text or not text.startswith(f'{prefix} {version}')
                or text.split()[1] != version):
            raise ValueError(f'Tool does not match tested delivery baseline: {name}')
        selected[name] = text
    return selected


def validate_rc(root, policy):
    root = Path(root).resolve()
    report = json.loads(checked_file(root, 'report.json').read_text())
    stages = report.get('stages', {})
    if (report.get('format') != 'omega-rc-report-v1' or report.get('status') != 'passed'
            or report.get('publication_ready') is not False
            or set(stages) != set(RC_STAGES)
            or any(stage.get('status') != 'passed' for stage in stages.values())):
        raise ValueError('Input must be a fully passed M20 v1 rehearsal, not a release approval')
    command_stages = set(RC_STAGES) - {'preflight', 'source', 'artifacts', 'sdk_artifact'}
    for name in command_stages:
        stage = stages[name]
        if (type(stage.get('exit_code')) is not int or stage['exit_code'] != 0
                or stage.get('timed_out', False) or stage.get('interrupted', False)):
            raise ValueError(f'Contradictory successful RC command: {name}')
    environment = report.get('environment', {})
    if any(environment.get(name) != policy['target'][name] for name in ['system', 'machine']):
        raise ValueError('RC platform does not match delivery target')
    tools = validate_tools(environment.get('tools', {}), policy)
    if report.get('source_manifest') != str(root / 'source-manifest.json'):
        raise ValueError('Source manifest does not belong to this RC directory')
    entries = json.loads(checked_file(root, 'source-manifest.json').read_text())
    if (not isinstance(entries, list) or not entries or len(entries) > MAX_MEMBERS - 3
            or report.get('source_files') != len(entries)
            or hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest()
            != report.get('source_identity')):
        raise ValueError('Invalid source identity or manifest')
    names = []
    total = 0
    for entry in entries:
        name = entry['path']
        relative = safe_relative(name)
        if name in names or not allowed_source_file(relative):
            raise ValueError(f'Invalid source entry: {name}')
        path = checked_file(root / 'source', name)
        total += path.stat().st_size
        if total > MAX_TOTAL_BYTES or entry != {'path': name, **fingerprint(path)}:
            raise ValueError(f'Source changed or exceeds size limit: {name}')
        names.append(name)
    declared = [line for line in checked_file(root / 'source', 'scripts/rc-source-files.txt')
                .read_text().splitlines() if line and not line.startswith('#')]
    if declared != names:
        raise ValueError('Export manifest and source identity disagree')
    manifest = checked_file(root / 'source', 'Cargo.toml').read_text()
    section = re.search(r'(?ms)^\[workspace\.package\]\s*\n(.*?)(?=^\[|\Z)', manifest)
    version = re.search(r'(?m)^version\s*=\s*"([^"]+)"\s*$', section[1]) if section else None
    if version is None or version[1] != policy['product_version']:
        raise ValueError('Source version does not match delivery policy')
    artifacts = report.get('artifacts', {})
    if set(artifacts) != {*TOOLS, 'omega-rc-host'}:
        raise ValueError('RC artifact set is incomplete')
    for name, artifact in artifacts.items():
        path = checked_file(root, f'artifacts/{name}')
        identity = fingerprint(path)
        if (artifact.get('path') != str(path)
                or any(artifact.get(key) != value for key, value in identity.items())
                or not path.stat().st_mode & 0o111 or identity['bytes'] > MAX_TOTAL_BYTES):
            raise ValueError(f'RC artifact changed or has invalid identity: {name}')
    return {
        'root': root, 'version': version[1], 'source_identity': report['source_identity'],
        'source_entries': entries, 'artifacts': artifacts, 'tools': tools, 'policy': policy,
    }


def content_entry(name, contents, executable):
    return {'path': name, 'bytes': len(contents),
            'sha256': hashlib.sha256(contents).hexdigest(), 'executable': executable}


def write_bundle(path, kind, files):
    entries = []
    total = 0
    with tarfile.open(path, 'x:gz') as archive:
        for name, (source, expected, executable) in sorted(files.items()):
            safe_relative(name)
            contents = source if isinstance(source, bytes) else source.read_bytes()
            entry = content_entry(name, contents, executable)
            total += entry['bytes']
            if (total > MAX_TOTAL_BYTES or len(entries) >= MAX_MEMBERS - 1
                    or (expected is not None and any(entry[key] != expected[key]
                                                    for key in ['bytes', 'sha256']))):
                raise ValueError(f'Package input changed or exceeds limits: {name}')
            member = tarfile.TarInfo(name)
            member.size = len(contents)
            member.mode = 0o755 if executable else 0o644
            archive.addfile(member, io.BytesIO(contents))
            entries.append(entry)
        contents = json_bytes({'format': 'omega-bundle-v1', 'kind': kind, 'files': entries})
        if total + len(contents) > MAX_TOTAL_BYTES:
            raise ValueError('Package manifest exceeds total size limit')
        member = tarfile.TarInfo('BUNDLE-MANIFEST.json')
        member.size = len(contents)
        member.mode = 0o644
        archive.addfile(member, io.BytesIO(contents))
        entries.append(content_entry(member.name, contents, False))
    return {'kind': kind, 'path': str(path), **fingerprint(path), 'files': entries}


def create_packages(validated, destination):
    destination = Path(destination)
    destination.mkdir(parents=True, exist_ok=False)
    root = validated['root']
    packages = {}
    for kind in ['source', 'binaries']:
        info = {
            'format': 'omega-build-info-v1', 'package_kind': kind,
            'version': validated['version'], 'target': validated['policy']['target'],
            'source_identity': validated['source_identity'],
            'source_files': len(validated['source_entries']), 'tools': validated['tools'],
            'sdk_installation': 'source-path', 'msrv': 'unverified',
            'publication_ready': False, 'decisions': dict(DECISIONS),
        }
        instructions = (
            'Source: sh source/scripts/release-check.sh (cached Cargo dependencies required).\n'
            'SDK: source/examples/rc_host uses public source-path crates.\n'
            if kind == 'source' else BINARY_GUIDE
        )
        guide = (
            '# Omega local delivery rehearsal\n\n'
            'Not a public release. License and public distribution are unresolved.\n'
            'See BUILD-INFO.json for the tested native target and toolchain.\n'
            'Checksums verify consistency, not authenticity. Only run trusted code.\n\n'
            f'{instructions}'
            'Runtime data is plaintext. Use a controlled workspace and private session directory.\n'
        ).encode()
        files = {'BUILD-INFO.json': (json_bytes(info), None, False),
                 'GUIDE.md': (guide, None, False)}
        if kind == 'source':
            for entry in validated['source_entries']:
                files[f'source/{entry["path"]}'] = (
                    checked_file(root / 'source', entry['path']), entry, False,
                )
        else:
            for name in TOOLS:
                files[f'bin/{name}'] = (
                    checked_file(root, f'artifacts/{name}'), validated['artifacts'][name], True,
                )
        label = 'source' if kind == 'source' else validated['policy']['target']['label']
        path = destination / f'omega-{validated["version"]}-{label}.tar.gz'
        packages[kind] = write_bundle(path, kind, files)
    return packages


def unpack_bundle(package, destination):
    destination = Path(destination)
    if destination.exists() or destination.is_symlink():
        raise FileExistsError(f'Refusing existing unpack destination: {destination}')
    path = Path(package['path'])
    if (path.is_symlink() or not path.is_file()
            or path.stat().st_size > MAX_TOTAL_BYTES + 8 * 1024 * 1024):
        raise ValueError('Package is not a bounded regular archive')
    identity = fingerprint(path)
    if any(identity[key] != package[key] for key in ['bytes', 'sha256']):
        raise ValueError('Package bytes do not match the expected archive')
    entries = package['files']
    expected = {entry['path']: entry for entry in entries}
    if not entries or len(entries) != len(expected) or len(entries) > MAX_MEMBERS:
        raise ValueError('Invalid package file manifest')
    seen = set()
    total = 0
    with tarfile.open(path, 'r:gz') as archive:
        for member in archive:
            safe_relative(member.name)
            if (member.type not in {tarfile.REGTYPE, tarfile.AREGTYPE} or member.sparse is not None
                    or member.name in seen or member.name not in expected):
                raise ValueError(f'Unexpected or non-regular archive member: {member.name}')
            entry = expected[member.name]
            total += member.size
            if (len(seen) >= MAX_MEMBERS or total > MAX_TOTAL_BYTES or member.size < 0
                    or member.size != entry['bytes']
                    or member.mode != (0o755 if entry['executable'] else 0o644)):
                raise ValueError(f'Invalid member size or permissions: {member.name}')
            contents = archive.extractfile(member).read()
            if content_entry(member.name, contents, entry['executable']) != entry:
                raise ValueError(f'Archive content changed: {member.name}')
            if member.name == 'BUNDLE-MANIFEST.json':
                internal = json.loads(contents)
                if internal != {'format': 'omega-bundle-v1', 'kind': package['kind'],
                                'files': [item for item in entries if item['path'] != member.name]}:
                    raise ValueError('Internal and external package manifests disagree')
            seen.add(member.name)
        if seen != set(expected) or 'BUNDLE-MANIFEST.json' not in seen:
            raise ValueError('Incomplete archive')
        destination.mkdir(parents=True, exist_ok=False)
        for member in archive.getmembers():
            target = destination / member.name
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open('xb') as stream:
                shutil.copyfileobj(archive.extractfile(member), stream)
            target.chmod(member.mode)
            identity = fingerprint(target)
            if any(identity[key] != expected[member.name][key] for key in ['bytes', 'sha256']):
                raise ValueError(f'Archive changed during extraction: {member.name}')
    return destination
