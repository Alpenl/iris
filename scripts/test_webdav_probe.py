"""M0-6c / V02. Offline compatibility probe, not a shipping WebDAV or PDF implementation.

Direct invocation requires the frozen Git object, rustc and an installed pdftoppm.
The normal suite can still check fixture routing in a shallow or renderer-free CI job.
"""
from contextlib import closing
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
from types import MappingProxyType
from typing import NamedTuple
import unittest
from unittest.mock import patch
from urllib.parse import quote, unquote
import xml.etree.ElementTree as ET

if __package__:
    from . import legacy_snapshot as legacy
else:
    import legacy_snapshot as legacy

BOOK = "/dav/book.PDF"
OPAQUE = "/dav/opaque"
NEIGHBOR = "/dav/neighbor.pdf"
# Small fixture budgets, independent of the shipping client's limits.
LISTING_LIMIT = 4096
READ_LIMIT = 1024


class Entry(NamedTuple):
    source: object
    display: str
    size: int | None
    etag: str | None


def etag(data):
    return '"' + hashlib.sha256(data).hexdigest() + '"'


def pdf(reverse=False):
    """One 8 by 4 point page, red and green halves. No external assets."""
    colors = (b"0 1 0", b"1 0 0") if reverse else (b"1 0 0", b"0 1 0")
    content = b"%s rg 0 0 4 4 re f\n%s rg 4 0 4 4 re f\n" % colors
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 8 4] /Resources << >> /Contents 4 0 R >>",
        b"<< /Length %d >>\nstream\n" % len(content) + content + b"endstream",
    ]
    data = b"%PDF-1.4\n"
    table = b"xref\n0 5\n0000000000 65535 f \n"
    for i, obj in enumerate(objects, 1):
        table += b"%010d 00000 n \n" % len(data)
        data += b"%d 0 obj\n" % i + obj + b"\nendobj\n"
    return data + table + b"trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % len(data)


class DavFixture:
    """A single synthetic collection. The client only sees HTTP messages."""

    def __init__(self):
        self.instance = object()
        self.files = {
            BOOK: ("book.PDF", pdf()), OPAQUE: ("opaque", pdf(reverse=True)), NEIGHBOR: ("neighbor.pdf", b"unselected"),
            "/dav/video.mp4": ("video.mp4", b"media"), "/dav/video.srt": ("video.srt", b"sidecar"),
            "/dav/alias": ("preview.jpg", b"display name control"),
        }
        self.requests = []

    @property
    def reads(self):
        return [path for method, path, _ in self.requests if method == "GET"]

    def propfind(self):
        root = ET.Element("{DAV:}multistatus")
        for href, (display, data) in self.files.items():
            row = ET.SubElement(root, "{DAV:}response")
            ET.SubElement(row, "{DAV:}href").text = href
            status = ET.SubElement(row, "{DAV:}propstat")
            prop = ET.SubElement(status, "{DAV:}prop")
            ET.SubElement(prop, "{DAV:}displayname").text = display
            ET.SubElement(prop, "{DAV:}getcontentlength").text = str(len(data))
            ET.SubElement(prop, "{DAV:}getetag").text = etag(data)
            ET.SubElement(status, "{DAV:}status").text = "HTTP/1.1 200 OK"
        return 207, {}, ET.tostring(root)

    def get(self, href, headers):
        if href not in self.files:
            return 404, {}, b""
        data = self.files[href][1]
        if headers.get("If-Match") != etag(data):
            return 412, {}, b""
        bounds = re.fullmatch(r"bytes=([0-9]+)-([0-9]+)", headers.get("Range", ""))
        if not bounds:
            return 400, {}, b""
        first, last = map(int, bounds.groups())
        if not first <= last < len(data):
            return 416, {}, b""
        return 206, {"ETag": etag(data), "Content-Range": f"bytes {first}-{last}/{len(data)}",
                     "Content-Length": str(last - first + 1)}, data[first:last + 1]


class DavHandler(BaseHTTPRequestHandler):
    def respond(self, status, headers, data):
        self.send_response_only(status)
        for name, value in headers.items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def authorized(self):
        self.server.requests.append((self.command, self.path, self.headers.get("Range")))
        if self.headers.get("Host") == "dav.invalid" and self.headers.get("Authorization") == "Bearer fixture-only":
            return True
        self.respond(403, {}, b"")
        return False

    def do_PROPFIND(self):
        if self.authorized():
            if self.path != "/dav/" or self.headers.get("Depth") != "1":
                self.respond(400, {}, b"")
                return
            self.respond(*self.server.propfind())

    def do_GET(self):
        if self.authorized():
            self.respond(*self.server.get(self.path, self.headers))


def request(endpoint, method, href, headers, status, limit, required=None):
    """One HTTP round trip on an isolated socket pair. No DNS, proxies or redirect following."""
    client, server = socket.socketpair()
    with client, server, closing(HTTPConnection("dav.invalid")) as connection:
        client.settimeout(2)
        server.settimeout(2)
        connection.auto_open = False
        connection.sock = client
        connection.request(method, href, headers={"Authorization": "Bearer fixture-only", **headers})
        DavHandler(server, ("127.0.0.1", 0), endpoint)
        server.shutdown(socket.SHUT_WR)
        with connection.getresponse() as reply:
            if reply.status == 412 or 300 <= reply.status < 400:
                raise PermissionError("selected object changed or redirected")
            if (reply.status != status or reply.getheader("Transfer-Encoding") is not None
                    or reply.getheader("Content-Encoding", "identity") != "identity"):
                raise ValueError("unexpected DAV response")
            if any(reply.getheader(k) != v for k, v in (required or {}).items()):
                raise ValueError("unexpected DAV representation or byte range")
            length = reply.getheader("Content-Length")
            if length is not None and (not re.fullmatch("[0-9]+", length) or int(length) > limit):
                raise ValueError("invalid or excessive DAV length")
            body = reply.read(limit + 1)
            if len(body) > limit or (length is not None and len(body) != int(length)):
                raise ValueError("excessive or truncated DAV response")
            return body


def direct_child(href):
    """Only canonical origin-relative paths to one child of the granted collection."""
    if not href or not href.startswith("/dav/"):
        return False
    segment = href[len("/dav/"):]
    try:
        name = unquote(segment, errors="strict")
    except UnicodeDecodeError:
        return False
    return (name not in ("", ".", "..") and name.isprintable() and "/" not in name and "\\" not in name
            and not re.search("%[0-9a-fA-F]{2}", name) and quote(name, safe="") == segment)


def browse(endpoint):
    data = request(endpoint, "PROPFIND", "/dav/", {"Depth": "1"}, 207, LISTING_LIMIT)
    root = ET.fromstring(data)
    if root.tag != "{DAV:}multistatus":
        raise ValueError("expected DAV multistatus")
    listing = {}
    for row in root.findall("{DAV:}response"):
        href = row.findtext("{DAV:}href")
        if not direct_child(href):
            continue
        for group in row.findall("{DAV:}propstat"):
            if group.findtext("{DAV:}status") != "HTTP/1.1 200 OK":
                continue
            prop = group.find("{DAV:}prop")
            if prop is None or prop.find("{DAV:}resourcetype/{DAV:}collection") is not None:
                continue
            size = prop.findtext("{DAV:}getcontentlength", "")
            revision = prop.findtext("{DAV:}getetag", "")
            if href in listing:
                raise ValueError("ambiguous DAV entry")
            # Keep browsable names even when the source cannot pin a range read.
            listing[href] = Entry(endpoint.instance, prop.findtext("{DAV:}displayname", ""),
                                  int(size) if re.fullmatch("[0-9]+", size) else None,
                                  revision if re.fullmatch(r'"[!#-~]*"', revision) else None)
    return MappingProxyType(listing)


class ReadGrant:
    """Host-side handle for one selected revision. Viewers receive only bytes."""

    def __init__(self, endpoint, listing, selected):
        if not direct_child(selected) or selected not in listing:
            raise PermissionError("selection is not listed")
        self.entry = listing[selected]
        if self.entry.source is not endpoint.instance or self.entry.size is None or self.entry.etag is None:
            raise PermissionError("cannot pin selected revision to this source")
        self.endpoint = endpoint
        self.selected = selected

    def revoke(self):
        self.endpoint = None

    def __call__(self, href, offset=0, length=None):
        if self.endpoint is None or href != self.selected:
            raise PermissionError("not the selected resource")
        if length is None:
            length = self.entry.size - offset
        if offset < 0 or length <= 0 or length > READ_LIMIT or offset + length > self.entry.size:
            raise ValueError("read outside the selected range or budget")
        bounds = f"{offset}-{offset + length - 1}"
        body = request(self.endpoint, "GET", self.selected,
                       {"Range": f"bytes={bounds}", "If-Match": self.entry.etag}, 206, length,
                       {"Content-Range": f"bytes {bounds}/{self.entry.size}", "ETag": self.entry.etag})
        if self.endpoint is None:
            raise PermissionError("read revoked before delivery")
        if len(body) != length:
            raise ValueError("truncated DAV range")
        return body


def open_with(viewers, read, href):
    if not viewers or not read.entry.size:
        return None
    prefix = read(href, 0, min(read.entry.size, max(map(len, viewers))))
    for signature, viewer in viewers.items():
        if prefix.startswith(signature):
            if read.entry.size > READ_LIMIT:
                raise ValueError("viewer input exceeds budget")
            rest = read(href, len(prefix)) if len(prefix) < read.entry.size else b""
            if viewers.get(signature) is not viewer:
                read.revoke()
                raise PermissionError("viewer changed before delivery")
            return viewer(prefix + rest)
    return None


def isolated_env(home):
    env = {key: os.environ[key] for key in ("PATH", "SystemRoot") if key in os.environ}
    return dict(env, HOME=home, TMPDIR=home)


def frozen_files(source, listing):
    """Execute the exact 0.0.67 filter after DAV parsing, never the whole plugin."""
    def blob(path):
        return legacy.git(legacy.ROOT, "cat-file", "blob", f"{source}:crates/{path}")

    protocol = blob("iris-plugin-webdav/src/protocol.rs").decode().splitlines()
    api = blob("iris-api/src/manifest.rs").decode().splitlines()
    # Only the outer loop supplies fixture rows. Neither the classification nor the
    # display-name fallback is reimplemented here.
    driver = "\n".join([
        "pub mod media; use media as library; use std::path::Path;",
        "mod iris_plugin_sdk { pub mod api {", *api[27:37], "} }",
        protocol[403],
        "fn main() { for item in std::env::args().skip(1) {",
        r"let (name, display) = item.split_once('\t').unwrap();",
        "let child_name = name.to_owned(); let display_name = Some(display.to_owned());",
        "let is_collection = false;", *protocol[632:663],
        'if classified.is_some() { println!("{child_name}"); }',
        "} }",
    ])
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        (work / "media.rs").write_bytes(blob("iris-plugin-webdav/src/media.rs"))
        main = work / "main.rs"
        main.write_text(driver, encoding="utf-8")
        binary = work / ("filter.exe" if os.name == "nt" else "filter")
        env = dict(os.environ, RUSTUP_AUTO_INSTALL="0", CARGO_NET_OFFLINE="true", TMPDIR=temp)
        subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-Cstrip=symbols", main, "-o", binary],
                       cwd=legacy.ROOT, env=env, timeout=30, check=True)
        rows = [href.rsplit("/", 1)[-1] + "\t" + entry.display for href, entry in listing.items()]
        return subprocess.run([binary, *rows], cwd=work, env=isolated_env(temp), check=True, text=True,
                              timeout=5, stdout=subprocess.PIPE).stdout.splitlines()


class WebDavProbe(unittest.TestCase):
    def setUp(self):
        self.endpoint = DavFixture()
        self.listing = browse(self.endpoint)

    def require_local(self, available, message, *, env_flag: str | None = None):
        if not available:
            strict = (
                __name__ == "__main__"
                or os.environ.get("IRIS_REQUIRE_LOCAL_TOOLS") == "1"
                or (env_flag is not None and os.environ.get(env_flag) == "1")
            )
            if strict:
                self.fail(message)
            self.skipTest(message)

    def test_require_local_fails_closed_under_strict_env(self):
        with patch.dict(os.environ, {"IRIS_REQUIRE_PDFTOPPM": "1"}, clear=False):
            with self.assertRaises(AssertionError):
                self.require_local(False, "pdftoppm missing", env_flag="IRIS_REQUIRE_PDFTOPPM")
        with patch.dict(os.environ, {"IRIS_REQUIRE_LOCAL_TOOLS": "1"}, clear=False):
            with self.assertRaises(AssertionError):
                self.require_local(False, "tool missing")

    def test_frozen_webdav_drops_pdf_before_any_viewer_can_see_it(self):
        source = legacy.inputs()[0]["source"]
        if legacy.git(legacy.ROOT, "cat-file", "-e", source, optional=True) is None:
            message = "M0-6c needs the frozen 0.0.67 Git object for the negative control"
            if legacy.git(legacy.ROOT, "rev-parse", "--is-shallow-repository").strip() != b"true":
                self.fail(message)
            self.require_local(False, message, env_flag="IRIS_REQUIRE_FROZEN_SOURCE")
        self.assertIn(BOOK, self.listing)
        self.assertIn(OPAQUE, self.listing)
        # The old display-name fallback and subtitle path must actually work.
        self.assertEqual(frozen_files(source, self.listing), ["video.mp4", "video.srt", "alias"])
        self.assertEqual(self.endpoint.reads, [])

    def test_grant_never_reads_neighbor_even_if_listed_or_named_like_the_selection(self):
        self.assertIn(NEIGHBOR, self.listing)
        read = ReadGrant(self.endpoint, self.listing, BOOK)
        for href in (NEIGHBOR, "/dav/", "/dav/../dav/neighbor.pdf", "/dav/%2e%2e/neighbor.pdf",
                     "/dav/book.PDF/../neighbor.pdf", "/other/book.PDF"):
            with self.subTest(href=href), self.assertRaises(PermissionError):
                open_with({b"%PDF-": bytes}, read, href)
        with self.assertRaises(PermissionError):
            ReadGrant(self.endpoint, self.listing, "/other/book.PDF")
        self.assertEqual(self.endpoint.reads, [])
        self.assertEqual(read(BOOK), pdf())
        self.assertEqual(self.endpoint.reads, [BOOK])

    def test_depth_one_listing_cannot_grant_foreign_or_escaped_hrefs(self):
        for href in ("/dav/", "/dav2/book.PDF", "/dav/sub/book.PDF", "/dav/../other", "/dav/%2E%2E",
                     "/dav/a%2F..%2Fb", "/dav/%255cother", "/dav/book.PDF?other", "/dav/book.PDF#other",
                     "/dav/%FF", "/dav/%00", "//outside.invalid/dav/book.PDF", "https://outside.invalid/dav/book.PDF"):
            with self.subTest(href=href), patch.dict(self.endpoint.files, {href: ("book.PDF", b"outside")}):
                self.assertEqual(browse(self.endpoint), self.listing)
        self.assertEqual(self.endpoint.reads, [])
        encoded = "/dav/%E4%B9%A6%20A.unknown"
        self.endpoint.files[encoded] = ("book.PDF", b"unknown format")
        read = ReadGrant(self.endpoint, browse(self.endpoint), encoded)
        self.assertEqual(read(encoded), b"unknown format")
        self.assertEqual(self.endpoint.reads, [encoded])

    def test_same_length_replacement_after_listing_is_not_an_authorized_read(self):
        read = ReadGrant(self.endpoint, self.listing, BOOK)
        replacement = pdf(reverse=True)
        self.assertEqual(len(replacement), len(pdf()))
        self.assertEqual(read(BOOK, 0, 5), b"%PDF-")
        self.endpoint.files[BOOK] = ("book.PDF", replacement)
        with self.assertRaises(PermissionError):
            read(BOOK, 5)
        self.assertEqual(ReadGrant(self.endpoint, browse(self.endpoint), BOOK)(BOOK), replacement)

    def test_identical_names_and_revisions_do_not_transfer_a_grant_to_another_source(self):
        other = DavFixture()
        with self.assertRaises(PermissionError):
            ReadGrant(other, self.listing, BOOK)
        self.assertEqual(other.requests, [])
        self.assertEqual(ReadGrant(other, browse(other), BOOK)(BOOK), pdf())

    def test_multistatus_does_not_grant_weak_denied_or_ambiguous_entries(self):
        status, headers, data = self.endpoint.propfind()
        root = ET.fromstring(data)
        rows = {row.findtext("{DAV:}href"): row for row in root}
        rows[BOOK].find(".//{DAV:}getetag").text = 'W/"weak"'
        rows[OPAQUE].find(".//{DAV:}status").text = "HTTP/1.1 403 Forbidden"
        prop = rows[NEIGHBOR].find(".//{DAV:}prop")
        ET.SubElement(ET.SubElement(prop, "{DAV:}resourcetype"), "{DAV:}collection")
        with patch.object(self.endpoint, "propfind", return_value=(status, headers, ET.tostring(root))):
            listing = browse(self.endpoint)
        self.assertIn(BOOK, listing)
        self.assertNotIn(OPAQUE, listing)
        self.assertNotIn(NEIGHBOR, listing)
        with self.assertRaises(PermissionError):
            ReadGrant(self.endpoint, listing, BOOK)
        root.append(rows[BOOK])
        with patch.object(self.endpoint, "propfind", return_value=(status, headers, ET.tostring(root))):
            with self.assertRaises(ValueError):
                browse(self.endpoint)
        self.assertEqual(self.endpoint.reads, [])

    def test_listing_and_reads_refuse_redirects_even_to_a_listed_neighbor(self):
        read = ReadGrant(self.endpoint, self.listing, BOOK)
        for method, target in (("propfind", "https://outside.invalid/"), ("get", NEIGHBOR),
                               ("get", "//outside.invalid/")):
            reply = 307, {"Location": target}, b""
            with self.subTest(target=target), patch.object(self.endpoint, method, return_value=reply):
                before = len(self.endpoint.requests)
                with self.assertRaises(PermissionError):
                    if method == "propfind":
                        browse(self.endpoint)
                    else:
                        read(BOOK)
                self.assertEqual(len(self.endpoint.requests), before + 1)
        self.assertEqual(self.endpoint.reads, [BOOK, BOOK])

    def test_listing_rejects_declared_and_streamed_overflow_before_parsing(self):
        status, _, data = self.endpoint.propfind()
        exact = data.ljust(LISTING_LIMIT)
        with patch.object(self.endpoint, "propfind", return_value=(status, {}, exact)):
            self.assertEqual(browse(self.endpoint), self.listing)
        for headers, body in (({}, exact + b" "), ({"Content-Length": str(LISTING_LIMIT + 1)}, data)):
            reply = status, headers, body
            with self.subTest(headers=headers), patch.object(self.endpoint, "propfind", return_value=reply):
                with self.assertRaises(ValueError):
                    browse(self.endpoint)
        self.assertEqual(self.endpoint.reads, [])

    def test_range_must_match_offset_total_revision_encoding_and_length(self):
        read = ReadGrant(self.endpoint, self.listing, BOOK)
        size = len(pdf())
        for start, length in ((-1, 1), (0, 0), (size, 1), (size - 1, 2)):
            with self.subTest(start=start, length=length), self.assertRaises(ValueError):
                read(BOOK, start, length)
        self.assertEqual(self.endpoint.reads, [])
        self.assertEqual(read(BOOK, 1, 3), b"PDF")
        self.assertEqual(self.endpoint.requests[-1], ("GET", BOOK, "bytes=1-3"))
        good = {"Content-Range": f"bytes 1-3/{size}", "ETag": self.listing[BOOK].etag}
        for status, changes, body in (
            (200, {}, b"PDF"), (416, {}, b""), (206, {"Content-Range": f"bytes 0-2/{size}"}, b"PDF"),
            (206, {"Content-Range": f"bytes 1-3/{size + 1}"}, b"PDF"), (206, {"ETag": '"other"'}, b"PDF"),
            (206, {"Content-Encoding": "gzip"}, b"PDF"), (206, {}, b"PD"), (206, {}, b"PDF-"),
            (206, {"Transfer-Encoding": "gzip", "Content-Length": "3"}, b"PDF"),
            (206, {"Content-Length": "4"}, b"PDF"), (206, {"Content-Length": "3"}, b"PD"),
        ):
            reply = status, {**good, **changes}, body
            with self.subTest(reply=reply), patch.object(self.endpoint, "get", return_value=reply):
                with self.assertRaises(ValueError):
                    read(BOOK, 1, 3)

    def test_probe_only_fetches_the_signature_for_oversized_or_unmatched_objects(self):
        for prefix in (b"%PDF-", b"other"):
            self.endpoint.files[BOOK] = ("book.PDF", prefix + b"x" * READ_LIMIT)
            read = ReadGrant(self.endpoint, browse(self.endpoint), BOOK)
            with self.assertRaises(ValueError):
                read(BOOK)
            if prefix == b"%PDF-":
                with self.assertRaises(ValueError):
                    open_with({b"%PDF-": self.fail}, read, BOOK)
            else:
                self.assertIsNone(open_with({b"%PDF-": self.fail}, read, BOOK))
            self.assertEqual(self.endpoint.requests[-1], ("GET", BOOK, "bytes=0-4"))
        self.assertEqual(self.endpoint.reads, [BOOK, BOOK])

    def test_revocation_discards_an_in_flight_read_without_disabling_other_readers(self):
        read = ReadGrant(self.endpoint, self.listing, BOOK)
        other = ReadGrant(self.endpoint, self.listing, BOOK)
        get = self.endpoint.get

        def revoke_during_get(href, headers):
            reply = get(href, headers)
            read.revoke()
            return reply

        with patch.object(self.endpoint, "get", revoke_during_get), self.assertRaises(PermissionError):
            open_with({b"%PDF-": self.fail}, read, BOOK)
        with self.assertRaises(PermissionError):
            read(BOOK)
        self.assertEqual(other(BOOK), pdf())
        self.assertEqual(self.endpoint.reads, [BOOK, BOOK])

    def test_viewer_removed_during_final_range_receives_no_bytes(self):
        read = ReadGrant(self.endpoint, self.listing, BOOK)
        viewers = {b"%PDF-": self.fail}
        get = self.endpoint.get

        def remove_viewer(href, headers):
            reply = get(href, headers)
            if headers["Range"].startswith("bytes=5-"):
                viewers.clear()
            return reply

        with patch.object(self.endpoint, "get", remove_viewer), self.assertRaises(PermissionError):
            open_with(viewers, read, BOOK)
        with self.assertRaises(PermissionError):
            read(BOOK)
        self.assertEqual(self.endpoint.reads, [BOOK, BOOK])
        self.assertEqual(browse(self.endpoint), self.listing)

    def exercise_viewer(self, viewer, expected):
        viewers = {}
        for href, content in expected.items():
            read = ReadGrant(self.endpoint, self.listing, href)
            self.assertIsNone(open_with(viewers, read, href))
            viewers[b"%PDF-"] = viewer
            self.assertEqual(open_with(viewers, read, href), content)
            viewers.clear()
            read.revoke()
            self.assertIsNone(open_with(viewers, read, href))
            with self.assertRaises(PermissionError):
                read(href)
            self.assertEqual(browse(self.endpoint), self.listing)
        self.assertEqual(self.endpoint.reads, [BOOK, BOOK, OPAQUE, OPAQUE])

    def test_protocol_only_returns_approved_bytes_to_a_matching_registration(self):
        self.assertEqual(list(self.listing), [BOOK, OPAQUE, NEIGHBOR, "/dav/video.mp4", "/dav/video.srt", "/dav/alias"])
        self.exercise_viewer(bytes, {BOOK: pdf(), OPAQUE: pdf(reverse=True)})
        href = "/dav/video.mp4"
        read = ReadGrant(self.endpoint, self.listing, href)
        self.assertIsNone(open_with({b"%PDF-": bytes}, read, href))
        self.assertEqual(self.endpoint.reads, [BOOK, BOOK, OPAQUE, OPAQUE, href])

    def test_subprocess_renderer_receives_only_selected_bytes(self):
        """Unconditional cross-platform subprocess boundary check (never skipped without pdftoppm)."""
        worker_code = (
            "import os, sys\n"
            "data = sys.stdin.buffer.read()\n"
            "assert data.startswith(b'%PDF-') and b'unselected' not in data\n"
            "assert os.path.realpath(os.environ.get('HOME', '')) == os.path.realpath(os.getcwd())\n"
            "assert os.path.realpath(os.environ.get('TMPDIR', '')) == os.path.realpath(os.getcwd())\n"
            "red, green = b'\\xff\\x00\\x00' * 4, b'\\x00\\xff\\x00' * 4\n"
            "if b'1 0 0 rg 0 0 4 4 re f' in data:\n"
            "    out = b'P6\\n8 4\\n255\\n' + (red + green) * 4\n"
            "elif b'0 1 0 rg 0 0 4 4 re f' in data:\n"
            "    out = b'P6\\n8 4\\n255\\n' + (green + red) * 4\n"
            "else:\n"
            "    raise SystemExit('unexpected pdf stream')\n"
            "sys.stdout.buffer.write(out)\n"
        )
        with tempfile.TemporaryDirectory() as home:
            def render(data):
                return subprocess.run(
                    [sys.executable, "-B", "-c", worker_code],
                    input=data,
                    cwd=home,
                    env=isolated_env(home),
                    timeout=10,
                    check=True,
                    stdout=subprocess.PIPE,
                ).stdout

            red, green = b"\xff\0\0" * 4, b"\0\xff\0" * 4
            header = b"P6\n8 4\n255\n"
            self.exercise_viewer(render, {BOOK: header + (red + green) * 4,
                                          OPAQUE: header + (green + red) * 4})

    def test_local_renderer_receives_only_selected_bytes(self):
        renderer = shutil.which("pdftoppm")
        self.require_local(
            renderer,
            "M0-6c page rendering requires a local pdftoppm",
            env_flag="IRIS_REQUIRE_PDFTOPPM",
        )
        with tempfile.TemporaryDirectory() as home:
            def render(data):
                return subprocess.run([renderer, "-singlefile", "-r", "72", "-"], input=data,
                                      cwd=home, env=isolated_env(home),
                                      timeout=10, check=True, stdout=subprocess.PIPE).stdout

            red, green = b"\xff\0\0" * 4, b"\0\xff\0" * 4
            header = b"P6\n8 4\n255\n"
            self.exercise_viewer(render, {BOOK: header + (red + green) * 4,
                                          OPAQUE: header + (green + red) * 4})


if __name__ == "__main__":
    unittest.main(verbosity=2)
