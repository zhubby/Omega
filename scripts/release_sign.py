"""Create and verify an authenticated Omega delivery signature envelope.

The private key is always supplied by the release operator.  This module does
not read keys from the repository, generate a release key implicitly, or
upload anything.  RSA-PSS with SHA-256 is used because it is available in the
system OpenSSL used by the Linux delivery process and has an explicit padding
mode in both signing and verification commands.
"""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import os
import stat
import subprocess
import sys
import tempfile

from integrity import manifest


FORMAT = "omega-release-signature-v2"
ALGORITHM = "RSA-PSS-SHA256"
MAX_SIGNATURE_BYTES = 16 * 1024


def _run(command, *, data=None):
    try:
        result = subprocess.run(command, input=data, capture_output=True,
                                check=True, timeout=20)
    except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
        raise ValueError(f"OpenSSL operation failed: {error}") from error
    return result.stdout


def public_der(public_key):
    path = Path(public_key)
    if path.is_symlink() or not path.is_file() or path.stat().st_size > 16 * 1024:
        raise ValueError("invalid public key file")
    return _run(["openssl", "pkey", "-pubin", "-in", str(path), "-outform", "DER"])


def key_id(public_key):
    return "sha256:" + hashlib.sha256(public_der(public_key)).hexdigest()


def private_public_der(private_key):
    key = Path(private_key)
    if (key.is_symlink() or not key.is_file() or key.stat().st_size > 32 * 1024
            or stat.S_IMODE(key.stat().st_mode) & 0o077):
        raise ValueError("invalid private key file")
    return _run(["openssl", "pkey", "-in", str(key), "-pubout", "-outform", "DER"])


def _signature(manifest_bytes, private_key):
    key = Path(private_key)
    if (key.is_symlink() or not key.is_file() or key.stat().st_size > 32 * 1024
            or stat.S_IMODE(key.stat().st_mode) & 0o077):
        raise ValueError("invalid private key file")
    return _run([
        "openssl", "dgst", "-sha256", "-sign", str(key),
        "-sigopt", "rsa_padding_mode:pss",
        "-sigopt", "rsa_pss_saltlen:-1",
    ], data=manifest_bytes)


def _verify(manifest_bytes, signature, public_key):
    if len(signature) == 0 or len(signature) > MAX_SIGNATURE_BYTES:
        raise ValueError("invalid signature size")
    key = Path(public_key)
    if key.is_symlink() or not key.is_file():
        raise ValueError("invalid public key file")
    with tempfile.TemporaryDirectory() as temporary:
        signature_path = Path(temporary) / "signature.bin"
        signature_path.write_bytes(signature)
        try:
            _run([
                "openssl", "dgst", "-sha256", "-verify", str(key),
                "-signature", str(signature_path),
                "-sigopt", "rsa_padding_mode:pss",
                "-sigopt", "rsa_pss_saltlen:-1",
            ], data=manifest_bytes)
        except ValueError as error:
            raise ValueError("release signature verification failed") from error


def create_signature(packages, private_key, public_key):
    if private_public_der(private_key) != public_der(public_key):
        raise ValueError("private and public release keys do not match")
    data = manifest(Path(packages))
    signature = _signature(data, private_key)
    if len(signature) > MAX_SIGNATURE_BYTES:
        raise ValueError("signature is unexpectedly large")
    public_fingerprint = key_id(public_key)
    return {
        "format": FORMAT,
        "algorithm": ALGORITHM,
        "key_id": public_fingerprint,
        "manifest_sha256": hashlib.sha256(data).hexdigest(),
        "manifest": json.loads(data),
        "signature_base64": base64.b64encode(signature).decode("ascii"),
    }


def write_signature(path, envelope):
    destination = Path(path)
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"refusing to overwrite signature: {destination}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f".{destination.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(envelope, ensure_ascii=False, indent=2,
                                    sort_keys=True) + "\n")
    temporary.chmod(0o644)
    temporary.replace(destination)


def read_signature(path):
    source = Path(path)
    if source.is_symlink() or not source.is_file() or source.stat().st_size > 128 * 1024:
        raise ValueError("invalid signature envelope")
    try:
        envelope = json.loads(source.read_text())
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError("invalid signature envelope") from error
    required = {"format", "algorithm", "key_id", "manifest_sha256", "manifest",
                "signature_base64"}
    if (not isinstance(envelope, dict) or set(envelope) != required
            or envelope["format"] != FORMAT or envelope["algorithm"] != ALGORITHM
            or not isinstance(envelope["key_id"], str)
            or not isinstance(envelope["manifest_sha256"], str)
            or not isinstance(envelope["manifest"], dict)
            or not isinstance(envelope["signature_base64"], str)):
        raise ValueError("invalid signature envelope")
    try:
        signature = base64.b64decode(envelope["signature_base64"], validate=True)
    except (ValueError, TypeError) as error:
        raise ValueError("invalid signature encoding") from error
    if len(signature) == 0 or len(signature) > MAX_SIGNATURE_BYTES:
        raise ValueError("invalid signature size")
    return envelope, signature


def verify_signature(packages, signature_path, public_key):
    envelope, signature = read_signature(signature_path)
    data = manifest(Path(packages))
    expected_manifest = json.loads(data)
    if (envelope["manifest"] != expected_manifest
            or envelope["manifest_sha256"] != hashlib.sha256(data).hexdigest()
            or envelope["key_id"] != key_id(public_key)):
        raise ValueError("signature envelope does not match packages or trusted key")
    _verify(data, signature, public_key)
    return envelope


def generate_keypair(private_key, public_key):
    private = Path(private_key)
    public = Path(public_key)
    if private.exists() or public.exists() or private.is_symlink() or public.is_symlink():
        raise ValueError("refusing to overwrite an existing release key")
    private.parent.mkdir(parents=True, exist_ok=True)
    public.parent.mkdir(parents=True, exist_ok=True)
    try:
        _run(["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt",
              "rsa_keygen_bits:3072", "-out", str(private)])
        private.chmod(0o600)
        _run(["openssl", "pkey", "-in", str(private), "-pubout", "-out", str(public)])
        public.chmod(0o644)
    except Exception:
        private.unlink(missing_ok=True)
        public.unlink(missing_ok=True)
        raise
    return key_id(public)


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    key_parser = subparsers.add_parser("keygen", help="generate an operator-held RSA key pair")
    key_parser.add_argument("--private-key", type=Path, required=True)
    key_parser.add_argument("--public-key", type=Path, required=True)

    sign_parser = subparsers.add_parser("sign", help="sign the canonical package manifest")
    sign_parser.add_argument("packages", type=Path)
    sign_parser.add_argument("--private-key", type=Path, required=True)
    sign_parser.add_argument("--public-key", type=Path, required=True)
    sign_parser.add_argument("--output", type=Path, required=True)

    verify_parser = subparsers.add_parser("verify", help="verify a signature with a trusted public key")
    verify_parser.add_argument("packages", type=Path)
    verify_parser.add_argument("--public-key", type=Path, required=True)
    verify_parser.add_argument("--signature", type=Path, required=True)

    try:
        options = parser.parse_args(arguments)
        if options.command == "keygen":
            print(generate_keypair(options.private_key, options.public_key))
        elif options.command == "sign":
            write_signature(options.output,
                            create_signature(options.packages, options.private_key,
                                             options.public_key))
            print(f"signed {options.output}")
        else:
            envelope = verify_signature(options.packages, options.signature, options.public_key)
            print(f"verified {envelope['key_id']}")
        return 0
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
