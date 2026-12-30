#!/usr/bin/env python3
"""Build and verify an isolated 7-artifact Iris Next candidate manifest offline.

This pipeline never touches legacy `latest.json` or `latest.json.sig`, keeps the
legacy upgrade prompt disabled, mints no signing keys or tags, and always emits
`release_authorized: false`. Candidate qualification is strictly separated from
independent publication approval (M5-1f / M5-1g / M5-1d / M5-2b prep).
"""

from __future__ import annotations

import argparse
from datetime import date
import hashlib
import json
from pathlib import Path
import re
import runpy
import shutil
import sys

sys.dont_write_bytecode = True

RELEASE_DIR = Path(__file__).resolve().parent
SCRIPTS_DIR = RELEASE_DIR.parent
sys.path[:0] = [str(RELEASE_DIR), str(SCRIPTS_DIR)]

import iris_tasks
import next_install as install
import publish_release as release
import redelivery
from run_evidence import COMMIT, DIGEST, parse_evidence_json

GATE = runpy.run_path(str(RELEASE_DIR / "check-release-gate.py"))
PREVIEW_CHECKS = runpy.run_path(str(SCRIPTS_DIR / "preview-next-checks.py"))

SCHEMA = 2
CHANNEL = "next-candidate"
MANIFEST_FILENAME = "next-candidate.json"
SUMS_FILENAME = "SHA256SUMS"
FORBIDDEN_LEGACY_NAMES = frozenset({"latest.json", "latest.json.sig"})
REQUIRED_DESKTOP_ROLES = frozenset(iris_tasks.RELEASE_FILES)
REQUIRED_SOURCE_ROLES = frozenset({"iris-source", "rust-source", "media-source"})
VERSION_RE = re.compile(r"0\.0\.(0|[1-9][0-9]{0,4})")
APPROVAL_ID_RE = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}")

MANIFEST_FIELDS = frozenset({
    "schema",
    "channel",
    "version",
    "build",
    "commit",
    "repository",
    "tag",
    "legacy_latest_untouched",
    "legacy_upgrade_prompt",
    "release_authorized",
    "candidate_qualified",
    "publish_approval_separate",
    "checks",
    "coverage_sha256",
    "artifacts",
    "sources",
    "deltas",
    "sha256sums_file",
    "sha256sums_sha256",
})


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def _sha256_file(path: Path) -> tuple[int, str]:
    _require(not path.is_symlink() and path.is_file(), f"expected regular file: {path.name}")
    size = path.stat().st_size
    _require(0 < size <= install.MAX_PACKAGE, f"invalid file size for {path.name}")
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return size, digest


def _check_safe_filename(name: str) -> None:
    _require(isinstance(name, str) and "/" not in name and "\\" not in name, f"unsafe filename: {name!r}")
    _require(name.casefold() not in FORBIDDEN_LEGACY_NAMES, f"refusing legacy filename collision: {name}")
    install._check_name(name)
    _require(redelivery._segment(name), f"invalid filename segment: {name}")


def _validate_identity(version: str, build: int, commit: str, repository: str, tag: str) -> str:
    _require(isinstance(version, str) and VERSION_RE.fullmatch(version) is not None
             and int(version[4:]) <= 65535, f"version must stay within 0.0.x cap: {version!r}")
    _require(type(build) is int and 1 <= build <= 65535, f"invalid build number: {build!r}")
    _require(isinstance(commit, str) and COMMIT.fullmatch(commit) is not None and commit != "0" * 40,
             f"invalid commit SHA: {commit!r}")
    _require(isinstance(repository, str) and repository.count("/") == 1
             and all(redelivery._segment(part) for part in repository.split("/"))
             and repository.casefold() != "alpenl/iris",
             f"Next candidate must use a separate repository, not Alpenl/iris: {repository!r}")
    _require(isinstance(tag, str) and redelivery._segment(tag)
             and not {"latest", "dev", "preview"}.intersection(re.split(r"[._-]", tag.lower())),
             f"invalid candidate tag: {tag!r}")
    versions = re.findall(r"(?:^|[-_.])v?([0-9]+\.[0-9]+\.[0-9]+)(?=$|[-_.])", tag.lower())
    _require(all(found == version for found in versions), "tag version differs from candidate version")
    return f"https://github.com/{repository}/releases/download/{tag}/"


def _verify_next_checks(runs_snapshot: dict, jobs_snapshot: dict, run_id: int, commit: str) -> dict:
    attempt = PREVIEW_CHECKS["latest_attempt"](runs_snapshot, run_id, commit)
    preview_errors = PREVIEW_CHECKS["check_jobs"](jobs_snapshot, run_id, attempt, commit)
    _require(not preview_errors, "Next preview checks failed: " + "; ".join(preview_errors))
    passed, reason = GATE["next_jobs_verdict"](jobs_snapshot, attempt, run_id=run_id, sha=commit)
    _require(passed, "Next qualification gate failed: " + reason)
    return {
        "run_id": run_id,
        "run_attempt": attempt,
        "head_sha": commit,
        "snapshot_consistent": True,
    }


def _scan_directory(directory: Path) -> dict[str, Path]:
    _require(not directory.is_symlink() and directory.is_dir(), "expected a real candidate directory")
    resolved = directory.resolve()
    entries: dict[str, Path] = {}
    seen_folded: set[str] = set()
    for child in sorted(resolved.iterdir(), key=lambda p: p.name):
        name = child.name
        _require(not child.is_symlink() and child.is_file(), f"unexpected non-file or symlink in candidate dir: {name}")
        _require(name.casefold() not in FORBIDDEN_LEGACY_NAMES, f"refusing legacy manifest collision in candidate dir: {name}")
        folded = name.casefold()
        _require(folded not in seen_folded, f"case-colliding file in candidate dir: {name}")
        seen_folded.add(folded)
        entries[name] = child
    return entries


def _validate_delta_meta(delta: dict, version: str, artifacts: dict[str, dict], seen_platforms: set[str]) -> None:
    allowed_keys = {
        "name", "url", "size", "sha256", "platform", "from_version",
        "target_kind", "target_tree_sha256", "full_size", "inno_compatible",
    }
    _require(isinstance(delta, dict) and set(delta.keys()) <= allowed_keys, "unexpected delta metadata field")
    platform = delta.get("platform")
    from_version = delta.get("from_version")
    _require(platform in release.PLATFORMS and platform not in seen_platforms, f"invalid or duplicate delta platform: {platform!r}")
    seen_platforms.add(platform)
    _require(isinstance(from_version, str) and VERSION_RE.fullmatch(from_version) is not None
             and release.version_key(from_version) < release.version_key(version),
             f"invalid delta from_version: {from_version!r}")
    windows = platform == "windows-x86_64"
    zip_role = platform.replace("x86_64", "x64") + "-zip"
    full_size = artifacts[zip_role]["size"]
    if windows:
        full_size = min(full_size, artifacts["windows-x64-installer"]["size"])
    expected_kind = "windows_dir" if windows else "mac_app_zip"
    tree = delta.get("target_tree_sha256")
    inno_compat = delta.get("inno_compatible", False)
    _require(delta.get("target_kind") == expected_kind, f"invalid delta target_kind for {platform}")
    _require(isinstance(tree, str) and DIGEST.fullmatch(tree) is not None, "invalid delta target_tree_sha256")
    _require(type(inno_compat) is bool and (windows or not inno_compat), "invalid inno_compatible flag")
    _require(delta["name"].endswith(f"-{from_version}-to-{version}-{platform}.delta.zip"),
             f"delta filename mismatch: {delta['name']}")
    if "full_size" in delta:
        _require(type(delta["full_size"]) is int and delta["full_size"] == full_size, "delta full_size mismatch")
    _require(delta["size"] < full_size, "delta archive must be smaller than full download")


def _format_sha256sums(entries: dict[str, str]) -> str:
    return "".join(f"{entries[name]}  {name}\n" for name in sorted(entries))


def _parse_sha256sums(text: str) -> dict[str, str]:
    parsed: dict[str, str] = {}
    for line in text.splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([^\s/\\]+)", line)
        _require(match is not None, f"malformed SHA256SUMS line: {line!r}")
        digest, name = match.groups()
        _check_safe_filename(name)
        _require(name not in parsed, f"duplicate entry in SHA256SUMS: {name}")
        parsed[name] = digest
    _require(bool(parsed), "SHA256SUMS is empty")
    return parsed


def build_candidate(
    directory: Path,
    *,
    version: str,
    build: int,
    commit: str,
    repository: str,
    tag: str,
    runs_snapshot: dict,
    jobs_snapshot: dict,
    run_id: int,
    coverage_sha256: str,
    source_files: dict[str, str],
    deltas: list[dict] | None = None,
    manifest_output: Path | None = None,
) -> dict:
    """Build `SHA256SUMS` and `next-candidate.json` over an exact 7-artifact directory."""
    prefix = _validate_identity(version, build, commit, repository, tag)
    _require(isinstance(coverage_sha256, str) and DIGEST.fullmatch(coverage_sha256) is not None,
             "expected 64-hex coverage_sha256")
    checks_summary = _verify_next_checks(runs_snapshot, jobs_snapshot, run_id, commit)

    entries = _scan_directory(directory)
    expected_desktop = redelivery._packages(version, build)
    _require(set(expected_desktop.keys()) == REQUIRED_DESKTOP_ROLES, "desktop package matrix mismatch")

    artifacts: dict[str, dict] = {}
    seen_digests: set[str] = set()
    summed: dict[str, str] = {}

    for role in sorted(REQUIRED_DESKTOP_ROLES):
        name = expected_desktop[role]
        _check_safe_filename(name)
        _require(name in entries, f"missing required desktop artifact ({role}): {name}")
        size, digest = _sha256_file(entries[name])
        if not role.endswith("-dmg"):
            _require(size <= 256 << 20, f"oversized update archive: {name}")
        _require(digest not in seen_digests, f"duplicate artifact digest across roles: {name}")
        seen_digests.add(digest)
        url = prefix + name
        _require(redelivery._public(url), f"invalid artifact URL: {url}")
        artifacts[role] = {"name": name, "size": size, "sha256": digest, "url": url}
        summed[name] = digest

    _require(isinstance(source_files, dict) and set(source_files.keys()) == REQUIRED_SOURCE_ROLES,
             f"expected exact source receipt roles: {sorted(REQUIRED_SOURCE_ROLES)}")
    sources: dict[str, dict] = {}
    for role in sorted(REQUIRED_SOURCE_ROLES):
        name = source_files[role]
        _check_safe_filename(name)
        _require(name in entries and name not in summed, f"missing or colliding source archive ({role}): {name}")
        size, digest = _sha256_file(entries[name])
        url = prefix + name
        _require(redelivery._public(url), f"invalid source URL: {url}")
        sources[role] = {"name": name, "size": size, "sha256": digest, "url": url}
        summed[name] = digest

    delta_records: list[dict] = []
    seen_delta_platforms: set[str] = set()
    for raw_delta in deltas or ():
        _require(isinstance(raw_delta, dict) and isinstance(raw_delta.get("name"), str), "invalid delta input")
        name = raw_delta["name"]
        _check_safe_filename(name)
        _require(name in entries and name not in summed, f"missing or colliding delta archive: {name}")
        size, digest = _sha256_file(entries[name])
        url = prefix + name
        _require(redelivery._public(url), f"invalid delta URL: {url}")
        record = dict(raw_delta, name=name, size=size, sha256=digest, url=url)
        _validate_delta_meta(record, version, artifacts, seen_delta_platforms)
        delta_records.append(record)
        summed[name] = digest

    # Ensure no stray/unapproved files exist in the staging directory.
    allowed_existing = set(summed.keys()) | {SUMS_FILENAME, MANIFEST_FILENAME}
    extras = sorted(set(entries.keys()) - allowed_existing)
    _require(not extras, f"unexpected unapproved files in candidate directory: {extras}")

    sums_text = _format_sha256sums(summed)
    sums_path = directory.resolve() / SUMS_FILENAME
    sums_path.write_text(sums_text, encoding="utf-8", newline="\n")
    sums_sha256 = hashlib.sha256(sums_text.encode("utf-8")).hexdigest()

    document = {
        "schema": SCHEMA,
        "channel": CHANNEL,
        "version": version,
        "build": build,
        "commit": commit,
        "repository": repository,
        "tag": tag,
        "legacy_latest_untouched": True,
        "legacy_upgrade_prompt": "disabled",
        "release_authorized": False,
        "candidate_qualified": True,
        "publish_approval_separate": True,
        "checks": checks_summary,
        "coverage_sha256": coverage_sha256,
        "artifacts": artifacts,
        "sources": sources,
        "deltas": delta_records,
        "sha256sums_file": SUMS_FILENAME,
        "sha256sums_sha256": sums_sha256,
    }
    target = (directory.resolve() / MANIFEST_FILENAME) if manifest_output is None else Path(manifest_output)
    _require(target.name.casefold() not in FORBIDDEN_LEGACY_NAMES, "refusing to write legacy latest manifest")
    target.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
    return document


def verify_candidate(
    directory: Path,
    manifest_path: Path,
    *,
    runs_snapshot: dict,
    jobs_snapshot: dict,
    expected_commit: str | None = None,
    expected_coverage_sha256: str | None = None,
) -> dict:
    """Independently verify `next-candidate.json`, `SHA256SUMS`, all 7 artifacts, and Next checks."""
    _require(not manifest_path.is_symlink() and manifest_path.is_file(), "candidate manifest missing")
    _require(manifest_path.name.casefold() not in FORBIDDEN_LEGACY_NAMES, "refusing legacy latest manifest")
    raw = manifest_path.read_bytes()
    _require(0 < len(raw) <= install.MAX_INPUT, "candidate manifest exceeds size limit")
    doc = parse_evidence_json(raw.decode("utf-8"))
    _require(isinstance(doc, dict) and set(doc.keys()) == MANIFEST_FIELDS, "invalid or unexpected candidate manifest fields")
    _require(type(doc["schema"]) is int and doc["schema"] == SCHEMA, f"unsupported candidate schema: {doc['schema']!r}")
    _require(doc["channel"] == CHANNEL, f"unexpected candidate channel: {doc['channel']!r}")
    _require(doc["legacy_latest_untouched"] is True, "legacy_latest_untouched must remain true")
    _require(doc["legacy_upgrade_prompt"] == "disabled", "legacy_upgrade_prompt must remain disabled")
    _require(doc["release_authorized"] is False, "candidate manifest must never set release_authorized=true")
    _require(doc["candidate_qualified"] is True, "candidate_qualified must be true")
    _require(doc["publish_approval_separate"] is True, "publish_approval_separate must remain true")

    version, build, commit = doc["version"], doc["build"], doc["commit"]
    repository, tag = doc["repository"], doc["tag"]
    prefix = _validate_identity(version, build, commit, repository, tag)
    if expected_commit is not None:
        _require(commit == expected_commit, "candidate commit mismatch")

    coverage_sha256 = doc["coverage_sha256"]
    _require(isinstance(coverage_sha256, str) and DIGEST.fullmatch(coverage_sha256) is not None,
             "invalid coverage_sha256 in candidate manifest")
    if expected_coverage_sha256 is not None:
        _require(coverage_sha256 == expected_coverage_sha256, "candidate coverage_sha256 mismatch")

    checks = doc["checks"]
    _require(isinstance(checks, dict)
             and set(checks.keys()) == {"run_id", "run_attempt", "head_sha", "snapshot_consistent"}
             and type(checks["run_id"]) is int and checks["run_id"] > 0
             and type(checks["run_attempt"]) is int and checks["run_attempt"] > 0
             and checks["head_sha"] == commit and checks["snapshot_consistent"] is True,
             "invalid checks binding in candidate manifest")
    verified_checks = _verify_next_checks(runs_snapshot, jobs_snapshot, checks["run_id"], commit)
    _require(verified_checks == checks, "candidate checks summary does not match snapshots")

    entries = _scan_directory(directory)
    expected_desktop = redelivery._packages(version, build)
    artifacts = doc["artifacts"]
    _require(isinstance(artifacts, dict) and set(artifacts.keys()) == REQUIRED_DESKTOP_ROLES,
             "candidate manifest must declare the exact 7 desktop roles")

    expected_sums: dict[str, str] = {}
    seen_desktop_digests: set[str] = set()
    for role in sorted(REQUIRED_DESKTOP_ROLES):
        row = artifacts[role]
        _require(isinstance(row, dict) and set(row.keys()) == {"name", "size", "sha256", "url"},
                 f"invalid artifact record for {role}")
        name = row["name"]
        _check_safe_filename(name)
        _require(name == expected_desktop[role], f"wrong artifact filename for {role}: {name}")
        _require(name in entries, f"missing desktop artifact on disk ({role}): {name}")
        size, digest = _sha256_file(entries[name])
        _require(row["size"] == size and row["sha256"] == digest, f"artifact fingerprint mismatch on disk: {name}")
        _require(row["url"] == prefix + name and redelivery._public(row["url"]), f"artifact URL mismatch: {name}")
        if not role.endswith("-dmg"):
            _require(size <= 256 << 20, f"oversized update archive: {name}")
        _require(digest not in seen_desktop_digests, f"duplicate desktop artifact digest: {name}")
        seen_desktop_digests.add(digest)
        expected_sums[name] = digest

    sources = doc["sources"]
    _require(isinstance(sources, dict) and set(sources.keys()) == REQUIRED_SOURCE_ROLES,
             "candidate manifest must declare all corresponding source receipts")
    for role in sorted(REQUIRED_SOURCE_ROLES):
        row = sources[role]
        _require(isinstance(row, dict) and set(row.keys()) == {"name", "size", "sha256", "url"},
                 f"invalid source record for {role}")
        name = row["name"]
        _check_safe_filename(name)
        _require(name in entries and name not in expected_sums, f"missing or duplicate source file: {name}")
        size, digest = _sha256_file(entries[name])
        _require(row["size"] == size and row["sha256"] == digest, f"source fingerprint mismatch: {name}")
        _require(row["url"] == prefix + name and redelivery._public(row["url"]), f"source URL mismatch: {name}")
        expected_sums[name] = digest

    deltas = doc["deltas"]
    _require(isinstance(deltas, list), "deltas must be a list")
    seen_delta_platforms: set[str] = set()
    for row in deltas:
        _require(isinstance(row, dict) and isinstance(row.get("name"), str), "invalid delta entry")
        name = row["name"]
        _check_safe_filename(name)
        _require(name in entries and name not in expected_sums, f"missing or duplicate delta file: {name}")
        size, digest = _sha256_file(entries[name])
        _require(row.get("size") == size and row.get("sha256") == digest, f"delta fingerprint mismatch: {name}")
        _require(row.get("url") == prefix + name and redelivery._public(row["url"]), f"delta URL mismatch: {name}")
        _validate_delta_meta(row, version, artifacts, seen_delta_platforms)
        expected_sums[name] = digest

    sums_name = doc["sha256sums_file"]
    _require(sums_name == SUMS_FILENAME and sums_name in entries, "missing SHA256SUMS")
    sums_bytes = entries[sums_name].read_bytes()
    _require(hashlib.sha256(sums_bytes).hexdigest() == doc["sha256sums_sha256"], "SHA256SUMS digest mismatch")
    parsed_sums = _parse_sha256sums(sums_bytes.decode("utf-8"))
    _require(parsed_sums == expected_sums, "SHA256SUMS contents differ from verified candidate files")

    allowed_in_dir = set(expected_sums.keys()) | {SUMS_FILENAME}
    if manifest_path.resolve().parent == directory.resolve():
        allowed_in_dir.add(manifest_path.name)
    extras = sorted(set(entries.keys()) - allowed_in_dir)
    _require(not extras, f"unexpected unapproved files in candidate directory: {extras}")
    return doc


def verify_approval_separation(
    manifest_doc: dict,
    manifest_digest: str,
    candidate_approval: dict,
    publish_approval: dict | None,
) -> dict:
    """Enforce M5-1g: candidate qualification never grants publication authority."""
    _require(isinstance(manifest_doc, dict) and manifest_doc.get("release_authorized") is False,
             "candidate manifest must never pre-authorize release")
    _require(isinstance(manifest_digest, str) and DIGEST.fullmatch(manifest_digest) is not None,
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
    _require(publish_approval["approval_id"] != candidate_approval["approval_id"],
             "publish approval must not reuse candidate qualification approval ID")
    return {
        "candidate_approved": True,
        "publish_approved": True,
        "release_authorized": False,  # Pipeline rehearsal never mints keys or triggers live publish.
    }


def to_redelivery_inventory(manifest_doc: dict, *, enabled: list[str] | tuple[str, ...] = ()) -> dict:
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
            "enabled": list(enabled),
            "files": files,
        }
    }


def export_desktop_packages(directory: Path, manifest_doc: dict, destination: Path) -> Path:
    """Copy the exact 7 verified desktop artifacts into a fresh directory for site preview."""
    _require(not destination.is_symlink() and not destination.exists(), "destination must be a fresh directory")
    entries = _scan_directory(directory)
    destination.mkdir(parents=True)
    for role in sorted(REQUIRED_DESKTOP_ROLES):
        row = manifest_doc["artifacts"][role]
        name = row["name"]
        _require(name in entries, f"missing desktop artifact: {name}")
        size, digest = _sha256_file(entries[name])
        _require(size == row["size"] and digest == row["sha256"], f"artifact changed before export: {name}")
        target = destination / name
        shutil.copy2(entries[name], target)
        c_size, c_digest = _sha256_file(target)
        _require(c_size == size and c_digest == digest, f"exported artifact mismatch: {name}")
    return destination


def _load_json(path: Path) -> dict:
    raw = path.read_bytes()
    data = parse_evidence_json(raw.decode("utf-8"))
    _require(isinstance(data, dict), f"expected JSON object in {path.name}")
    return data


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    sub = parser.add_subparsers(dest="command", required=True)

    build_p = sub.add_parser("build", help="Build SHA256SUMS and next-candidate.json offline")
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

    verify_p = sub.add_parser("verify", help="Verify an isolated next-candidate.json offline")
    verify_p.add_argument("--dir", type=Path, required=True)
    verify_p.add_argument("--manifest", type=Path, required=True)
    verify_p.add_argument("--runs", type=Path, required=True)
    verify_p.add_argument("--jobs", type=Path, required=True)
    verify_p.add_argument("--commit")
    verify_p.add_argument("--coverage-sha256")

    args = parser.parse_args(argv)
    try:
        runs_snapshot = _load_json(args.runs)
        jobs_snapshot = _load_json(args.jobs)
        if args.command == "build":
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
                source_files={
                    "iris-source": args.iris_source,
                    "rust-source": args.rust_source,
                    "media-source": args.media_source,
                },
            )
            print(json.dumps({"built": True, "release_authorized": doc["release_authorized"]}, sort_keys=True))
        else:
            doc = verify_candidate(
                args.dir,
                args.manifest,
                runs_snapshot=runs_snapshot,
                jobs_snapshot=jobs_snapshot,
                expected_commit=args.commit,
                expected_coverage_sha256=args.coverage_sha256,
            )
            print(json.dumps({"verified": True, "release_authorized": doc["release_authorized"]}, sort_keys=True))
    except (OSError, ValueError, KeyError, TypeError, UnicodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
