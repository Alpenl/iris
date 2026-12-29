"""Offline history and partial delivery exercises. No writer or registry client."""
from contextlib import contextmanager
from hashlib import sha256
import json
from pathlib import Path
import re
import runpy
import sys
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import iris_tasks
import legacy_snapshot
from release import community_plugins as community, plugin_sdk

history = runpy.run_path(str(ROOT / "tests/probes/community/replay.py"))


class CommunityRecoveryTests(unittest.TestCase):
    def test_current_workflows_keep_community_discovery_and_writing_separate(self):
        # Check the known repository and CLI routes. Remote workflows,
        # permissions and actor identities require separate evidence.
        self.assertEqual({key for key in iris_tasks.INDEPENDENT if key.startswith("M3-3")},
                         {"M3-3b", "M3-3d", "M3-3e"})
        workflows = ROOT / ".github/workflows"
        checks = []
        for path in sorted(workflows.iterdir()):
            if path.suffix not in {".yml", ".yaml"}:
                continue
            body = "\n".join(line for line in path.read_text(encoding="utf-8").splitlines()
                             if not line.lstrip().startswith("#"))
            self.assertNotRegex(body.lower(), r"(?:topic(?::|%3a)|--topic[= ])iris-plugin\b"
                                r"|(?:git push|gh release (?:create|upload)|gh repo create|repository:)\s+.*"
                                r"(?:iris-community/(?:registry|plugins)|iris-plugins/\.github)\b", path.name)
            checks.extend(path.name for line in body.splitlines() if "scripts/release/community_plugins.py" in line)
        self.assertEqual(checks, ["release-package.yml"])
        workflow = (workflows / "plugin-sdk-publish.yml").read_text(encoding="utf-8")
        request = workflow.split("      publish_release:", 1)[1].split("\npermissions:", 1)[0]
        self.assertEqual(re.findall(r"(?m)^ +default: (\S+)$", request), ["false"])
        publish = workflow.split("\n  publish:\n", 1)[1].split("\n  verify-independent-consumer:", 1)[0]
        self.assertIn("if: github.event_name == 'workflow_dispatch' && inputs.publish_release\n", publish)
        self.assertIn("\n    environment: crates-io\n", publish)

    def test_old_source_survives_delisting_and_a_transfer_is_not_a_new_install(self):
        original = json.loads(community.BASELINE.read_bytes())["entries"]
        baseline, pins = legacy_snapshot.inputs()
        author, = [e for e in original if e["github_spec"] in baseline["guide"]["independent"]]
        without = [e for e in original if e != author]
        moved = dict(author, github_spec="team/same-name")

        def raw(entries, schema=2):
            return json.dumps(dict(schema_version=schema, entries=entries)).encode()

        snapshots = [("first", raw(without, 1)), ("author", raw(original)),
                     ("removed", raw(without)), ("still_missing", raw(without)),
                     ("moved", raw([*without, moved])), ("duplicate", raw([*without, moved]))]
        first, review = history["replay"](snapshots)
        self.assertEqual(first.keys(), pins["community"].keys())
        self.assertEqual(first[author["id"]], {"release": "author", "repository": author["github_spec"]})
        self.assertEqual(review, [
            {"release": "removed", "id": author["id"], "reason": "not_listed"},
            {"release": "moved", "id": author["id"], "reason": "source_changed", "repository": moved["github_spec"]},
        ])
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            history["replay"]([("conflict", raw([*original, moved]))])
        with self.assertRaises(ValueError):
            history["replay"]([])

    def test_case_only_alias_in_a_later_snapshot_cannot_reset_source_history(self):
        old = json.loads(community.BASELINE.read_bytes())
        original = old["entries"][-1]
        later = dict(original, id=original["id"].upper(), github_spec="new/owner")
        replaced = dict(old, entries=[*old["entries"][:-1], later])
        first, review = history["replay"]([("old", json.dumps(old).encode()),
                                            ("replacement", json.dumps(replaced).encode())])
        self.assertEqual(set(first), {entry["id"] for entry in old["entries"]})
        self.assertEqual(first[original["id"]]["repository"], original["github_spec"])
        self.assertEqual({item["reason"] for item in review}, {"id_changed", "source_changed"})

    def test_refused_transfer_requires_intact_original_and_pin(self):
        raw = community.BASELINE.read_bytes()
        directory = json.loads(raw)
        _, pins = legacy_snapshot.inputs()
        entry = directory["entries"][-1]
        pid = entry["id"]
        pin = pins["community"][pid]
        original = b"private rehearsal only"
        name = f"{pid}-{pin['tag']}.irisplugin"
        pin["sha256"] = sha256(original).hexdigest()
        refusal = history["refusal_trial"]
        self.enterContext(patch.object(legacy_snapshot, "git", return_value=raw))
        self.enterContext(patch.object(community, "fetch", side_effect=AssertionError("offline")))
        result = refusal(directory, entry, pins, name, original)
        self.assertTrue(result["changed_owner_rejected"] and result["retained_copy_unchanged"])
        with self.assertRaisesRegex(ValueError, "previous package"):
            refusal(directory, entry, pins, name, original + b"changed")
        # An unrelated failure (e.g. history unavailable) is not proof that
        # an attempted source transfer was checked and rejected.
        with patch.object(legacy_snapshot, "git", return_value=None):
            with self.assertRaisesRegex(ValueError, "frozen registry"):
                refusal(directory, entry, pins, name, original)

        stage = community.staged_archive

        @contextmanager
        def change_after_refusal(root, name, data):
            with stage(root, name, data) as candidate:
                yield candidate
            (root / "fixture.json").write_bytes(b'{"pinned":false}')

        with patch.object(community, "staged_archive", change_after_refusal):
            with self.assertRaisesRegex(ValueError, "retained package or settings"):
                refusal(directory, entry, pins, name, original)

    def test_sdk_partial_delivery_needs_both_fresh_index_and_independent_consumer(self):
        # The reference and dependency graph are real. Registry responses
        # and public checksums are synthetic. No credential or network path.
        self.enterContext(patch.object(plugin_sdk.urllib.request, "urlopen", side_effect=AssertionError("offline")))
        reference = runpy.run_path(str(ROOT / "tools/cli/sdk_reference.py"))
        reference["verify"](ROOT, ROOT / reference["FIXTURES"])
        version = reference["CURRENT"]
        lock = ROOT / "crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.lock"
        candidate = tomllib.loads(lock.read_text(encoding="utf-8"))["package"]
        plugin_sdk.verify_consumer(candidate, version)
        api, sdk = plugin_sdk.CRATES
        digests = {name: sha256(f"test:{name}:{version}".encode()).hexdigest() for name in (api, sdk)}
        origin = "registry+https://github.com/rust-lang/crates.io-index"
        consumer = [dict(row, source=origin, checksum=digests[row["name"]]) if row["name"] in digests else row
                    for row in candidate]
        records = {name: [dict(name=name, vers=reference["LEGACY"], yanked=False, cksum="0" * 64)]
                   for name in (api, sdk)}

        def pending():
            return plugin_sdk.pending(version, digests, records.__getitem__)

        for name in (api, sdk):
            records[name].append(dict(name=name, vers=version, yanked=False, cksum=digests[name]))
            self.assertEqual(pending(), [sdk] if name == api else [])
        plugin_sdk.verify_consumer(consumer, version, digests)
        # A cached lock can stay valid after withdrawal. Reading it alone
        # would miss both a yank and a same-version replacement.
        for name in (api, sdk):
            for change in ({"yanked": True}, {"cksum": "f" * 64}):
                with self.subTest(name=name, change=change), patch.dict(records[name][-1], change):
                    plugin_sdk.verify_consumer(consumer, version, digests)
                    with self.assertRaisesRegex(ValueError, "conflicting"):
                        pending()
        with patch.dict(records, {api: records[api][:-1]}), self.assertRaisesRegex(ValueError, "partial"):
            pending()
        with patch.dict(records, {sdk: []}), self.assertRaisesRegex(ValueError, "Invalid index"):
            pending()
        # Both packages in a fresh index still do not prove what was built.
        self.assertEqual(pending(), [])
        sdk_lock, = [row for row in consumer if row["name"] == sdk]
        for change in ({"source": "registry+https://other.invalid"}, {"dependencies": []},
                       {"checksum": "0" * 64}, {"version": reference["LEGACY"]}):
            with self.subTest(change=change), patch.dict(sdk_lock, change), self.assertRaises(ValueError):
                plugin_sdk.verify_consumer(consumer, version, digests)
        plugin_sdk.verify_consumer(consumer, version, digests)


if __name__ == "__main__":
    unittest.main()
