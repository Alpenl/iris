#!/usr/bin/env python3
"""Compare offline Next Checks snapshots for one main push. Never authorizes publication.

Supply the complete workflow_runs response for the target commit and the complete
jobs response for that run's latest attempt. Exit 0 only means that these local
records agree. Their origin and freshness cannot be verified offline.
"""

import argparse
import json
from pathlib import Path
import runpy
import sys


HERE = Path(__file__).resolve().parent
GATE = runpy.run_path(str(HERE / "release/check-release-gate.py"))
SUMMARY = runpy.run_path(str(HERE / "ci-summary.py"))
DESKTOP_RUNNERS = GATE["NEXT_DESKTOP_RUNNERS"]
PUSH_STEPS = GATE["NEXT_REQUIRED_STEPS"]
latest_attempt = GATE["next_attempt"]
check_jobs = GATE["next_job_errors"]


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
