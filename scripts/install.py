"""Build or select a verified local Omega toolchain in a dedicated user prefix."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import uuid


TOOLS = ('omega',)
LEGACY_TOOLS = ('omega', 'omega-acp', 'omega-tui', 'omega-evals')
BUILD_ARGS = ['-p', 'omega-cli']
ROOT = Path(__file__).resolve().parents[1]


def digest(path):
    if path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
        raise ValueError(f'Expected a regular executable at {path}')
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').hexdigest()


def verify(directory):
    if directory.is_symlink():
        raise ValueError('Release directory must be local')
    expected = json.loads((directory / 'checksums.json').read_text())
    # Rollback must verify every executable from a pre-unification release.
    tools = LEGACY_TOOLS if (directory / 'omega-tui').exists() else TOOLS
    actual = {name: digest(directory / name) for name in tools}
    if actual != expected:
        raise ValueError('Checksum mismatch')
    return actual


def select(prefix, version):
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', version):
        raise ValueError('Expected a numeric release version')
    if (prefix / 'versions').is_symlink():
        raise ValueError('Refusing a symlinked versions directory')
    release = prefix / 'versions' / version
    verify(release)
    current = prefix / 'bin'
    if current.is_symlink():
        if not re.fullmatch(r'versions/[0-9]+\.[0-9]+\.[0-9]+', os.readlink(current)):
            raise ValueError('Refusing to replace an unrelated link')
    elif current.exists():
        raise ValueError('Use a dedicated Omega prefix')
    temporary = prefix / f'.switch-{uuid.uuid4().hex}'
    temporary.symlink_to(Path('versions') / version, target_is_directory=True)
    try:
        os.replace(temporary, current)
    finally:
        temporary.unlink(missing_ok=True)


def install(prefix, binaries, version, *, legacy=False):
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', version):
        raise ValueError('Expected a numeric release version')
    versions = prefix / 'versions'
    if versions.is_symlink():
        raise ValueError('Refusing a symlinked versions directory')
    versions.mkdir(exist_ok=True)
    release = versions / version
    tools = LEGACY_TOOLS if legacy else TOOLS
    hashes = {name: digest(binaries / name) for name in tools}
    if release.exists():
        if hashes != verify(release):
            raise ValueError('Different binaries already installed for this version')
    else:
        with tempfile.TemporaryDirectory(dir=versions) as tmp:
            staged = Path(tmp) / 'release'
            staged.mkdir()
            for name in tools:
                shutil.copyfile(binaries / name, staged / name)
                (staged / name).chmod(0o755)
            (staged / 'checksums.json').write_text(json.dumps(hashes, indent=2) + '\n')
            verify(staged)
            staged.rename(release)
    select(prefix, version)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prefix', type=Path, required=True, help='Private, dedicated Omega directory')
    parser.add_argument('--use', help='Switch to a previously installed version, verifying hashes first')
    options = parser.parse_args()
    prefix = options.prefix.expanduser().absolute()
    prefix.mkdir(parents=True, exist_ok=True, mode=0o700)
    if prefix.is_symlink() or prefix.stat().st_uid != os.getuid() or prefix.stat().st_mode & 0o022:
        parser.error('Use a private directory owned by the current user')
    lock = os.open(prefix, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if options.use:
            select(prefix, options.use)
        else:
            version = tomllib.loads((ROOT / 'Cargo.toml').read_text())['workspace']['package']['version']
            subprocess.run(['cargo', 'build', '--offline', '--locked', '--release',
                            *BUILD_ARGS],
                           cwd=ROOT, check=True)
            metadata = subprocess.check_output(['cargo', 'metadata', '--locked', '--offline',
                                                '--format-version', '1', '--no-deps'], cwd=ROOT)
            install(prefix, Path(json.loads(metadata)['target_directory']) / 'release', version)
        print(prefix / 'bin')
    finally:
        os.close(lock)


if __name__ == '__main__':
    main()
