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
NEXT_RUNTIME_STEPS = (
    "Verify canonical official plugin archives and build native Wasm when required",
    "Verify isolated offline PDF worker and document tests",
    NEXT_PLAYBACK_STEP,
    "Check Next desktop startup",
)
NEXT_REQUIRED_STEPS = {
    "changes": ("Classify changed files",),
    "official-plugins": ("Rebuild official Wasm plugins in pinned linux/amd64 container and verify byte-for-byte",),
    "wasm-fixtures": ("Verify fresh or cached Wasm example and contract fixtures",),
    "linux-headless": ("Test portable session and player logic without a desktop SDK",),
    NEXT_LINUX_JOB: (
        "Link desktop, inspect the loader and verify offline playback",
        "Verify the accessibility tree of the ordinary desktop on X11 and Wayland",
        "Check MPRIS ownership against real Iris windows",
        "Verify X11 window, frames and keyboard in a private X server",
        "Verify Wayland window, frames and keyboard on a separate nested Weston",
    ),
    NEXT_MAC_ARM_JOB: NEXT_RUNTIME_STEPS,
    NEXT_MAC_INTEL_JOB: NEXT_RUNTIME_STEPS,
    "windows-media / build": (),
    NEXT_WINDOWS_JOB: (*NEXT_RUNTIME_STEPS, "Load pinned Windows test runtime",
                       "Check Windows DLL imports with the release packager"),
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
    if not isinstance(data, dict):
        raise ValueError(f"{key}: missing API response")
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


def next_records(data, key):
    rows = complete_list(data, key)
    ids = set()
    for row in rows:
        identifier = row.get("id") if isinstance(row, dict) else None
        if type(identifier) is not int or identifier < 1 or identifier in ids:
            raise ValueError(f"{key}: invalid or duplicate ID")
        ids.add(identifier)
    return rows


def next_attempt(runs, run_id, sha):
    """Select the latest attempt of one exact push, independently of job results."""
    if (type(run_id) is not int or run_id < 1 or not isinstance(sha, str)
            or not re.fullmatch("[0-9a-f]{40}", sha) or sha == "0" * 40):
        raise ValueError("expected a positive run ID and a full lowercase commit SHA")
    run = next((row for row in next_records(runs, "workflow_runs") if row["id"] == run_id), None)
    if run is None:
        raise ValueError("requested run missing from workflow_runs")
    if not isinstance(run.get("event"), str) or not all(
        isinstance(run.get(key), dict) for key in ("repository", "head_repository")
    ):
        raise ValueError("missing run event or repository")
    eligible, reason = run_eligibility(run, REPOSITORY, sha)
    if not eligible:
        raise ValueError(reason)
    if run.get("status") != "completed" or run.get("conclusion") != "success":
        raise ValueError("the entire selected run must have completed successfully")
    if type(run.get("run_attempt")) is not int or run["run_attempt"] < 1:
        raise ValueError("invalid latest attempt in workflow_runs")
    return run["run_attempt"]


def next_job_errors(data, run_id, attempt, sha):
    """Used for both offline comparisons and live push checks. No publish authority."""
    return _next_job_errors(data, run_id, attempt, sha, branch="main", scheduled=False)


def _next_job_errors(data, run_id, attempt, sha, *, branch, scheduled):
    if (type(attempt) is not int or attempt < 1 or type(run_id) is not int or run_id < 1
            or not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha) or sha == "0" * 40):
        raise ValueError("expected positive run_id/attempt and full lowercase commit SHA")
    jobs = next_records(data, "jobs")
    reasons = []
    if any(not isinstance(job.get("name"), str) or job["name"] not in NEXT_REQUIRED_STEPS for job in jobs):
        reasons.append("unexpected jobs outside the Next Checks workflow")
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
        workflows = ("Checks", "Build pinned media SDK") if name == "windows-media / build" else ("Checks",)
        if job.get("head_branch") != branch or job.get("workflow_name") not in workflows:
            reasons.append(f"{name}: wrong branch or workflow")
        # All four native jobs select exactly one hosted runner in check.yml.
        # A display name alone is insufficient (Intel PR jobs run on Ubuntu).
        if name in NEXT_DESKTOP_RUNNERS and job.get("labels") != [NEXT_DESKTOP_RUNNERS[name]]:
            reasons.append(f"{name}: expected runner {NEXT_DESKTOP_RUNNERS[name]}")
        if scheduled and name == "advisories":
            required_steps = ("Check Rust security advisories",)
        expected = "skipped" if name == "advisories" and not scheduled else "success"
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
    return reasons


def next_jobs_verdict(data, attempt, *, run_id, sha):
    reasons = next_job_errors(data, run_id, attempt, sha)
    return not reasons, "; ".join(reasons)


def next_snapshot(runs_snapshot: dict, jobs_snapshot: dict, run_id: int, commit: str) -> dict:
    attempt = next_attempt(runs_snapshot, run_id, commit)
    passed, reason = next_jobs_verdict(jobs_snapshot, attempt, run_id=run_id, sha=commit)
    if not passed:
        raise ValueError("Next qualification gate failed: " + reason)
    return {
        "job_ids": {row["name"]: row["id"] for row in jobs_snapshot["jobs"]},
        "run_id": run_id,
        "run_attempt": attempt,
        "head_sha": commit,
        "snapshot_consistent": True,
    }


def next_checks(repo, sha, fetch):
    """Qualify a Next candidate push run without authorizing legacy publication."""
    if repo != REPOSITORY:
        return False, f"Checks must come from {REPOSITORY}"
    endpoint = f"repos/{repo}/actions/workflows/check.yml/runs?head_sha={sha}&per_page=100"
    snapshot = fetch(endpoint)
    runs = next_records(snapshot, "workflow_runs")
    if not runs:
        return False, f"No Checks runs found for {sha}. A successful Next Checks push run on main is required."
    reasons, pending = [], False
    for run in runs:
        run_id = run["id"]
        link = f"https://github.com/{repo}/actions/runs/{run_id}"
        label = f"run {run_id} ({link}) attempt {run.get('run_attempt')}"
        try:
            attempt = next_attempt(snapshot, run_id, sha)
        except ValueError as error:
            reasons.append(f"{label}: ignored: {error}")
            pending |= run.get("status") != "completed"
            continue
        data = fetch(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")
        passed, reason = next_jobs_verdict(data, attempt, run_id=run_id, sha=sha)
        if passed:
            # A retry may have superseded this attempt during the jobs read.
            try:
                current = next_attempt(fetch(endpoint), run_id, sha)
            except ValueError as error:
                return False, f"{label}: Checks changed during verification: {error}"
            if current != attempt:
                return False, f"{label}: latest attempt changed to {current} during verification"
            return True, f"Next checks qualified (candidate only; release_authorized=false): {link} attempt {attempt}"
        pending |= any(job.get("status") != "completed" for job in data["jobs"])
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
