"""Inspect and pin offline extensions, then generate a host-owned --extensions file."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import tempfile
import uuid


MANIFEST = 'omega-extension.json'
MAX_JSON = 1024 * 1024
MAX_PACKAGE = 64 * MAX_JSON
ID = r'[a-zA-Z0-9-]{1,24}'
HASH = r'[0-9a-f]{64}'
COMMIT = r'[0-9a-f]{40}(?:[0-9a-f]{24})?'


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def encode(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False) + '\n').encode()


def unique(pairs):
    result = dict(pairs)
    check(len(result) == len(pairs), 'Duplicate JSON keys')
    return result


def parse(data):
    check(len(data) <= MAX_JSON, 'JSON exceeds 1 MiB')
    return json.loads(data.decode(), object_pairs_hook=unique)


def path_parts(name):
    path = PurePosixPath(name)
    check(path.parts and not path.is_absolute() and path.as_posix() == name
          and all(re.fullmatch(r'[a-zA-Z0-9_-][a-zA-Z0-9_.-]*', x) for x in path.parts),
          'Expected a relative package path without links or hidden components')
    return path.parts


def read_local(root, name, limit):
    path = root
    for part in path_parts(name):
        path = path / part
        check(not path.is_symlink(), f'Link in package path {name}')
    check(path.is_file(), f'Missing regular file {name}')
    with path.open('rb') as f:
        data = f.read(limit + 1)
    check(len(data) <= limit, 'Package exceeds size limit')
    return data, bool(path.stat().st_mode & 0o111)


def read_git(root, commit, name, limit):
    # Read only the pinned objects, without checkout, filters or working tree edits.
    def git(*args):
        return subprocess.check_output(
            ['git', '--no-replace-objects', '-C', root, *args], timeout=30,
            env={'PATH': os.environ['PATH'], 'GIT_CONFIG_NOSYSTEM': '1',
                 'GIT_CONFIG_GLOBAL': os.devnull, 'GIT_NO_LAZY_FETCH': '1',
                 'GIT_ALLOW_PROTOCOL': '', 'GIT_TERMINAL_PROMPT': '0'})

    path_parts(name)
    check(re.fullmatch(COMMIT, commit), 'A full commit identifier is required')
    check(git('cat-file', '-t', commit).strip() == b'commit', 'Expected a Git commit')
    check(not git('rev-parse', '--show-prefix').strip(), 'Select the repository root')
    info = git('ls-tree', '-z', commit, '--', name)
    check(info.endswith(b'\t' + name.encode() + b'\0'), f'Missing file {name}')
    mode, kind, oid = info.split(b'\t')[0].split()
    check(kind == b'blob' and mode in (b'100644', b'100755'), 'Expected a regular Git file')
    check(int(git('cat-file', '-s', oid)) <= limit, 'Package exceeds size limit')
    return git('cat-file', 'blob', oid), mode == b'100755'


def check_extension(plugin):
    check(set(plugin) <= {'namespace', 'program', 'args', 'tools', 'timeout_seconds',
                          'protocol', 'lifecycle', 'allow_tools', 'commands', 'status'},
          'Unknown extension field')
    check(re.fullmatch(ID, plugin['namespace']), 'Invalid namespace')
    args = plugin.get('args', [])
    check(isinstance(args, list) and all(isinstance(x, str) and '\0' not in x for x in args),
          'Expected a list of arguments')
    timeout = plugin.get('timeout_seconds', 30)
    check(type(timeout) is int and 1 <= timeout <= 300, 'Invalid timeout')
    check(type(plugin.get('lifecycle', False)) is bool, 'Invalid lifecycle option')
    protocol = plugin.get('protocol', 1)
    check(type(protocol) is int and protocol in (1, 2), 'Unknown extension protocol')
    check(protocol == 2 or not {'commands', 'status', 'allow_tools'}.intersection(plugin),
          'Commands, status and allow_tools require extension protocol 2')
    allowed = plugin.get('allow_tools', [])
    check(isinstance(allowed, list) and all(isinstance(x, str) for x in allowed), 'Invalid allow_tools')
    for key in ['tools', 'commands']:
        items = plugin['tools'] if key == 'tools' else plugin.get('commands', [])
        check(isinstance(items, list) and len(items) <= 32
              and len({x['name'] for x in items}) == len(items)
              and all(re.fullmatch(ID, x['name']) for x in items), f'Invalid {key}')
    for tool in plugin['tools']:
        check(set(tool) == {'name', 'schema'} and isinstance(tool['schema'], dict), 'Invalid tool')
    for command in plugin.get('commands', []):
        template = command['template']
        check(set(command) <= {'name', 'template', 'shortcut'}
              and (command.get('shortcut') is None or re.fullmatch(r'alt\+[a-z]', command['shortcut']))
              and 0 < len(template.encode()) <= 8192 and template.count('{{input}}') <= 1
              and all(c.isprintable() or c == '\n' for c in template), 'Invalid UI command')
    status = plugin.get('status', '')
    check(len(status.encode()) <= 128 and all(c.isprintable() for c in status), 'Invalid status')


def inspect(directory, commit=None):
    directory = directory.resolve(strict=True)
    check(directory.is_dir(), 'Expected a source directory')
    read = read_local if commit is None else lambda root, name, n: read_git(root, commit, name, n)
    raw, executable = read(directory, MANIFEST, MAX_JSON)
    metadata = parse(raw)
    check(set(metadata) <= {'extension', 'version', 'permissions', 'files'}, 'Unknown package field')
    check(re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', metadata['version']), 'Invalid package version')
    permissions = metadata['permissions']
    check(isinstance(permissions, list) and len(set(permissions)) == len(permissions)
          and set(permissions) <= {'read', 'write', 'network', 'secret', 'destructive', 'process'},
          'Unknown package permission')
    plugin = metadata['extension']
    check_extension(plugin)
    program = plugin['program']
    extra = metadata.get('files', [])
    check(isinstance(extra, list) and len(extra) <= 128, 'Expected at most 128 additional files')
    files = {MANIFEST: (raw, executable)}
    remaining = MAX_PACKAGE - len(raw)
    for name in [program, *extra]:
        check(name not in files, 'Duplicate package file')
        files[name] = read(directory, name, remaining)
        remaining -= len(files[name][0])
    check(files[program][1], 'Extension program must be executable')
    hashes = {path: [hashlib.sha256(data).hexdigest(), mode] for path, (data, mode) in files.items()}
    digest = hashlib.sha256(encode(hashes)).hexdigest()
    entry = {'namespace': plugin['namespace'], 'version': metadata['version'], 'sha256': digest,
             'source': str(directory), 'commit': commit, 'permissions': permissions}
    return entry, plugin, files


def private_directory(path):
    path.mkdir(parents=True, mode=0o700, exist_ok=True)
    meta = path.lstat()
    check(stat.S_ISDIR(meta.st_mode) and meta.st_uid == os.getuid() and not meta.st_mode & 0o022,
          'Select a dedicated, user-owned directory')


def store(prefix, entry, files):
    root = prefix / 'objects'
    dest = root / entry['sha256']
    check(not dest.is_symlink(), 'Invalid cache directory')
    if dest.exists():
        return
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        package = Path(tmp) / 'package'
        for name, (data, executable) in files.items():
            path = package / name
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open('xb') as out:
                out.write(data)
            path.chmod(0o500 if executable else 0o400)
        package.rename(dest)


def verify_entry(root, name, entry):
    check(re.fullmatch(HASH, entry['sha256']) and name == entry['namespace'], 'Invalid package lock')
    check(Path(entry['source']).is_absolute() and
          (entry['commit'] is None or re.fullmatch(COMMIT, entry['commit'])), 'Invalid locked source')
    directory = root / 'objects' / entry['sha256']
    check(not directory.is_symlink(), 'Symlinked package cache')
    actual, plugin, files = inspect(directory)
    actual.update(source=entry['source'], commit=entry['commit'])
    check(actual == entry, f'Package verification failed for {name}')
    paths = {p.relative_to(directory).as_posix() for p in directory.rglob('*')
             if p.is_symlink() or not p.is_dir()}
    check(paths == set(files), f'Unexpected file in {name}')
    return plugin | {'program': str(directory / plugin['program'])}


def configuration(root, state, verify_all=False):
    plugins = []
    shortcuts = set()
    for name, item in sorted(state.items()):
        check(set(item) == {'selected', 'previous', 'enabled'} and type(item['enabled']) is bool,
              'Invalid package selection')
        if verify_all and item['previous'] is not None:
            verify_entry(root, name, item['previous'])
        if not item['enabled'] and not verify_all:
            continue
        plugin = verify_entry(root, name, item['selected'])
        if item['enabled']:
            for cmd in plugin.get('commands', []):
                key = cmd.get('shortcut')
                if key is not None:
                    check(key not in shortcuts, f'Shortcut conflict {key}')
                    shortcuts.add(key)
            plugins.append(plugin)
    data = encode({'extensions': plugins})
    check(len(plugins) <= 16 and len(data) <= MAX_JSON, 'Extension configuration too large')
    return data


def publish(root, state):
    settings = configuration(root, state)
    lock = encode(state)
    check(len(lock) <= MAX_JSON, 'Package lock exceeds 1 MiB')
    # The active lock and its generated host configuration change together.
    dest = root / 'profiles' / uuid.uuid4().hex
    dest.mkdir(mode=0o700)
    (dest / 'lock.json').write_bytes(lock)
    (dest / 'extensions.json').write_bytes(settings)
    link = root / f'.current-{dest.name}'
    link.symlink_to(Path('profiles') / dest.name)
    try:
        os.replace(link, root / 'current')
    finally:
        link.unlink(missing_ok=True)


def operate(root, args):
    current = root / 'current'
    state = {}
    if current.is_symlink():
        check(re.fullmatch('profiles/[0-9a-f]{32}', os.readlink(current))
              and not (root / os.readlink(current)).is_symlink(), 'Unrecognized profile link')
        state = parse(read_local(current, 'lock.json', MAX_JSON)[0])
    else:
        check(not current.exists(), 'Refusing to overwrite an unrelated file')
    action = args.action
    if action == 'verify':
        expected = configuration(root, state, verify_all=True)
        check(read_local(current, 'extensions.json', MAX_JSON)[0] == expected,
              'Host configuration differs from lock')
    elif action == 'restore':
        with args.lock.open('rb') as f:
            raw = f.read(MAX_JSON + 1)
        check(hashlib.sha256(raw).hexdigest() == args.sha256, 'Lock digest mismatch')
        state = parse(raw)
        configuration(root, state, verify_all=True)
    elif action in ('install', 'upgrade'):
        entry, _, files = inspect(args.source, args.commit)
        check(entry['sha256'] == args.sha256, 'Package digest mismatch')
        name = entry['namespace']
        prior = state.get(name)
        if action == 'install':
            check(not prior, 'Already installed, use upgrade')
        else:
            check(prior and args.name == name, 'Upgrade requires the same installed namespace')
            previous = prior['selected']
            version = tuple(map(int, entry['version'].split('.')))
            check(version > tuple(map(int, previous['version'].split('.'))),
                  'Upgrade requires a newer version')
        store(root, entry, files)
        verify_entry(root, name, entry)
        state[name] = {'enabled': prior is None or prior['enabled'], 'selected': entry,
                       'previous': prior and prior['selected']}
    elif action != 'list':
        check(args.name in state, 'Unknown package')
        item = state[args.name]
        if action == 'rollback':
            check(item['previous'], 'No previous version')
            verify_entry(root, args.name, item['previous'])
            item['selected'], item['previous'] = item['previous'], item['selected']
        elif action == 'remove':
            del state[args.name]
        else:
            item['enabled'] = action == 'enable'
    if action not in ('list', 'verify'):
        publish(root, state)
    return {name: item['selected'] | {'enabled': item['enabled']} for name, item in state.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prefix', type=Path, required=True, help='Dedicated extension directory')
    commands = parser.add_subparsers(dest='action', required=True)
    for name in ['inspect', 'install', 'upgrade', 'list', 'verify', 'disable', 'enable',
                 'remove', 'rollback', 'restore']:
        cmd = commands.add_parser(name)
        if name in ('disable', 'enable', 'remove', 'rollback', 'upgrade'):
            cmd.add_argument('name')
        if name in ('inspect', 'install', 'upgrade'):
            cmd.add_argument('source', type=Path)
            cmd.add_argument('--commit', help='Full Git commit ID in the local source repository')
        if name == 'restore':
            cmd.add_argument('lock', type=Path)
        if name in ('install', 'upgrade', 'restore'):
            cmd.add_argument('--sha256', required=True, help='Reviewed package or lock digest')
    args = parser.parse_args()
    try:
        if args.action == 'inspect':
            entry, plugin, _ = inspect(args.source, args.commit)
            print(json.dumps(entry | {'extension': plugin}))
            return
        root = args.prefix.expanduser().absolute()
        private_directory(root)
        lock = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX)
            for d in ('objects', 'profiles'):
                private_directory(root / d)
            print(json.dumps(operate(root, args), sort_keys=True))
        finally:
            os.close(lock)
    except (ValueError, KeyError, AttributeError, OSError, TypeError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == '__main__':
    main()
