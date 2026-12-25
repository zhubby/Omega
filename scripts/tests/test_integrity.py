import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from integrity import verify, manifest


class Integrity(unittest.TestCase):
    def test_signature_binds_both_archives_and_version(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            (base / 'packages').mkdir()
            for label in ('linux-x86_64', 'source'):
                path = base / 'packages' / f'omega-1.14.0-{label}.tar.gz'
                path.write_bytes(label.encode())
            data = manifest(base / 'packages')
            self.assertEqual(len(json.loads(data)['archives']), 2)
            private, public, sig = [base / name for name in ('private', 'public', 'sig')]
            subprocess.run(['openssl', 'genrsa', '-out', private, '2048'], check=True, capture_output=True)
            subprocess.run(['openssl', 'rsa', '-in', private, '-pubout', '-out', public], check=True, capture_output=True)
            subprocess.run(['openssl', 'dgst', '-sha256', '-sign', private, '-out', sig], input=data, check=True)
            verify(base / 'packages', public, sig)
            path.write_bytes(b'tamper')
            with self.assertRaises(ValueError):
                verify(base / 'packages', public, sig)
            path.unlink()
            with self.assertRaises(ValueError):
                manifest(base / 'packages')
