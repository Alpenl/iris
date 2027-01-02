"""Offline change-control exercises. Mutations never rewrite the real registers."""
from contextlib import redirect_stdout
from datetime import date
import io
from types import SimpleNamespace
from hashlib import sha256
import json
from pathlib import Path
import re
import tempfile
import subprocess
import unittest
from unittest.mock import patch

if __package__:
    from . import iris_tasks as tasks
else:
    import iris_tasks as tasks


ROOT = Path(__file__).resolve().parents[1]


def change(page, marker, before, after):
    original, = [l for l in page.splitlines() if marker in l and before in l]
    return page.replace(original, original.replace(before, after))


class GovernanceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        features, checklist, rows, cls.scenarios = (
            (ROOT / "docs" / (n + ".md")).read_text(encoding="utf-8")
            for n in ("FEATURES", "TASKS", "ACCEPTANCE", "ARCHITECTURE-ACCEPTANCE"))
        cls.features = features
        cls.checklist = checklist.replace("- [x] <a ", "- [ ] <a ")
        cls.rows = re.sub(r'(?m)^(\| <a id="m.*\|) [^|]* \|$', r"\1 待验 |", rows)
        _, cls.records = tasks.read_registers(features, cls.checklist, cls.rows)
        cls.desktop = cls.records.keys() - tasks.INDEPENDENT

    def test_no_blanket_waiver_or_borrowed_link(self):
        for keys, status in ((self.desktop, "经审查不适用"), ({"M0-1c"}, "经审查不适用"),
                             ({"M0-1c"}, "通过")):
            checklist, rows = self.checklist, self.rows
            for key in keys:
                tag = f'<a id="{key.lower()}">'
                checklist = change(checklist, tag, "[ ]", "[x]")
                rows = change(rows, tag, "待验 |", status + " [复核](README.md) |")
            with self.subTest(status=status, count=len(keys)), self.assertRaisesRegex(ValueError, "ACCEPTANCE"):
                tasks.read_registers(self.features, checklist, rows)

    def test_scope_cannot_shrink_even_when_key_and_label_are_valid(self):
        for k, scope in (("M0-1a", "旧端"), ("M5-2a", "发行"), ("M3-2d", "包"), ("M4-1e", "联机")):
            changed = change(self.rows, "></a>" + k + " |", f"| {scope} |", "| 通用 |")
            with self.subTest(key=k), self.assertRaisesRegex(ValueError, "scope"):
                tasks.read_registers(self.features, self.checklist, changed)

    def test_removing_coverage_from_both_tables_fails(self):
        f = change(self.features, "| F26 |", " 复验 [M3-2a](TASKS.md#m3-2a)。", "")
        rows = change(self.rows, "></a>M3-2a |", " 复验 F26", "")
        with self.assertRaisesRegex(ValueError, "F26"):
            tasks.read_registers(f, self.checklist, rows)
        f23 = change(self.features, "| F23 |", "，启用完整离线、录制或远端归档优化另验 [M2-1i](TASKS.md#m2-1i)", "")
        rows23 = change(self.rows, "></a>M2-1i |", "| 复验 F23 |", "| — |")
        with self.assertRaisesRegex(ValueError, "F23"):
            tasks.read_registers(f23, self.checklist, rows23)

    def test_scenario_floor_and_duplicate_references(self):
        tasks.check_scenarios(self.scenarios, self.desktop)
        for scenario, key in (("V07", "M3-2a"), ("V09", "M0-3b"), ("V04", "M3-3a")):
            link = f"[{key}](ACCEPTANCE.md#{key.lower()})"
            for value in ("", link + " " + link):
                page = change(self.scenarios, f"| {scenario} |", link, value)
                with self.subTest(key=key, value=value), self.assertRaisesRegex(ValueError, "scenario"):
                    tasks.check_scenarios(page, self.desktop)

    def test_critical_prerequisites(self):
        for key, dep in (("M3-2a", "M2-1f"), ("M2-1h", "M2-1g"), ("M3-2j", "M3-3a"),
                         ("M5-1b", "M2-1f"), ("M5-1e", "M4-2b"), ("M5-1h", "M5-1d")):
            changed = change(self.checklist, f"| {key} | ", " " + dep + " ", " ")
            if key == "M2-1h":
                changed = changed.replace("| M2-1h | |", "| M2-1h | — |")
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "prerequisite"):
                tasks.read_registers(self.features, changed, self.rows)

    def test_partial_and_independent_work_remains_possible(self):
        self.assertEqual(set(self.records["M0-3e"]["requires"]), {"M0-3c", "M0-3d"})
        self.assertNotIn("M4-2a", self.records["M4-2b"]["requires"])
        self.assertEqual(set(self.records["M5-2a"]["requires"]), self.desktop - {"M5-2a", "M5-2b", "M5-2c"})
        self.assertEqual(len(self.desktop), 91)
        self.assertEqual(len(tasks.INDEPENDENT), 27)
        self.assertEqual(sum(not key.startswith("M5-") for key in self.desktop), 77)
        self.assertEqual(len(self.records["M5-2a"]["requires"]), 88)
        self.assertEqual({k for k, r in self.records.items() if "F23" in r["features"]},
                         {"M2-1g", "M2-1h", "M2-1i"})
        self.assertTrue(self.records["M2-1i"]["independent"])
        self.assertNotIn("M2-1i", self.records["M5-2a"]["requires"])
        self.assertNotIn("M2-2b", self.records["M2-2g"]["requires"])
        self.assertNotIn("M2-2g", self.records["M2-2i"]["requires"])

    def test_isolated_work_cannot_wait_for_legacy_release(self):
        for group, gate in (("M0-3", "M0-1a"), ("M0-6", "M0-1d")):
            edited = self.checklist.replace(f"| {group} | — |", f"| {group} | {gate} |")
            with self.subTest(group=group), self.assertRaisesRegex(ValueError, "legacy install"):
                tasks.read_registers(self.features, edited, self.rows)

    def test_delivery_and_retest_are_distinct(self):
        for source, target in (("M2-1a", "M2-1f"), ("M2-1b", "M2-1f"), ("M2-1f", "M3-2b"),
                               ("M2-2h", "M3-2a"), ("M2-2h", "M3-2b"), ("M2-1j", "M4-2a"),
                               ("M2-1c", "M4-1b"), ("M2-1d", "M4-1b"), ("M2-1e", "M4-1b"),
                               ("M1-2a", "M1-2c"), ("M1-1d", "M2-2b"), ("M1-1e", "M5-1e"),
                               ("M1-1b", "M1-1c"), ("M2-1a", "M2-1b"), ("M2-1j", "M2-2e"),
                               ("M2-1j", "M3-1f"), ("M2-1j", "M4-2b"), ("M2-1j", "M4-2f"),
                               ("M2-2i", "M3-1b"), ("M2-2i", "M3-1f"), ("M3-2c", "M3-2d"),
                               ("M3-2d", "M3-2c"), ("M0-6h", "M3-2e")):
            with self.subTest(source=source, target=target):
                self.assertIn(target, self.records[source]["affected_tasks"])
        self.assertEqual(self.records["M2-1j"]["recheck_targets"], ["M2-2e", "M3-1f"])
        self.assertEqual(self.records["M3-2c"]["recheck_targets"], ["M3-2d"])
        self.assertEqual(self.records["M0-6h"]["recheck_targets"], ["M3-2e"])
        for source, target in (("M1-1d", "M2-2b"), ("M2-1j", "M2-2e"), ("M2-1j", "M3-1f"),
                               ("M3-2c", "M3-2d"), ("M0-6h", "M3-2e")):
            with self.subTest(parallel_source=source, parallel_target=target):
                self.assertNotIn(source, self.records[target]["requires"])
                self.assertNotIn(source, self.records[target]["blocked_by"])
        self.assertNotIn("M3-2c", self.records["M3-2c"]["affected_tasks"])
        self.assertNotIn("M3-2d", self.records["M3-2d"]["affected_tasks"])
        for key in ("M0-6d", "M0-6e", "M3-2f", "M3-2m"):
            self.assertNotIn("M1-1a", self.records[key]["affected_tasks"])
        for k in ("M0-6d", "M3-2m", "M3-2f", "M4-2f"):
            self.assertTrue(self.records[k]["independent"])
        self.assertIn("M0-6e", self.records["M3-2f"]["requires"])
        self.assertNotIn("M3-2f", self.records["M3-2c"]["requires"])
        self.assertIn("linux-x11", self.records["M0-6e"]["required_checks"])
        self.assertEqual(self.records["M0-6f"]["scope"], "通用")

    def test_prerequisite_and_recheck_floors(self):
        for row, missing in (("M0-2b", "M0-1a"), ("M1-2", "M0-2a"), ("M2-1e", "M2-1b"),
                             ("M2-1d", "M2-1b"), ("M2-1j", "M2-1a"), ("M2-1j", "M2-1b"),
                             ("M2-2g", "M2-2c"), ("M2-2i", "M2-2h"), ("M3-2m", "M0-6d"),
                             ("M3-2d", "M0-1c"), ("M3-2f", "M0-6e"),
                             ("M3-2b", "M2-1f"), ("M4-1b", "M2-1e"), ("M4-2a", "M2-1j")):
            pattern = rf"(?m)^\| {row} \| (.+?) \| — \|$"
            def remove(match):
                remaining = [k for k in match[1].split() if k != missing]
                return f"| {row} | {' '.join(remaining) or '—'} | — |"
            edited = re.sub(pattern, remove, self.checklist)
            with self.subTest(row=row), self.assertRaisesRegex(ValueError, "prerequisite"):
                tasks.read_registers(self.features, edited, self.rows)
        for replacement in ("M1-1d", "M7-9z", "M2-2b M2-2b", "M2-2b", ""):
            changed = self.checklist.replace("| M1-1d | M2-2b M2-2c |", "| M1-1d | " + replacement + " |")
            with self.assertRaisesRegex(ValueError, "recheck"):
                tasks.read_registers(self.features, changed, self.rows)
        for row, replacement in (("| M2-1j | M2-2e M3-1f |\n", ""),
                                 ("| M2-1j | M2-2e M3-1f |\n", "| M2-1j | M3-1f |\n"),
                                 ("| M3-2c | M3-2d |\n", ""),
                                 ("| M3-2d | M3-2c |\n", ""),
                                 ("| M0-6h | M3-2e |\n", "")):
            with self.subTest(removed=row.strip(), replacement=replacement.strip()):
                self.assertIn(row, self.checklist)
                with self.assertRaisesRegex(ValueError, "recheck"):
                    tasks.read_registers(self.features, self.checklist.replace(row, replacement, 1), self.rows)

    def test_recheck_requires_reachability_not_a_direct_edge(self):
        row = "| M4-2a | M4-2b M4-2e |"
        via_feedback = self.checklist.replace(row, "| M4-2a | M4-2b |")
        _, records = tasks.read_registers(self.features, via_feedback, self.rows)
        self.assertIn("M4-2f", records["M2-1j"]["affected_tasks"])
        for replacement in ("", "| M4-2a | M4-2e |"):
            edited = self.checklist.replace(row + "\n", replacement + "\n" if replacement else "")
            with self.subTest(row=replacement), self.assertRaisesRegex(ValueError, "recheck"):
                tasks.read_registers(self.features, edited, self.rows)

    def test_actual_approved_receipts_and_impact(self):
        pages = [(ROOT / "docs" / (n + ".md")).read_text(encoding="utf-8")
                 for n in ("FEATURES", "TASKS", "ACCEPTANCE")]
        _, actual = tasks.read_registers(*pages)
        tasks.check_approvals(ROOT, actual)
        tasks.check_history(ROOT, actual)
        query = tasks.task_context(ROOT, "M3-2j", ("b" * 40, False))["tasks"][0]
        self.assertIn("M3-2h", query["affected_tasks"])
        self.assertIn("M5-2c", query["affected_tasks"])
        self.assertIn("V04", query["affected_scenarios"])
        self.assertEqual(set(query["required_digests"]["inputs"]), tasks.CHALLENGE_INPUTS)
        baseline = tasks.task_context(ROOT, "M0-1a", ("b" * 40, False))["tasks"][0]
        self.assertEqual(baseline["baseline_source"], "a0453e7320117f7a67bff1612b89a83cf6a1cd97")

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def archive(self, key, **changes):
        row = self.records[key].copy()
        receipt = dict(schema=1, task=key, base="a"*40, revision="b"*40, dirty=False, scope=row["scope"],
                       artifact_sha256="c"*64, run_id="job-101-1", review_id="approval-1", performed_by="builder",
                       reviewed_by="reviewer", reviewed_on=date(2026, 12, 29).isoformat(),
                       checks=[dict(id=name, status="passed", matched=1, sha256="d"*64)
                               for name in row["required_checks"]])
        if key == "M0-6d":
            receipt["checks"].append(dict(id="linux-wayland", status="passed", matched=1, sha256="d"*64))
        if key in {"M0-1a", "M0-1b", "M0-1d"}:
            receipt["baseline_sha256"] = "7"*64
        if key == "M0-6e":
            receipt["pptx"] = "deferred"
        if key in {"M5-1e", "M5-2a", "M5-2b", "M5-2c"}:
            receipt.update(support_sha256="1"*64, enabled=[], coverage_sha256=sha256(b"{}").hexdigest())
            receipt["packages"] = dict.fromkeys(tasks.RELEASE_FILES, "e"*64)
        if key == "M3-2j":
            receipt["inputs"] = dict.fromkeys(tasks.CHALLENGE_INPUTS, "f"*64)
        raw = json.dumps(receipt | changes).encode()
        path = f"records/{key}/{sha256(raw).hexdigest()}.json"
        file = self.root / "docs" / path
        file.parent.mkdir(exist_ok=True, parents=True)
        file.write_bytes(raw)
        return dict(row, status="通过", evidence_links=[path])

    def test_scoped_review_and_tampering(self):
        key = "M0-4i"
        valid = self.archive(key)
        tasks.check_approvals(self.root, {key: valid})
        self.assertEqual(valid["tested_revision"], "b"*40)
        for changes in (dict(reviewed_by="Builder"), dict(task="M0-4h"), dict(scope="发行"),
                        dict(review_id=""), dict(reviewed_on="2026-02-30"), dict(artifact_sha256=""),
                        dict(dirty=True), dict(checks=[]), dict(raw_log="private")):
            with self.subTest(fields=changes), self.assertRaises(ValueError):
                tasks.check_approvals(self.root, {key: self.archive(key, **changes)})
        path = self.root / "docs" / valid["evidence_links"][0]
        path.write_bytes(path.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "altered"):
            tasks.check_approvals(self.root, {key: valid})
        path.unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            tasks.check_approvals(self.root, {key: valid})

    def test_consecutive_registrations_and_unrelated_changes(self):
        def git(*args):
            return subprocess.check_output(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                                            "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false",
                                            *args], cwd=self.root, text=True).strip()

        def commit():
            git("add", "docs")
            git("commit", "-qm", "fixture")
            return git("rev-parse", "HEAD")

        git("init", "-q")
        folder = self.root / "docs"
        folder.mkdir()
        checklist, results = folder / "TASKS.md", folder / "ACCEPTANCE.md"
        checklist.write_text(self.checklist, encoding="utf-8")
        results.write_text(self.rows, encoding="utf-8")
        for name, page in (("FEATURES", self.features), ("ARCHITECTURE-ACCEPTANCE", self.scenarios)):
            (folder / (name + ".md")).write_text(page, encoding="utf-8")
        candidate = commit()
        registered = {}
        for key in ("M0-4a", "M0-4b"):
            row = self.archive(key, base=candidate, revision=candidate)
            registered[key] = row
            tasks.check_approvals(self.root, {key: row})
            pages = tasks.registration_pages(checklist.read_text(encoding="utf-8"),
                                             results.read_text(encoding="utf-8"), key, row["evidence_links"][0])
            checklist.write_text(pages[0], encoding="utf-8")
            results.write_text(pages[1], encoding="utf-8")
            head = commit()
            args = SimpleNamespace(id=key, verify=None, registration=True, base=None)
            output = io.StringIO()
            with redirect_stdout(output):
                tasks.print_task(self.root, args, (head, False))
            self.assertEqual(json.loads(output.getvalue())["evidence"], "registration_valid")
        with self.assertRaises(ValueError):
            tasks.check_registration(self.root, row | {"tested_revision": "0"*40}, head)
        checklist.write_text(pages[0] + "unrelated change\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "differs"):
            tasks.check_registration(self.root, row, commit())
        (folder / "extra.md").write_text("other", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "beyond"):
            tasks.check_registration(self.root, row, commit())

        tasks.check_history(self.root, registered)
        removed = registered.pop("M0-4b")["evidence_links"][0]
        (folder / removed).unlink()
        results.write_text(self.rows, encoding="utf-8")
        commit()
        with self.assertRaisesRegex(ValueError, "lost historical receipt.*M0-4b"):
            tasks.check_history(self.root, registered, full=True)

    def test_history_integrity_and_read_only_recovery(self):
        records = {k: r.copy() for k, r in self.records.items()}
        key = "M0-1a"
        records[key] = self.archive(key)
        path = self.root / "docs" / records[key]["evidence_links"][0]
        with self.assertRaisesRegex(ValueError, "unreferenced"):
            tasks.check_history(self.root, {})
        path.write_bytes(path.read_bytes() + b" ")
        for name in ("FEATURES", "TASKS", "ACCEPTANCE", "ARCHITECTURE-ACCEPTANCE"):
            (self.root / "docs" / (name + ".md")).write_bytes((ROOT / "docs" / (name + ".md")).read_bytes())
        with patch.object(tasks, "read_registers", return_value=({}, records)):
            self.assertEqual(tasks.task_context(self.root, "ready", ("a"*40, False))["tasks"], [])
            for query in (key, "M0-4a"):
                context = tasks.task_context(self.root, query, ("a"*40, False))
                self.assertEqual(context["evidence"], "invalid")
                self.assertTrue(context["tasks"][0]["affected_tasks"])
                with self.assertRaisesRegex(ValueError, "invalid"):
                    tasks.verify_evidence(context, {}, "a"*40)
        records[key]["status"] = "待验"
        with self.assertRaisesRegex(ValueError, "altered"):
            tasks.check_approvals(self.root, records)
        path.unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            tasks.check_approvals(self.root, records)

    def test_pptx_impact_and_scenario_follow_decision_and_fail_safe(self):
        for decision in ("included", "deferred", "damaged"):
            state = {"M0-6e": {"pptx": decision}}
            def approved(*args):
                if decision == "damaged":
                    raise ValueError("bad evidence")
                return state
            with self.subTest(decision=decision), patch.object(tasks, "check_approvals", side_effect=approved):
                row, = tasks.task_context(ROOT, "M3-2f", ("a"*40, False))["tasks"]
                self.assertEqual("V06" in row["scenarios"], decision != "deferred")
                self.assertEqual("M3-2h" in row["affected_tasks"], decision != "deferred")
                if decision == "included":
                    sdk, = tasks.task_context(ROOT, "M3-2h", ("a"*40, False))["tasks"]
                    self.assertIn("M3-2f", sdk["blocked_by"])
                    self.assertIn("M5-2c", row["affected_tasks"])

    def test_common_source_conditional_pptx_and_release_identity(self):
        a, b = "M0-1a", "M0-1b"
        with self.assertRaisesRegex(ValueError, "baseline"):
            tasks.check_approvals(self.root, {a: self.archive(a), b: self.archive(b, baseline_sha256="8"*64)})
        probe, sdk, converter = "M0-6e", "M3-2h", "M3-2f"
        pair = {probe: self.archive(probe, pptx="included"), sdk: self.archive(sdk)}
        with self.assertRaisesRegex(ValueError, "PPTX"):
            tasks.check_approvals(self.root, pair)
        tasks.check_approvals(self.root, pair | {converter: self.archive(converter)})
        tasks.check_approvals(self.root, pair | {probe: self.archive(probe)})
        with self.assertRaisesRegex(ValueError, "PPTX"):
            tasks.check_approvals(self.root, {probe: self.archive(probe, pptx=None)})
        keys = ("M5-1e", "M5-2a", "M5-2b", "M5-2c")
        receipts = self.candidate_chain({}, [])
        tasks.check_approvals(self.root, receipts)
        for k in keys:
            for fields in (dict(revision="e"*40), dict(artifact_sha256="d"*64),
                           dict(support_sha256="e"*64), dict(enabled=["M4-2e"]),
                           dict(coverage_sha256="b"*64), dict(enabled=["M5-1e"])):
                with self.subTest(k=k, field=list(fields)), self.assertRaises(ValueError):
                    current = tasks.read_receipt(self.root, k, receipts[k]["evidence_links"][0])
                    tasks.check_approvals(self.root, receipts | {k: self.archive(k, **(current | fields))})

    def candidate_chain(self, prior, enabled):
        final = {}
        for key in tasks.CANDIDATE:
            digest = tasks.coverage_digest(prior | final, enabled, key)
            final[key] = self.archive(key, enabled=enabled, coverage_sha256=digest)
        return final

    def test_release_binds_resigned_results_including_the_previous_phase(self):
        prior = {k: self.archive(k) for k in self.desktop - set(tasks.CANDIDATE)}
        chain = prior | self.candidate_chain(prior, [])
        tasks.check_approvals(self.root, chain)
        for key in ("M5-1b", "M5-1j", "M5-1k", "M5-1e", "M5-2a", "M5-2b"):
            row = chain[key]
            record = tasks.read_receipt(self.root, key, row["evidence_links"][0])
            changed = self.archive(key, **(record | {"review_id": "new-review"}))
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "coverage"):
                tasks.check_approvals(self.root, chain | {key: changed})

    def test_complete_desktop_candidate_with_and_without_pptx(self):
        prior = {k: self.archive(k) for k in self.desktop - set(tasks.CANDIDATE)}
        for decision, expected in (("deferred", []), ("included", ["M3-2f"])):
            prior["M0-6e"] = self.archive("M0-6e", pptx=decision)
            prior["M3-2f"] = self.archive("M3-2f")
            for enabled in ([], ["M3-2f"]):
                final = self.candidate_chain(prior, enabled)
                with self.subTest(decision=decision, enabled=enabled):
                    if enabled == expected:
                        tasks.check_approvals(self.root, prior | final)
                    else:
                        with self.assertRaisesRegex(ValueError, "PPTX scope mismatch"):
                            tasks.check_approvals(self.root, prior | final)

    def test_candidate_reopened_and_resigned_earlier_results(self):
        key, final = "M2-1j", "M5-1e"
        prior = {key: self.archive(key)}
        receipt = self.archive(final, coverage_sha256=tasks.coverage_digest(prior, []))
        tasks.check_approvals(self.root, prior | {final: receipt})
        for changes in (dict(status="失败"), self.archive(key, review_id="different")):
            with self.assertRaisesRegex(ValueError, "coverage"):
                tasks.check_approvals(self.root, {key: prior[key] | changes, final: receipt})

    def test_enabled_delivery_and_platform_floor(self):
        text, attachment = "M4-2e", "M4-2f"
        optional = {k: self.archive(k) for k in (text, attachment)}
        for enabled, valid in (([text], True), ([attachment], False), ([text, attachment], True),
                               ([text, text], False), ([attachment, text], False)):
            candidate = self.archive("M5-1e", enabled=enabled, coverage_sha256=tasks.coverage_digest(optional, enabled))
            with self.subTest(enabled=enabled):
                submitted = optional | {"M5-1e": candidate}
                if valid:
                    tasks.check_approvals(self.root, submitted)
                else:
                    with self.assertRaises(ValueError):
                        tasks.check_approvals(self.root, submitted)
        for key in ("M0-6d", "M3-2h", "M4-1b", "M3-2d"):
            checks = [dict(id=k, status="passed", matched=1, sha256="e"*64)
                      for k in ("local", "ci", "package")]
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "platform|Missing checks"):
                tasks.check_approvals(self.root, {key: self.archive(key, checks=checks)})
        checks.append(dict(id="linux-wayland", status="passed", matched=1, sha256="e"*64))
        tasks.check_approvals(self.root, {"M0-6d": self.archive("M0-6d", checks=checks)})

    def test_sync_delivery_requires_recovery_revocation_and_disaster_recovery(self):
        # Preserve the test execution prerequisite chain M4-1e -> M4-1b -> M4-1c -> M4-1d.
        self.assertIn("M4-1e", self.records["M4-1b"]["requires"])
        self.assertIn("M4-1b", self.records["M4-1c"]["requires"])
        self.assertIn("M4-1c", self.records["M4-1d"]["requires"])
        self.assertNotIn("M4-1c", self.records["M4-1b"]["requires"])
        self.assertNotIn("M4-1d", self.records["M4-1b"]["requires"])

        prior = {k: self.archive(k) for k in self.desktop - set(tasks.CANDIDATE)}
        sync_group = {k: self.archive(k) for k in ("M4-1b", "M4-1c", "M4-1d", "M4-1e")}
        all_approved = prior | sync_group

        cases = (
            (["M4-1e"], True),
            (["M4-1b"], False),
            (["M4-1b", "M4-1e"], False),
            (["M4-1b", "M4-1c", "M4-1e"], False),
            (["M4-1b", "M4-1c", "M4-1d", "M4-1e"], True),
            (["M4-1c", "M4-1e"], False),
            (["M4-1d", "M4-1e"], False),
            (["M4-1b", "M4-1d", "M4-1e"], False),
            (["M4-1c", "M4-1d", "M4-1e"], False),
            (["M4-1b", "M4-1c", "M4-1d"], False),
            (["M4-1c"], False),
            (["M4-1d"], False),
        )
        for enabled, valid in cases:
            final = self.candidate_chain(all_approved, enabled)
            submitted = all_approved | final
            with self.subTest(path="check_approvals", enabled=enabled):
                if valid:
                    tasks.check_approvals(self.root, submitted)
                else:
                    with self.assertRaisesRegex(ValueError, "incomplete sync delivery"):
                        tasks.check_approvals(self.root, submitted)
            # Also verify check_consistency directly so no caller can bypass check_receipt.
            parsed = {k: tasks.read_receipt(self.root, k, row["evidence_links"][0]) for k, row in submitted.items()}
            with self.subTest(path="check_consistency", enabled=enabled):
                if valid:
                    tasks.check_consistency(submitted, parsed)
                else:
                    with self.assertRaisesRegex(ValueError, "incomplete sync delivery"):
                        tasks.check_consistency(submitted, parsed)
            # Also verify standalone check_receipt (used by scripts/release/redelivery.py).
            with self.subTest(path="check_receipt", enabled=enabled):
                if valid:
                    tasks.check_receipt("M5-2b", submitted["M5-2b"], parsed["M5-2b"])
                else:
                    with self.assertRaisesRegex(ValueError, "incomplete sync delivery"):
                        tasks.check_receipt("M5-2b", submitted["M5-2b"], parsed["M5-2b"])

        # Enabling all four still fails if any member lacks an approved receipt.
        full_sync = ["M4-1b", "M4-1c", "M4-1d", "M4-1e"]
        full_chain = self.candidate_chain(all_approved, full_sync)
        for missing in ("M4-1b", "M4-1c", "M4-1d", "M4-1e"):
            without = {k: v for k, v in (all_approved | full_chain).items() if k != missing}
            with self.subTest(missing_receipt=missing), self.assertRaisesRegex(ValueError, "unapproved enabled"):
                tasks.check_approvals(self.root, without)

        # Resigning M4-1c or M4-1d invalidates the coupled candidate coverage digest.
        for changed_key in ("M4-1c", "M4-1d"):
            with self.subTest(resigned=changed_key), self.assertRaisesRegex(ValueError, "coverage"):
                tasks.check_approvals(self.root, all_approved | full_chain | {
                    changed_key: self.archive(changed_key, review_id="new-review")})

    def test_webview_investigation_is_evidence_only(self):
        probe, feature = "M0-6d", "M3-2m"
        prior = {k: self.archive(k) for k in (probe, feature)}
        chain = prior | self.candidate_chain(prior, [feature])
        tasks.check_approvals(self.root, chain)
        with self.assertRaisesRegex(ValueError, "coverage"):
            tasks.check_approvals(self.root, chain | {probe: self.archive(probe, review_id="new")})
        with self.assertRaisesRegex(ValueError, "WebView"):
            tasks.check_approvals(self.root, prior | self.candidate_chain(prior, [probe]))
        checks = [dict(id=k, status="passed", matched=1, sha256="a"*64)
                  for k in ("local", "ci", *tasks.DESKTOP)]
        with self.assertRaisesRegex(ValueError, "webview-resolution"):
            tasks.check_approvals(self.root, {feature: self.archive(feature, checks=checks)})

    def test_frozen_inputs_and_published_files(self):
        key = "M3-2j"
        tasks.check_approvals(self.root, {key: self.archive(key)})
        for item in tasks.CHALLENGE_INPUTS:
            with self.subTest(item=item), self.assertRaisesRegex(ValueError, "inputs"):
                tasks.check_approvals(self.root, {key: self.archive(
                    key, inputs=dict.fromkeys(tasks.CHALLENGE_INPUTS - {item}, "f"*64))})
        c = "M5-2c"
        chain = self.candidate_chain({}, [])
        tasks.check_approvals(self.root, chain)
        digest = tasks.coverage_digest(chain, [], c)
        with self.assertRaisesRegex(ValueError, "missing prior"):
            tasks.check_approvals(self.root, {c: self.archive(c)})
        for change in (dict(revision="c"*40), dict(artifact_sha256="a"*64), dict(packages={}),
                       dict(packages=dict.fromkeys(tasks.RELEASE_FILES, "e"*64) | {"linux-x64-appimage": "a"*64})):
            with self.subTest(fields=change), self.assertRaises(ValueError):
                tasks.check_approvals(self.root, chain | {c: self.archive(c, coverage_sha256=digest, **change)})


if __name__ == "__main__":
    unittest.main()
