#!/usr/bin/env python3
"""Compare two offline public captures with an independently reviewed M5-2b delivery.

Obtain the receipt SHA-256 and Next public-key file SHA-256 from independent
records. Never derive these pins from the downloads. Use a trusted OpenSSL 3+
on PATH. This command neither fetches nor installs files and grants no approval.

The original private artifact inventory contains a "redelivery" object:
  schema=1, revision, version, build, channel="stable", legacy_notice=false,
  repository, tag, enabled, files={filename: {role, url, size, sha256}}.
The seven package roles are the public receipt keys. Also supply manifest,
signature, iris-source, rust-source, media-source, sdk, official-documents,
official-highlights, official-culling, official-notes, entry-en, entry-zh-Hans,
recovery-en and recovery-zh-Hans. Multiple sources and SDK artifacts, deltas
(role "delta") and enabled downloads (role "component:<task>") are supported.
For a delta include its exact schema-1 fields except name in that file's
record, including the independently reviewed target_tree_sha256.
The roles describe the local inventory, never a new feed or official plugin ID.

--support is the original private snapshot, schema=1, revision, enabled,
pptx (included or deferred), registry (the captured community directory),
bundled={id: {version, sha256}}, official={role: {id, version, sha256, url}},
community={id: {version, sha256, github_spec}}. discovery is null while off
and {sha256, ids} for a separately retained discovery snapshot when enabled.
Keep every committed package regardless of its presence in discovery.

For each changed bundled version also retain manifest (the exact signed
iris-plugin-release/v1 JSON text) and signature (base64) in its support
record and the original <id>.irisplugin alongside --support. Independently
pin --publishers with --publishers-sha256. That JSON contains issuers
(changed IDs mapped to {repository, public_key} with base64 Ed25519 keys)
and revocations (the host's independently authenticated publishers, repositories
and versions denial lists). Use empty issuers for a host denial list when no
bundled archive changed. No publisher, catalog or download can supply that list.
A local candidate alone cannot override a frozen version.

--captures contains only en/ and zh-Hans/. Each contains the actual files
(including its own entry and recovery pages) plus capture.json with schema,
revision, version, build, channel, legacy_notice, locale and files={filename:
original_public_url}. Record observed values independently at acquisition.
The capture is evidence to inspect, not an authority for any digest or key.
"""

import argparse
from collections import Counter
from datetime import date
from hashlib import sha256
import hashlib
import io
import json
from pathlib import Path
import re
import runpy
import shutil
import stat
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlsplit
import zipfile
import zlib

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[1])]
if __package__:
    from . import community_plugins, next_install as install, publish_release as release
else:
    import community_plugins
    import next_install as install
    import publish_release as release

import iris_tasks as tasks
import legacy_snapshot
import official_source
from run_evidence import parse_evidence_json


APPROVAL_ID_RE = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}")
LANGUAGES = ("en", "zh-Hans")
PAGES = {f"{kind}-{locale}" for kind in ("entry", "recovery") for locale in LANGUAGES}
OFFICIAL = {"official-documents", "official-highlights", "official-culling", "official-notes"}
MATERIALS = {"iris-source", "rust-source", "media-source", "sdk"}
PAIR = {"manifest": release.PAIR["latest.json"], "signature": release.PAIR["latest.json.sig"]}
SINGLE = tasks.RELEASE_FILES | OFFICIAL | PAGES | PAIR.keys()
DELTA = {"from_version", "platform", "target_kind", "target_tree_sha256"}
DELTA_OPTIONAL = {"full_size", "inno_compatible"}


class Mismatch(ValueError):
    """Only fixed diagnostics cross the CLI boundary."""


def require(condition, why):
    if not condition:
        raise Mismatch(why)


def _pinned(path, digest):
    raw = install._small(path)
    require(raw and sha256(raw).hexdigest() == digest, "independent input digest mismatch")
    return raw


def _json(raw):
    value = parse_evidence_json(raw.decode("utf-8"))
    require(isinstance(value, dict), "expected a metadata object")
    return value


def _packages(version, build):
    """Match the existing staging identifiers to the seven harness keys."""
    names = {}
    for role in tasks.RELEASE_FILES:
        system, arch, kind = role.split("-")
        target = system + "-" + ("x86_64" if arch == "x64" else arch)
        form = {"windows": "windows-setup" if kind == "installer" else "windows-zip",
                "macos": "macos-app", "linux": "linux-appimage"}[system]
        item = install.identity(target, form, "stable")
        stem = install.artifact_stem(dict(identity=item, version=version, build=build))
        names[role] = stem + {"installer": "-setup.exe", "zip": ".zip", "dmg": ".dmg",
                              "appimage": ".AppImage"}[kind]
    return names


def _public(url):
    if not isinstance(url, str) or not 0 < len(url) <= 1024 or not re.fullmatch(r"https://[!-~]+", url):
        return False
    parsed = urlsplit(url)
    return (re.fullmatch(r"[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+", parsed.netloc)
            and not any(c in url for c in "\\?#%") and "//" not in parsed.path
            and not {".", "..", "latest"}.intersection(parsed.path.lower().split("/")))


def _segment(value):
    # iris-updater recovery::packages::segment and apply::is_safe_single_filename.
    return (isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]{0,159}", value)
            and ".." not in value and not value.endswith("."))


def stable_origin(repo, tag, version):
    # Feed::configured and Target::allows require a separate, non-latest GitHub release.
    require(isinstance(repo, str) and repo.count("/") == 1 and all(map(_segment, repo.split("/")))
            and repo.lower() != "alpenl/iris" and _segment(tag)
            and not {"latest", "dev", "preview"}.intersection(re.split("[._-]", tag.lower())),
            "invalid stable Next origin")
    # Unversioned stable tags are allowed, but a version in a tag must match the files.
    versions = re.findall(r"(?:^|[-_.])v?([0-9]+\.[0-9]+\.[0-9]+)(?=$|[-_.])", tag.lower())
    require(all(found == version for found in versions), "tag names a different version")
    return f"https://github.com/{repo}/releases/download/{tag}/"


def check_delta(item, version, packages, seen):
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
    require(item.keys() <= {"name", "url", "sha256", "size"} | DELTA | DELTA_OPTIONAL
            and item["name"].endswith(f"-{old}-to-{version}-{platform}.delta.zip")
            and item.get("target_kind") == ("windows_dir" if windows else "mac_app_zip")
            and isinstance(tree, str) and install.DIGEST.fullmatch(tree)
            and type(compatible) is bool and (windows or not compatible)
            and ("full_size" not in item or (type(item["full_size"]) is int and item["full_size"] == full))
            and item["size"] < full, "inconsistent delta metadata")


def file_fields(row):
    fields = {"role", "url", "sha256", "size"}
    if row.get("role") == "delta":
        fields.update(DELTA, DELTA_OPTIONAL & row.keys())
    return row.keys() == fields


def _program_name(name):
    # These may be signed application files, including _CodeSignature.
    # No entry is extracted. Reject unsafe paths and protected update roots.
    parts = name.split("/")
    require(not any(p in {"", ".", ".."} or p.endswith((".", " ")) for p in parts)
            and ":" not in name and "\\" not in name and not any(ord(c) < 32 for c in name)
            and parts[0].lower() != "portable_data"
            and not re.fullmatch(r"unins[0-9]{3}\.(exe|dat|msg)", name.lower()), "unsafe update path")


def program_files(archive, prefix):
    members = archive.infolist()
    require(0 < len(members) <= install.MAX_FILES
             and sum(m.file_size for m in members) <= install.MAX_PACKAGE,
             "empty or oversized desktop ZIP")
    files = {}
    install._unique([m.filename for m in members])
    total_actual = 0
    for entry in members:
        mode = entry.external_attr >> 16
        require(entry.orig_filename == entry.filename and entry.filename.startswith(prefix)
                 and mode in (0o100755, 0o100644) and not entry.flag_bits & 1,
                 "wrong root or invalid ZIP member permissions")
        path = entry.filename[len(prefix):]
        _program_name(path)
        with archive.open(entry) as stream:
            hasher = hashlib.sha256()
            actual_size = 0
            limit = min(entry.file_size, install.MAX_PACKAGE - total_actual)
            while chunk := stream.read(65536):
                actual_size += len(chunk)
                require(actual_size <= limit, "ZIP member size mismatch")
                hasher.update(chunk)
            require(actual_size == entry.file_size, "ZIP member size mismatch")
        total_actual += actual_size
        files[path] = dict(size=actual_size, sha256=hasher.hexdigest(), executable=bool(mode & 0o111))
    return files


def _delta_payloads(archive, doc, files):
    """Check the files and stream sizes available locally. Applying a patch still requires its old tree."""
    members = {"delta-manifest.json"}
    paths = [entry["path"] for entry in doc["entries"]]
    for name in paths + doc["deleted"]:
        _program_name(name)
    install._unique(paths + doc["deleted"])
    require(set(paths) == files.keys(), "delta is missing a target file")
    for row in doc["entries"]:
        target = files[row["path"]]
        mode = 0o755 if target["executable"] else 0o644
        require(install.encode(row.get("mode", mode)) == install.encode(mode), "wrong delta permissions")
        expected = {"path", "op"} | ({"mode"} if "mode" in row else set())
        op = row["op"]
        if op in ("copy", "replace"):
            expected |= {"size", "sha256"}
            require(type(row["size"]) is int and row["size"] == target["size"]
                     and row["sha256"] == target["sha256"], "delta file differs from ZIP")
            if op == "replace":
                expected.add("blob_id")
                require(re.fullmatch(r"0|[1-9][0-9]*", row["blob_id"]), "invalid delta blob ID")
                name = "blobs/" + row["blob_id"]
                with archive.open(name) as data:
                    install._stream(data, target)
                members.add(name)
        elif op == "patch":
            expected |= {"patch_id", "base_sha256", "target_size", "target_sha256"}
            require(type(row["target_size"]) is int and row["target_size"] == target["size"]
                     and row["target_sha256"] == target["sha256"] and tasks.digest(row["base_sha256"])
                     and re.fullmatch(r"0|[1-9][0-9]*", row["patch_id"]), "invalid delta patch")
            prefix = "patches/" + row["patch_id"] + "."
            members.update(prefix + suffix for suffix in ("ctrl", "diff", "extra"))
            extra, diff = 0, 0
            with archive.open(prefix + "ctrl") as controls:
                while chunk := controls.read(1 << 20):
                    require(len(chunk) % 16 == 0, "truncated delta controls")
                    for raw, add, _ in struct.iter_unpack("<IIq", chunk):
                        extra += raw
                        diff += add
            require(extra == archive.getinfo(prefix + "extra").file_size
                     and diff == archive.getinfo(prefix + "diff").file_size
                     and extra + diff == target["size"], "wrong delta patch sizes")
        else:
            raise Mismatch("unexpected delta operation")
        require(row.keys() == expected, "unexpected delta fields")
    require(members == set(archive.namelist()), "unexpected delta payload")


def check_delta_target(path, row, version, files):
    role = row["platform"].replace("x86_64", "x64") + "-zip"
    require(row["target_tree_sha256"] == install._tree(files), "delta targets another program tree")
    with install._open(path, install.MAX_PACKAGE) as source, zipfile.ZipFile(source) as archive:
        name = "delta-manifest.json"
        members = archive.infolist()
        require(len(members) <= install.MAX_FILES and archive.namelist().count(name) == 1
                 and all(m.orig_filename == m.filename and not m.flag_bits & 1
                         and stat.S_IFMT(m.external_attr >> 16) in (0, stat.S_IFREG) for m in members)
                 and archive.getinfo(name).file_size <= install.MAX_INPUT
                 and sum(m.file_size for m in members) <= install.MAX_PACKAGE, "invalid delta ZIP")
        install._unique(archive.namelist())
        doc = _json(archive.read(name))
        form = "windows-zip" if role.startswith("windows") else "macos-app"
        target = install.identity(row["platform"], form, "stable")
        require(doc.keys() == {"schema", "platform", "from_version", "to_version", "root_dir", "entries", "deleted"}
                 and type(doc.get("schema")) is int and doc["schema"] == 1
                 and doc.get("from_version") == row["from_version"] and doc.get("to_version") == version
                 and doc.get("root_dir") == target["root"] and doc.get("platform") == row["platform"]
                 and isinstance(doc.get("entries"), list) and isinstance(doc.get("deleted"), list),
                 "delta identity mismatch")
        _delta_payloads(archive, doc, files)
        canonical = runpy.run_path(str(Path(__file__).with_name("build-delta.py")))["canonical_tree_sha256"]
        require(canonical(doc["entries"]) == row["target_tree_sha256"], "wrong delta target digest")
        require(archive.testzip() is None, "invalid delta ZIP contents")


def check_update_fields(raw, source, folder):
    """Compare the signed schema-1 assets to actual files. The host owns feed decoding."""
    doc = _json(raw)
    files = source["files"]
    packages = {row["role"]: {"name": name, "size": row["size"]}
                for name, row in files.items() if row["role"] in tasks.RELEASE_FILES}
    deltas = {name for name, row in files.items() if row["role"] == "delta"}
    require(packages.keys() == tasks.RELEASE_FILES, "incomplete desktop roles")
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
                check_delta(item, source["version"], packages, seen)
                expected = {key: value for key, value in row.items() if key != "role"}
                require(install.encode(item) == install.encode(dict(expected, name=name)),
                        "update delta differs from the independent inventory")
                platform = item["platform"]
                form = "windows-zip" if platform.startswith("windows") else "macos-app"
                prefix = install.identity(platform, form, "stable")["root"] + "/"
                role = platform.replace("x86_64", "x64") + "-zip"
                try:
                    with install._open(folder / packages[role]["name"], install.MAX_PACKAGE) as file:
                        with zipfile.ZipFile(file) as archive:
                            records = program_files(archive, prefix)
                    check_delta_target(folder / name, item, source["version"], records)
                except (ValueError, TypeError, KeyError, AttributeError, OSError, RuntimeError,
                        EOFError, zipfile.BadZipFile, zlib.error) as error:
                    raise Mismatch("delta payload or matching update ZIP is inconsistent") from error


def _inventory(delivery, receipt, identity):
    require(isinstance(delivery, dict) and delivery.keys() == identity.keys() | {
        "repository", "tag", "enabled", "files"}, "incomplete delivery inventory")
    expected = dict(identity, enabled=receipt["enabled"])
    require(install.encode({k: delivery[k] for k in expected}) == install.encode(expected),
            "wrong revision, channel, build or activation scope")
    prefix = stable_origin(delivery["repository"], delivery["tag"], identity["version"])
    files = delivery["files"]
    require(isinstance(files, dict) and 0 < len(files) <= install.MAX_FILES, "missing delivery files")
    packages = _packages(identity["version"], identity["build"])
    components = {"component:" + key for key in receipt["enabled"]}
    roles, urls, unique = Counter(), set(), set()
    for name, row in files.items():
        install._check_name(name)
        require("/" not in name and isinstance(row, dict)
                and file_fields(row), "unexpected delivery file record")
        role, url = row["role"], row["url"]
        require(isinstance(role, str) and role in SINGLE | MATERIALS | components | {"delta"},
                "unknown or disabled delivery role")
        release.fingerprint(row["size"], row["sha256"])
        require(_public(url) and url not in urls, "invalid or repeated public address")
        urls.add(url)
        roles[role] += 1
        if role in packages or role in PAIR or role == "delta":
            require(url == prefix + name and _segment(name), "wrong Next download channel")
        if role == "delta" or (role in packages and not role.endswith("-dmg")):
            # The macOS updater takes a ZIP. DMGs are separate install media.
            require(row["size"] <= 256 << 20, "oversized update archive")
        if role in packages:
            require(packages[role] == name and receipt["packages"][role] == row["sha256"],
                    "desktop file differs from delivery receipt")
        if role in PAIR:
            require(row["size"] <= PAIR[role], "oversized signed input")
        if role in packages or role in OFFICIAL:
            require(row["sha256"] not in unique, "one file used for multiple packages")
            unique.add(row["sha256"])
    install._unique([*files, "capture.json"])
    mandatory = MATERIALS | ({"component:M3-2f"} if "M3-2f" in receipt["enabled"] else set())
    invalid = {role for role in SINGLE if roles[role] != 1} | (mandatory - roles.keys())
    if invalid:
        raise Mismatch("missing or duplicated delivery role: " + ", ".join(sorted(invalid)))
    return files


def _distribution(pid, row, authority, host, candidate, denials, openssl, directory, stamps):
    """Read the exact host distribution claim. An update manifest has a different signed message."""
    require(isinstance(row, dict) and row.keys() == {"version", "sha256", "manifest", "signature"}
            and isinstance(row["manifest"], str) and isinstance(row["signature"], str)
            and isinstance(authority, dict) and authority.keys() == {"repository", "public_key"}
            and isinstance(authority["public_key"], str), "support requires an independent publisher")
    version, archive = candidate
    digest = sha256(archive).hexdigest()
    require((row["version"], row["sha256"]) == (version, digest), "support differs from the candidate source")
    path = directory / (pid + ".irisplugin")
    stamps[path] = install._stamp(path.lstat())
    install._transfer(path, dict(size=len(archive), sha256=digest))
    keys = release.sign.parse_public_keys(authority["public_key"])
    manifest = row["manifest"].encode()
    require(len(keys) == 1 and len(manifest) <= community_plugins.SUMS_LIMIT
            and release.sign.verify_ed25519(manifest, row["signature"].encode(), keys, openssl),
            "support publisher signature mismatch")
    claim = _json(manifest)
    with zipfile.ZipFile(io.BytesIO(archive)) as package:
        plugin = _json(package.read("plugin.json"))
    issued, expires = claim.get("approved_at"), claim.get("valid_until")
    require(type(issued) is int and type(expires) is int and 0 <= issued <= time.time() < expires < 1 << 64,
            "support distribution not currently valid")
    expected = dict(schema="iris-plugin-release/v1", publisher=sha256(keys[0]).hexdigest(),
                    repository=community_plugins.repository(authority["repository"]), plugin_id=pid,
                    version=version, host_version=host, sha256=digest, approved_at=issued, valid_until=expires,
                    allow_rollback=False, dependencies=plugin.get("dependencies", []))
    require(install.encode(expected) == install.encode(claim)
            and not community_plugins.revoked(denials, pid, version, expected["repository"], expected["publisher"])
            and plugin["id"] == pid and plugin["version"] == version
            and release.version_key(plugin.get("min_iris_version", "0.0.0")) <= release.version_key(host),
            "support distribution policy differs from the package")


def _bundled(records, host, issuers, denials, openssl, directory, stamps):
    spec = official_source._inventory(official_source.ROOT)
    shipped = official_source._artifacts(official_source.ROOT / official_source.PLUGINS, spec, embedded=True)
    frozen = {p["id"]: dict(version=p["version"], sha256=p["sha256"])
              for p in _json(shipped["index.json"])["packages"]}
    require(isinstance(records, dict) and records.keys() == frozen.keys(), "support bundled package set mismatch")
    changed = {pid for pid, row in records.items() if row != frozen[pid]}
    require(issuers.keys() == changed, "support missing or extra independent publisher")
    if not changed:
        return
    import official_packages

    candidates = official_packages.bundled_candidates()
    for pid in changed:
        require(release.version_key(candidates[pid][0]) > release.version_key(frozen[pid]["version"]),
                "support cannot replace frozen package bytes")
        _distribution(pid, records[pid], issuers[pid], host, candidates[pid],
                      denials, openssl, directory, stamps)


def _support(snapshot, delivery, publishers, openssl, directory, stamps):
    """Check the supported set before comparing discovery or reading any public files."""
    require(isinstance(snapshot, dict) and snapshot.keys() == {
        "schema", "revision", "enabled", "pptx", "registry", "discovery", "bundled", "official", "community"
    } and type(snapshot["schema"]) is int and snapshot["schema"] == 1
        and snapshot["revision"] == delivery["revision"] and snapshot["enabled"] == delivery["enabled"],
        "support snapshot identity or scope mismatch")
    enabled = set(delivery["enabled"])
    require(snapshot["pptx"] == ("included" if "M3-2f" in enabled else "deferred"),
            "support PPTX decision conflicts with delivery")
    # Only the pinned application control can provide the host-wide denials.
    # No such field is accepted in an issuer record, signed claim or directory.
    issuers, denials = {}, None
    if publishers is not None:
        require(isinstance(publishers, dict) and publishers.keys() == {"issuers", "revocations"}
                and isinstance(publishers["issuers"], dict), "invalid host publisher controls")
        issuers = publishers["issuers"]
        denials = community_plugins.revocations(publishers["revocations"])
    bundled = snapshot["bundled"]
    _bundled(bundled, delivery["version"], issuers, denials, openssl, directory, stamps)
    official = snapshot["official"]
    require(isinstance(official, dict) and official.keys() == OFFICIAL, "support official roles incomplete")
    versions = {pid: row["version"] for pid, row in bundled.items()}
    for item in delivery["files"].values():
        if item["role"] not in OFFICIAL:
            continue
        package = official[item["role"]]
        require(isinstance(package, dict) and package.keys() == {"id", "version", "url", "sha256"}
                and package["sha256"] == item["sha256"] and package["url"] == item["url"]
                and isinstance(package["version"], str)
                and re.fullmatch(r"0\.0\.(0|[1-9][0-9]*)", package["version"]),
                "support official package source, version or digest mismatch")
        community_plugins.validate_plugin_id(package["id"], allow_official=True)
        pid = package["id"].lower()
        require(pid not in versions, "support duplicate package identity")
        versions[pid] = package["version"]

    if denials is not None:
        # A delivery URL does not identify a repository or a package issuer.
        # Only signed distributions above have both independently pinned.
        require(all(version not in denials["versions"].get(pid, ()) for pid, version in versions.items()),
                "support contains a revoked official version")

    _, frozen = legacy_snapshot.inputs()
    registry = community_plugins.committed_directory(install._small(community_plugins.BASELINE), frozen)
    entries = community_plugins.verified_entries(registry, snapshot["registry"])
    community = snapshot["community"]
    require(isinstance(community, dict) and community.keys() == {entry["id"] for entry in entries},
            "support commitments differ from the complete community directory")
    for entry in entries:
        pid, repository = community_plugins.source(entry)
        package = community[pid]
        require(pid.lower() not in versions and isinstance(package, dict)
                and package.keys() == {"version", "sha256", "github_spec"}
                and package["github_spec"] == repository and tasks.digest(package["sha256"])
                and isinstance(package["version"], str), "support community identity mismatch")
        if denials is not None:
            require(not community_plugins.revoked(denials, pid, package["version"], repository, None),
                    "support contains a revoked community version or repository")
        if entry.get("min_iris_version") is not None:
            require(release.version_key(entry["min_iris_version"]) <= release.version_key(delivery["version"]),
                    "support community package needs a newer host")
        prior = frozen["community"].get(pid)
        if prior and prior["tag"] == "v" + package["version"]:
            # Includes two immutable historical theme versions outside the Next numbering series.
            require(package["sha256"] == prior["sha256"], "support historical archive differs")
        else:
            version = release.version_key(package["version"])
            require(version[:2] == (0, 0) and (not prior or not prior["tag"].startswith("v0.0.")
                                               or version > release.version_key(prior["tag"][1:])),
                    "support community release version mismatch")

    discovery = snapshot["discovery"]
    comparison = None
    if "M3-3d" in enabled:
        require(isinstance(discovery, dict) and discovery.keys() == {"sha256", "ids"}
                and tasks.digest(discovery["sha256"]) and isinstance(discovery["ids"], list),
                "support discovery snapshot missing")
        found = set()
        for pid in discovery["ids"]:
            community_plugins.validate_plugin_id(pid)
            require(pid.lower() not in found, "support duplicate discovery identity")
            found.add(pid.lower())
        comparison = dict(found=len(found), supported_not_found=sum(pid.lower() not in found for pid in community))
    else:
        require(discovery is None, "support discovery enabled without approval")
    return dict(bundled=len(bundled), official=len(official), community=len(community), discovery=comparison)


def _official_package(path, size, expected, version):
    """Read only the bounded manifest after checking the reviewed outer bytes."""
    try:
        with install._open(path, size) as stream, zipfile.ZipFile(stream) as archive:
            require(archive.namelist().count("plugin.json") == 1
                    and archive.getinfo("plugin.json").file_size <= 512 << 10, "missing official manifest")
            plugin = _json(archive.read("plugin.json"))
        require(plugin["id"] == expected["id"] and plugin["version"] == expected["version"]
                and ("min_iris_version" not in plugin
                     or release.version_key(plugin["min_iris_version"]) <= release.version_key(version)),
                "official package identity or host requirement mismatch")
    except (OSError, ValueError, TypeError, KeyError, RuntimeError, EOFError, zipfile.BadZipFile, zlib.error) as error:
        raise Mismatch("invalid official package manifest or host requirement") from error


def _snapshot(root, names, records):
    """Bound directory enumeration and reject links, aliases, hidden extras and non-files."""
    files = {}
    for path in install._directory(root).iterdir():
        require(path.name in names, "unexpected file in capture")
        files[path.name] = install._stamp(path.lstat())
    if missing := names - files.keys():
        roles = {records[name]["role"] if name in records else "capture.json" for name in missing}
        raise Mismatch(f"missing file in {root.name} capture for " + ", ".join(sorted(roles)))
    return files


def compare_approvals(revision, digest, candidate_approval, publish_approval):
    """Compare the two private records. Authenticating the people and obtaining approval remain external."""
    def check_record(record: dict, expected_stage: str) -> None:
        require(isinstance(record, dict)
                 and set(record.keys()) == {
                     "stage", "approval_id", "commit", "candidate_sha256",
                     "performed_by", "reviewed_by", "reviewed_on",
                 }, f"malformed {expected_stage} approval record")
        require(record["stage"] == expected_stage, f"wrong approval stage: expected {expected_stage}")
        require(record["commit"] == revision, f"{expected_stage} commit mismatch")
        require(record["candidate_sha256"] == digest, f"{expected_stage} candidate digest mismatch")
        for field in ("approval_id", "performed_by", "reviewed_by"):
            value = record[field]
            require(isinstance(value, str) and APPROVAL_ID_RE.fullmatch(value) is not None,
                     f"invalid {field} in {expected_stage} approval")
        require(record["performed_by"].casefold() != record["reviewed_by"].casefold(),
                 f"self-approval forbidden in {expected_stage}")
        reviewed_on = record["reviewed_on"]
        require(isinstance(reviewed_on, str) and date.fromisoformat(reviewed_on).isoformat() == reviewed_on,
                 f"invalid review date in {expected_stage} approval")

    check_record(candidate_approval, "candidate-qualification")
    if publish_approval is not None:
        check_record(publish_approval, "release-publication")
        require(publish_approval["approval_id"].casefold() != candidate_approval["approval_id"].casefold(),
                "publish approval must not reuse candidate qualification approval ID")
        require(publish_approval["reviewed_on"] >= candidate_approval["reviewed_on"],
                "publication predates candidate qualification")
    return dict(qualification_record_matches=True, publication_record_matches=publish_approval is not None,
                release_authorized=False)


def _verify_files(folder, files, delivery, official, keys, openssl, locale):
    signed = {}
    for name, row in files.items():
        sink = io.BytesIO() if row["role"] in PAIR else None
        try:
            install._transfer(folder / name, row, sink)
        except (OSError, ValueError) as error:
            raise Mismatch(f"changed or unreadable {locale} file for {row['role']}") from error
        if sink is not None:
            signed[row["role"]] = sink.getvalue()
        if row["role"] in official:
            _official_package(folder / name, row["size"], official[row["role"]], delivery["version"])
    # The signed bytes are pinned to the reviewed artifact. The host owns feed decoding.
    require(release.sign.verify_manifest_signature(signed["manifest"], signed["signature"], keys, openssl),
            "Next manifest signature mismatch")
    try:
        check_update_fields(signed["manifest"], delivery, folder)
    except (ValueError, KeyError, TypeError, RecursionError) as error:
        raise Mismatch("signed update fields disagree with verified downloads") from error


def _compare(folder, locale, identity, delivery, official, keys, openssl):
    records = delivery["files"]
    files = {name: row for name, row in records.items()
             if row["role"] not in PAGES or row["role"].endswith("-" + locale)}
    before = _snapshot(folder, files.keys() | {"capture.json"}, files)
    raw = install._small(folder / "capture.json")
    expected = dict(identity, locale=locale, files={n: row["url"] for n, row in files.items()})
    require(install.encode(_json(raw)) == install.encode(expected), "capture identity or public addresses differ")
    _verify_files(folder, files, delivery, official, keys, openssl, locale)
    return before, sha256(raw).hexdigest()


def _control_stamps(root, inputs, publishers, publishers_sha256):
    paths = [p.absolute() for p in inputs]
    require((publishers is None) == (publishers_sha256 is None), "missing publisher input or its independent digest")
    if publishers is not None:
        paths.append(publishers.absolute())
    require(len(set(paths)) == len(paths) and all(not p.is_relative_to(root) for p in paths),
            "independent controls must be separate from public copies")
    for path in paths:
        install._local(path)
        install._directory(path.parent)
    stamps = {p: install._stamp(p.lstat()) for p in paths}
    return stamps


def _unchanged(stamps):
    require(all(install._stamp(p.lstat()) == stamp for p, stamp in stamps.items()),
            "control input changed during comparison")


def _controls(root, stamps, approved, artifact, support, next_keys, next_keys_sha256,
              revision, version, build, publishers, publishers_sha256):
    _, frozen = legacy_snapshot.inputs()
    require(re.fullmatch("[0-9a-f]{40}", revision) and revision not in {"0" * 40, frozen["player"]["commit"]}
            and approved["revision"] == revision
            and re.fullmatch(r"0\.0\.(0|[1-9][0-9]{0,4})", version) and int(version[4:]) <= 65535
            and type(build) is int and 1 <= build <= 65535, "wrong candidate revision, version or build")
    identity = dict(schema=1, revision=revision, version=version, build=build, channel="stable", legacy_notice=False)
    inventory = _json(_pinned(artifact, approved["artifact_sha256"]))
    _inventory(inventory.get("redelivery"), approved, identity)
    raw = _pinned(support, approved["support_sha256"])
    openssl = shutil.which("openssl")
    require(openssl and not Path(openssl).resolve().is_relative_to(root), "trusted OpenSSL required")
    try:
        supported = _json(raw)
        sources = _json(_pinned(publishers, publishers_sha256)) if publishers is not None else None
        scope = _support(supported, inventory["redelivery"], sources, openssl, support.absolute().parent, stamps)
    except (OSError, ValueError, TypeError, KeyError, RuntimeError, ImportError, AttributeError,
            zipfile.BadZipFile, zlib.error, subprocess.SubprocessError) as error:
        raise Mismatch("support scope is invalid or inconsistent with delivery") from error
    keys = release.sign.parse_public_keys(_pinned(next_keys, next_keys_sha256).decode("utf-8"))
    legacy = release.sign.parse_public_keys(install._small(release.sign.DEFAULT_PUBLIC_KEYS).decode("utf-8"))
    require(legacy and 0 < len(keys) <= 32 and len(set(keys)) == len(keys) and not set(keys).intersection(legacy),
            "missing, repeated or legacy Next key")
    return identity, inventory, supported["official"], scope, keys, openssl


def _staged_runtime(archive, prefix, item, files):
    # Native signing changes executable bytes and adds _CodeSignature on macOS.
    # Recheck the runtime against the delivered hashes, not the unsigned input.
    player = item["executable"]
    require(player in files and files[player]["executable"], "missing staged player")
    binaries = {player, install.pdf_paths(item)[0]}
    if item["platform"] == "windows":
        binaries.update(name for name in files if "/" not in name and name.lower().endswith(".dll"))
    with TemporaryDirectory() as temp:
        payload = Path(temp).resolve()
        for name in binaries & files.keys():
            install._check_name(name)
            target = payload / name
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(prefix + name) as source, target.open("xb") as output:
                shutil.copyfileobj(source, output, 1 << 20)
        install._check_player(payload, item, files)


def _staged_programs(root, delivery):
    """Check signed-stage identities without assuming unsigned program bytes survived signing."""
    for role, name in _packages(delivery["version"], delivery["build"]).items():
        system, arch, kind = role.split("-")
        target = system + "-" + ("x86_64" if arch == "x64" else arch)
        with install._open(root / name, install.MAX_PACKAGE) as stream:
            if kind != "zip":
                install.inspect_container(stream, target, kind)
                continue
            form = "windows-zip" if system == "windows" else "macos-app"
            base = install.identity(target, form, "stable")
            prefix = base["root"] + "/"
            binding = base["compliance"] + "/next-install.json"
            with zipfile.ZipFile(stream) as archive:
                files = program_files(archive, prefix)
                require(binding in files and files[binding]["size"] <= install.MAX_INPUT,
                        "missing staged installation policy")
                policy = _json(archive.read(prefix + binding))
                require(isinstance(policy.get("identity"), dict) and tasks.digest(policy.get("input_sha256"))
                        and policy["input_sha256"] != "0" * 64, "invalid staged installation identity")
                item = install.identity(target, form, "stable", open_with=policy["identity"].get("open_with", ()))
                metadata = dict(schema=1, identity=item, version=delivery["version"],
                                build=delivery["build"], commit=delivery["revision"])
                generated, _ = install.generated(metadata, policy["input_sha256"], install._small)
                require(all(files.get(name) == install.record(*data) for name, data in generated.items()),
                        "staged ZIP has a different identity")
                _staged_runtime(archive, prefix, item, files)


def verify_staged(*, record, artifact, support, files, runs, jobs, next_keys, next_keys_sha256, version, build,
                  publishers=None, publishers_sha256=None, qualification=None, publication=None):
    """Verify private inputs before drafting M5-1e, M5-2a or M5-2b. No signatures or receipts are created."""
    stage = record["task"]
    require(stage in tasks.CANDIDATE[:-1], "expected a staged delivery phase")
    tasks.check_receipt(stage, dict(scope="发行", required_checks=["local", "ci", *tasks.CHECKS["发行"]]), record)
    revision = record["revision"]
    root = install._directory(files)
    inputs = [artifact, support, next_keys, runs, jobs]
    if stage == "M5-2b":
        require(qualification and publication, "missing independent qualification or publication record")
        inputs.extend((qualification, publication))
    else:
        require(qualification is None and publication is None, "only the delivery phase compares publication records")
    stamps = _control_stamps(root, inputs, publishers, publishers_sha256)
    _, inventory, official, _, keys, openssl = _controls(
        root, stamps, record, artifact, support, next_keys, next_keys_sha256,
        revision, version, build, publishers, publishers_sha256)
    checks = inventory.get("next_checks")
    require(isinstance(checks, dict), "missing push Checks identity in the private artifact inventory")
    gate = runpy.run_path(str(Path(__file__).with_name("check-release-gate.py")))
    expected = gate["next_snapshot"](_json(install._small(runs)), _json(install._small(jobs)),
                                     checks.get("run_id"), revision)
    require(install.encode(expected) == install.encode(checks), "push Checks differ from the candidate")
    if stage == "M5-2b":
        publish = _json(install._small(publication))
        compare_approvals(revision, record["artifact_sha256"], _json(install._small(qualification)), publish)
        require(publish["reviewed_on"] <= record["reviewed_on"], "delivery receipt predates publication")
    delivery = inventory["redelivery"]
    records = delivery["files"]
    before = _snapshot(root, records.keys(), records)
    _verify_files(root, records, delivery, official, keys, openssl, "staged")
    try:
        _staged_programs(root, delivery)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, EOFError, RuntimeError,
            zipfile.BadZipFile, zlib.error) as error:
        raise Mismatch("staged programs differ from the reviewed identity") from error
    require(_snapshot(root, records.keys(), records) == before, "delivery files changed during comparison")
    _unchanged(stamps)


def compare(*, receipt, receipt_sha256, artifact, support, captures, next_keys, next_keys_sha256,
            revision, version, build, publishers=None, publishers_sha256=None):
    """Read-only comparison. No inferred credentials, candidate generation or receipt writing."""
    root = install._directory(captures)
    stamps = _control_stamps(root, [receipt, artifact, support, next_keys], publishers, publishers_sha256)
    approved = _json(_pinned(receipt, receipt_sha256))
    tasks.check_receipt("M5-2b", dict(scope="发行", required_checks=["local", "ci", *tasks.CHECKS["发行"]]), approved)
    identity, inventory, official, scope, keys, openssl = _controls(
        root, stamps, approved, artifact, support, next_keys, next_keys_sha256,
        revision, version, build, publishers, publishers_sha256)
    files = inventory["redelivery"]["files"]
    observed = {}
    for locale in LANGUAGES:
        observed[locale] = _compare(root / locale, locale, identity, inventory["redelivery"],
                                    official, keys, openssl)
    require(all(p.name in LANGUAGES for p in root.iterdir()), "unexpected capture directories")
    for locale, (before, _) in observed.items():
        require(_snapshot(root / locale, before.keys(), files) == before, "capture changed during comparison")
    _unchanged(stamps)
    return dict(mode="offline-comparison", revision=revision, version=version, build=build, channel="stable",
                receipt_sha256=receipt_sha256, packages=len(tasks.RELEASE_FILES),
                inventory_sha256=approved["artifact_sha256"], support_sha256=approved["support_sha256"],
                next_keys_sha256=next_keys_sha256, publishers_sha256=publishers_sha256, support=scope,
                files_per_locale={k: len(v[0]) - 1 for k, v in observed.items()},
                capture_sha256={k: v[1] for k, v in observed.items()},
                release_eligible=False, public_fetch_verified=False, manual_review_required=True,
                history_audited=False, asset_fields_checked=True, feed_decoded=False, installation_verified=False)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter,
                                     allow_abbrev=False)
    for name in ("receipt", "artifact", "support", "captures", "next-keys"):
        parser.add_argument("--" + name, required=True, type=Path)
    for name in ("receipt-sha256", "next-keys-sha256", "revision", "version"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--build", required=True, type=int)
    parser.add_argument("--publishers", type=Path)
    parser.add_argument("--publishers-sha256")
    args = parser.parse_args(argv)
    try:
        result = compare(**vars(args))
    except Mismatch as error:
        print(f"Comparison stopped: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError, TypeError, RecursionError, OverflowError, subprocess.SubprocessError):
        print("Comparison stopped: invalid controls, capture or verification tool", file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
