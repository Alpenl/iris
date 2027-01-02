#!/usr/bin/env python3
"""Real-protocol WebDAV (V02) and frozen external-author handoff (M3-2j / V04) probe harness.

Pure Python standard library only (runs identically on macOS Python 3 and
Windows Vicon embedded Python 3.12). Reuses the RFC 8032 Ed25519 signer and
ordinary-build helpers from `scripts/probe_batch3_plugins.py`.

Features:
  - Real loopback HTTP WebDAV server supporting HTTP Basic (RFC 7617) and
    HTTP Digest (RFC 7616 SHA-256 and MD5 with `qop="auth"`, `nonce`,
    strictly-increasing `nc`, `opaque`, and `stale=true` nonce rotation).
  - Strict `401 Unauthorized` + `WWW-Authenticate` on unauthenticated or bad
    credentials; `PROPFIND Depth: 1` returning an 80-page synthetic valid PDF,
    an unknown-format file (`.cards` / `--extra-file` / `--external-file`),
    and an extensionless `%PDF-` file with ZERO suffix filtering.
  - `GET` with `Range`, `If-Match`, strong `ETag`, `Cache-Control: no-store`,
    and structured request/auth audit log asserting ZERO plaintext password
    leakage in URLs/paths/logs and ZERO fetches after disconnect/revoke.

Subcommands:
  freeze-handoff  Stage the 5 prescribed M3-2j/V04 frozen inputs outside the
                  repo, including --webdav-package, and write
                  `FROZEN-INPUTS.json` with exact SHA-256 digests.
  verify-frozen   Re-hash all 5 frozen inputs against `FROZEN-INPUTS.json`
                  to prove byte-identity before & after the external challenge.
  verify-webdav   Exercise the real loopback Basic + Digest WebDAV servers
                  against the ordinary desktop binary/test binary and real
                  `iris-pdf-worker` (plus optional `--external-package` and
                  optional `--windows-uia` check).
  serve           Run a standalone loopback authenticated WebDAV server.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from threading import Lock, Thread
import time
from urllib.parse import quote, unquote
from xml.sax.saxutils import escape as xml_escape
import zipfile

if __package__:
    from . import probe_batch3_plugins as b3
else:
    import probe_batch3_plugins as b3


REPO_ROOT = Path(__file__).resolve().parents[1]

# Exact 5 prescribed M3-2j / V04 frozen input categories.
FROZEN_INPUT_CATEGORIES: tuple[str, ...] = (
    "host",
    "sdk",
    "webdav",
    "author_tools",
    "public_reference",
)

# Paths that must NEVER appear inside a staged external-author handoff directory.
FORBIDDEN_INTERNAL_SEGMENTS: frozenset[str] = frozenset(
    {
        ".git",
        "apps",
        "iris-app",
        "iris-base",
        "iris-core",
        "iris-data",
        "iris-media",
        "iris-mpv",
        "iris-plugin-host",
        "iris-script",
        "iris-updater",
    }
)

DEFAULT_UNKNOWN_FILENAME = "deck.cards"
DEFAULT_UNKNOWN_BYTES = (
    b"IRISCARDS1\n"
    b"TITLE: External Format Deck\n"
    b"CARD: 1 | First synthetic unknown-format card\n"
    b"CARD: 2 | Second synthetic unknown-format card\n"
)

WEBDAV_EXTERNAL_PROBE_TEST = "ui::plugins::viewers::execution::tests::probe_batch4_external_webdav_v02"


# ---------------------------------------------------------------------------
# Deterministic 80-page synthetic PDF (exact port of
# `tests/probes/pdf_component/fixture.rs::sample`) so `iris-pdf-worker`
# renders pages 3 & 80 cleanly (2048x1024, page 2 rotated 90 deg -> 1024x2048)
# without reading any system fonts.
# ---------------------------------------------------------------------------
def _pdf_stream(data: str) -> str:
    encoded = data.encode("ascii")
    return f"<< /Length {len(encoded)} >>\nstream\n{data}endstream"


def _pdf_font(start: int) -> tuple[str, list[str]]:
    glyphs: list[tuple[int, str, list[int]]] = [
        (ord(" "), "space", [0, 0, 0, 0, 0, 0, 0]),
        (ord("0"), "zero", [14, 17, 19, 21, 25, 17, 14]),
        (ord("1"), "one", [4, 12, 4, 4, 4, 4, 14]),
        (ord("2"), "two", [14, 17, 1, 2, 4, 8, 31]),
        (ord("3"), "three", [30, 1, 1, 14, 1, 1, 30]),
        (ord("4"), "four", [2, 6, 10, 18, 31, 2, 2]),
        (ord("5"), "five", [31, 16, 16, 30, 1, 1, 30]),
        (ord("6"), "six", [14, 16, 16, 30, 17, 17, 14]),
        (ord("7"), "seven", [31, 1, 2, 4, 8, 8, 8]),
        (ord("8"), "eight", [14, 17, 17, 14, 17, 17, 14]),
        (ord("9"), "nine", [14, 17, 17, 15, 1, 1, 14]),
        (ord("P"), "P", [30, 17, 17, 30, 16, 16, 16]),
        (ord("a"), "a", [0, 0, 14, 1, 15, 17, 15]),
        (ord("e"), "e", [0, 0, 14, 17, 31, 16, 14]),
        (ord("g"), "g", [0, 14, 17, 17, 15, 1, 14]),
    ]
    procedures: list[str] = []
    encoding: list[str] = []
    unicode_lines = [
        "/CIDInit /ProcSet findresource begin",
        "12 dict begin",
        "begincmap",
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def",
        "/CMapName /Test def",
        "/CMapType 2 def",
        "1 begincodespacerange",
        "<00> <ff>",
        "endcodespacerange",
        f"{len(glyphs)} beginbfchar",
    ]
    objects: list[str] = []
    for idx, (code, name, rows) in enumerate(glyphs):
        procedures.append(f" /{name} {start + idx} 0 R")
        encoding.append(f" {code} /{name}")
        unicode_lines.append(f"<{code:02X}> <00{code:02X}>")
        drawing = ["6 0 0 0 5 7 d1"]
        for row_idx, bits in enumerate(rows):
            for x in range(5):
                if bits & (16 >> x):
                    drawing.append(f"{x} {6 - row_idx} 1 1 re f")
        objects.append(_pdf_stream("\n".join(drawing) + "\n"))
    unicode_lines.extend(
        [
            "endbfchar",
            "endcmap",
            "CMapName currentdict /CMap defineresource pop",
            "end",
            "end",
        ]
    )
    cmap_obj = start + len(objects)
    objects.append(_pdf_stream("\n".join(unicode_lines) + "\n"))
    widths = "6 " * 72
    descriptor = (
        "<< /Type /FontDescriptor /FontName /IrisProbe /FontBBox [0 0 625 875] "
        "/Flags 32 /Ascent 875 /Descent -125 /CapHeight 875 /ItalicAngle 0 /StemV 125 >>"
    )
    dictionary = (
        f"<< /Type /Font /Subtype /Type3 /Name /IrisProbe /BaseFont /IrisProbe "
        f"/FontDescriptor {descriptor} /FontBBox [0 0 5 7] "
        f"/FontMatrix [0.125 0 0 0.125 0 0] /FirstChar 32 /LastChar 103 "
        f"/Widths [{widths}] /Resources << >> "
        f"/CharProcs <<{''.join(procedures)} >> "
        f"/Encoding << /Type /Encoding /Differences [{''.join(encoding)}] >> "
        f"/ToUnicode {cmap_obj} 0 R >>"
    )
    return dictionary, objects


def generate_sample_pdf(count: int = 80) -> bytes:
    """Generate a valid synthetic PDF matching `tests/probes/pdf_component/fixture.rs`."""
    if count < 1:
        raise ValueError("PDF page count must be >= 1")
    font_dict, extra = _pdf_font(4 + count * 2)
    pages = "".join(f"{4 + i * 2} 0 R " for i in range(count))
    objects: list[str] = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        f"<< /Type /Pages /Count {count} /Kids [{pages}] >>",
        font_dict,
    ]
    for i in range(count):
        content_obj = 5 + i * 2
        angle = 90 if i == 1 else 0
        objects.append(
            f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Rotate {angle} "
            f"/Contents {content_obj} 0 R /Resources << /Font << /F1 3 0 R >> >> >>"
        )
        drawing = "1 0 0 rg 0 50 100 50 re f\n0 0 1 rg 100 0 100 50 re f\n"
        if i != 0:
            drawing += f"0 0 0 rg BT /F1 12 Tf 106 72 Td (Page {i + 1}) Tj ET\n"
        objects.append(_pdf_stream(drawing))
    objects.extend(extra)

    chunks: list[bytes] = [b"%PDF-1.7\n"]
    if count == 80:
        # Force multiple bounded range reads (> 1 MiB) identically to fixture.rs.
        comment_line = ("%" + ("x" * 126) + "\n").encode("ascii")
        chunks.append(comment_line * 8192)
    pdf = bytearray(b"".join(chunks))

    xref_lines = ["0000000000 65535 f \n"]
    size = len(objects) + 1
    for index, obj in enumerate(objects, start=1):
        xref_lines.append(f"{len(pdf):010d} 00000 n \n")
        pdf.extend(f"{index} 0 obj\n{obj}\nendobj\n".encode("ascii"))
    startxref = len(pdf)
    xref_text = "".join(xref_lines)
    pdf.extend(
        f"xref\n0 {size}\n{xref_text}trailer\n<< /Size {size} /Root 1 0 R >>\n"
        f"startxref\n{startxref}\n%%EOF\n".encode("ascii")
    )
    return bytes(pdf)


# ---------------------------------------------------------------------------
# Real RFC 7617 Basic + RFC 7616 Digest (SHA-256 & MD5, qop="auth", nc,
# stale=true nonce rotation) Loopback HTTP WebDAV Server
# ---------------------------------------------------------------------------
_RANGE_RE = re.compile(r"^bytes=(\d+)-(\d+)$")


def _hash_digest_hex(algorithm: str, data: bytes) -> str:
    alg = algorithm.upper()
    if alg in ("SHA-256", "SHA-256-SESS"):
        return hashlib.sha256(data).hexdigest()
    if alg in ("MD5", "MD5-SESS"):
        return hashlib.md5(data).hexdigest()  # noqa: S324 - RFC 7616 interop test only
    raise ValueError(f"unsupported Digest algorithm: {algorithm}")


def parse_digest_auth_header(header: str) -> dict[str, str] | None:
    """Parse an `Authorization: Digest ...` header into lowercase-keyed params."""
    stripped = header.strip()
    if not stripped[:6].lower() == "digest" or (len(stripped) > 6 and stripped[6] not in (" ", "\t")):
        return None
    rest = stripped[6:].strip()
    params: dict[str, str] = {}
    pos = 0
    n = len(rest)
    while pos < n:
        while pos < n and rest[pos] in (" ", "\t", ","):
            pos += 1
        if pos >= n:
            break
        eq = rest.find("=", pos)
        if eq == -1:
            return None
        key = rest[pos:eq].strip().lower()
        if not key or key in params:
            return None
        pos = eq + 1
        while pos < n and rest[pos] in (" ", "\t"):
            pos += 1
        if pos >= n:
            return None
        if rest[pos] == '"':
            pos += 1
            buf: list[str] = []
            closed = False
            while pos < n:
                ch = rest[pos]
                if ch == "\\":
                    pos += 1
                    if pos >= n:
                        return None
                    buf.append(rest[pos])
                    pos += 1
                elif ch == '"':
                    pos += 1
                    closed = True
                    break
                else:
                    buf.append(ch)
                    pos += 1
            if not closed:
                return None
            value = "".join(buf)
        else:
            start = pos
            while pos < n and rest[pos] not in (",", " ", "\t"):
                pos += 1
            value = rest[start:pos]
        params[key] = value
        while pos < n and rest[pos] in (" ", "\t"):
            pos += 1
        if pos < n:
            if rest[pos] != ",":
                return None
            pos += 1
    return params if params else None


def compute_digest_response(
    *,
    username: str,
    password: str,
    realm: str,
    method: str,
    uri: str,
    nonce: str,
    algorithm: str = "SHA-256",
    qop: str | None = "auth",
    nc: str | None = None,
    cnonce: str | None = None,
) -> str:
    """Compute an RFC 7616 Digest response MAC (SHA-256, SHA-256-sess, MD5, MD5-sess)."""
    alg = algorithm.upper()
    ha1 = _hash_digest_hex(alg, f"{username}:{realm}:{password}".encode("utf-8"))
    if alg.endswith("-SESS"):
        if not cnonce:
            raise ValueError("cnonce required for -sess algorithm")
        ha1 = _hash_digest_hex(alg, f"{ha1}:{nonce}:{cnonce}".encode("utf-8"))
    ha2 = _hash_digest_hex(alg, f"{method}:{uri}".encode("utf-8"))
    if qop == "auth":
        if not nc or not cnonce:
            raise ValueError("nc and cnonce required for qop=auth")
        raw = f"{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}".encode("utf-8")
    elif qop is None:
        raw = f"{ha1}:{nonce}:{ha2}".encode("utf-8")
    else:
        raise ValueError(f"unsupported qop: {qop}")
    return _hash_digest_hex(alg, raw)


def _protected_output(username, *passwords):
    return tuple(value for password in passwords for value in (
        password, quote(password, safe=""), base64.b64encode(f"{username}:{password}".encode()).decode("ascii")
    ))


class LoopbackWebDavServer:
    """Real loopback HTTP WebDAV server supporting RFC 7617 Basic and RFC 7616 Digest."""

    def __init__(
        self,
        *,
        files: dict[str, bytes],
        auth_mode: str = "digest",
        username: str = "alice",
        password: str = "probe-secret",
        realm: str = "Iris Probe WebDAV",
        rotate_nonce_after_gets: int | None = None,
        revoke_marker_path: Path | None = None,
    ) -> None:
        if auth_mode not in ("basic", "digest", "digest_md5", "multi"):
            raise ValueError(f"unsupported auth_mode: {auth_mode}")
        if not username:
            raise ValueError("username must be non-empty")
        self.auth_mode = auth_mode
        self.username = username
        self.password = password
        self._private_values = _protected_output(username, password) if password else ()
        self.realm = realm
        self.rotate_nonce_after_gets = rotate_nonce_after_gets
        self.revoke_marker_path = revoke_marker_path

        self._lock = Lock()
        self.files: dict[str, bytes] = dict(files)
        self.etags: dict[str, str] = {name: b3.sha256_bytes(data) for name, data in self.files.items()}
        self.active_nonces: set[str] = set()
        self.stale_nonces: set[str] = set()
        self.opaque: str = secrets.token_hex(16)
        self.nonce_nc: dict[str, int] = {}
        self.successful_digest_gets: int = 0
        self.stale_challenges_sent: int = 0
        self.nonce_rotations: int = 0
        self.revoked: bool = False
        self.post_revoke_requests: list[dict] = []
        self.audit_log: list[dict] = []

        self._server: ThreadingHTTPServer | None = None
        self._thread: Thread | None = None

    @property
    def port(self) -> int:
        if self._server is None:
            raise RuntimeError("server not started")
        return int(self._server.server_address[1])

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}/dav/"

    def start(self) -> "LoopbackWebDavServer":
        if self._server is not None:
            return self
        state = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *unused):
                pass

            def _record(
                self,
                *,
                method: str,
                path: str,
                auth_scheme: str | None,
                authenticated: bool,
                status: int,
                range_hdr: str | None = None,
                stale: bool = False,
                nc: str | None = None,
            ) -> None:
                entry = {
                    "method": method,
                    "path": path,
                    "auth_scheme": auth_scheme,
                    "authenticated": authenticated,
                    "status": status,
                    "range": range_hdr,
                    "stale_challenge": stale,
                    "nc": nc,
                    "url_leaks_secret": any(value in path for value in state._private_values),
                }
                with state._lock:
                    state.audit_log.append(entry)
                    is_revoked = state.revoked or (
                        state.revoke_marker_path is not None and state.revoke_marker_path.exists()
                    )
                    if is_revoked:
                        state.post_revoke_requests.append(entry)

            def _send_bytes(
                self,
                status: int,
                body: bytes,
                headers: dict[str, str] | None = None,
            ) -> None:
                self.send_response(status)
                if headers:
                    for key, value in headers.items():
                        self.send_header(key, value)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                if body:
                    try:
                        self.wfile.write(body)
                    except (BrokenPipeError, ConnectionError, OSError):
                        pass

            def _www_authenticate(self, *, stale: bool = False) -> str:
                if state.auth_mode == "basic":
                    return f'Basic realm="{state.realm}", charset="UTF-8"'
                alg = "MD5" if state.auth_mode == "digest_md5" else "SHA-256"
                with state._lock:
                    nonce = secrets.token_hex(16)
                    state.active_nonces.add(nonce)
                    opaque = state.opaque
                    if stale:
                        state.stale_challenges_sent += 1
                digest_hdr = (
                    f'Digest realm="{state.realm}", qop="auth", algorithm={alg}, '
                    f'nonce="{nonce}", opaque="{opaque}"'
                )
                if stale:
                    digest_hdr += ", stale=true"
                if state.auth_mode == "multi":
                    return f'{digest_hdr}, Basic realm="{state.realm}", charset="UTF-8"'
                return digest_hdr

            def _check_auth(self, method: str) -> tuple[bool, str | None, bool, str | None, str | None]:
                """Returns (ok, scheme, stale_challenge, nc_str, nonce)."""
                auth = self.headers.get("Authorization")
                if not auth:
                    return False, None, False, None, None
                scheme = auth.strip().split(None, 1)[0].lower()

                if scheme == "basic":
                    if state.auth_mode not in ("basic", "multi"):
                        return False, "basic", False, None, None
                    parts = auth.strip().split(None, 1)
                    if len(parts) != 2:
                        return False, "basic", False, None, None
                    try:
                        decoded = base64.b64decode(parts[1].strip(), validate=True).decode("utf-8")
                    except (ValueError, UnicodeDecodeError):
                        return False, "basic", False, None, None
                    expected = f"{state.username}:{state.password}"
                    ok = hmac.compare_digest(decoded, expected)
                    return ok, "basic", False, None, None

                if scheme == "digest":
                    if state.auth_mode not in ("digest", "digest_md5", "multi"):
                        return False, "digest", False, None, None
                    params = parse_digest_auth_header(auth)
                    if not params:
                        return False, "digest", False, None, None
                    expected_alg = "MD5" if state.auth_mode == "digest_md5" else "SHA-256"
                    alg = params.get("algorithm", "MD5").upper()
                    if alg != expected_alg:
                        return False, "digest", False, None, None
                    if params.get("username") != state.username:
                        return False, "digest", False, params.get("nc"), params.get("nonce")
                    if params.get("realm") != state.realm:
                        return False, "digest", False, params.get("nc"), params.get("nonce")
                    if params.get("uri") != self.path:
                        return False, "digest", False, params.get("nc"), params.get("nonce")
                    if params.get("qop", "").lower() != "auth":
                        return False, "digest", False, params.get("nc"), params.get("nonce")
                    nc_str = params.get("nc", "")
                    cnonce = params.get("cnonce", "")
                    nonce = params.get("nonce", "")
                    response = params.get("response", "")
                    if not (
                        re.fullmatch(r"[0-9a-fA-F]{8}", nc_str)
                        and cnonce
                        and nonce
                        and response
                    ):
                        return False, "digest", False, nc_str, nonce
                    with state._lock:
                        opaque = state.opaque
                        is_active = nonce in state.active_nonces
                        is_stale = nonce in state.stale_nonces
                    if params.get("opaque") != opaque:
                        return False, "digest", False, nc_str, nonce

                    expected_resp = compute_digest_response(
                        username=state.username,
                        password=state.password,
                        realm=state.realm,
                        method=method,
                        uri=self.path,
                        nonce=nonce,
                        algorithm=alg,
                        qop="auth",
                        nc=nc_str,
                        cnonce=cnonce,
                    )
                    mac_ok = hmac.compare_digest(response.lower(), expected_resp.lower())
                    if not mac_ok:
                        return False, "digest", False, nc_str, nonce

                    if not is_active:
                        # Valid credentials against a rotated previous nonce -> RFC 7616 stale=true!
                        return False, "digest", is_stale, nc_str, nonce

                    nc_val = int(nc_str, 16)
                    if nc_val <= 0:
                        return False, "digest", False, nc_str, nonce
                    with state._lock:
                        prev_nc = state.nonce_nc.get(nonce, 0)
                        if nc_val <= prev_nc:
                            # Replay of same or lower nc must be rejected.
                            return False, "digest", False, nc_str, nonce
                        state.nonce_nc[nonce] = nc_val
                    return True, "digest", False, nc_str, nonce

                return False, scheme, False, None, None

            def _drain_body(self) -> None:
                raw_len = self.headers.get("Content-Length")
                if raw_len:
                    try:
                        size = int(raw_len)
                    except ValueError:
                        return
                    if 0 < size <= 65536:
                        self.rfile.read(size)

            def do_PROPFIND(self):
                self._drain_body()
                ok, scheme, stale, nc_str, _nonce = self._check_auth("PROPFIND")
                if not ok:
                    hdr = self._www_authenticate(stale=stale)
                    self._record(
                        method="PROPFIND",
                        path=self.path,
                        auth_scheme=scheme,
                        authenticated=False,
                        status=401,
                        stale=stale,
                        nc=nc_str,
                    )
                    self._send_bytes(
                        401,
                        b"Unauthorized",
                        {"WWW-Authenticate": hdr, "Cache-Control": "no-store"},
                    )
                    return

                if self.path not in ("/dav/", "/dav") or self.headers.get("Depth") != "1":
                    self._record(
                        method="PROPFIND",
                        path=self.path,
                        auth_scheme=scheme,
                        authenticated=True,
                        status=404,
                        nc=nc_str,
                    )
                    self._send_bytes(404, b"Not Found", {"Cache-Control": "no-store"})
                    return

                with state._lock:
                    snapshot = [(name, len(data), state.etags[name]) for name, data in sorted(state.files.items())]

                rows = []
                for name, size, etag in snapshot:
                    href = "/dav/" + quote(name, safe="")
                    rows.append(
                        f"<response><href>{xml_escape(href)}</href><propstat><prop>"
                        f"<getcontentlength>{size}</getcontentlength>"
                        f'<getetag>"{etag}"</getetag>'
                        "</prop><status>HTTP/1.1 200 OK</status></propstat></response>"
                    )
                body = f'<multistatus xmlns="DAV:">{"".join(rows)}</multistatus>'.encode("utf-8")
                self._record(
                    method="PROPFIND",
                    path=self.path,
                    auth_scheme=scheme,
                    authenticated=True,
                    status=207,
                    nc=nc_str,
                )
                self._send_bytes(
                    207,
                    body,
                    {
                        "Content-Type": "application/xml; charset=utf-8",
                        "Cache-Control": "no-store",
                    },
                )

            def do_GET(self):
                range_hdr = self.headers.get("Range")
                ok, scheme, stale, nc_str, used_nonce = self._check_auth("GET")
                if not ok:
                    hdr = self._www_authenticate(stale=stale)
                    self._record(
                        method="GET",
                        path=self.path,
                        auth_scheme=scheme,
                        authenticated=False,
                        status=401,
                        range_hdr=range_hdr,
                        stale=stale,
                        nc=nc_str,
                    )
                    self._send_bytes(
                        401,
                        b"Unauthorized",
                        {"WWW-Authenticate": hdr, "Cache-Control": "no-store"},
                    )
                    return

                if not self.path.startswith("/dav/"):
                    self._record(
                        method="GET",
                        path=self.path,
                        auth_scheme=scheme,
                        authenticated=True,
                        status=404,
                        range_hdr=range_hdr,
                        nc=nc_str,
                    )
                    self._send_bytes(404, b"Not Found", {"Cache-Control": "no-store"})
                    return

                name = unquote(self.path[len("/dav/"):])
                with state._lock:
                    data = state.files.get(name)
                    etag = state.etags.get(name)
                if data is None or etag is None:
                    self._record(
                        method="GET",
                        path=self.path,
                        auth_scheme=scheme,
                        authenticated=True,
                        status=404,
                        range_hdr=range_hdr,
                        nc=nc_str,
                    )
                    self._send_bytes(404, b"Not Found", {"Cache-Control": "no-store"})
                    return

                strong_etag = f'"{etag}"'
                if_match = self.headers.get("If-Match")
                if if_match is not None and if_match.strip() != strong_etag:
                    self._record(
                        method="GET",
                        path=self.path,
                        auth_scheme=scheme,
                        authenticated=True,
                        status=412,
                        range_hdr=range_hdr,
                        nc=nc_str,
                    )
                    self._send_bytes(412, b"Precondition Failed", {"Cache-Control": "no-store"})
                    return

                total = len(data)
                if range_hdr is not None:
                    match = _RANGE_RE.fullmatch(range_hdr.strip())
                    if not match:
                        self._record(
                            method="GET",
                            path=self.path,
                            auth_scheme=scheme,
                            authenticated=True,
                            status=416,
                            range_hdr=range_hdr,
                            nc=nc_str,
                        )
                        self._send_bytes(416, b"Range Not Satisfiable", {"Cache-Control": "no-store"})
                        return
                    start = int(match.group(1))
                    end = int(match.group(2))
                    if start > end or end >= total:
                        self._record(
                            method="GET",
                            path=self.path,
                            auth_scheme=scheme,
                            authenticated=True,
                            status=416,
                            range_hdr=range_hdr,
                            nc=nc_str,
                        )
                        self._send_bytes(416, b"Range Not Satisfiable", {"Cache-Control": "no-store"})
                        return
                    chunk = data[start : end + 1]
                    status = 206
                    resp_headers = {
                        "ETag": strong_etag,
                        "Cache-Control": "no-store",
                        "Content-Range": f"bytes {start}-{end}/{total}",
                    }
                else:
                    chunk = data
                    status = 200
                    resp_headers = {
                        "ETag": strong_etag,
                        "Cache-Control": "no-store",
                    }

                if scheme == "digest" and used_nonce:
                    with state._lock:
                        state.successful_digest_gets += 1
                        if (
                            state.rotate_nonce_after_gets is not None
                            and state.successful_digest_gets == state.rotate_nonce_after_gets
                            and used_nonce in state.active_nonces
                        ):
                            state.active_nonces.remove(used_nonce)
                            state.stale_nonces.add(used_nonce)
                            state.nonce_rotations += 1

                self._record(
                    method="GET",
                    path=self.path,
                    auth_scheme=scheme,
                    authenticated=True,
                    status=status,
                    range_hdr=range_hdr,
                    nc=nc_str,
                )
                self._send_bytes(status, chunk, resp_headers)

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self

    def rotate_all_nonces(self) -> int:
        with self._lock:
            count = len(self.active_nonces)
            self.stale_nonces.update(self.active_nonces)
            self.active_nonces.clear()
            if count:
                self.nonce_rotations += 1
            return count

    def mark_revoked(self) -> None:
        with self._lock:
            self.revoked = True

    def snapshot_audit(self) -> dict:
        with self._lock:
            log = list(self.audit_log)
            post_revoke = list(self.post_revoke_requests)
            return {
                "auth_mode": self.auth_mode,
                "total_requests": len(log),
                "unauthorized_401_count": sum(1 for r in log if r["status"] == 401),
                "propfind_207_count": sum(1 for r in log if r["method"] == "PROPFIND" and r["status"] == 207),
                "get_206_count": sum(1 for r in log if r["method"] == "GET" and r["status"] == 206),
                "stale_challenges_sent": self.stale_challenges_sent,
                "nonce_rotations": self.nonce_rotations,
                "post_revoke_request_count": len(post_revoke),
                "url_secret_leaks": sum(1 for r in log if r["url_leaks_secret"]),
                "audit_log": log,
            }

    def assert_no_secret_leakage(self, extra_texts: tuple[str, ...] = ()) -> None:
        snap = self.snapshot_audit()
        if snap["url_secret_leaks"] != 0:
            raise RuntimeError("plaintext password leaked into WebDAV request URL/path")
        serialized_log = json.dumps(snap["audit_log"], sort_keys=True)
        if any(value in serialized_log for value in self._private_values):
            raise RuntimeError("credential leaked into WebDAV audit log")
        for idx, text in enumerate(extra_texts):
            if any(value in text for value in self._private_values):
                raise RuntimeError(f"credential leaked into captured output #{idx}")

    def stop(self) -> None:
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
            self._server = None
        if self._thread is not None:
            self._thread.join(timeout=5)
            self._thread = None

    def __enter__(self) -> "LoopbackWebDavServer":
        return self.start()

    def __exit__(self, *unused) -> None:
        self.stop()


# ---------------------------------------------------------------------------
# M3-2j / V04: Freeze & Verify the 5 Prescribed External-Author Handoff Inputs
# ---------------------------------------------------------------------------
def _copy_filtered_tree(src: Path, dst: Path, *, skip_dirs: frozenset[str]) -> None:
    if not src.is_dir():
        raise FileNotFoundError(f"missing source directory: {src}")
    for current, subdirs, files in os.walk(src):
        subdirs[:] = sorted(d for d in subdirs if d not in skip_dirs)
        rel_dir = Path(current).relative_to(src)
        target_dir = dst / rel_dir
        target_dir.mkdir(parents=True, exist_ok=True)
        for name in sorted(files):
            if name in (".DS_Store",):
                continue
            src_file = Path(current) / name
            if src_file.is_symlink():
                raise ValueError(f"refusing symlink in frozen handoff input: {src_file}")
            dst_file = target_dir / name
            shutil.copy2(src_file, dst_file)


def _hash_directory_tree(root: Path) -> tuple[dict[str, str], str]:
    """Deterministically hash all files under `root` (rejects symlinks)."""
    if not root.is_dir() or root.is_symlink():
        raise ValueError(f"frozen input directory missing or symlinked: {root}")
    files: dict[str, str] = {}
    for current, subdirs, names in os.walk(root):
        subdirs.sort()
        for sub in subdirs:
            if (Path(current) / sub).is_symlink():
                raise ValueError(f"unexpected symlink directory inside frozen input: {Path(current) / sub}")
        for name in sorted(names):
            path = Path(current) / name
            if path.is_symlink() or not path.is_file():
                raise ValueError(f"unexpected non-regular entry inside frozen input: {path}")
            rel = path.relative_to(root).as_posix()
            files[rel] = b3.sha256_file(path)
    if not files:
        raise ValueError(f"frozen input directory is empty: {root}")
    hasher = hashlib.sha256()
    for rel, digest in sorted(files.items()):
        hasher.update(rel.encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(digest.encode("ascii"))
        hasher.update(b"\n")
    return files, hasher.hexdigest()


def _assert_zero_host_internals(staged_root: Path) -> None:
    for path in staged_root.rglob("*"):
        parts = set(path.relative_to(staged_root).parts)
        forbidden = parts & FORBIDDEN_INTERNAL_SEGMENTS
        if forbidden:
            raise RuntimeError(
                f"host internal source path leaked into external-author freeze: "
                f"{path.relative_to(staged_root).as_posix()} ({sorted(forbidden)})"
            )


def _git_head_commit(repo_root: Path) -> str | None:
    result = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        timeout=10,
    )
    return result.stdout.strip() if result.returncode == 0 else None


def source_candidate(repo_root: Path = REPO_ROOT) -> tuple[dict, bytes]:
    """Current two-file candidate, without release approval."""
    if __package__:
        from .official_packages import legacy
        from .release.next_install import _small
    else:
        from official_packages import legacy
        from release.next_install import _small

    project = repo_root / "plugins/bundled/webdav"
    parts = {name: _small(project / name) for name in ("plugin.json", "plugin.js")}
    return legacy.parse_evidence_json(parts["plugin.json"]), legacy.packed(parts)


def checked_webdav_candidate(path: Path, repo_root: Path = REPO_ROOT) -> tuple[dict, bytes]:
    """Pin the exact two-file public candidate, including archive metadata."""
    if __package__:
        from .release.next_install import _small
    else:
        from release.next_install import _small
    manifest, expected = source_candidate(repo_root)
    filename = f"{manifest['id']}-v{manifest['version']}.irisplugin"
    if path.name != filename or _small(path) != expected:
        raise ValueError(f"--webdav-package must match the exact source candidate {filename}")
    return manifest, expected


def _portable_guide(source: str, out_dir: Path) -> str:
    """Only export the author section and explicitly shipped, local links."""
    guide, boundary, _ = source.partition("<!-- repository-only -->")
    if not boundary:
        raise ValueError("missing author guide boundary")
    links = {
        "../../tests/fixtures/sdk/0.0.10/zh-Hans.md": "sdk/0.0.10/zh-Hans.md",
        "templates/viewer.md": "../sdk/README.md",
        "tests/author_archive.py": "../author_tools/author_archive.py",
    }
    guide = re.sub(r"\]\(([^)]+)\)", lambda m: "](" + links.get(m[1], m[1]) + ")", guide)
    guide = (
        "本目录中的 [SDK 索引](sdk/README.md) 可单独阅读。以下命令请在独立空目录中运行，"
        "将 `iris-cli` 换成已核对的 `author_tools/iris-cli` 绝对路径，"
        "将 `example-reference` 换成 `public_reference/sdk` 的完整路径。"
        "Rust 示例请复制整个 `sdk` 目录后按副本内的 [说明](../sdk/README.md) 操作。"
        "请勿改写冻结原件。随附的 [WebDAV 候选说明](../webdav/README.md) 记录其授权边界。\n\n"
        + guide.rstrip() + "\n"
    )
    for href in re.findall(r"\]\(([^)]+)\)", guide):
        target = (out_dir / "public_reference" / href).resolve()
        if (Path(href).is_absolute() or "\\" in href or ":" in href
                or not target.is_relative_to(out_dir) or not target.is_file()):
            raise ValueError("broken or external link in exported author guide")
    return guide


def freeze_handoff(
    out_dir: Path,
    *,
    iris_bin: Path,
    iris_cli: Path,
    webdav_package: Path,
    deno_bin: Path | None = None,
    vendor_cargo: Path | None = None,
    cargo_target_dir: Path | None = None,
    pdf_worker: Path | None = None,
    repo_root: Path = REPO_ROOT,
) -> dict:
    """Stage the 5 prescribed M3-2j / V04 frozen inputs OUTSIDE the repo and write FROZEN-INPUTS.json."""
    repo_root = repo_root.resolve(strict=True)
    out_dir = out_dir.resolve()
    if out_dir == repo_root or out_dir.is_relative_to(repo_root):
        raise ValueError(f"--out must be OUTSIDE the repository checkout ({repo_root}), got: {out_dir}")
    if out_dir.exists() and any(out_dir.iterdir()):
        raise ValueError(f"--out must be a new or empty directory: {out_dir}")

    provider, candidate = checked_webdav_candidate(webdav_package, repo_root)
    # The checked-in generator is trusted. Never import Python from a caller's snapshot.
    if str(REPO_ROOT) not in sys.path:
        sys.path.insert(0, str(REPO_ROOT))
    from tools.cli import sdk_reference as sdk
    artifacts = sdk.verify(repo_root, repo_root / sdk.FIXTURES)
    if vendor_cargo is not None:
        sdk.check_cargo(vendor_cargo, out_dir)
    iris_bin = iris_bin.resolve(strict=True)
    iris_cli = iris_cli.resolve(strict=True)
    if deno_bin is not None:
        deno_bin = deno_bin.resolve(strict=True)
    if pdf_worker is not None:
        pdf_worker = pdf_worker.resolve(strict=True)

    out_dir.mkdir(parents=True, exist_ok=True)
    skip_build = frozenset({"target", "__pycache__", "node_modules", ".git"})

    # 1. `host`: frozen ordinary host binary (and sibling pdf-worker if present/provided)
    host_dir = out_dir / "host"
    host_dir.mkdir()
    shutil.copy2(iris_bin, host_dir / iris_bin.name)
    worker_src = pdf_worker
    if worker_src is None:
        worker_name = "iris-pdf-worker.exe" if iris_bin.suffix.lower() == ".exe" else "iris-pdf-worker"
        sibling = iris_bin.parent / worker_name
        if sibling.is_file():
            worker_src = sibling
    if worker_src is not None:
        shutil.copy2(worker_src, host_dir / worker_src.name)
        worker_digest = b3.sha256_file(worker_src)
        (host_dir / "iris-pdf-worker.sha256").write_text(
            f"{worker_digest}  {worker_src.name}\n",
            encoding="utf-8",
            newline="\n",
        )

    # 2. A complete, locked copy of the editable viewer and its public SDK.
    sdk_dir = out_dir / "sdk"
    sdk_dir.mkdir()
    _copy_filtered_tree(repo_root / "crates/iris-api", sdk_dir / "crates/iris-api", skip_dirs=skip_build)
    _copy_filtered_tree(
        repo_root / "crates/iris-plugin-sdk", sdk_dir / "crates/iris-plugin-sdk", skip_dirs=skip_build
    )
    _copy_filtered_tree(repo_root / "tools/cli/templates", sdk_dir / "templates", skip_dirs=skip_build)
    shutil.copy2(repo_root / "LICENSE-MIT", sdk_dir / "LICENSE-MIT")
    sdk.write_rust_project(sdk_dir, artifacts, root=repo_root, sources_dir="crates", viewer=True)
    if vendor_cargo is not None:
        sdk.vendor_dependencies(sdk_dir, vendor_cargo)

    # 3. Freeze the actual source package; no official installation approval is implied.
    webdav_dir = out_dir / "webdav"
    webdav_dir.mkdir()
    (webdav_dir / webdav_package.name).write_bytes(candidate)
    shutil.copyfile(repo_root / "plugins/bundled/webdav/README.md", webdav_dir / "README.md")
    legacy_webdav = repo_root / "Resources/Plugins/iris.webdav.irisplugin"
    legacy_index = repo_root / "Resources/Plugins/index.json"
    webdav_summary = {
        "schema_version": 2,
        "model": "installed-source-provider",
        "id": provider["id"],
        "version": provider["version"],
        "api_version": provider["api_version"],
        "archive": webdav_package.name,
        "archive_sha256": hashlib.sha256(candidate).hexdigest(),
        "distribution_approval_included": False,
        "host_binary_name": iris_bin.name,
        "host_binary_sha256": b3.sha256_file(iris_bin),
        "legacy_frozen_webdav_archive_sha256": b3.sha256_file(legacy_webdav),
        "legacy_frozen_plugins_index_sha256": b3.sha256_file(legacy_index),
        "cargo_target_dir_provided": cargo_target_dir is not None,
    }
    (webdav_dir / "webdav-handoff.json").write_text(
        json.dumps(webdav_summary, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    # 4. `author_tools`: `iris-cli` binary (and optional Deno metadata/copy)
    tools_dir = out_dir / "author_tools"
    tools_dir.mkdir()
    shutil.copy2(iris_cli, tools_dir / iris_cli.name)
    (tools_dir / "author_archive.py").write_bytes(sdk.read(repo_root, "tools/cli/tests/author_archive.py"))
    tools_meta: dict[str, object] = {
        "iris_cli": iris_cli.name,
        "iris_cli_sha256": b3.sha256_file(iris_cli),
        "registry_vendored": vendor_cargo is not None,
    }
    if deno_bin is not None:
        if (tools_dir / deno_bin.name).exists() or deno_bin.name == "tools-manifest.json":
            raise ValueError("Deno executable conflicts with another author tool")
        shutil.copy2(deno_bin, tools_dir / deno_bin.name)
        tools_meta["deno"] = deno_bin.name
        tools_meta["deno_sha256"] = b3.sha256_file(deno_bin)
    (tools_dir / "tools-manifest.json").write_text(
        json.dumps(tools_meta, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    # 5. `public_reference`: `tests/fixtures/sdk/` (including `0.0.10/*.md`, schemas, bindings,
    #    historical 0.0.3/0.0.9 snapshots) + `tools/cli/README.md`
    ref_dir = out_dir / "public_reference"
    ref_dir.mkdir()
    sdk.export(ref_dir / "sdk", artifacts)
    guide = _portable_guide(sdk.read(repo_root, "tools/cli/README.md").decode(), out_dir)
    (ref_dir / "CLI-README.md").write_text(guide, encoding="utf-8", newline="\n")

    # Fail closed if any host internal directory slipped into the handoff staging area.
    _assert_zero_host_internals(out_dir)

    inputs_summary: dict[str, dict] = {}
    overall_hasher = hashlib.sha256()
    for category in FROZEN_INPUT_CATEGORIES:
        files_map, agg_sha = _hash_directory_tree(out_dir / category)
        inputs_summary[category] = {
            "aggregate_sha256": agg_sha,
            "file_count": len(files_map),
            "files": files_map,
        }
        overall_hasher.update(f"{category}:{agg_sha}\n".encode("ascii"))

    manifest = {
        "schema_version": 1,
        "repo_commit": _git_head_commit(repo_root),
        "zero_host_internals_verified": True,
        "overall_sha256": overall_hasher.hexdigest(),
        "inputs": inputs_summary,
    }
    manifest_path = out_dir / "FROZEN-INPUTS.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    return {
        "command": "freeze-handoff",
        "manifest": str(manifest_path),
        "manifest_sha256": b3.sha256_file(manifest_path),
        "overall_sha256": manifest["overall_sha256"],
        "categories": {
            cat: {
                "aggregate_sha256": info["aggregate_sha256"],
                "file_count": info["file_count"],
            }
            for cat, info in inputs_summary.items()
        },
        "passed": True,
    }


def verify_frozen(manifest_path: Path, *, manifest_sha256: str | None = None) -> dict:
    """Re-hash all 5 frozen inputs against `FROZEN-INPUTS.json` and fail on any drift."""
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise ValueError("frozen manifest must be a regular file")
    manifest_path = manifest_path.resolve(strict=True)
    staged_root = manifest_path.parent
    if {p.name for p in staged_root.iterdir()} != {*FROZEN_INPUT_CATEGORIES, manifest_path.name}:
        raise ValueError("only the five frozen input categories and manifest are allowed")
    raw = manifest_path.read_bytes()
    digest = hashlib.sha256(raw).hexdigest()
    if manifest_sha256 is not None and manifest_sha256 != digest:
        raise ValueError("frozen manifest SHA-256 differs from independent record")
    manifest = json.loads(raw)
    if manifest.get("schema_version") != 1:
        raise ValueError(f"unsupported FROZEN-INPUTS.json schema_version: {manifest.get('schema_version')!r}")

    expected_inputs = manifest.get("inputs")
    if not isinstance(expected_inputs, dict) or tuple(sorted(expected_inputs)) != tuple(
        sorted(FROZEN_INPUT_CATEGORIES)
    ):
        raise ValueError(
            f"FROZEN-INPUTS.json must declare exact 5 categories {sorted(FROZEN_INPUT_CATEGORIES)}, "
            f"got {sorted(expected_inputs) if isinstance(expected_inputs, dict) else type(expected_inputs).__name__}"
        )

    _assert_zero_host_internals(staged_root)

    overall_hasher = hashlib.sha256()
    mismatches: list[str] = []
    verified_categories: dict[str, dict] = {}
    for category in FROZEN_INPUT_CATEGORIES:
        expected = expected_inputs[category]
        actual_files, actual_agg = _hash_directory_tree(staged_root / category)
        expected_files = expected["files"]
        if expected.get("file_count") != len(actual_files):
            mismatches.append(f"{category}: file count differs")
        if actual_files != expected_files:
            missing = sorted(set(expected_files) - set(actual_files))
            extra = sorted(set(actual_files) - set(expected_files))
            changed = sorted(
                k for k in set(expected_files) & set(actual_files) if expected_files[k] != actual_files[k]
            )
            mismatches.append(
                f"{category}: missing={missing[:5]}, extra={extra[:5]}, changed={changed[:5]}"
            )
        if actual_agg != expected["aggregate_sha256"]:
            mismatches.append(
                f"{category}: aggregate_sha256 expected {expected['aggregate_sha256']} got {actual_agg}"
            )
        overall_hasher.update(f"{category}:{actual_agg}\n".encode("ascii"))
        verified_categories[category] = {
            "aggregate_sha256": actual_agg,
            "file_count": len(actual_files),
            "byte_identical": actual_files == expected_files and actual_agg == expected["aggregate_sha256"],
        }

    actual_overall = overall_hasher.hexdigest()
    if actual_overall != manifest.get("overall_sha256"):
        mismatches.append(
            f"overall_sha256 expected {manifest.get('overall_sha256')} got {actual_overall}"
        )
    if mismatches:
        raise ValueError("frozen input verification failed:\n  " + "\n  ".join(mismatches))

    source_files = expected_inputs["webdav"]["files"]
    handoff = json.loads((staged_root / "webdav/webdav-handoff.json").read_text(encoding="utf-8"))
    archive = handoff.get("archive")
    if (
        handoff.get("schema_version") != 2
        or handoff.get("model") != "installed-source-provider"
        or not isinstance(archive, str)
        or set(source_files) != {"webdav-handoff.json", "README.md", archive}
        or not archive.endswith(".irisplugin")
        or handoff.get("archive_sha256") != source_files[archive]
    ):
        raise ValueError("frozen WebDAV handoff lacks the installed source package")

    return {
        "command": "verify-frozen",
        "manifest": str(manifest_path),
        "manifest_sha256": digest,
        "manifest_digest_matched": manifest_sha256 is not None,
        "overall_sha256": actual_overall,
        "categories": verified_categories,
        "all_5_byte_identical": True,
        "passed": True,
    }


# ---------------------------------------------------------------------------
# External package signing helper (for M3-2j / V04 independent packages)
# ---------------------------------------------------------------------------
def inspect_irisplugin_manifest(archive_path: Path) -> dict:
    with zipfile.ZipFile(archive_path, "r") as zf:
        if "plugin.json" not in zf.namelist():
            raise ValueError(f"{archive_path} missing plugin.json")
        return json.loads(zf.read("plugin.json").decode("utf-8"))


def stage_signed_external_package(out_dir: Path, archive_path: Path) -> dict[str, str]:
    """Sign an independently built `.irisplugin` archive with a disposable RFC 8032 Ed25519 key."""
    archive_path = archive_path.resolve(strict=True)
    manifest = inspect_irisplugin_manifest(archive_path)
    plugin_id = str(manifest.get("id", "")).strip()
    version = str(manifest.get("version", "")).strip()
    if not plugin_id or not version:
        raise ValueError(f"{archive_path}: plugin.json missing id or version")
    seed = secrets.token_bytes(32)
    archive_bytes = archive_path.read_bytes()
    return b3.sign_release(
        out_dir,
        seed,
        plugin_id=plugin_id,
        version=version,
        repository=f"external-challenge/{plugin_id.replace('.', '-')}",
        archive_bytes=archive_bytes,
    )


# ---------------------------------------------------------------------------
# Windows UIA Authenticated WebDAV Smoke Check (optional `--windows-uia`)
# ---------------------------------------------------------------------------
WINDOWS_WEBDAV_AUTH_UIA = r"""
$privateMode = $false
if (!$m2 -or $player.SessionId -eq 0) { throw 'not interactive' }
$valuePat = [System.Windows.Automation.ValuePattern]::Pattern
function Wait-Id($root, $id) {
    return Wait-Iris $id { Find-IrisNode $id $root }
}

function Wait-ButtonByPattern($root, $pattern, $timeoutMs = 10000) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $cond = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
    do {
        Assert-IrisOwner $root
        foreach ($btn in $root.FindAll($scope, $cond)) {
            try {
                if ($btn.Current.ProcessId -eq $player.Id -and
                    $btn.Current.AutomationId -cmatch '^source-action-[0-9]+$' -and
                    $btn.Current.Name -cmatch $pattern) {
                    Assert-IrisOwner $btn
                    return $btn
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        Start-Sleep -Milliseconds 70
    } while ($timer.ElapsedMilliseconds -lt $timeoutMs)
    throw "timed out waiting for source button matching: $pattern"
}

function Set-Text($node, $text, $waitExact = $true) {
    Assert-IrisOwner $node
    $pat = $node.GetCurrentPattern($valuePat)
    $pat.SetValue($text)
    if ($waitExact) {
        $timer = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ($player.HasExited) { throw 'player exited while setting text' }
            if ($pat.Current.Value -ceq $text) { return }
            Start-Sleep -Milliseconds 40
        } while ($timer.ElapsedMilliseconds -lt 5000)
        throw "timed out waiting for field value update"
    }
}

$win = $window
$pause = Get-IrisFocus 'transport' '暂停' $true
Invoke-IrisButton $pause
$null = Get-IrisFocus 'transport' '播放' $false
Install-Source
Invoke-IrisButton (Get-IrisFocus 'open-palette' '命令面板' $true)
$page = Get-ProfileDialog '命令面板'
Invoke-IrisButton (Get-ProfileResult $page 'webdav' 'palette-sources' '浏览来源')
Invoke-IrisButton (Wait-ButtonByPattern $win ('^启用 ' + [regex]::Escape($env:IRIS_SOURCE_NAME) + '$'))

$addr = Wait-Id $win 'source-address'
Set-Text $addr $env:IRIS_WEBDAV_URL

# Cycle auth mode from Anonymous -> Auto (Digest preferred)
$authBtn = Wait-ButtonByPattern $win '^身份验证：|^Auth mode:'
Invoke-IrisButton $authBtn

$userField = Wait-Id $win 'source-auth-username'
$passField = Wait-Id $win 'source-auth-password'
Set-Text $userField $env:IRIS_WEBDAV_USER
Set-Text $passField $env:IRIS_WEBDAV_PASS $false

# Wait for password field to reflect masked bullets and NEVER expose plaintext via UIA Name/Value/Text
$textPat = [System.Windows.Automation.TextPattern]::Pattern
function Assert-NoSecretInTree($root) {
    $secret = $env:IRIS_WEBDAV_PASS
    foreach ($node in $root.FindAll($scope, [System.Windows.Automation.Condition]::TrueCondition)) {
        try {
            if ($node.Current.ProcessId -ne $player.Id) { continue }
            $n = $node.Current.Name
            if ($null -ne $n -and $n.Contains($secret)) { throw 'CRITICAL: plaintext password exposed in UIA Name' }
            $v = ''
            try { $v = $node.GetCurrentPattern($valuePat).Current.Value } catch {}
            if ($null -ne $v -and $v.Contains($secret)) { throw 'CRITICAL: plaintext password exposed in UIA Value' }
            $t = ''
            try { $t = $node.GetCurrentPattern($textPat).DocumentRange.GetText(-1) } catch {}
            if ($null -ne $t -and $t.Contains($secret)) { throw 'CRITICAL: plaintext password exposed in UIA Text' }
        } catch [System.Windows.Automation.ElementNotAvailableException] {}
    }
}
$timer = [Diagnostics.Stopwatch]::StartNew()
$maskedOk = $false
do {
    if ($player.HasExited) { throw 'player exited waiting for masked password' }
    $passName = $passField.Current.Name
    $passVal = ''
    try { $passVal = $passField.GetCurrentPattern($valuePat).Current.Value } catch {}
    $passDoc = ''
    try { $passDoc = $passField.GetCurrentPattern($textPat).DocumentRange.GetText(-1) } catch {}
    if (($null -ne $passName -and $passName.Contains($env:IRIS_WEBDAV_PASS)) -or
        ($null -ne $passVal -and $passVal.Contains($env:IRIS_WEBDAV_PASS)) -or
        ($null -ne $passDoc -and $passDoc.Contains($env:IRIS_WEBDAV_PASS))) {
        throw 'CRITICAL: plaintext password exposed in Windows UIA tree'
    }
    if ($passVal.Length -eq $env:IRIS_WEBDAV_PASS.Length -or $passDoc.Length -eq $env:IRIS_WEBDAV_PASS.Length) {
        $maskedOk = $true
        break
    }
    Start-Sleep -Milliseconds 40
} while ($timer.ElapsedMilliseconds -lt 5000)
if (-not $maskedOk) {
    throw 'timed out waiting for masked password bullets in UIA'
}
if (-not $passField.Current.IsPassword) {
    throw 'CRITICAL: source-auth-password must report IsPassword=true in UIA'
}
Assert-NoSecretInTree $win

Invoke-IrisButton (Wait-ButtonByPattern $win ('^检查地址 · ' + [regex]::Escape($env:IRIS_SOURCE_COMMAND) + '$'))
Invoke-IrisButton (Wait-ButtonByPattern $win '^同意只读浏览$|^Approve read-only browse$')

# Verify authenticated listing shows BOTH .pdf AND unknown format (zero suffix filtering)
$null = Wait-ButtonByPattern $win 'manual\.pdf'
$null = Wait-ButtonByPattern $win ([regex]::Escape($env:IRIS_WEBDAV_UNKNOWN))
$null = Wait-Id $win 'source-session-auth-status'
Assert-NoSecretInTree $win

# Disconnect cleanly and assert marker
Invoke-IrisButton (Wait-ButtonByPattern $win '^断开$|^Disconnect$')
$null = Wait-Iris 'source-disconnected' {
    (Find-IrisNode 'source-address') -and !(Find-IrisNode 'source-session-auth-status')
}
Assert-IrisOwner $win
if ($env:TEMP -cne $env:USERPROFILE -or [Environment]::CurrentDirectory -ine $env:TEMP -or
    [IO.Path]::GetFileName($env:TEMP) -cnotmatch '^iris-b4-uia-[a-z0-9_]+$') { throw 'scope' }
$mark = [IO.File]::Open([IO.Path]::Combine($env:TEMP,'source-disconnected'),'CreateNew','Write')
$mark.Dispose()
Start-Sleep -Milliseconds 180
Assert-IrisOwner $win
[Console]::WriteLine('webdav-auth-uia-ok')
} catch {
    [Console]::Error.WriteLine(('UIA {0} line {1} {2}' -f $stage, $_.InvocationInfo.ScriptLineNumber,
        $_.Exception.GetBaseException().GetType().Name))
    exit 1
}
"""


def find_windows_powershell(env: dict[str, str]) -> str:
    """Prefer inbox Windows PowerShell 5.1 (guaranteed UIAutomationClient GAC) over pwsh."""
    return b3.find_windows_powershell(env)


def initialize_isolated_profile(
    iris_bin: Path,
    profile_dir: Path,
    *,
    env: dict[str, str],
    cwd: Path,
) -> None:
    """Initialize an isolated explicit `--profile-dir` before launching ordinary `iris`."""
    init = subprocess.run(
        [str(iris_bin), "--profile-dir", str(profile_dir), "--init-profile"],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
    )
    if init.returncode != 0 or "profile initialized" not in init.stdout:
        raise RuntimeError(
            f"--init-profile failed (exit {init.returncode}):\n"
            f"STDOUT:\n{init.stdout}\nSTDERR:\n{init.stderr}"
        )


def _require_withdrawal(marker: Path) -> None:
    if marker.is_symlink() or not marker.is_file() or marker.stat().st_size != 0:
        raise RuntimeError("missing or invalid source withdrawal marker")


def run_webdav_windows_uia(
    iris_bin: Path,
    *,
    server: LoopbackWebDavServer,
    username: str,
    password: str,
    unknown_filename: str,
    webdav_package: Path,
    development: bool = False,
    mpv_lib_dir: Path | None = None,
) -> dict:
    if sys.platform != "win32":
        raise RuntimeError("--windows-uia requires Windows")

    if __package__:
        from . import probe_source_install as install
    else:
        import probe_source_install as install

    candidate = checked_webdav_candidate(webdav_package)
    with tempfile.TemporaryDirectory(prefix="iris-b4-uia-") as tmp:
        root = Path(tmp).resolve()
        marker = root / "source-disconnected"
        server.revoke_marker_path = marker
        env = isolated_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir)
        shell = find_windows_powershell(env)
        media_dir = root / "media"
        media_dir.mkdir(mode=0o700)
        clip = media_dir / "clip.y4m"
        install.profile.base.write_clip(clip)
        args, metadata, report = install.launch(
            iris_bin, root, env, clip, candidate=candidate, development=development,
            initialize=initialize_isolated_profile,
        )
        stdout_log = root / "iris.stdout.log"
        stderr_log = root / "iris.stderr.log"
        with stdout_log.open("wb") as out_fh, stderr_log.open("wb") as err_fh:
            proc = subprocess.Popen(
                args,
                cwd=root,
                env=env,
                stdout=out_fh,
                stderr=err_fh,
            )
            try:
                ps_env = dict(
                    env,
                    **metadata,
                    IRIS_UIA_M2="1",
                    IRIS_UIA_PID=str(proc.pid),
                    IRIS_WEBDAV_URL=server.base_url,
                    IRIS_WEBDAV_USER=username,
                    IRIS_WEBDAV_PASS=password,
                    IRIS_WEBDAV_UNKNOWN=unknown_filename,
                )
                check = subprocess.run(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command",
                     install.prefix() + WINDOWS_WEBDAV_AUTH_UIA],
                    env=ps_env,
                    cwd=root,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=45,
                )
                if any(value in check.stdout or value in check.stderr for value in _protected_output(username, password)):
                    raise RuntimeError("credential leaked in Windows UIA output")
                if check.returncode != 0 or "webdav-auth-uia-ok" not in check.stdout.splitlines():
                    if "source-distribution-approval-missing" in check.stderr:
                        raise RuntimeError("WebDAV installation blocked: no matching distribution approval")
                    raise RuntimeError(f"Windows UIA authenticated WebDAV check failed (exit {check.returncode})")
                _require_withdrawal(marker)
                server.mark_revoked()
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
        iris_stdout = stdout_log.read_text(encoding="utf-8", errors="replace")
        iris_stderr = stderr_log.read_text(encoding="utf-8", errors="replace")
        if any(value in iris_stdout or value in iris_stderr for value in _protected_output(username, password)):
            raise RuntimeError("credential leaked in tested iris process stdout/stderr")
    return {**report, "windows_uia_authenticated_webdav": True, "password_masked_in_uia": True}


# ---------------------------------------------------------------------------
# Subcommand `verify-webdav`: Real Loopback Basic + Digest WebDAV Verification
# ---------------------------------------------------------------------------
def isolated_env_with_mpv(
    root: Path,
    *,
    mpv_lib_dir: Path | None = None,
    extra: dict[str, str] | None = None,
) -> dict[str, str]:
    env = b3.isolated_env(root, extra)
    lib_dir = mpv_lib_dir
    if lib_dir is None and os.environ.get("MPV_LIB_DIR"):
        candidate = Path(os.environ["MPV_LIB_DIR"])
        if candidate.is_dir():
            lib_dir = candidate
    # On macOS a global Homebrew path also overrides unrelated libraries
    # and can crash the decoder. Use its linked install name by default.
    if lib_dir is not None:
        lib_str = str(lib_dir.resolve())
        env["MPV_LIB_DIR"] = lib_str
        if sys.platform == "win32":
            env["PATH"] = lib_str + os.pathsep + env.get("PATH", "")
        elif sys.platform == "darwin":
            prev = env.get("DYLD_LIBRARY_PATH", "")
            env["DYLD_LIBRARY_PATH"] = f"{lib_str}:{prev}" if prev else lib_str
    return env


def _verify_ordinary_binary_baseline(iris_bin: Path, root: Path, *, mpv_lib_dir: Path | None = None) -> None:
    env = isolated_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir)
    b3.verify_ordinary_binary_baseline(iris_bin, root, env)


def verify_webdav(
    *,
    iris_bin: Path,
    desktop_test: Path,
    pdf_worker: Path,
    packages_dir: Path,
    extra_file: Path | None = None,
    external_package: Path | None = None,
    external_file: Path | None = None,
    external_expect: str | None = None,
    mpv_lib_dir: Path | None = None,
    windows_uia: bool = False,
    webdav_package: Path | None = None,
    dev_source_bin: Path | None = None,
) -> dict:
    """Check a signed trial source with Basic, Digest, PDF and optional third-party viewers.

    Only ordinary Windows UIA exercises the candidate's release approval.
    """
    if __package__:
        from .probe_source_install import trial_archive
    else:
        from probe_source_install import trial_archive

    if windows_uia and webdav_package is None:
        raise ValueError("--windows-uia requires --webdav-package")
    if dev_source_bin is not None:
        if not windows_uia:
            raise ValueError("--dev-source-bin requires --windows-uia")
        dev_source_bin = dev_source_bin.resolve(strict=True)
    candidate = source_candidate() if webdav_package is None else checked_webdav_candidate(webdav_package)
    iris_bin = iris_bin.resolve(strict=True)
    desktop_test = desktop_test.resolve(strict=True)
    pdf_worker = pdf_worker.resolve(strict=True)
    packages_dir = packages_dir.resolve(strict=True)

    if external_package is not None:
        external_package = external_package.resolve(strict=True)
        if external_file is None or not external_expect:
            raise ValueError("--external-package requires both --external-file and --external-expect")
        external_file = external_file.resolve(strict=True)
    elif external_file is not None or external_expect is not None:
        raise ValueError("--external-file and --external-expect require --external-package")

    pdf_spec_doc = json.loads((packages_dir / "pdf_probe.json").read_text(encoding="utf-8"))
    pdf_viewer_spec = pdf_spec_doc["v1"]
    b3.verify_signed_spec(packages_dir, pdf_viewer_spec)
    ext_pkg_sha_before = b3.sha256_file(external_package) if external_package is not None else None

    pdf80 = generate_sample_pdf(80)
    unknown_filename = DEFAULT_UNKNOWN_FILENAME
    unknown_bytes = DEFAULT_UNKNOWN_BYTES
    if external_file is not None:
        unknown_filename = external_file.name
        unknown_bytes = external_file.read_bytes()
    elif extra_file is not None:
        extra_file = extra_file.resolve(strict=True)
        unknown_filename = extra_file.name
        unknown_bytes = extra_file.read_bytes()

    served_files = {
        "manual.pdf": pdf80,
        "opaque-pdf": pdf80,
        unknown_filename: unknown_bytes,
    }

    username = "alice-v02"
    password = f"V02-Secret-{secrets.token_hex(8)}!"
    wrong_password = f"Wrong-{secrets.token_hex(8)}!"

    with tempfile.TemporaryDirectory(prefix="iris-b4-webdav-") as tmp:
        root = Path(tmp).resolve()
        _verify_ordinary_binary_baseline(iris_bin, root, mpv_lib_dir=mpv_lib_dir)

        # The transport + viewer test uses a freshly approved user package.
        # Only the ordinary UIA route can establish release trust for the original.
        descriptor, archive = trial_archive(*candidate)
        source_stage = root / "test-source"
        source_spec = b3.sign_release(
            source_stage, secrets.token_bytes(32), plugin_id=descriptor["id"],
            version=descriptor["version"], repository="offline/source-fixture",
            archive_bytes=archive,
        )
        b3.verify_signed_spec(source_stage, source_spec)
        source_dir = (source_stage / source_spec["release_dir"]).resolve()

        external_payload = None
        if external_package is not None and external_file is not None:
            ext_stage = root / "external-signed"
            ext_spec = stage_signed_external_package(ext_stage, external_package)
            b3.verify_signed_spec(ext_stage, ext_spec)
            # Use absolute `release_dir` so both `packages_dir.join(&release_dir)`
            # and `external.packages_dir.join(&release_dir)` resolve cleanly.
            ext_spec_abs = dict(ext_spec, release_dir=str((ext_stage / ext_spec["release_dir"]).resolve()))
            external_payload = {
                "packages_dir": str(ext_stage),
                "spec": ext_spec_abs,
                "local_file": str(external_file),
                "remote_filename": unknown_filename,
                "expect_substr": external_expect,
            }

        spec_path = root / "webdav_v02_spec.json"
        marker = spec_path.with_suffix(".disabled")
        with (
            LoopbackWebDavServer(
                revoke_marker_path=marker,
                files=served_files,
                auth_mode="basic",
                username=username,
                password=password,
            ) as basic_srv,
            LoopbackWebDavServer(
                revoke_marker_path=marker,
                files=served_files,
                auth_mode="digest",
                username=username,
                password=password,
                rotate_nonce_after_gets=1,
            ) as digest_srv,
        ):
            probe_spec = {
                "basic_url": basic_srv.base_url,
                "digest_url": digest_srv.base_url,
                "username": username,
                "password": password,
                "wrong_password": wrong_password,
                "pdf_filename": "manual.pdf",
                "extensionless_pdf_filename": "opaque-pdf",
                "unknown_filename": unknown_filename,
                "packages_dir": str(packages_dir),
                "source_provider": dict(source_spec, release_dir=str(source_dir)),
                "pdf_viewer": pdf_viewer_spec,
                "external": external_payload,
            }
            spec_path.write_text(json.dumps(probe_spec, indent=2, sort_keys=True), encoding="utf-8")

            env = isolated_env_with_mpv(
                root,
                mpv_lib_dir=mpv_lib_dir,
                extra={
                    "IRIS_BATCH4_WEBDAV_SPEC": str(spec_path),
                    "IRIS_PDF_WORKER_BIN": str(pdf_worker),
                    "IRIS_REQUIRE_PDF_WORKER": "1",
                },
            )
            test_stdout = b3.run_exact_rust_test(
                desktop_test,
                WEBDAV_EXTERNAL_PROBE_TEST,
                env,
                root,
                protected_output=_protected_output(username, password, wrong_password),
            )

            # The desktop test marks withdrawal before exercising retained
            # readers. A process exit alone cannot establish this boundary.
            _require_withdrawal(marker)
            b3.verify_signed_spec(source_stage, source_spec)
            time.sleep(0.15)

            basic_audit = basic_srv.snapshot_audit()
            digest_audit = digest_srv.snapshot_audit()
            basic_srv.assert_no_secret_leakage((test_stdout,))
            digest_srv.assert_no_secret_leakage((test_stdout,))

            # Validate real wire traffic hit BOTH Basic and Digest servers properly,
            # including Digest stale=true nonce rotation and at least 2 Range GETs.
            if basic_audit["unauthorized_401_count"] < 1 or basic_audit["propfind_207_count"] < 1 or basic_audit["get_206_count"] < 1:
                raise RuntimeError("Basic WebDAV server did not observe full auth/PROPFIND/GET flow")
            if (
                digest_audit["unauthorized_401_count"] < 2
                or digest_audit["propfind_207_count"] < 1
                or digest_audit["get_206_count"] < 2
                or digest_audit["stale_challenges_sent"] < 1
                or digest_audit["nonce_rotations"] < 1
            ):
                raise RuntimeError(
                    "Digest WebDAV server did not observe full 401/PROPFIND/stale-nonce-rotation/2xGET flow: "
                    f"401={digest_audit['unauthorized_401_count']} 207={digest_audit['propfind_207_count']} "
                    f"206={digest_audit['get_206_count']} stale={digest_audit['stale_challenges_sent']} "
                    f"rotations={digest_audit['nonce_rotations']}"
                )
            if basic_audit["post_revoke_request_count"] != 0 or digest_audit["post_revoke_request_count"] != 0:
                raise RuntimeError(
                    f"unexpected post-revoke WebDAV requests: basic={basic_audit['post_revoke_request_count']} "
                    f"digest={digest_audit['post_revoke_request_count']}"
                )

            uia_result = None
            if windows_uia:
                with LoopbackWebDavServer(
                    files=served_files,
                    auth_mode="digest",
                    username=username,
                    password=password,
                ) as uia_srv:
                    uia_result = run_webdav_windows_uia(
                        dev_source_bin or iris_bin,
                        webdav_package=webdav_package,
                        development=dev_source_bin is not None,
                        server=uia_srv,
                        username=username,
                        password=password,
                        unknown_filename=unknown_filename,
                        mpv_lib_dir=mpv_lib_dir,
                    )
                    time.sleep(0.15)
                    uia_audit = uia_srv.snapshot_audit()
                    uia_srv.assert_no_secret_leakage()
                    if uia_audit["propfind_207_count"] < 1 or uia_audit["post_revoke_request_count"] != 0:
                        raise RuntimeError("Windows UIA WebDAV audit mismatch")
                    uia_result["propfind_207_count"] = uia_audit["propfind_207_count"]
                    uia_result["requests_after_disconnect"] = uia_audit["post_revoke_request_count"]

    # Confirm signed packages remained byte-identical throughout the verification.
    b3.verify_signed_spec(packages_dir, pdf_viewer_spec)
    if external_package is not None and b3.sha256_file(external_package) != ext_pkg_sha_before:
        raise RuntimeError("external package bytes changed during verify-webdav")

    return {
        "command": "verify-webdav",
        "ordinary_binary": str(iris_bin),
        "pdf_worker": str(pdf_worker),
        "pdf_viewer_sha256": pdf_viewer_spec["sha256_hex"],
        "loopback_source": {
            "scope": "isolated-third-party-test",
            "plugin_id": source_spec["plugin_id"],
            "version": source_spec["version"],
            "sha256": source_spec["sha256_hex"],
            "candidate_sha256": b3.sha256_bytes(candidate[1]),
        },
        "unknown_filename": unknown_filename,
        "external_package_verified": external_package is not None,
        "external_package_sha256": ext_pkg_sha_before,
        "basic_server": {
            "unauthorized_401_count": basic_audit["unauthorized_401_count"],
            "propfind_207_count": basic_audit["propfind_207_count"],
            "get_206_count": basic_audit["get_206_count"],
            "post_revoke_request_count": basic_audit["post_revoke_request_count"],
            "url_secret_leaks": basic_audit["url_secret_leaks"],
        },
        "digest_server": {
            "unauthorized_401_count": digest_audit["unauthorized_401_count"],
            "propfind_207_count": digest_audit["propfind_207_count"],
            "get_206_count": digest_audit["get_206_count"],
            "stale_challenges_sent": digest_audit["stale_challenges_sent"],
            "nonce_rotations": digest_audit["nonce_rotations"],
            "post_revoke_request_count": digest_audit["post_revoke_request_count"],
            "url_secret_leaks": digest_audit["url_secret_leaks"],
        },
        "windows_uia": uia_result,
        "zero_secret_leaks": True,
        "checked_secret_surfaces": (
            ["loopback URL", "request audit", "test stdout", "test stderr",
             "uia stdout", "uia stderr", "iris stdout", "iris stderr"]
            if windows_uia
            else ["loopback URL", "request audit", "test stdout", "test stderr"]
        ),
        "post_revoke_from": "in-process source disablement",
        "passed": True,
    }


def _cmd_serve(args: argparse.Namespace) -> dict:
    pdf80 = generate_sample_pdf(80)
    files = {
        "manual.pdf": pdf80,
        "opaque-pdf": pdf80,
        DEFAULT_UNKNOWN_FILENAME: DEFAULT_UNKNOWN_BYTES,
    }
    if args.extra_file is not None:
        extra = args.extra_file.resolve(strict=True)
        files[extra.name] = extra.read_bytes()
    with LoopbackWebDavServer(
        files=files,
        auth_mode=args.auth_mode,
        username=args.username,
        password=args.password,
        rotate_nonce_after_gets=args.rotate_nonce_after_gets,
    ) as srv:
        info = {
            "url": srv.base_url,
            "port": srv.port,
            "auth_mode": srv.auth_mode,
            "files": sorted(files),
        }
        if args.port_file is not None:
            args.port_file.write_text(json.dumps(info, indent=2, sort_keys=True), encoding="utf-8")
        print(json.dumps(info, sort_keys=True), flush=True)
        try:
            while True:
                time.sleep(0.5)
        except KeyboardInterrupt:
            pass
        return srv.snapshot_audit()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    frz = sub.add_parser("freeze-handoff")
    frz.add_argument("--out", type=Path, required=True)
    frz.add_argument("--iris-bin", type=Path, required=True)
    frz.add_argument("--iris-cli", type=Path, required=True)
    frz.add_argument("--webdav-package", type=Path, required=True)
    frz.add_argument("--deno", type=Path, default=None)
    frz.add_argument("--vendor-cargo", type=Path, metavar="ABSOLUTE_CARGO",
                     help="include locked registry crates from the offline cache for a cold Rust build")
    frz.add_argument("--cargo-target-dir", type=Path, default=None)
    frz.add_argument("--pdf-worker", type=Path, default=None)

    vfz = sub.add_parser("verify-frozen")
    vfz.add_argument("--manifest", type=Path, required=True)
    vfz.add_argument("--manifest-sha256", help="verify the independently recorded manifest digest")

    vw = sub.add_parser("verify-webdav")
    vw.add_argument("--iris-bin", type=Path, required=True)
    vw.add_argument("--desktop-test", type=Path, required=True)
    vw.add_argument("--pdf-worker", type=Path, required=True)
    vw.add_argument("--packages-dir", type=Path, required=True)
    vw.add_argument("--extra-file", type=Path, default=None)
    vw.add_argument("--external-package", type=Path, default=None)
    vw.add_argument("--external-file", type=Path, default=None)
    vw.add_argument("--external-expect", type=str, default=None)
    vw.add_argument("--mpv-lib-dir", type=Path, default=None)
    vw.add_argument("--windows-uia", action="store_true")
    vw.add_argument("--webdav-package", type=Path, help="pin the source candidate for loopback testing, required with --windows-uia")
    vw.add_argument("--dev-source-bin", type=Path, help="separate devtools UI rehearsal with a third-party ID")

    srv = sub.add_parser("serve")
    srv.add_argument("--auth-mode", choices=("basic", "digest", "digest_md5", "multi"), default="digest")
    srv.add_argument("--username", default="alice")
    srv.add_argument("--password", required=True)
    srv.add_argument("--extra-file", type=Path, default=None)
    srv.add_argument("--port-file", type=Path, default=None)
    srv.add_argument("--rotate-nonce-after-gets", type=int, default=None)

    args = parser.parse_args(argv)
    try:
        if args.command == "freeze-handoff":
            summary = freeze_handoff(
                args.out,
                iris_bin=args.iris_bin,
                iris_cli=args.iris_cli,
                webdav_package=args.webdav_package,
                deno_bin=args.deno,
                vendor_cargo=args.vendor_cargo,
                cargo_target_dir=args.cargo_target_dir,
                pdf_worker=args.pdf_worker,
            )
        elif args.command == "verify-frozen":
            summary = verify_frozen(args.manifest, manifest_sha256=args.manifest_sha256)
        elif args.command == "verify-webdav":
            summary = verify_webdav(
                iris_bin=args.iris_bin,
                desktop_test=args.desktop_test,
                pdf_worker=args.pdf_worker,
                packages_dir=args.packages_dir,
                extra_file=args.extra_file,
                external_package=args.external_package,
                external_file=args.external_file,
                external_expect=args.external_expect,
                mpv_lib_dir=args.mpv_lib_dir,
                windows_uia=args.windows_uia,
                webdav_package=args.webdav_package,
                dev_source_bin=args.dev_source_bin,
            )
        elif args.command == "serve":
            summary = _cmd_serve(args)
        else:
            parser.error(f"unknown command: {args.command}")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.stderr.write(f"batch4 webdav/v02 probe failed: {error}\n")
        return 1

    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
