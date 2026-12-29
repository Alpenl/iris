"""Offline change-control exercises. Mutations never rewrite the real registers."""
from datetime import date
from hashlib import sha256
import json
from pathlib import Path
import re
import tempfile
import unittest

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
        self.assertEqual(set(self.records["M0-3e"]["requires"]), {"M0-1a", "M0-3c", "M0-3d"})
        self.assertNotIn("M4-2a", self.records["M4-2b"]["requires"])
        self.assertEqual(set(self.records["M5-2a"]["requires"]), self.desktop - {"M5-2a", "M5-2b", "M5-2c"})
        self.assertEqual(len(self.desktop), 93)
        self.assertEqual(len(tasks.INDEPENDENT), 23)

    def test_actual_approved_receipts_and_impact(self):
        pages = [(ROOT / "docs" / (n + ".md")).read_text(encoding="utf-8")
                 for n in ("FEATURES", "TASKS", "ACCEPTANCE")]
        _, actual = tasks.read_registers(*pages)
        tasks.check_approvals(ROOT, actual)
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
        if key in ("M5-2b", "M5-2c"):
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

    def test_frozen_inputs_and_published_files(self):
        key = "M3-2j"
        tasks.check_approvals(self.root, {key: self.archive(key)})
        for item in tasks.CHALLENGE_INPUTS:
            with self.subTest(item=item), self.assertRaisesRegex(ValueError, "inputs"):
                tasks.check_approvals(self.root, {key: self.archive(
                    key, inputs=dict.fromkeys(tasks.CHALLENGE_INPUTS - {item}, "f"*64))})
        b, c = "M5-2b", "M5-2c"
        before = self.archive(b)
        tasks.check_approvals(self.root, {b: before, c: self.archive(c)})
        for change in (dict(revision="c"*40), dict(artifact_sha256="a"*64), dict(packages={}),
                       dict(packages=dict.fromkeys(tasks.RELEASE_FILES, "e"*64) | {"linux-x64-appimage": "a"*64})):
            with self.subTest(fields=change), self.assertRaises(ValueError):
                tasks.check_approvals(self.root, {b: before, c: self.archive(c, **change)})
