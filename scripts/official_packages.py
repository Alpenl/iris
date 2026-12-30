#!/usr/bin/env python3
"""Offline preparation for the six desktop products in docs/PRODUCT.md.

    python3 -B scripts/official_packages.py inventory
    python3 -B scripts/official_packages.py prepare /path/to/new-directory
    python3 -B scripts/official_packages.py verify /path/to/new-directory

Inventory exits 1 while any product lacks an installable release. Prepare
and verify check only the original distribution files and exit 0 for an
exact copy. All commands report installation blockers separately on stdout.
No Cargo, network, guest execution, approval import or profile changes.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import runpy
from types import SimpleNamespace

if __package__:
    from . import official_source as source
    from .release.next_install import _directory, _fresh, _prepare, _small, _windows_tree, require
else:
    import official_source as source
    from release.next_install import _directory, _fresh, _prepare, _small, _windows_tree, require


# Use the existing M3-2d bounded extraction, author SDK contract checks and
# static Wasm export reader. Never invoke its Git inventory or discover tools.
legacy = SimpleNamespace(**runpy.run_path(str(source.ROOT / "tools/cli/tests/legacy_packages.py")))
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


def _prepare_copy(destination, files):
    target = _fresh(destination, source.ROOT / "Resources")
    _windows_tree(target, files)
    # Same no-clobber handoff as the local application staging tool. Publish
    # the original index last. No derived manifest or local signature.
    with _prepare(target, "index.json") as scratch:
        source._export(scratch, files)
    return target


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
    args = parser.parse_args(argv)
    report = inventory(args.operation, getattr(args, "directory", None))
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return int("error" in report or (args.operation == "inventory" and report["readiness"] != "ready"))


if __name__ == "__main__":
    raise SystemExit(main())
