"""Exercise the CLI against temporary commits and offline, independently sampled frames."""
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import behavior_candidate as candidate  # noqa: E402
import behavior_walk as walk  # noqa: E402
import run_evidence as evidence  # noqa: E402
from test_behavior_walk import sample, trial  # noqa: E402


SOURCE = "apps/desktop/src/ui/navigation.rs"
GOOD = "fn next() -> usize { 2 }\n" + "\n" * 10 + "#[cfg(test)]\nmod tests {\n    const INDEX: usize = 2;\n}\n"
BAD = GOOD.replace("{ 2 }", "{ 0 }")


def wrong(steps):
    result = trial(steps)
    if "right" in steps:
        stop = steps.index("right")
        result["frames"] = result["frames"][:stop + 1]
        result["frames"][-1].update(index=0, samples=[sample(0), sample(0)])
    return result


class CandidateTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.dict(os.environ, GITHUB_ACTIONS="false"))
        self.enterContext(patch.object(evidence, "host", return_value=("macos", "arm64")))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.repo, self.fixed, self.out = (self.root / name for name in ("bad", "fix", "proposal"))
        self.repo.mkdir()
        self.git(self.repo, "init", "-q")
        self.git(self.repo, "config", "user.name", "Fixture")
        self.git(self.repo, "config", "user.email", "fixture@example.invalid")
        for name in candidate.CHECKS:
            path = self.repo / "scripts" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(candidate.SCRIPTS / name, path)
        self.source = self.repo / SOURCE
        self.source.parent.mkdir(parents=True)
        self.source.write_text(GOOD)
        self.good = self.commit(self.repo)
        self.publish("good", self.repo)
        self.source.write_text(BAD)
        self.bad = self.commit(self.repo)
        self.publish("bad", self.repo, wrong)

    def git(self, tree, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        return subprocess.check_output(["git", *args], cwd=tree, env=env).decode().strip()

    def commit(self, tree):
        self.git(tree, "add", ".")
        self.git(tree, "commit", "-qm", "fixture")
        return self.git(tree, "rev-parse", "HEAD")

    def publish(self, name, tree, play=trial, seed=18):
        binary = self.root / ("fixed.bin" if tree == self.fixed else name + ".bin")
        binary.write_bytes(b"changed" if name == "bad" else b"original")
        with (patch.object(walk, "ROOT", tree),
              patch.object(walk, "play", side_effect=lambda _, paths, steps: play(steps))):
            walk.collect(binary, self.root / (name + ".json"), seed)

    def command(self, expected="unconfirmed", *, verify=False, **changes):
        flags = dict(repo=self.repo, good="good.json", bad="bad.json", out=self.out,
                     good_binary="good.bin", bad_binary="bad.bin")
        if verify:
            flags.update(candidate_repo=self.fixed, candidate="fixed.json", neighbor="neighbor.json",
                         candidate_binary="fixed.bin")
        args = ["verify" if verify else "propose"]
        for key, path in (flags | changes).items():
            args.extend(["--" + key.replace("_", "-"), str(self.root / path)])
        with redirect_stdout(StringIO()) as stdout:
            code = candidate.main(args)
        self.assertNotIn(str(self.root), stdout.getvalue())
        report = json.loads(stdout.getvalue())
        self.assertEqual(report["status"], expected, report.get("reason"))
        self.assertEqual(code, 2 if expected == "unconfirmed" else 0)
        return report

    def apply_in_fixture(self, extra=False):
        self.git(self.repo, "worktree", "add", "--detach", "-q", self.fixed, self.bad)
        self.git(self.fixed, "apply", self.out / "candidate.patch")
        if extra:
            (self.fixed / "Cargo.toml").write_text("extra")
        self.commit(self.fixed)
        self.publish("fixed", self.fixed)
        self.publish("neighbor", self.fixed, seed=17)

    def test_only_a_distinct_clean_child_with_both_controls_passes(self):
        index = self.repo / ".git/index"
        before = index.read_bytes()
        data = self.command("review-required")
        self.assertEqual(data["bad"]["shortest"], [*walk.SETUP, "right"])
        self.assertEqual(data, json.loads((self.out / "proposal.json").read_bytes()))
        self.assertEqual(data["patch_sha256"], evidence.file_sha256(self.out / "candidate.patch"))
        self.assertEqual(index.read_bytes(), before)
        self.assertEqual(self.source.read_text(), BAD)
        self.apply_in_fixture()
        result = self.command("locally-verified", verify=True)
        self.assertEqual(result["candidate"]["control"], data["good"]["control"])
        self.assertEqual(result["neighbor"]["seed"], 17)
        self.command(verify=True, neighbor="fixed.json")
        self.command(verify=True, candidate_repo=self.repo)
        self.command(verify=True, candidate_binary="bad.bin")
        fixed_meta = evidence.evidence_path(self.root / "fixed.json")
        saved = fixed_meta.read_bytes()
        copied = json.loads(evidence.evidence_path(self.root / "good.json").read_bytes())
        copied["source_commit"] = result["candidate"]["source_commit"]
        evidence.write_json(fixed_meta, copied)
        self.assertEqual(self.command(verify=True)["reason"], "reused-record")
        fixed_meta.write_bytes(saved)
        (self.fixed / "untracked").write_text("dirty")
        self.command(verify=True)
        self.assertEqual(self.source.read_text(), BAD)

    def test_different_tree_tampering_or_lost_counterexample_cannot_pass(self):
        self.command("review-required")
        self.apply_in_fixture(extra=True)
        self.assertEqual(self.command(verify=True)["reason"], "unexpected-candidate-tree")
        for name in ("proposal.json", "candidate.patch"):
            path = self.out / name
            saved = path.read_bytes()
            path.write_bytes(saved + b"\n")
            self.assertEqual(self.command(verify=True)["reason"], "proposal-changed")
            path.write_bytes(saved)
        (self.root / "bad.json").unlink()
        self.assertEqual(self.command(verify=True)["reason"], "unavailable-or-invalid-evidence")

    def test_rechecks_raw_frames_inputs_and_source_even_with_rebound_digests(self):
        path = self.root / "good.json"
        meta, raw = evidence.load_evidence(path, walk.KIND)
        for edit in (
            lambda m, r: r["trials"][0]["frames"].pop(),
            lambda m, r: r["trials"][1]["frames"][-1].update(samples=[]),
            lambda m, r: r["trials"][1].update(exit_code=1),
            lambda m, r: r.update(control=None),
            lambda m, r: r["fixtures"].update({"a.png": "a" * 64}),
            lambda m, r: m.update(source_dirty=True),
            lambda m, r: m.update(arch="x86_64"),
            lambda m, r: m.update(run_id="42", run_attempt="1"),
            lambda m, r: m.update(source_commit=self.bad),
            lambda m, r: m.update(command="untrusted"),
        ):
            m, r = deepcopy(meta), deepcopy(raw)
            edit(m, r)
            m.update(fixtures=r["fixtures"], result_sha256=evidence.write_json(path, r))
            evidence.write_json(evidence.evidence_path(path), m)
            self.command()
        self.assertFalse(self.out.exists())

    def test_inconclusive_and_non_repeatable_failures(self):
        self.command(good="bad.json")
        self.command(bad_binary="good.bin")
        self.command(out=self.repo / "out")
        self.publish("bad", self.repo, lambda steps: wrong(steps) if steps == walk.schedule(18) else trial(steps))
        self.assertEqual(self.command()["reason"], "not-reproduced")
        self.publish("bad", self.repo, lambda steps: dict(trial(steps), exit_code=1,
                                                           stage="startup", reason="process-failed"))
        self.command()
        self.publish("bad", self.repo, wrong, seed=17)
        self.command()
        self.assertFalse(self.out.exists())

    def test_matching_picture_with_wrong_index_is_not_a_reversal_candidate(self):
        def wrong_index(steps):
            result = trial(steps)
            result["frames"] = result["frames"][:3]
            result["frames"][-1]["index"] = 1
            return result

        self.publish("bad", self.repo, wrong_index)
        self.assertEqual(self.command()["reason"], "not-displayed-content")
        self.assertFalse(self.out.exists())

    def test_an_earlier_occurrence_of_the_same_failure_cannot_generate_a_candidate(self):
        # Seed 18 repeats the same right turn at steps 9 and 15.
        def earlier(steps):
            if len(steps) != 18:
                return wrong(steps)
            result = trial(steps)
            result["frames"] = result["frames"][:15]
            result["frames"][-1].update(index=0, samples=[sample(0), sample(0)])
            return result

        self.publish("bad", self.repo, earlier)
        self.assertEqual(self.command()["reason"], "not-reproduced")
        self.assertFalse(self.out.exists())

    def test_ambiguous_changes_keep_the_observation_and_never_propose_a_patch(self):
        (self.repo / "other").write_text("dirty")
        data = self.command()
        self.assertEqual(data["bad"]["shortest"], [*walk.SETUP, "right"])
        self.assertFalse(self.out.exists())
        parent = self.commit(self.repo)
        with self.assertRaisesRegex(candidate.Unconfirmed, "not-direct-child"):
            candidate.reverse_diff(self.repo, self.good, parent)
        self.assertTrue((candidate.SCRIPTS.parent / "apps/desktop/src/ui").is_dir())
        for path, text, reason in (
            (SOURCE, BAD.replace("= 2;", "= 1;"), "non-production-range"),
            (SOURCE, GOOD, "ambiguous-hunk"),
            ("apps/desktop/src/ui/extra.rs", GOOD, "ambiguous-source"),
            ("crates/iris/src/ui/navigation.rs", GOOD, "ambiguous-source"),
            ("Cargo.toml", "extra", "ambiguous-source"),
            ("scripts/behavior_walk.py", "raise Exception()", "different-checker"),
        ):
            target = self.repo / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text)
            head = self.commit(self.repo)
            with self.assertRaisesRegex(candidate.Unconfirmed, reason):
                candidate.reverse_diff(self.repo, parent, head)
            parent = head


if __name__ == "__main__":
    unittest.main()
