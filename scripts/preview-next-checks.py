#!/usr/bin/env python3
"""Compare offline Next Checks snapshots for one main push. Never authorizes publication.

Supply the complete workflow_runs response for the target commit and the complete
jobs response for that run's latest attempt. Exit 0 only means that these local
records agree. Their origin and freshness cannot be verified offline.
"""

import argparse
import json
from pathlib import Path
import re
import runpy
import sys


HERE = Path(__file__).resolve().parent
GATE = runpy.run_path(str(HERE / "release/check-release-gate.py"))
SUMMARY = runpy.run_path(str(HERE / "ci-summary.py"))
LINUX, MAC_ARM, MAC_INTEL, WINDOWS = GATE["NEXT_DESKTOP_JOBS"]
DESKTOP_RUNNERS = {LINUX: "ubuntu-24.04", MAC_ARM: "macos-15", MAC_INTEL: "macos-15-intel", WINDOWS: "windows-2025"}
PLAYBACK = "Verify non-empty Next playback tests using the workspace binaries"

# The jobs API exposes display names and steps, not the live needs context.
# Require the actual summary and its comparison step alongside its dependencies.
PUSH_STEPS = {
    "changes": ("Classify changed files",),
    "official-plugins": ("Rebuild official Wasm plugins in pinned linux/amd64 container and verify byte-for-byte",),
    "wasm-fixtures": ("Verify fresh or cached Wasm example and contract fixtures",),
    "linux-headless": ("Test portable session and player logic without a desktop SDK",),
    LINUX: ("Verify X11 window, frames and keyboard in a private X server",
            "Verify Wayland window, frames and keyboard on a separate nested Weston"),
    MAC_ARM: (PLAYBACK,),
    MAC_INTEL: (PLAYBACK,),
    "windows-media / build": (),
    WINDOWS: (PLAYBACK,),
    "Next checks summary": ("Compare job results with the selected checks",),
    "advisories": (),  # Schedule only. The push workflow records this job as skipped.
}


def positive_id(value):
    return type(value) is int and value > 0


def records(data, key):
    if not isinstance(data, dict):
        raise ValueError(f"missing {key} response")
    rows = GATE["complete_list"](data, key)
    seen = set()
    for row in rows:
        if not isinstance(row, dict) or not positive_id(row.get("id")) or row["id"] in seen:
            raise ValueError(f"invalid or duplicate ID in {key}")
        seen.add(row["id"])
    return rows


def latest_attempt(runs, run_id, sha):
    if not positive_id(run_id) or not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("expected a positive run ID and a full lowercase commit SHA")
    run = next((row for row in records(runs, "workflow_runs") if row["id"] == run_id), None)
    if run is None:
        raise ValueError("requested run missing from workflow_runs")
    if not isinstance(run.get("event"), str) or not all(
        isinstance(run.get(key), dict) for key in ("repository", "head_repository")
    ):
        raise ValueError("missing run event or repository")
    eligible, reason = GATE["run_eligibility"](run, GATE["REPOSITORY"], sha)
    if not eligible:
        raise ValueError(reason)
    if run.get("status") != "completed" or run.get("conclusion") != "success":
        raise ValueError("the entire selected run must have completed successfully")
    if not positive_id(run.get("run_attempt")):
        raise ValueError("invalid latest attempt in workflow_runs")
    return run["run_attempt"]


def check_jobs(data, run_id, attempt, sha):
    jobs = records(data, "jobs")
    errors = []
    if any(not isinstance(row.get("name"), str) or row["name"] not in PUSH_STEPS for row in jobs):
        errors.append("unexpected jobs outside the Next push workflow")
    for name, required in PUSH_STEPS.items():
        matches = [row for row in jobs if row.get("name") == name]
        if len(matches) != 1:
            errors.append(f"{name} expected once, found {len(matches)}")
            continue
        job = matches[0]
        if not positive_id(job.get("run_id")) or job["run_id"] != run_id or job.get("head_sha") != sha:
            errors.append(f"{name} belongs to another run or commit")
        if not positive_id(job.get("run_attempt")) or job["run_attempt"] != attempt:
            errors.append(f"{name} does not belong to the latest attempt")
        # Some saved responses lack these fields. A display name cannot override
        # a different branch, workflow, or another target's explicit runner.
        workflows = (None, "Checks", "Build pinned media SDK") if name == "windows-media / build" else (None, "Checks")
        if job.get("head_branch") not in (None, "main") or job.get("workflow_name") not in workflows:
            errors.append(f"{name} belongs to another branch or workflow")
        labels = job.get("labels")
        if name in DESKTOP_RUNNERS and labels is not None:
            other_targets = set(DESKTOP_RUNNERS.values()) - {DESKTOP_RUNNERS[name]}
            if not isinstance(labels, list) or any(not isinstance(label, str) or label in other_targets for label in labels):
                errors.append(f"{name} has conflicting runner labels")
        expected = "skipped" if name == "advisories" else "success"
        if job.get("status") != "completed" or job.get("conclusion") != expected:
            errors.append(f"{name} expected completed/{expected}")
        if not required:
            continue
        steps = job.get("steps", [])
        if not isinstance(steps, list) or any(not isinstance(step, dict) for step in steps):
            errors.append(f"{name} invalid step records")
            continue
        for step in required:
            results = [(row.get("status"), row.get("conclusion")) for row in steps if row.get("name") == step]
            if results != [("completed", "success")]:
                errors.append(f"{name} requires exactly one successful step named {step}")
    return errors


def read_snapshot(path):
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=SUMMARY["unique_object"])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--sha", required=True, help="expected target commit")
    parser.add_argument("--run-id", required=True, type=int, help="expected Checks run")
    parser.add_argument("--run-attempt", type=int, help="also compare with a separately recorded attempt number")
    parser.add_argument("--runs", required=True, type=Path, help="saved workflow_runs JSON")
    parser.add_argument("--jobs", required=True, type=Path, help="saved latest attempt jobs JSON")
    args = parser.parse_args(argv)
    report = {"preview_only": True, "release_authorized": False}
    try:
        attempt = latest_attempt(read_snapshot(args.runs), args.run_id, args.sha)
        report.update(run_id=args.run_id, run_attempt=attempt, head_sha=args.sha)
        if args.run_attempt is not None and args.run_attempt != attempt:
            raise ValueError(f"expected attempt {args.run_attempt}, found {attempt} in workflow_runs")
        errors = check_jobs(read_snapshot(args.jobs), args.run_id, attempt, args.sha)
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
        errors = ["could not read complete local UTF-8 JSON snapshots"]
    except ValueError as error:
        errors = [str(error)]
    print(json.dumps(dict(report, snapshot_consistent=not errors, errors=errors), sort_keys=True))
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
