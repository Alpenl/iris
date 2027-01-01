"""Run the signed search, static directory and offline client outside the fast suite.

python3 -B tests/probes/community/signed_matrix.py

All repositories, captures and signing material are temporary fixtures.
Only a count and audit summary leave this process.
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from test_community_topics import MIT, SignedCaptures, catalog, record_capture, repository, topics


def exercise():
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        author, authority = root / "author", root / "directory-key"
        author.mkdir()
        authority.mkdir()
        fixture, signing = SignedCaptures(author), SignedCaptures(authority)
        ids = range(1, 1004)
        keys = [dict(repository_id=n, repository=repository(n)["full_name"], public_key=fixture.public.hex())
                for n in ids]
        assets = {n: fixture.capture(rid=n, pid=f"sample.reader-{n}") for n in ids}
        capture, directory, cache = root / "capture", root / "directory", root / "cache"
        capture.mkdir()
        record_capture(capture, 2000, assets)
        settings = dict(source="directory/review", directory_key=signing.public.hex(),
                        max_age_seconds=300, host_version="0.0.67", keys=keys,
                        licenses={sha256(MIT).hexdigest(): "MIT"},
                        revocations=dict(publishers=[], repositories=[], versions={}))
        (root / "policy").write_bytes(topics.encode(settings))
        policy = catalog.policy_file(root / "policy")
        candidate = catalog.collect(directory, capture, policy, 2000, fixture.openssl)
        if directory.exists():
            sys.exit("Read-only collection modified the static directory")
        snapshot = catalog.stage(directory, capture, policy, signing.sign(candidate.statement), 2001, fixture.openssl)
        result = snapshot.preview
        directories = [json.loads(raw)["entries"] for raw in result.pages]
        expected = {(n, f"sample.reader-{n}", sha256(assets[n].archive).hexdigest()) for n in ids}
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
        return dict(scope="synthetic_topic_preview", signed_archives=len(expected),
                    page_sizes=[len(entries) for entries in directories], revision=result.revision,
                    offline_archives=len(stored), snapshot_verified=report["snapshot_sha256"] == snapshot.digest)


if __name__ == "__main__":
    try:
        print(json.dumps(exercise(), sort_keys=True))
    except unittest.SkipTest as reason:
        sys.exit(str(reason))
