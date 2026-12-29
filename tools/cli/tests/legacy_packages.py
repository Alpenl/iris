"""Run the M3-2d static regression outside the application and without Cargo.

From a checkout containing the M0 Git objects, use Python 3.11+.

  python3 -B tools/cli/tests/legacy_packages.py --artifacts out/legacy-0.0.67
  python3 -B tools/cli/tests/legacy_packages.py --help

--artifacts consumes the existing M0 <id>/{SHA256SUMS,<id>-<tag>.irisplugin}
layout without requiring a player installer. The two original bundled archives,
all 21 example declarations and their assets come from the frozen Git object.
Ten declarative examples are assembled in private temporary directories. The
other eleven need externally reviewed example.<name>.irisplugin archives and a
SHA256SUMS file in --wasm-examples. Pass its independently reviewed SHA-256
via --wasm-lock-sha256. legacy_build.py writes the same layout with a locked
BUILD.json marking local candidates. Even an independently archived example
does not constitute evidence of a shipped binary.

Optionally pass --validator /absolute/path/to/validate-manifest to apply the
existing SDK validator to the checked bytes. No checkout build, package code,
network request, profile or installation. JSON on stdout. Exit 1 for any
missing or failed input, 2 for usage. Even a complete static run leaves desktop
installation, migration, platform applicability and interaction unverified.
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass, field
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import sys
import tempfile
import tomllib
from types import SimpleNamespace
import zipfile
import zlib

ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))
import legacy_snapshot as legacy
from release import community_plugins as directory
from run_evidence import file_sha256, parse_evidence_json

# Only the existing local readers, policy and deterministic writer are used.
# In particular, never ask the author tool to discover or build a validator.
plugin = SimpleNamespace(**runpy.run_path(str(SCRIPTS / "iris-plugin.py")))
write_example = runpy.run_path(str(SCRIPTS / "build-example-plugins.py"))["write_archive"]
check_official = runpy.run_path(str(SCRIPTS / "build-official-plugins.py"))["validate_official_manifest"]
BUILD = "BUILD.json"
TARGET = "wasm32-unknown-unknown"
BUILDER = "scripts/build-example-plugins.py"
PAIRS = (
    ("playback-desk", "virtual-audio"), ("deep-cinema", "watch-stats"),
    ("minutes", "study"), ("reading-layout", "content-reader"),
)
INVALID = (ValueError, KeyError, TypeError, OSError, AssertionError, AttributeError, RuntimeError,
           zipfile.BadZipFile, subprocess.SubprocessError, OverflowError, EOFError, zlib.error)


@dataclass(frozen=True)
class Options:
    artifacts: Path | None = None
    bundled: Path | None = None
    wasm_examples: Path | None = None
    wasm_lock_sha256: str | None = None
    validator: Path | None = None
    host_version: str | None = None
    # The frozen player's supported APIs stay fixed when the validator grows.
    # inventory() checks the original guide against Git.
    frozen_api_version: str = field(
        init=False, default_factory=lambda: legacy.inputs()[0]["guide"]["crates"]["iris-api"]
    )


def local(path: Path):
    raw = os.fspath(path)
    if "://" in raw or raw.startswith(("//", "\\\\")):
        raise ValueError("non-local input")


def regular(path: Path, *, folder=False):
    """Never follow a supplied cache link or open a special file."""
    local(path)
    info = path.lstat()
    kind = stat.S_ISDIR if folder else stat.S_ISREG
    if not kind(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError("redirected or special input")


def frozen(commit: str, path: str) -> bytes:
    return legacy.git(ROOT, "cat-file", "blob", f"{commit}:{path}")


def inventory():
    # A cache plus an edited working-copy lock must not redefine the release.
    for path in (legacy.PINS, legacy.BASELINE):
        regular(path)
        committed = frozen("HEAD", path.relative_to(ROOT).as_posix())
        if not directory.same_json(parse_evidence_json(committed), parse_evidence_json(path.read_bytes())):
            raise ValueError("unreviewed release inventory")
    baseline, pins = legacy.inputs()
    snapshot = legacy.snapshot(ROOT, None)
    source = snapshot["source"]["commit"]
    registry = parse_evidence_json(frozen(source, "examples/registry.json"))
    regular(directory.BASELINE)
    entries = directory.verified_entries(parse_evidence_json(directory.BASELINE.read_bytes()), registry)
    if source != baseline["source"] or len(snapshot["bundled"]) != 2:
        raise ValueError("incomplete inventory")
    return source, pins, snapshot, entries


def example_parts(source: str, record: dict) -> dict[str, bytes]:
    """Ignore the working tree and never run code read from the frozen tree."""
    manifest_path = record["path"]
    raw = frozen(source, manifest_path)
    if sha256(raw).hexdigest() != record["manifest_sha256"]:
        raise ValueError("example manifest replaced")
    manifest = parse_evidence_json(raw)
    plugin.validate_manifest(manifest)
    parts = {"plugin.json": plugin.canonical_manifest_bytes(manifest)}
    items = legacy.git(ROOT, "ls-tree", "-rz", record["tree"], "--", "assets")
    for line in items.split(b"\0"):
        if not line:
            continue
        obj, name = line.decode().split("\t", 1)
        if not obj.startswith("100644 blob ") or not name.startswith("assets/"):
            raise ValueError("non-regular example asset")
        plugin.validate_archive_path(name)
        parts[name] = frozen(record["tree"], name)
    return parts


def packed(parts: dict[str, bytes]) -> bytes:
    output = io.BytesIO()
    write_example(output, parts)
    return output.getvalue()


def candidate_recipe(source: str, snapshot: dict) -> dict:
    """Recompute the local recipe independently of the candidate directory."""
    identity = snapshot["source"]
    if source != identity["commit"] or source != "a0453e7320117f7a67bff1612b89a83cf6a1cd97":
        raise ValueError("unexpected frozen source")
    crates = {}
    for name in ("iris-api", "iris-plugin-sdk"):
        path = "crates/" + name
        manifest = tomllib.loads(frozen(source, path + "/Cargo.toml").decode())
        crates[name] = dict(version=manifest["package"]["version"],
                            tree=legacy.git(ROOT, "rev-parse", source + ":" + path).decode().strip())
    return dict(origin="local_example_rebuild", source=source, frozen_host=identity["version"],
                toolchain=identity["toolchain"], crates=crates, target=TARGET, profile="release",
                cargo_lock_sha256=identity["sha256"]["Cargo.lock"],
                builder_sha256=sha256(frozen(source, BUILDER)).hexdigest(),
                examples={r["id"]: r["tree"] for r in snapshot["examples"] if r["kind"] == "wasm"},
                shipped_binary=False, runtime_tested=False, acceptance=False)


def locked_examples(options: Options, expected: set[str], source=None, snapshot=None) -> dict[str, str]:
    root = options.wasm_examples
    if root is None:
        return {}
    regular(root, folder=True)
    regular(root / "SHA256SUMS")
    sums = legacy.read_pinned(root, "SHA256SUMS", options.wasm_lock_sha256, 65536)
    locked = {}
    for line in sums.decode("ascii").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})[ \t]+\*?(\S+)", line)
        if not match or (match[2] not in expected and match[2] != BUILD) or match[2] in locked:
            raise ValueError("ambiguous example checksum list")
        locked[match[2]] = match[1]
    if BUILD in locked or os.path.lexists(root / BUILD):
        if (source is None or snapshot is None or set(locked) != expected | {BUILD}
                or {p.name for p in root.iterdir()} != set(locked) | {"SHA256SUMS"}):
            raise ValueError("incomplete local candidate set")
        regular(root / BUILD)
        recipe = parse_evidence_json(legacy.read_pinned(root, BUILD, locked[BUILD], 65536))
        if not directory.same_json(recipe, candidate_recipe(source, snapshot)):
            raise ValueError("unexpected candidate recipe")
    return locked


def external_archive(root: Path | None, name: str, digest: str) -> bytes:
    if root is None:
        raise FileNotFoundError
    regular(root, folder=True)
    regular(root / name)
    return legacy.read_pinned(root, name, digest, plugin.PACKAGE_LIMIT)


def community_archive(root: Path | None, entry: dict, pin: dict) -> bytes:
    if root is None:
        raise FileNotFoundError
    folder = root / entry["id"]
    name = f"{entry['id']}-{pin['tag']}.irisplugin"
    regular(root, folder=True)
    regular(folder, folder=True)
    regular(folder / "SHA256SUMS")
    regular(folder / name)
    legacy.verify_package(root, entry, pin)
    # Consume the pinned bytes again, not the pathname just verified.
    return external_archive(folder, name, pin["sha256"])


def validate_sdk(binary: Path, stage: Path, manifest: dict, official: bool, digest: str):
    """Invoke only the selected standalone SDK validator, never the player."""
    regular(binary)
    if file_sha256(binary) != digest:
        raise ValueError("validator replaced")
    command = [binary, "--dir", stage]
    if official:
        command.append("--allow-official")
    env = {key: str(stage.parent) for key in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]
    with tempfile.TemporaryFile(dir=stage.parent) as output:
        proc = subprocess.run(command, cwd=stage.parent, env=env, stdin=subprocess.DEVNULL,
                              stdout=output, stderr=subprocess.DEVNULL, timeout=20, check=False)
        output.seek(0)
        raw = output.read((1 << 20) + 1)
    if proc.returncode or len(raw) > (1 << 20) or file_sha256(binary) != digest:
        raise ValueError("SDK rejection or validator changed")
    report = parse_evidence_json(raw)
    identity = {k: manifest.get(k) for k in ("id", "version", "entry")}
    identity["permissions"] = manifest.get("permissions", [])
    if (report.get("ok") is not True or report.get("api_version") != plugin.PLUGIN_API_VERSION
            or not directory.same_json(report.get("plugin"), identity)
            or "derived_scope" not in report or report.get("diagnostics")):
        raise ValueError("wrong validator report")


def declarations(manifest: dict) -> dict:
    """Only report public declarations. An ID or permission is never an authorization."""
    commands = manifest.get("commands", [])
    ids = []
    menus = 0
    for command in commands:
        key = command["id"]
        plugin.validate_plugin_id(key, allow_official=True)
        ids.append(key)
        for field, bound in (("title", 256), ("subtitle", 512), ("shortcut_hint", 64)):
            value = command.get(field)
            if field != "title" and value is None:
                continue
            if (not isinstance(value, str) or (field == "title" and not value.strip())
                    or len(value.encode()) > bound or plugin._has_disallowed_single_line_char(value)):
                raise ValueError("invalid command text")
        if type(command.get("context_menu", False)) is not bool:
            raise ValueError("invalid command context")
        menus += command.get("context_menu", False)
    settings, provider = manifest.get("settings_command_id"), manifest.get("source_provider")
    if (len(ids) > 256 or menus > 16 or len(ids) != len(set(ids))
            or settings is not None and settings not in ids
            or provider is not None and provider["add_command_id"] not in ids):
        raise ValueError("invalid command bindings")
    dependencies = [{key: dep.get(key) for key in ("id", "min_version", "contract")}
                    for dep in manifest.get("dependencies", [])]
    return dict(protocol=manifest["protocol"], abi=manifest["abi"], permissions=manifest.get("permissions", []),
                command_ids=ids, settings_command_id=settings,
                add_command_id=None if provider is None else provider["add_command_id"],
                optional_dependencies=dependencies, delivery_contracts=manifest.get("delivery_contracts", []))


def wasm_exports(wasm: bytes):
    """Bounded Core v1 section and SDK export check. No guest code or full Wasm validation."""
    def uint(end):
        nonlocal cursor
        value = 0
        for shift in range(0, 35, 7):
            if cursor >= end:
                break
            byte = wasm[cursor]
            cursor += 1
            value |= (byte & 127) << shift
            if byte < 128 and value <= 0xffffffff:
                return value
        raise ValueError("invalid Wasm length")

    if not wasm.startswith(plugin.WASM_MAGIC):
        raise ValueError("invalid Wasm header")
    cursor = len(plugin.WASM_MAGIC)
    exports, seen = {}, set()
    functions, bodies = 0, 0
    while cursor < len(wasm):
        section = wasm[cursor]
        cursor += 1
        size = uint(len(wasm))
        end = cursor + size
        if end > len(wasm) or section > 13 or (section and section in seen):
            raise ValueError("invalid Wasm section")
        seen.add(section)
        if section == 3:
            functions = uint(end)
            if functions > end - cursor:
                raise ValueError("truncated function table")
        elif section == 10:
            bodies = uint(end)
            if bodies != functions or bodies > (end - cursor) // 3:
                raise ValueError("invalid body count")
            for _ in range(bodies):
                length = uint(end)
                cursor += length
                if length < 2 or cursor > end or wasm[cursor - 1] != 0x0b:
                    raise ValueError("invalid body boundary")
            if cursor != end:
                raise ValueError("trailing body bytes")
        elif section == 7:
            count = uint(end)
            if count > 4096:
                raise ValueError("excessive export count")
            for _ in range(count):
                length = uint(end)
                if cursor + length >= end:
                    raise ValueError("truncated export")
                name = wasm[cursor:cursor + length].decode()
                cursor += length
                if name in exports:
                    raise ValueError("duplicate export")
                kind = wasm[cursor]
                cursor += 1
                exports[name] = (kind, uint(end))
            if cursor != end:
                raise ValueError("trailing export bytes")
        cursor = end
    required = ("iris_abi_version", "iris_alloc", "iris_dealloc", "iris_on_event")
    if (not {1, 3, 5, 7, 10} <= seen or not functions or functions != bodies
            or exports.get("memory") != (2, 0) or any(name not in exports or exports[name][0] for name in required)):
        raise ValueError("missing SDK exports or function bodies")


def inspect(row: dict, data: bytes, expected: dict | None, options: Options, validator_sha: str | None):
    row["reason"] = "archive_digest"
    digest = sha256(data).hexdigest()
    if row.get("expected_sha256", digest) != digest:
        raise ValueError("archive substituted")
    row["sha256"] = digest
    row["reason"] = "archive_contents"
    with tempfile.TemporaryDirectory(prefix="iris-legacy-check-") as tmp:
        archive, stage = Path(tmp) / "package.irisplugin", Path(tmp) / "unpacked"
        archive.write_bytes(data)
        parts = plugin.extract_archive_safely(archive, stage)
        manifest, web = legacy.archive_manifest(data)
        row["reason"] = "manifest_or_entry"
        official = row["group"] == "bundled"
        plugin.validate_manifest(manifest, allow_official=official)
        if official:
            check_official(manifest)
        if (any(manifest[key] != row[key] for key in ("id", "version", "api_version"))
                or bool(manifest.get("entry")) != ("plugin.wasm" in parts)):
            raise ValueError("unexpected identity or entry")
        if not plugin.compatible_api(manifest["api_version"], options.frozen_api_version):
            row["reason"] = "frozen_api_incompatible"
            raise ValueError("unsupported minimum API in the frozen player")
        if expected is not None:
            row["reason"] = "frozen_example_contents"
            if row["kind"] == "wasm":
                expected = expected | {"plugin.wasm": parts["plugin.wasm"]}
            if parts != expected or packed(expected) != data:
                raise ValueError("example drift")
        row["reason"] = "command_declarations"
        row.update(declarations(manifest))
        if "plugin.wasm" in parts:
            row["reason"] = "wasm_exports"
            wasm_exports(parts["plugin.wasm"])
            row["wasm_sha256"] = sha256(parts["plugin.wasm"]).hexdigest()
        row.update(web_indicators=web, archive_checked=True,
                   wasm_check="sdk_export_names_and_kinds" if "plugin.wasm" in parts else "no_entry")
        minimum = row.get("min_iris_version")
        if minimum and options.host_version:
            row["reason"] = "host_too_old"
            if directory.version(minimum) > directory.version(options.host_version):
                raise ValueError("minimum host")
        if options.validator is not None:
            row.update(reason="sdk_validator", sdk="failed")
            if validator_sha is None:
                row["sdk"] = "unavailable"
                raise ValueError("unavailable SDK validator")
            validate_sdk(options.validator, stage, manifest, official, validator_sha)
            row["sdk"] = "checked"


def review(source: str, group: str, record: dict, options: Options, *, pin=None, locks=None,
           validator_sha=None) -> dict:
    row = dict(group=group, id=record["id"], api_version=record["api_version"],
               version=pin["tag"][1:] if pin else record["version"],
               min_iris_version=record.get("min_iris_version"), archive_checked=False,
               sdk="not_run", status="failed", reason="input", installed=False,
               platform_basis="desktop_targets_pending_review")
    expected = None
    try:
        if group == "bundled":
            row.update(origin="frozen_git" if options.bundled is None else "frozen_copy",
                       expected_sha256=record["sha256"], reason="bundled_archive")
            name = record["file"]
            data = (frozen(source, "Resources/Plugins/" + name) if options.bundled is None
                    else external_archive(options.bundled, name, record["sha256"]))
        elif group == "community":
            row.update(origin="frozen_release", expected_sha256=pin["sha256"],
                       reason="release_archive_or_checksums")
            if "Windows 11" in record.get("summary_en", ""):
                row["platform_basis"] = "Windows 11 in frozen registry description, other targets pending"
            data = community_archive(options.artifacts, record, pin)
        else:
            origin = "frozen_example_sources" if record["kind"] == "wasm" else "frozen_declarative_repack"
            row.update(origin=origin, kind=record["kind"],
                       manifest_sha256=record["manifest_sha256"], tree=record["tree"],
                       reason="frozen_declaration_or_assets")
            expected = example_parts(source, record)
            row.update(declarations(parse_evidence_json(expected["plugin.json"])))
            row.update(declaration_checked=True, shipped_binary=False)
            if record["kind"] == "wasm":
                name = record["id"] + ".irisplugin"
                row["reason"] = "wasm_example_lock"
                if locks is None:
                    raise ValueError("invalid example checksums")
                if name not in locks:
                    raise FileNotFoundError
                row.update(expected_sha256=locks[name], reason="wasm_example_archive",
                           origin="local_example_rebuild" if BUILD in locks else "externally_pinned_example")
                data = external_archive(options.wasm_examples, name, locks[name])
            else:
                data = packed(expected)
        inspect(row, data, expected, options, validator_sha)
    except FileNotFoundError:
        row["status"] = "missing"
    except INVALID:
        pass  # Only the current checkpoint is public. Never include cache paths or raw package data.
    else:
        row.update(status="checked", reason=None)
    return row


def combination(left: dict, right: dict) -> dict:
    """Check only declared optional links within this pair. Missing partners never confer permissions."""
    links = []
    for provider, consumer in ((right, left), (left, right)):
        for dep in consumer.get("optional_dependencies", []):
            if dep["id"] != provider["id"]:
                continue
            version = plugin._strict_version(provider["version"])
            minimum = plugin._strict_version(dep["min_version"])
            contract = dep["contract"]
            links.append(dict(consumer=consumer["id"], provider=provider["id"],
                              version_satisfied=bool(version and minimum and version >= minimum),
                              contract_satisfied=contract is None or contract in provider.get("delivery_contracts", [])))
    return dict(ids=[left["id"], right["id"]], inputs_checked=left["status"] == right["status"] == "checked",
                optional_links=links, interaction_tested=False)


def run(options: Options) -> dict:
    source, pins, snapshot, entries = inventory()
    names = {r["id"] + ".irisplugin" for r in snapshot["examples"] if r["kind"] == "wasm"}
    try:
        locks = locked_examples(options, names, source, snapshot)
    except FileNotFoundError:
        locks = {}
    except INVALID:
        locks = None
    validator_sha = None
    if options.validator is not None:
        binary = options.validator
        try:
            regular(binary)
            for root in (options.artifacts, options.bundled, options.wasm_examples):
                if root is not None:
                    local(root)
            if (not binary.is_absolute() or binary.name not in {"validate-manifest", "validate-manifest.exe"}
                    or any(root and binary.resolve().is_relative_to(root.resolve())
                           for root in (options.artifacts, options.bundled, options.wasm_examples))):
                raise ValueError("expected an independent trusted SDK validator")
            validator_sha = file_sha256(binary)
        except INVALID:
            pass  # Keep checking original bytes and report the blocked SDK step separately.
    rows = []
    for group, records in (("bundled", snapshot["bundled"]), ("community", entries),
                           ("example", snapshot["examples"])):
        for record in records:
            pin = pins["community"][record["id"]] if group == "community" else None
            rows.append(review(source, group, record, options, pin=pin, locks=locks,
                               validator_sha=validator_sha))
    # These eleven frozen examples have different handlers. A repeated payload
    # is a substitution even when the surrounding plugin.json and lock agree.
    guests = [row for row in rows if row.get("kind") == "wasm" and "wasm_sha256" in row]
    modules = Counter(row["wasm_sha256"] for row in guests)
    for row in guests:
        if modules[row["wasm_sha256"]] > 1 and row["status"] == "checked":
            row.update(status="failed", reason="duplicate_example_module", archive_checked=False)
    by_id = {r["id"]: r for r in rows}
    pairs = [combination(by_id["example." + left], by_id["example." + right]) for left, right in PAIRS]
    counts = Counter(r["status"] for r in rows)
    complete = (len(by_id) == len(rows) == counts["checked"] == 29
                and all(link["version_satisfied"] and link["contract_satisfied"]
                        for pair in pairs for link in pair["optional_links"]))
    return dict(ok=complete, scope="offline_package_inputs", source=source, registry=pins["registry_commit"],
                frozen_host=snapshot["source"]["version"], registry_sha256=pins["registry_sha256"],
                validator_sha256=validator_sha, host_version=options.host_version,
                frozen_api_version=options.frozen_api_version, sdk_api_version=plugin.PLUGIN_API_VERSION,
                wasm_lock_sha256=options.wasm_lock_sha256,
                local_example_rebuilds=sum(r["origin"] == "local_example_rebuild" and r["archive_checked"]
                                           for r in rows),
                example_declarations_checked=sum(r.get("declaration_checked", False) for r in rows),
                archives_checked=sum(r["archive_checked"] for r in rows),
                sdk_checked=sum(r["sdk"] == "checked" for r in rows),
                expected=len(rows), checked=counts["checked"], failed=counts["failed"],
                missing=counts["missing"], packages=rows, combinations=pairs,
                platform_scope="docs/PRODUCT.md desktop targets, applicability pending",
                installations={"windows": "not_run", "macos": "not_run", "linux": "not_run"},
                authorizations_granted=False, commands_executed=False,
                next_handoff_tested=False, migration_tested=False, runtime_tested=False, acceptance=False)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--artifacts", type=Path, help="M0 community archive cache")
    parser.add_argument("--bundled", type=Path, help="check these copies against the frozen Git package index")
    parser.add_argument("--wasm-examples", type=Path, help="pinned examples or local candidates and SHA256SUMS")
    parser.add_argument("--wasm-lock-sha256", help="reviewed digest of the archive checksum file")
    parser.add_argument("--validator", type=Path, help="absolute path of a trusted prebuilt SDK validate-manifest")
    parser.add_argument("--host-version", help="candidate Iris version for the registry minimum check")
    args = parser.parse_args()
    if bool(args.wasm_examples) != bool(args.wasm_lock_sha256):
        parser.error("pass both --wasm-examples and --wasm-lock-sha256")
    if args.wasm_lock_sha256 and not re.fullmatch(r"[0-9a-f]{64}", args.wasm_lock_sha256):
        parser.error("expected a SHA-256 digest")
    if args.host_version is not None and not plugin._strict_version(args.host_version):
        parser.error("invalid host version")
    try:
        result = run(Options(**vars(args)))
    except INVALID:
        result = dict(ok=False, scope="offline_package_inputs", error="frozen_inventory_unavailable_or_changed",
                      runtime_tested=False, acceptance=False)
    print(json.dumps(result, ensure_ascii=True, allow_nan=False, sort_keys=True))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
