#!/usr/bin/env python3
"""Run the previous tagged updater against signed releases without installing anything."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from run_evidence import parse_evidence_json

ROOT = Path(__file__).resolve().parents[2]
CLIENT = ROOT / "crates/iris-updater/tests/support/previous_client.rs"
CASE = "manifest::release_compatibility::apply_previous_update"
PLATFORMS = ("macos-arm64", "macos-x86_64", "windows-x86_64")
VERSION = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}")


def semver(version: str) -> tuple[int, ...]:
    if not isinstance(version, str) or not VERSION.fullmatch(version):
        raise ValueError(f"expected a stable release version, got {version!r}")
    return tuple(int(n) for n in version.split("."))


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def migration_notice(prior: str, version: str, notes: str) -> dict:
    """Only for an isolated old-client rehearsal. No signing or release path."""
    if (semver(version) <= semver(prior) or not all(v.startswith("0.0.") for v in (prior, version))
            or not notes.strip()):
        raise ValueError("expected a newer 0.0.x migration notice with installation instructions")
    tag = f"v{version}"
    return {"schema": 1, "version": version, "tag": tag,
            "html_url": f"https://github.com/Alpenl/iris/releases/tag/{tag}",
            "notes": notes.strip(), "assets": []}


def unpack_prior(version: str, workspace: Path, client: bytes) -> str:
    semver(version)
    commit = git("rev-parse", "--verify", f"refs/tags/v{version}^{{commit}}")
    # Build only ancestral repository sources, never code supplied by a release ZIP.
    git("merge-base", "--is-ancestor", commit, "HEAD")
    with tempfile.TemporaryFile() as stream:
        subprocess.run(["git", "archive", "--format=tar", commit], cwd=ROOT, stdout=stream, check=True)
        stream.seek(0)
        with tarfile.open(fileobj=stream) as archive:
            archive.extractall(workspace, filter="data")
    with (workspace / "Cargo.toml").open("rb") as stream:
        if tomllib.load(stream)["workspace"]["package"]["version"] != version:
            raise ValueError("updater source version differs from its tag")
    module = workspace / "crates/iris-updater/src/manifest.rs"
    if not module.is_file() or module.is_symlink():
        raise ValueError("prior updater has no compatible manifest module")
    with module.open("ab") as stream:
        stream.write(b"\n" + client)
    return commit


def expected_deltas(doc: dict, prior: str, version: str) -> dict[str, str]:
    rows = doc.get("deltas", [])
    if not isinstance(rows, list):
        raise ValueError("malformed delta inventory")
    names = {}
    for row in rows:
        slug = row.get("platform") if isinstance(row, dict) else None
        filename = f"Iris-{prior}-to-{version}-{slug}.delta.zip"
        if (slug not in PLATFORMS or slug in names or row.get("from_version") != prior
                or row.get("name") != filename):
            raise ValueError("unexpected, duplicate or stale delta")
        names[slug] = filename
        if slug == "windows-x86_64" and row.get("inno_compatible") is True:
            names["inno"] = filename
    return names


def checked_results(output: str, deltas: dict[str, str], version: str) -> list[dict]:
    markers = re.findall(r"^IRIS_UPGRADE_OK (.*)$", output, re.MULTILINE)
    summaries = re.findall(r"^test result: (.*)$", output, re.MULTILINE)
    if (len(markers) != 1 or len(summaries) != 1
            or not summaries[0].startswith("ok. 1 passed; 0 failed; 0 ignored;")):
        raise ValueError("expected exactly one successful old-client test")
    results = parse_evidence_json(markers[0])
    if not isinstance(results, list) or [r["target"] for r in results] != [*PLATFORMS, "inno"]:
        raise ValueError("old-client run did not verify all installation types")
    for row in results:
        slug = row["target"]
        suffix = "windows-x86_64-setup.exe" if slug == "inno" else f"{slug}.zip"
        files = row["compared_files"]
        compare = slug in deltas and slug != "inno"
        if (row["full"] != f"Iris-{version}-{suffix}" or row["delta"] != deltas.get(slug)
                or (compare and (type(files) is not int or files <= 0))
                or (not compare and files is not None)):
            raise ValueError(f"incomplete old-client selection or payload verification for {slug}")
    return results


def run_previous(base: Path, assets: Path, prior: str, version: str) -> dict:
    if semver(prior) >= semver(version):
        raise ValueError("target must be newer than the prior release")
    prior_manifest, target_manifest = base / "latest.json", assets / "latest.json"
    inputs = {target_manifest: target_manifest.read_bytes()}
    manifest = parse_evidence_json(inputs[target_manifest])
    if not isinstance(manifest.get("assets"), list) or not manifest["assets"]:
        raise ValueError("a migration notice cannot serve as a full update")
    deltas = expected_deltas(manifest, prior, version)
    if set(deltas.values()) != {p.name for p in assets.glob("*.delta.zip")}:
        raise ValueError("missing or unlisted update deltas")
    # The previous updater verifies both signatures. Bind its report to the same inputs.
    for path in (prior_manifest, base / "latest.json.sig", assets / "latest.json.sig", CLIENT):
        inputs[path] = path.read_bytes()
    with tempfile.TemporaryDirectory(prefix="iris-upgrade-") as folder:
        workspace = Path(folder) / "source"
        commit = unpack_prior(prior, workspace, inputs[CLIENT])
        # Do not pass GH_TOKEN, signing material, extra Cargo wrappers or the user's
        # profile overrides to a previous version's build scripts or test binary.
        keep = ("PATH", "HOME", "USERPROFILE", "SYSTEMROOT", "TMP", "TEMP", "TMPDIR",
                "CARGO_HOME", "RUSTUP_HOME", "CARGO_NET_OFFLINE", "CARGO_BUILD_JOBS")
        env = {name: os.environ[name] for name in keep if name in os.environ}
        env.update(CARGO_INCREMENTAL="0", CARGO_PROFILE_TEST_DEBUG="0",
                   IRIS_UPGRADE_TEMP=folder, IRIS_PRIOR_VERSION=prior,
                   IRIS_TARGET_VERSION=version, IRIS_PRIOR_ASSETS=str(base.resolve()),
                   IRIS_TARGET_ASSETS=str(assets.resolve()))
        result = subprocess.run(
            ["cargo", "test", "--locked", "-p", "iris-updater", "--lib", "--", "--exact", CASE, "--nocapture"],
            cwd=workspace, env=env, stdout=subprocess.PIPE, text=True,
        )
        print(result.stdout, flush=True)
        result.check_returncode()
        results = checked_results(result.stdout, deltas, version)
    if any(path.read_bytes() != original for path, original in inputs.items()):
        raise ValueError("old-client inputs changed during upgrade replay")
    return {
        "schema": 1, "kind": "previous-updater", "verified_at": datetime.now(timezone.utc).isoformat(),
        "source_commit": git("rev-parse", "HEAD"), "source_dirty": bool(git("status", "--porcelain")),
        "run_id": os.getenv("GITHUB_RUN_ID"), "run_attempt": os.getenv("GITHUB_RUN_ATTEMPT"),
        "prior_commit": commit, "prior_version": prior, "version": version,
        "client_test_sha256": hashlib.sha256(inputs[CLIENT]).hexdigest(),
        "prior_manifest_sha256": hashlib.sha256(inputs[prior_manifest]).hexdigest(),
        "target_manifest_sha256": hashlib.sha256(inputs[target_manifest]).hexdigest(),
        "targets": results,
    }


def _list_releases(repo: str) -> list[dict]:
    releases: list[dict] = []
    for page in range(1, 11):
        rows = json.loads(subprocess.check_output(
            ["gh", "api", f"repos/{repo}/releases?per_page=100&page={page}"]
        ))
        if not isinstance(rows, list) or len(rows) > 100:
            raise ValueError(f"invalid GitHub releases page {page}")
        for row in rows:
            if not isinstance(row, dict):
                raise ValueError(f"invalid GitHub release entry on page {page}")
            releases.append(row)
        if len(rows) < 100:
            return releases
    raise ValueError("GitHub releases list truncated after 1000 entries")


def latest_pair(repo: str) -> tuple[str, str]:
    releases = _list_releases(repo)
    stable = set()
    for item in releases:
        tag = item["tag_name"]
        if not item["draft"] and not item["prerelease"] and tag.startswith("v") and VERSION.fullmatch(tag[1:]):
            stable.add(tag[1:])
    if len(stable) < 2:
        raise ValueError("two public stable releases are required for upgrade replay")
    prior, version = sorted(stable, key=semver)[-2:]
    return prior, version


def download(repo: str, version: str, path: Path, prior: str | None = None) -> None:
    semver(version)
    patterns = ["latest.json", "latest.json.sig", *(f"Iris-{version}-{p}.zip" for p in PLATFORMS)]
    if prior:
        semver(prior)
        patterns.extend([f"Iris-{version}-windows-x86_64-setup.exe", f"Iris-{prior}-to-{version}-*.delta.zip"])
    flags = [arg for name in patterns for arg in ("--pattern", name)]
    subprocess.run(["gh", "release", "download", f"v{version}", "--repo", repo,
                    "--dir", str(path), *flags], check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    notice = commands.add_parser("notice-preview", help="print an unsigned, non-installable migration fixture")
    notice.add_argument("--from-version", required=True)
    notice.add_argument("--version", required=True)
    notice.add_argument("--notes-file", type=Path, required=True)
    replay = commands.add_parser("replay", help="verify two public releases (defaults to latest two stable tags)")
    replay.add_argument("--repo", default="Alpenl/iris")
    replay.add_argument("--from-version")
    replay.add_argument("--version")
    verify = commands.add_parser("verify", help="check a signed candidate before publication")
    verify.add_argument("--version", required=True)
    verify.add_argument("--previous-dir", type=Path, required=True)
    verify.add_argument("--assets-dir", type=Path, required=True)
    for command in (verify, replay):
        command.add_argument("--report", type=Path)
    args = parser.parse_args()
    if args.command == "notice-preview":
        fixture = migration_notice(args.from_version, args.version, args.notes_file.read_text(encoding="utf-8"))
        print(json.dumps(fixture, ensure_ascii=False, indent=2))
        return
    if args.report and args.report.exists():
        parser.error("use a new path for the upgrade report")
    if args.command == "verify":
        prior = parse_evidence_json((args.previous_dir / "latest.json").read_bytes())["version"]
        report = run_previous(args.previous_dir, args.assets_dir, prior, args.version)
    else:
        if bool(args.from_version) != bool(args.version):
            parser.error("supply both --from-version and --version or neither")
        prior, version = (args.from_version, args.version) if args.version else latest_pair(args.repo)
        with tempfile.TemporaryDirectory(prefix="iris-public-updates-") as folder:
            base, assets = Path(folder) / "previous", Path(folder) / "current"
            download(args.repo, prior, base)
            download(args.repo, version, assets, prior)
            report = run_previous(base, assets, prior, version)
    data = json.dumps(report, indent=2) + "\n"
    print(data, end="")
    if args.report:
        with args.report.open("x", encoding="utf-8") as f:
            f.write(data)


if __name__ == "__main__":
    main()
