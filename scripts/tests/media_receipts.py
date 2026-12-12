"""Validate the captured libtest run before publishing media measurements."""
from contextlib import contextmanager
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def passed_test_output(log: str, test_name: str) -> list[str]:
    """Return only the output of one exact, successful libtest invocation."""
    lines = [line.strip() for line in log.splitlines() if line.strip()]
    starts = [i for i, line in enumerate(lines) if re.fullmatch(r"running \d+ tests?", line)]
    summaries = [line for line in lines if line.startswith("test result:")]
    if (len(starts) != 1 or lines[starts[0]] != "running 1 test"
            or len(summaries) != 1 or summaries[0] != lines[-1]
            or not re.fullmatch(r"test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; "
                                r"\d+ filtered out; finished in \d+(?:\.\d+)?s", summaries[0])):
        raise ValueError(f"expected a single passing libtest run for {test_name}")

    body = lines[starts[0] + 1:-1]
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


@contextmanager
def record_receipt(path: Path):
    # Invalidate the previous success before even resolving the tools. A killed
    # process must leave no success behind while a new run is in progress.
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists() and not path.is_file():
        raise ValueError(f"expected a regular receipt file at {path}")
    path.unlink(missing_ok=True)
    result = {"exit_code": 1}
    try:
        yield result
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        result["error"] = str(error)
        if isinstance(error, subprocess.CalledProcessError):
            result["exit_code"] = error.returncode
        print(error, file=sys.stderr)
        raise SystemExit(result["exit_code"]) from error
    else:
        result["exit_code"] = 0
    finally:
        with tempfile.TemporaryDirectory(dir=path.parent) as directory:
            staged = Path(directory) / "receipt.json"
            staged.write_text(json.dumps(result, ensure_ascii=False, allow_nan=False, indent=2) + "\n",
                              encoding="utf-8", newline="\n")
            staged.replace(path)
