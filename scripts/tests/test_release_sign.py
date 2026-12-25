import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_sign import (create_signature, generate_keypair, read_signature,
                          verify_signature, write_signature)


class ReleaseSigning(unittest.TestCase):
    def make_packages(self, root):
        packages = root / "packages"
        packages.mkdir()
        (packages / "omega-1.14.0-linux-x86_64.tar.gz").write_bytes(b"binary")
        (packages / "omega-1.14.0-source.tar.gz").write_bytes(b"source")
        return packages

    def test_rsa_pss_envelope_binds_packages_and_key(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            packages = self.make_packages(root)
            private, public = root / "private.pem", root / "public.pem"
            self.assertTrue(generate_keypair(private, public).startswith("sha256:"))
            envelope = create_signature(packages, private, public)
            output = root / "release.sig.json"
            write_signature(output, envelope)
            self.assertEqual(verify_signature(packages, output, public), envelope)
            (packages / "omega-1.14.0-linux-x86_64.tar.gz").write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "does not match"):
                verify_signature(packages, output, public)

    def test_mismatched_key_and_overwrite_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            packages = self.make_packages(root)
            private, public = root / "private.pem", root / "public.pem"
            other_private, other_public = root / "other-private.pem", root / "other-public.pem"
            generate_keypair(private, public)
            generate_keypair(other_private, other_public)
            with self.assertRaisesRegex(ValueError, "do not match"):
                create_signature(packages, private, other_public)
            output = root / "release.sig.json"
            write_signature(output, create_signature(packages, private, public))
            with self.assertRaisesRegex(ValueError, "refusing to overwrite"):
                write_signature(output, create_signature(packages, private, public))

    def test_cli_rejects_tampering(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            packages = self.make_packages(root)
            private, public, signature = root / "private.pem", root / "public.pem", root / "sig.json"
            script = Path(__file__).resolve().parents[1] / "release_sign.py"
            subprocess.run([sys.executable, str(script), "keygen",
                            "--private-key", str(private), "--public-key", str(public)], check=True,
                           capture_output=True)
            subprocess.run([sys.executable, str(script), "sign", str(packages),
                            "--private-key", str(private), "--public-key", str(public),
                            "--output", str(signature)], check=True, capture_output=True)
            result = subprocess.run([sys.executable, str(script), "verify", str(packages),
                                     "--public-key", str(public), "--signature", str(signature)],
                                    check=True, capture_output=True)
            self.assertIn(b"verified", result.stdout)
            envelope = json.loads(signature.read_text())
            envelope["signature_base64"] = "AA=="
            signature.write_text(json.dumps(envelope))
            result = subprocess.run([sys.executable, str(script), "verify", str(packages),
                                     "--public-key", str(public), "--signature", str(signature)],
                                    capture_output=True)
            self.assertEqual(result.returncode, 1)
