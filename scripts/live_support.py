from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import re
from urllib.parse import urlsplit

from dist_check import STAGES as DIST_STAGES
from install import TOOLS
from dist_support import DECISIONS, NATIVE_TARGETS, checked_file, safe_relative, unpack_bundle, validate_tools
from rc_support import build_environment, fingerprint


ACP_SCENARIOS = (
    'initialize', 'new_prompt', 'approval_allow', 'approval_deny',
    'workspace_boundary', 'reconnect_no_replay',
)
PROTOCOLS = ('chat', 'messages', 'responses', 'gemini')


def local_endpoint(value):
    if not value or any(character.isspace() for character in value) or '?' in value or '#' in value:
        raise ValueError('Use a plain HTTP loopback endpoint without credentials, query or fragment')
    parsed = urlsplit(value)
    if (parsed.scheme != 'http' or parsed.hostname not in {'localhost', '127.0.0.1', '::1'}
            or parsed.username is not None or parsed.password is not None
            or parsed.path not in {'', '/', '/v1', '/v1/'} or not parsed.port):
        raise ValueError('Only explicitly ported HTTP loopback model endpoints are supported')
    return f'http://{parsed.netloc}'


def provider_endpoint(value):
    if (not isinstance(value, str) or not value or not value.isprintable()
            or any(character.isspace() for character in value) or any(c in value for c in '?#\\')):
        raise ValueError('Use an HTTP(S) endpoint without credentials, query or fragment')
    try:
        parsed = urlsplit(value)
        port = parsed.port
    except ValueError:
        raise ValueError('Invalid provider URL or port') from None
    if parsed.username is not None or parsed.password is not None or not parsed.hostname:
        raise ValueError('Endpoint credentials and missing hosts are not allowed')
    if parsed.scheme == 'http':
        return local_endpoint(value)
    if parsed.scheme != 'https' or port == 0 or parsed.netloc.endswith(':'):
        raise ValueError('Use an explicitly ported HTTP loopback or HTTPS provider endpoint')
    return parsed.geturl().rstrip('/')


def check_label(value):
    if (not isinstance(value, str) or not value.strip() or len(value) > 256
            or not value.isprintable() or value.startswith('-')):
        raise ValueError('Model/version labels must be nonempty single-line values of at most 256 characters')


def load_providers(path):
    def unique_fields(pairs):
        fields = dict(pairs)
        if len(fields) != len(pairs):
            raise ValueError('Duplicate field in provider configuration')
        return fields

    profiles = json.loads(Path(path).read_text(encoding='utf-8'), object_pairs_hook=unique_fields)
    if not isinstance(profiles, dict) or not profiles or not profiles.keys() <= set(PROTOCOLS):
        raise ValueError('Expected a JSON object keyed by chat, messages, responses or gemini')
    sources = {}
    for profile in profiles.values():
        required = {'endpoint', 'model', 'provider_label'}
        if (not isinstance(profile, dict) or not required <= profile.keys()
                or profile.keys() - required - {'key_env'}):
            raise ValueError('Use endpoint, model, provider_label and (for HTTPS only) key_env')
        profile['endpoint'] = endpoint = provider_endpoint(profile['endpoint'])
        check_label(profile['model'])
        check_label(profile['provider_label'])
        if endpoint.startswith('https://'):
            name = profile.get('key_env')
            if not isinstance(name, str) or not re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', name):
                raise ValueError('HTTPS requires a credential environment variable name in key_env')
            if sources.setdefault(name, endpoint) != endpoint:
                raise ValueError('A credential variable cannot be shared across different provider endpoints')
        elif 'key_env' in profile:
            raise ValueError('Local providers cannot use key_env')
    return profiles


def live_environment(target, include_api_key=False, key_envs=()):
    environment = {key: value for key, value in build_environment(target).items()
                   if key.lower() not in {'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy'}
                   and key not in key_envs and not key.endswith('_API_KEY')}
    if include_api_key and os.environ.get('OMEGA_API_KEY'):
        environment['OMEGA_API_KEY'] = os.environ['OMEGA_API_KEY']
    environment.update(NO_PROXY='localhost,127.0.0.1,::1', no_proxy='localhost,127.0.0.1,::1')
    return environment


def unpack_distribution(root, destination):
    root = Path(root).resolve()
    report_path = checked_file(root, 'report.json')
    report = json.loads(report_path.read_text())
    stages = report.get('stages', {})
    actions = {'preflight', 'policy', 'baseline', 'input', 'packages', 'unpack', 'sdk_artifact'}
    if (report.get('format') != 'omega-dist-report-v1' or report.get('status') != 'passed'
            or report.get('publication_ready') is not False or set(stages) != set(DIST_STAGES)
            or any(stage.get('status') != 'passed' for stage in stages.values())):
        raise ValueError('A fully passed M21 distribution rehearsal is required')
    for name in set(DIST_STAGES) - actions:
        stage = stages[name]
        if (type(stage.get('exit_code')) is not int or stage['exit_code'] != 0
                or stage.get('timed_out') or stage.get('interrupted')):
            raise ValueError(f'Contradictory passed distribution stage: {name}')
    policy = report['policy']
    if (policy.get('format') != 'omega-delivery-policy-v1'
            or policy.get('target') not in NATIVE_TARGETS
            or policy.get('decisions') != DECISIONS or policy.get('msrv') != 'unverified'
            or policy.get('deliverables') != ['source', 'binaries']
            or policy.get('sdk_installation') != 'source-path'
            or not re.fullmatch(r'\d+\.\d+\.\d+', policy.get('product_version', ''))
            or set(policy.get('tool_versions', {})) != {'rustc', 'cargo', 'python'}):
        raise ValueError('Unsupported or unapproved distribution policy')
    environment = report['environment']
    if any(environment.get(key) != policy['target'][key] for key in ['system', 'machine']):
        raise ValueError('Distribution platform does not match policy')
    tools = validate_tools(environment['tools'], policy)
    packages = report.get('packages', {})
    if set(packages) != {'source', 'binaries'}:
        raise ValueError('Both source and binary packages are required')
    for kind, package in packages.items():
        label = 'source' if kind == 'source' else policy['target']['label']
        name = f'packages/omega-{policy["product_version"]}-{label}.tar.gz'
        path = checked_file(root, name)
        if Path(package['path']).absolute() != path or package['kind'] != kind:
            raise ValueError('Package path or kind is not bound to this distribution')
    for kind, package in packages.items():
        unpack_bundle(package, Path(destination) / kind)
        info = json.loads((Path(destination) / kind / 'BUILD-INFO.json').read_text())
        expected = {
            'format': 'omega-build-info-v1', 'package_kind': kind,
            'version': policy['product_version'], 'target': policy['target'],
            'source_identity': report['source_identity'], 'source_files': report['source_files'],
            'tools': tools, 'sdk_installation': 'source-path', 'msrv': 'unverified',
            'publication_ready': False, 'decisions': DECISIONS,
        }
        if info != expected:
            raise ValueError('Package build information does not match distribution evidence')
    source = Path(destination) / 'source/source'
    names = [name for name in checked_file(source, 'scripts/rc-source-files.txt').read_text().splitlines()
             if name and not name.startswith('#')]
    if len(names) != len(set(names)) or len(names) != report['source_files']:
        raise ValueError('Source manifest is incomplete or duplicated')
    entries = [{'path': name, **fingerprint(checked_file(source, name))} for name in names]
    identity = hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest()
    if (identity != report['source_identity']
            or {path.relative_to(source).as_posix() for path in source.rglob('*') if path.is_file()} != set(names)):
        raise ValueError('Unpacked source identity does not match distribution')
    binary_entries = packages['binaries']['files']
    if {entry['path'] for entry in binary_entries} != {
            *(f'bin/{name}' for name in TOOLS), 'BUILD-INFO.json', 'GUIDE.md', 'BUNDLE-MANIFEST.json'}:
        raise ValueError('Unexpected binary package content')
    binaries = Path(destination) / 'binaries/bin'
    for name in TOOLS:
        if not os.access(binaries / name, os.X_OK):
            raise ValueError('Package binary is not executable')
    return {
        'source': source, 'binaries': binaries, 'source_identity': identity,
        'acp_sha256': fingerprint(binaries / 'omega-acp')['sha256'], 'policy': policy,
        'distribution_report': fingerprint(report_path),
        'packages': {kind: {'name': Path(item['path']).name, 'bytes': item['bytes'], 'sha256': item['sha256']}
                     for kind, item in packages.items()},
    }


def acp_template(binding):
    return {
        'format': 'omega-acp-manual-evidence-v1', 'kind': 'external-client-manual',
        'source_identity': binding['source_identity'], 'acp_sha256': binding['acp_sha256'],
        'status': 'unverified', 'external_client': False, 'client': {'name': '', 'version': ''},
        'observer': '', 'observed_at': '',
        'scenarios': {name: {'status': 'unverified', 'evidence': '', 'bytes': 0, 'sha256': ''}
                      for name in ACP_SCENARIOS},
    }


def validate_acp_evidence(path, binding):
    if path is None:
        return {'status': 'blocked', 'reason': 'Select and observe a real external ACP client'}
    path = Path(path).absolute()
    evidence = json.loads(checked_file(path.parent, path.name).read_text())
    if (evidence.get('format') != 'omega-acp-manual-evidence-v1'
            or evidence.get('kind') != 'external-client-manual'
            or any(evidence.get(key) != binding[key] for key in ['source_identity', 'acp_sha256'])):
        raise ValueError('ACP evidence is not bound to these source and binary artifacts')
    if evidence.get('status') == 'unverified':
        return {'status': 'blocked', 'reason': 'Manual ACP evidence is not completed'}
    if evidence.get('status') != 'passed':
        raise ValueError('Manual ACP acceptance failed or has an unknown status')
    client = evidence.get('client', {})
    fields = [client.get('name'), client.get('version'), evidence.get('observer')]
    if (evidence.get('external_client') is not True
            or any(not isinstance(value, str) or not value.strip() or len(value) > 256 for value in fields)
            or set(evidence.get('scenarios', {})) != set(ACP_SCENARIOS)):
        raise ValueError('Real client/version, observer and all ACP scenarios are required')
    observed = datetime.fromisoformat(evidence['observed_at'])
    if observed.tzinfo is None:
        raise ValueError('Manual observation needs an explicit time zone')
    files = {}
    for name, scenario in evidence['scenarios'].items():
        safe_relative(scenario['evidence'])
        selected = checked_file(path.parent, scenario['evidence'])
        identity = fingerprint(selected)
        if (scenario.get('status') != 'passed' or not 0 < identity['bytes'] <= 1024 * 1024
                or any(scenario.get(key) != identity[key] for key in identity)):
            raise ValueError(f'Missing or changed manual ACP evidence: {name}')
        files[name] = {'status': 'passed', **identity}
    return {'status': 'passed', 'verification': 'operator-attestation', 'client': client,
            'observer': evidence['observer'], 'observed_at': evidence['observed_at'], 'scenarios': files}
