"""Offline history and partial delivery exercises. No writer or registry client."""
from contextlib import contextmanager, redirect_stdout
from hashlib import sha256
import io
import json
from pathlib import Path
import re
import runpy
import sys
import tempfile
import tomllib
import unittest
import zipfile
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import iris_tasks
import legacy_snapshot
from release import community_audit as audit, community_plugins as community, community_recovery as recovery, plugin_sdk

history = runpy.run_path(str(ROOT / "tests/probes/community/replay.py"))


class CommunityRecoveryTests(unittest.TestCase):
    def test_audit_retains_all_source_commitments_even_if_two_live_directories_lose_one(self):
        raw = community.BASELINE.read_bytes()
        report = audit.audit(raw)
        _, pins = legacy_snapshot.inputs()
        self.assertEqual(report["supported"].keys(), pins["community"].keys())
        for pid, pin in pins["community"].items():
            retained = report["supported"][pid]
            self.assertEqual(retained["sha256"], pin["sha256"])
            self.assertTrue(retained["source"].endswith("/" + pin["commit"]))
            self.assertTrue(retained["release"].endswith("/" + pin["tag"]))
            self.assertTrue(retained["feedback"].endswith("/issues"))
        bundled = [r for r in report["official"] if r["responsibility"] == "player_repository"]
        on_demand = [r for r in report["official"] if r["responsibility"] == "on_demand_team"]
        self.assertEqual([r["id"] for r in bundled], ["iris.guides", "iris.webdav"])
        self.assertEqual(len(on_demand), 4)
        for row in on_demand:
            self.assertIsNone(row["id"])
            self.assertIsNone(row["proposed"])
        author, = [key for key, row in report["supported"].items() if row["responsibility"] == "independent_author"]
        report["supported"]["additional.reader"] = dict(
            report["supported"][author], repository="another/reader", version="0.0.2")
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        prior = root / "previous.json"
        prior.write_bytes(json.dumps(report).encode())
        argv = ["--previous", str(prior), "--previous-sha256", sha256(prior.read_bytes()).hexdigest()]
        with redirect_stdout(io.StringIO()) as output:
            self.assertEqual(audit.main(argv), 1)
        repeated = json.loads(output.getvalue())
        self.assertEqual(repeated["supported"].keys(), report["supported"].keys())
        self.assertEqual([repeated["notices"][key]["reason"] for key in repeated["new_notices"]], ["not_listed"])
        before = prior.read_bytes() + b" "
        prior.write_bytes(before)
        with redirect_stdout(io.StringIO()):
            self.assertEqual(audit.main(argv), 2)
        self.assertEqual(prior.read_bytes(), before)

    def test_audit_refuses_a_transfer_even_if_the_author_responded_and_the_display_name_matches(self):
        raw = community.BASELINE.read_bytes()
        original = json.loads(raw)
        entry = original["entries"][-1]
        pid = entry["id"]
        changed = dict(entry, github_spec="unconfirmed/replacement")
        added = dict(entry, id="new.theme")
        retained = audit.audit(raw)
        for answer in ("declined", "unreachable", "responded"):
            data = json.dumps(dict(original, entries=[*original["entries"][:-1], changed, added])).encode()
            result = audit.audit(data, responses={pid: answer}, previous=retained)
            with self.subTest(answer=answer):
                self.assertFalse(result["handoff_authorized"] or result["publication_authorized"])
                self.assertEqual(result["supported"], retained["supported"])
                codes = {event["reason"] for event in result["notices"].values()}
                self.assertIn("handoff_required", codes)
                self.assertIn("uncommitted_source", codes)
                if answer != "responded":
                    self.assertIn("author_" + answer, codes)
                self.assertFalse(audit.audit(data, responses={pid: answer}, previous=result)["new_notices"])
        self.assertEqual(community.BASELINE.read_bytes(), raw)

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
            deps = [dict(name=api, req=f"^{version}", kind="normal", optional=False)] if name == sdk else []
            records[name].append(dict(name=name, vers=version, yanked=False, cksum=digests[name], deps=deps))
            self.assertEqual(pending(), [sdk] if name == api else [])
        plugin_sdk.verify_consumer(consumer, version, digests)
        dependency, = records[sdk][-1]["deps"]
        for deps in ([], [dependency, dependency], [dict(dependency, req=">=0.0.1")],
                     [dict(dependency, package="different")], [dict(dependency, optional=True)],
                     [dict(dependency, kind="dev")], [dict(dependency, target="cfg(unix)")],
                     [dict(dependency, registry="https://other.invalid")]):
            with self.subTest(deps=deps), patch.dict(records[sdk][-1], deps=deps), self.assertRaises(ValueError):
                pending()
        with patch.dict(records[sdk][-1], clear=True, name=sdk, vers=version, yanked=False, cksum=digests[sdk]):
            with self.assertRaises(ValueError):
                pending()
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
                       {"dependencies": "not-iris-api"}, {"dependencies": [api, api]},
                       {"checksum": "0" * 64}, {"version": reference["LEGACY"]}):
            with self.subTest(change=change), patch.dict(sdk_lock, change), self.assertRaises(ValueError):
                plugin_sdk.verify_consumer(consumer, version, digests)
        plugin_sdk.verify_consumer(consumer, version, digests)
        guest, = [row for row in consumer if "source" not in row]
        for change in ({"dependencies": []}, {"dependencies": api + sdk}, {"dependencies": [sdk, sdk]},
                       {"dependencies": [api]}, {"source": origin}):
            with self.subTest(change=change), patch.dict(guest, change), self.assertRaisesRegex(ValueError, "consumer"):
                plugin_sdk.verify_consumer(consumer, version, digests)

    def test_sdk_and_api_are_checked_at_their_actual_patch_versions(self):
        api, sdk = plugin_sdk.CRATES
        digests = {api: "1" * 64, sdk: "2" * 64}
        rows = {api: [dict(name=api, vers="0.0.9", yanked=False, cksum=digests[api])],
                sdk: [dict(name=sdk, vers="0.0.11", yanked=False, cksum=digests[sdk],
                           deps=[dict(name=api, req="^0.0.9", kind="normal", optional=False)])]}
        consumer = [dict(name=api, version="0.0.9"), dict(name=sdk, version="0.0.11", dependencies=[api]),
                    dict(name="guest", version="0.0.0", dependencies=[sdk])]
        self.assertEqual(plugin_sdk.pending("0.0.11", digests, rows.__getitem__, api_version="0.0.9"), [])
        plugin_sdk.verify_consumer(consumer, "0.0.11", api_version="0.0.9")
        for version in ("0.1.0", "0.0.011", "0.0.11-dev"):
            with self.subTest(version=version), self.assertRaises(ValueError):
                plugin_sdk.pending(version, digests, rows.__getitem__, api_version="0.0.9")
        with self.assertRaises(ValueError):
            plugin_sdk.pending("0.0.11", digests, rows.__getitem__, api_version="0.0.8")

    def test_interrupted_release_and_rollback_preserve_revocations_and_refuse_unsafe_prior_versions(self):
        # M3-3f rollback hardening: partial release interruption keeps persisted
        # revocations intact and refuses restoring untrusted, incompatible or revoked versions.
        self.enterContext(patch.object(plugin_sdk.urllib.request, "urlopen", side_effect=AssertionError("offline")))
        reference = runpy.run_path(str(ROOT / "tools/cli/sdk_reference.py"))
        version = reference["CURRENT"]
        prior = reference["LEGACY"]
        api, sdk_crate = plugin_sdk.CRATES

        # 1. Partial SDK release interrupted after publishing iris-api only:
        # persisted yanks on prior versions survive interruption and block restoring a yanked version.
        yanked_prior_digest = sha256(f"revoked:{api}:{prior}".encode()).hexdigest()
        cand_digests = {name: sha256(f"cand:{name}:{version}".encode()).hexdigest() for name in (api, sdk_crate)}
        records = {
            api: [
                dict(name=api, vers=prior, yanked=True, cksum=yanked_prior_digest),
                dict(name=api, vers=version, yanked=False, cksum=cand_digests[api]),
            ],
            sdk_crate: [
                dict(name=sdk_crate, vers=prior, yanked=True, cksum=sha256(f"revoked:{sdk_crate}:{prior}".encode()).hexdigest()),
            ],
        }
        # Partial release is detected (sdk_crate still missing candidate version).
        self.assertEqual(plugin_sdk.pending(version, cand_digests, records.__getitem__), [sdk_crate])
        # Attempting to fall back to the yanked prior release fails closed with conflicting/yanked status.
        prior_digests = {api: yanked_prior_digest, sdk_crate: records[sdk_crate][0]["cksum"]}
        with self.assertRaisesRegex(ValueError, "conflicting"):
            plugin_sdk.pending(prior, prior_digests, records.__getitem__)
        # Persisted yank records remain unchanged after the failed rollback check.
        self.assertTrue(records[api][0]["yanked"] and records[sdk_crate][0]["yanked"])

    def test_rollback_checks_archive_identity_permission_scope_and_denials_independently_of_the_index(self):
        def archive(version, api="0.0.9", **changes):
            manifest = dict(id="community.rollback", name="Rollback", version=version,
                            api_version=api, protocol=2, abi=2, entry=None, preset={"name": "Safe"}) | changes
            stream = io.BytesIO()
            with zipfile.ZipFile(stream, "w") as zf:
                zf.writestr("plugin.json", json.dumps(manifest))
            return stream.getvalue()

        source = dict(id="community.rollback", repository="owner/reader", publisher="a" * 64,
                      host_version="0.0.67", data_format="notes-1")
        selection = dict(source, version="0.0.8", sha256="b" * 64, pinned=False, enabled=False, grants=[])
        denials = dict(versions={"community.rollback": ["0.0.1"]}, publishers=[], repositories=[])
        saved = json.dumps([selection, denials], sort_keys=True)
        valid = archive("0.0.3")

        def review(data=valid, version="0.0.3", **changes):
            rollback = dict(source, version=version, sha256=sha256(data).hexdigest(), dependencies=[],
                            approved_at=10, valid_until=100, min_iris_version="0.0.63") | changes
            return recovery.review_restore(dict(schema=1, installation=selection, rollback=rollback), data, denials, 20)

        with self.assertRaisesRegex(ValueError, "revoked"):
            review(archive("0.0.1"), version="0.0.1")
        with self.assertRaisesRegex(ValueError, "incompatible"):
            review(archive("0.0.2", "0.0.2"), version="0.0.2")
        with self.assertRaisesRegex(ValueError, "untrusted_archive"):
            review(valid + b"tamper", sha256=sha256(valid).hexdigest())
        with self.assertRaisesRegex(ValueError, "wrong_identity"):
            review(archive("0.0.0"))
        with self.assertRaisesRegex(ValueError, "replaced_version"):
            review(archive("0.0.8"), version="0.0.8")
        with self.assertRaisesRegex(ValueError, "unretained_distribution"):
            review(archive("0.1.0"), version="0.1.0")
        for key, item in [("publishers", source["publisher"]), ("repositories", source["repository"])]:
            with self.subTest(scope=key), patch.dict(denials, {key: [item]}), self.assertRaisesRegex(ValueError, "revoked"):
                review()
        for change, why in [({"repository": "another/reader"}, "source_changed"),
                            ({"publisher": "b" * 64}, "source_changed"),
                            ({"valid_until": 20}, "unverified_time"),
                            ({"approved_at": 21}, "unverified_time"),
                            ({"approved_at": True}, "unverified_time"),
                            ({"data_format": "notes-2"}, "incompatible"),
                            ({"min_iris_version": "0.0.68"}, "incompatible"),
                            ({"dependencies": [dict(id="new")]}, "dependencies_changed")]:
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, why):
                review(**change)
        with self.assertRaisesRegex(ValueError, "permission_review"):
            review(archive("0.0.3", permissions=["read_state"]))
        with patch.dict(selection, pinned=True), self.assertRaisesRegex(ValueError, "pinned"):
            review()
        with patch.dict(selection, version="0.0.3", sha256=sha256(valid).hexdigest(), pinned=True):
            self.assertTrue(review()["pinned"])
        self.assertEqual(review()["status"], "reviewed")
        self.assertFalse(review()["selection_changed"] or review()["grants_added"])
        self.assertEqual(json.dumps([selection, denials], sort_keys=True), saved)

        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        approved = dict(source, version="0.0.3", sha256=sha256(valid).hexdigest(), dependencies=[],
                        approved_at=10, valid_until=100, min_iris_version="0.0.63")
        plan = json.dumps(dict(schema=1, installation=selection, rollback=approved)).encode()
        (root / "plan").write_bytes(plan)
        (root / "archive").write_bytes(valid)
        (root / "denials").write_bytes(json.dumps(denials).encode())
        argv = ["community_recovery.py", "--plan", str(root / "plan"), "--archive", str(root / "archive"),
                "--revocations", str(root / "denials"), "--plan-sha256", sha256(plan).hexdigest()]
        with patch.object(sys, "argv", argv), patch.object(recovery.time, "time", return_value=20):
            with redirect_stdout(io.StringIO()) as output:
                self.assertEqual(recovery.main(), 0)
                self.assertEqual(json.loads(output.getvalue()), review())
            for file, changed in (("plan", plan + b" "), ("archive", valid + b"tampered"),
                                  ("denials", b'{"publishers":[],"versions":{},"versions":{},"repositories":[]}')):
                path = root / file
                before = path.read_bytes()
                path.write_bytes(changed)
                with self.subTest(file=file), redirect_stdout(io.StringIO()) as output:
                    self.assertEqual(recovery.main(), 1)
                    self.assertEqual(json.loads(output.getvalue())["status"], "blocked")
                    self.assertEqual(path.read_bytes(), changed)
                path.write_bytes(before)


if __name__ == "__main__":
    unittest.main()
