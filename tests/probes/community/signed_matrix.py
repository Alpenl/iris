"""Run the full signed search exercise outside the fast unit suite.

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
from test_community_topics import MIT, SignedCaptures, pages, repository, topics


def exercise():
    with tempfile.TemporaryDirectory() as work:
        fixture = SignedCaptures(work)
        ids = range(1, 1004)
        keys = {(n, repository(n)["full_name"]): fixture.public for n in ids}
        assets = {n: fixture.capture(rid=n, pid=f"sample.reader-{n}") for n in ids}
        replay = topics.TopicReplay(0, 1024, host="0.0.67", keys=keys, openssl=fixture.openssl,
                                     licenses={sha256(MIT).hexdigest(): "MIT"})
        result = replay.refresh(2000, pages(*(repository(n) for n in ids)), assets)
        directories = [json.loads(raw)["entries"] for raw in result.pages]
        expected = {(n, f"sample.reader-{n}", sha256(assets[n].archive).hexdigest()) for n in ids}
        observed = {(row.repository_id, row.plugin_id, row.archive_sha256) for row in result.audit}
        preview_ids = [item["id"] for entries in directories for item in entries]
        if (not result.complete or expected != observed or len(result.audit) != len(ids)
                or sorted(preview_ids) != sorted(item[1] for item in expected)):
            sys.exit("Incomplete or inconsistent signed Topic preview")
        return dict(scope="synthetic_topic_preview", signed_archives=len(expected),
                    page_sizes=[len(entries) for entries in directories], revision=result.revision)


if __name__ == "__main__":
    try:
        print(json.dumps(exercise(), sort_keys=True))
    except unittest.SkipTest as reason:
        sys.exit(str(reason))
