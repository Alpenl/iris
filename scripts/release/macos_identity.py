"""Optional, pinned macOS signing identity for Keychain continuity across local builds."""

import base64
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import re
import secrets
import ssl
import subprocess
import tempfile
import time

ENV_NAMES = ("IRIS_MAC_CONTINUITY_P12_BASE64", "IRIS_MAC_CONTINUITY_PASSWORD",
             "IRIS_MAC_CONTINUITY_SHA256")
_SECURITY = "/usr/bin/security"
_CODESIGN = "/usr/bin/codesign"
_IDENTIFIER = "io.github.alpenl.iris"


def _run(tool, operation, *args, data=b""):
    # security takes passwords as arguments. Never log argv, output or chained exceptions.
    try:
        result = subprocess.run([tool, operation, *map(str, args)], input=data,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60,
                                env={"LC_ALL": "C", "PATH": "/usr/bin:/bin"})
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    else:
        if result.returncode == 0:
            return result.stdout
    raise RuntimeError(f"macOS continuity signing failed during {Path(tool).name} {operation}")


def _pin(value: str) -> str:
    if not re.fullmatch(r"[0-9a-fA-F]{64}", value):
        raise RuntimeError("Expected a hexadecimal SHA-256 certificate fingerprint")
    return value.lower()


def _certificate_id(der: bytes, expected: str) -> str:
    if hashlib.sha256(der).hexdigest() != expected:
        raise RuntimeError("macOS signing certificate SHA-256 mismatch")
    info = _run("/usr/bin/openssl", "x509", "-inform", "DER", "-noout",
                "-subject", "-issuer", "-dates", data=der)
    fields = dict(line.split("=", 1) for line in info.decode(errors="replace").splitlines() if "=" in line)
    if not fields.get("subject") or fields["subject"] != fields.get("issuer"):
        raise RuntimeError("Expected a self-issued macOS signing certificate")
    try:
        start = ssl.cert_time_to_seconds(fields["notBefore"])
        end = ssl.cert_time_to_seconds(fields["notAfter"])
    except (KeyError, ValueError, OverflowError):
        raise RuntimeError("Invalid signing certificate dates") from None
    if not start <= time.time() < end:
        raise RuntimeError("Signing certificate is outside its validity period")
    # codesign uses SHA-1 for identity lookup and its designated requirement.
    return hashlib.sha1(der, usedforsecurity=False).hexdigest()


def _imported_id(keychain: Path, expected: str) -> str:
    pem = _run(_SECURITY, "find-certificate", "-a", "-p", keychain)
    if pem.count(b"-----BEGIN CERTIFICATE-----") != 1:
        raise RuntimeError("Expected exactly one macOS signing certificate")
    try:
        der = ssl.PEM_cert_to_DER_cert(pem.decode("ascii"))
    except ValueError:
        raise RuntimeError("Invalid macOS signing certificate") from None
    sha1 = _certificate_id(der, expected)
    # A self-signed identity can appear in the matching section only, without Apple trust.
    matches = _run(_SECURITY, "find-identity", "-p", "codesigning", keychain)
    ids = re.findall(rb'(?m)^\s*\d+\)\s+([0-9a-fA-F]{40})\s+', matches)
    if {value.lower() for value in ids} != {sha1.encode()}:
        raise RuntimeError("Expected one matching macOS code signing identity")
    return sha1


def _include_in_search_list(keychain: Path) -> None:
    # macOS 15 codesign needs the private key on the search list even with --keychain.
    # Append to preserve the existing order. delete-keychain removes just our entry.
    current = []
    for line in _run(_SECURITY, "list-keychains", "-d", "user").splitlines():
        match = re.fullmatch(rb'\s*"(/[^"]+)"\s*', line)
        if not match:
            raise RuntimeError("Unexpected macOS keychain search list")
        current.append(os.fsdecode(match[1]))
    if str(keychain) not in current:
        _run(_SECURITY, "list-keychains", "-d", "user", "-s", *current, keychain)


@dataclass(repr=False, slots=True)
class _Identity:
    sha256: str
    _p12: bytes
    _password: str

    @contextmanager
    def signer(self):
        if not self._p12:
            raise RuntimeError("macOS signing identity has already been consumed")
        with tempfile.TemporaryDirectory(prefix="iris-sign-") as directory:
            keychain = Path(directory).resolve() / "continuity.keychain-db"
            password = secrets.token_hex(32)
            try:
                try:
                    _run(_SECURITY, "create-keychain", "-p", password, keychain)
                    _run(_SECURITY, "import", "/dev/stdin", "-k", keychain, "-P", self._password,
                         "-T", _CODESIGN, "-f", "pkcs12", data=self._p12)
                finally:
                    self._p12, self._password = b"", ""
                sha1 = _imported_id(keychain, self.sha256)
                _run(_SECURITY, "set-key-partition-list", "-S", "apple-tool:,apple:,codesign:",
                     "-s", "-k", password, keychain)
                _include_in_search_list(keychain)
                yield sha1, keychain
            finally:
                if keychain.exists():
                    _run(_SECURITY, "delete-keychain", keychain)


def take_identity(*, allowed: bool) -> _Identity | None:
    encoded, password, fingerprint = (os.environ.pop(name, "") for name in ENV_NAMES)
    if not (encoded or password or fingerprint):
        return None
    if not allowed or not (encoded and password and fingerprint):
        raise RuntimeError("Unexpected or incomplete macOS continuity signing configuration")
    try:
        p12 = base64.b64decode(encoded, validate=True)
    except ValueError:
        raise RuntimeError("Invalid macOS continuity PKCS#12 encoding") from None
    if not p12:
        raise RuntimeError("Empty macOS continuity PKCS#12")
    return _Identity(_pin(fingerprint), p12, password)


def verify_identity(app: Path, expected_sha256: str) -> None:
    expected = _pin(expected_sha256)
    _run(_CODESIGN, "--verify", "--deep", "--strict", app)
    details = _run(_CODESIGN, "--display", "--verbose=4", app)
    if re.findall(rb"(?m)^Identifier=(.*)$", details) != [_IDENTIFIER.encode()]:
        raise RuntimeError("Unexpected macOS application signing identifier")
    with tempfile.TemporaryDirectory(prefix="iris-verify-") as directory:
        prefix = Path(directory).resolve() / "cert"
        _run(_CODESIGN, "--display", f"--extract-certificates={prefix}", app)
        leaf = prefix.with_name("cert0")
        if list(prefix.parent.glob("cert*")) != [leaf] or not leaf.is_file() or leaf.is_symlink():
            raise RuntimeError("Expected one embedded macOS signing certificate")
        try:
            der = leaf.read_bytes()
        except OSError:
            raise RuntimeError("Cannot read the embedded macOS signing certificate") from None
        sha1 = _certificate_id(der, expected)
    requirements = _run(_CODESIGN, "-dr-", app).decode(errors="replace").splitlines()
    designated = [line.strip() for line in requirements if line.strip().startswith("designated")]
    if designated != [f'designated => identifier "{_IDENTIFIER}" and certificate leaf = H"{sha1}"']:
        raise RuntimeError("Unexpected macOS application designated requirement")
