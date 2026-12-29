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
    repo, tag = source.get("repository"), source.get("tag")
    require(isinstance(repo, str) and repo.count("/") == 1 and all(map(redelivery._segment, repo.split("/")))
            and repo.lower() != "alpenl/iris" and redelivery._segment(tag)
            and not {"latest", "dev", "preview"}.intersection(re.split("[._-]", tag.lower())),
            "invalid stable Next origin")
    # Stable tags need not be versioned. If they name a version, it must match the files.
    versions = re.findall(r"(?:^|[-_.])v?([0-9]+\.[0-9]+\.[0-9]+)(?=$|[-_.])", tag.lower())
    require(all(version == source["version"] for version in versions), "tag names a different version")
    prefix = f"https://github.com/{repo}/releases/download/{tag}/"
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


def _check_delta(item, version, packages, seen):
    platform, old = item.get("platform"), item.get("from_version")
    require(platform in release.PLATFORMS and platform not in seen and isinstance(old, str)
            and re.fullmatch(r"0\.0\.(0|[1-9][0-9]{0,4})", old)
            and release.version_key(old) < release.version_key(version), "wrong or repeated delta target")
    seen.add(platform)
    windows = platform == "windows-x86_64"
    full = packages[platform.replace("x86_64", "x64") + "-zip"]["size"]
    if windows:
        # build-delta.py uses the smaller full download even for a ZIP-only delta.
        full = min(full, packages["windows-x64-installer"]["size"])
    compatible = item.get("inno_compatible", False)
    tree = item.get("target_tree_sha256")
    require(item.keys() <= {"name", "url", "sha256", "size", "from_version", "platform", "target_kind",
                            "target_tree_sha256", "full_size", "inno_compatible"}
            and item["name"].endswith(f"-{old}-to-{version}-{platform}.delta.zip")
            and item.get("target_kind") == ("windows_dir" if windows else "mac_app_zip")
            and isinstance(tree, str) and install.DIGEST.fullmatch(tree)
            and type(compatible) is bool and (windows or not compatible)
            and ("full_size" not in item or (type(item["full_size"]) is int and item["full_size"] == full))
            and item["size"] < full, "inconsistent delta metadata")


def _fields(raw, source, packages, deltas):
    doc = redelivery._json(raw)
    repo, tag = source["repository"], source["tag"]
    require(doc.keys() <= {"schema", "version", "tag", "html_url", "published_at", "notes", "assets", "deltas"}
            and type(doc.get("schema")) is int and doc["schema"] == 1
            and doc.get("version") == source["version"] and doc.get("tag") == tag
            and doc.get("html_url") == f"https://github.com/{repo}/releases/tag/{tag}"
            and isinstance(doc.get("notes", ""), str)
            and (doc.get("published_at") is None or isinstance(doc["published_at"], str)),
            "unsupported update document or mismatched release")
    seen = set()
    for key, expected in (("assets", {p["name"] for p in packages.values()}), ("deltas", deltas)):
        items = doc.get(key, [])
        require(isinstance(items, list) and len(items) == len(expected), "wrong number of update entries")
        remaining = expected.copy()
        for item in items:
            require(isinstance(item, dict) and isinstance(item.get("name"), str) and item["name"] in remaining,
                    "wrong or repeated update file")
            name = item["name"]
            remaining.remove(name)
            row = source["files"][name]
            require(item.get("url") == row["url"] and release.fingerprint(item.get("size"), item.get("sha256"))
                    == (row["size"], row["sha256"]), "update file differs from the inventory")
            if key == "assets":
                require(item.keys() == {"name", "url", "size", "sha256"}, "unexpected update asset field")
            else:
                _check_delta(item, source["version"], packages, seen)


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
        _fields(raw.getvalue(), source, packages, deltas)
    require(redelivery._snapshot(folder, before.keys(), files) == before, "desktop files changed")
    redelivery._pinned(inventory, pin)
    return identity, packages, files[manifest]["sha256"] if manifest else None


def captures(controls, legacy_revision):
    """Compare only after the existing receipt and both signature checks have succeeded."""
    summary = redelivery.compare(**controls)
    source = redelivery._json(redelivery._pinned(controls["artifact"], summary["inventory_sha256"]))["redelivery"]
    identity, packages = _desktop(source, legacy_revision)
    manifest, deltas = _selection(source, packages)
    pin = source["files"][manifest]["sha256"]
    # Re-open only the independently pinned bytes, never a feed-supplied path.
    for lang in redelivery.LANGUAGES:
        raw = redelivery._pinned(controls["captures"] / lang / manifest, pin)
        _fields(raw, source, packages, deltas)
    return identity, packages, pin, summary
