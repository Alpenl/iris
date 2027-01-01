"""M3-2f, synthetic data only. No desktop registration, signing or user paths.

In a trusted checkout, use a fresh Cargo test artifact stream for this target.
Set CARGO_TARGET_DIR for both commands, then run

    cargo test --locked --offline -p iris-plugin-host --lib --message-format=json-render-diagnostics \
      -- runner::tests::changing_the_bytes_after_review_does_not_execute_a_same_version_archive \
      | python3 -B tests/probes/component/slides.py -v

No document or executable path is accepted. Only the fixture compiled in the
temporary directory can be used. Its digest is a local regression check and
does not constitute a release signature or an installation approval.
"""
from contextlib import contextmanager
from dataclasses import dataclass, replace
import hashlib
import json
import os
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, mock_open, patch
from zipfile import ZIP_STORED

import deck

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import test_component_probe as sandbox


def cargo_libraries(lines):
    """Use the host's exact locked dependencies, never scan the build cache."""
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True)
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf8"))["package"]
    deps, = (p["dependencies"] for p in packages if p["name"] == "iris-plugin-host")
    required = {}
    for name in ("roxmltree", "zip"):
        dep, = (s for s in deps if s.split()[0] == name)
        pkg, = (p for p in packages if name == p["name"] and dep in (name, f"{name} {p['version']}"))
        required[name] = f"{pkg['source']}#{name}@{pkg['version']}"
    libraries, folders = {}, set()
    host = success = False
    for line in lines:
        if not line.startswith("{"):
            continue
        row = json.loads(line)
        if row.get("reason") == "build-finished":
            success = row["success"]
        if row.get("reason") != "compiler-artifact":
            continue
        name = row["target"]["name"]
        if name == "iris_plugin_host" and row["profile"]["test"]:
            host = Path(row["manifest_path"]).resolve() == ROOT / "crates/iris-plugin-host/Cargo.toml"
        for item in row["filenames"]:
            macro = "proc-macro" in row["target"]["kind"]
            if not item.endswith(".rlib") and not (macro and item.endswith((".dll", ".so", ".dylib"))):
                continue
            lib = Path(item).resolve(strict=True)
            if (not lib.is_relative_to(target) or not lib.is_file()
                    or "\n" in str(lib) or "\r" in str(lib)):
                raise ValueError("unexpected build root")
            folders.add(str(lib.parent))
            if name in required and row["package_id"] == required[name]:
                if name in libraries or not lib.name.startswith(f"lib{name}-"):
                    raise ValueError("ambiguous dependency")
                libraries[name] = lib
    if not host or not success or libraries.keys() != required.keys():
        raise ValueError("missing current host test build or locked libraries")
    return [*(f"-Ldependency={d}" for d in sorted(folders)),
            *(f"--extern={k}={v}" for k, v in libraries.items())]


def compile_fixture(source, output, args):
    # Response files also work with Cargo layouts using per-package output
    # directories, where individual -L flags can exceed the Windows CLI cap.
    flags = output.with_suffix(".args")
    try:
        flags.write_text("\n".join(args), encoding="utf8")
        subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-Copt-level=s", "-Cstrip=symbols",
                        f"@{flags}", str(source), "-o", str(output)], cwd=ROOT, check=True,
                       timeout=60, env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))
    finally:
        flags.unlink(missing_ok=True)


def stamp(info):
    if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not info.st_ino
            or getattr(info, "st_reparse_tag", 0)
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise PermissionError("not a single regular file")
    # Windows Python 3.12 lstat and fstat can disagree about ctime. Bind
    # them by creation time and file identity, then track each ctime separately.
    clock = info.st_ctime_ns
    if hasattr(info, "st_file_attributes") and hasattr(info, "st_birthtime_ns"):
        clock = info.st_birthtime_ns
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, clock), info.st_ctime_ns


def read_revision(path, revision, expected_ctime=None):
    with path.open("rb") as handle:
        opened, ctime = stamp(os.fstat(handle.fileno()))
        if opened != revision or (expected_ctime is not None and ctime != expected_ctime):
            raise PermissionError("reopened object changed")
        data = handle.read(revision[2] + 1)
        if len(data) != revision[2] or stamp(os.fstat(handle.fileno())) != (opened, ctime):
            raise PermissionError("object changed during read")
        return data, ctime


@dataclass(frozen=True)
class Reviewed:
    path: Path
    revision: tuple
    path_ctime: int
    handle_ctime: int
    digest: bytes

    @classmethod
    def capture(cls, path, limit):
        before, path_ctime = stamp(path.lstat())
        if not 0 < before[2] <= limit:
            raise ValueError("fixture size")
        data, handle_ctime = read_revision(path, before)
        item = cls(path, before, path_ctime, handle_ctime, hashlib.sha256(data).digest())
        item.check()
        return item

    def check(self):
        if stamp(self.path.lstat()) != (self.revision, self.path_ctime):
            raise PermissionError("review changed")

    def verified(self):
        self.check()
        data, _ = read_revision(self.path, self.revision, self.handle_ctime)
        self.check()
        if hashlib.sha256(data).digest() != self.digest:
            raise PermissionError("digest changed")
        return data


@dataclass
class Job:
    generation: object
    source: Reviewed
    cancelled: bool = False
    sent: int = 0


class Converter:
    """One component and one consumer in an isolated test directory."""

    def __init__(self, worker, sid):
        self.worker = worker
        self.approved = worker
        self.sid = sid
        self.generation = object()
        self.active = False
        self.page_set = None

    def review(self, document, *, allow):
        if not allow or not self.generation:
            raise PermissionError("no document grant")
        return Job(self.generation, Reviewed.capture(document, 256 << 10))

    def install(self, worker):
        if self.active:
            raise PermissionError("active component cannot be replaced")
        if worker != self.approved:
            raise PermissionError("component not reviewed")
        worker.verified()
        self.generation = object()
        self.worker = worker

    def revoke(self):
        self.generation = None

    def run(self, job, *, mode="slides", after_block=None, timeout=4):
        if self.active or job.sent or mode not in ("slides", "blocked", "partial"):
            raise PermissionError("recursive, repeated or unknown job")
        deadline = time.monotonic() + timeout

        def check():
            if job.cancelled or self.generation is None or job.generation is not self.generation:
                raise PermissionError("job withdrawn")
            if self.worker != self.approved:
                raise PermissionError("component changed")
            if time.monotonic() >= deadline:
                raise TimeoutError("conversion overdue")
            self.worker.check()
            job.source.check()

        self.active = True
        try:
            check()
            self.worker.verified()
            with sandbox.admitted_worker(self.worker.path, mode, sid=self.sid, check=check) as (child, _):
                self.worker.verified()
                payload = job.source.verified()
                check()
                os.set_blocking(child.stdin.fileno(), False)
                write(child, struct.pack("<I", len(payload)))
                for pos in range(0, len(payload), 512):
                    credit = sandbox.read_pipe(child.stdout, 4, check=check)
                    if credit != struct.pack("<I", pos):
                        raise ValueError("invalid input offset")
                    check()
                    chunk = payload[pos:pos+512]
                    write(child, chunk)
                    job.sent += len(chunk)
                    if after_block is not None:
                        after_block(job)
                child.stdin.close()
                pdf = sandbox.read_pipe(child.stdout, (64 << 10) + 1, check=check)
                if len(pdf) > 64 << 10:
                    raise ValueError("excess PDF output")
                while child.poll() is None:
                    check()
                    time.sleep(0.005)
                if child.returncode:
                    raise ChildProcessError(f"converter exit {child.returncode}")
                if not pdf.startswith(b"%PDF-1.7\n") or not pdf.endswith(b"%%EOF\n"):
                    raise ValueError("incomplete PDF")
            check()
            self.worker.verified()
            job.source.verified()
            check()
            self.page_set = pdf
            return pdf
        finally:
            self.active = False


def write(child, data):
    # Allow one exact block per credit. Never wait on a stalled consumer.
    if os.write(child.stdin.fileno(), data) != len(data):
        raise OSError("short input write")


def mac_reader(root):
    """Compile the existing isolated PDFKit test worker, never launch a UI."""
    binary = root / "Reader"
    source = HERE.parent / "pdf_component"
    # The flat worker needs an embedded bundle declaration for PDFKit.
    compile_fixture(source / "worker.rs", binary,
                    [f"-Clink-arg=-Wl,-sectcreate,__TEXT,__info_plist,{source / 'Info.plist'}"])
    return Reviewed.capture(binary, 8 << 20)


def read_page(reader, pdf, page):
    # Use the same flat-worker rules as platform/pdf/host.rs. Only metadata
    # on the parent directory is necessary to resolve the embedded plist.
    profile = ('(version 1)(deny default)(import "dyld-support.sb")(allow sysctl-read)'
               '(allow process-exec file-read* file-map-executable (literal (param "WORKER")))'
               '(allow file-read-metadata (literal (param "DIR")))')
    home = reader.path.parent
    reader.verified()
    with subprocess.Popen([sandbox.SANDBOX, "-D", f"WORKER={reader.path}", "-D", f"DIR={home}",
                           "-p", profile, reader.path], cwd=home, close_fds=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          env={"HOME": str(home), "TMPDIR": str(home)}) as child:
        try:
            if sandbox.read_pipe(child.stdout, 8) != b"IRISPDF1":
                raise PermissionError("PDF reader admission failed")
            reader.check()
            os.set_blocking(child.stdin.fileno(), False)
            write(child, struct.pack("<II", len(pdf), page) + pdf)
            child.stdin.close()
            header = sandbox.read_pipe(child.stdout, 20)
            number, count, width, height, text = struct.unpack("<IIIII", header)
            if (number, count, width, height) != (page, 2, 2048, 1152) or not 1 <= text <= 64:
                raise ValueError("wrong page geometry or text")
            expected = width * height * 4 + text
            body = sandbox.read_pipe(child.stdout, expected + 1)
            if child.wait(timeout=3) != 0 or len(body) != expected:
                raise ValueError("incomplete page")
            return body[:-text], body[-text:].decode("utf8")
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=3)


class ReviewTests(unittest.TestCase):
    def test_windows_path_and_open_handle_keep_separate_change_times(self):
        # Python 3.12 can report different ctimes for one Windows file.
        # Keep the full file ID and both independent clocks across both reads.
        attrs = dict(st_mode=stat.S_IFREG | 0o644, st_file_attributes=0, st_nlink=1,
                     st_dev=4, st_ino=2**70 + 3, st_size=6, st_mtime_ns=14, st_birthtime_ns=12)

        def read(view=None, step=0, data=b"slides", **changes):
            rows = {"path": [attrs | dict(st_ctime_ns=12)] * 4,
                    "handle": [attrs | dict(st_ctime_ns=20)] * 4}
            if view:
                rows[view][step] = rows[view][step] | changes
            path = Mock(spec=Path)
            path.open = mock_open(read_data=data)
            path.lstat.side_effect = [SimpleNamespace(**row) for row in rows["path"]]
            with patch.object(os, "fstat", side_effect=[SimpleNamespace(**row) for row in rows["handle"]]):
                return Reviewed.capture(path, 16).verified()

        self.assertEqual(read(), b"slides")
        for view in ("path", "handle"):
            for step in (1, 2, 3):
                with self.subTest(view=view, step=step), self.assertRaises(PermissionError):
                    read(view, step, st_ctime_ns=21)
        for key in ("st_dev", "st_ino", "st_size", "st_mtime_ns", "st_birthtime_ns"):
            with self.subTest(field=key), self.assertRaises(PermissionError):
                read("handle", **{key: attrs[key] + 1})
        for change in (dict(st_nlink=2), dict(st_ino=0), dict(st_reparse_tag=0xA0000003),
                       dict(st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)):
            with self.subTest(change=change), self.assertRaises(PermissionError):
                read("handle", **change)
        for data in (b"short", b"longer!"):
            with self.subTest(data=data), self.assertRaises(PermissionError):
                read(data=data)

    def test_same_clock_and_size_cannot_hide_new_bytes(self):
        info = SimpleNamespace(st_mode=stat.S_IFREG | 0o644, st_nlink=1, st_dev=1, st_ino=2,
                               st_size=6, st_mtime_ns=3, st_ctime_ns=4)
        path = Mock(spec=Path)
        path.lstat.return_value = info
        path.open.side_effect = [mock_open(read_data=value)() for value in (b"slides", b"edited")]
        with patch.object(os, "fstat", return_value=info):
            original = Reviewed.capture(path, 6)
            with self.assertRaisesRegex(PermissionError, "digest changed"):
                original.verified()


class StaticSlides(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.worker_name = "slides.exe" if os.name == "nt" else "slides"
        sources = [HERE / f"{mod}.rs" for mod in ("admission", "slides", "presentation")]
        sources.extend((HERE.parent / "pdf_component/fixture.rs", ROOT / "Cargo.lock",
                        ROOT / "crates/iris-plugin-host/src/install/archive/directory.rs"))
        cls.sources = [Reviewed.capture(path, 1 << 20) for path in sources]
        with tempfile.TemporaryDirectory() as build:
            worker = Path(build).resolve() / cls.worker_name
            compile_fixture(HERE / "slides.rs", worker, LIBRARIES)
            cls.binary = Reviewed.capture(worker, 8 << 20).verified()
        for source in cls.sources:
            source.verified()

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        (self.root / "neighbor").write_bytes(b"unrelated")
        worker = self.root / self.worker_name
        worker.write_bytes(self.binary)
        worker.chmod(0o700)
        self.sid = self.enterContext(sandbox.windows.profile(worker)) if os.name == "nt" else None
        self.component = Reviewed.capture(worker, 8 << 20)
        self.assertEqual(self.component.digest, hashlib.sha256(self.binary).digest())
        self.source = self.root / "synthetic.pptx"
        self.raw = deck.pack(deck.parts())
        self.source.write_bytes(self.raw)
        self.converter = Converter(self.component, self.sid)
        self.children = []
        original = sandbox.start_worker

        @contextmanager
        def observed(*args, **kwargs):
            with original(*args, **kwargs) as child:
                self.children.append(child)
                yield child

        self.enterContext(patch.object(sandbox, "start_worker", new=observed))

    def tearDown(self):
        for child in self.children:
            self.assertIsNotNone(child.returncode)
            self.assertTrue(child.stdin.closed and child.stdout.closed)
            if os.name != "nt":
                with self.assertRaises(ChildProcessError):
                    os.waitpid(child.pid, os.WNOHANG)
        self.assertFalse(self.converter.active)
        self.assertEqual((self.root / "neighbor").read_bytes(), b"unrelated")
        expected = {"neighbor", self.source.name}
        if self.converter.generation is not None:
            expected.add(self.worker_name)
            self.component.verified()
        self.assertEqual({p.name for p in self.root.iterdir()}, expected)
        for source in self.sources:
            source.verified()

    def remove(self):
        self.assertFalse(self.converter.active)
        self.assertTrue(all(c.returncode is not None for c in self.children))
        self.converter.revoke()
        self.component.path.unlink()
        self.assertFalse(self.component.path.exists())

    def job(self):
        return self.converter.review(self.source, allow=True)

    def test_slide_order_paint_text_and_original_survive_uninstall(self):
        with sandbox.admitted_worker(self.component.path, "control", sid=self.sid) as (_, receipt):
            self.assertEqual(receipt, b"AAAA" if os.name == "nt" else b"AAA")
        started = time.monotonic()
        job = self.job()
        pdf = self.converter.run(job)
        elapsed = (time.monotonic() - started) * 1000
        self.assertEqual(job.sent, len(self.raw))
        self.assertGreater(job.sent, 512)
        self.assertEqual(self.source.read_bytes(), self.raw)
        self.assertIn(b"/Type /Pages /Count 2 ", pdf)
        self.assertIn(b"0.000000 0.000000 1.000000 rg 224 114 72 42 re f", pdf)
        self.assertIn(b"1.000000 0.000000 0.000000 rg 24 114 72 42 re f", pdf)
        self.assertLess(pdf.index(b"(Page 218) Tj"), pdf.index(b"(Page 53) Tj"))
        replacement = deck.pack(deck.parts("Page 104"), ZIP_STORED)
        self.source.write_bytes(replacement)
        changed = self.converter.run(self.job())
        self.assertIn(b"(Page 104) Tj", changed)
        self.assertNotIn(b"(Page 218) Tj", changed)
        self.assertEqual(self.source.read_bytes(), replacement)
        self.remove()
        with self.assertRaises(PermissionError):
            self.job()
        # No converter is active. Check that a separate PDF process can
        # both extract the two different labels and rasterize each page.
        if sys.platform == "darwin":
            with tempfile.TemporaryDirectory() as temp:
                home = Path(temp).resolve()
                (home / "neighbor").write_bytes(b"unrelated")
                reader = mac_reader(home)
                for page, label, left, right in (
                        (1, "Page 218", b"\xff" * 4, b"\xff\x00\x00\xff"),
                        (2, "Page 53", b"\x00\x00\xff\xff", b"\xff" * 4)):
                    pixels, actual = read_page(reader, pdf, page)
                    self.assertEqual(actual, label)
                    for x, expected in ((60, left), (250, right)):
                        pos = 4 * (int(45 * 6.4) * 2048 + int(x * 6.4))
                        self.assertEqual(pixels[pos:pos + 4], expected)
                    # Each character must have left actual visible ink.
                    for n, char in enumerate(label):
                        if char != " ":
                            x0 = int((24 + n * 12) * 6.4)
                            self.assertTrue(any(
                                min(pixels[y*8192+x0*4:y*8192+(x0+64)*4:4]) < 40 for y in range(704, 796)
                            ))
                self.assertEqual((home / "neighbor").read_bytes(), b"unrelated")
                self.assertFalse((home / "denied").exists())
        print(f"M3-2f {sys.platform}, probe-only component {self.component.revision[2]} B, "
              f"SHA-256 {self.component.digest.hex()}, PPTX {job.sent} B, PDF {len(pdf)} B, "
              f"{elapsed:.1f} ms including worker lifecycle and verification. "
              f"Native page pixels checked: {sys.platform == 'darwin'}. No release signature or installation.")

    def test_no_grant_expiry_changed_component_or_revision_cannot_start(self):
        with self.assertRaises(PermissionError):
            self.converter.review(self.source, allow=False)
        cancelled = self.job()
        cancelled.cancelled = True
        with self.assertRaises(PermissionError):
            self.converter.run(cancelled)
        with self.assertRaises(TimeoutError):
            self.converter.run(self.job(), timeout=0)
        invalid = replace(self.component, digest=bytes(32))
        with self.assertRaises(PermissionError):
            self.converter.install(invalid)
        self.converter.worker = invalid
        with self.assertRaises(PermissionError):
            self.converter.run(self.job())
        self.converter.worker = self.component
        old = self.job()
        self.converter.install(self.component)
        with self.assertRaises(PermissionError):
            self.converter.run(old)
        reviewed = self.job()
        other = self.root / "replacement"
        other.write_bytes(self.raw)
        other.replace(self.source)
        with self.assertRaises(PermissionError):
            self.converter.run(reviewed)
        self.assertEqual(self.children, [])
        self.assertEqual(reviewed.sent, 0)
        self.assertIsNone(self.converter.page_set)
        # A same-size byte-for-byte substitute still has a new identity.
        other.write_bytes(self.binary)
        other.chmod(0o700)
        other.replace(self.component.path)
        with self.assertRaisesRegex(PermissionError, "review changed"):
            self.converter.run(self.job())
        self.assertEqual(self.children, [])
        self.remove()

    def test_abort_mid_read_never_requests_the_rest_or_overwrites_a_prior_page(self):
        prior = self.converter.run(self.job())
        for operation in ("cancel", "replace", "revoke"):
            job = self.job()

            def withdraw(active):
                self.assertEqual(active.sent, 512)
                with self.assertRaisesRegex(PermissionError, "recursive"):
                    self.converter.run(self.job())
                with self.assertRaisesRegex(PermissionError, "active component"):
                    self.converter.install(self.component)
                if operation == "cancel":
                    active.cancelled = True
                elif operation == "replace":
                    self.source.write_bytes(deck.pack(deck.parts("Page 131")))
                else:
                    self.converter.revoke()

            with self.subTest(operation=operation), self.assertRaises(PermissionError):
                self.converter.run(job, after_block=withdraw)
            self.assertEqual(job.sent, 512)
            self.assertIs(self.converter.page_set, prior)
            self.assertIsNotNone(self.children[-1].returncode)
        self.assertEqual(len(self.children), 4)
        self.remove()

    def test_stalled_and_partial_workers_are_reaped_and_pdf_unchanged(self):
        prior = self.converter.run(self.job())
        with self.assertRaisesRegex(ChildProcessError, "exit 17"):
            self.converter.run(self.job(), mode="partial")
        self.assertIs(self.converter.page_set, prior)
        with self.assertRaises(TimeoutError):
            self.converter.run(self.job(), mode="blocked", timeout=2)
        self.assertIsNotNone(self.children[-1].returncode)
        self.assertIs(self.converter.page_set, prior)
        self.assertEqual(self.converter.run(self.job()), prior)

    def test_unsupported_documents_are_never_partly_published(self):
        prior = self.converter.run(self.job())
        rels = "ppt/_rels/presentation.xml.rels"
        slide = "ppt/slides/slide1.xml"
        parts = deck.parts()
        for name, edited in (
            ("macro", {"ppt/vbaProject.bin": b"synthetic inert marker"}),
            ("external", {rels: parts[rels].replace('Target="slides/slide1.xml"',
                                                   'TargetMode="External" Target="https://invalid.invalid/"')}),
            ("parent", {rels: parts[rels].replace('slides/slide1.xml', '../slide1.xml')}),
            ("recursive", {rels: parts[rels].replace('slides/slide2.xml', 'presentation.xml')}),
            ("macro-type", {"[Content_Types].xml": parts["[Content_Types].xml"].replace(
                'presentationml.presentation.main', 'ms-powerpoint.presentation.macroEnabled.main')}),
            ("animation", {slide: parts[slide].replace('</p:sld>', '<p:timing/></p:sld>')}),
            ("hidden", {slide: parts[slide].replace('<p:sld ', '<p:sld show="0" ')}),
            ("transparency", {slide: parts[slide].replace('<a:srgbClr val="FF0000"/>',
                                                        '<a:srgbClr val="FF0000"><a:alpha val="0"/></a:srgbClr>')}),
            ("font-style", {slide: parts[slide].replace('sz="1600"', 'sz="1600" b="true"')}),
            ("inset", {slide: parts[slide].replace('lIns="0"', 'lIns="1270000"')}),
            ("rotation", {slide: parts[slide].replace('<a:bodyPr ', '<a:bodyPr rot="5400000" ')}),
            ("auto-fit", {slide: parts[slide].replace('bIns="0"/>', 'bIns="0"><a:spAutoFit/></a:bodyPr>')}),
            ("list-style", {slide: parts[slide].replace('<a:lstStyle/>',
                                                       '<a:lstStyle><a:lvl1pPr marL="1270000"/></a:lstStyle>')}),
            ("xml-dtd", {slide: '<!DOCTYPE x [<!ENTITY inert "3">]>' + parts[slide]}),
            ("outside", {"../slide3.xml": '<stub/>'}),
            ("oversize", {slide: parts[slide] + ' ' * (64 << 10)}),
            ("empty", {slide: ""}),
            ("unsupported-glyph", {slide: deck.slide("Page #3", "EE4400", 24)}),
        ):
            self.source.write_bytes(deck.pack(parts | edited))
            with self.subTest(case=name), self.assertRaisesRegex(ChildProcessError, "exit 4"):
                self.converter.run(self.job())
            self.assertIs(self.converter.page_set, prior)
        self.source.write_bytes(self.raw[:-1])
        with self.assertRaisesRegex(ChildProcessError, "exit 4"):
            self.converter.run(self.job())
        self.source.write_bytes(bytes((256 << 10) + 1))
        with self.assertRaisesRegex(ValueError, "fixture size"):
            self.job()
        self.assertIs(self.converter.page_set, prior)


if __name__ == "__main__":
    if not sandbox.supported():
        sys.exit("Static conversion blocked: native isolation unavailable")
    LIBRARIES = cargo_libraries(sys.stdin)
    unittest.main()
