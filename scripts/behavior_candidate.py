#!/usr/bin/env python3
"""Propose a local UI reversal and check it against independent two-window walks.

Never builds, runs, patches or commits in a checkout. See CANDIDATES.md.
"""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import behavior_walk as walk
import run_evidence as evidence


SCRIPTS = Path(__file__).resolve().parent
CHECKS = ("behavior_walk.py", "run_evidence.py", "photo_frames.py", "plugin_ui_codecs.py",
          "test-window-interactions.py", "plugin-ui-harness.py", "plugin_ui_validators.py",
          "tests/subtitle_fixtures.py")


class Unconfirmed(ValueError):
    """Only fixed reason codes go into the report."""


def require(ok, reason):
    if not ok:
        raise Unconfirmed(reason)


def read_walk(path, binary, status, fixtures):
    meta, raw = evidence.load_evidence(path, walk.KIND)
    require(raw and meta["status"] == status and meta["source_dirty"] is False
            and meta["run_id"] is None and (meta["platform"], meta["arch"]) == evidence.host()
            and datetime.fromisoformat(meta["started_at"]) <= datetime.now(timezone.utc),
            "wrong-run")
    walk.verify_observations(raw, meta["platform"])
    require(meta["fixtures"] == fixtures and all("reason" not in t for t in raw["trials"]),
            "incomplete-or-different-input")
    require(binary.is_file() and not binary.is_symlink() and binary.stat().st_size
            and evidence.file_sha256(binary) == meta["executable_sha256"], "wrong-binary")
    row = {k: meta[k] for k in ("source_commit", "executable_sha256", "result_sha256",
                                 "started_at", "build_mode", "status")}
    row["evidence_sha256"] = hashlib.sha256(json.dumps(meta, sort_keys=True).encode()).hexdigest()
    row["seed"] = raw["seed"]
    if status == "failed":
        primary, replay = raw["trials"][:2]
        require(raw["shortest"] and len(primary["frames"]) == len(replay["frames"]),
                "not-reproduced")
        row.update(failure=raw["failure"], shortest=raw["shortest"])
    else:
        row["control"] = raw["control"]
    return row


def git(root, *args, data=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_ALLOW_PROTOCOL="", GIT_CEILING_DIRECTORIES=str(root.resolve().parent))
    return subprocess.check_output(["git", "--no-optional-locks", "--no-replace-objects", *args],
                                   cwd=root, input=data, env=env, stderr=subprocess.DEVNULL, timeout=30)


def check_head(root, commit, parent):
    require(evidence.source_state(root) == (commit, False), "wrong-or-dirty-tree")
    require(git(root, "rev-list", "-1", "--parents", commit).decode().split() == [commit, parent],
            "not-direct-child")


def reverse_diff(root, good, bad):
    check_head(root, bad, good)
    for name in CHECKS:
        require(git(root, "cat-file", "blob", f"{bad}:scripts/{name}") == (SCRIPTS / name).read_bytes(),
                "different-checker")
    diff = ("diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--ignore-submodules=none")
    entry = git(root, *diff, "--raw", "-z", bad, good, "--")
    change = re.fullmatch(rb":100644 100644 [a-f0-9]+ [a-f0-9]+ M\0"
                          rb"(crates/iris/src/ui/(?:[a-z0-9_]+/)*[a-z0-9_]+\.rs)\0", entry)
    require(change and not re.search(rb"[/_](tests?|mocks?|fixtures?|devtools|debug|build|config|version)[_/\.]",
                                     change[1]), "ambiguous-source")
    name = change[1].decode("ascii")
    patch = git(root, *diff, "--no-color", "--full-index", "--src-prefix=a/", "--dst-prefix=b/",
                "--unified=3", "--inter-hunk-context=0", bad, good, "--", name)
    hunks = re.split(rb"^@@ .+? @@[^\n]*\n", patch, flags=re.M)
    require(len(patch) <= 4096 and len(hunks) == 2, "ambiguous-hunk")
    edits = re.findall(rb"^[+-](.*)", hunks[1], re.M)
    require(0 < len(edits) <= 16 and not any(
        re.match(rb"\s*(?:#|(?:mod|use|extern crate)\s|(?:env|include|cfg)!)", line) for line in edits
    ), "ambiguous-hunk")
    before, after = [git(root, "cat-file", "blob", f"{rev}:{name}") for rev in (bad, good)]
    # A file can mix production and tests. Stop at the first test/instrumentation
    # attribute in either version instead of guessing where a Rust block ends.
    old, new = before.splitlines(keepends=True), after.splitlines(keepends=True)
    tail = 0
    for left, right in zip(reversed(old), reversed(new)):
        if left != right:
            break
        tail += 1
    for lines in (old, new):
        prefix = b"".join(lines[:len(lines)-tail])
        require(not re.search(rb"#\s*!?\s*\[[^]]*\b(test|devtools|debug_assertions)\b", prefix),
                "non-production-range")
    with tempfile.TemporaryDirectory(prefix="iris-candidate-") as folder:
        target = Path(folder) / name
        target.parent.mkdir(parents=True)
        target.write_bytes(before)
        git(Path(folder), "apply", "--whitespace=nowarn", "-", data=patch)
        require(target.read_bytes() == after, "inexact-reversal")
    return patch


def verify(args, report, fixtures):
    good, bad = report["good"], report["bad"]
    fixed = read_walk(args.candidate, args.candidate_binary, "passed", fixtures)
    neighbor = read_walk(args.neighbor, args.candidate_binary, "passed", fixtures)
    require(fixed["source_commit"] == neighbor["source_commit"]
            and fixed["build_mode"] == neighbor["build_mode"] == bad["build_mode"]
            and fixed["executable_sha256"] == neighbor["executable_sha256"] != bad["executable_sha256"],
            "different-candidate")
    require(fixed["seed"] == bad["seed"] and abs(fixed["seed"] - neighbor["seed"]) == 1
            and walk.schedule(fixed["seed"]) != walk.schedule(neighbor["seed"]), "wrong-sequence")
    # Restoring identical code can legitimately reproduce the same binary and RGB.
    require(len({(r["started_at"], r["result_sha256"]) for r in (good, bad, fixed, neighbor)}) == 4,
            "reused-record")
    root = args.candidate_repo
    require(not root.samefile(args.repo), "same-checkout")
    check_head(root, fixed["source_commit"], bad["source_commit"])
    require(git(root, "rev-parse", fixed["source_commit"] + "^{tree}") ==
            git(args.repo, "rev-parse", good["source_commit"] + "^{tree}"), "unexpected-candidate-tree")
    report.update(status="locally-verified", candidate=fixed, neighbor=neighbor)


def run(args, report):
    with tempfile.TemporaryDirectory(prefix="iris-candidate-inputs-") as folder:
        fixtures = {p.name: evidence.file_sha256(p) for p in walk.fixtures(Path(folder))}
    good = read_walk(args.good, args.good_binary, "passed", fixtures)
    bad = read_walk(args.bad, args.bad_binary, "failed", fixtures)
    require(good["seed"] == bad["seed"] and good["build_mode"] == bad["build_mode"]
            and good["executable_sha256"] != bad["executable_sha256"], "incomparable-runs")
    platform, arch = evidence.host()
    report.update(platform=platform, arch=arch, input_modes=walk.INPUTS, fixtures=fixtures, good=good, bad=bad)
    require(bad["failure"]["check"] == "displayed-content", "not-displayed-content")
    patch = reverse_diff(args.repo, good["source_commit"], bad["source_commit"])
    report.update(patch_sha256=hashlib.sha256(patch).hexdigest())
    proposal = json.dumps(dict(report, status="review-required"), sort_keys=True, indent=2) + "\n"
    folder = args.out.resolve()
    files = {"candidate.patch": patch, "proposal.json": proposal.encode()}
    if args.command == "propose":
        require(not args.out.is_symlink() and not any((p / ".git").exists() for p in folder.parents),
                "output-in-checkout")
        folder.mkdir(mode=0o700)
        for name, data in files.items():
            with (folder / name).open("xb") as stream:
                stream.write(data)
        report.update(status="review-required")
        return
    # Recreate both files. Never interpret a received patch or command.
    for name, data in files.items():
        path = folder / name
        require(path.is_file() and not path.is_symlink() and path.read_bytes() == data, "proposal-changed")
    verify(args, report, fixtures)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("propose", "verify"):
        sub = commands.add_parser(name, allow_abbrev=False)
        for flag in ("repo", "good", "good-binary", "bad", "bad-binary", "out"):
            sub.add_argument("--" + flag, type=Path, required=True)
        if name == "verify":
            for flag in ("candidate-repo", "candidate", "neighbor", "candidate-binary"):
                sub.add_argument("--" + flag, type=Path, required=True)
    args = parser.parse_args(argv)
    report = {"status": "unconfirmed"}
    try:
        run(args, report)
    except Unconfirmed as exc:
        report.update(reason=str(exc))
    except (OSError, ValueError, TypeError, KeyError, RecursionError, subprocess.SubprocessError):
        report.update(reason="unavailable-or-invalid-evidence")
    print(json.dumps(report, sort_keys=True))
    return 2 if report["status"] == "unconfirmed" else 0


if __name__ == "__main__":
    raise SystemExit(main())
