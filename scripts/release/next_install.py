#!/usr/bin/env python3
"""Stage a pinned Next build offline. Does not install, launch, sign or publish.

"identity" prints the exact candidate identity to bind at build time. Supply
the independently pinned build JSON to "stage" and its digest again to "verify".
Repeat "identity --open-with EXT" to offer specific local media types in
Open With. Omit it for no file associations. Never changes a system default.
Its fields are schema (1), identity, version (0.0.x), build (integer), commit
(full Git revision), and files. Each file maps its package-relative name to
{size, sha256, executable}. Only listed files are read from the payload tree.
Include the player, its native iris-pdf-worker sibling and the worker's
SHA-256 file. The helper digest belongs in Contents/Resources on macOS.
The output is a new directory, including an unsigned native assembly, the
original build JSON and a reproducible assembly index. Windows ZIP, macOS
application ZIP and extracted Linux AppDir archives are included for their
corresponding forms. A digest is an input pin only. It cannot authorize a
source, signing identity or release.
"layout" rehearses the directory split in a separate fresh scratch folder.
It creates empty locations, never a launcher selector or installed profile.
"rehearse" copies one or two verified assemblies per channel into a fresh
throwaway tree, probes them together and removes only the verified copies.
Never point the scratch argument at an installation or profile.
"""
import argparse
from contextlib import contextmanager
from dataclasses import dataclass
import errno
import gzip
import hashlib
import os
import plistlib
from pathlib import Path, PureWindowsPath
import re
import runpy
import shutil
import stat
import struct
import sys
import tarfile
from tempfile import TemporaryDirectory
import unicodedata
import zipfile

if __package__:
    from .next_install_layout import (
        CHANNELS, FORMS, OPEN_WITH, artifact_stem, desktop_entry, encode, generated, identity, locations, record,
        pdf_paths, windows_imports, windows_system_library,
    )
else:
    from next_install_layout import (
        CHANNELS, FORMS, OPEN_WITH, artifact_stem, desktop_entry, encode, generated, identity, locations, record,
        pdf_paths, windows_imports, windows_system_library,
    )

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from run_evidence import parse_evidence_json


MAX_INPUT = 4 << 20
MAX_PACKAGE = 512 << 20
MAX_FILES = 8192
ZIP_FORMS = {"windows-zip", "macos-app"}
WINDOWS_LENGTH_ERROR = "Windows path too long, choose a shorter local directory"
DIGEST = re.compile(r"[0-9a-f]{64}")
RESERVED = {"con", "prn", "aux", "nul", "clock$", *[f"{p}{i}" for p in ("com", "lpt") for i in range(10)]}
PRIVATE = {"portable_data", "iris-next", "iris-next-portable", "restart.fixture",
           "settings.conf", "credential_index.json", "latest.json",
           "latest.json.sig", "iris-instance.lock", "iris-updater.exe", "update-signing.pub",
           "_codesignature", "iris.app"}


def require(valid, message):
    if not valid:
        raise ValueError(message)


def _plain(info):
    return (not stat.S_ISLNK(info.st_mode) and not getattr(info, "st_reparse_tag", 0)
            and not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _local(path):
    require(".." not in path.parts and not str(path).startswith(("//", "\\\\")), "unexpected path root")
    if isinstance(path, PureWindowsPath):
        require(all(":" not in part for part in path.parts if part != path.anchor), "unexpected alternate data stream")


def _windows_tree(root, files=(), directories=()):
    """Preflight classic Win32 limits, without changing policy or using device paths."""
    if not isinstance(root, PureWindowsPath):
        return

    def check(path, limit):
        # MAX_PATH includes the NUL. Directory creation reserves 12 more
        # UTF-16 code units for a short name.
        require(len(str(path).encode("utf-16-le")) < 2 * limit, WINDOWS_LENGTH_ERROR)

    check(root, 248)
    for name in directories:
        check(root / name, 248)
    for name in files:
        path = root / name
        check(path.parent, 248)
        check(path, 260)


def _directory(path):
    path = Path(path).absolute()
    _local(path)
    _windows_tree(path)
    for item in (*reversed(path.parents), path):
        info = item.lstat()
        require(_plain(info) and stat.S_ISDIR(info.st_mode), "redirected or missing directory")
    return path


def _fresh(path, protected):
    path = Path(path)
    parent = _directory(path.parent)
    target = parent / path.name
    _local(target)
    _windows_tree(target)
    require(path.name not in {"", ".", ".."} and not os.path.lexists(target)
            and not any(p.samefile(protected) for p in (parent, *parent.parents)),
            "choose a fresh output outside the input")
    return target


@dataclass(frozen=True)
class _FileStamp:
    binding: tuple
    ctime_ns: int


def _stamp(info):
    require(_plain(info) and stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "non-regular or linked file")
    require(info.st_ino != 0, "missing file identity")
    # Windows Python 3.12 can give different ctimes via lstat and fstat on
    # extracted files. Bind the two views by the full ID, size, mtime and
    # creation time, and check each view's own ctime across the read.
    clock = info.st_ctime_ns
    if hasattr(info, "st_file_attributes") and hasattr(info, "st_birthtime_ns"):
        clock = info.st_birthtime_ns
    return _FileStamp((info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, clock), info.st_ctime_ns)


@contextmanager
def _open(path, limit):
    parent = _directory(path.parent)
    _local(path)
    _windows_tree(parent, [path.name])
    info = path.lstat()
    before = _stamp(info)
    require(info.st_size <= limit, "input exceeds size limit")
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as source:
        opened = _stamp(os.fstat(source.fileno()))
        require(opened.binding == before.binding and _stamp(path.lstat()) == before, "input replaced before read")
        yield source
        require(_stamp(os.fstat(source.fileno())) == opened and _stamp(path.lstat()) == before,
                "input changed during read")


def _small(path):
    with _open(path, MAX_INPUT) as source:
        data = source.read(MAX_INPUT + 1)
        require(len(data) <= MAX_INPUT, "oversized metadata")
        return data


def _transfer(path, expected, sink=None):
    with _open(path, expected["size"]) as source:
        return _stream(source, expected, sink)


def _stream(source, expected, sink=None):
    digest = hashlib.sha256()
    remaining = expected["size"]
    header = b""
    while data := source.read(min(remaining + 1, 1 << 20)):
        remaining -= len(data)
        require(remaining >= 0, "file grew during assembly")
        if not header:
            header = data[:65536]
        digest.update(data)
        if sink is not None:
            sink.write(data)
    require(not remaining and digest.hexdigest() == expected["sha256"], "package file digest or size mismatch")
    return header


def _native(data, item, *, dll=False):
    """Check the selected architecture without loading or executing any input."""
    platform = item["platform"]
    if platform == "windows":
        require(len(data) >= 64 and data.startswith(b"MZ"), "missing PE header")
        offset = struct.unpack_from("<I", data, 60)[0]
        require(64 <= offset <= len(data) - 26, "invalid PE header offset")
        magic, cpu, sections, optional, flags, kind = struct.unpack_from("<4sHH12xHHH", data, offset)
        valid = (magic == b"PE\0\0" and cpu == 0x8664 and 0 < sections <= 96 and optional >= 112
                 and offset + 24 + optional + sections * 40 <= len(data)
                 and flags & 2 and bool(flags & 0x2000) == dll and kind == 0x20b)
    elif platform == "macos":
        machine = 0x100000c if item["arch"] == "arm64" else 0x1000007
        valid = (len(data) >= 32 and data[:4] == b"\xcf\xfa\xed\xfe"
                 and struct.unpack_from("<I4xI", data, 4) == (machine, 2))
    else:
        valid = (len(data) >= 64 and data[:7] == b"\x7fELF\x02\x01\x01"
                 and struct.unpack_from("<HHI", data, 16) in ((2, 62, 1), (3, 62, 1)))
    require(valid, "wrong executable architecture or type")


def _check_player(payload, item, files):
    player = item["executable"]
    worker, digest = pdf_paths(item)
    require(worker in files and files[worker]["executable"] and files[worker]["size"] <= 64 << 20,
            "missing or invalid PDF worker")
    require(files.get(digest) == record((files[worker]["sha256"] + "\n").encode()),
            "missing or mismatched PDF worker digest")
    if item["platform"] != "windows":
        _native(_transfer(payload / player, files[player]), item)
        _native(_transfer(payload / worker, files[worker]), item)
        return
    # Inspect the exact files that the installed loader will need. Resolve
    # names against pinned siblings only, never turn an import into a path.
    siblings = {name.lower(): name for name in files if "/" not in name and name.lower().endswith(".dll")}
    pending, seen = [worker, player], {player, worker}
    while pending:
        name = pending.pop()
        entry = files[name]
        with _open(payload / name, entry["size"]) as source:
            _native(_stream(source, entry), item, dll=name not in (player, worker))
            try:
                imports = windows_imports(source, "package member")
            except RuntimeError as exc:
                raise ValueError("invalid Windows import table") from exc
        keys = {dep.lower() for dep in imports}
        if name == player:
            # crates/iris-mpv/build.rs always links the shared media runtime.
            require(any(re.fullmatch(r"(?:lib)?mpv(?:-[0-9]+)?\.dll", key) for key in keys),
                    "missing media DLL import")
        for key in keys:
            require("/" not in key and "\\" not in key and ":" not in key, "invalid Windows DLL name")
            dependency = siblings.get(key)
            if name == worker:
                require(dependency is None and windows_system_library(key), "non-system PDF worker DLL")
            if dependency is None:
                require(windows_system_library(key), "missing colocated Windows DLL")
            elif dependency not in seen:
                seen.add(dependency)
                pending.append(dependency)


def _check_name(name):
    require(isinstance(name, str) and len(name.encode()) <= 1024, "invalid package file name")
    parts = name.split("/")
    require(len(parts) <= 24, "excessive package depth")
    for part in parts:
        key = unicodedata.normalize("NFKC", part).casefold()
        require(re.fullmatch(r"[\w +@().,-]+", part) and not part.startswith((".", " "))
                and not part.endswith((".", " ")) and len(part.encode()) <= 255
                and key.split(".", 1)[0].rstrip() not in RESERVED and key not in PRIVATE
                and not re.fullmatch(r"iris-next-(stable|preview|dev)-data", key)
                and not re.fullmatch(r"unins[0-9]{3}\.(?:exe|dat|msg)", key)
                and not re.search(r"\.(?:sqlite3?|db)(?:-wal|-shm|-journal)?$", key)
                and not key.endswith((".p12", ".pfx", ".pem", ".key")),
                "unsafe or private package name")


def _unique(names):
    entries = {}
    for name in names:
        parts = name.split("/")
        for n in range(1, len(parts) + 1):
            path = "/".join(parts[:n])
            key = unicodedata.normalize("NFKC", path).casefold()
            old = entries.get(key)
            require(old is None or (n < len(parts) and old == (path, False)), "colliding package names")
            entries[key] = (path, n == len(parts))


def _bound_build(path, digest):
    raw = _small(path)
    require(DIGEST.fullmatch(digest) and hashlib.sha256(raw).hexdigest() == digest,
            "input inventory digest mismatch")
    build = parse_evidence_json(raw.decode())
    require(isinstance(build, dict)
            and build.keys() == {"schema", "identity", "version", "build", "commit", "files"}
            and type(build["schema"]) is int and build["schema"] == 1, "unexpected build format")
    item = build["identity"]
    require(isinstance(item, dict), "missing identity")
    target = f"{item.get('platform')}-{item.get('arch')}"
    expected = identity(target, item.get("install_type"), item.get("channel"), open_with=item.get("open_with", ()))
    require(encode(expected) == encode(item), "wrong or unbound candidate identity")
    version = build["version"]
    require(isinstance(version, str) and re.fullmatch(r"0\.0\.(0|[1-9]\d{0,4})", version, re.ASCII)
            and int(version.split(".")[-1]) <= 65535
            and type(build["build"]) is int and 1 <= build["build"] <= 65535, "invalid version or build")
    legacy = parse_evidence_json(_small(Path(__file__).resolve().parents[1] / "fixtures/iris-legacy-release.json"))
    require(isinstance(build["commit"], str) and re.fullmatch("[0-9a-f]{40}", build["commit"])
            and build["commit"] not in {legacy["player"]["commit"], "0" * 40}, "invalid or legacy revision")
    files = build["files"]
    require(isinstance(files, dict) and 0 < len(files) <= MAX_FILES, "bad payload inventory")
    total = 0
    for name, entry in files.items():
        _check_name(name)
        require(isinstance(entry, dict) and entry.keys() == {"size", "sha256", "executable"}
                and type(entry["size"]) is int and entry["size"] >= 0
                and isinstance(entry["sha256"], str) and DIGEST.fullmatch(entry["sha256"])
                and type(entry["executable"]) is bool, "bad file record")
        total += entry["size"]
    require(total <= MAX_PACKAGE, "oversized payload")
    require(item["executable"] in files and files[item["executable"]]["executable"], "missing Next player")
    additions, extras = generated(build, digest, _small)
    _unique([*files, *additions])
    extras["next-build.json"] = raw
    return build, additions, extras


def _payload(base, build):
    return base / "payload" / build["identity"]["root"]


def _tree(files):
    # Keep the existing updater's UTF-8 row ordering and path convention.
    # Executable bits are validated separately by _inventory.
    canonical = runpy.run_path(str(Path(__file__).with_name("build-delta.py")))["canonical_tree_sha256"]
    return canonical([dict(path=name, op="copy", size=row["size"], sha256=row["sha256"])
                      for name, row in files.items()])


def _write(path, data, executable=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as sink:
        sink.write(data)
    path.chmod(0o755 if executable else 0o644)


class _Archive:
    """Produce identical archive bytes for writing and verification without extracting anything."""
    def __init__(self, sink):
        self.sink = sink
        self.digest = hashlib.sha256()
        self.size = 0

    def write(self, data):
        self.digest.update(data)
        self.size += len(data)
        if self.sink is not None:
            self.sink.write(data)
        return len(data)

    def flush(self):
        if self.sink is not None:
            self.sink.flush()


def _zip(payload, records, sink):
    output = _Archive(sink)
    with zipfile.ZipFile(output, mode="w", compression=zipfile.ZIP_STORED) as package:
        for name, expected in sorted(records.items()):
            member = zipfile.ZipInfo(f"{payload.name}/{name}", (1980, 1, 1, 0, 0, 0))
            member.create_system = 3
            member.external_attr = (stat.S_IFREG | (0o755 if expected["executable"] else 0o644)) << 16
            member.file_size = expected["size"]
            with package.open(member, "w") as target:
                _transfer(payload / name, expected, target)
    return dict(sha256=output.digest.hexdigest(), size=output.size, executable=False)


def _appdir(payload, records, sink):
    """The manual Linux package must preserve executable modes even on a non-POSIX builder."""
    output = _Archive(sink)
    with gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0, compresslevel=6) as compressed:
        with tarfile.open(mode="w|", fileobj=compressed) as package:
            for name, expected in sorted(records.items()):
                member = tarfile.TarInfo(f"{payload.name}/{name}")
                member.mode = 0o755 if expected["executable"] else 0o644
                member.size = expected["size"]
                with _open(payload / name, member.size) as source:
                    _stream(source, expected)
                    source.seek(0)
                    package.addfile(member, source)
    return dict(sha256=output.digest.hexdigest(), size=output.size, executable=False)


def inspect_program(source, target, channel, version, build, commit):
    """Reconstruct the embedded build inputs from a portable ZIP or AppDir, without launching it."""
    form = {"macos": "macos-app", "linux": "linux-extracted", "windows": "windows-zip"}[target.split("-")[0]]
    base = identity(target, form, channel)
    prefix = base["root"] + "/"
    binding = base["compliance"] + "/next-install.json"
    files = {}
    total = 0
    with TemporaryDirectory() as temp:
        payload = Path(temp).resolve()

        def inspect(name, size, mode, stream):
            nonlocal total
            total += size
            require(0 <= size and total <= MAX_PACKAGE and len(files) < MAX_FILES, "oversized program archive")
            require(name.startswith(prefix) and mode in (0o755, 0o644), "wrong archive root or permissions")
            path = name[len(prefix):]
            require(path not in files and (path != binding or size <= MAX_INPUT), "duplicate or oversized policy")
            # Save only the bounded metadata and files needed by the native
            # header/import checks. Nothing from the archive is marked executable.
            if path in (binding, base["executable"], pdf_paths(base)[0]) or (
                    base["platform"] == "windows" and path.lower().endswith(".dll")):
                _check_name(path)
                destination = payload / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                with destination.open("xb") as sink:
                    shutil.copyfileobj(stream, sink, 1 << 20)
                with _open(destination, size) as item:
                    require(os.fstat(item.fileno()).st_size == size, "incomplete program member")
                    digest = hashlib.file_digest(item, "sha256").hexdigest()
            else:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            files[path] = dict(size=size, sha256=digest, executable=mode == 0o755)

        if form == "linux-extracted":
            with tarfile.open(fileobj=source, mode="r|gz") as archive:
                for entry in archive:
                    require(entry.type == tarfile.REGTYPE and not entry.sparse, "unexpected AppDir member")
                    with archive.extractfile(entry) as stream:
                        inspect(entry.name, entry.size, entry.mode, stream)
        else:
            with zipfile.ZipFile(source) as archive:
                require(0 < len(archive.infolist()) <= MAX_FILES, "empty or oversized desktop ZIP")
                for entry in archive.infolist():
                    mode = entry.external_attr >> 16
                    require(entry.orig_filename == entry.filename and stat.S_ISREG(mode)
                            and not entry.flag_bits & 1, "invalid ZIP member")
                    with archive.open(entry) as stream:
                        inspect(entry.filename, entry.file_size, stat.S_IMODE(mode), stream)
        _unique(files)
        require(binding in files, "missing Next installation policy")
        policy = parse_evidence_json(_small(payload / binding))
        require(isinstance(policy, dict) and isinstance(policy.get("identity"), dict)
                and isinstance(policy.get("input_sha256"), str) and DIGEST.fullmatch(policy["input_sha256"])
                and policy["input_sha256"] != "0" * 64, "invalid Next installation binding")
        item = identity(target, form, channel, open_with=policy["identity"].get("open_with", ()))
        metadata = dict(schema=1, identity=item, version=version, build=build, commit=commit)
        additions, _ = generated(metadata, policy["input_sha256"], _small)
        for path, data in additions.items():
            require(files.get(path) == record(*data), "archive target, version, commit or channel differs")
        original = {name: row for name, row in files.items() if name not in additions}
        # Generated names such as AppDir's .DirIcon are checked byte-for-byte
        # above. Enforce the payload admission policy on every input name.
        for name in original:
            _check_name(name)
        build_bytes = encode(dict(metadata, files=original))
        require(hashlib.sha256(build_bytes).hexdigest() == policy["input_sha256"],
                "archive differs from its canonical next-build input")
        require(item["executable"] in files and files[item["executable"]]["executable"],
                "missing or non-executable Next player")
        _check_player(payload, item, files)
    return dict(input_sha256=policy["input_sha256"], tree_sha256=_tree(files)), files


def _appimage(source):
    """The type-2 runtime precedes a little-endian SquashFS 4.0 filesystem."""
    size = source.seek(0, 2)
    source.seek(0)
    tail = b""
    while data := source.read(1 << 20):
        chunk = tail + data
        marker = chunk.find(b"hsqs")
        while 0 <= marker <= len(chunk) - 96:
            offset = source.tell() - len(chunk) + marker
            version = struct.unpack_from("<HH", chunk, marker + 28)
            used, = struct.unpack_from("<Q", chunk, marker + 40)
            if offset >= 64 and version == (4, 0) and 96 <= used <= size - offset:
                return
            marker = chunk.find(b"hsqs", marker + 1)
        tail = chunk[-95:]
    raise ValueError("missing AppImage SquashFS filesystem")


def inspect_container(source, target, kind):
    """Validate native container structure. Does not execute or mount files."""
    if kind == "dmg":
        size = source.seek(0, 2)
        require(size > 512, "truncated DMG")
        source.seek(-512, 2)
        footer = source.read(512)
        offset, length = struct.unpack_from(">QQ", footer, 216)
        require(struct.unpack_from(">4sII", footer) == (b"koly", 4, 512)
                 and 0 < offset <= size - 512 and 0 < length <= min(MAX_INPUT, size - 512 - offset),
                 "invalid DMG trailer")
        source.seek(offset)
        blocks = plistlib.loads(source.read(length))["resource-fork"]["blkx"]
        require(isinstance(blocks, list) and blocks
                 and all(isinstance(block, dict) and isinstance(block.get("Data"), bytes)
                         and block["Data"].startswith(b"mish") for block in blocks), "invalid DMG block map")
    elif kind == "installer":
        # ISCC can use a 32-bit loader for an x64 installation. Its PE
        # does not establish the architecture of the installed program.
        data = source.read(65536)
        require(len(data) >= 64 and data.startswith(b"MZ"), "missing Setup header")
        offset, = struct.unpack_from("<I", data, 60)
        require(64 <= offset <= len(data) - 26, "invalid Setup PE offset")
        magic, machine, sections, optional, flags, pe_kind = struct.unpack_from("<4sHH12xHHH", data, offset)
        require(magic == b"PE\0\0" and (machine, pe_kind) in ((0x14c, 0x10b), (0x8664, 0x20b))
                 and 0 < sections <= 96 and optional >= 96 and flags & 2 and not flags & 0x2000
                 and offset + 24 + optional + 40 * sections <= len(data), "invalid Setup PE")
    else:
        data = source.read(65536)
        require(kind == "appimage" and target == "linux-x86_64", "unknown native container")
        _native(data, identity(target, "linux-appimage", "dev"))
        require(data[8:11] == b"AI\x02", "missing type 2 AppImage header")
        _appimage(source)


def _directory_id(path):
    info = path.lstat()
    require(_plain(info) and stat.S_ISDIR(info.st_mode) and info.st_ino, "missing directory identity")
    return info.st_dev, info.st_ino


def _inventory(folder, records, *, directories=None):
    """Reject extra files, directories, links or changed bytes inside the staged output."""
    dirs = {p.as_posix() for name in records for p in Path(name).parents}
    pending = [folder]
    seen = {}
    while pending:
        current = pending.pop()
        if directories is not None:
            directories[current] = _directory_id(current)
        for child in current.iterdir():
            name = child.relative_to(folder).as_posix()
            info = child.lstat()
            if stat.S_ISDIR(info.st_mode):
                require(_plain(info) and name in dirs, "unexpected or linked directory")
                pending.append(child)
                continue
            require(name in records, "unexpected output file")
            _transfer(child, records[name])
            if os.name != "nt":
                expected_mode = 0o755 if records[name]["executable"] else 0o644
                require(stat.S_IMODE(info.st_mode) == expected_mode, "wrong executable mode")
            seen[name] = _stamp(info)
    require(seen.keys() == records.keys(), "missing output files")
    return seen


def _copy_files(source, payload, files, archive=None):
    for name, expected in files.items():
        target = payload / name
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open("xb") as sink:
            if archive is None:
                _transfer(source / name, expected, sink)
            else:
                # Destinations always come from the verified assembly, never an archive path.
                read = archive.extractfile if isinstance(archive, tarfile.TarFile) else archive.open
                with read(f"{source.name}/{name}") as member:
                    _stream(member, expected, sink)
        target.chmod(0o755 if expected["executable"] else 0o644)


def _assemble(folder, build, additions, extras, source):
    write = source is not None
    payload = _payload(folder, build)
    item = build["identity"]
    files = build["files"] | {name: record(*part) for name, part in additions.items()}
    if write:
        _windows_tree(payload, files)
        _copy_files(source, payload, build["files"])
        for name, (data, executable) in additions.items():
            _write(payload / name, data, executable)
        for name, data in extras.items():
            _write(folder / name, data)
    _check_player(payload, item, files)
    records = {f"payload/{item['root']}/{name}": details for name, details in files.items()}
    records.update({name: record(data) for name, data in extras.items()})
    if item["install_type"] in ZIP_FORMS or item["install_type"] == "linux-extracted":
        writer, suffix = (_zip, ".zip") if item["install_type"] in ZIP_FORMS else (_appdir, ".AppDir.tar.gz")
        name = artifact_stem(build) + suffix
        if write:
            with (folder / name).open("xb") as sink:
                records[name] = writer(payload, files, sink)
            (folder / name).chmod(0o644)
        else:
            records[name] = writer(payload, files, None)
    result = dict(stage="offline-unsigned", release_eligible=False, identity=item, program_tree_sha256=_tree(files),
                  version=build["version"], build=build["build"], commit=build["commit"], files=records)
    index = encode(result)
    if write:
        _write(folder / "assembly.json", index)
    _inventory(folder, records | {"assembly.json": record(index)})
    return result


def _publish(source, target):
    """Move an entry out of private staging without replacing a late file."""
    if os.path.lexists(target):
        raise FileExistsError("destination already in use")
    if os.name == "nt":
        # Windows rename refuses every existing destination.
        source.rename(target)
        return
    if source.is_dir():
        # POSIX rename can replace a directory created after the existence
        # check when it is still empty. Reserve every directory exclusively.
        source = _directory(source)
        target.mkdir(mode=stat.S_IMODE(source.stat().st_mode))
        owner = _directory_id(_directory(target))
        for entry in source.iterdir():
            require(_directory_id(_directory(target)) == owner, "replaced output directory")
            _publish(entry, target / entry.name)
        require(_directory_id(_directory(target)) == owner, "replaced output directory")
        source.rmdir()
        return
    # POSIX rename would overwrite an intervening file. Link from the same
    # filesystem, or copy exclusively on volumes without hard link support.
    try:
        os.link(source, target)
    except OSError as error:
        if error.errno not in (errno.EPERM, errno.ENOTSUP, errno.EOPNOTSUPP, errno.ENOSYS):
            raise
        with source.open("rb") as data, target.open("xb") as sink:
            shutil.copyfileobj(data, sink)
            os.fchmod(sink.fileno(), stat.S_IMODE(os.fstat(data.fileno()).st_mode))
    source.unlink()


@contextmanager
def _prepare(output, marker):
    """Assemble beside the requested output. Leave existing directories untouched."""
    # Keep the random suffix and exclusive creation. A long extra prefix can
    # exceed MAX_PATH even when every final package name fits.
    prefix = "" if os.name == "nt" else ".next-staging-"
    with TemporaryDirectory(prefix=prefix, dir=output.parent) as work:
        scratch = Path(work)
        yield scratch
        # A failed handoff without the final index remains unverifiable.
        output.mkdir(mode=0o700)
        owner = _directory_id(_directory(output))
        for child in sorted(scratch.iterdir(), key=lambda p: p.name == marker):
            require(_directory_id(_directory(output)) == owner, "replaced output directory")
            _publish(child, output / child.name)


def stage(payload, build_path, digest, output):
    source = _directory(payload)
    output = _fresh(output, source)
    build, additions, extras = _bound_build(Path(build_path), digest)
    # A renamed package must not become another channel's input just because
    # the caller omitted our embedded binding from a new inventory.
    _windows_tree(source, [build["identity"]["compliance"] + "/next-install.json"])
    try:
        compliance = _directory(source / build["identity"]["compliance"])
        (compliance / "next-install.json").lstat()
    except FileNotFoundError as exc:
        # ERROR_FILENAME_EXCED_RANGE is also mapped to FileNotFoundError.
        if getattr(exc, "winerror", None) not in (None, 2, 3):
            raise
    else:
        raise ValueError("already assembled payload, use fresh build inputs")
    with _prepare(output, "assembly.json") as scratch:
        result = _assemble(scratch, build, additions, extras, source)
        _windows_tree(output, [*result["files"], "assembly.json"])
        return result


def verify(output, digest):
    folder = _directory(output)
    build, additions, extras = _bound_build(folder / "next-build.json", digest)
    return _assemble(folder, build, additions, extras, None)


def layout(output, digest, scratch, *, portable=False):
    """Rehearse first handoff only. OS root names are literal children of scratch."""
    folder = _directory(output)
    scratch = _fresh(scratch, folder)
    stage_index = verify(folder, digest)
    item = stage_index["identity"]
    paths = locations(item, portable)
    _unique(paths.values())
    _windows_tree(scratch, ["layout.json"], paths.values())
    notice = dict(stage="layout-only", release_eligible=False, portable=portable, paths=paths,
                  app_id=item["app_id"], install_type=item["install_type"],
                  program_tree_sha256=stage_index["program_tree_sha256"])
    # An unwritable portable root is an error. Never retry in the regular
    # profile or move/copy an earlier program, credential or revocation file.
    with _prepare(scratch, "layout.json") as work:
        _windows_tree(work, ["layout.json"], paths.values())
        for path in paths.values():
            (work / path).mkdir(parents=True, mode=0o700)
        _write(work / "layout.json", encode(notice))
    return notice


def _materialize(output, index, destination, files):
    source = _payload(output, index)
    form = index["identity"]["install_type"]
    if form not in ZIP_FORMS and form != "linux-extracted":
        _copy_files(source, destination, files)
        return
    name = artifact_stem(index) + (".zip" if form in ZIP_FORMS else ".AppDir.tar.gz")
    expected = index["files"][name]
    with _open(output / name, expected["size"]) as raw:
        _stream(raw, expected)
        raw.seek(0)
        reader = zipfile.ZipFile(raw) if form in ZIP_FORMS else tarfile.open(fileobj=raw, mode="r:gz")
        with reader as archive:
            # Recovery may need a subset, but must still verify the whole
            # pinned archive and its original member list.
            members = sorted(key.removeprefix("payload/") for key in index["files"] if key.startswith("payload/"))
            if isinstance(archive, tarfile.TarFile):
                require(archive.getnames() == members and all(m.isfile() for m in archive),
                        "unexpected AppDir member list")
            else:
                require(archive.namelist() == members, "unexpected ZIP member list")
            _copy_files(source, destination, files, archive)


@dataclass
class _DesktopEntry:
    """Only this file is ours. Other applications share its parent."""
    path: Path
    parent_id: tuple
    stamp: _FileStamp
    data: bytes

    def _check_parent(self):
        require(_directory_id(_directory(self.path.parent)) == self.parent_id, "replaced desktop directory")

    def probe(self):
        self._check_parent()
        require(_stamp(self.path.lstat()) == self.stamp, "replaced desktop entry")
        _transfer(self.path, record(self.data))

    def restore(self):
        self._check_parent()
        # Exclusive creation. A new owner may have arrived while removal failed.
        _write(self.path, self.data)
        self.stamp = _stamp(self.path.lstat())
        self.probe()


@dataclass(frozen=True)
class _Copy:
    """Ownership stays in memory. Never accept cleanup instructions from a file."""
    channel: str
    build: int
    base: Path
    folder: Path
    records: dict
    stamps: dict
    directories: dict
    entry: _DesktopEntry | None

    def _check_directory(self, path):
        require(_directory_id(path) == self.directories[path], "replaced rehearsal directory")

    def _check_program(self):
        root = _directory(self.base)
        for path in self.directories:
            self._check_directory(path)
        require(_inventory(root, self.records) == self.stamps, "replaced rehearsal file")

    def probe(self):
        self._check_program()
        if self.entry:
            self.entry.probe()

    def _recover(self, source, index, removed, emptied):
        if removed:
            # Re-read the exact pinned generation, never the upgrade. Check
            # every missing byte in private staging before republishing any.
            self._check_directory(_directory(self.base))
            names = {(self.base / name).relative_to(self.folder).as_posix(): name for name in removed}
            files = {relative: self.records[name] for relative, name in names.items()}
            with TemporaryDirectory(prefix="", dir=self.base.parent) as work:
                recovery = Path(work)
                _windows_tree(recovery, files)
                _materialize(source, index, recovery, files)
                _inventory(recovery, files)
                for path in reversed(emptied):
                    self._check_directory(_directory(path.parent))
                    path.mkdir(mode=0o700)
                    self.directories[path] = _directory_id(path)
                for relative, name in names.items():
                    target = self.base / name
                    self._check_directory(_directory(target.parent))
                    _publish(recovery / relative, target)
                    self.stamps[name] = _stamp(target.lstat())
        self._check_program()
        if self.entry:
            self.entry.restore()

    def remove(self, source, index):
        root = self.base
        if self.entry:
            self.entry.probe()
            self.entry.path.unlink()
        removed, emptied = [], []
        try:
            for name, stamp in self.stamps.items():
                path = root / name
                self._check_directory(_directory(path.parent))
                require(_stamp(path.lstat()) == stamp, "replaced rehearsal file")
                path.unlink()
                removed.append(name)
            for path in sorted(self.directories, key=lambda p: len(p.parts), reverse=True):
                self._check_directory(_directory(path))
                path.rmdir()
                emptied.append(path)
        except (OSError, ValueError):
            self._recover(source, index, removed, emptied)
            raise


def _create_locations(scratch, paths):
    for relative in paths:
        child = scratch
        for component in Path(relative).parts:
            child = child / component
            try:
                child.mkdir(mode=0o700)
            except FileExistsError:
                info = child.lstat()
                require(_plain(info) and stat.S_ISDIR(info.st_mode), "redirected rehearsal path")


class _Rehearsal:
    """Place distinct generations together, with no live selector or launcher."""
    def __init__(self, candidates, scratch, *, portable=False):
        require(1 <= len(candidates) <= 2 * len(CHANNELS), "expected one or two builds per channel")
        self.sources = []
        self.copies = []
        self.portable = portable
        self.channels = {}
        identities = {}
        for output, digest in candidates:
            source = _directory(output)
            self.scratch = _fresh(scratch, source)
            index = verify(source, digest)
            item = index["identity"]
            target = (item["platform"], item["arch"], item["install_type"])
            require(not self.sources or target == self.target, "different targets or installation types")
            self.target = target
            channel = item["channel"]
            if previous := identities.get(channel):
                # A newer candidate can withdraw offers, never expand them.
                require(previous | {"open_with": None} == item | {"open_with": None}
                        and set(item.get("open_with", ())).issubset(previous.get("open_with", ())),
                        "different installation choices")
            identities[channel] = item
            history = self.channels.setdefault(channel, [])
            release = {k: index[k] for k in ("version", "build", "commit", "program_tree_sha256")}
            release["build_sha256"] = digest
            require(len(history) < 2 and (not history or _order(history[0]) < _order(release)),
                    "expected a subsequent version or build")
            # Validate every destination before creating even the first copy.
            paths = locations(item, portable)
            _windows_tree(self.scratch, ["rehearsal.json"], paths.values())
            if history:
                generation = f"{index['version']}-b{index['build']}"
                base = self.scratch / paths["programs"] / generation
                subdir = item["root"]
            else:
                # AppImage is still a real unpacked AppDir here, never a fake image file.
                base = self.scratch / Path(item["install"]).parent / item["root"]
                subdir = ""
            prefix = f"payload/{item['root']}/"
            files = {key.removeprefix(prefix): value for key, value in index["files"].items()
                     if key.startswith(prefix)}
            _windows_tree(base / subdir, files)
            history.append(release)
            self.sources.append((source, index, base, subdir, files))
        for key in ("app_id", "install", "profile", "portable_profile", "instance_lock", "ipc",
                    "credential_prefix", "plugin_activation", "registration", "update_namespace"):
            _unique(item[key] for item in identities.values())
        _unique(path for item in identities.values() for path in locations(item, portable).values())
        self.scratch.mkdir(mode=0o700)
        self.original = self.scratch.stat()

    def _check_scratch(self):
        require(os.path.samestat(_directory(self.scratch).stat(), self.original), "replaced rehearsal root")

    def populate(self):
        entries = {}
        # With no offers in the upgrade the original still owns the existing
        # launcher. Retiring that copy withdraws it after the new tree passes.
        owners = {index["identity"]["channel"]: base for _, index, base, _, _ in self.sources
                  if index["identity"].get("open_with")}
        for _, index, base, subdir, files in self.sources:
            self._check_scratch()
            item = index["identity"]
            paths = locations(item, self.portable)
            install = Path(item["install"])
            _create_locations(self.scratch, [install.parent, *paths.values()])
            if not subdir:
                require(not os.path.lexists(self.scratch / install), "existing installation")
            require(not os.path.lexists(base), "existing program generation")
            if item["platform"] == "linux" and owners.get(item["channel"]) == base:
                shared = Path("XDG_DATA_HOME/applications")
                _create_locations(self.scratch, [shared])
                entry = self.scratch / shared / item["registration"]
                require(not os.path.lexists(entry), "existing desktop registration")
                data = desktop_entry(item, _small, base / subdir, expected=files[item["registration"]])
                entries[base] = entry, data

        for source, index, base, subdir, files in self.sources:
            self._check_scratch()
            _directory(base.parent)
            item = index["identity"]
            require(_tree(files) == index["program_tree_sha256"], "unexpected candidate tree")
            records = {f"{subdir}/{name}": row for name, row in files.items()} if subdir else files
            with _prepare(base, subdir or item["executable"].split("/")[0]) as work:
                _windows_tree(work, records)
                _materialize(source, index, work / subdir, files)
                _inventory(work, records)
            directories = {}
            stamps = _inventory(base, records, directories=directories)
            launcher = None
            if base in entries:
                entry, data = entries[base]
                parent_id = _directory_id(_directory(entry.parent))
                _write(entry, data)
                launcher = _DesktopEntry(entry, parent_id, _stamp(entry.lstat()), data)
                launcher.probe()
            self.copies.append(_Copy(item["channel"], index["build"], base, base / subdir, records, stamps,
                                     directories, launcher))

    def probe(self):
        self._check_scratch()
        for copy in self.copies:
            copy.probe()

    def _retire(self, retiring):
        sources = {base: (source, index) for source, index, base, _, _ in self.sources}
        if retiring:
            # After retirement, the original package is the only fallback.
            # Check all pinned inputs before the first deletion, including retries.
            for source, expected in sources.values():
                pin = expected["files"]["next-build.json"]["sha256"]
                require(verify(source, pin) == expected, "changed recovery source")
        self.probe()
        for copy in retiring:
            copy.remove(*sources[copy.base])
            self.copies.remove(copy)

    def retire_previous(self):
        # A prior attempt may have retired other channels successfully.
        newest = {index["identity"]["channel"]: base for _, index, base, _, _ in self.sources}
        require({copy.channel: copy.base for copy in self.copies} == newest, "incomplete rehearsal")
        self._retire([copy for copy in self.copies if newest[copy.channel] != copy.base])
        self.probe()

    def clear(self):
        self._retire(list(self.copies))


def _order(release):
    return int(release["version"].split(".")[-1]), release["build"]


def rehearse(candidates, scratch, *, portable=False):
    """Offline copy/probe/retire cycle. No existing destination can be selected."""
    trial = _Rehearsal(candidates, scratch, portable=portable)
    trial.populate()
    files = sum(len(copy.stamps) + (copy.entry is not None) for copy in trial.copies)
    trial.retire_previous()
    remaining = len(trial.copies)
    trial.clear()
    platform, arch, form = trial.target
    result = dict(stage="offline-rehearsal", release_eligible=False, platform=platform, arch=arch,
                  install_type=form, portable=portable, channels=trial.channels,
                  verified_copies=len(candidates), after_retirement=remaining, removed_files=files)
    _write(trial.scratch / "rehearsal.json", encode(result))
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    show = actions.add_parser("identity", help="print one isolated candidate identity")
    show.add_argument("--target", required=True, choices=FORMS)
    show.add_argument("--install-type", required=True)
    show.add_argument("--channel", required=True, choices=CHANNELS)
    show.add_argument("--open-with", action="append", choices=sorted(OPEN_WITH), default=[],
                      help="offer this media type without taking over defaults, repeat for additional types")
    create = actions.add_parser("stage", help="assemble a fresh offline output")
    create.add_argument("--payload", required=True, type=Path)
    create.add_argument("--build-json", required=True, type=Path)
    check = actions.add_parser("verify", help="recheck the pinned input and exact staged tree")
    rehearsal = actions.add_parser("layout", help="create empty isolated switch locations under a fresh scratch root")
    rehearsal.add_argument("--scratch", required=True, type=Path)
    rehearsal.add_argument("--portable", action="store_true")
    trial = actions.add_parser("rehearse", help="copy, probe and retire candidates in a fresh test directory")
    trial.add_argument("--candidate", action="append", required=True, nargs=2, metavar=("OUTPUT", "SHA256"),
                       help="repeat for each staged tree, older build first within a channel")
    trial.add_argument("--scratch", required=True, type=Path)
    trial.add_argument("--portable", action="store_true")
    for command in (create, check, rehearsal):
        command.add_argument("--output", required=True, type=Path)
        command.add_argument("--sha256", required=True, help="independent SHA-256 of the build JSON")
    args = parser.parse_args(argv)
    try:
        if args.action == "identity":
            result = identity(args.target, args.install_type, args.channel, open_with=args.open_with)
        elif args.action == "layout":
            result = layout(args.output, args.sha256, args.scratch, portable=args.portable)
        elif args.action == "rehearse":
            result = rehearse(args.candidate, args.scratch, portable=args.portable)
        else:
            if args.action == "stage":
                index = stage(args.payload, args.build_json, args.sha256, args.output)
            else:
                index = verify(args.output, args.sha256)
            result = {k: v for k, v in index.items() if k != "files"}
            result["assembly_sha256"] = hashlib.sha256(encode(index)).hexdigest()
    except (ValueError, OSError, RecursionError, zipfile.BadZipFile) as exc:
        message = str(exc) if type(exc) is ValueError else "invalid or inaccessible input or output"
        if getattr(exc, "winerror", None) == 206:
            message = WINDOWS_LENGTH_ERROR
        parser.error(message)
    print(encode(result).decode(), end="")


if __name__ == "__main__":
    main()
