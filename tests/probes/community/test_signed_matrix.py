"""Unit tests for tests/probes/community/signed_matrix.py (IR-164)."""
from hashlib import sha256
import importlib.util
import json
from pathlib import Path
import sys
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
SIGNED_MATRIX_PATH = ROOT / "tests/probes/community/signed_matrix.py"


def _load_signed_matrix_with_stub_deps():
    """Load real signed_matrix.py with deterministic in-memory community_topics stubs."""
    stub_topics = ModuleType("test_community_topics")
    stub_topics.MIT = b"MIT License\n"

    class FakeSignedCaptures:
        def __init__(self, root):
            self.root = root
            self.public = b"\xab" * 32
            self.openssl = "openssl-stub"

        def capture(self, *, rid, pid):
            return SimpleNamespace(repository_id=rid, plugin_id=pid, archive=f"archive-{rid}".encode("ascii"))

        def sign(self, statement):
            return b"sig:" + statement

    def fake_repository(rid):
        return {"full_name": f"author/reader-{rid}"}

    def fake_record_capture(capture_dir, now, assets):
        (capture_dir / "assets.json").write_text(
            json.dumps({
                str(n): {"plugin_id": a.plugin_id, "sha256": sha256(a.archive).hexdigest()}
                for n, a in assets.items()
            }),
            encoding="utf-8",
        )

    def _load_assets(capture_dir):
        raw = json.loads((capture_dir / "assets.json").read_text(encoding="utf-8"))
        return {int(k): v for k, v in raw.items()}

    class FakeCatalog:
        def __init__(self):
            self.view_digest_override = None

        def policy_file(self, path):
            return path

        def collect(self, directory, capture_dir, policy, now, openssl, cli=None):
            return SimpleNamespace(statement=b"candidate-statement")

        def stage(self, directory, capture_dir, policy, sig, now, openssl, cli=None):
            directory.mkdir(parents=True, exist_ok=True)
            assets = _load_assets(capture_dir)
            audit = [
                SimpleNamespace(
                    repository_id=n,
                    plugin_id=info["plugin_id"],
                    archive_sha256=info["sha256"],
                )
                for n, info in sorted(assets.items())
            ]
            pages = [
                json.dumps({"entries": [{"id": row.plugin_id} for row in audit]}).encode("utf-8")
            ]
            digest = "a" * 64
            (directory / "snapshot.json").write_text(
                json.dumps({"digest": digest, "assets": assets}),
                encoding="utf-8",
            )
            preview = SimpleNamespace(complete=True, findings=[], pages=pages, audit=audit, revision=1)
            return SimpleNamespace(digest=digest, preview=preview)

        def refresh(self, cache, directory, policy, now, openssl):
            cache.mkdir(parents=True, exist_ok=True)
            (cache / "snapshot.json").write_bytes((directory / "snapshot.json").read_bytes())

        def view(self, cache, policy, now, openssl):
            snap = json.loads((cache / "snapshot.json").read_text(encoding="utf-8"))
            entries = [
                {
                    "repository_id": int(n),
                    "entry": {"id": info["plugin_id"]},
                    "sha256": info["sha256"],
                    "featured": False,
                    "reviewed": False,
                }
                for n, info in sorted(snap["assets"].items(), key=lambda kv: int(kv[0]))
            ]
            return {
                "complete": True,
                "entries": entries,
                "snapshot_sha256": self.view_digest_override or snap["digest"],
            }

    stub_topics.SignedCaptures = FakeSignedCaptures
    stub_topics.repository = fake_repository
    stub_topics.record_capture = fake_record_capture
    stub_topics.catalog = FakeCatalog()
    stub_topics.topics = SimpleNamespace(
        encode=lambda settings: json.dumps(settings, sort_keys=True).encode("utf-8")
    )

    spec = importlib.util.spec_from_file_location("_signed_matrix_under_test", SIGNED_MATRIX_PATH)
    module = importlib.util.module_from_spec(spec)
    with patch.dict(sys.modules, {"test_community_topics": stub_topics}):
        spec.loader.exec_module(module)
    return module, stub_topics.catalog


class SignedMatrixTests(unittest.TestCase):
    def test_snapshot_digest_mismatch_fails_closed_even_when_entries_match(self):
        module, fake_catalog = _load_signed_matrix_with_stub_deps()
        fake_catalog.view_digest_override = "0" * 64
        with self.assertRaises(SystemExit) as ctx:
            module.exercise(cli=None)
        self.assertIn("snapshot digest mismatch", str(ctx.exception))

    def test_matching_snapshot_digest_succeeds_with_snapshot_verified_true(self):
        module, fake_catalog = _load_signed_matrix_with_stub_deps()
        fake_catalog.view_digest_override = None
        summary = module.exercise(cli=None)
        self.assertTrue(summary["snapshot_verified"])
        self.assertEqual(summary["signed_archives"], 1003)
        self.assertEqual(summary["offline_archives"], 1003)


if __name__ == "__main__":
    unittest.main()
