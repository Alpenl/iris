#!/usr/bin/env python3
"""Offline preparation for the six desktop products in docs/PRODUCT.md.

    python3 -B scripts/official_packages.py inventory
    python3 -B scripts/official_packages.py prepare /path/to/new-directory
    python3 -B scripts/official_packages.py verify /path/to/new-directory
    python3 -B scripts/official_packages.py assemble /path/to/empty-destination
    python3 -B scripts/official_packages.py verify-candidates /path/to/directory --index-sha256 DIGEST

Inventory exits 1 while any product lacks an installable release. Prepare
and verify check only the original distribution files and exit 0 for an
exact copy. Only assemble invokes Cargo, locked and offline. Candidate
readback requires a separately retained index digest. None of these operations
executes a guest, creates trust, writes a profile or authorizes a release.
"""
import argparse
from contextlib import contextmanager
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import tomllib
from types import SimpleNamespace
import zipfile

if __package__:
    from . import official_source as source
    from .release.next_install import _directory, _fresh, _prepare, _small, _windows_tree, require
else:
    import official_source as source
    from release.next_install import _directory, _fresh, _prepare, _small, _windows_tree, require


# Use the existing M3-2d bounded extraction, author SDK contract checks and
# static Wasm export reader. Never invoke its Git inventory or discover tools.
legacy = SimpleNamespace(**runpy.run_path(str(source.ROOT / "tools/cli/tests/legacy_packages.py")))
builder = SimpleNamespace(**runpy.run_path(str(source.ROOT / source.BUILDER)))
SHIPPED = {
    "iris.guides": ("构图辅助线", "0.0.7"),
    "iris.webdav": ("NAS 文件来源", "0.0.13"),
}
# The four remaining products have no registered official release IDs yet; each
# maps to its standalone candidate guest project under tests/fixtures/learning/.
# A candidate source cannot substitute for an official release signature.
ON_DEMAND = (
    ("文档查看器", "studio.document-viewer", "tests/fixtures/learning/document-viewer"),
    ("高能片段", "studio.highlights", "tests/fixtures/learning/highlights"),
    ("挑片", "studio.culling", "tests/fixtures/learning/culling"),
    ("媒体笔记", "studio.notebook", "tests/fixtures/learning/notebook"),
)
CANDIDATES = "CANDIDATES.json"


class _GuestError(ValueError):
    """Only the expected project ID and a fixed stage name are safe to print."""


@contextmanager
def _checking(identity, stage):
    try:
        yield
    except legacy.INVALID as error:
        raise _GuestError(f"{identity} failed during {stage}.") from error


def _records(index):
    rows = index["packages"]
    records = {row["id"]: row for row in rows}
    require(len(rows) == len(records) and records.keys() == SHIPPED.keys(),
            "Incomplete or duplicate bundled package set")
    for identity, (_, version) in SHIPPED.items():
        row = records[identity]
        require(row["file"] == identity + ".irisplugin" and row["version"] == version,
                "Unexpected bundled release")
    return records


def _distribution():
    # The frozen checker verifies the source closure, both digests, identity,
    # protocol, ABI and reviewed capability/network ceiling without rebuilding.
    directory = source.ROOT / source.PLUGINS
    index = source.run(argparse.Namespace(output=directory, check=True, verify_embedded=False, no_build=False))
    records = _records(index)
    files = source._artifacts(directory, source._inventory(source.ROOT), embedded=True)
    checked = {}
    for identity, row in records.items():
        inspection = dict(group="bundled", id=identity, version=row["version"],
                          api_version="0.0.9", expected_sha256=row["sha256"])
        legacy.inspect(inspection, files[row["file"]], None, legacy.Options(), None)
        checked[identity] = {key: inspection[key] for key in (
            "api_version", "protocol", "abi", "permissions", "command_ids",
            "optional_dependencies", "wasm_sha256", "wasm_check",
        )}
        checked[identity].update(file=row["file"], sha256=row["sha256"],
                                 content_sha256=row["content_sha256"])
    return files, checked, index["source_sha256"]


def _prepare_copy(destination, files, marker="index.json"):
    target = _fresh(destination, source.ROOT / "Resources")
    _windows_tree(target, files)
    # Transfer the index last. No candidate directory may overwrite a prior set.
    with _prepare(target, marker) as scratch:
        source._export(scratch, files)
    return target


def bundled_candidates():
    """Do not replace either of the immutable v0.0.67 distributions."""
    frozen, _, _ = _distribution()
    webdav = source.ROOT / "plugins/bundled/webdav"
    parts = {name: _small(webdav / name) for name in ("plugin.json", "plugin.js")}
    manifest = legacy.parse_evidence_json(parts["plugin.json"])
    version = legacy.plugin._strict_version(manifest["version"])
    require(version and version[:2] == (0, 0) and version > legacy.plugin._strict_version(SHIPPED["iris.webdav"][1])
            and manifest["id"] == "iris.webdav" and manifest["entry"] == "plugin.js"
            and manifest["api_version"] == legacy.plugin.PLUGIN_API_VERSION
            and manifest["protocol"] == 2 and manifest["abi"] == 2
            and manifest["permissions"] == ["media_source", "net_http", "secrets"]
            and manifest["source_provider"]["add_command_id"] == "add_server",
            "Unexpected WebDAV candidate identity or capability change")
    legacy.declarations(manifest)
    return {"iris.guides": (SHIPPED["iris.guides"][1], frozen["iris.guides.irisplugin"]),
            "iris.webdav": (manifest["version"], legacy.packed(parts))}


def _guest_project(inputs, relative):
    # Cargo hashes the absolute paths of dependencies outside the workspace
    # into crate IDs, even with rustc path remapping. Move only this guest's
    # workspace and profile to the common ancestor of its sources and SDK.
    manifest = f"{relative}/Cargo.toml"
    text = inputs[manifest].decode()
    package, marker, profile_text = text.partition("[workspace]")
    parsed = tomllib.loads(text)
    workspace = parsed.pop("workspace")
    profile = parsed.pop("profile")
    require(marker and workspace == {} and parsed["package"]["edition"] == "2024",
            "Unexpected standalone guest workspace")
    require(tomllib.loads(package) == parsed and tomllib.loads(profile_text) == {"profile": profile},
            "Guest manifest changed while staging")
    header = f'[workspace]\nmembers = ["{relative}"]\nexclude = ["crates"]\nresolver = "3"\n'
    files = {name: data for name, data in inputs.items() if name.startswith(("crates/", relative + "/src/"))}
    # SDK and API inherit their settings from the unmodified host manifest.
    # They remain dependencies, not workspace members with dev-dependencies.
    files["crates/Cargo.toml"] = inputs["Cargo.toml"]
    files[manifest] = package.encode()
    files[f"{relative}/plugin.json"] = inputs[f"{relative}/plugin.json"]
    files["Cargo.toml"] = (header + profile_text).encode()
    files["Cargo.lock"] = inputs[f"{relative}/Cargo.lock"]
    return files


def _guest_wasm(folder, inputs, relative, crate):
    project = folder / crate
    files = _guest_project(inputs, relative)
    source._write(project, files)
    # The desktop preview sets its own release profile. Each standalone guest
    # must use its locked manifest, toolchain and the official path remapping.
    env = {key: value for key, value in os.environ.items() if not key.startswith("CARGO_PROFILE_RELEASE_")
           and key not in {"CARGO_INCREMENTAL", "CARGO_BUILD_BUILD_DIR", "RUSTFLAGS"}}
    env["RUSTUP_AUTO_INSTALL"] = "0"
    env["RUSTUP_TOOLCHAIN"] = tomllib.loads(inputs["rust-toolchain.toml"].decode())["toolchain"]["channel"]
    flags = builder.build_remap_rustflags(env) + f"\x1f--remap-path-prefix={folder}=/iris"
    if os.name == "nt":
        flags += f"\x1f@{builder.write_remap_args_file(folder, env)}"
    env["CARGO_ENCODED_RUSTFLAGS"] = flags
    # Cargo can hard-link release/*.wasm to the build cache on Linux.
    # Emit a fresh, independent link output with the same Wasm module name.
    output = folder / (crate.replace("-", "_") + ".wasm")
    subprocess.run(["cargo", "rustc", "--locked", "--offline", "--release", "--target", legacy.TARGET,
                    "--target-dir", folder / "target", "--manifest-path", project / relative / "Cargo.toml",
                    "--", f"--emit=link={output}"], cwd=source.ROOT, env=env, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    source._unchanged(project, files)
    wasm = _small(output)
    builder.verify_wasm_no_host_paths(wasm, env, extra_prefixes=(folder,))
    return wasm


def _guest_inputs():
    """Pin all four independent projects and the path dependencies they compile."""
    root = source.ROOT
    inputs = {root / "Cargo.toml", root / "rust-toolchain.toml"}
    projects = [root / "crates/iris-api", root / "crates/iris-plugin-sdk"]
    for _, _, relative in ON_DEMAND:
        project = root / relative
        inputs.update((project / "Cargo.lock", project / "plugin.json"))
        projects.append(project)
    for project in projects:
        require(not os.path.lexists(project / "build.rs"), "Unreviewed guest build script")
        inputs.update((project / "Cargo.toml", project / "src/lib.rs"))
        pending = [project / "src"]
        while pending:
            for path in _directory(pending.pop()).iterdir():
                if path.is_dir():
                    pending.append(path)
                else:
                    inputs.add(path)
    return {p.relative_to(root).as_posix(): _small(p) for p in inputs}


def _candidate_files(*, build=None, read=None):
    """Generate the exact set from the checkout, taking only Wasm bytes from a pinned readback."""
    require((build is None) != (read is None), "Choose either a fresh build or a pinned readback")
    files = {}
    rows = []

    def record(identity, version, bundled, archive):
        with zipfile.ZipFile(io.BytesIO(archive)) as package:
            manifest = legacy.parse_evidence_json(package.read("plugin.json"))
            entry = package.read(manifest["entry"])
        require((manifest["id"], manifest["version"]) == (identity, version), "Unexpected candidate")
        filename = f"{identity}-v{version}.irisplugin"
        files[filename] = archive
        rows.append(dict(id=identity, version=version, file=filename, bundled=bundled,
                         api_version=manifest["api_version"], permissions=manifest["permissions"],
                         sha256=sha256(archive).hexdigest(), entry_sha256=sha256(entry).hexdigest()))

    for identity, (version, archive) in bundled_candidates().items():
        record(identity, version, True, archive)
    inputs = _guest_inputs()
    for _, identity, relative in ON_DEMAND:
        with _checking(identity, "manifest validation"):
            cargo = tomllib.loads(inputs[f"{relative}/Cargo.toml"].decode())["package"]
            raw = inputs[f"{relative}/plugin.json"]
            m = legacy.parse_evidence_json(raw)
            legacy.plugin.validate_manifest(m)
            legacy.declarations(m)
            require(m["id"] == identity and m["version"] == cargo["version"]
                    and cargo["name"] == identity.replace(".", "-") and m["entry"] == "plugin.wasm",
                    "Candidate project mismatch")
        with _checking(identity, "offline build" if read is None else "archive readback"):
            wasm = (_guest_wasm(build, inputs, relative, cargo["name"]) if read is None
                    else read(identity, m["version"]))
        with _checking(identity, "Wasm validation"):
            legacy.wasm_exports(wasm)
        with _checking(identity, "packaging"):
            record(identity, m["version"], False, legacy.packed({"plugin.json": raw, "plugin.wasm": wasm}))
    require(inputs == _guest_inputs(), "Candidate inputs changed during packaging")
    records = {name: sha256(data).hexdigest() for name, data in inputs.items()}
    stamp = sha256(json.dumps(records, sort_keys=True, separators=(",", ":")).encode("ascii")).hexdigest()
    index = dict(schema="iris-offline-candidates/v2", release_eligible=False,
                 guest_inputs_sha256=stamp, packages=rows)
    files[CANDIDATES] = (json.dumps(index, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode()
    return files


def assemble(destination):
    target = _fresh(destination, source.ROOT / "Resources")
    with tempfile.TemporaryDirectory(prefix="iris-next-guests-") as scratch:
        files = _candidate_files(build=Path(scratch).resolve())
    _prepare_copy(target, files, CANDIDATES)
    return verify_candidates(target, sha256(files[CANDIDATES]).hexdigest())


def verify_candidates(directory, expected):
    directory = _directory(directory)
    index = _small(directory / CANDIDATES)
    require(sha256(index).hexdigest() == expected, "Unrecognized candidate index")
    doc = legacy.parse_evidence_json(index)
    pins = {row["id"]: row["sha256"] for row in doc["packages"]}

    def read(identity, version):
        data = _small(directory / f"{identity}-v{version}.irisplugin")
        require(sha256(data).hexdigest() == pins[identity], "Changed candidate archive")
        with zipfile.ZipFile(io.BytesIO(data)) as package:
            member = package.getinfo("plugin.wasm")
            require(member.compress_type == zipfile.ZIP_STORED and member.file_size <= len(data),
                    "Expected bounded stored Wasm")
            return package.read(member)

    files = _candidate_files(read=read)
    source._unchanged(directory, files)
    require(files[CANDIDATES] == index, "Index does not describe this checkout")
    return dict(doc, index_sha256=expected)


def _readback(directory, files):
    """Compare with independently pinned bytes, never with the copy's claims."""
    try:
        directory = _directory(directory)
        source._unchanged(directory, files)
    except (OSError, ValueError):
        issues = {}
        for name, expected in files.items():
            try:
                if _small(directory / name) != expected:
                    issues[name] = "changed"
            except FileNotFoundError:
                issues[name] = "missing"
            except (OSError, ValueError):
                issues[name] = "unreadable_or_linked"
        return issues or {"directory": "unexpected_entries_or_changed_during_read"}
    return {}


def inventory(operation, directory=None):
    """Record every product even when integrity checks fail for the whole set."""
    require(operation in {"inventory", "prepare", "verify"}, "Unknown operation")
    require((operation == "inventory") == (directory is None), "Unexpected or missing directory")
    rows = [
        dict(product=name, distribution="bundled", id=identity, version=version,
             blockers=["no_verified_official_release"])
        for identity, (name, version) in SHIPPED.items()
    ]
    rows.extend(dict(product=name, distribution="on_demand", id=None, version=None,
                     candidate_id=candidate_id, candidate_source=candidate_source,
                     blockers=["source_id_pending", "missing_archive", "no_verified_official_release"])
                for name, candidate_id, candidate_source in ON_DEMAND)
    # LocalTrust::pending rejects reserved IDs. Neither this tool nor the
    # shipped index can issue an official approval or assess fresh revocations.
    report = dict(operation=operation, products=rows, static_archives=[],
                  official_authority="unavailable", installation="not_run", revocations="not_checked",
                  platform_checks=dict.fromkeys(("windows", "macos", "linux-wayland", "linux-x11"), "not_run"),
                  host_api=legacy.plugin.PLUGIN_API_VERSION, sdk_validator="not_run")
    phase = "frozen_distribution"
    try:
        files, checked, stamp = _distribution()
        if operation == "prepare":
            phase = "fresh_output"
            directory = _prepare_copy(directory, files)
        if operation in {"prepare", "verify"}:
            phase = "readback"
            issues = _readback(directory, files)
            if issues:
                report["copy_issues"] = issues
                raise ValueError("Incomplete copy")
    except legacy.INVALID:
        report["error"] = phase
        for row in rows[:len(SHIPPED)]:
            row["blockers"].append(phase + "_failed")
    else:
        report.update(index_sha256=sha256(files["index.json"]).hexdigest(), source_sha256=stamp)
        for row in rows[:len(SHIPPED)]:
            row.update(checked[row["id"]])
            report["static_archives"].append(row["file"])
    eligible = [row["file"] for row in rows if row.get("file") and not row["blockers"]]
    report.update(installable_archives=eligible, readiness="ready" if len(eligible) == len(rows) else "blocked")
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True, dest="operation")
    commands.add_parser("inventory", help="Report installation readiness and all missing inputs")
    for action in ("prepare", "verify"):
        commands.add_parser(action).add_argument("directory", type=Path)
    commands.add_parser("assemble", help="Build six unsigned candidates offline").add_argument("directory", type=Path)
    verify = commands.add_parser("verify-candidates", help="Check six pinned candidates without Cargo")
    verify.add_argument("directory", type=Path)
    verify.add_argument("--index-sha256", required=True)
    args = parser.parse_args(argv)
    if args.operation in ("assemble", "verify-candidates"):
        try:
            report = (assemble(args.directory) if args.operation == "assemble"
                      else verify_candidates(args.directory, args.index_sha256))
        except _GuestError as error:
            print(error, file=sys.stderr)
            return 1
        except legacy.INVALID:
            print("Cannot verify the complete offline candidate set.", file=sys.stderr)
            return 1
    else:
        report = inventory(args.operation, getattr(args, "directory", None))
    # JSON escapes preserve the product names even on a redirected Windows pipe.
    print(json.dumps(report, indent=2))
    return int("error" in report or (args.operation == "inventory" and report["readiness"] != "ready"))


if __name__ == "__main__":
    raise SystemExit(main())
