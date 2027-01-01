#!/usr/bin/env python3
"""Sign latest.json with the release Ed25519 key and verify it against the committed public keys.

The signed message is MANIFEST_SIGNATURE_CONTEXT || latest.json bytes, matching
`crates/iris-updater/src/signature.rs`. The base64 signature is written next to
the manifest as `latest.json.sig`.

Key handling:
- The PEM private key comes from an environment variable (default `IRIS_UPDATE_SIGNING_KEY`).
- No private key and no committed public key: skip with a warning (clients stay notify-only).
- Exactly one of the two configured: fail, so a half-finished key setup cannot ship silently.
- The signature must verify against at least one committed public key.
"""
import argparse
import base64
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True

MANIFEST_SIGNATURE_CONTEXT = b"iris-update-manifest-v1\0"
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
ROOT = Path(__file__).resolve().parents[2]
DEFAULT_PUBLIC_KEYS = ROOT / "crates/iris-updater/update-signing.pub"


def parse_public_keys(text: str) -> list[bytes]:
    keys = []
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        key = base64.b64decode(line, validate=True)
        if len(key) != 32:
            raise ValueError(f"public key on line {number} is {len(key)} bytes, expected 32")
        keys.append(key)
    return keys


def _openssl(openssl: str, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run([openssl, *args], capture_output=True, check=False)


def verify_manifest_signature(
    manifest_bytes: bytes,
    signature_file_bytes: bytes,
    public_keys: list[bytes],
    openssl: str = "openssl",
) -> bool:
    return verify_ed25519(MANIFEST_SIGNATURE_CONTEXT + manifest_bytes, signature_file_bytes, public_keys, openssl)


def verify_ed25519(
    signed_bytes: bytes,
    signature_file_bytes: bytes,
    public_keys: list[bytes],
    openssl: str,
) -> bool:
    """Verify the exact protocol message using a detached base64-encoded signature."""
    if not public_keys or len(signature_file_bytes) > 1024:
        return False
    try:
        signature = base64.b64decode(signature_file_bytes.decode("utf-8").strip(), validate=True)
    except (UnicodeDecodeError, ValueError):
        return False
    if len(signature) != 64:
        return False
    with tempfile.TemporaryDirectory() as directory:
        tmp = Path(directory)
        message = tmp / "message.bin"
        message.write_bytes(signed_bytes)
        sig_file = tmp / "message.sig"
        sig_file.write_bytes(signature)
        for index, key in enumerate(public_keys):
            pub_file = tmp / f"pub{index}.der"
            pub_file.write_bytes(ED25519_SPKI_PREFIX + key)
            verified = _openssl(
                openssl, "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                "-inkey", str(pub_file), "-in", str(message), "-sigfile", str(sig_file),
            )
            if verified.returncode == 0:
                return True
    return False


def sign_manifest(manifest: Path, private_key_pem: str, public_keys: list[bytes], openssl: str = "openssl") -> bytes:
    with tempfile.TemporaryDirectory() as directory:
        tmp = Path(directory)
        manifest_bytes = manifest.read_bytes()
        message = tmp / "message.bin"
        message.write_bytes(MANIFEST_SIGNATURE_CONTEXT + manifest_bytes)
        key_file = tmp / "signing.pem"
        fd = os.open(key_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(private_key_pem.strip() + "\n")
        sig_file = tmp / "message.sig"
        try:
            signed = _openssl(openssl, "pkeyutl", "-sign", "-rawin", "-inkey", str(key_file), "-in", str(message), "-out", str(sig_file))
        finally:
            key_file.unlink(missing_ok=True)
        if signed.returncode != 0:
            raise RuntimeError("openssl failed to sign latest.json: " + signed.stderr.decode(errors="replace").strip())
        signature = sig_file.read_bytes()
        if len(signature) != 64:
            raise RuntimeError(f"unexpected Ed25519 signature length {len(signature)}")
        encoded = base64.b64encode(signature) + b"\n"
        if verify_manifest_signature(manifest_bytes, encoded, public_keys, openssl):
            return encoded
    raise RuntimeError("signing key does not match any public key in update-signing.pub")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--public-keys", type=Path, default=DEFAULT_PUBLIC_KEYS)
    parser.add_argument("--key-env", default="IRIS_UPDATE_SIGNING_KEY")
    parser.add_argument("--openssl", default="openssl")
    args = parser.parse_args(argv)

    public_keys = parse_public_keys(args.public_keys.read_text(encoding="utf-8"))
    private_key = os.environ.get(args.key_env, "")
    if not private_key.strip():
        if public_keys:
            print(f"error: {args.public_keys.name} lists signing keys but {args.key_env} is empty", file=sys.stderr)
            return 1
        print(f"warning: {args.key_env} not configured; latest.json is unsigned and clients will not auto-install")
        return 0
    if not public_keys:
        print(f"error: {args.key_env} is set but {args.public_keys.name} has no public key", file=sys.stderr)
        return 1

    output = args.output or args.manifest.with_name(args.manifest.name + ".sig")
    output.write_bytes(sign_manifest(args.manifest, private_key, public_keys, args.openssl))
    print(f"signed {args.manifest.name} -> {output.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
