#!/usr/bin/env python3
"""Validate the Checks workflow's direct needs against ci-changes.py outputs."""

import json
import os
import re
import sys


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate result key")
        result[key] = value
    return result


def revisions(event, env):
    candidate = env.get("GITHUB_SHA", "")
    base = env.get("CHECKS_BASE", "")
    commit = re.compile(r"[0-9a-f]{40}(?:[0-9a-f]{24})?")
    if not commit.fullmatch(candidate):
        raise ValueError("invalid candidate commit")
    if event not in ("pull_request", "merge_group"):
        return f"Candidate {candidate}"
    if not commit.fullmatch(base):
        raise ValueError("invalid base commit")
    if event == "merge_group" and env.get("CHECKS_QUEUE_HEAD") != candidate:
        raise ValueError("candidate does not match the merge group head")
    return f"Base {base}, candidate {candidate}"


def planned_checks(event, needs):
    if event not in ("pull_request", "merge_group", "push", "workflow_dispatch", "schedule"):
        raise ValueError("unexpected Checks event")
    if not isinstance(needs, dict) or not isinstance(needs.get("changes"), dict):
        raise ValueError("missing changes job")
    changes = needs["changes"]
    if changes.get("result") != "success" or not isinstance(changes.get("outputs"), dict):
        raise ValueError("changes did not produce a successful plan")
    flags = [changes["outputs"].get(key) for key in
             ("docs_only", "scripts_only", "official_plugins_changed")]
    if any(flag not in ("true", "false") for flag in flags) or flags.count("true") > 1:
        raise ValueError("invalid or missing changes outputs")
    docs, scripts, rebuild = (flag == "true" for flag in flags)
    if event != "pull_request" and not rebuild:
        raise ValueError("non-PR runs require all platforms and an official rebuild")
    full = not docs and not scripts

    # None means a job-level skip. Other jobs must succeed even when only their
    # explanatory step runs. Each named output is a real step's outcome.
    return {
        "changes": {},
        "official-plugins": {"verify": not docs and not rebuild, "rebuild": rebuild},
        "wasm-fixtures": {"verify": full},
        "linux-headless": {"tests": True} if full else None,
        "linux-native": {"x11": True, "wayland": True} if full else None,
        "macos": {"project": not docs, "arm64": full, "intel": full and event != "pull_request"},
        "windows-media": {},
        "windows": {"project": not docs, "playback": full},
        "advisories": {} if event == "schedule" else None,
    }


def summarize(event, needs):
    plan = planned_checks(event, needs)
    errors = []
    if set(needs) - plan.keys():
        errors.append("unrecognized jobs outside the Checks plan")
    lines = [f"Checks for {event}"]
    for job, steps in plan.items():
        expected = "skipped" if steps is None else "success"
        record = needs.get(job)
        if not isinstance(record, dict):
            errors.append(f"{job} missing or invalid")
            continue
        result = record.get("result")
        if result not in ("success", "failure", "cancelled", "skipped"):
            result = "missing or invalid"
        if result != expected:
            errors.append(f"{job} expected {expected}, got {result}")
        outputs = record.get("outputs", {})
        if not isinstance(outputs, dict):
            errors.append(f"{job} invalid outputs")
            continue
        detail = []
        for step, required in (steps or {}).items():
            outcome = outputs.get(step, "skipped")
            if required:
                detail.append(step)
                if outcome != "success":
                    errors.append(f"{job}.{step} missing or unsuccessful")
            else:
                detail.append(f"{step} excluded")
                if outcome != "skipped":
                    errors.append(f"{job}.{step} outside the selected plan")
        suffix = f" ({', '.join(detail)})" if detail else ""
        lines.append(f"- {job}{suffix} expected {expected}, got {result}")
    return lines, errors


def main():
    try:
        needs = json.loads(os.environ.get("CHECKS_NEEDS", ""), object_pairs_hook=unique_object)
    except (ValueError, RecursionError):
        print("Checks blocked by missing or invalid JSON results.")
        return 1
    try:
        event = os.environ.get("GITHUB_EVENT_NAME")
        lines, errors = summarize(event, needs)
        lines.insert(1, revisions(event, os.environ))
    except ValueError as error:
        print(f"Checks blocked by {error}")
        return 1
    print(*lines, sep="\n")
    for message in errors:
        print(f"Checks blocked by {message}")
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
