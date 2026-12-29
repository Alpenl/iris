"""Publish source-bound companions to the existing plugin and media test results."""
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time

# Never copy argv, environment, platform dumps, paths or exception messages into evidence.
COMMANDS = {
    "jit-smoke": "iris --check-plugin-runtime",
    "ignored-tests": "IRIS_V2_REUSE_WORKSPACE_TESTS=1 python3 -B scripts/run-plugin-v2-ci.py",
    "ab-receipt": "python3 -B scripts/test-ab-playback.py --ffmpeg <ffmpeg> --ffprobe <ffprobe>",
    "adaptive-receipt": "python3 -B scripts/test-plugin-v2-playback.py --ffmpeg <ffmpeg>",
    "transport-receipt": "python3 -B scripts/test-plugin-v2-transport.py --ffmpeg <ffmpeg> --ffprobe <ffprobe>",
    "behavior-walk": "python3 -B scripts/behavior_walk.py --binary <iris> --output <json> --seed <n>",
    "folder-skips": "python3 -B scripts/test-folder-skips.py --bin <iris>",
    "photo-mode": "python3 -B scripts/test-photo-mode.py --bin <iris>",
    "photo-culling": "python3 -B scripts/test-photo-culling.py --bin <iris>",
    "photo-pipeline": "python3 -B scripts/test-photo-pipeline.py --bin <iris>",
    "photo-detail": "python3 -B scripts/test-photo-detail.py --bin <iris>",
    "photo-animation": "python3 -B scripts/test-photo-animation.py --bin <iris>",
    "photo-reading": "python3 -B scripts/test-photo-reading.py --bin <iris>",
    "photo-previews": "python3 -B scripts/test-photo-previews.py --bin <iris>",
    "photo-gallery": "python3 -B scripts/test-photo-gallery.py --bin <iris>",
    "photo-transfer": "python3 -B scripts/test-photo-transfer.py --bin <iris> --allow-desktop",
    "photo-matrix": "python3 -B scripts/test-photo-matrix.py --bin <iris> --matrix <verified-matrix>",
}
PHOTO_INPUTS = {
    "photo-pipeline": {"a.png", "b.png", "c.png", "replacement.png"},
    "photo-detail": {"detail.png"},
    "photo-culling": {"a.png", "b.png", "c.png", "d.png"},
    "photo-animation": {"motion.gif", "motion.apng", "poster.png", "motion.webp", "still.png", "still.webp",
                        "still.bmp", "panorama.bmp"},
    "photo-gallery": {"cards.json"},
    "photo-reading": {"dates:0.png", "dates:1.png", "dates:2.png", "broken:a.png", "broken:b.png", "broken:c.png",
                      "none:a.png", "none:b.png", "detail:tall.png", "detail:alpha.png"},
    "photo-previews": {"plain.jxl", "alpha.jxl", "right.dng", "strips.dng", "truncated.jxl", "truncated.dng"},
    "photo-transfer": {"oriented.png", "second.png", "excluded.png", "existing.png"},
}
COMMIT = re.compile(r"[0-9a-f]{40}(?:[0-9a-f]{24})?")
DIGEST = re.compile(r"[0-9a-f]{64}")
RUN_NUMBER = re.compile(r"[1-9][0-9]*")


def host() -> tuple[str, str]:
    machine = platform.machine().lower()
    arch = {"aarch64": "arm64", "amd64": "x86_64"}.get(machine, machine)
    return {"darwin": "macos", "win32": "windows"}.get(sys.platform, sys.platform), arch


def source_state(root: Path) -> tuple[str | None, bool | None]:
    """A source archive nested under another checkout cannot borrow its parent's HEAD."""
    if not (root / ".git").exists():
        return None, None
    env = os.environ.copy()
    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
        env.pop(key, None)

    def git(*args):
        return subprocess.check_output(
            ["git", "--no-optional-locks", *args], cwd=root, env=env, stderr=subprocess.DEVNULL, timeout=30,
        )

    try:
        commit = git("rev-parse", "--verify", "HEAD^{commit}").decode("ascii").strip()
        if COMMIT.fullmatch(commit):
            return commit, bool(git("status", "--porcelain=v1", "-z", "--untracked-files=normal"))
    except (OSError, subprocess.SubprocessError, UnicodeError):
        pass
    return None, None


def evidence_path(path: Path) -> Path:
    return path.with_suffix(".evidence.json") if path.suffix == ".json" else path.with_name(path.name + ".evidence.json")


def file_sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_json(path: Path, value: object) -> str:
    if path.exists() and not path.is_file():
        raise ValueError("expected a regular output file")
    raw = (json.dumps(value, ensure_ascii=False, allow_nan=False, indent=2) + "\n").encode("utf-8")
    with tempfile.TemporaryDirectory(dir=path.parent) as directory:
        staged = Path(directory) / "result.json"
        staged.write_bytes(raw)
        staged.replace(path)
    return hashlib.sha256(raw).hexdigest()


def command_for(kind: str, system: str, mode: str | None = None, status: str | None = None) -> str:
    """Display an allowlisted invocation without echoing any private arguments."""
    if kind == "ignored-tests" and status == "skipped":
        return "python3 -B scripts/run-plugin-v2-ci.py"
    command = COMMANDS[kind]
    if system == "windows" and kind in {"behavior-walk", "photo-pipeline", "photo-detail", "photo-matrix", "photo-mode", "photo-animation", "photo-gallery", "photo-previews", "photo-reading"}:
        command += " --allow-desktop-capture"
    return command + (" --release" if mode == "release" else "")


class _InvalidRun(ValueError):
    """Only fixed, non-sensitive reason codes may cross the publication boundary."""


def failure_reason(error: BaseException) -> str:
    if isinstance(error, _InvalidRun):
        return str(error)
    if isinstance(error, (KeyboardInterrupt, InterruptedError)):
        return "interrupted"
    if isinstance(error, FileNotFoundError):
        return "missing-input"
    if isinstance(error, (TimeoutError, subprocess.TimeoutExpired)):
        return "timeout"
    if isinstance(error, subprocess.CalledProcessError):
        return "process-failed"
    return "run-failed"


class RunEvidence:
    def __init__(self, root: Path, build_mode: str):
        self.started = time.monotonic()
        self.started_at = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")
        self.source_commit, self.source_dirty = source_state(root)
        self.build_mode = build_mode
        self.run_id = self.run_attempt = None
        self.inputs = {}
        self.results = {}

    def watch(self, path: Path) -> str:
        """Bind a result to the binary/fixture bytes checked immediately before execution."""
        digest = file_sha256(path)
        if self.inputs.setdefault(path, digest) != digest:
            raise _InvalidRun("input-changed")
        return digest

    def passed(self, kind: str, result: object, executable_sha256: str | None, fixtures: dict[str, str]):
        self.results[kind] = (result, executable_sha256, fixtures)

    def behavior_walk(self, result: dict):
        # A completed walk can contain a reproducible counterexample or a
        # bounded inconclusive observation. Preserve its evidence in both cases.
        self.results["behavior-walk"] = (result, result["executable_sha256"], result["fixtures"])

    def skip_inventory(self):
        self.results["ignored-tests"] = (None, None, {})

    def metadata(self, kind: str, status: str, *, digest=None, reason=None) -> dict:
        _, executable, fixtures = self.results[kind] if digest is not None else (None, None, {})
        system, arch = host()
        return {
            "schema": 1, "kind": kind, "source_commit": self.source_commit, "source_dirty": self.source_dirty,
            "platform": system, "arch": arch, "build_mode": self.build_mode,
            "run_id": self.run_id, "run_attempt": self.run_attempt, "started_at": self.started_at,
            "elapsed_seconds": round(time.monotonic() - self.started, 6), "command": command_for(kind, system, self.build_mode, status),
            "executable_sha256": executable, "fixtures": fixtures, "status": status, "result_sha256": digest,
            **({"reason": reason} if reason else {}),
        }


@contextmanager
def record_run(root: Path, paths: dict[str, Path], build_mode: str = "debug"):
    """Invalidate every sibling first. Publish success only after the whole invocation returns."""
    invalid = None
    for path in [*map(evidence_path, paths.values()), *paths.values()]:
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            if path.exists() and not path.is_file():
                raise ValueError("expected a regular output file")
            path.unlink(missing_ok=True)
        except (OSError, ValueError) as error:
            # One unwritable path must not leave other cases looking green.
            invalid = invalid or error
    if invalid is not None:
        raise invalid

    run = RunEvidence(root, build_mode)
    try:
        if os.environ.get("GITHUB_ACTIONS") == "true":
            identity = (os.environ.get("GITHUB_RUN_ID", ""), os.environ.get("GITHUB_RUN_ATTEMPT", ""))
            if not all(RUN_NUMBER.fullmatch(value) for value in identity):
                raise _InvalidRun("invalid-ci-identity")
            run.run_id, run.run_attempt = identity
            if run.source_dirty or run.source_commit != os.environ.get("GITHUB_SHA"):
                raise _InvalidRun("unexpected-ci-source")
        if run.source_commit is None or run.source_dirty is None:
            raise _InvalidRun("source-unavailable")
        yield run
        if any(file_sha256(path) != digest for path, digest in run.inputs.items()):
            raise _InvalidRun("input-changed")
        if source_state(root) != (run.source_commit, run.source_dirty):
            raise _InvalidRun("source-changed")
        if run.results.keys() != paths.keys():
            raise _InvalidRun("incomplete-run")
        companions = {}
        for kind, path in paths.items():
            result = run.results[kind][0]
            if kind == "ignored-tests" and result is None:
                record = run.metadata(kind, "skipped", reason="workspace-inventory-not-run")
            else:
                digest = write_json(path, result)
                status, reason = ("passed", None)
                if kind == "behavior-walk":
                    status, reason = result["status"], result.get("reason")
                record = run.metadata(kind, status, digest=digest, reason=reason)
                _validate(record, kind, result)
                if file_sha256(path) != digest:
                    raise _InvalidRun("result-changed")
            companions[evidence_path(path)] = record
        for path, record in companions.items():
            write_json(path, record)
    except BaseException as error:
        reason = failure_reason(error)
        for kind, path in paths.items():
            try:
                evidence_path(path).unlink(missing_ok=True)
                path.unlink(missing_ok=True)
                status = "skipped" if kind == "behavior-walk" else "failed"
                write_json(evidence_path(path), run.metadata(kind, status, reason=reason))
            except (OSError, ValueError):
                error.add_note("Could not publish failed run evidence.")
        raise


def _validate(record: dict, kind: str, result: object) -> None:
    """Check provenance, not the domain-specific runtime or libtest measurements."""
    if not isinstance(record, dict) or kind not in COMMANDS:
        raise ValueError("invalid evidence")
    try:
        mode, status = record["build_mode"], record["status"]
        identity = (record["run_id"], record["run_attempt"])
        elapsed, fixtures = record["elapsed_seconds"], record["fixtures"]
        commit, dirty = record["source_commit"], record["source_dirty"]
        started = record["started_at"]
        if (type(record["schema"]) is not int or record["schema"] != 1 or record["kind"] != kind
                or status not in ("passed", "failed", "skipped")
                or (mode != "debug" and not (kind in {"behavior-walk", "transport-receipt", "folder-skips", "photo-mode", "photo-matrix", *PHOTO_INPUTS} and mode == "release"))
                or record["command"] != command_for(kind, record["platform"], mode, status)
                or not all(re.fullmatch(r"[a-z0-9_]+", record[key]) for key in ("platform", "arch"))
                or (identity != (None, None) and not all(RUN_NUMBER.fullmatch(value) for value in identity))
                or not isinstance(started, str) or not started.endswith("Z")
                or datetime.fromisoformat(started).tzinfo != timezone.utc
                or type(elapsed) not in (float, int) or not math.isfinite(elapsed) or elapsed < 0
                or not isinstance(fixtures, dict) or not all(
                    re.fullmatch(r"[a-zA-Z0-9_.:-]+", name) and DIGEST.fullmatch(value)
                    for name, value in fixtures.items()
                )):
            raise ValueError("invalid evidence metadata")
        executable = record["executable_sha256"]
        if executable is not None and not DIGEST.fullmatch(executable):
            raise ValueError("invalid executable digest")
        interrupted = result is None and (status == "failed" or kind == "behavior-walk")
        if not (interrupted and commit is None and dirty is None):
            if not COMMIT.fullmatch(commit) or type(dirty) is not bool:
                raise ValueError("invalid evidence source")
        if kind == "behavior-walk":
            if status == "passed":
                if "reason" in record:
                    raise ValueError("unexpected walk failure")
            elif not re.fullmatch(r"[a-z-]+", record["reason"]):
                raise ValueError("invalid walk reason")
            if result is None:
                if status != "skipped" or record["result_sha256"] is not None or executable or fixtures:
                    raise ValueError("missing walk result")
            elif (not DIGEST.fullmatch(record["result_sha256"])
                  or result["platform"] != record["platform"]
                  or result["status"] != status or result.get("reason") != record.get("reason")
                  or result["fixtures"] != fixtures or result["executable_sha256"] != executable
                  or (status != "skipped" and (not executable or not fixtures))):
                raise ValueError("walk evidence does not match result")
            return
        if status != "passed":
            if (record["result_sha256"] is not None or not re.fullmatch(r"[a-z-]+", record["reason"])
                    or (status == "skipped" and kind != "ignored-tests")):
                raise ValueError("invalid failed or skipped evidence")
            return
        if ("reason" in record or not DIGEST.fullmatch(record["result_sha256"]) or not fixtures
                or (executable is None) != (kind == "ignored-tests")):
            raise ValueError("missing run digests")
        if kind == "jit-smoke":
            if fixtures != {row["plugin"]: row["content_sha256"] for row in result["plugins"]}:
                raise ValueError("plugin digests do not match")
        elif kind == "photo-mode":
            required = {"ffmpeg", "02.mp4", "long.png"} | {f"{i:02d}.png" for i in range(1, 16) if i != 2}
            if (set(fixtures) != required or result["fixtures"] != fixtures
                    or result["executable_sha256"] != executable):
                raise ValueError("photo inputs do not match result")
        elif kind == "photo-matrix":
            if ("manifest" not in fixtures or result["fixtures"] != fixtures
                    or result["executable_sha256"] != executable):
                raise ValueError("photo matrix inputs do not match result")
        elif kind in PHOTO_INPUTS:
            required = PHOTO_INPUTS[kind]
            if (set(fixtures) != required or result["fixtures"] != fixtures
                    or result["executable_sha256"] != executable):
                raise ValueError("photo inputs do not match result")
        elif kind == "folder-skips":
            if (set(fixtures) != {"episode.mp4", "ffmpeg"} or result["fixtures"] != fixtures
                    or result["executable_sha256"] != executable
                    or result["checks"] != ["intro", "natural-eof", "rewind", "manual-outro",
                                           "nested-folder", "privacy", "media-unchanged"]):
                raise ValueError("folder playback evidence does not match result")
        elif kind == "ignored-tests":
            if (not isinstance(result, list) or not result
                    or any(f"harness.{row['crate']}.{row['target']}" not in fixtures for row in result)):
                raise ValueError("missing test inventory or harness digests")
        else:
            expected = result["files"] if kind == "adaptive-receipt" else {"reference.mp4": result["fixture"]["sha256"]}
            if (type(result["exit_code"]) is not int or result["exit_code"] != 0
                    or result["source_commit"] != commit or result["source_dirty"] is not dirty
                    or result["test_executable_sha256"] != executable or fixtures != expected):
                raise ValueError("media evidence does not match result")
    except (KeyError, TypeError, OverflowError) as error:
        raise ValueError("malformed evidence") from error


def parse_evidence_json(raw):
    """Reject ambiguous fields and non-JSON numbers in receipts and attached results."""
    def unique_keys(pairs):
        result = dict(pairs)
        if len(result) != len(pairs):
            raise ValueError("duplicate JSON key")
        return result

    def invalid_number(_):
        raise ValueError("invalid JSON number")

    return json.loads(raw, object_pairs_hook=unique_keys, parse_constant=invalid_number)


def load_evidence(path: Path, kind: str) -> tuple[dict, object | None]:
    """Read one result exactly once. Consumers separately check expected source, platform and semantics."""
    sidecar = evidence_path(path)
    if sidecar.is_symlink() or path.is_symlink() or (sidecar.exists() and not sidecar.is_file()):
        raise ValueError("evidence must use regular files")
    record = parse_evidence_json(sidecar.read_bytes())
    result = None
    if isinstance(record, dict) and record.get("result_sha256") is not None:
        if not path.is_file():
            raise ValueError("missing evidence result")
        raw = path.read_bytes()
        if hashlib.sha256(raw).hexdigest() != record.get("result_sha256"):
            raise ValueError("evidence digest mismatch")
        result = parse_evidence_json(raw)
    _validate(record, kind, result)
    return record, result
