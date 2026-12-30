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
NEXT_DESKTOP_JOBS = ("Next Linux (native build)", "Next macOS (macos-15)",
                     "Next macOS (macos-15-intel)", "Next Windows")
NEXT_LINUX_JOB, NEXT_MAC_ARM_JOB, NEXT_MAC_INTEL_JOB, NEXT_WINDOWS_JOB = NEXT_DESKTOP_JOBS
NEXT_DESKTOP_RUNNERS = {
    NEXT_LINUX_JOB: "ubuntu-24.04",
    NEXT_MAC_ARM_JOB: "macos-15",
    NEXT_MAC_INTEL_JOB: "macos-15-intel",
    NEXT_WINDOWS_JOB: "windows-2025",
}
NEXT_PLAYBACK_STEP = "Verify non-empty Next playback tests using the workspace binaries"
NEXT_REQUIRED_STEPS = {
    "changes": ("Classify changed files",),
    "official-plugins": ("Rebuild official Wasm plugins in pinned linux/amd64 container and verify byte-for-byte",),
    "wasm-fixtures": ("Verify fresh or cached Wasm example and contract fixtures",),
    "linux-headless": ("Test portable session and player logic without a desktop SDK",),
    NEXT_LINUX_JOB: (
        "Verify X11 window, frames and keyboard in a private X server",
        "Verify Wayland window, frames and keyboard on a separate nested Weston",
    ),
    NEXT_MAC_ARM_JOB: (NEXT_PLAYBACK_STEP,),
    NEXT_MAC_INTEL_JOB: (NEXT_PLAYBACK_STEP,),
    "windows-media / build": (),
    NEXT_WINDOWS_JOB: (NEXT_PLAYBACK_STEP,),
    "Next checks summary": ("Compare job results with the selected checks",),
    "advisories": (),
}
WORKFLOW_PATH = ".github/workflows/check.yml"
REPOSITORY = "Alpenl/iris"
TRUSTED_EVENTS = frozenset({"push"})
MAX_TAG_DEPTH = 5
PUBLISH_WORKFLOWS = {
    "iris-release": ("release-build.yml", r"v0\.0\.(?:0|[1-9][0-9]*)"),
    "crates-io": ("plugin-sdk-publish.yml", r"plugin-sdk-v0\.0\.(?:0|[1-9][0-9]*)"),
    "media-sdk-release": ("media-sdk-release.yml", r"media-sdk-v[0-9A-Za-z._-]+"),
}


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


def jobs_verdict(data, attempt, *, run_id, sha):
    jobs = complete_list(data, "jobs")
    ids = [job.get("id") for job in jobs]
    reasons = []
    required = REQUIRED_JOBS
    if any(job.get("name") in NEXT_DESKTOP_JOBS for job in jobs):
        # Report missing targets, but never turn a development or mixed run
        # into permission to publish through the legacy clients' update path.
        reasons.append("Next desktop checks cannot authorize the shared latest release")
        required += NEXT_DESKTOP_JOBS
    for name in required:
        matches = [job for job in jobs if job.get("name") == name]
        if len(matches) != 1:
            reasons.append(f"{name}: expected exactly once, got {len(matches)}")
            continue
        job = matches[0]
        if type(job.get("id")) is not int or job["id"] < 1 or ids.count(job["id"]) != 1:
            reasons.append(f"{name}: invalid or duplicate job ID")
        elif type(job.get("run_id")) is not int or job["run_id"] != run_id or job.get("head_sha") != sha:
            reasons.append(f"{name}: wrong run or commit")
        elif type(job.get("run_attempt")) is not int or job["run_attempt"] != attempt:
            reasons.append(f"{name}: wrong attempt")
        elif job.get("status") != "completed" or job.get("conclusion") != "success":
            reasons.append(f"{name}: {job.get('status')}/{job.get('conclusion')}")
    return not reasons, "; ".join(reasons)


def checks(repo, sha, fetch):
    if repo != REPOSITORY:
        return False, f"Checks must come from {REPOSITORY}"
    runs = complete_list(fetch(f"repos/{repo}/actions/workflows/check.yml/runs?head_sha={sha}&per_page=100"), "workflow_runs")
    if not runs:
        return False, f"No Checks runs found for {sha}. A successful Checks run for this push to main is required."
    if len({run.get("id") for run in runs}) != len(runs):
        return False, "Ambiguous latest attempt: duplicate Checks run ID"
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
        passed, reason = jobs_verdict(data, attempt, run_id=run_id, sha=sha)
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


def next_jobs_verdict(data, attempt, *, run_id, sha):
    """Next-dedicated push Checks qualification. Never authorizes legacy latest.json."""
    if (
        type(attempt) is not int or attempt < 1
        or type(run_id) is not int or run_id < 1
        or not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha)
    ):
        raise ValueError("expected positive run_id/attempt and full lowercase commit SHA")
    jobs = complete_list(data, "jobs")
    ids = []
    for job in jobs:
        if not isinstance(job, dict):
            raise ValueError("jobs: invalid job record")
        jid = job.get("id")
        if type(jid) is not int or jid < 1 or jid in ids:
            raise ValueError("jobs: invalid or duplicate job ID")
        ids.append(jid)
    reasons = []
    if any(not isinstance(job.get("name"), str) or job["name"] not in NEXT_REQUIRED_STEPS for job in jobs):
        reasons.append("unexpected jobs outside the Next push workflow")
    for name, required_steps in NEXT_REQUIRED_STEPS.items():
        matches = [job for job in jobs if job.get("name") == name]
        if len(matches) != 1:
            reasons.append(f"{name}: expected exactly once, got {len(matches)}")
            continue
        job = matches[0]
        if type(job.get("run_id")) is not int or job["run_id"] != run_id or job.get("head_sha") != sha:
            reasons.append(f"{name}: wrong run or commit")
        elif type(job.get("run_attempt")) is not int or job["run_attempt"] != attempt:
            reasons.append(f"{name}: wrong attempt")
        workflows = (None, "Checks", "Build pinned media SDK") if name == "windows-media / build" else (None, "Checks")
        if job.get("head_branch") not in (None, "main") or job.get("workflow_name") not in workflows:
            reasons.append(f"{name}: wrong branch or workflow")
        labels = job.get("labels")
        if name in NEXT_DESKTOP_RUNNERS and labels is not None:
            other_targets = set(NEXT_DESKTOP_RUNNERS.values()) - {NEXT_DESKTOP_RUNNERS[name]}
            if not isinstance(labels, list) or any(not isinstance(label, str) or label in other_targets for label in labels):
                reasons.append(f"{name}: conflicting runner labels")
        expected = "skipped" if name == "advisories" else "success"
        if job.get("status") != "completed" or job.get("conclusion") != expected:
            reasons.append(f"{name}: {job.get('status')}/{job.get('conclusion')} (expected completed/{expected})")
        if not required_steps:
            continue
        steps = job.get("steps", [])
        if not isinstance(steps, list) or any(not isinstance(step, dict) for step in steps):
            reasons.append(f"{name}: invalid step records")
            continue
        for step in required_steps:
            results = [(row.get("status"), row.get("conclusion")) for row in steps if row.get("name") == step]
            if results != [("completed", "success")]:
                reasons.append(f"{name}: missing or unsuccessful step {step}")
    return not reasons, "; ".join(reasons)


def next_checks(repo, sha, fetch):
    """Qualify a Next candidate push run without authorizing legacy publication."""
    if repo != REPOSITORY:
        return False, f"Checks must come from {REPOSITORY}"
    runs = complete_list(fetch(f"repos/{repo}/actions/workflows/check.yml/runs?head_sha={sha}&per_page=100"), "workflow_runs")
    if not runs:
        return False, f"No Checks runs found for {sha}. A successful Next Checks push run on main is required."
    if len({run.get("id") for run in runs}) != len(runs):
        return False, "Ambiguous latest attempt: duplicate Checks run ID"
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
        passed, reason = next_jobs_verdict(data, attempt, run_id=run_id, sha=sha)
        if run.get("status") != "completed" or run.get("conclusion") != "success":
            passed = False
            reason = f"run {run.get('status')}/{run.get('conclusion')} {reason}".strip()
        if passed:
            return True, f"Next checks qualified (candidate only; release_authorized=false): {run['html_url']} attempt {attempt}"
        pending |= run.get("status") != "completed" or any(job.get("status") != "completed" for job in data["jobs"])
        reasons.append(f"{label}: {reason}")
    message = "No qualifying Next Checks run passed.\n" + "\n".join(reasons)
    if pending:
        message += "\nChecks are still running; re-run this workflow after they finish."
    return False, message


def tag_verdict(data, sha):
    obj = data.get("object") or {}
    passed = obj.get("type") == "commit" and obj.get("sha") == sha
    return passed, f"tag target: {obj.get('type')} {obj.get('sha')}; expected commit {sha}"


def tag(repo, name, sha, fetch):
    data = fetch(f"repos/{repo}/git/ref/tags/{quote(name, safe='')}")
    if data.get("ref") != f"refs/tags/{name}":
        return False, "release tag ref mismatch"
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
        if data.get("sha") != target or (depth == 0 and data.get("tag") != name):
            return False, "annotated tag identity mismatch"


def candidate_digest(directory, env=None):
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError("Expected a real candidate directory")
    files = {}
    for path in sorted(directory.rglob("*")):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError("Invalid candidate entry")
        if path.is_file():
            with path.open("rb") as stream:
                files[path.relative_to(directory).as_posix()] = hashlib.file_digest(stream, "sha256").hexdigest()
    if not files:
        raise ValueError("Missing candidate files")
    # The application approval receives the digest via needs.candidate. Bind it
    # to that exact run without changing the offline media SDK file digest.
    workflow = PUBLISH_WORKFLOWS["iris-release"][0]
    if env and env.get("GITHUB_WORKFLOW_REF", "").startswith(f"{REPOSITORY}/.github/workflows/{workflow}@"):
        source = {k: env[k] for k in ("GITHUB_REPOSITORY", "GITHUB_EVENT_NAME", "GITHUB_REF", "GITHUB_SHA",
                                      "GITHUB_WORKFLOW_REF", "GITHUB_WORKFLOW_SHA", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT")}
        files = {"source": source, "files": files}
    return hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()


def independent_approval(environment, expected_tag, env, fetch):
    # Approval history is scoped to a run, not an attempt. Never reuse it after a rerun.
    repo, run_id = env["GITHUB_REPOSITORY"], env["GITHUB_RUN_ID"]
    workflow, pattern = PUBLISH_WORKFLOWS[environment]
    if (repo != REPOSITORY or env["GITHUB_EVENT_NAME"] != "workflow_dispatch"
            or not re.fullmatch(pattern, expected_tag)
            or env["GITHUB_WORKFLOW_REF"] != f"{repo}/.github/workflows/{workflow}@refs/tags/{expected_tag}"
            or env["GITHUB_WORKFLOW_SHA"] != env["GITHUB_SHA"]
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
    for name in ("checks", "next-checks", "tag"):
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
            print(f"digest={candidate_digest(args.directory, os.environ)}")
            return 0
        if args.command == "approval":
            if candidate_digest(args.directory, os.environ) != args.digest:
                raise ValueError("Candidate files differ from the verified build")
            passed, reason = independent_approval(args.environment, args.tag, os.environ, fetch)
        elif not re.fullmatch(r"[0-9a-f]{40}", args.sha):
            raise ValueError("SHA must be 40 lowercase hexadecimal characters")
        elif args.command == "checks":
            passed, reason = checks(args.repo, args.sha, fetch)
        elif args.command == "next-checks":
            passed, reason = next_checks(args.repo, args.sha, fetch)
        else:
            passed, reason = tag(args.repo, args.tag, args.sha, fetch)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, AttributeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(reason, file=sys.stdout if passed else sys.stderr)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
