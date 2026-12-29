"""Exercise the Checks result policy offline with independent job records."""

from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest
from unittest.mock import patch


def load_script(name):
    spec = spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


changes = load_script("ci-changes")
summary = load_script("ci-summary")
PR = "pull_request"
QUEUE = "merge_group"
FLAGS = ("docs_only", "scripts_only", "official_plugins_changed")


def success(*steps):
    return {"result": "success", "outputs": dict.fromkeys(steps, "success")}


def run_record(event=QUEUE, mode="rebuild"):
    jobs = {
        "changes": success(),
        "official-plugins": success("rebuild"),
        "wasm-fixtures": success("verify"),
        "linux-headless": success("tests"),
        "linux-native": success("x11", "wayland"),
        "macos": success("project", "arm64", "intel"),
        "windows-media": success(),
        "windows": success("project", "playback"),
        "advisories": success() if event == "schedule" else {"result": "skipped"},
    }
    jobs["changes"]["outputs"] = dict(zip(FLAGS, {
        "docs": ("true", "false", "false"),
        "scripts": ("false", "true", "false"),
        "platforms": ("false", "false", "false"),
        "rebuild": ("false", "false", "true"),
    }[mode]))
    if event == PR:
        del jobs["macos"]["outputs"]["intel"]
    if mode != "rebuild":
        jobs["official-plugins"] = success("verify")
    if mode in ("scripts", "docs"):
        jobs["linux-headless"] = {"result": "skipped"}
        jobs["linux-native"] = {"result": "skipped"}
        jobs["wasm-fixtures"] = success()
        for job in ("windows", "macos"):
            jobs[job] = success("project") if mode == "scripts" else success()
    if mode == "docs":
        jobs["official-plugins"] = success()
    return jobs


class ChecksSummaryTests(unittest.TestCase):
    def test_classifier_examples_and_shallow_pr(self):
        crates = changes.official_crates((changes.ROOT / changes.PLUGIN_BUILDER).read_bytes())
        for paths, mode in (
            (["docs/TASKS.md"], "docs"),
            (["scripts/test_ci_summary.py"], "scripts"),
            ([".github/ISSUE_TEMPLATE/bug.yml"], "platforms"),
            (["contracts/plugin.json"], "rebuild"),
            (["contracts/old/example.md", "docs/new/example.md"], "rebuild"),
        ):
            with self.subTest(paths=paths):
                record = run_record(PR, mode)
                plan = changes.classify(paths, crates)
                self.assertEqual(record["changes"]["outputs"],
                                 {key: str(getattr(plan, key)).lower() for key in FLAGS})
                self.assertEqual(summary.summarize(PR, record)[1], [])
        with patch.object(changes, "commit", side_effect=["head", "base", ValueError()]):
            self.assertEqual(changes.select(PR, None, None)[:3], (False, False, True))

    def test_only_explicit_job_level_skips_are_valid(self):
        for event, mode in ((QUEUE, "rebuild"), (PR, "docs"), (PR, "scripts"), (PR, "platforms"),
                            (PR, "rebuild"), ("push", "rebuild"), ("workflow_dispatch", "rebuild"),
                            ("schedule", "rebuild")):
            record = run_record(event, mode)
            self.assertEqual(summary.summarize(event, record)[1], [])
            for job, result in record.items():
                for value in (None, "skipped", "failure", "cancelled", "success", "neutral"):
                    if value == result["result"]:
                        continue
                    with self.subTest(event=event, mode=mode, job=job, value=value):
                        bad = record.copy()
                        if value is None:
                            del bad[job]
                        else:
                            bad[job] = dict(result, result=value)
                        if job == "changes":
                            with self.assertRaises(ValueError):
                                summary.summarize(event, bad)
                        else:
                            self.assertIn(job, " ".join(summary.summarize(event, bad)[1]))

    def test_successful_jobs_still_need_actual_platform_results(self):
        for event, mode in ((QUEUE, "rebuild"), (PR, "scripts"), (PR, "platforms")):
            for job, result in run_record(event, mode).items():
                if job == "changes":
                    continue
                for step in result.get("outputs", {}):
                    for value in (None, "skipped", "failure", "cancelled", True):
                        with self.subTest(event=event, mode=mode, job=job, step=step, value=value):
                            bad = run_record(event, mode)
                            if value is None:
                                del bad[job]["outputs"][step]
                            else:
                                bad[job]["outputs"][step] = value
                            self.assertIn(f"{job}.{step}", " ".join(summary.summarize(event, bad)[1]))
        docs = run_record(PR, "docs")
        docs["macos"]["outputs"] = {"project": "skipped", "arm64": "skipped"}
        self.assertEqual(summary.summarize(PR, docs)[1], [])
        docs["macos"]["outputs"]["intel"] = "success"
        self.assertTrue(summary.summarize(PR, docs)[1])

    def test_invalid_plans_cannot_reduce_coverage(self):
        for event in (QUEUE, "push", "schedule", "workflow_dispatch", "pull_request_target"):
            for mode in ("docs", "scripts", "platforms"):
                with self.assertRaises(ValueError):
                    summary.summarize(event, run_record(PR, mode))
        for flag in FLAGS:
            for invalid in (None, True, "TRUE", "", "0"):
                bad = run_record(PR)
                bad["changes"]["outputs"][flag] = invalid
                with self.assertRaises(ValueError):
                    summary.summarize(PR, bad)
        bad = run_record(PR)
        bad["changes"]["outputs"]["docs_only"] = "true"
        with self.assertRaises(ValueError):
            summary.summarize(PR, bad)

    def test_queue_requires_the_advertised_head(self):
        env = dict(CHECKS_BASE="b" * 40, GITHUB_SHA="c" * 40)
        self.assertIn(env["GITHUB_SHA"], summary.revisions(PR, env))
        for head in (None, "a" * 40):
            with self.assertRaises(ValueError):
                summary.revisions(QUEUE, dict(env, CHECKS_QUEUE_HEAD=head))
        env["CHECKS_QUEUE_HEAD"] = env["GITHUB_SHA"]
        self.assertIn(env["CHECKS_BASE"], summary.revisions(QUEUE, env))
        for key in ("CHECKS_BASE", "GITHUB_SHA"):
            with self.assertRaises(ValueError):
                summary.revisions(PR, dict(env, **{key: ""}))

    def test_command_exit_status_and_untrusted_input(self):
        good = json.dumps(run_record())
        for raw, expected in (
            (good, 0), ("", 1), ("null", 1), ("[]", 1), ("{}", 1),
            (good.replace('"changes":', '"changes": {}, "changes":'), 1),
            (json.dumps(dict(run_record(), windows={"result": "::error::untrusted"})), 1),
            (json.dumps(dict(run_record(), extra=success())), 1),
            (json.dumps(dict(run_record(), windows={"result": "cancelled"})), 1),
        ):
            result = subprocess.run(
                [sys.executable, "-I", "-B", summary.__file__],
                env=dict(os.environ, GITHUB_EVENT_NAME=QUEUE, CHECKS_NEEDS=raw,
                         CHECKS_BASE="a" * 40, GITHUB_SHA="b" * 40, CHECKS_QUEUE_HEAD="b" * 40),
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, expected, result.stdout)
            self.assertNotIn("untrusted", result.stdout)
            self.assertEqual(result.stderr, "")

    def test_workflow_always_consumes_all_jobs(self):
        text = (changes.ROOT / ".github/workflows/check.yml").read_text(encoding="utf-8")
        jobs = text.split("\njobs:\n", 1)[1]
        parts = re.split(r"^  ([\w-]+):$", jobs, flags=re.M)
        self.assertCountEqual(parts[1::2], [*run_record(), "checks-summary"])
        blocks = dict(zip(parts[1::2], parts[2::2]))
        block = blocks["checks-summary"]
        self.assertIn("    name: Next checks summary\n", block)
        self.assertIn("    if: ${{ always() }}\n", block)
        self.assertIn("CHECKS_NEEDS: ${{ toJSON(needs) }}", block)
        self.assertIn("CHECKS_BASE: ${{ github.event.pull_request.base.sha || github.event.merge_group.base_sha }}", block)
        self.assertIn("CHECKS_QUEUE_HEAD: ${{ github.event.merge_group.head_sha }}", block)
        self.assertIn('test "$(git rev-parse HEAD)" = "$GITHUB_SHA"', block)
        self.assertIn("python3 -I -B scripts/ci-summary.py", block)
        self.assertNotIn("continue-on-error", block)
        self.assertNotIn("secrets.", block)
        self.assertIn("persist-credentials: false", block)
        self.assertCountEqual(re.search(r"needs: \[([^\]]+)\]", block)[1].split(", "), run_record())
        self.assertIn("set -euo pipefail", block)
        for job, steps in {
            "official-plugins": {"verify": "verify", "rebuild": "rebuild"},
            "wasm-fixtures": {"verify": "verify"},
            "linux-headless": {"tests": "portable_tests"},
            "linux-native": {"x11": "x11", "wayland": "wayland"},
            "macos": {"project": "project_checks", "arm64": "playback_tests", "intel": "playback_tests"},
            "windows": {"project": "project_checks", "playback": "playback_tests"},
        }.items():
            header, body = blocks[job].split("    steps:\n", 1)
            for output, step in steps.items():
                value = f"steps.{step}.outcome"
                if job == "macos":
                    arch = "X64" if output == "intel" else "ARM64"
                    value = f"runner.os == 'macOS' && runner.arch == '{arch}' && {value} || ''"
                elif job in ("linux-native", "windows"):
                    os_name = "Linux" if job == "linux-native" else "Windows"
                    value = f"runner.os == '{os_name}' && runner.arch == 'X64' && {value} || ''"
                self.assertIn(f"      {output}: " + "${{ " + value + " }}\n", header)
                self.assertIn(f"        id: {step}\n", body)


if __name__ == "__main__":
    unittest.main()
