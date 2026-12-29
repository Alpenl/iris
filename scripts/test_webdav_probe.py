"""M0-6c / V02. Offline compatibility probe, not a shipping WebDAV or PDF implementation.

Direct invocation requires the frozen Git object, rustc and an installed pdftoppm.
The normal suite can still check fixture routing in a shallow or renderer-free CI job.
"""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET

if __package__:
    from . import legacy_snapshot as legacy
else:
    import legacy_snapshot as legacy

BOOK = "/dav/book.PDF"
OPAQUE = "/dav/opaque"
NEIGHBOR = "/dav/neighbor.pdf"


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
    """In-memory response to a Depth 1 listing and read-only GETs. No URL or filesystem fallback."""

    def __init__(self):
        self.files = {
            BOOK: ("book.PDF", pdf()), OPAQUE: ("opaque", pdf(reverse=True)), NEIGHBOR: ("neighbor.pdf", b"unselected"),
            "/dav/video.mp4": ("video.mp4", b"media"), "/dav/video.srt": ("video.srt", b"sidecar"),
            "/dav/alias": ("preview.jpg", b"display name control"),
        }
        self.reads = []

    def propfind(self):
        root = ET.Element("{DAV:}multistatus")
        for href, (display, _) in self.files.items():
            row = ET.SubElement(root, "{DAV:}response")
            ET.SubElement(row, "{DAV:}href").text = href
            status = ET.SubElement(row, "{DAV:}propstat")
            prop = ET.SubElement(status, "{DAV:}prop")
            ET.SubElement(prop, "{DAV:}displayname").text = display
            ET.SubElement(status, "{DAV:}status").text = "HTTP/1.1 200 OK"
        return 207, ET.tostring(root)

    def get(self, href):
        self.reads.append(href)
        return self.files[href][1]


def browse(endpoint):
    status, data = endpoint.propfind()
    if status != 207:
        raise ValueError("expected DAV multistatus")
    return {row.findtext("{DAV:}href"): row.findtext(".//{DAV:}displayname")
            for row in ET.fromstring(data).findall("{DAV:}response")
            if row.findtext(".//{DAV:}status") == "HTTP/1.1 200 OK"}


def grant(endpoint, listing, selected):
    """Bind the test read to the exact listed object. Never join a viewer-supplied path."""
    if selected not in listing:
        raise PermissionError("selection is not listed")

    def read(href):
        if href != selected:
            raise PermissionError("not the selected resource")
        return endpoint.get(selected)

    return read


def open_with(viewers, read, href):
    if viewers:
        data = read(href)
        for signature, viewer in viewers.items():
            if data.startswith(signature):
                return viewer(data)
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
        rows = [href.rsplit("/", 1)[-1] + "\t" + display for href, display in listing.items()]
        return subprocess.run([binary, *rows], cwd=work, env=isolated_env(temp), check=True, text=True,
                              timeout=5, stdout=subprocess.PIPE).stdout.splitlines()


class WebDavProbe(unittest.TestCase):
    def setUp(self):
        self.endpoint = DavFixture()
        self.listing = browse(self.endpoint)

    def require_local(self, available, message):
        if not available:
            if __name__ == "__main__":
                self.fail(message)
            self.skipTest(message)

    def test_frozen_webdav_drops_pdf_before_any_viewer_can_see_it(self):
        source = legacy.inputs()[0]["source"]
        if legacy.git(legacy.ROOT, "cat-file", "-e", source, optional=True) is None:
            message = "M0-6c needs the frozen 0.0.67 Git object for the negative control"
            if legacy.git(legacy.ROOT, "rev-parse", "--is-shallow-repository").strip() != b"true":
                self.fail(message)
            self.require_local(False, message)
        self.assertIn(BOOK, self.listing)
        self.assertIn(OPAQUE, self.listing)
        # The old display-name fallback and subtitle path must actually work.
        self.assertEqual(frozen_files(source, self.listing), ["video.mp4", "video.srt", "alias"])
        self.assertEqual(self.endpoint.reads, [])

    def test_grant_never_reads_neighbor_even_if_listed_or_named_like_the_selection(self):
        self.assertIn(NEIGHBOR, self.listing)
        read = grant(self.endpoint, self.listing, BOOK)
        for href in (NEIGHBOR, "/dav/", "/dav/../dav/neighbor.pdf", "/dav/%2e%2e/neighbor.pdf",
                     "/dav/book.PDF/../neighbor.pdf", "/other/book.PDF"):
            with self.subTest(href=href), self.assertRaises(PermissionError):
                open_with({b"%PDF-": bytes}, read, href)
        with self.assertRaises(PermissionError):
            grant(self.endpoint, self.listing, "/other/book.PDF")
        self.assertEqual(self.endpoint.reads, [])
        self.assertEqual(read(BOOK), pdf())
        self.assertEqual(self.endpoint.reads, [BOOK])

    def exercise_viewer(self, viewer, expected):
        viewers = {}
        for href, content in expected.items():
            read = grant(self.endpoint, self.listing, href)
            self.assertIsNone(open_with(viewers, read, href))
            viewers[b"%PDF-"] = viewer
            self.assertEqual(open_with(viewers, read, href), content)
            viewers.clear()
            self.assertIsNone(open_with(viewers, read, href))
            self.assertEqual(browse(self.endpoint), self.listing)
        self.assertEqual(self.endpoint.reads, [BOOK, OPAQUE])

    def test_protocol_only_returns_approved_bytes_to_a_matching_registration(self):
        self.assertEqual(list(self.listing), [BOOK, OPAQUE, NEIGHBOR, "/dav/video.mp4", "/dav/video.srt", "/dav/alias"])
        self.exercise_viewer(bytes, {BOOK: pdf(), OPAQUE: pdf(reverse=True)})
        href = "/dav/video.mp4"
        read = grant(self.endpoint, self.listing, href)
        self.assertIsNone(open_with({b"%PDF-": bytes}, read, href))
        self.assertEqual(self.endpoint.reads, [BOOK, OPAQUE, href])

    def test_local_renderer_receives_only_selected_bytes(self):
        renderer = shutil.which("pdftoppm")
        self.require_local(renderer, "M0-6c page rendering requires a local pdftoppm")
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
