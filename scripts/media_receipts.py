"""Validate the captured libtest run before publishing media measurements."""
from contextlib import contextmanager
import json
from pathlib import Path
import re
import subprocess
import sys

from run_evidence import failure_reason, record_run, write_json
from rust_tests import successful_run


def passed_test_output(log: str, test_name: str) -> list[str]:
    """Return only the output of one exact, successful libtest invocation."""
    count, body = successful_run(test_name, log)
    if count != 1:
        raise ValueError(f"expected only {test_name}, got {count} tests")
    tests = [i for i, line in enumerate(body) if re.match(r"test \S+ \.\.\. ", line)]
    prefix = f"test {test_name} ... "
    if len(tests) != 1 or tests[0] not in (0, len(body) - 1) or not body[tests[0]].startswith(prefix):
        raise ValueError(f"expected exactly one test named {test_name}")
    # Single-threaded --nocapture prints the name before the first log line
    # and a standalone "ok". A parallel harness prints "test NAME ... ok" last.
    body[tests[0]] = body[tests[0]].removeprefix(prefix)
    if body[-1] != "ok":
        raise ValueError(f"missing successful completion of {test_name}")
    return body[:-1]


def measurement(log: str, test_name: str, prefix: str) -> str:
    lines = passed_test_output(log, test_name)
    values = [line.removeprefix(prefix) for line in lines if line.startswith(prefix)]
    if len(values) != 1:
        raise ValueError(f"expected one {prefix} measurement from {test_name}")
    return values[0]


def build_media_test(root: Path, env: dict, *, release: bool = False) -> Path:
    """Execute exactly the test artifact emitted by this Cargo build, including for HLS."""
    target = "player_scoped_plugin"
    command = ["cargo", "test", "--locked", "-p", "iris-app", "--test", target, "--no-run",
               "--message-format=json-render-diagnostics"]
    if release:
        command.append("--release")
    build = subprocess.run(command, cwd=root, env=env, stdout=subprocess.PIPE, encoding="utf-8",
                           check=True, timeout=None if release else 300)
    artifacts = (json.loads(line) for line in build.stdout.splitlines() if line.startswith("{"))
    tests = [item for item in artifacts if item.get("reason") == "compiler-artifact" and item.get("executable")
             and item["target"]["name"] == target and "test" in item["target"]["kind"]
             and item["profile"].get("test") is True]
    debug = not release
    if len(tests) != 1 or tests[0]["profile"].get("debug_assertions") is not debug:
        raise ValueError("expected one player_scoped_plugin test executable with the requested profile")
    return Path(tests[0]["executable"])


@contextmanager
def record_receipt(root: Path, path: Path, kind: str, *, release: bool = False):
    result = {"exit_code": 1}
    try:
        with record_run(root, {kind: path}, "release" if release else "debug") as run:
            result.update(source_commit=run.source_commit, source_dirty=run.source_dirty)
            yield result, run
            result["exit_code"] = 0
            fixtures = result["files"] if kind == "adaptive-receipt" else {"reference.mp4": result["fixture"]["sha256"]}
            run.passed(kind, result, result["test_executable_sha256"], fixtures)
    except BaseException as error:
        # Keep the legacy failed receipt and the original process exit code. Its
        # captured libtest output is local only and never part of CI uploads.
        result["exit_code"] = error.returncode if isinstance(error, subprocess.CalledProcessError) else 1
        result["error"] = failure_reason(error)
        try:
            write_json(path, result)
        except (OSError, ValueError):
            error.add_note("Could not publish failed media receipt.")
        if isinstance(error, (OSError, ValueError, subprocess.SubprocessError)):
            print(f"{kind} failed ({result['error']})", file=sys.stderr)
            raise SystemExit(result["exit_code"]) from error
        raise
