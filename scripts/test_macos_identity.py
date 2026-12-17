#!/usr/bin/env python3
"""Exercise the macOS signing boundary with synthetic inputs and no system commands."""

import base64
import hashlib
from pathlib import Path
import ssl
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent / "release"))
import macos_identity as mac  # noqa: E402


DER = b"synthetic certificate bytes"
PEM = ssl.DER_cert_to_PEM_cert(DER).encode()
PIN = hashlib.sha256(DER).hexdigest()
SHA1 = hashlib.sha1(DER, usedforsecurity=False).hexdigest()
P12 = b"synthetic encrypted PKCS#12"
PASSWORD = "synthetic password"
CONFIG = dict(zip(mac.ENV_NAMES, (base64.b64encode(P12).decode(), PASSWORD, PIN.upper())))
DATES = b"notBefore=Jan  1 00:00:00 2020 GMT\nnotAfter=Jan  1 00:00:00 2030 GMT"
NAMES = b"subject= /CN=Iris\nissuer= /CN=Iris\n"
APP = Path("Iris.app")
DR = f'designated => identifier "io.github.alpenl.iris" and certificate leaf = H"{SHA1}"'.encode()


class ContinuityTests(unittest.TestCase):
    def setUp(self):
        self.env = self.enterContext(patch.object(mac.os, "environ", {}))
        self.enterContext(patch.object(mac.time, "time", return_value=1735689600))  # 2025-01-01 UTC
        self.run_tool = self.enterContext(patch.object(mac.subprocess, "run", side_effect=self.tool))
        self.output = {
            "list-keychains": b'    "/tmp/login keychain-db"\n    "/tmp/second.keychain-db"\n',
            "find-certificate": PEM,
            "find-identity": f'Matching identities\n  1) {SHA1.upper()} "Iris"\n'.encode(),
            "x509": NAMES + DATES,
            "--display": b"Executable=Iris.app/Contents/MacOS/iris\nIdentifier=io.github.alpenl.iris\n",
            "-dr-": b"Executable=Iris.app/Contents/MacOS/iris\n" + DR + b"\n",
        }
        self.certs = [DER]
        self.failing_op = None
        self.keychain = None
        self.extract_dir = None
        self.operations = []
        self.search_lists = []

    def tool(self, argv, *, input, env, **kwargs):
        tool, op, *args = argv
        self.operations.append(op)
        self.assertIn(tool, ("/usr/bin/security", "/usr/bin/openssl", "/usr/bin/codesign"))
        self.assertTrue(set(mac.ENV_NAMES).isdisjoint(env))
        if op == "create-keychain":
            self.keychain = Path(args[-1])
            self.assertTrue(self.keychain.is_absolute())
            self.assertEqual(self.keychain.suffix, ".keychain-db")
            self.keychain_password = args[1]
            self.assertNotEqual(self.keychain_password, PASSWORD)
            self.keychain.touch()
        elif op == "import":
            self.assertEqual(input, P12)
            self.assertEqual(args, ["/dev/stdin", "-k", str(self.keychain), "-P", PASSWORD,
                                    "-T", "/usr/bin/codesign", "-f", "pkcs12"])
            self.assertEqual(list(self.keychain.parent.iterdir()), [self.keychain])
        elif op == "set-key-partition-list":
            self.assertEqual(args, ["-S", "apple-tool:,apple:,codesign:", "-s", "-k",
                                    self.keychain_password, str(self.keychain)])
        elif op == "list-keychains":
            self.assertEqual(args[:2], ["-d", "user"])
            if len(args) > 2:
                self.assertEqual(args[2], "-s")
                self.search_lists.append(args[3:])
        elif op == "x509":
            self.assertEqual(tool, "/usr/bin/openssl")
            self.assertEqual(input, DER)
        elif op == "--display" and args[0].startswith("--extract-certificates="):
            prefix = Path(args[0].split("=", 1)[1])
            self.assertTrue(prefix.is_absolute())
            self.extract_dir = prefix.parent
            for index, cert in enumerate(self.certs):
                Path(f"{prefix}{index}").write_bytes(cert)
        elif op == "--verify":
            self.assertEqual(args, ["--deep", "--strict", str(APP)])
        elif tool == "/usr/bin/security":
            self.assertEqual(args[-1], str(self.keychain))
        if op == self.failing_op:
            return subprocess.CompletedProcess(argv, 1, PASSWORD.encode() + P12)
        return subprocess.CompletedProcess(argv, 0, self.output.get(op, b""))

    def take(self):
        self.env.update(CONFIG)
        return mac.take_identity(allowed=True)

    def test_disabled_incomplete_unexpected_and_malformed_configuration(self):
        self.assertIsNone(mac.take_identity(allowed=False))
        self.env.update(dict.fromkeys(mac.ENV_NAMES, ""))
        self.assertIsNone(mac.take_identity(allowed=True))
        encoded, password, pin = mac.ENV_NAMES
        for allowed, changes in [(False, {}), (True, {encoded: ""}), (True, {password: ""}),
                                 (True, {pin: ""}), (True, {encoded: "!"}), (True, {pin: "g" * 64}),
                                 (True, {pin: PIN[:40]})]:
            with self.subTest(allowed=allowed, field=list(changes)):
                self.env.update(CONFIG | changes)
                with self.assertRaises(RuntimeError):
                    mac.take_identity(allowed=allowed)
                self.assertEqual(self.env, {})
        self.run_tool.assert_not_called()

    def test_one_shot_signer_and_scope(self):
        identity = self.take()
        self.assertEqual(self.env, {})
        self.assertEqual(identity.sha256, PIN)
        self.assertNotIn(PASSWORD, repr(identity))
        self.assertNotIn(str(P12), repr(identity))
        self.run_tool.assert_not_called()
        with identity.signer() as (sha1, path):
            self.assertEqual((sha1, path), (SHA1, self.keychain))
            self.assertTrue(path.exists())
            self.assertEqual(self.search_lists, [["/tmp/login keychain-db", "/tmp/second.keychain-db", str(path)]])
        self.assertFalse(path.parent.exists())
        self.assertEqual(self.operations, ["create-keychain", "import", "find-certificate", "x509",
                                           "find-identity", "set-key-partition-list", "list-keychains",
                                           "list-keychains", "delete-keychain"])
        with self.assertRaises(RuntimeError):
            with identity.signer():
                self.fail("identity was reused")

    def test_unexpected_search_list_is_never_overwritten(self):
        self.output["list-keychains"] += b'warning: unexpected keychain\n'
        with self.assertRaisesRegex(RuntimeError, "search list"), self.take().signer():
            self.fail("unexpected search list accepted")
        self.assertEqual(self.search_lists, [])
        self.assertEqual(self.operations[-1], "delete-keychain")

    def test_rejects_invalid_certificate_and_identity_before_yielding(self):
        for op, output in [
            ("find-certificate", b"not a certificate"),
            ("find-certificate", PEM + PEM),
            ("find-certificate", ssl.DER_cert_to_PEM_cert(b"wrong leaf").encode()),
            ("x509", NAMES + DATES.replace(b"2030", b"2024")),
            ("x509", NAMES + DATES.replace(b"2020", b"2026")),
            ("x509", NAMES + b"notAfter=invalid"),
            ("x509", (NAMES + DATES).replace(b"issuer= /CN=Iris", b"issuer= /CN=Other")),
            ("find-identity", b"0 identities found"),
            ("find-identity", self.output["find-identity"] + b'2) ' + b'1' * 40 + b' "Other"\n'),
        ]:
            with self.subTest(operation=op), patch.dict(self.output, {op: output}):
                with self.assertRaises(RuntimeError), self.take().signer():
                    self.fail("invalid identity yielded a signer")
                self.assertFalse(self.keychain.parent.exists())
                self.assertEqual(self.operations[-1], "delete-keychain")
        self.assertNotIn("set-key-partition-list", self.operations)

    def test_tool_failures_and_signing_exception_clean_up(self):
        for op in ("create-keychain", "import", "set-key-partition-list", "list-keychains", "delete-keychain"):
            with self.subTest(operation=op):
                self.failing_op = op
                with self.assertRaises(RuntimeError) as raised, self.take().signer():
                    self.assertEqual(op, "delete-keychain")
                self.assertNotIn(PASSWORD, str(raised.exception))
                self.assertNotIn(P12.decode(), str(raised.exception))
                self.assertFalse(self.keychain.parent.exists())
                self.assertEqual(self.operations[-1], "delete-keychain")
        self.failing_op = None
        with self.assertRaisesRegex(ValueError, "signature failed"), self.take().signer():
            raise ValueError("signature failed")
        self.assertFalse(self.keychain.parent.exists())

    def test_timeout_does_not_expose_subprocess_command(self):
        self.run_tool.side_effect = subprocess.TimeoutExpired(["import", PASSWORD], timeout=1)
        with self.assertRaises(RuntimeError) as raised, self.take().signer():
            self.fail("timed-out operation yielded a signer")
        self.assertNotIn(PASSWORD, str(raised.exception))
        self.assertIsNone(raised.exception.__context__)

    def test_embedded_leaf_and_designated_requirement(self):
        mac.verify_identity(APP, PIN.upper())
        self.assertFalse(self.extract_dir.exists())
        self.assertNotIn("create-keychain", self.operations)
        for certs in ([], [DER, DER], [b"wrong leaf"]):
            self.certs = certs
            with self.assertRaises(RuntimeError):
                mac.verify_identity(APP, PIN)
            self.assertFalse(self.extract_dir.exists())
        self.certs = [DER]
        with patch.object(Path, "read_bytes", side_effect=PermissionError), self.assertRaises(RuntimeError):
            mac.verify_identity(APP, PIN)
        self.assertFalse(self.extract_dir.exists())
        for op, value in [("--display", b"Identifier=other"),
                          ("-dr-", DR + b" or true"), ("-dr-", DR + b"\n" + DR),
                          ("-dr-", b"designated => cdhash H\"1234\""),
                          ("-dr-", DR.replace(SHA1.encode(), b"0" * 40))]:
            with patch.dict(self.output, {op: value}), self.assertRaises(RuntimeError):
                mac.verify_identity(APP, PIN)
        self.failing_op = "--verify"
        with self.assertRaises(RuntimeError):
            mac.verify_identity(APP, PIN)


if __name__ == "__main__":
    unittest.main()
