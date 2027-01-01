"""Offline comparisons only. Do not infer Next updater semantics or install authority.

The schema-1 fields compared below are the existing LatestManifestDoc
asset fields. A match is not a successful decode by the Next host.
"""
from io import BytesIO
from pathlib import Path
import re

from scripts.legacy_snapshot import require
from scripts.release import next_install as install, redelivery
from scripts.release import publish_release as release


def _desktop(source, legacy_revision):
    require(isinstance(source, dict) and type(source.get("schema")) is int and source["schema"] == 1
            and source.get("channel") == "stable" and source.get("legacy_notice") is False, "wrong inventory channel")
    version, build, revision = (source.get(k) for k in ("version", "build", "revision"))
    require(isinstance(version, str) and re.fullmatch(r"0\.0\.(0|[1-9][0-9]{0,4})", version)
            and int(version[4:]) <= 65535 and type(build) is int and 1 <= build <= 65535
            and isinstance(revision, str) and re.fullmatch("[0-9a-f]{40}", revision)
            and revision not in {"0" * 40, legacy_revision}, "wrong inventory identity")
    names = redelivery._packages(version, build)
    files = source.get("files")
    require(isinstance(files, dict) and len(files) <= install.MAX_FILES, "missing desktop inventory")
    records = {}
    for name, row in files.items():
        require(isinstance(row, dict) and isinstance(row.get("role"), str), "invalid inventory record")
        role = row["role"]
        if role in names:
            require(names[role] == name and role not in records, "wrong desktop file or role")
            size, checksum = row.get("size"), row.get("sha256")
            require(type(size) is int and 0 < size <= install.MAX_PACKAGE
                    and isinstance(checksum, str) and install.DIGEST.fullmatch(checksum), "invalid desktop fingerprint")
            records[role] = dict(name=name, size=size, sha256=checksum)
    require(records.keys() == names.keys() and len({r["sha256"] for r in records.values()}) == len(names),
            "missing or repeated desktop file")
    return (version, build, revision, "stable"), records


def _selection(source, packages):
    """Check the same scope as redelivery, even when reviewing an unsigned subset."""
    prefix = redelivery.stable_origin(source.get("repository"), source.get("tag"), source["version"])
    files = source["files"]
    names = {p["name"] for p in packages.values()}
    manifests = [name for name, row in files.items() if row["role"] == "manifest"]
    deltas = {name for name, row in files.items() if row["role"] == "delta"}
    require(len(manifests) == 1, "expected one update manifest")
    manifest = manifests[0]
    install._unique([*names, *deltas, manifest])
    for name in names | deltas | {manifest}:
        row = files[name]
        install._check_name(name)
        require(redelivery._segment(name) and row.keys() == {"role", "size", "sha256", "url"}
                and row["url"] == prefix + name and redelivery._public(row["url"]), "wrong Next download address")
        size, _ = release.fingerprint(row["size"], row["sha256"])
        if name == manifest:
            require(size <= redelivery.PAIR["manifest"], "oversized update manifest")
        elif not row["role"].endswith("-dmg"):
            require(size <= 256 << 20, "oversized update archive")
    return manifest, deltas


def package_files(inputs, legacy_revision, check_manifest=False):
    """Unsigned subset only. Compare the exact local files, without running a decoder or guest."""
    folder, inventory, pin = inputs
    folder = install._directory(Path(folder))
    inventory = Path(inventory).absolute()
    require(not inventory.is_relative_to(folder), "keep the independent inventory outside the packages")
    source = redelivery._json(redelivery._pinned(inventory, pin)).get("redelivery")
    identity, packages = _desktop(source, legacy_revision)
    files = source["files"]
    names = {p["name"] for p in packages.values()}
    manifest, deltas = _selection(source, packages) if check_manifest else (None, set())
    if manifest:
        names.update(deltas | {manifest})
    before = redelivery._snapshot(folder, names, files)
    raw = BytesIO()
    for name in names:
        install._transfer(folder / name, files[name], raw if name == manifest else None)
    if manifest:
        redelivery.check_update_fields(raw.getvalue(), source)
    require(redelivery._snapshot(folder, before.keys(), files) == before, "desktop files changed")
    redelivery._pinned(inventory, pin)
    return identity, packages, files[manifest]["sha256"] if manifest else None


def captures(controls, legacy_revision):
    """Compare only after the existing receipt and both signature checks have succeeded."""
    summary = redelivery.compare(**controls)
    source = redelivery._json(redelivery._pinned(controls["artifact"], summary["inventory_sha256"]))["redelivery"]
    identity, packages = _desktop(source, legacy_revision)
    manifest, _ = _selection(source, packages)
    pin = source["files"][manifest]["sha256"]
    require(summary["asset_fields_checked"], "missing update asset comparison")
    return identity, packages, pin, summary
