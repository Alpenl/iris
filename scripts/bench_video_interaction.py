#!/usr/bin/env python3
"""Challenge the native devtools Right-key seek measurement on Windows or Linux.

Each process plays the same 10 fps red/blue fixture in a fresh profile. First
measure two zero-delay groups. Then alternate control and delayed commands.
The endpoint is an applied seek, a matching paused clock and a blue decoded
image at a visible window, before composition. Physical input, scanout and
product acceptance are outside this test. Run verify to recompute from raw data.
"""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time

if __package__:
    from . import performance as perf, probe_native_window as native
else:
    import performance as perf
    import probe_native_window as native


SCHEMA = "iris.native-seek-trial/1"
CLIP_SHA256 = "e0b5c039a801f55792f1330bff8775de1e566b4e99590076ecee2cb842fb741f"
SESSIONS = ("windows", "linux-wayland", "linux-x11")
GROUPS = ("noise_a", "noise_b", "control", "delayed")
METRICS = ("entered_us", "forwarded_us", "applied_us", "target_us", "verified_us")
TOOLS = ("bench_video_interaction.py", "performance.py", "benchmark-plugin-v2.py", "probe_native_window.py")


def check(condition, reason):
    if not condition:
        raise ValueError(reason)


def plan(pairs, delay):
    check(type(pairs) is int and 2 <= pairs <= 100, "expected 2 to 100 pairs")
    check(type(delay) is int and 1 <= delay <= 1000, "expected 1 to 1000 milliseconds")
    for left, right in (GROUPS[:2], GROUPS[2:]):
        for _ in range(pairs):
            yield left, 0
            yield right, delay if right == "delayed" else 0


def token(data, index, group, delay):
    identity = f"{data['run_id']}:{data['binary_sha256']}:{index}:{group}:{delay}"
    return hashlib.sha256(identity.encode()).hexdigest()[:16]


def parse_proof(session, nonce, delay, proof):
    check(len(proof) == 4, "incomplete probe evidence")
    backend, red, timing, blue = proof
    check(backend in (f"iris-probe: backend {session} hardware", f"iris-probe: backend {session} software"),
          "unexpected display")
    for name, frame in (("red", red), ("blue", blue)):
        match = re.fullmatch(rf"iris-probe: {name} frame ([0-9]{{1,3}}) ([0-9]{{1,3}}) ([0-9]{{1,3}})", frame)
        check(match, "missing frame")
        first, green, last = map(int, match.groups())
        main, other = (first, last) if name == "red" else (last, first)
        check(175 <= main <= 255 and max(other, green) <= 80, "wrong frame")
    fields = timing.split(" ")
    check(len(fields) == 16 and fields[:3] == ["iris-seek:", nonce, str(delay)], "wrong seek identity")
    debug, arch, width, height, scale, decoder = fields[3:9]
    check(debug in ("true", "false") and re.fullmatch("[a-z0-9_]{1,32}", arch)
          and decoder in ("hardware", "software", "unknown"), "invalid build or decoder")
    for size in (width, height, scale):
        check(re.fullmatch(r"[0-9]{1,6}(?:\.[0-9]{1,9})?", size) and float(size) > 0, "invalid viewport")
    check(all(re.fullmatch("[0-9]{1,8}", field) for field in fields[9:]), "invalid clock values")
    start, end, entered, sent, applied, target, verified = map(int, fields[9:])
    check(200_000 <= start < 4_900_000 and abs(end - start - 5_000_000) <= 100_000,
          "wrong seek target for the 10 fps fixture")
    check(0 < verified <= 20_000_000 and entered <= sent <= min(applied, target)
          and max(applied, target) <= verified, "impossible seek timing order")
    check((sent - entered >= delay * 1000) if delay else sent == entered, "inconsistent queue delay")
    return (backend, *fields[3:9]), dict(zip(METRICS, (entered, sent, applied, target, verified)))


def read_trial(session, nonce, delay, code, output, diagnostics, root):
    native.validate(session, code, output, diagnostics, root)
    check("iris-probe:" not in diagnostics and "iris-seek:" not in diagnostics
          and "panicked at" not in output and "panicked at" not in diagnostics,
          "unexpected probe diagnostics")
    rows = [s for s in output.splitlines() if s.startswith(("iris-probe:", "iris-seek:"))]
    check(len(rows) == 9 and rows[3].startswith("iris-seek: ")
          and "iris-probe failed:" not in output and "iris-next-dev:" not in output,
          "missing, duplicate or misplaced seek timing")
    proof = [rows[i] for i in (0, 1, 3, 4)]
    parse_proof(session, nonce, delay, proof)
    return proof


def platform_session(session):
    return session in SESSIONS and sys.platform == ("win32" if session == "windows" else "linux")


def observe(binary, session, nonce, delay):
    with tempfile.TemporaryDirectory(prefix="iris-seek-") as folder:
        root = Path(folder).resolve()
        clip = root / "Iris 红 蓝 #1.y4m"
        native.write_clip(clip)
        check(perf.digest(clip) == CLIP_SHA256, "unexpected clip")
        env = native.environment(session, root, os.environ)
        if session != "windows":
            env = native.linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
        env["IRIS_PROBE_OUTPUT"] = f"seek:{nonce}:{delay}"
        result = subprocess.run([binary, "--probe-video", clip], cwd=root, env=env, timeout=35,
                                capture_output=True, encoding="utf-8", errors="replace")
        check(perf.digest(clip) == CLIP_SHA256, "clip changed")
        return read_trial(session, nonce, delay, result.returncode, result.stdout, result.stderr, root)


def contrast(groups):
    """Calibrate each percentile from the two controls collected before the challenge."""
    stats = [dict(perf.summarize(values), worst=max(values)) for values in groups]
    a, b, control, delayed = stats
    noise, delta, percent, signal = {}, {}, {}, {}
    for p in ("p50", "p95"):
        noise[p] = abs(b[p] - a[p])
        delta[p] = delayed[p] - control[p]
        percent[p] = 100 * delta[p] / control[p] if control[p] else None
        signal[p] = (delta[p] * 10 > control[p] and delta[p] > noise[p]) if control[p] else None
    return dict(zip(GROUPS, stats), noise_us=noise, delta_us=delta, change_percent=percent, signal=signal)


def verify(data):
    check(data["schema"] == SCHEMA and data["receipt_sha256"] == perf.receipt_digest(data),
          "unexpected or modified receipt")
    check(data["session"] in SESSIONS and data["fixture_sha256"] == CLIP_SHA256
          and data["host"] and re.fullmatch("[0-9a-f]{32}", data["run_id"]), "missing or wrong conditions")
    check(set(data["tools"]) == set(TOOLS)
          and all(re.fullmatch("[0-9a-f]{64}", v) for v in [data["binary_sha256"], *data["tools"].values()]),
          "missing tool or binary identity")
    rows = data["samples"]
    expected = list(plan(data["pairs"], data["delay_ms"]))
    check(0 < len(rows) <= len(expected), "invalid run length")
    groups = {group: [] for group in GROUPS}
    report = {"scope": "smoke" if data["pairs"] < 30 else "measurement", "acceptance": "not_assessed",
              "planned": len(expected), "attempted": len(rows), "unattempted": len(expected) - len(rows),
              "failed": 0, "valid": 0, "status": "incomplete"}
    last = 0
    conditions = None
    for index, row in enumerate(rows):
        group, delay = expected[index]
        check(row["group"] == group and type(row["offset_ns"]) is int and row["offset_ns"] >= last
              and type(row["duration_ns"]) is int and row["duration_ns"] > 0, "wrong sample order")
        last = row["offset_ns"] + row["duration_ns"]
        if "failure" in row:
            check(index + 1 == len(rows) and "proof" not in row
                  and row["failure"] in ("timeout", "probe", "identity", "interrupted"), "invalid failure")
            report.update(failed=1, reason=row["failure"])
            return report
        nonce = token(data, index, group, delay)
        observed, clocks = parse_proof(data["session"], nonce, delay, row["proof"])
        check(clocks["verified_us"] * 1000 <= row["duration_ns"], "seek outlived its process")
        if conditions is None:
            conditions = observed
        check(conditions == observed, "mixed display, build or decoder")
        groups[group].append(clocks)
        report["valid"] += 1
    check(len(rows) == len(expected), "missing observations without a failure")
    for name in METRICS:
        report[name] = contrast([[item[name] for item in group] for group in groups.values()])
    report["status"] = "detected" if any(report["verified_us"]["signal"].values()) else "not_detected"
    return report


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


def capture(binary, session, pairs, delay, output, commit=None):
    check(platform_session(session), "wrong host for selected session")
    check(commit is None or re.fullmatch("[0-9a-f]{40}", commit), "expected full declared commit")
    schedule = list(plan(pairs, delay))
    binary = binary.resolve(strict=True)
    data = dict(schema=SCHEMA, run_id=secrets.token_hex(16), started=datetime.now(timezone.utc).isoformat(),
                binary_sha256=perf.digest(binary), declared_commit=commit, session=session, host=perf.host(),
                tools={name: perf.digest(perf.SCRIPTS / name) for name in TOOLS}, fixture_sha256=CLIP_SHA256,
                pairs=pairs, delay_ms=delay, samples=[])
    with output.open("x", encoding="utf-8") as stream:
        origin = time.perf_counter_ns()
        for i, (group, ms) in enumerate(schedule):
            start = time.perf_counter_ns()
            row = {"offset_ns": start - origin, "group": group}
            try:
                if perf.digest(binary) != data["binary_sha256"]:
                    row["failure"] = "identity"
                else:
                    nonce = token(data, i, group, ms)
                    row["proof"] = observe(binary, session, nonce, ms)
            except subprocess.TimeoutExpired:
                row["failure"] = "timeout"
            except KeyboardInterrupt:
                row["failure"] = "interrupted"
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError):
                # Do not copy subprocess output, temp paths or user data into the receipt.
                row["failure"] = "probe"
            row["duration_ns"] = time.perf_counter_ns() - start
            data["samples"].append(row)
            if "failure" in row:
                break
        data["receipt_sha256"] = perf.receipt_digest(data)
        json.dump(data, stream, allow_nan=False, indent=2)
        stream.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("capture")
    run.add_argument("--bin", type=Path, required=True, help="Iris built with iris/devtools")
    run.add_argument("--session", choices=SESSIONS, required=True)
    run.add_argument("--output", type=Path, required=True)
    run.add_argument("--pairs", type=int, default=30, help="4 fresh windows per pair, fewer than 30 is smoke only")
    run.add_argument("--delay-ms", type=int, default=250)
    run.add_argument("--commit", help="declared full source commit, when known")
    commands.add_parser("verify").add_argument("output", type=Path)
    args = parser.parse_args()
    if args.command == "capture":
        capture(args.bin, args.session, args.pairs, args.delay_ms, args.output, args.commit)
    report = verify(load(args.output))
    print(json.dumps(report, allow_nan=False, indent=2))
    return 0 if report["status"] == "detected" else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, TypeError, KeyError, IndexError, OverflowError) as error:
        sys.exit(f"Invalid seek trial ({type(error).__name__})")
