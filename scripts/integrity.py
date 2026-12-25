"""Emit a canonical two-archive manifest or check an operator's detached RSA signature."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

from rc_support import fingerprint


def manifest(directory):
    archives = {}
    version = None
    for path in sorted(directory.iterdir()):
        match = re.fullmatch(r'omega-([0-9]+\.[0-9]+\.[0-9]+)-(source|linux-x86_64|darwin-arm64)\.tar\.gz', path.name)
        if (not match or path.is_symlink() or not path.is_file()
                or version not in (None, match[1]) or path.stat().st_size > 264 * 1024 * 1024):
            raise ValueError('Unexpected delivery file')
        version = match[1]
        archives[path.name] = fingerprint(path)
    if len(archives) != 2 or f'omega-{version}-source.tar.gz' not in archives:
        raise ValueError('Expected source and one native binary archive')
    document = dict(format='omega-signature-v1', archives=archives, version=version)
    return (json.dumps(document, sort_keys=True, separators=(',', ':')) + '\n').encode('ascii')


def verify(directory, public_key, signature):
    result = subprocess.run(['openssl', 'dgst', '-sha256', '-verify', public_key.absolute(),
                             '-signature', signature.absolute()], input=manifest(directory),
                            capture_output=True, timeout=15)
    if result.returncode:
        raise ValueError('Archive signature verification failed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('packages', type=Path)
    parser.add_argument('--public-key', type=Path, help='Trusted PEM file from a separate channel')
    parser.add_argument('--signature', type=Path)
    opts = parser.parse_args()
    if bool(opts.public_key) != bool(opts.signature):
        parser.error('Provide both a public key and a detached signature')
    try:
        if opts.signature:
            verify(opts.packages, opts.public_key, opts.signature)
            print('Archive signature verified')
        else:
            sys.stdout.buffer.write(manifest(opts.packages))
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f'{error}\n')


if __name__ == '__main__':
    main()
