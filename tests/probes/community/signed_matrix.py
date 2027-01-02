"""Run the signed search, static directory and offline client outside the fast suite.

python3 -B tests/probes/community/signed_matrix.py
Add --cli /absolute/iris-cli --cli-sha256 HEX for real script and Wasm checks.

All repositories, captures and signing material are temporary fixtures.
Only a count and audit summary leave this process. No author code is executed.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
from test_community_topics import MIT, SignedCaptures, catalog, record_capture, repository, topics


def executable_inputs(root, fixture, cli):
    """Use a real JS pack, a frozen module under a test ID, and a new V2 Wasm fixture."""
    tools = runpy.run_path(str(ROOT / "tools/cli/tests/author_archive.py"))
    subprocess.run([cli, "create", "--template", "js", "sample.js"], cwd=root,
                   capture_output=True, timeout=15, check=True)
    result = subprocess.run([cli, "pack", "--out", "output", "sample.js"], cwd=root,
                            capture_output=True, timeout=15, check=True)
    packed = json.loads(result.stdout)
    script, = (root / "output").glob("*.irisplugin")
    if packed["runtime_executed"] is not False or packed["entry"] != "plugin.js":
        sys.exit("Unexpected pack result")

    def sample(n, wire, entry):
        pid = f"sample.reader-{n}"
        raw = tools["stored"]({"plugin.json": tools["canonical"](dict(wire, id=pid)), wire["entry"]: entry})
        return fixture.signed_archive(n, pid, wire["version"], raw)

    with zipfile.ZipFile(ROOT / "Resources/Plugins/iris.guides.irisplugin") as archive:
        frozen = sample(2, json.loads(archive.read("plugin.json")), archive.read("plugin.wasm"))
    viewer = json.loads((ROOT / "tests/fixtures/learning/document-viewer/plugin.json").read_bytes())
    with zipfile.ZipFile(script) as archive:
        invalid = sample(1005, json.loads(archive.read("plugin.json")), b"export const missing = 1;")
    return {1: fixture.signed_archive(1, packed["id"], packed["version"], script.read_bytes()), 2: frozen,
            3: sample(3, viewer, tools["minimal_v2_wasm"]()), 1004: sample(1004, viewer, b"\0asm\1\0\0\0"),
            1005: invalid}


def exercise(cli=None):
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        author, authority = root / "author", root / "directory-key"
        author.mkdir()
        authority.mkdir()
        fixture, signing = SignedCaptures(author), SignedCaptures(authority)
        ids = range(1, 1004)
        assets = {n: fixture.capture(rid=n, pid=f"sample.reader-{n}") for n in ids}
        if cli:
            assets.update(executable_inputs(root, fixture, cli))
        keys = [dict(repository_id=n, repository=repository(n)["full_name"], public_key=fixture.public.hex())
                for n in assets]
        capture, directory, cache = root / "capture", root / "directory", root / "cache"
        capture.mkdir()
        record_capture(capture, 2000, assets)
        settings = dict(source="directory/review", directory_key=signing.public.hex(),
                        max_age_seconds=300, host_version="0.0.67", keys=keys,
                        licenses={sha256(MIT).hexdigest(): "MIT"},
                        revocations=dict(publishers=[], repositories=[], versions={}))
        (root / "policy").write_bytes(topics.encode(settings))
        policy = catalog.policy_file(root / "policy")
        candidate = catalog.collect(directory, capture, policy, 2000, fixture.openssl, cli=cli)
        if directory.exists():
            sys.exit("Read-only collection modified the static directory")
        snapshot = catalog.stage(directory, capture, policy, signing.sign(candidate.statement), 2001, fixture.openssl,
                                 cli=cli)
        result = snapshot.preview
        if cli and not {(1004, "entry_point"), (1005, "entry_point")} <= set(result.findings):
            sys.exit("An invalid executable escaped quarantine")
        directories = [json.loads(raw)["entries"] for raw in result.pages]
        expected = {(n, assets[n].plugin_id, sha256(assets[n].archive).hexdigest()) for n in ids}
        observed = {(row.repository_id, row.plugin_id, row.archive_sha256) for row in result.audit}
        preview_ids = [item["id"] for entries in directories for item in entries]
        if (not result.complete or expected != observed or len(result.audit) != len(ids)
                or sorted(preview_ids) != sorted(item[1] for item in expected)):
            sys.exit("Incomplete or inconsistent signed Topic preview")
        catalog.refresh(cache, directory, policy, 2002, fixture.openssl)
        directory.rename(root / "offline")
        report = catalog.view(cache, policy, 2003, fixture.openssl)
        stored = {(row["repository_id"], row["entry"]["id"], row["sha256"]) for row in report["entries"]}
        if (not report["complete"] or stored != expected or len(report["entries"]) != len(ids)
                or any(row["featured"] or row["reviewed"] for row in report["entries"])):
            sys.exit("Client cache lost identities or inherited review")
        if report.get("snapshot_sha256") != snapshot.digest:
            sys.exit(
                f"Client cache snapshot digest mismatch: expected {snapshot.digest}, "
                f"got {report.get('snapshot_sha256')!r}"
            )
        return dict(scope="synthetic_topic_preview", signed_archives=len(assets), displayed_archives=len(expected),
                    executable_archives_checked=5 if cli else 0,
                    page_sizes=[len(entries) for entries in directories], revision=result.revision,
                    offline_archives=len(stored), snapshot_verified=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    topics.community.cli_arguments(parser)
    try:
        with topics.community.static_cli(parser.parse_args()) as checker:
            print(json.dumps(exercise(checker), sort_keys=True))
    except unittest.SkipTest as reason:
        sys.exit(str(reason))
