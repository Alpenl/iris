#!/usr/bin/env python3
"""Verify trusted Checks, candidate files, independent approval and the release tag."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import quote

sys.dont_write_bytecode = True

REQUIRED_JOBS = ("official-plugins", "macos (macos-15)", "macos (macos-15-intel)",
                 "windows-media / build", "windows")
WORKFLOW_PATH = ".github/workflows/check.yml"
TRUSTED_EVENTS = frozenset({"push"})
MAX_TAG_DEPTH = 5


def gh_api(path):
    result = subprocess.run(["gh", "api", path], capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError(f"gh api {path}: {result.stderr.strip()}")
    return json.loads(result.stdout)


def complete_list(data, key):
    items, count = data.get(key), data.get("total_count")
    if not isinstance(items, list) or type(count) is not int or count != len(items):
        raise ValueError(f"{key}: incomplete or invalid API list (total_count mismatch)")
    return items


def run_eligibility(run, repo, sha):
    expected = {"path": WORKFLOW_PATH, "head_sha": sha, "head_branch": "main"}
    reasons = [f"{key} mismatch" for key, value in expected.items() if run.get(key) != value]
    if run.get("event") not in TRUSTED_EVENTS:
        reasons.append("untrusted event")
    for key in ("repository", "head_repository"):
        if (run.get(key) or {}).get("full_name") != repo:
            reasons.append(f"{key} mismatch")
    return not reasons, "; ".join(reasons)


def jobs_verdict(data, attempt):
    jobs = complete_list(data, "jobs")
    reasons = []
    for name in REQUIRED_JOBS:
        matches = [job for job in jobs if job.get("name") == name]
        if len(matches) != 1:
            reasons.append(f"{name}: expected exactly once, got {len(matches)}")
        elif matches[0].get("run_attempt") != attempt:
            reasons.append(f"{name}: wrong attempt")
        elif matches[0].get("status") != "completed" or matches[0].get("conclusion") != "success":
            reasons.append(f"{name}: {matches[0].get('status')}/{matches[0].get('conclusion')}")
    return not reasons, "; ".join(reasons)


def checks(repo, sha, fetch):
    runs = complete_list(fetch(f"repos/{repo}/actions/workflows/check.yml/runs?head_sha={sha}&per_page=100"), "workflow_runs")
    if not runs:
        return False, f"No Checks runs found for {sha}. A successful Checks run for this push to main is required."
    reasons, pending = [], False
    for run in runs:
        eligible, reason = run_eligibility(run, repo, sha)
        label = f"run {run.get('id')} ({run.get('html_url')}) attempt {run.get('run_attempt')}"
        if not eligible:
            reasons.append(f"{label}: ignored: {reason}")
            continue
        attempt, run_id = run.get("run_attempt"), run.get("id")
        if type(attempt) is not int or attempt < 1 or type(run_id) is not int or run_id < 1:
            raise ValueError(f"{label}: invalid run id/attempt")
        data = fetch(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")
        passed, reason = jobs_verdict(data, attempt)
        if run.get("status") != "completed" or run.get("conclusion") != "success":
            passed = False
            reason = f"run {run.get('status')}/{run.get('conclusion')} {reason}".strip()
        if passed:
            return True, f"Checks passed: {run['html_url']} attempt {attempt}"
        pending |= run.get("status") != "completed" or any(job.get("status") != "completed" for job in data["jobs"])
        reasons.append(f"{label}: {reason}")
    message = "No qualifying Checks run passed.\n" + "\n".join(reasons)
    if pending:
        message += "\nChecks are still running; re-run this workflow after they finish."
    return False, message


def tag_verdict(data, sha):
    obj = data.get("object") or {}
    passed = obj.get("type") == "commit" and obj.get("sha") == sha
    return passed, f"tag target: {obj.get('type')} {obj.get('sha')}; expected commit {sha}"


def tag(repo, name, sha, fetch):
    data = fetch(f"repos/{repo}/git/ref/tags/{quote(name, safe='')}")
    for depth in range(MAX_TAG_DEPTH + 1):
        obj = data.get("object") or {}
        if obj.get("type") != "tag":
            return tag_verdict(data, sha)
        if depth == MAX_TAG_DEPTH:
            return False, "tag dereference depth exceeded"
        target = obj.get("sha", "")
        if not isinstance(target, str) or not re.fullmatch(r"[0-9a-f]{40}", target):
            return False, "invalid annotated tag object SHA"
        data = fetch(f"repos/{repo}/git/tags/{target}")


def candidate_digest(directory):
    files = {}
    for path in sorted(directory.rglob("*")):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError("Invalid candidate entry")
        if path.is_file():
            with path.open("rb") as stream:
                files[path.relative_to(directory).as_posix()] = hashlib.file_digest(stream, "sha256").hexdigest()
    if not files:
        raise ValueError("Missing candidate files")
    return hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()


def independent_approval(environment, expected_tag, env, fetch):
    # Approval history is scoped to a run, not an attempt. Never reuse it after a rerun.
    repo, run_id = env["GITHUB_REPOSITORY"], env["GITHUB_RUN_ID"]
    if (repo != "Alpenl/iris" or env["GITHUB_EVENT_NAME"] != "workflow_dispatch"
            or env["GITHUB_REF"] != f"refs/tags/{expected_tag}" or env["GITHUB_RUN_ATTEMPT"] != "1"
            or not re.fullmatch("[1-9][0-9]*", run_id) or not re.fullmatch("[1-9][0-9]*", env["GITHUB_ACTOR_ID"])
            or not re.fullmatch("[0-9a-f]{40}", env["GITHUB_SHA"])):
        raise ValueError("Expected a fresh manual dispatch on the exact release tag")
    reviews = fetch(f"repos/{repo}/actions/runs/{run_id}/approvals")
    if not isinstance(reviews, list) or len(reviews) != 1:
        raise ValueError("Expected one independent environment approval for this run")
    review = reviews[0]
    reviewer = review["user"]
    if (review["state"] != "approved" or [item["name"] for item in review["environments"]] != [environment]
            or reviewer["type"] != "User" or type(reviewer["id"]) is not int or reviewer["id"] < 1
            or reviewer["id"] == int(env["GITHUB_ACTOR_ID"])
            or not reviewer["login"] or reviewer["login"].casefold() == env["GITHUB_ACTOR"].casefold()):
        raise ValueError("Missing independent approval for the requested environment")
    return tag(repo, expected_tag, env["GITHUB_SHA"], fetch)


def main(argv: list[str] | None = None, fetch=gh_api) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("checks", "tag"):
        command = commands.add_parser(name)
        command.add_argument("--repo", required=True)
        command.add_argument("--sha", required=True)
        if name == "tag":
            command.add_argument("--tag", required=True)
    command = commands.add_parser("candidate")
    command.add_argument("directory", type=Path)
    command = commands.add_parser("approval")
    command.add_argument("--environment", required=True)
    command.add_argument("--tag", required=True)
    command.add_argument("--digest", required=True)
    command.add_argument("directory", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.command == "candidate":
            print(f"digest={candidate_digest(args.directory)}")
            return 0
        if args.command == "approval":
            if candidate_digest(args.directory) != args.digest:
                raise ValueError("Candidate files differ from the verified build")
            passed, reason = independent_approval(args.environment, args.tag, os.environ, fetch)
        elif not re.fullmatch(r"[0-9a-f]{40}", args.sha):
            raise ValueError("SHA must be 40 lowercase hexadecimal characters")
        elif args.command == "checks":
            passed, reason = checks(args.repo, args.sha, fetch)
        else:
            passed, reason = tag(args.repo, args.tag, args.sha, fetch)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, AttributeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(reason, file=sys.stdout if passed else sys.stderr)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
