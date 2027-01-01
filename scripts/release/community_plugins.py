"""Check the public directory and release archives with the staged Iris binary."""
import argparse
from contextlib import contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import legacy_snapshot
from run_evidence import parse_evidence_json

REGISTRY = "https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json"
BASELINE = Path(__file__).resolve().parents[2] / "examples/registry.json"
REGISTRY_LIMIT = 512 << 10
SUMS_LIMIT = 64 << 10
author = runpy.run_path(str(legacy_snapshot.ROOT / "scripts/iris-plugin.py"))
validate_plugin_id = author["validate_plugin_id"]
# The local catalog rejects unknown fields. A new trust decision or an
# incomplete discovery snapshot must not be silently treated as schema 2.
REGISTRY_FIELDS = {"schema_version", "updated_at", "entries"}
ENTRY_FIELDS = {"id", "name", "name_en", "summary", "summary_en", "kind", "github_spec", "author", "tags",
                "homepage", "min_iris_version", "api_version", "permissions_hint", "dependencies"}


class SourceChanged(ValueError):
    def __init__(self, plugin_id):
        self.plugin_id = plugin_id
        super().__init__(f"{plugin_id}: source changed, requires independent handoff review")


def fetch(url, limit):
    return subprocess.run(
        ["curl", "-q", "-fsSL", "--proto", "=https", "--max-time", "60",
         "--retry", "2", "--max-filesize", str(limit), url],
        check=True, stdout=subprocess.PIPE, timeout=200,
    ).stdout


def version(value):
    parts = author["_strict_version"](value)
    if parts is None:
        raise ValueError(f"Invalid version {value!r}")
    return parts


def same_json(left, right):
    # Preserve JSON types in nested contracts. Python compares True, 1 and 1.0 as equal.
    return json.dumps(left, sort_keys=True, allow_nan=False) == json.dumps(right, sort_keys=True, allow_nan=False)


def repository(repo):
    # Same unpinned owner/repository syntax as iris-plugin-host's local catalog.
    owner, _, name = repo.partition("/") if isinstance(repo, str) else ("", "", "")
    if (not re.fullmatch(r"[A-Za-z0-9-]{1,39}", owner) or "--" in owner or owner.startswith("-")
            or owner.endswith("-") or not re.fullmatch(r"[A-Za-z0-9_.-]{1,100}", name)
            or name in (".", "..") or name.lower().endswith(".git")):
        raise ValueError("Invalid GitHub repository")
    return repo


def source(entry):
    try:
        pid, repo = entry["id"], entry["github_spec"]
    except (KeyError, TypeError) as error:
        raise ValueError("Registry entry is missing required id/github_spec") from error
    validate_plugin_id(pid)
    return pid, repository(repo)


class InvalidEntry(ValueError):
    pass


class CheckerUnavailable(OSError):
    pass


def cli_arguments(parser):
    parser.add_argument("--cli", type=Path, help="absolute path to a trusted local iris-cli for new executable packages")
    parser.add_argument("--cli-sha256", help="independently verified SHA-256 of that executable")


@contextmanager
def static_cli(args):
    """Only run a private copy of the operator's pinned tool, never a path from a capture."""
    if args.cli is None and args.cli_sha256 is None:
        yield None
        return
    from release import next_install
    path = args.cli
    if path is None or not path.is_absolute() or not re.fullmatch(r"[a-f0-9]{64}", args.cli_sha256 or ""):
        raise CheckerUnavailable("invalid_cli")
    next_install._local(path)
    size = path.lstat().st_size
    if not 0 < size <= 128 << 20 or not os.access(path, os.X_OK):
        raise CheckerUnavailable("invalid_cli")
    with tempfile.TemporaryDirectory() as tmp:
        cli = Path(tmp).absolute() / ("iris-cli.exe" if os.name == "nt" else "iris-cli")
        with cli.open("xb") as output:
            next_install._transfer(path, dict(size=size, sha256=args.cli_sha256), output)
        if os.name != "nt":
            cli.chmod(0o500)
        yield cli


def checked_executable(data, cli):
    if cli is None:
        raise CheckerUnavailable("static_checker_required")
    checksum = hashlib.sha256(data).hexdigest()
    with staged_archive(cli.parent, "candidate.irisplugin", data) as archive:
        result = subprocess.run([str(cli), "check", "--sha256", checksum, archive.name], cwd=archive.parent,
                                capture_output=True, timeout=30, stdin=subprocess.DEVNULL)
    try:
        report = parse_evidence_json(result.stdout)
    except (ValueError, RecursionError) as error:
        raise CheckerUnavailable("invalid_static_check") from error
    if not isinstance(report, dict) or report.get("runtime_executed") is not False:
        raise CheckerUnavailable("invalid_static_check")
    if result.returncode == 1 and report.get("ok") is False and report.get("diagnostics"):
        raise InvalidEntry("Rejected executable archive")
    if result.returncode:
        raise CheckerUnavailable("invalid_static_check")
    manifest, _ = legacy_snapshot.archive_manifest(data)
    if manifest["entry"] not in ("plugin.js", "plugin.wasm") or not author["compatible_api"](manifest["api_version"]):
        raise InvalidEntry("Invalid executable manifest")
    script = manifest["entry"] == "plugin.js"
    expected = dict(ok=True, scope="local_v2_archive", digest_matched=True, sha256=checksum, size=len(data),
                    api_version=author["PLUGIN_API_VERSION"], diagnostics=[], verification="UNVERIFIED",
                    id=manifest["id"], version=manifest["version"], minimum_api=manifest["api_version"],
                    permissions=manifest.get("permissions", []), grants=[], publishable=False, signed=False,
                    wasm_check="no_entry" if script else "sections_imports_exports")
    if script:
        expected.update(entry="plugin.js", script_check="compiled_ast_sandbox")
    if not all(same_json(report.get(k), v) for k, v in expected.items()):
        raise CheckerUnavailable("invalid_static_check")
    return manifest


def checked_manifest(data, *, official=False, frozen=None, cli=None):
    """Freeze historical contracts. New executable entries require the static CLI."""
    if len(data) > author["PACKAGE_LIMIT"]:
        raise ValueError("Archive exceeds package limit")
    if not official and not (frozen and frozen["sha256"] == hashlib.sha256(data).hexdigest()):
        with zipfile.ZipFile(io.BytesIO(data)) as package:
            if {"plugin.js", "plugin.wasm"}.intersection(package.namelist()):
                return checked_executable(data, cli)
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp) / "sample.irisplugin"
        archive.write_bytes(data)
        parts = author["extract_archive_safely"](archive, Path(tmp) / "contents")
    manifest = parse_evidence_json(parts["plugin.json"])
    if not isinstance(manifest, dict) or not author["compatible_api"](manifest.get("api_version")):
        raise ValueError("incompatible plugin API")
    author["validate_manifest"](manifest, allow_official=official)
    if bool(manifest.get("entry")) != ("plugin.wasm" in parts):
        raise InvalidEntry("Unexpected archive entry point")
    return manifest


def revocations(*records):
    """Merge independently authenticated denials in the host Revocations shape."""
    result = dict(publishers=[], repositories=[], versions={})
    for record in records:
        if (not isinstance(record, dict) or record.keys() != result.keys()
                or not isinstance(record["versions"], dict)):
            raise ValueError("Invalid revocation record")
        for key in ("publishers", "repositories"):
            if not isinstance(record[key], list):
                raise ValueError("Invalid revocation scope")
            for item in record[key]:
                if (not isinstance(item, str) or not item.strip() or item != item.strip()
                        or len(item.encode()) > 512 or author["_has_disallowed_single_line_char"](item)
                        or (key == "repositories" and item.lower() != item)):
                    raise ValueError("Invalid revocation identity")
            result[key] = sorted(set(result[key]).union(record[key]))
        for pid, versions in record["versions"].items():
            validate_plugin_id(pid, allow_official=True)
            if pid.lower() != pid or not isinstance(versions, list) or not versions:
                raise ValueError("Invalid revoked package")
            for item in versions:
                version(item)
            result["versions"][pid] = sorted(set(result["versions"].get(pid, [])).union(versions))
    return result


def revoked(denials, pid, release, repo, publisher):
    return (publisher in denials["publishers"] or repo.lower() in denials["repositories"]
            or release in denials["versions"].get(pid.lower(), ()))


def release_asset(pid, sums, *, frozen=None):
    """Match the local catalog's single version plus optional identical alias."""
    if len(sums) > SUMS_LIMIT:
        raise ValueError(f"{pid}: oversized SHA256SUMS")
    selected = alias = None
    for line in sums.decode().split("\n"):
        line = line.removesuffix("\r")
        if not line:
            continue
        match = re.fullmatch(r"(\S+)[ \t]+\*?([^\r\n]+)", line)
        if not match:
            raise ValueError(f"{pid}: malformed SHA256SUMS")
        digest, name = match.groups()
        if not name.endswith(".irisplugin"):
            continue
        stem = name.removesuffix(".irisplugin")
        candidate, _, number = stem.rpartition("-v")
        target = candidate == pid and "0" <= number[:1] <= "9"
        if stem != pid and not target:
            continue
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise ValueError(f"{pid}: invalid SHA256SUMS digest")
        if target:
            if selected is not None:
                raise ValueError(f"{pid}: multiple versions in SHA256SUMS")
            version(number)
            selected = digest, name, number
        elif alias is not None:
            raise ValueError(f"{pid}: repeated alias in SHA256SUMS")
        else:
            alias = digest
    if selected is None or alias not in (None, selected[0]):
        raise ValueError(f"{pid}: missing or ambiguous release in SHA256SUMS")
    if frozen is not None:
        digest, _, release = selected
        tag = frozen["tag"]
        if not isinstance(tag, str) or not tag.startswith("v"):
            raise ValueError(f"{pid}: invalid frozen release tag")
        if version(release) < version(tag[1:]):
            raise ValueError(f"{pid}: latest release v{release} older than frozen {tag}")
        if tag == f"v{release}" and (
                digest != frozen["sha256"] or hashlib.sha256(sums).hexdigest() != frozen["sums_sha256"]):
            raise ValueError(f"{pid}: checksum or SHA256SUMS differs from the frozen release for v{release}")
    return selected


@contextmanager
def staged_archive(directory, name, data):
    """Keep checks separate from a caller's cached versions, even on rejection."""
    if Path(name).name != name or not name.endswith(".irisplugin"):
        raise ValueError("Invalid staging filename")
    with tempfile.TemporaryDirectory(dir=directory, prefix="iris-community-") as tmp:
        archive = Path(tmp) / name
        with archive.open("xb") as stream:
            stream.write(data)
        yield archive


def check_entry(entry, binary, host_version, directory, *, frozen=None):
    pid, repo = source(entry)
    api_version = entry.get("api_version")
    if not isinstance(api_version, str):
        raise ValueError(f"{pid}: registry entry must declare api_version")
    version(api_version)
    min_iris_version = entry.get("min_iris_version")
    if min_iris_version is None:
        min_iris_version = "0.0.0"
    if not isinstance(min_iris_version, str):
        raise ValueError(f"{pid}: invalid min_iris_version")
    try:
        requires_newer_iris = version(min_iris_version) > version(host_version)
    except ValueError as error:
        raise ValueError(f"{pid}: invalid min_iris_version {min_iris_version!r}") from error
    if requires_newer_iris:
        raise ValueError(f"{pid} requires a newer Iris")
    base = f"https://github.com/{repo}/releases/latest/download"
    sums = fetch(f"{base}/SHA256SUMS", SUMS_LIMIT)
    digest, name, release = release_asset(pid, sums, frozen=frozen)
    original = frozen is not None and frozen["tag"] == f"v{release}"
    data = fetch(f"{base}/{name}", 64 << 20)
    if original and len(data) != frozen["size"]:
        raise ValueError(f"{pid}: archive size differs from the frozen release for v{release}")
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"{pid}: SHA256SUMS mismatch")
    with staged_archive(directory, name, data) as archive:
        result = subprocess.run([str(binary), "--check-plugin-archive", str(archive)],
                                stdout=subprocess.PIPE, timeout=90)
    report = parse_evidence_json(result.stdout)
    if result.returncode or report["ok"] is not True or (report["plugin_id"], report["version"]) != (pid, release):
        raise ValueError(f"{pid}: host rejected release or identity mismatch: {report!r}")
    manifest, _ = legacy_snapshot.archive_manifest(data)
    if manifest.get("api_version") != api_version:
        raise ValueError(f"{pid}: registry and archive API differ")
    if not same_json(manifest.get("dependencies", []), entry.get("dependencies", [])):
        raise ValueError(f"{pid}: registry and archive dependencies differ")
    print(f"{pid} {release} API {api_version} -> {report['api_version']} OK", flush=True)


def directory_entries(directory, *, schemas):
    if (not isinstance(directory, dict) or directory.keys() - REGISTRY_FIELDS
            or type(directory.get("schema_version")) is not int or directory["schema_version"] not in schemas):
        raise ValueError("Invalid registry schema")
    entries = directory.get("entries")
    if not isinstance(entries, list) or not 1 <= len(entries) <= 256:
        raise ValueError("Empty or invalid candidate registry")
    ids = set()
    for entry in entries:
        if not isinstance(entry, dict) or entry.keys() - ENTRY_FIELDS or not isinstance(entry.get("id"), str):
            raise ValueError("Invalid registry entry or missing id")
        key = entry["id"].lower()
        if key in ids:
            raise ValueError(f"Duplicate registry entry: {key}")
        ids.add(key)
    return entries


def committed_directory(raw, pins):
    """Require continuity before consulting any mutable author release URL."""
    if len(raw) > REGISTRY_LIMIT:
        raise ValueError("Oversized candidate registry")
    candidate = parse_evidence_json(raw)
    staged = dict(source(entry) for entry in directory_entries(candidate, schemas=(2,)))
    missing = pins["community"].keys() - staged.keys()
    if not pins["community"] or missing:
        raise ValueError(f"Missing frozen community packages: {sorted(missing)}")

    # The unchanged copy works in shallow and source-only checkouts. If it
    # changes, recover the original offline from the frozen commit, never HEAD.
    prior = staged
    if hashlib.sha256(raw).hexdigest() != pins["registry_sha256"]:
        raw = legacy_snapshot.git(legacy_snapshot.ROOT, "cat-file", "blob",
                                  f'{pins["player"]["commit"]}:examples/registry.json', optional=True)
        if not raw or hashlib.sha256(raw).hexdigest() != pins["registry_sha256"]:
            raise ValueError("Missing or altered frozen registry, cannot verify repository continuity")
        prior = dict(source(entry) for entry in directory_entries(parse_evidence_json(raw), schemas=(2,)))
    if prior.keys() != pins["community"].keys():
        raise ValueError("Community pins differ from the frozen registry")
    for pid, repo in prior.items():
        if staged[pid].lower() != repo.lower():
            raise SourceChanged(pid)
    return candidate


def verified_entries(candidate, live):
    """Test the staged schema and every live package before changing Discover."""
    entries = directory_entries(candidate, schemas=(2,))
    if not same_json(directory_entries(live, schemas=(1, 2)), entries):
        raise ValueError("Candidate entries must match the entire live community directory")
    return entries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    _, pins = legacy_snapshot.inputs()
    frozen = pins["community"]
    candidate = committed_directory(BASELINE.read_bytes(), pins)
    entries = verified_entries(candidate, parse_evidence_json(fetch(REGISTRY, REGISTRY_LIMIT)))
    with tempfile.TemporaryDirectory() as tmp:
        for entry in entries:
            check_entry(entry, args.binary.resolve(), args.version, Path(tmp), frozen=frozen.get(entry["id"]))


if __name__ == "__main__":
    main()
