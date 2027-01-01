#!/usr/bin/env python3
"""Compare offline Next Checks snapshots. Never authorizes publication.

For a main push supply workflow_runs and the selected latest attempt's jobs.
For a weekly run also supply --run-attempt, --schedule-review and --review-sha256.
The separately pinned private review JSON contains runs_sha256 and jobs_sha256
of the two responses, repository (including default_branch), previous (ordered
{run, jobs} pairs for attempts 1 through N-1), artifacts (run API response),
cache (observed "jobID.stepNumber" to "hit" or "miss") and retained (records
{role, size, sha256} for evidence and rollback, plus artifact_id if copied from
Actions). Store the independent files in retained/<sha256> beside the JSON.
Exit 0 only means that the local records agree and the latest checks passed.
Origin, freshness and the contents of retained materials need independent review.
"""

import argparse
from datetime import datetime
import hashlib
import json
from pathlib import Path
import re
import runpy
import sys


HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from release import next_install
from run_evidence import parse_evidence_json


GATE = runpy.run_path(str(HERE / "release/check-release-gate.py"))
DESKTOP_RUNNERS = GATE["NEXT_DESKTOP_RUNNERS"]
PUSH_STEPS = GATE["NEXT_REQUIRED_STEPS"]
latest_attempt = GATE["next_attempt"]
check_jobs = GATE["next_job_errors"]
require = next_install.require
records = GATE["next_records"]
CACHE_STEPS = {
    "Cache Windows test runtime", "Cache official plugin container Cargo dependencies",
    "Cache prebuilt Wasm fixture bundle", "Cache pinned Zig toolchain for plugin v2 fixtures",
    "Cache Wasm fixture Cargo dependencies", "Cache Cargo dependencies and build artifacts",
    "Restore slim Cargo debug artifacts (Intel runtime)", "Cache relocated LGPL test libmpv",
    "Cache cargo-deny binary",
}


def read_snapshot(path):
    return parse_evidence_json(path.read_text(encoding="utf-8"))


def pinned_snapshot(path, pin):
    data = next_install._small(path)
    require(hashlib.sha256(data).hexdigest() == pin, "independent review or response digest mismatch")
    return parse_evidence_json(data.decode("utf-8"))


def seconds(start, finish):
    if start is None or finish is None:
        return None
    try:
        a, b = [datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%SZ") for stamp in (start, finish)]
    except (TypeError, ValueError):
        raise ValueError("expected UTC Checks timestamps") from None
    require(a <= b, "Checks timestamps out of order")
    return int((b - a).total_seconds())


def result(row):
    conclusions = ("success", "failure", "timed_out", "cancelled", "skipped", "stale",
                   "startup_failure", "action_required", "neutral")
    require(row.get("status") == "completed" and row.get("conclusion") in conclusions,
            "expected completed scheduled attempts and jobs")
    return row["conclusion"]


def schedule_attempt(run, jobs, number, args, branch, ids, observations):
    require(isinstance(run, dict) and type(run.get("id")) is int and run["id"] == args.run_id
            and type(run.get("run_attempt")) is int and run["run_attempt"] == number
            and run.get("event") == "schedule" and run.get("head_sha") == args.sha
            and run.get("path") == GATE["WORKFLOW_PATH"] and run.get("head_branch") == branch
            and all(isinstance(run.get(k), dict) and run[k].get("full_name") == GATE["REPOSITORY"]
                    for k in ("repository", "head_repository")),
            "attempt does not match the selected scheduled Checks on the default branch")
    elapsed = seconds(run.get("run_started_at"), run.get("updated_at"))
    require(elapsed is not None, "scheduled run timing missing")
    cache = {"hit": 0, "miss": 0}
    details = []
    for job in records(jobs, "jobs"):
        require(job["id"] not in ids and type(job.get("run_id")) is int and job["run_id"] == args.run_id
                and type(job.get("run_attempt")) is int and job["run_attempt"] == number
                and job.get("head_sha") == args.sha and job.get("head_branch") == branch,
                "job reused or outside its scheduled attempt")
        ids.add(job["id"])
        conclusion = result(job)
        queue = seconds(job.get("created_at"), job.get("started_at"))
        duration = seconds(job.get("started_at"), job.get("completed_at"))
        require(conclusion != "success" or None not in (queue, duration), "successful job timing missing")
        seconds(run["run_started_at"], job.get("completed_at"))
        seconds(job.get("started_at"), run["updated_at"])
        name = job.get("name")
        details.append(dict(job_id=job["id"], name=name if isinstance(name, str) and name in PUSH_STEPS else "other",
                            conclusion=conclusion, queue_seconds=queue, duration_seconds=duration))
        steps = job.get("steps", [])
        require(isinstance(steps, list) and all(isinstance(step, dict) for step in steps), "invalid step records")
        for step in steps:
            if (isinstance(step.get("name"), str) and step["name"] in CACHE_STEPS
                    and step.get("conclusion") == "success"):
                n = step.get("number")
                require(type(n) is int and n > 0 and step.get("status") == "completed", "invalid cache step")
                observed = observations.pop(f"{job['id']}.{n}", None)
                require(observed in ("hit", "miss"), "missing cache observation for a successful restore")
                cache[observed] += 1
    require(details, "missing scheduled job history")
    issues = GATE["_next_job_errors"](jobs, args.run_id, number, args.sha, branch=branch, scheduled=True)
    return dict(run_attempt=number, conclusion=result(run), duration_seconds=elapsed, cache=cache, jobs=details,
                issues=issues)


def verify_retention(review, report, args):
    artifacts = {item["id"]: item for item in records(review.get("artifacts"), "artifacts")}
    for item in artifacts.values():
        source = item.get("workflow_run")
        require(isinstance(source, dict) and type(source.get("id")) is int and source["id"] == args.run_id
                and source.get("head_sha") == args.sha and type(item.get("expired")) is bool,
                "invalid or unrelated scheduled artifact")
    report["expired_artifacts"] = sorted(i for i, item in artifacts.items() if item["expired"])
    copies = review.get("retained")
    require(isinstance(copies, list), "missing retention records")
    roles, digests = set(), set()
    for item in copies:
        require(isinstance(item, dict) and not item.keys() - {"role", "size", "sha256", "artifact_id"}
                and item.get("role") in ("rollback", "evidence")
                and type(item.get("size")) is int and item["size"] > 0
                and isinstance(item.get("sha256"), str) and re.fullmatch("[0-9a-f]{64}", item["sha256"])
                and item["sha256"] not in digests, "invalid or duplicate retained file")
        roles.add(item["role"])
        digests.add(item["sha256"])
        if "artifact_id" in item:
            identifier = item["artifact_id"]
            require(type(identifier) is int and identifier in artifacts
                    and artifacts[identifier].get("digest") == "sha256:" + item["sha256"]
                    and type(artifacts[identifier].get("size_in_bytes")) is int
                    and artifacts[identifier]["size_in_bytes"] == item["size"], "retained Actions artifact mismatch")
        next_install._transfer(args.schedule_review.parent / "retained" / item["sha256"], item)
    require(roles == {"rollback", "evidence"}, "retained rollback and evidence files both required")
    report["retained_files"] = len(digests)


def review_schedule(args, report):
    require(args.schedule_review is not None and args.review_sha256 and args.run_attempt is not None,
            "weekly reviews need --schedule-review, --review-sha256 and --run-attempt")
    review = pinned_snapshot(args.schedule_review, args.review_sha256)
    require(isinstance(review, dict)
            and set(review) == {"runs_sha256", "jobs_sha256", "repository", "previous", "artifacts", "cache", "retained"},
            "invalid weekly review")
    repo, previous, cache = (review.get(k) for k in ("repository", "previous", "cache"))
    require(isinstance(repo, dict) and repo.get("full_name") == GATE["REPOSITORY"]
            and isinstance(repo.get("default_branch"), str) and repo["default_branch"].strip(),
            "expected repository response with default branch")
    require(isinstance(previous, list) and len(previous) == args.run_attempt - 1
            and all(isinstance(row, dict) and set(row) == {"run", "jobs"} for row in previous)
            and isinstance(cache, dict),
            "all previous attempts and explicit cache observations required")
    branch = repo["default_branch"]
    runs = pinned_snapshot(args.runs, review.get("runs_sha256"))
    run = next((r for r in records(runs, "workflow_runs") if r["id"] == args.run_id), None)
    jobs = pinned_snapshot(args.jobs, review.get("jobs_sha256"))
    ids, attempts = set(), []
    for n, trial in enumerate([*previous, dict(run=run, jobs=jobs)], 1):
        attempts.append(schedule_attempt(trial.get("run"), trial.get("jobs"), n, args, branch, ids, cache))
    report.update(attempts=attempts, run_id=args.run_id, run_attempt=args.run_attempt, head_sha=args.sha,
                  default_branch=branch if branch in ("main", "codex/iris-next") else "other",
                  review_sha256=args.review_sha256)
    require(not cache, "cache observation outside a completed cache restore")
    verify_retention(review, report, args)
    latest = attempts[-1]
    errors = latest["issues"].copy()
    if latest["conclusion"] != "success":
        errors.append("latest scheduled attempt failed")
    if not sum(latest["cache"].values()):
        errors.append("no cache observations for latest scheduled attempt")
    return errors


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--sha", required=True, help="expected target commit")
    parser.add_argument("--run-id", required=True, type=int, help="expected Checks run")
    parser.add_argument("--run-attempt", type=int, help="also compare with a separately recorded attempt number")
    parser.add_argument("--runs", required=True, type=Path, help="saved workflow_runs JSON")
    parser.add_argument("--jobs", required=True, type=Path, help="saved latest attempt jobs JSON")
    parser.add_argument("--schedule-review", type=Path, help="private weekly review JSON")
    parser.add_argument("--review-sha256", help="independently retained SHA-256 of the weekly review")
    args = parser.parse_args(argv)
    report = {"preview_only": True, "release_authorized": False}
    weekly = args.schedule_review is not None or args.review_sha256 is not None
    try:
        if weekly:
            errors = review_schedule(args, report)
        else:
            attempt = latest_attempt(read_snapshot(args.runs), args.run_id, args.sha)
            report.update(run_id=args.run_id, run_attempt=attempt, head_sha=args.sha)
            if args.run_attempt is not None and args.run_attempt != attempt:
                raise ValueError(f"expected attempt {args.run_attempt}, found {attempt} in workflow_runs")
            errors = check_jobs(read_snapshot(args.jobs), args.run_id, attempt, args.sha)
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
        errors = ["could not read complete local snapshots or retained files"]
    except ValueError as error:
        errors = [str(error)]
    if weekly:
        report["schedule_review_complete"] = not errors
    print(json.dumps(dict(report, snapshot_consistent=not weekly and not errors, errors=errors), sort_keys=True))
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
