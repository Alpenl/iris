"""Review an offline rollback against an independent, exact installation plan.

Use --plan-sha256 from the reviewer, never from the archive or the catalog.
The plan has schema 1 and two objects, installation and rollback. Supply id,
repository, publisher (SHA-256 of the public key), version, sha256, host_version
and data_format in both. The installation records pinned, enabled and grants.
The rollback records approved_at and valid_until (Unix seconds), min_iris_version
and the reviewed dependencies. Read current denials separately in the host's
Revocations JSON format. New executable archives require --cli and --cli-sha256.
This tool does not select, install or enable a package.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import time
import zipfile
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import legacy_snapshot
from release import community_plugins as community, plugin_rollback
from run_evidence import parse_evidence_json


class Blocked(ValueError):
    """Only fixed reasons are safe for the report."""


def review_restore(plan, data, denials, now, *, cli=None):
    """Check one explicitly selected version. Do not guess a predecessor."""
    if (not isinstance(plan, dict) or set(plan) != {"schema", "installation", "rollback"}
            or not community.same_json(plan["schema"], 1)):
        raise Blocked("invalid_plan")
    installed, target = plan["installation"], plan["rollback"]
    source = {"id", "repository", "publisher"}
    common = source | {"version", "sha256", "host_version", "data_format"}
    if (not isinstance(installed, dict) or set(installed) != common | {"pinned", "enabled", "grants"}
            or not isinstance(target, dict)
            or set(target) != common | {"approved_at", "valid_until", "min_iris_version", "dependencies"}):
        raise Blocked("invalid_scope")
    for row in (installed, target):
        community.validate_plugin_id(row["id"], allow_official=True)
        community.repository(row["repository"])
        community.version(row["version"])
        community.version(row["host_version"])
        if (not isinstance(row["data_format"], str) or not row["data_format"].strip()
                or any(not re.fullmatch("[0-9a-f]{64}", row[k]) for k in ("sha256", "publisher"))):
            raise Blocked("invalid_identity")
    if (any(type(installed[k]) is not bool for k in ("pinned", "enabled"))
            or not isinstance(installed["grants"], list)
            or not set(installed["grants"]) <= community.author["KNOWN_CAPABILITIES"]):
        raise Blocked("invalid_selection")
    if any(installed[k] != target[k] for k in source):
        raise Blocked("source_changed")
    pid, version = target["id"], target["version"]
    if community.revoked(community.revocations(denials), pid, version, target["repository"], target["publisher"]):
        raise Blocked("revoked")
    if (type(target["approved_at"]) is not int or type(target["valid_until"]) is not int
            or not 0 <= target["approved_at"] <= now < target["valid_until"]):
        raise Blocked("unverified_time")
    if installed["version"] == version and installed["sha256"] != target["sha256"]:
        raise Blocked("replaced_version")
    if installed["pinned"] and installed["version"] != version:
        raise Blocked("pinned")
    if (installed["host_version"] != target["host_version"]
            or community.version(target["min_iris_version"]) > community.version(installed["host_version"])
            or installed["data_format"] != target["data_format"]):
        raise Blocked("incompatible")
    digest = sha256(data).hexdigest()
    if target["sha256"] != digest:
        raise Blocked("untrusted_archive")
    original = None
    if pid in plugin_rollback.IDS:
        # A historical label alone is ambiguous. Some early releases served
        # different archives under one label; compare both content and ZIP pins.
        releases = parse_evidence_json(plugin_rollback.INDEX.read_bytes())
        pins = [r for r in releases["packages"] if (r["id"], r["version"], r["sha256"]) == (pid, version, digest)]
        if len(pins) != 1 or target["repository"].lower() != "alpenl/iris":
            raise Blocked("unretained_distribution")
        plugin_rollback.verify_archive(pins[0], data)
    else:
        # Only the original historical identity may cross numbering series.
        _, pins = legacy_snapshot.inputs()
        retained = pins["community"].get(pid)
        if retained and retained["tag"] == "v" + version:
            manual = community.committed_directory(community.BASELINE.read_bytes(), pins)
            sources = dict(map(community.source, manual["entries"]))
            if retained["sha256"] != digest or sources[pid].lower() != target["repository"].lower():
                raise Blocked("unretained_distribution")
            original = retained
        elif community.version(version)[:2] != (0, 0):
            raise Blocked("unretained_distribution")
    try:
        manifest = community.checked_manifest(data, official=pid in plugin_rollback.IDS, frozen=original, cli=cli)
    except community.CheckerUnavailable as error:
        raise Blocked(str(error)) from error
    if (manifest["id"], manifest["version"]) != (pid, version):
        raise Blocked("wrong_identity")
    if not community.same_json(target["dependencies"], manifest.get("dependencies", [])):
        raise Blocked("dependencies_changed")
    if not set(manifest.get("permissions", [])) <= set(installed["grants"]):
        raise Blocked("permission_review")
    return dict(status="reviewed", id=pid, version=version, sha256=digest, pinned=installed["pinned"],
                selection_changed=False, grants_added=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--plan", type=Path, required=True)
    parser.add_argument("--plan-sha256", required=True)
    parser.add_argument("--revocations", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    community.cli_arguments(parser)
    args = parser.parse_args()
    try:
        raw = legacy_snapshot.read_pinned(args.plan.parent, args.plan.name, args.plan_sha256, 1 << 20)
        plan = parse_evidence_json(raw)
        data = legacy_snapshot.read_pinned(args.archive.parent, args.archive.name, plan["rollback"]["sha256"],
                                           community.author["PACKAGE_LIMIT"])
        if args.revocations.is_symlink() or not args.revocations.is_file():
            raise Blocked("unavailable_revocations")
        with args.revocations.open("rb") as src:
            denied = src.read((64 << 10) + 1)
        if len(denied) > 64 << 10:
            raise Blocked("unavailable_revocations")
        with community.static_cli(args) as cli:
            result = review_restore(plan, data, parse_evidence_json(denied), int(time.time()), cli=cli)
    except (ValueError, OSError, KeyError, TypeError, AttributeError, RecursionError, zipfile.BadZipFile,
            zlib.error, subprocess.TimeoutExpired) as e:
        result = dict(status="blocked", reason=str(e) if isinstance(e, Blocked) else "unverified_input")
    print(json.dumps(result, sort_keys=True))
    return int(result["status"] == "blocked")


if __name__ == "__main__":
    sys.exit(main())
