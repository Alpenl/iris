"""The old release is exercised online by the non-publishing Release build."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent / "release"))
import verify_upgrade as upgrade


class UpgradeTests(unittest.TestCase):
    def test_notice_is_separate_from_full_and_delta_replay(self):
        notes = "Install separately. Keep your current profile."
        notice = upgrade.migration_notice("0.0.67", "0.0.70", notes)
        self.assertEqual(notice, {"schema": 1, "version": "0.0.70", "tag": "v0.0.70", "notes": notes,
                                  "html_url": "https://github.com/Alpenl/iris/releases/tag/v0.0.70", "assets": []})
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "latest.json").write_text(json.dumps(notice), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "cannot serve"):
                upgrade.run_previous(root, root, "0.0.67", "0.0.70")
        for version, text in (("0.0.67", notes), ("0.0.66", notes), ("0.1.0", notes),
                              ("v0.0.70", notes), ("0.0.70", " ")):
            with self.subTest(version=version), self.assertRaises(ValueError):
                upgrade.migration_notice("0.0.67", version, text)

    def test_dry_run_selects_a_stable_numeric_pair(self):
        releases = [{"tag_name": name, "draft": draft, "prerelease": prerelease}
                    for name, draft, prerelease in [
                        ("v0.0.9", False, False), ("v0.0.10", False, False),
                        ("v0.0.8", False, False), ("v0.0.11", True, False),
                        ("v0.0.12", False, True), ("other", False, False),
                    ]]
        with patch.object(upgrade.subprocess, "check_output", return_value=json.dumps(releases)):
            self.assertEqual(upgrade.latest_pair("owner/repo"), ("0.0.9", "0.0.10"))
        for invalid in ("0.01.0", "v0.1.2", "../0.1.2", "1.0.0-rc", "HEAD", "0.1.0\n"):
            with self.assertRaises(ValueError):
                upgrade.semver(invalid)

    def test_missing_delta_does_not_turn_into_full_only_success(self):
        row = {"platform": "windows-x86_64", "from_version": "0.0.9", "inno_compatible": True,
               "name": "Iris-0.0.9-to-0.0.10-windows-x86_64.delta.zip"}
        self.assertEqual(upgrade.expected_deltas({"deltas": [row]}, "0.0.9", "0.0.10"),
                         {"windows-x86_64": row["name"], "inno": row["name"]})
        self.assertNotIn("inno", upgrade.expected_deltas(
            {"deltas": [dict(row, inno_compatible=False)]}, "0.0.9", "0.0.10"))
        for rows in ([row, row], [dict(row, from_version="0.0.8")],
                     [dict(row, name="../untrusted.zip")], [dict(row, platform="other")], [1]):
            with self.assertRaises(ValueError):
                upgrade.expected_deltas({"deltas": rows}, "0.0.9", "0.0.10")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / "latest.json").write_text(json.dumps({"assets": [{"name": "Iris.zip"}], "deltas": [row]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "missing or unlisted"):
                upgrade.run_previous(path, path, "0.0.9", "0.0.10")
            (path / "latest.json").write_text('{"assets": [{"name": "Iris.zip"}]}', encoding="utf-8")
            (path / row["name"]).touch()
            with self.assertRaisesRegex(ValueError, "missing or unlisted"):
                upgrade.run_previous(path, path, "0.0.9", "0.0.10")

    def test_requires_one_nonempty_run_and_every_target_with_matching_evidence(self):
        records = [{"target": p, "full": f"Iris-0.0.10-{p}.zip", "delta": None, "compared_files": None}
                   for p in upgrade.PLATFORMS]
        records.append(dict(records[-1], target="inno", full="Iris-0.0.10-windows-x86_64-setup.exe"))
        summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out\n"

        def output(rows):
            return "IRIS_UPGRADE_OK " + json.dumps(rows) + "\n" + summary

        good = output(records)
        self.assertEqual(upgrade.checked_results(good, {}, "0.0.10"), records)
        for invalid in (summary, good + good, good.replace("1 passed", "0 passed"), output(records[:-1]),
                        output(records[1:] + [records[0]]), good.replace("arm64.zip", "other.zip")):
            with self.assertRaises(ValueError):
                upgrade.checked_results(invalid, {}, "0.0.10")
        patch_name = "Iris-0.0.9-to-0.0.10-macos-arm64.delta.zip"
        deltas = {"macos-arm64": patch_name}
        for count in (None, 0, True, -4):
            records[0].update(delta=patch_name, compared_files=count)
            with self.assertRaises(ValueError):
                upgrade.checked_results(output(records), deltas, "0.0.10")
        records[0].update(compared_files=100)
        self.assertEqual(upgrade.checked_results(output(records), deltas, "0.0.10"), records)

    def test_old_client_isolated_from_ci_secrets(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / "latest.json").write_text('{"assets": [{"name": "Iris.zip"}]}', encoding="utf-8")
            with (patch.object(upgrade, "unpack_prior", return_value="c" * 40),
                  patch.dict(upgrade.os.environ, {"GH_TOKEN": "no", "IRIS_UPDATE_SIGNING_KEY": "no",
                                                  "IRIS_SETTINGS": "no", "RUSTC_WRAPPER": "no"}),
                  patch.object(upgrade.subprocess, "run") as run):
                run.return_value.stdout = ""
                with self.assertRaisesRegex(ValueError, "old-client"):
                    upgrade.run_previous(path, path, "0.0.9", "0.0.10")
                self.assertIn(upgrade.CASE, run.call_args.args[0])
                self.assertFalse({"GH_TOKEN", "IRIS_UPDATE_SIGNING_KEY", "IRIS_SETTINGS", "RUSTC_WRAPPER"}
                                 & run.call_args.kwargs["env"].keys())


if __name__ == "__main__":
    unittest.main()
