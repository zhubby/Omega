"""Package an accepted Linux distribution for signing without rebuilding its programs."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path

from dist_support import checked_file, json_bytes, unpack_bundle, validate_rc, write_bundle
from install import TOOLS
from live_support import unpack_distribution
from rc_support import export_source, fingerprint, save_report


ROOT = Path(__file__).resolve().parents[1]
RELEASE_FILES = {
    'README.md', 'CHANGELOG.md', 'scripts/rc-source-files.txt',
    'scripts/approval_check.py', 'scripts/channel_check.py', 'scripts/release_package.py',
    'scripts/tests/test_dist_check.py', 'scripts/tests/test_release_preparation.py', 'scripts/tests/test_release_package.py',
    'scripts/release-policy.json', 'THIRD-PARTY-NOTICES.txt',
}


def validate_changes(before, after):
    previous = {item['path']: item for item in before}
    current = {item['path']: item for item in after}
    changed = sorted(name for name in previous.keys() | current.keys()
                     if previous.get(name) != current.get(name))
    for name in changed:
        if name not in current or (name not in RELEASE_FILES and
                                   not (name.startswith('docs/') and name.endswith('.md'))):
            raise ValueError(f'Rebuild the RC and distribution for changed input: {name}')
    return changed


def package(rc, distribution, output, root=ROOT):
    output = output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    binding = unpack_distribution(distribution, output / 'accepted')
    validated = validate_rc(rc, binding['policy'])
    if binding['source_identity'] != validated['source_identity']:
        raise ValueError('RC and distribution have different sources')
    policy = json.loads((root / 'scripts/release-policy.json').read_text())
    version = validated['version']
    if (version != policy['product_version'] or policy['target'] != binding['policy']['target']
            or policy['license_candidate']['spdx'] != 'Apache-2.0'
            or policy['public_channel_candidate']['name'] != 'controlled_github_release'
            or policy['public_channel_candidate']['signature_required'] is not True
            or any(policy[key]['status'] != 'accepted_by_maintainer'
                   for key in ('license_candidate', 'msrv_candidate', 'public_channel_candidate'))):
        raise ValueError('Release policy does not match accepted distribution')
    source = output / 'source'
    entries = export_source(root, root / 'scripts/rc-source-files.txt', source)
    changed = validate_changes(validated['source_entries'], entries)
    identity = hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest()
    report = {
        'format': 'omega-release-package-v1', 'version': version,
        'environment': policy['target'], 'source_identity': identity,
        'accepted_source_identity': binding['source_identity'], 'changed_files': changed,
        'rc_report': fingerprint(rc / 'report.json'), 'dist_report': binding['distribution_report'],
        'accepted_archives': binding['packages'], 'programs': {}, 'packages': {},
    }
    files = {f"source/{item['path']}": (source / item['path'], item, False) for item in entries}
    binaries = {name: files['source/' + name] for name in ('LICENSE', 'THIRD-PARTY-NOTICES.txt')}
    for name in TOOLS:
        program = checked_file(binding['binaries'], name)
        expected = validated['artifacts'][name]
        if fingerprint(program) != {key: expected[key] for key in ('sha256', 'bytes')}:
            raise ValueError(f'Program differs from RC: {name}')
        binaries['bin/' + name] = (program, expected, True)
        report['programs'][name] = fingerprint(program)
    packages = output / 'packages'
    packages.mkdir()
    for kind, contents in [('source', files), ('binaries', binaries)]:
        info = {
            'format': 'omega-release-build-v1', 'package_kind': kind, 'version': version,
            'target': policy['target'], 'tools': validated['tools'], 'source_identity': identity,
            'accepted_source_identity': binding['source_identity'], 'source_files': len(entries),
            'license': policy['license_candidate']['spdx'], 'msrv': policy['msrv_candidate']['version'],
            'channel': policy['public_channel_candidate']['name'],
        }
        instructions = ('Run sh source/scripts/release-check.sh with cached Cargo dependencies.\n'
                        'See source/LICENSE and source/THIRD-PARTY-NOTICES.txt.\n'
                        if kind == 'source' else
                        'Run ./bin/omega --help, ./bin/omega-acp --help, ./bin/omega-tui --demo '
                        'or ./bin/omega-evals.\nSee LICENSE and THIRD-PARTY-NOTICES.txt.\n')
        guide = (f'# Omega {version} for Linux x86_64\n\n'
                 f'https://github.com/zhubby/Omega/releases/tag/v{version}\n\n'
                 'Verify both archives using the release signature and a trusted public key.\n'
                 + instructions + 'Back up your database before upgrading. Runtime data is plaintext.\n')
        contents['BUILD-INFO.json'] = (json_bytes(info), None, False)
        contents['GUIDE.md'] = (guide.encode(), None, False)
        result = write_bundle(packages / binding['packages'][kind]['name'], kind, contents)
        unpack_bundle(result, output / 'unpacked' / kind)
        report['packages'][kind] = result
    report.update(status='passed', finished_at=datetime.now(timezone.utc).isoformat())
    save_report(output / 'report.json', report)
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ('rc', 'distribution', 'output'):
        parser.add_argument('--' + option, type=Path, required=True)
    args = parser.parse_args()
    package(args.rc, args.distribution, args.output)
    print(args.output / 'report.json')
