"""Offline unit tests for scripts/probe_batch4_webdav_v02.py and scripts/probe_batch4_v03_v10.py."""
from __future__ import annotations

import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile
from unittest.mock import Mock, patch

if __package__:
    from . import probe_batch3_plugins as b3
    from . import probe_batch4_v03_v10 as v03_v10
    from . import probe_batch4_webdav_v02 as webdav
    from . import probe_source_install as source_install
    from . import probe_sources_uia as sources
    from .official_packages import legacy
else:
    import probe_batch3_plugins as b3
    import probe_batch4_v03_v10 as v03_v10
    import probe_batch4_webdav_v02 as webdav
    import probe_source_install as source_install
    import probe_sources_uia as sources
    from official_packages import legacy


def _source_candidate(root):
    project = webdav.REPO_ROOT / "plugins/bundled/webdav"
    path = root / "iris.webdav-v0.0.14.irisplugin"
    path.write_bytes(legacy.packed({name: (project / name).read_bytes() for name in ("plugin.js", "plugin.json")}))
    return path


def _http_request(
    port: int,
    method: str,
    path: str,
    *,
    headers: dict[str, str] | None = None,
    body: bytes = b"",
) -> tuple[int, dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        conn.request(method, path, body=body, headers=headers or {})
        resp = conn.getresponse()
        data = resp.read()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, hdrs, data
    finally:
        conn.close()


def _parse_www_digest(header: str) -> dict[str, str]:
    params = webdav.parse_digest_auth_header(header)
    if not params:
        raise AssertionError(f"invalid WWW-Authenticate Digest header: {header!r}")
    return params


def _build_digest_auth(
    challenge: dict[str, str],
    *,
    username: str,
    password: str,
    method: str,
    uri: str,
    nc: int,
    cnonce: str = "deadbeefcafebabe0123456789abcdef",
) -> str:
    alg = challenge.get("algorithm", "SHA-256")
    nc_hex = f"{nc:08x}"
    resp = webdav.compute_digest_response(
        username=username,
        password=password,
        realm=challenge["realm"],
        method=method,
        uri=uri,
        nonce=challenge["nonce"],
        algorithm=alg,
        qop="auth",
        nc=nc_hex,
        cnonce=cnonce,
    )
    return (
        f'Digest username="{username}", realm="{challenge["realm"]}", '
        f'nonce="{challenge["nonce"]}", uri="{uri}", algorithm={alg}, '
        f'response="{resp}", qop=auth, nc={nc_hex}, cnonce="{cnonce}", '
        f'opaque="{challenge["opaque"]}"'
    )


class Batch4WebDavServerTests(unittest.TestCase):
    def test_generate_80_page_sample_pdf_matches_fixture_structure_and_valid_xref(self):
        pdf = webdav.generate_sample_pdf(80)
        self.assertTrue(pdf.startswith(b"%PDF-1.7\n"))
        self.assertTrue(pdf.endswith(b"%%EOF\n"))
        # 80-page sample includes 8192 comment lines (> 1 MiB) to force multi-range reads.
        self.assertGreater(len(pdf), 1024 * 1024)
        self.assertIn(b"/Count 80", pdf)
        self.assertIn(b"/Rotate 90", pdf)
        self.assertIn(b"(Page 3) Tj", pdf)
        self.assertIn(b"(Page 80) Tj", pdf)

        # Verify xref offset table points to exact object offsets.
        xref_idx = pdf.index(b"xref\n")
        trailer_idx = pdf.index(b"trailer\n", xref_idx)
        xref_lines = pdf[xref_idx:trailer_idx].decode("ascii").splitlines()
        self.assertEqual(xref_lines[0], "xref")
        count = int(xref_lines[1].split()[1])
        self.assertEqual(len(xref_lines) - 2, count)
        for obj_num in range(1, count):
            offset = int(xref_lines[2 + obj_num].split()[0])
            expected_prefix = f"{obj_num} 0 obj\n".encode("ascii")
            self.assertEqual(pdf[offset : offset + len(expected_prefix)], expected_prefix)

    def test_loopback_basic_webdav_enforces_401_lists_unknown_formats_and_audits_revoke(self):
        pdf3 = webdav.generate_sample_pdf(3)
        cards = b"IRISCARDS1\nCARD-ALPHA\n"
        secret = "B4sic-S3cret!"
        files = {
            "manual.pdf": pdf3,
            "opaque-pdf": pdf3,
            "deck.cards": cards,
        }
        with webdav.LoopbackWebDavServer(
            files=files,
            auth_mode="basic",
            username="alice",
            password=secret,
        ) as srv:
            # 1. Anonymous PROPFIND -> 401 + WWW-Authenticate: Basic
            st, hdrs, _ = _http_request(srv.port, "PROPFIND", "/dav/", headers={"Depth": "1"})
            self.assertEqual(st, 401)
            self.assertIn("Basic realm=", hdrs["www-authenticate"])

            # 2. Wrong password -> 401
            bad_tok = base64.b64encode(b"alice:wrong").decode("ascii")
            st, _, _ = _http_request(
                srv.port,
                "PROPFIND",
                "/dav/",
                headers={"Depth": "1", "Authorization": f"Basic {bad_tok}"},
            )
            self.assertEqual(st, 401)

            # 3. Valid Basic PROPFIND -> 207 preserving .pdf, extensionless, and .cards
            good_tok = base64.b64encode(f"alice:{secret}".encode("utf-8")).decode("ascii")
            auth_hdr = f"Basic {good_tok}"
            st, _, body = _http_request(
                srv.port,
                "PROPFIND",
                "/dav/",
                headers={"Depth": "1", "Authorization": auth_hdr},
            )
            self.assertEqual(st, 207)
            xml_text = body.decode("utf-8")
            for name in ("manual.pdf", "opaque-pdf", "deck.cards"):
                self.assertIn(f"<href>/dav/{name}</href>", xml_text)
            cards_etag = f'"{hashlib.sha256(cards).hexdigest()}"'
            self.assertIn(f"<getetag>{cards_etag}</getetag>", xml_text)

            # 4. GET with Range + strong If-Match -> 206 Partial Content
            st, hdrs, chunk = _http_request(
                srv.port,
                "GET",
                "/dav/deck.cards",
                headers={
                    "Authorization": auth_hdr,
                    "If-Match": cards_etag,
                    "Range": "bytes=0-9",
                },
            )
            self.assertEqual(st, 206)
            self.assertEqual(chunk, cards[:10])
            self.assertEqual(hdrs["etag"], cards_etag)
            self.assertEqual(hdrs["content-range"], f"bytes 0-9/{len(cards)}")
            self.assertEqual(hdrs["cache-control"], "no-store")

            # 5. Mismatched If-Match -> 412; out-of-bounds Range -> 416
            st, _, _ = _http_request(
                srv.port,
                "GET",
                "/dav/deck.cards",
                headers={"Authorization": auth_hdr, "If-Match": '"wrong"', "Range": "bytes=0-4"},
            )
            self.assertEqual(st, 412)
            st, _, _ = _http_request(
                srv.port,
                "GET",
                "/dav/deck.cards",
                headers={"Authorization": auth_hdr, "If-Match": cards_etag, "Range": "bytes=0-9999"},
            )
            self.assertEqual(st, 416)

            # 6. Audit confirms zero secret leakage and detects post-revoke fetches
            srv.assert_no_secret_leakage(("clean stdout",))
            with self.assertRaisesRegex(RuntimeError, "leaked"):
                srv.assert_no_secret_leakage((f"bad log {secret}",))

            srv.mark_revoked()
            self.assertEqual(srv.snapshot_audit()["post_revoke_request_count"], 0)
            _http_request(srv.port, "GET", "/dav/deck.cards", headers={"Authorization": auth_hdr})
            self.assertEqual(srv.snapshot_audit()["post_revoke_request_count"], 1)

    def test_loopback_digest_sha256_enforces_nc_replay_and_stale_nonce_rotation(self):
        secret = "Dig3st-S3cret!"
        payload = b"0123456789abcdef"
        etag = f'"{hashlib.sha256(payload).hexdigest()}"'
        with webdav.LoopbackWebDavServer(
            files={"deck.cards": payload},
            auth_mode="digest",
            username="alice",
            password=secret,
            rotate_nonce_after_gets=1,
        ) as srv:
            # 1. Anonymous PROPFIND -> 401 Digest SHA-256 challenge
            st, hdrs, _ = _http_request(srv.port, "PROPFIND", "/dav/", headers={"Depth": "1"})
            self.assertEqual(st, 401)
            ch1 = _parse_www_digest(hdrs["www-authenticate"])
            self.assertEqual(ch1["algorithm"], "SHA-256")
            self.assertEqual(ch1["qop"], "auth")
            self.assertNotIn("stale", ch1)

            # 2. Wrong password -> 401 without stale=true
            bad_auth = _build_digest_auth(
                ch1, username="alice", password="wrong", method="PROPFIND", uri="/dav/", nc=1
            )
            st, hdrs, _ = _http_request(
                srv.port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": bad_auth}
            )
            self.assertEqual(st, 401)
            self.assertNotIn("stale=true", hdrs["www-authenticate"].lower())

            # 3. Valid Digest PROPFIND (nc=1) -> 207
            auth_propfind = _build_digest_auth(
                ch1, username="alice", password=secret, method="PROPFIND", uri="/dav/", nc=1
            )
            st, _, _ = _http_request(
                srv.port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": auth_propfind}
            )
            self.assertEqual(st, 207)

            # 4. Replaying nc=1 with the same nonce is rejected (401)
            st, _, _ = _http_request(
                srv.port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": auth_propfind}
            )
            self.assertEqual(st, 401)

            # 5. First authenticated GET (nc=2) succeeds -> triggers automatic nonce rotation!
            auth_get1 = _build_digest_auth(
                ch1, username="alice", password=secret, method="GET", uri="/dav/deck.cards", nc=2
            )
            st, _, chunk = _http_request(
                srv.port,
                "GET",
                "/dav/deck.cards",
                headers={"Authorization": auth_get1, "If-Match": etag, "Range": "bytes=0-7"},
            )
            self.assertEqual(st, 206)
            self.assertEqual(chunk, payload[:8])

            # 6. Second GET with old nonce (valid MAC, nc=3) -> 401 WITH stale=true & new nonce!
            auth_get_stale = _build_digest_auth(
                ch1, username="alice", password=secret, method="GET", uri="/dav/deck.cards", nc=3
            )
            st, hdrs, _ = _http_request(
                srv.port,
                "GET",
                "/dav/deck.cards",
                headers={"Authorization": auth_get_stale, "If-Match": etag, "Range": "bytes=8-15"},
            )
            self.assertEqual(st, 401)
            ch2 = _parse_www_digest(hdrs["www-authenticate"])
            self.assertEqual(ch2.get("stale", "").lower(), "true")
            self.assertNotEqual(ch2["nonce"], ch1["nonce"])

            # 7. Retry with fresh nonce (nc=1) -> 206 Partial Content
            auth_get2 = _build_digest_auth(
                ch2, username="alice", password=secret, method="GET", uri="/dav/deck.cards", nc=1
            )
            st, _, chunk2 = _http_request(
                srv.port,
                "GET",
                "/dav/deck.cards",
                headers={"Authorization": auth_get2, "If-Match": etag, "Range": "bytes=8-15"},
            )
            self.assertEqual(st, 206)
            self.assertEqual(chunk2, payload[8:16])

            audit = srv.snapshot_audit()
            self.assertEqual(audit["stale_challenges_sent"], 1)
            self.assertEqual(audit["nonce_rotations"], 1)
            self.assertEqual(audit["get_206_count"], 2)
            srv.assert_no_secret_leakage()

    def test_loopback_digest_supports_independent_dual_window_nonces_and_md5_fallback(self):
        payload = b"DUAL-WINDOW-PAYLOAD"
        etag = f'"{hashlib.sha256(payload).hexdigest()}"'
        secret = "Dual-Win-S3cret!"
        with webdav.LoopbackWebDavServer(
            files={"deck.cards": payload},
            auth_mode="digest",
            username="alice",
            password=secret,
        ) as srv:
            # Two independent clients each receive a unique nonce and both start at nc=1 cleanly.
            st1, h1, _ = _http_request(srv.port, "GET", "/dav/deck.cards")
            st2, h2, _ = _http_request(srv.port, "GET", "/dav/deck.cards")
            self.assertEqual((st1, st2), (401, 401))
            c1 = _parse_www_digest(h1["www-authenticate"])
            c2 = _parse_www_digest(h2["www-authenticate"])
            self.assertNotEqual(c1["nonce"], c2["nonce"])

            a1 = _build_digest_auth(c1, username="alice", password=secret, method="GET", uri="/dav/deck.cards", nc=1)
            a2 = _build_digest_auth(c2, username="alice", password=secret, method="GET", uri="/dav/deck.cards", nc=1)
            r1, _, b1 = _http_request(
                srv.port, "GET", "/dav/deck.cards",
                headers={"Authorization": a1, "If-Match": etag, "Range": "bytes=0-3"},
            )
            r2, _, b2 = _http_request(
                srv.port, "GET", "/dav/deck.cards",
                headers={"Authorization": a2, "If-Match": etag, "Range": "bytes=5-10"},
            )
            self.assertEqual((r1, r2), (206, 206))
            self.assertEqual(b1, b"DUAL")
            self.assertEqual(b2, b"WINDOW")

        with webdav.LoopbackWebDavServer(
            files={"deck.cards": payload},
            auth_mode="digest_md5",
            username="alice",
            password=secret,
        ) as md5_srv:
            st, hdrs, _ = _http_request(md5_srv.port, "PROPFIND", "/dav/", headers={"Depth": "1"})
            self.assertEqual(st, 401)
            ch = _parse_www_digest(hdrs["www-authenticate"])
            self.assertEqual(ch["algorithm"], "MD5")
            auth = _build_digest_auth(ch, username="alice", password=secret, method="PROPFIND", uri="/dav/", nc=1)
            st, _, _ = _http_request(
                md5_srv.port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": auth}
            )
            self.assertEqual(st, 207)

    def test_disable_marker_catches_requests_before_the_desktop_test_exits(self):
        with tempfile.TemporaryDirectory() as tmp:
            marker = Path(tmp) / "source.disabled"
            with self.assertRaisesRegex(RuntimeError, "withdrawal marker"):
                webdav._require_withdrawal(marker)
            with (
                webdav.LoopbackWebDavServer(files={"a": b"data"}, auth_mode="basic",
                    username="scope", password="temporary", revoke_marker_path=marker) as basic,
                webdav.LoopbackWebDavServer(files={"a": b"data"}, auth_mode="digest",
                    username="scope", password="temporary", revoke_marker_path=marker) as digest,
            ):
                marker.touch(exist_ok=False)
                webdav._require_withdrawal(marker)
                for server in (basic, digest):
                    self.assertEqual(_http_request(server.port, "GET", "/dav/a")[0], 401)
                    self.assertEqual(server.snapshot_audit()["post_revoke_request_count"], 1)
            marker.write_bytes(b"invalid")
            with self.assertRaisesRegex(RuntimeError, "withdrawal marker"):
                webdav._require_withdrawal(marker)

    def test_protected_rust_probe_checks_both_streams_and_never_echoes_failure_output(self):
        token = "test-password!"
        protected = webdav._protected_output("test-user", token)
        ok = "running 1 test\ntest probe ... ok\ntest result: ok. 1 passed; 0 failed;\n"
        for value in protected:
            for stdout, stderr in ((ok + value, ""), (ok, value)):
                completed = subprocess.CompletedProcess([], 0, stdout=stdout, stderr=stderr)
                with patch.object(b3.subprocess, "run", return_value=completed) as run:
                    with self.assertRaisesRegex(RuntimeError, "protected probe data") as raised:
                        b3.run_exact_rust_test(Path("test"), "probe", {}, Path(), protected_output=protected)
                    self.assertNotIn(value, str(raised.exception))
                    self.assertIn("--show-output", run.call_args.args[0])
        completed = subprocess.CompletedProcess([], 1, stdout="output-data", stderr="private-detail")
        with patch.object(b3.subprocess, "run", return_value=completed):
            with self.assertRaisesRegex(RuntimeError, "output withheld") as raised:
                b3.run_exact_rust_test(Path("test"), "probe", {}, Path(), protected_output=protected)
            self.assertNotRegex(str(raised.exception), "output-data|private-detail")

    def test_macos_environment_preserves_linked_decoder_unless_an_override_was_provided(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            override = root / "explicit"
            override.mkdir()
            with (patch.object(webdav.sys, "platform", "darwin"),
                  patch.dict(os.environ, {"DYLD_LIBRARY_PATH": "prior"}, clear=True),
                  patch.object(Path, "is_dir", return_value=True)):
                default = webdav.isolated_env_with_mpv(root)
                self.assertEqual(default["DYLD_LIBRARY_PATH"], "prior")
                self.assertNotIn("MPV_LIB_DIR", default)
                explicit = webdav.isolated_env_with_mpv(root, mpv_lib_dir=override)
                self.assertEqual(explicit["MPV_LIB_DIR"], str(override))
                self.assertEqual(explicit["DYLD_LIBRARY_PATH"], f"{override}:prior")
                os.environ["MPV_LIB_DIR"] = str(override)
                self.assertEqual(webdav.isolated_env_with_mpv(root), explicit)

    def test_verify_webdav_orchestrates_basic_digest_and_external_package_end_to_end(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-orch-") as tmp:
            root = Path(tmp).resolve()
            fake_iris = root / "iris"
            fake_test = root / "iris-test"
            fake_worker = root / "iris-pdf-worker"
            fake_wasm = root / "fake.wasm"
            for p in (fake_iris, fake_test, fake_worker):
                p.write_bytes(b"stub-bin")
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")

            pkgs_dir = root / "pkgs"
            b3.prepare_packages(pkgs_dir, deno_bin=None, pdf_wasm_path=fake_wasm, allow_stub_tsx=True)

            ext_file = root / "sample.cards"
            ext_file.write_bytes(b"IRISCARDS1\nHELLO-EXTERNAL\n")
            ext_manifest = json.dumps(
                {
                    "id": "ext.cards",
                    "name": "External Cards",
                    "version": "0.0.1",
                    "api_version": "0.0.10",
                    "protocol": 2,
                    "abi": 2,
                    "entry": "plugin.js",
                    "permissions": ["read_selected_resource"],
                    "viewer": {"experiment": 1, "extensions": ["cards"], "magic_hex": "49524953"},
                },
                separators=(",", ":"),
            ).encode("utf-8")
            ext_pkg = root / "ext.cards-v0.0.1.irisplugin"
            ext_pkg.write_bytes(b3.stored_zip([("plugin.json", ext_manifest), ("plugin.js", b"export function open() {}")]))

            captured_spec: dict = {}

            def fake_run_rust_test(binary, test_name, env, cwd, *, protected_output):
                self.assertEqual(test_name, webdav.WEBDAV_EXTERNAL_PROBE_TEST)
                spec_path = Path(env["IRIS_BATCH4_WEBDAV_SPEC"])
                spec = json.loads(spec_path.read_text(encoding="utf-8"))
                self.assertIn(spec["password"], protected_output)
                self.assertIn(spec["wrong_password"], protected_output)
                captured_spec.update(spec)
                # Drive real loopback HTTP requests against both servers as the Rust test would.
                basic_port = int(spec["basic_url"].split(":")[2].split("/")[0])
                digest_port = int(spec["digest_url"].split(":")[2].split("/")[0])
                user = spec["username"]
                pw = spec["password"]

                # Basic: anonymous 401 -> authed PROPFIND -> authed GET Range
                s1, _, _ = _http_request(basic_port, "PROPFIND", "/dav/", headers={"Depth": "1"})
                self.assertEqual(s1, 401)
                basic_hdr = "Basic " + base64.b64encode(f"{user}:{pw}".encode()).decode("ascii")
                s2, _, _ = _http_request(
                    basic_port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": basic_hdr}
                )
                self.assertEqual(s2, 207)
                s3, _, _ = _http_request(
                    basic_port, "GET", f"/dav/{spec['unknown_filename']}",
                    headers={"Authorization": basic_hdr, "Range": "bytes=0-9"},
                )
                self.assertEqual(s3, 206)

                # Digest: anonymous 401 -> authed PROPFIND -> anonymous GET 401 -> authed GET 206
                d1, dh1, _ = _http_request(digest_port, "PROPFIND", "/dav/", headers={"Depth": "1"})
                self.assertEqual(d1, 401)
                c1 = _parse_www_digest(dh1["www-authenticate"])
                a1 = _build_digest_auth(c1, username=user, password=pw, method="PROPFIND", uri="/dav/", nc=1)
                d2, _, _ = _http_request(
                    digest_port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": a1}
                )
                self.assertEqual(d2, 207)
                d3, dh3, _ = _http_request(digest_port, "GET", f"/dav/{spec['unknown_filename']}")
                self.assertEqual(d3, 401)
                c3 = _parse_www_digest(dh3["www-authenticate"])
                a3 = _build_digest_auth(
                    c3, username=user, password=pw, method="GET", uri=f"/dav/{spec['unknown_filename']}", nc=1
                )
                d4, _, _ = _http_request(
                    digest_port, "GET", f"/dav/{spec['unknown_filename']}",
                    headers={"Authorization": a3, "Range": "bytes=0-9"},
                )
                self.assertEqual(d4, 206)
                # 2nd Digest GET triggers stale=true nonce rotation -> retry with new nonce -> 206 (IR-118)
                d5, dh5, _ = _http_request(
                    digest_port, "GET", f"/dav/{spec['unknown_filename']}",
                    headers={"Authorization": a3, "Range": "bytes=0-9"},
                )
                self.assertEqual(d5, 401)
                c5 = _parse_www_digest(dh5["www-authenticate"])
                self.assertEqual(c5.get("stale"), "true")
                a5 = _build_digest_auth(
                    c5, username=user, password=pw, method="GET", uri=f"/dav/{spec['unknown_filename']}", nc=1
                )
                d6, _, _ = _http_request(
                    digest_port, "GET", f"/dav/{spec['unknown_filename']}",
                    headers={"Authorization": a5, "Range": "bytes=0-9"},
                )
                self.assertEqual(d6, 206)
                spec_path.with_suffix(".disabled").touch(exist_ok=False)
                return (
                    f"running 1 test\ntest {test_name} ... ok\n"
                    "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
                )

            with (
                patch.object(webdav, "_verify_ordinary_binary_baseline"),
                patch.object(b3, "run_exact_rust_test", side_effect=fake_run_rust_test),
            ):
                res = webdav.verify_webdav(
                    iris_bin=fake_iris,
                    desktop_test=fake_test,
                    pdf_worker=fake_worker,
                    packages_dir=pkgs_dir,
                    external_package=ext_pkg,
                    external_file=ext_file,
                    external_expect="HELLO-EXTERNAL",
                )
            self.assertTrue(res["passed"])
            self.assertTrue(res["external_package_verified"])
            self.assertTrue(res["zero_secret_leaks"])
            self.assertEqual(res["basic_server"]["post_revoke_request_count"], 0)
            self.assertEqual(res["digest_server"]["post_revoke_request_count"], 0)
            self.assertEqual(captured_spec["unknown_filename"], "sample.cards")
            source = captured_spec["source_provider"]
            self.assertTrue(Path(source["release_dir"]).is_absolute())
            self.assertEqual(source["plugin_id"], "trial.directory")
            self.assertEqual(source["sha256_hex"], res["loopback_source"]["sha256"])
            self.assertNotEqual(source["sha256_hex"], res["loopback_source"]["candidate_sha256"])
            self.assertEqual(res["loopback_source"]["scope"], "isolated-third-party-test")
            self.assertTrue(Path(captured_spec["external"]["spec"]["release_dir"]).is_absolute())


class Batch4FreezeAndExternalPackageTests(unittest.TestCase):
    def test_freeze_handoff_stages_5_inputs_outside_repo_and_detects_tampering(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-freeze-") as tmp:
            root = Path(tmp).resolve()
            fake_iris = root / "bins" / "iris"
            fake_worker = root / "bins" / "iris-pdf-worker"
            fake_cli = root / "bins" / "iris-cli"
            fake_deno = root / "bins" / "deno"
            fake_iris.parent.mkdir(parents=True)
            fake_iris.write_bytes(b"fake-iris-host-binary")
            fake_worker.write_bytes(b"fake-iris-pdf-worker-binary")
            fake_cli.write_bytes(b"fake-iris-cli-binary")
            fake_deno.write_bytes(b"fake-deno-binary")

            candidate = _source_candidate(root)
            archive = candidate.read_bytes()
            candidate.write_bytes(archive + b"unexpected")
            with self.assertRaisesRegex(ValueError, "exact source candidate"):
                webdav.freeze_handoff(
                    root / "tampered", iris_bin=fake_iris, iris_cli=fake_cli, webdav_package=candidate,
                )
            self.assertFalse((root / "tampered").exists())
            candidate.write_bytes(archive)

            # Must refuse staging inside the repository checkout!
            with self.assertRaisesRegex(ValueError, "OUTSIDE"):
                webdav.freeze_handoff(
                    webdav.REPO_ROOT / "tmp-illegal-freeze",
                    iris_bin=fake_iris,
                    iris_cli=fake_cli,
                    webdav_package=candidate,
                )

            out_dir = root / "handoff-frozen"
            summary = webdav.freeze_handoff(
                out_dir,
                iris_bin=fake_iris,
                iris_cli=fake_cli,
                webdav_package=candidate,
                deno_bin=fake_deno,
                pdf_worker=fake_worker,
            )
            self.assertTrue(summary["passed"])
            self.assertEqual(set(summary["categories"]), set(webdav.FROZEN_INPUT_CATEGORIES))

            manifest_path = out_dir / "FROZEN-INPUTS.json"
            self.assertTrue(manifest_path.is_file())
            self.assertTrue((out_dir / "host" / "iris").is_file())
            self.assertTrue((out_dir / "host" / "iris-pdf-worker").is_file())
            self.assertTrue((out_dir / "sdk" / "Cargo.toml").is_file())
            self.assertTrue((out_dir / "sdk" / "crates/iris-api/Cargo.toml").is_file())
            self.assertTrue((out_dir / "sdk" / "crates/iris-plugin-sdk/Cargo.toml").is_file())
            self.assertTrue((out_dir / "sdk" / "templates/counter.js").is_file())
            handoff = json.loads((out_dir / "webdav" / "webdav-handoff.json").read_bytes())
            self.assertEqual(handoff["archive"], candidate.name)
            self.assertEqual(handoff["archive_sha256"], b3.sha256_file(candidate))
            self.assertFalse(handoff["distribution_approval_included"])
            self.assertEqual((out_dir / "webdav" / candidate.name).read_bytes(), archive)
            self.assertTrue((out_dir / "webdav" / "README.md").is_file())
            self.assertTrue((out_dir / "author_tools" / "iris-cli").is_file())
            self.assertTrue((out_dir / "public_reference" / "sdk/0.0.10/en.md").is_file())
            self.assertTrue((out_dir / "public_reference" / "CLI-README.md").is_file())
            sdk = out_dir / "sdk"
            manifest = tomllib.loads((sdk / "Cargo.toml").read_text(encoding="utf-8"))
            self.assertEqual(manifest["dependencies"]["iris-plugin-sdk"], {"path": "crates/iris-plugin-sdk"})
            lock = tomllib.loads((sdk / "Cargo.lock").read_text(encoding="utf-8"))["package"]
            original_lock = tomllib.loads((sdk / "crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.lock")
                                          .read_text(encoding="utf-8"))["package"]
            self.assertEqual([p for p in lock if "source" in p], [p for p in original_lock if "source" in p])
            for name in ("plugin.json", "src/lib.rs", "src/tests.rs", "README.md", "templates/viewer.js",
                         "reference/replay.rs", "tests/reference.rs"):
                self.assertTrue((sdk / name).is_file(), name)
            tools = out_dir / "author_tools"
            self.assertTrue((tools / "author_archive.py").is_file())
            self.assertEqual((tools / "deno").read_bytes(), fake_deno.read_bytes())
            self.assertNotIn(str(root), (tools / "tools-manifest.json").read_text(encoding="utf-8"))
            self.assertNotIn(str(root), manifest_path.read_text(encoding="utf-8"))
            guide = out_dir / "public_reference/CLI-README.md"
            text = guide.read_text(encoding="utf-8")
            self.assertIn("--sample-file", text)
            self.assertNotIn("tools/cli/", text)
            self.assertNotIn("tests/fixtures/", text)
            self.assertNotIn("repository-only", text)
            self.assertIn("../sdk/README.md", text)
            for href in re.findall(r"\]\(([^)]+)\)", text):
                linked = (guide.parent / href).resolve(strict=True)
                self.assertTrue(linked.is_file() and linked.is_relative_to(out_dir), href)

            # Zero host internals leaked anywhere under staged out_dir.
            webdav._assert_zero_host_internals(out_dir)

            # verify-frozen passes cleanly before tampering.
            verified = webdav.verify_frozen(manifest_path, manifest_sha256=summary["manifest_sha256"])
            self.assertTrue(verified["manifest_digest_matched"])
            self.assertTrue(verified["all_5_byte_identical"])
            self.assertEqual(verified["overall_sha256"], summary["overall_sha256"])
            original_manifest = manifest_path.read_bytes()
            manifest_path.write_bytes(original_manifest + b"\n")
            with self.assertRaisesRegex(ValueError, "independent record"):
                webdav.verify_frozen(manifest_path, manifest_sha256=summary["manifest_sha256"])
            manifest_path.write_bytes(original_manifest)
            extra = out_dir / "extra-material"
            extra.touch()
            with self.assertRaisesRegex(ValueError, "five frozen"):
                webdav.verify_frozen(manifest_path)
            extra.unlink()
            locked = sdk / "Cargo.lock"
            original_lock_bytes = locked.read_bytes()
            locked.write_bytes(original_lock_bytes + b"\n")
            with self.assertRaisesRegex(ValueError, "sdk"):
                webdav.verify_frozen(manifest_path)
            locked.write_bytes(original_lock_bytes)

            # Mutating 1 byte in `public_reference` fails closed.
            readme = out_dir / "public_reference" / "CLI-README.md"
            original = readme.read_bytes()
            readme.write_bytes(original + b" ")
            with self.assertRaisesRegex(ValueError, "public_reference"):
                webdav.verify_frozen(manifest_path)
            readme.write_bytes(original)

            # Dropping an unexpected file inside `sdk` fails closed.
            extra = out_dir / "sdk" / "unexpected.txt"
            extra.write_text("intruder", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "sdk"):
                webdav.verify_frozen(manifest_path)
            extra.unlink()

            # Restoring exact files passes again.
            self.assertTrue(webdav.verify_frozen(manifest_path)["all_5_byte_identical"])

    def test_stage_signed_external_package_preserves_original_and_signs_cleanly(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-extpkg-") as tmp:
            root = Path(tmp).resolve()
            manifest = json.dumps(
                {
                    "id": "ext.cards-viewer",
                    "name": "External Cards Viewer",
                    "version": "0.0.1",
                    "api_version": "0.0.10",
                    "protocol": 2,
                    "abi": 2,
                    "entry": "plugin.js",
                    "permissions": ["read_selected_resource"],
                    "viewer": {"experiment": 1, "extensions": ["cards"], "magic_hex": "49524953"},
                },
                separators=(",", ":"),
            ).encode("utf-8")
            archive_bytes = b3.stored_zip([("plugin.json", manifest), ("plugin.js", b"export function open() {}")])
            pkg_path = root / "ext.cards-viewer-v0.0.1.irisplugin"
            pkg_path.write_bytes(archive_bytes)

            staged = root / "signed"
            spec = webdav.stage_signed_external_package(staged, pkg_path)
            self.assertEqual(spec["plugin_id"], "ext.cards-viewer")
            self.assertEqual(spec["version"], "0.0.1")
            b3.verify_signed_spec(staged, spec)
            self.assertEqual(pkg_path.read_bytes(), archive_bytes)


class Batch4V03AndV10Tests(unittest.TestCase):
    def test_v03_single_control_edit_keeps_sdk_reference_identical_and_rejects_semantic_breaks(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-v03-") as tmp:
            root = Path(tmp).resolve()
            # Copy only controls.rs to verify exact single-line anchor & diff.
            controls_copy = root / v03_v10.V03_CONTROL_FILE
            controls_copy.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(v03_v10.REPO_ROOT / v03_v10.V03_CONTROL_FILE, controls_copy)
            diff = v03_v10.apply_single_control_edit(root)
            self.assertIn("-            .gap(px(if vis.compact { 6. } else { 12. }))", diff)
            self.assertIn("+            .gap(px(if vis.compact { 6. } else { 14. }))", diff)

            # Applying the edit a second time must fail (anchor occurs exactly once).
            with self.assertRaisesRegex(ValueError, "expected exactly 1 occurrence"):
                v03_v10.apply_single_control_edit(root)

            # Negative check: semantic contract breaks MUST be caught by M3-1c gate!
            neg = v03_v10.verify_semantic_break_rejected(v03_v10.REPO_ROOT, root)
            self.assertTrue(neg["all_semantic_breaks_rejected"])
            self.assertEqual(
                set(neg["cases"]),
                {"seek_unit_seconds_to_ms", "viewer_read_budget_drift", "permission_scope_downgrade"},
            )

    def test_v03_rejects_work_dir_inside_repo(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-v03-guard-") as tmp:
            root = Path(tmp).resolve()
            stub = root / "stub"
            stub.write_bytes(b"stub")
            pkgs = root / "pkgs"
            pkgs.mkdir()
            with self.assertRaisesRegex(ValueError, "OUTSIDE"):
                v03_v10.run_v03(
                    work_dir=v03_v10.REPO_ROOT / "tmp-illegal-v03",
                    iris_bin=stub,
                    desktop_test=stub,
                    pdf_worker=stub,
                    packages_dir=pkgs,
                )

    def test_v10_zero_webview_linkage_checker_accepts_clean_binary_and_rejects_webview(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-webview-") as tmp:
            root = Path(tmp).resolve()
            clean_bin = root / "iris-clean"
            clean_bin.write_bytes(b"\x7fELF clean native binary without browser engines")
            dirty_bin = root / "iris-dirty"
            dirty_bin.write_bytes(b"MZ fake binary linking WebView2Loader.dll")

            with patch.object(v03_v10.sys, "platform", "win32"):
                res = v03_v10.check_zero_webview_linkage(clean_bin)
                self.assertTrue(res["zero_webview_verified"])
                with self.assertRaisesRegex(RuntimeError, "WebView"):
                    v03_v10.check_zero_webview_linkage(dirty_bin)

    def test_v03_inspect_package_contracts_and_v10_orchestration(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-v03-pkgs-") as tmp:
            root = Path(tmp).resolve()
            fake_wasm = root / "fake.wasm"
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")
            pkgs_dir = root / "pkgs"
            b3.prepare_packages(pkgs_dir, deno_bin=None, pdf_wasm_path=fake_wasm, allow_stub_tsx=True)
            contracts = v03_v10.inspect_package_contracts(pkgs_dir)
            self.assertIn("demo.counter@0.0.1", contracts)
            self.assertIn("demo.tsx-panel@0.0.1", contracts)
            self.assertIn("studio.document-viewer@0.0.1", contracts)
            self.assertEqual(contracts["demo.counter@0.0.1"]["api_version"], "0.0.10")

            fake_iris = root / "iris"
            fake_test = root / "iris-test"
            fake_iris.write_bytes(b"clean-native-iris")
            fake_test.write_bytes(b"clean-native-test")
            ran: list[str] = []

            def fake_normal_test(binary, name, env, cwd):
                ran.append(name)
                return f"test {name} ... ok"

            with (
                patch.object(v03_v10, "check_zero_webview_linkage", return_value={"zero_webview_verified": True}),
                patch.object(webdav, "_verify_ordinary_binary_baseline"),
                patch.object(v03_v10, "_run_normal_rust_test", side_effect=fake_normal_test),
            ):
                res = v03_v10.run_v10(iris_bin=fake_iris, desktop_test=fake_test)
            self.assertTrue(res["passed"])
            self.assertEqual(res["tests_passed"], len(v03_v10.V10_DESKTOP_TESTS))
            self.assertEqual(tuple(ran), v03_v10.V10_DESKTOP_TESTS)

    def test_source_uia_requires_an_exact_candidate_and_verified_inactive_install_before_use(self):
        args = dict(iris_bin=Path(), desktop_test=Path(), pdf_worker=Path(), packages_dir=Path())
        with self.assertRaisesRegex(ValueError, "requires --webdav-package"):
            webdav.verify_webdav(**args, windows_uia=True)
        with self.assertRaisesRegex(ValueError, "requires --windows-uia"):
            webdav.verify_webdav(**args, dev_source_bin=Path())
        with self.assertRaisesRegex(ValueError, "does not install"):
            sources.exercise(Path(), "pointer", dev_source=True)
        for stage in ("photos", "live", "split"):
            with self.assertRaisesRegex(ValueError, "requires --webdav-package"):
                sources.exercise(Path(), stage)
        with tempfile.TemporaryDirectory() as tmp:
            candidate = _source_candidate(Path(tmp).resolve())
            candidate.write_bytes(candidate.read_bytes() + b"modified")
            with self.assertRaisesRegex(ValueError, "exact source candidate"):
                sources.exercise(Path(), "photos", webdav_package=candidate, dev_source=True)
        for code in (sources.helper(), source_install.prefix() + webdav.WINDOWS_WEBDAV_AUTH_UIA):
            self.assertLess(len(subprocess.list2cmdline(["powershell", "-Command", code]).encode("utf-16-le")) // 2,
                            32000)
            for token in ("input-play", "核验插件包", "plugins-install-review", "source-distribution-approval-missing",
                          "plugins-install-summary", "IRIS_SOURCE_HASH", "plugins-install-confirm",
                          "source-installed-inactive", "，未启用", "IRIS_SOURCE_NAME", "IRIS_SOURCE_COMMAND"):
                self.assertIn(token, code)
            self.assertLess(code.index("plugins-install-summary"), code.index("plugins-install-confirm"))
            self.assertLess(code.index("source-installed-inactive"), code.index("IRIS_SOURCE_NAME"))
            self.assertLess(code.index("IRIS_SOURCE_NAME"), code.index("IRIS_SOURCE_COMMAND"))
            self.assertNotIn("浏览 WebDAV 来源", code)

    def test_dev_source_is_an_isolated_third_party_copy_with_a_short_lived_independent_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            candidate = _source_candidate(root)
            original = candidate.read_bytes()
            binary = root / "devtools"
            (root / "media").mkdir()
            clip = root / "media" / "clip.y4m"
            source_install.profile.base.write_clip(clip)

            def initialize(exe, parent, env, fixture, mode):
                self.assertEqual((exe, parent, mode), (binary, root, "init"))
                self.assertEqual(fixture.parent, root)
                self.assertTrue(fixture.name.startswith("iris-next-restart-"))
                fixture.mkdir()
                return {"library": 0, "progress": 0}

            keys = set()
            for _ in range(2):
                with patch.object(source_install.profile, "_inspect", side_effect=initialize):
                    args, meta, result = source_install.launch(
                        binary, root, {}, clip, candidate=webdav.checked_webdav_candidate(candidate),
                        development=True, initialize=lambda *_: self.fail("ordinary path"),
                    )
                self.assertEqual(args[1], "--dev-profile")
                self.assertNotIn(candidate, args)
                self.assertEqual(result["source_installation"], "devtools-third-party")
                self.assertNotEqual(result["candidate_sha256"], result["installed_sha256"])
                self.assertEqual(meta["IRIS_SOURCE_ID"], "trial.directory")
                fixture = args[2]
                approval = json.loads((fixture / "trust/approval.json").read_text(encoding="utf-8"))
                keys.add(bytes(approval["public_key"]))
                self.assertEqual(approval["valid_until"] - approval["approved_at"], 300)
                self.assertEqual(approval["plugin_id"], "trial.directory")
                self.assertEqual(bytes(approval["sha256"]).hex(), result["installed_sha256"])
                release = fixture / "release"
                package, = release.glob("*.irisplugin")
                self.assertEqual(b3.sha256_file(package), result["installed_sha256"])
                self.assertEqual(len((release / "SHA256SUMS.sig").read_bytes()), 64)
                with zipfile.ZipFile(package) as local, zipfile.ZipFile(candidate) as frozen:
                    self.assertEqual(local.read("plugin.js"), frozen.read("plugin.js"))
                    expected = json.loads(frozen.read("plugin.json"))
                    expected.update(id="trial.directory", author="Fixture")
                    self.assertEqual(json.loads(local.read("plugin.json")), expected)
                self.assertEqual(candidate.read_bytes(), original)
            self.assertEqual(len(keys), 2)

    def test_windows_uia_helpers_initialize_profile_before_launching_iris(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-uia-unit-") as tmp:
            root = Path(tmp).resolve()
            fake_iris = root / "iris.exe"
            fake_iris.write_bytes(b"MZstub")
            candidate = _source_candidate(root)
            server = Mock(base_url="http://127.0.0.1:18080/dav/")

            for label, invoke in [
                (
                    "webdav_uia",
                    lambda: webdav.run_webdav_windows_uia(
                        fake_iris,
                        webdav_package=candidate,
                        server=server,
                        username="alice",
                        password="S3cret-UIA-Password!",
                        unknown_filename="deck.cards",
                    ),
                ),
                (
                    "v10_uia",
                    lambda: v03_v10.run_v10_windows_uia(fake_iris),
                ),
            ]:
                with self.subTest(helper=label):
                    calls: list[tuple[str, list[str]]] = []

                    class FakeProc:
                        pid = 42424

                        def terminate(self):
                            calls.append(("terminate", []))

                        def wait(self, timeout=None):
                            return 0

                        def kill(self):
                            calls.append(("kill", []))

                    def fake_run(cmd, **kwargs):
                        calls.append(("run", [str(c) for c in cmd]))
                        if "--init-profile" in cmd:
                            return subprocess.CompletedProcess(cmd, 0, stdout="profile initialized\n", stderr="")
                        if label == "webdav_uia":
                            self.assertEqual(server.revoke_marker_path, Path(kwargs["cwd"]) / "source-disconnected")
                            server.revoke_marker_path.touch(exist_ok=False)
                        out = "webdav-auth-uia-ok\n" if label == "webdav_uia" else "v10-uia-ok\n"
                        return subprocess.CompletedProcess(cmd, 0, stdout=out, stderr="")

                    def fake_popen(cmd, **kwargs):
                        calls.append(("popen", [str(c) for c in cmd]))
                        return FakeProc()

                    with (
                        patch.object(webdav.sys, "platform", "win32"),
                        patch.object(v03_v10.sys, "platform", "win32"),
                        patch.object(webdav, "find_windows_powershell", return_value="powershell.exe"),
                        patch.object(webdav.subprocess, "run", side_effect=fake_run),
                        patch.object(webdav.subprocess, "Popen", side_effect=fake_popen),
                        patch.object(v03_v10.subprocess, "run", side_effect=fake_run),
                        patch.object(v03_v10.subprocess, "Popen", side_effect=fake_popen),
                    ):
                        res = invoke()
                    self.assertTrue(all(res.values()))
                    # Exact order: 1) --init-profile, 2) Popen iris, 3) PowerShell UIA, 4) terminate
                    self.assertEqual([kind for kind, _ in calls[:3]], ["run", "popen", "run"])
                    self.assertIn("--init-profile", calls[0][1])
                    self.assertIn("--profile-dir", calls[0][1])
                    self.assertEqual(calls[1][1][0], str(fake_iris))
                    self.assertEqual(calls[1][1][1:3], calls[0][1][1:3])
                    self.assertIn("-Mta", calls[2][1])
                    if label == "webdav_uia":
                        server.mark_revoked.assert_called_once_with()
                        self.assertEqual(res["source_installation"], "ordinary")
                        self.assertEqual(res["installed_sha256"], b3.sha256_file(candidate))
                        self.assertEqual(Path(calls[1][1][-1]).name, candidate.name)
                        self.assertNotIn("--dev-profile", calls[1][1])

                    # If --init-profile fails, Popen MUST NOT be called.
                    calls.clear()

                    def fail_init(cmd, **kwargs):
                        calls.append(("run", [str(c) for c in cmd]))
                        return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="init failed")

                    with (
                        patch.object(webdav.sys, "platform", "win32"),
                        patch.object(v03_v10.sys, "platform", "win32"),
                        patch.object(webdav, "find_windows_powershell", return_value="powershell.exe"),
                        patch.object(webdav.subprocess, "run", side_effect=fail_init),
                        patch.object(webdav.subprocess, "Popen", side_effect=fake_popen),
                        patch.object(v03_v10.subprocess, "run", side_effect=fail_init),
                        patch.object(v03_v10.subprocess, "Popen", side_effect=fake_popen),
                        self.assertRaisesRegex(RuntimeError, "--init-profile failed"),
                    ):
                        invoke()
                    self.assertEqual(len(calls), 1)

    def test_verify_webdav_rejects_missing_digest_stale_nonce_rotation(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-nostale-") as tmp:
            root = Path(tmp).resolve()
            fake_iris, fake_test, fake_worker = root / "iris", root / "iris-test", root / "iris-pdf-worker"
            fake_wasm = root / "fake.wasm"
            for p in (fake_iris, fake_test, fake_worker):
                p.write_bytes(b"stub-bin")
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")
            pkgs_dir = root / "pkgs"
            b3.prepare_packages(pkgs_dir, deno_bin=None, pdf_wasm_path=fake_wasm, allow_stub_tsx=True)

            def single_get_run(binary, test_name, env, cwd, *, protected_output):
                spec_path = Path(env["IRIS_BATCH4_WEBDAV_SPEC"])
                spec = json.loads(spec_path.read_text(encoding="utf-8"))
                basic_port = int(spec["basic_url"].split(":")[2].split("/")[0])
                digest_port = int(spec["digest_url"].split(":")[2].split("/")[0])
                user, pw = spec["username"], spec["password"]
                basic_hdr = "Basic " + base64.b64encode(f"{user}:{pw}".encode()).decode("ascii")
                _http_request(basic_port, "PROPFIND", "/dav/", headers={"Depth": "1"})
                _http_request(basic_port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": basic_hdr})
                _http_request(basic_port, "GET", f"/dav/{spec['unknown_filename']}", headers={"Authorization": basic_hdr, "Range": "bytes=0-9"})
                _, dh1, _ = _http_request(digest_port, "PROPFIND", "/dav/", headers={"Depth": "1"})
                a1 = _build_digest_auth(_parse_www_digest(dh1["www-authenticate"]), username=user, password=pw, method="PROPFIND", uri="/dav/", nc=1)
                _http_request(digest_port, "PROPFIND", "/dav/", headers={"Depth": "1", "Authorization": a1})
                _, dh3, _ = _http_request(digest_port, "GET", f"/dav/{spec['unknown_filename']}")
                a3 = _build_digest_auth(_parse_www_digest(dh3["www-authenticate"]), username=user, password=pw, method="GET", uri=f"/dav/{spec['unknown_filename']}", nc=1)
                _http_request(digest_port, "GET", f"/dav/{spec['unknown_filename']}", headers={"Authorization": a3, "Range": "bytes=0-9"})
                spec_path.with_suffix(".disabled").touch(exist_ok=False)
                return ""

            with (
                patch.object(webdav, "_verify_ordinary_binary_baseline"),
                patch.object(b3, "run_exact_rust_test", side_effect=single_get_run),
                self.assertRaisesRegex(RuntimeError, "stale-nonce-rotation"),
            ):
                webdav.verify_webdav(
                    iris_bin=fake_iris, desktop_test=fake_test, pdf_worker=fake_worker, packages_dir=pkgs_dir
                )

    def test_webdav_windows_uia_scans_tested_iris_stdout_stderr_and_uses_literal_tree_scan(self):
        self.assertIn("Assert-NoSecretInTree", webdav.WINDOWS_WEBDAV_AUTH_UIA)
        self.assertIn(".Contains($env:IRIS_WEBDAV_PASS)", webdav.WINDOWS_WEBDAV_AUTH_UIA)
        self.assertNotIn('-like "*$($env:IRIS_WEBDAV_PASS)*"', webdav.WINDOWS_WEBDAV_AUTH_UIA)
        with tempfile.TemporaryDirectory(prefix="iris-b4-leak-") as tmp:
            root = Path(tmp).resolve()
            fake_iris = root / "iris.exe"
            fake_iris.write_bytes(b"MZstub")
            candidate = _source_candidate(root)
            server = Mock(base_url="http://127.0.0.1:18080/dav/")
            secret = "S3cret-Leak-Pass*?[1]!"

            class LeakingProc:
                pid = 5555

                def terminate(self):
                    pass

                def wait(self, timeout=None):
                    return 0

                def kill(self):
                    pass

            for stream_key in ("stdout", "stderr"):
                with self.subTest(stream=stream_key):
                    def fake_popen(cmd, **kwargs):
                        self.assertNotEqual(kwargs.get("stdout"), subprocess.PIPE)
                        self.assertNotEqual(kwargs.get("stderr"), subprocess.PIPE)
                        kwargs[stream_key].write(f"debug log leaked {secret}\n".encode("utf-8"))
                        kwargs[stream_key].flush()
                        return LeakingProc()

                    def fake_run(cmd, **kwargs):
                        if "--init-profile" in cmd:
                            return subprocess.CompletedProcess(cmd, 0, stdout="profile initialized\n", stderr="")
                        server.revoke_marker_path.touch(exist_ok=False)
                        return subprocess.CompletedProcess(cmd, 0, stdout="webdav-auth-uia-ok\n", stderr="")

                    with (
                        patch.object(webdav.sys, "platform", "win32"),
                        patch.object(webdav, "find_windows_powershell", return_value="powershell.exe"),
                        patch.object(webdav.subprocess, "run", side_effect=fake_run),
                        patch.object(webdav.subprocess, "Popen", side_effect=fake_popen),
                        self.assertRaisesRegex(RuntimeError, "tested iris process stdout/stderr"),
                    ):
                        webdav.run_webdav_windows_uia(
                            fake_iris,
                            webdav_package=candidate,
                            server=server,
                            username="alice",
                            password=secret,
                            unknown_filename="deck.cards",
                        )

    def test_zero_webview_linkage_handles_macos_space_paths_and_rejects_empty_tool_output(self):
        with tempfile.TemporaryDirectory(prefix="iris-b4-webview-") as tmp:
            fake_bin = Path(tmp).resolve() / "iris"
            fake_bin.write_bytes(b"stub")
            # macOS otool -L with space inside path containing WebKit MUST be detected (IR-118)
            spaced_webkit = (
                f"{fake_bin}:\n"
                "\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\n"
                "\t/Library/My Frameworks/WebKit.framework/WebKit (compatibility version 1.0.0)\n"
            )
            with (
                patch.object(v03_v10.sys, "platform", "darwin"),
                patch.object(v03_v10.shutil, "which", return_value="/usr/bin/otool"),
                patch.object(v03_v10.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, stdout=spaced_webkit, stderr="")),
                self.assertRaisesRegex(RuntimeError, "WebView"),
            ):
                v03_v10.check_zero_webview_linkage(fake_bin)
            # macOS otool -L empty/header-only output MUST fail closed (IR-117)
            with (
                patch.object(v03_v10.sys, "platform", "darwin"),
                patch.object(v03_v10.shutil, "which", return_value="/usr/bin/otool"),
                patch.object(v03_v10.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, stdout=f"{fake_bin}:\n", stderr="")),
                self.assertRaisesRegex(RuntimeError, "zero linked libraries"),
            ):
                v03_v10.check_zero_webview_linkage(fake_bin)
            # Linux ldd empty output MUST fail closed (IR-117)
            with (
                patch.object(v03_v10.sys, "platform", "linux"),
                patch.object(v03_v10.shutil, "which", return_value="/usr/bin/ldd"),
                patch.object(v03_v10.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, stdout="", stderr="")),
                self.assertRaisesRegex(RuntimeError, "zero linked libraries"),
            ):
                v03_v10.check_zero_webview_linkage(fake_bin)

    def test_v03_v10_fail_closed_paths(self):
        self.assertIn("if (-not $inserted)", v03_v10.WINDOWS_V10_UIA)
        self.assertIn("try { $_.StartTime -ge $player.StartTime } catch { $false }", v03_v10.WINDOWS_V10_UIA)
        with tempfile.TemporaryDirectory(prefix="iris-b4-failclosed-") as tmp:
            root = Path(tmp).resolve()
            fake_bin = root / "iris"
            fake_test = root / "iris-test"
            fake_worker = root / "worker"
            pkgs = root / "pkgs"
            for p in (fake_bin, fake_test, fake_worker):
                p.write_bytes(b"stub")
            pkgs.mkdir()

            # 1. run_v10 rejects partial pdf_worker / packages_dir (IR-117)
            with self.assertRaisesRegex(ValueError, "provided together"):
                v03_v10.run_v10(iris_bin=fake_bin, desktop_test=fake_test, pdf_worker=fake_worker)
            with self.assertRaisesRegex(ValueError, "provided together"):
                v03_v10.run_v10(iris_bin=fake_bin, desktop_test=fake_test, packages_dir=pkgs)

            # 2. _run_normal_rust_test rejects zero-hit, ignored, and non-zero exit (IR-117)
            for out, rc in (
                ("running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s\n", 0),
                ("running 1 test\ntest demo ... ignored\n\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n", 0),
                ("running 1 test\ntest demo ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n", 1),
            ):
                with (
                    patch.object(v03_v10.subprocess, "run", return_value=subprocess.CompletedProcess([], rc, stdout=out, stderr="")),
                    self.assertRaisesRegex(RuntimeError, "exact test"),
                ):
                    v03_v10._run_normal_rust_test(fake_test, "demo", {}, root)

            # 3. stage_disposable_repo_copy ensures read-only files become owner-writable (IR-117)
            ro_src = root / "ro-src"
            (ro_src / "sub").mkdir(parents=True)
            ro_file = ro_src / "sub" / "file.rs"
            ro_file.write_text("const X: i32 = 1;\n", encoding="utf-8")
            ro_file.chmod(0o444)
            (ro_src / "sub").chmod(0o555)
            dst = root / "writable-copy"
            try:
                v03_v10.stage_disposable_repo_copy(ro_src, dst)
                (dst / "sub" / "file.rs").write_text("const X: i32 = 2;\n", encoding="utf-8")
                self.assertEqual((dst / "sub" / "file.rs").read_text(encoding="utf-8"), "const X: i32 = 2;\n")
            finally:
                (ro_src / "sub").chmod(0o755)
                ro_file.chmod(0o644)

            # 4. run_v03 fails closed if rebuilt binary SHA-256 equals BEFORE binary (IR-117)
            fake_wasm = root / "fake.wasm"
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")
            b3.prepare_packages(pkgs, deno_bin=None, pdf_wasm_path=fake_wasm, allow_stub_tsx=True)
            same_pass = {
                "phase": "before",
                "iris_bin": str(fake_bin),
                "iris_bin_sha256": "a" * 64,
                "desktop_test": str(fake_test),
                "invariant_tests_passed": len(v03_v10.V03_DESKTOP_INVARIANT_TESTS),
                "scripts_passed": True,
                "pdf_passed": True,
                "external_webdav_passed": None,
            }
            fake_sdk = Mock()
            fake_sdk.FIXTURES = Path("fixtures")
            fake_sdk.verify.return_value = {"ref.json": b"{}"}
            with (
                patch.object(v03_v10, "_load_sdk_reference", return_value=fake_sdk),
                patch.object(v03_v10, "collect_contract_digests", return_value={"a.rs": "1" * 64}),
                patch.object(v03_v10, "_run_v03_execution_pass", side_effect=[same_pass, dict(same_pass, phase="after")]),
                patch.object(v03_v10, "stage_disposable_repo_copy"),
                patch.object(v03_v10, "apply_single_control_edit", return_value="diff"),
                patch.object(v03_v10, "rebuild_ordinary_desktop", return_value=(fake_bin, fake_test)),
                self.assertRaisesRegex(RuntimeError, "identical to BEFORE binary"),
            ):
                v03_v10.run_v03(
                    work_dir=root / "v03-work",
                    iris_bin=fake_bin,
                    desktop_test=fake_test,
                    pdf_worker=fake_worker,
                    packages_dir=pkgs,
                    repo_root=v03_v10.REPO_ROOT,
                )

            # 5. _verify_ordinary_binary_baseline rejects devtools (IR-124)
            def devtools_run(cmd, **kwargs):
                if "--check-startup" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="startup ok, idle, closed\n", stderr="")
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="temporary profile selection rejected\n")

            with (
                patch.object(b3.subprocess, "run", side_effect=devtools_run),
                self.assertRaisesRegex(RuntimeError, "not devtools"),
            ):
                webdav._verify_ordinary_binary_baseline(fake_bin, root)

    def test_cli_help_exits_cleanly_for_both_batch4_harnesses(self):
        for script in ("scripts/probe_batch4_webdav_v02.py", "scripts/probe_batch4_v03_v10.py"):
            with self.subTest(script=script):
                res = subprocess.run(
                    [sys.executable, "-B", str(v03_v10.REPO_ROOT / script), "--help"],
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertEqual(res.returncode, 0, res.stderr)


if __name__ == "__main__":
    unittest.main()
