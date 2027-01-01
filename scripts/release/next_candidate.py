#!/usr/bin/env python3
"""Build and verify an isolated 7-artifact Iris Next candidate manifest offline.

This pipeline never touches legacy `latest.json` or `latest.json.sig`, keeps the
legacy upgrade prompt disabled, mints no signing keys or tags, and always emits
`release_authorized: false`. The local comparison checks inputs and container
structure, not platform signatures, actual deployment, or live GitHub state.
Keep the returned manifest digest independently for subsequent verification.
"""

from __future__ import annotations

import argparse
from datetime import date
import hashlib
import json
from pathlib import Path
import plistlib
import re
import runpy
import stat
import struct
import sys
import tarfile
from tempfile import TemporaryDirectory
import tomllib
import zipfile
import zlib

sys.dont_write_bytecode = True

RELEASE_DIR = Path(__file__).resolve().parent
SCRIPTS_DIR = RELEASE_DIR.parent
sys.path[:0] = [str(RELEASE_DIR), str(SCRIPTS_DIR)]

import iris_tasks
import next_install as install
import rebuild
import redelivery
from run_evidence import DIGEST, parse_evidence_json

GATE = runpy.run_path(str(RELEASE_DIR / "check-release-gate.py"))

SCHEMA = 3
CHANNEL = "next-candidate"
MANIFEST_FILENAME = "next-candidate.json"
SUMS_FILENAME = "SHA256SUMS"
FORBIDDEN_LEGACY_NAMES = frozenset({"latest.json", "latest.json.sig"})
REQUIRED_DESKTOP_ROLES = frozenset(iris_tasks.RELEASE_FILES)
REQUIRED_SOURCE_ROLES = frozenset({"iris-source", "rust-source", "media-source"})
VERSION_RE = re.compile(r"0\.0\.(0|[1-9][0-9]{0,4})")
APPROVAL_ID_RE = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}")


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def _sha256_file(path: Path) -> tuple[int, str]:
    size = path.lstat().st_size
    _require(0 < size <= install.MAX_PACKAGE, f"invalid file size for {path.name}")
    with install._open(path, install.MAX_PACKAGE) as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return size, digest


def _check_safe_filename(name: str) -> None:
    _require(isinstance(name, str) and "/" not in name and "\\" not in name, f"unsafe filename: {name!r}")
    _require(name.casefold() not in FORBIDDEN_LEGACY_NAMES, f"refusing legacy filename collision: {name}")
    _require(name.casefold() not in {SUMS_FILENAME.casefold(), MANIFEST_FILENAME.casefold()},
             "metadata name collides with a candidate input")
    install._check_name(name)
    _require(redelivery._segment(name), f"invalid filename segment: {name}")


def _validate_identity(version: str, build: int, commit: str, repository: str, tag: str) -> str:
    _require(isinstance(version, str) and VERSION_RE.fullmatch(version) is not None
             and int(version[4:]) <= 65535, f"version must stay within 0.0.x cap: {version!r}")
    _require(type(build) is int and 1 <= build <= 65535, f"invalid build number: {build!r}")
    _, frozen = redelivery.legacy_snapshot.inputs()
    _require(isinstance(commit, str) and re.fullmatch("[0-9a-f]{40}", commit)
             and commit not in {"0" * 40, frozen["player"]["commit"]},
             f"invalid commit SHA: {commit!r}")
    return redelivery.stable_origin(repository, tag, version)


def _verify_next_checks(runs_snapshot: dict, jobs_snapshot: dict, run_id: int, commit: str) -> dict:
    attempt = GATE["next_attempt"](runs_snapshot, run_id, commit)
    passed, reason = GATE["next_jobs_verdict"](jobs_snapshot, attempt, run_id=run_id, sha=commit)
    _require(passed, "Next qualification gate failed: " + reason)
    return {
        "job_ids": {row["name"]: row["id"] for row in jobs_snapshot["jobs"]},
        "run_id": run_id,
        "run_attempt": attempt,
        "head_sha": commit,
        "snapshot_consistent": True,
    }


def _scan_directory(directory: Path) -> dict:
    entries = {}
    for child in install._directory(directory).iterdir():
        _require(len(entries) < install.MAX_FILES, "too many candidate files")
        _require(child.name.casefold() not in FORBIDDEN_LEGACY_NAMES, "legacy manifest in candidate directory")
        entries[child.name] = install._stamp(child.lstat())
    install._unique(entries)
    return entries


def _desktop_zip(source, target, version, build, commit):
    """Validate the embedded installation identity and the exact program tree without launching it."""
    form = "windows-zip" if target == "windows-x86_64" else "macos-app"
    base = install.identity(target, form, "stable")
    prefix = base["root"] + "/"
    binding = base["compliance"] + "/next-install.json"
    with zipfile.ZipFile(source) as archive:
        members = archive.infolist()
        _require(0 < len(members) <= install.MAX_FILES
                 and sum(m.file_size for m in members) <= install.MAX_PACKAGE,
                 "empty or oversized desktop ZIP")
        files = {}
        install._unique([m.filename for m in members])
        for entry in members:
            mode = entry.external_attr >> 16
            _require(entry.orig_filename == entry.filename and entry.filename.startswith(prefix)
                     and mode in (0o100755, 0o100644) and not entry.flag_bits & 1,
                     "wrong root or invalid ZIP member permissions")
            path = entry.filename[len(prefix):]
            install._check_name(path)
            with archive.open(entry) as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            files[path] = dict(size=entry.file_size, sha256=digest, executable=bool(mode & 0o111))
        _require(binding in files and files[binding]["size"] <= install.MAX_INPUT, "missing Next installation policy")
        policy = redelivery._json(archive.read(prefix + binding))
        _require(isinstance(policy.get("identity"), dict) and iris_tasks.digest(policy.get("input_sha256"))
                 and policy["input_sha256"] != "0" * 64, "invalid Next installation binding")
        identity = install.identity(target, form, "stable", open_with=policy["identity"].get("open_with", ()))
        metadata = dict(schema=1, identity=identity, version=version, build=build, commit=commit)
        generated, _ = install.generated(metadata, policy["input_sha256"], install._small)
        for path, data in generated.items():
            _require(files.get(path) == install.record(*data), "ZIP target, version, commit or channel differs")
        original = {name: row for name, row in files.items() if name not in generated}
        build_bytes = install.encode(dict(metadata, files=original))
        _require(hashlib.sha256(build_bytes).hexdigest() == policy["input_sha256"],
                 "ZIP differs from its canonical next-build input")
        player = identity["executable"]
        _require(player in files and files[player]["executable"], "missing or non-executable Next player")
        # Use the installer's native CPU, worker and import checks on a private
        # copy. No archive path is extracted before normalization and validation.
        with TemporaryDirectory() as temp:
            payload = Path(temp).resolve()
            for path, row in files.items():
                if row["executable"] or path.lower().endswith(".dll"):
                    output = payload / path
                    output.parent.mkdir(parents=True, exist_ok=True)
                    with output.open("xb") as sink, archive.open(prefix + path) as member:
                        install._stream(member, row, sink)
            install._check_player(payload, identity, files)
    return dict(input_sha256=policy["input_sha256"], tree_sha256=install._tree(files)), files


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


def _desktop_format(path, role, version, build, commit):
    """Inspect portable container structure only. Native trust and mounting are separate operations."""
    with install._open(path, install.MAX_PACKAGE) as source:
        target = role.rsplit("-", 1)[0].replace("x64", "x86_64")
        if role.endswith("-zip"):
            return _desktop_zip(source, target, version, build, commit)
        if role.endswith("-dmg"):
            size = source.seek(0, 2)
            _require(size > 512, "truncated DMG")
            source.seek(-512, 2)
            footer = source.read(512)
            offset, length = struct.unpack_from(">QQ", footer, 216)
            _require(struct.unpack_from(">4sII", footer) == (b"koly", 4, 512)
                     and 0 < offset <= size - 512 and 0 < length <= min(install.MAX_INPUT, size - 512 - offset),
                     "invalid DMG trailer")
            source.seek(offset)
            blocks = plistlib.loads(source.read(length))["resource-fork"]["blkx"]
            _require(isinstance(blocks, list) and blocks
                     and all(isinstance(block, dict) and isinstance(block.get("Data"), bytes)
                             and block["Data"].startswith(b"mish") for block in blocks), "invalid DMG block map")
        elif role == "windows-x64-installer":
            # ISCC can use a 32-bit loader for an x64 installation. Its PE
            # does not establish the architecture of the installed program.
            data = source.read(65536)
            _require(len(data) >= 64 and data.startswith(b"MZ"), "missing Setup header")
            offset, = struct.unpack_from("<I", data, 60)
            _require(64 <= offset <= len(data) - 26, "invalid Setup PE offset")
            magic, machine, sections, optional, flags, kind = struct.unpack_from("<4sHH12xHHH", data, offset)
            _require(magic == b"PE\0\0" and (machine, kind) in ((0x14c, 0x10b), (0x8664, 0x20b))
                     and 0 < sections <= 96 and optional >= 96 and flags & 2 and not flags & 0x2000
                     and offset + 24 + optional + 40 * sections <= len(data), "invalid Setup PE")
        else:
            data = source.read(65536)
            install._native(data, install.identity(target, "linux-appimage", "stable"))
            _require(data[8:11] == b"AI\x02", "missing type 2 AppImage header")
            _appimage(source)
    return None


def _source_inputs(directory, sources, version):
    """Check source roles and their shared locks. Full checkout and rebuild remain separate gates."""
    required = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "LICENSE-MIT",
                "scripts/release/build-media.py", "scripts/release/sources.lock.json"}
    inputs = {}
    with install._open(directory / sources["iris-source"]["name"], install.MAX_PACKAGE) as source:
        for name, stream in rebuild.archive_files(source):
            if name in required:
                inputs[name] = stream.read(install.MAX_INPUT + 1)
                _require(0 < len(inputs[name]) <= install.MAX_INPUT, "invalid corresponding source input")
    _require(inputs.keys() == required and tomllib.loads(inputs["Cargo.toml"].decode())["workspace"]["package"]["version"]
             == version, "incomplete or wrong-version Iris sources")
    with install._open(directory / sources["rust-source"]["name"], install.MAX_PACKAGE) as source:
        rebuild.verify_vendor_archive(source, inputs["Cargo.lock"])
    matched = set()
    with install._open(directory / sources["media-source"]["name"], install.MAX_PACKAGE) as source:
        with tarfile.open(fileobj=source, mode="r|gz") as archive:
            for member in archive:
                if member.name not in ("iris-build-recipes/build-media.py", "build-evidence/sources.lock.json"):
                    continue
                _require(member.isfile() and member.name not in matched and member.size <= install.MAX_INPUT,
                         "invalid media source input")
                expected = inputs["scripts/release/" + member.name.split("/")[1]]
                with archive.extractfile(member) as data:
                    _require(data.read() == expected, "media build recipe or source lock mismatch")
                matched.add(member.name)
    _require(len(matched) == 2, "missing media recipe or source lock")


def _delta_payloads(archive, doc, files):
    """Check the files and stream sizes available locally. Applying a patch still requires its old tree."""
    members = {"delta-manifest.json"}
    paths = [entry["path"] for entry in doc["entries"]]
    for name in paths + doc["deleted"]:
        install._check_name(name)
    install._unique(paths + doc["deleted"])
    _require(set(paths) == files.keys(), "delta is missing a target file")
    for row in doc["entries"]:
        target = files[row["path"]]
        mode = 0o755 if target["executable"] else 0o644
        _require(install.encode(row.get("mode", mode)) == install.encode(mode), "wrong delta permissions")
        expected = {"path", "op"} | ({"mode"} if "mode" in row else set())
        op = row["op"]
        if op in ("copy", "replace"):
            expected |= {"size", "sha256"}
            _require(type(row["size"]) is int and row["size"] == target["size"]
                     and row["sha256"] == target["sha256"], "delta file differs from ZIP")
            if op == "replace":
                expected.add("blob_id")
                _require(re.fullmatch(r"0|[1-9][0-9]*", row["blob_id"]), "invalid delta blob ID")
                name = "blobs/" + row["blob_id"]
                with archive.open(name) as data:
                    install._stream(data, target)
                members.add(name)
        elif op == "patch":
            expected |= {"patch_id", "base_sha256", "target_size", "target_sha256"}
            _require(type(row["target_size"]) is int and row["target_size"] == target["size"]
                     and row["target_sha256"] == target["sha256"] and iris_tasks.digest(row["base_sha256"])
                     and re.fullmatch(r"0|[1-9][0-9]*", row["patch_id"]), "invalid delta patch")
            prefix = "patches/" + row["patch_id"] + "."
            members.update(prefix + suffix for suffix in ("ctrl", "diff", "extra"))
            extra, diff = 0, 0
            with archive.open(prefix + "ctrl") as controls:
                while chunk := controls.read(1 << 20):
                    _require(len(chunk) % 16 == 0, "truncated delta controls")
                    for raw, add, _ in struct.iter_unpack("<IIq", chunk):
                        extra += raw
                        diff += add
            _require(extra == archive.getinfo(prefix + "extra").file_size
                     and diff == archive.getinfo(prefix + "diff").file_size
                     and extra + diff == target["size"], "wrong delta patch sizes")
        else:
            raise ValueError("unexpected delta operation")
        _require(row.keys() == expected, "unexpected delta fields")
    _require(members == set(archive.namelist()), "unexpected delta payload")


def _delta_target(path, row, version, trees, inputs):
    role = row["platform"].replace("x86_64", "x64") + "-zip"
    _require(row["target_tree_sha256"] == trees[role]["tree_sha256"], "delta targets another program tree")
    with install._open(path, install.MAX_PACKAGE) as source, zipfile.ZipFile(source) as archive:
        name = "delta-manifest.json"
        members = archive.infolist()
        _require(len(members) <= install.MAX_FILES and archive.namelist().count(name) == 1
                 and all(m.orig_filename == m.filename and not m.flag_bits & 1
                         and stat.S_IFMT(m.external_attr >> 16) in (0, stat.S_IFREG) for m in members)
                 and archive.getinfo(name).file_size <= install.MAX_INPUT
                 and sum(m.file_size for m in members) <= install.MAX_PACKAGE, "invalid delta ZIP")
        install._unique(archive.namelist())
        doc = redelivery._json(archive.read(name))
        form = "windows-zip" if role.startswith("windows") else "macos-app"
        target = install.identity(row["platform"], form, "stable")
        _require(doc.keys() == {"schema", "platform", "from_version", "to_version", "root_dir", "entries", "deleted"}
                 and type(doc.get("schema")) is int and doc["schema"] == 1
                 and doc.get("from_version") == row["from_version"] and doc.get("to_version") == version
                 and doc.get("root_dir") == target["root"] and doc.get("platform") == row["platform"]
                 and isinstance(doc.get("entries"), list) and isinstance(doc.get("deleted"), list),
                 "delta identity mismatch")
        _delta_payloads(archive, doc, inputs[role])
        canonical = runpy.run_path(str(RELEASE_DIR / "build-delta.py"))["canonical_tree_sha256"]
        _require(canonical(doc["entries"]) == row["target_tree_sha256"], "wrong delta target digest")
        _require(archive.testzip() is None, "invalid delta ZIP contents")


def _manifest_bytes(doc):
    return (json.dumps(doc, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()


def _assemble(directory, entries, *, version, build, commit, repository, tag, runs_snapshot, jobs_snapshot,
              run_id, coverage_sha256, source_files, deltas):
    prefix = _validate_identity(version, build, commit, repository, tag)
    _require(iris_tasks.digest(coverage_sha256) and coverage_sha256 != "0" * 64, "invalid coverage_sha256")
    checks = _verify_next_checks(runs_snapshot, jobs_snapshot, run_id, commit)
    desktop = redelivery._packages(version, build)
    _require(desktop.keys() == REQUIRED_DESKTOP_ROLES, "desktop package matrix mismatch")
    _require(isinstance(source_files, dict) and source_files.keys() == REQUIRED_SOURCE_ROLES,
             "expected exact corresponding source roles")
    _require(isinstance(deltas, list), "deltas must be a list")
    summed = {}

    def fingerprint(role, name):
        _check_safe_filename(name)
        _require(name in entries and name not in summed, f"missing or duplicate candidate file for {role}")
        size, digest = _sha256_file(directory / name)
        _require(digest not in summed.values(), "duplicate content across candidate roles")
        if role in REQUIRED_DESKTOP_ROLES and not role.endswith("-dmg"):
            _require(size <= 256 << 20, "oversized update archive")
        url = prefix + name
        _require(redelivery._public(url), "invalid candidate download URL")
        summed[name] = digest
        return dict(name=name, size=size, sha256=digest, url=url)

    artifacts = {role: fingerprint(role, desktop[role]) for role in sorted(desktop)}
    sources = {role: fingerprint(role, source_files[role]) for role in sorted(source_files)}
    proposed, seen = [], set()
    for delta in deltas:
        _require(isinstance(delta, dict) and "name" in delta, "invalid delta record")
        actual = fingerprint("delta", delta["name"])
        _require(all(install.encode(delta[key]) == install.encode(value) for key, value in actual.items() if key in delta),
                 "delta fingerprint mismatch")
        row = delta | actual
        redelivery.check_delta(row, version, artifacts, seen)
        proposed.append(row)
    _require(summed.keys() == entries.keys(), "unexpected unapproved files in candidate directory")

    trees, inputs = {}, {}
    try:
        for role, name in desktop.items():
            if record := _desktop_format(directory / name, role, version, build, commit):
                trees[role], inputs[role] = record
        _source_inputs(directory, sources, version)
        for row in proposed:
            _delta_target(directory / row["name"], row, version, trees, inputs)
    except (KeyError, TypeError, AttributeError, EOFError, RuntimeError, tarfile.TarError, zipfile.BadZipFile,
            plistlib.InvalidFileException, zlib.error) as error:
        raise ValueError("invalid candidate package or corresponding sources") from error
    sums = "".join(f"{summed[name]}  {name}\n" for name in sorted(summed)).encode()
    document = dict(schema=SCHEMA, channel=CHANNEL, version=version, build=build, commit=commit,
                    repository=repository, tag=tag, legacy_latest_untouched=True, legacy_upgrade_prompt="disabled",
                    release_authorized=False, publish_approval_separate=True, checks=checks,
                    coverage_sha256=coverage_sha256, artifacts=artifacts, sources=sources, deltas=proposed,
                    zip_inputs=trees, sha256sums_file=SUMS_FILENAME, sha256sums_sha256=hashlib.sha256(sums).hexdigest())
    return document, sums


def build_candidate(directory: Path, *, version: str, build: int, commit: str, repository: str, tag: str,
                    runs_snapshot: dict, jobs_snapshot: dict, run_id: int, coverage_sha256: str,
                    source_files: dict[str, str], deltas: list[dict] | None = None) -> dict:
    """Freeze an exact set of local inputs, never replacing a prior rehearsal or an existing file."""
    directory = install._directory(directory)
    entries = _scan_directory(directory)
    _require(not {MANIFEST_FILENAME, SUMS_FILENAME} & entries.keys(), "candidate metadata already exists")
    document, sums = _assemble(directory, entries, version=version, build=build, commit=commit,
                               repository=repository, tag=tag, runs_snapshot=runs_snapshot, jobs_snapshot=jobs_snapshot,
                               run_id=run_id, coverage_sha256=coverage_sha256, source_files=source_files,
                               deltas=[] if deltas is None else deltas)
    _require(_scan_directory(directory) == entries, "candidate changed before handoff")
    with TemporaryDirectory(dir=directory.parent) as temp:
        scratch = Path(temp)
        for name, data in ((SUMS_FILENAME, sums), (MANIFEST_FILENAME, _manifest_bytes(document))):
            install._write(scratch / name, data)
            _require(_scan_directory(directory) == entries, "candidate changed during handoff")
            install._publish(scratch / name, directory / name)
            entries[name] = install._stamp((directory / name).lstat())
            _require(install._small(directory / name) == data, "metadata changed during handoff")
    _require(_scan_directory(directory) == entries, "candidate changed after handoff")
    return document


def verify_candidate(directory: Path, manifest_path: Path, *, runs_snapshot: dict, jobs_snapshot: dict,
                     expected_commit: str | None = None, expected_coverage_sha256: str | None = None,
                     expected_manifest_sha256: str | None = None) -> dict:
    """Recompute the entire manifest and all fingerprints from the original inputs."""
    directory = install._directory(directory)
    entries = _scan_directory(directory)
    _require(manifest_path.absolute() == directory / MANIFEST_FILENAME
             and {MANIFEST_FILENAME, SUMS_FILENAME} <= entries.keys(), "expected the candidate's own metadata")
    raw = install._small(manifest_path)
    if expected_manifest_sha256 is not None:
        _require(hashlib.sha256(raw).hexdigest() == expected_manifest_sha256, "independent manifest digest mismatch")
    doc = redelivery._json(raw)
    if expected_commit is not None:
        _require(doc.get("commit") == expected_commit, "candidate commit mismatch")
    if expected_coverage_sha256 is not None:
        _require(doc.get("coverage_sha256") == expected_coverage_sha256, "candidate coverage_sha256 mismatch")
    try:
        sources = {k: v["name"] for k, v in doc["sources"].items()}
        files = {k: v for k, v in entries.items() if k not in {SUMS_FILENAME, MANIFEST_FILENAME}}
        expected, sums = _assemble(directory, files, version=doc["version"], build=doc["build"],
                                   commit=doc["commit"], repository=doc["repository"], tag=doc["tag"],
                                   runs_snapshot=runs_snapshot, jobs_snapshot=jobs_snapshot,
                                   run_id=doc["checks"]["run_id"], coverage_sha256=doc["coverage_sha256"],
                                   source_files=sources, deltas=doc["deltas"])
    except (KeyError, AttributeError, TypeError) as error:
        raise ValueError("invalid candidate metadata") from error
    _require(install.encode(expected["checks"]) == install.encode(doc["checks"]), "candidate checks mismatch")
    _require(install._small(directory / SUMS_FILENAME) == sums, "file fingerprint mismatch in SHA256SUMS")
    _require(raw == _manifest_bytes(expected), "candidate identity, files or policy mismatch")
    _require(_scan_directory(directory) == entries, "candidate changed during verification")
    return expected


def verify_approval_separation(
    manifest_doc: dict,
    manifest_digest: str,
    candidate_approval: dict,
    publish_approval: dict | None,
) -> dict:
    """Enforce M5-1g: candidate qualification never grants publication authority."""
    _require(isinstance(manifest_doc, dict) and manifest_doc.get("release_authorized") is False
             and manifest_doc.get("schema") == SCHEMA and manifest_doc.get("channel") == CHANNEL
             and manifest_doc.get("publish_approval_separate") is True,
             "candidate manifest must never pre-authorize release")
    _require(isinstance(manifest_digest, str) and DIGEST.fullmatch(manifest_digest) is not None
             and manifest_digest == hashlib.sha256(_manifest_bytes(manifest_doc)).hexdigest(),
             "invalid manifest digest")

    def check_record(record: dict, expected_stage: str) -> None:
        _require(isinstance(record, dict)
                 and set(record.keys()) == {
                     "stage", "approval_id", "commit", "candidate_sha256",
                     "performed_by", "reviewed_by", "reviewed_on",
                 }, f"malformed {expected_stage} approval record")
        _require(record["stage"] == expected_stage, f"wrong approval stage: expected {expected_stage}")
        _require(record["commit"] == manifest_doc["commit"], f"{expected_stage} commit mismatch")
        _require(record["candidate_sha256"] == manifest_digest, f"{expected_stage} candidate digest mismatch")
        for field in ("approval_id", "performed_by", "reviewed_by"):
            value = record[field]
            _require(isinstance(value, str) and APPROVAL_ID_RE.fullmatch(value) is not None,
                     f"invalid {field} in {expected_stage} approval")
        _require(record["performed_by"].casefold() != record["reviewed_by"].casefold(),
                 f"self-approval forbidden in {expected_stage}")
        reviewed_on = record["reviewed_on"]
        _require(isinstance(reviewed_on, str) and date.fromisoformat(reviewed_on).isoformat() == reviewed_on,
                 f"invalid review date in {expected_stage} approval")

    check_record(candidate_approval, "candidate-qualification")
    if publish_approval is None:
        return {
            "candidate_approved": True,
            "publish_approved": False,
            "release_authorized": False,
        }
    check_record(publish_approval, "release-publication")
    _require(publish_approval["approval_id"].casefold() != candidate_approval["approval_id"].casefold(),
             "publish approval must not reuse candidate qualification approval ID")
    _require(publish_approval["reviewed_on"] >= candidate_approval["reviewed_on"],
             "publication predates candidate qualification")
    return {
        "candidate_approved": True,
        "publish_approved": True,
        "release_authorized": False,  # Pipeline rehearsal never mints keys or triggers live publish.
    }


def to_redelivery_inventory(manifest_doc: dict) -> dict:
    """Project a verified 7-artifact Next candidate into the offline site preview inventory format."""
    _require(manifest_doc.get("schema") == SCHEMA and manifest_doc.get("release_authorized") is False,
             "expected verified Next candidate manifest")
    files = {}
    for role, row in manifest_doc["artifacts"].items():
        files[row["name"]] = {
            "role": role,
            "size": row["size"],
            "sha256": row["sha256"],
            "url": row["url"],
        }
    for role, row in manifest_doc["sources"].items():
        files[row["name"]] = {
            "role": role,
            "size": row["size"],
            "sha256": row["sha256"],
            "url": row["url"],
        }
    for row in manifest_doc["deltas"]:
        files[row["name"]] = {
            "role": "delta",
            "size": row["size"],
            "sha256": row["sha256"],
            "url": row["url"],
        }
    return {
        "redelivery": {
            "schema": 1,
            "revision": manifest_doc["commit"],
            "version": manifest_doc["version"],
            "build": manifest_doc["build"],
            "channel": "stable",
            "legacy_notice": False,
            "repository": manifest_doc["repository"],
            "tag": manifest_doc["tag"],
            "enabled": [],
            "files": files,
        }
    }


def export_desktop_packages(directory: Path, manifest_doc: dict, destination: Path) -> Path:
    """Copy the exact 7 verified desktop artifacts into a fresh directory for site preview."""
    directory = install._directory(directory)
    destination = install._fresh(destination, directory)
    entries = _scan_directory(directory)
    _require(install._small(directory / MANIFEST_FILENAME) == _manifest_bytes(manifest_doc)
             and manifest_doc.get("schema") == SCHEMA and manifest_doc.get("release_authorized") is False
             and manifest_doc.get("channel") == CHANNEL, "expected the verified candidate's manifest")
    packages = redelivery._packages(manifest_doc["version"], manifest_doc["build"])
    _require(manifest_doc["artifacts"].keys() == packages.keys(), "unexpected desktop roles")
    with install._prepare(destination, marker=packages["linux-x64-appimage"]) as scratch:
        for role, name in packages.items():
            row = manifest_doc["artifacts"][role]
            _require(name in entries and row["name"] == name, "wrong desktop artifact")
            with (scratch / name).open("xb") as sink:
                install._transfer(directory / name, row, sink)
            install._transfer(scratch / name, row)
        _require(_scan_directory(directory) == entries, "candidate changed during export")
    return destination


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    sub = parser.add_subparsers(dest="command", required=True)

    build_p = sub.add_parser("build", allow_abbrev=False, help="Build SHA256SUMS and next-candidate.json offline")
    build_p.add_argument("--dir", type=Path, required=True)
    build_p.add_argument("--version", required=True)
    build_p.add_argument("--build", type=int, required=True)
    build_p.add_argument("--commit", required=True)
    build_p.add_argument("--repository", required=True)
    build_p.add_argument("--tag", required=True)
    build_p.add_argument("--runs", type=Path, required=True)
    build_p.add_argument("--jobs", type=Path, required=True)
    build_p.add_argument("--run-id", type=int, required=True)
    build_p.add_argument("--coverage-sha256", required=True)
    build_p.add_argument("--iris-source", required=True)
    build_p.add_argument("--rust-source", required=True)
    build_p.add_argument("--media-source", required=True)
    build_p.add_argument("--deltas", type=Path, help="JSON list of corresponding delta records")

    verify_p = sub.add_parser("verify", allow_abbrev=False, help="Verify an isolated next-candidate.json offline")
    verify_p.add_argument("--dir", type=Path, required=True)
    verify_p.add_argument("--manifest", type=Path, required=True)
    verify_p.add_argument("--runs", type=Path, required=True)
    verify_p.add_argument("--jobs", type=Path, required=True)
    verify_p.add_argument("--commit", required=True)
    verify_p.add_argument("--coverage-sha256", required=True)
    verify_p.add_argument("--manifest-sha256", required=True)
    verify_p.add_argument("--qualification", type=Path, help="Independently reviewed candidate record")
    verify_p.add_argument("--publication", type=Path, help="Separate publication record to compare")

    args = parser.parse_args(argv)
    try:
        runs_snapshot = redelivery._json(install._small(args.runs))
        jobs_snapshot = redelivery._json(install._small(args.jobs))
        result = {"manual_review_required": True, "platform_signatures_verified": False,
                  "history_audited": False, "release_authorized": False}
        if args.command == "build":
            deltas = parse_evidence_json(install._small(args.deltas)) if args.deltas else []
            _require(isinstance(deltas, list), "expected delta list")
            doc = build_candidate(
                args.dir,
                version=args.version,
                build=args.build,
                commit=args.commit,
                repository=args.repository,
                tag=args.tag,
                runs_snapshot=runs_snapshot,
                jobs_snapshot=jobs_snapshot,
                run_id=args.run_id,
                coverage_sha256=args.coverage_sha256,
                deltas=deltas,
                source_files={
                    "iris-source": args.iris_source,
                    "rust-source": args.rust_source,
                    "media-source": args.media_source,
                },
            )
            result["built"] = True
        else:
            doc = verify_candidate(
                args.dir,
                args.manifest,
                runs_snapshot=runs_snapshot,
                jobs_snapshot=jobs_snapshot,
                expected_commit=args.commit,
                expected_coverage_sha256=args.coverage_sha256,
                expected_manifest_sha256=args.manifest_sha256,
            )
            result["verified"] = True
            _require(not args.publication or args.qualification, "missing candidate qualification record")
            if args.qualification:
                verify_approval_separation(
                    doc, args.manifest_sha256, redelivery._json(install._small(args.qualification)),
                    redelivery._json(install._small(args.publication)) if args.publication else None)
                result["separate_records_compared"] = bool(args.publication)
        result["manifest_sha256"] = hashlib.sha256(_manifest_bytes(doc)).hexdigest()
        print(json.dumps(result, sort_keys=True))
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, OverflowError):
        print("error: isolated candidate check failed, review the pinned inputs and file set", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
