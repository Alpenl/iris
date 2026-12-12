#!/usr/bin/env python3
"""Measure real timeline clicks, drag releases and decoded video markers in two fresh processes."""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

if __package__:
    from . import bench_photo as bench, video_frames as video
else:
    import bench_photo as bench
    import video_frames as video

ui, perf, ms = bench.UI, bench.perf, bench.elapsed
SCHEMA = "iris.video-bench/1"
TIMEOUT = 12
TOLERANCE = 5 / video.FPS
COUNTERS = ("frame-drop-count", "decoder-frame-drop-count", "vo-delayed-frame-count", "mistimed-frame-count")
HARNESSES = (*bench.HARNESSES, "video_frames.py", "bench_video.py")
ACTIVITY = ("exact", "fast", "drag_moves", "previews")


def check(condition, message):
    if not condition:
        raise ValueError(message)


def workload(pixels):
    yield "open", [], 0
    if pixels:
        yield "motion", [], 0
    yield "single", [11.35], 0
    yield "burst", [2.12, 8.23, 13.78, 3.47, 7.69, 14.88, 4.32, 9.59], 40
    yield "drag", [2.1, *(2.35 + i * .7 for i in range(16)), *(12.5 - .45 * i for i in range(10)), 6.7], 16
    yield "keyboard", [4.5, 12.5], 0


def controls(name, targets, rect):
    for i, seconds in enumerate(targets):
        cmd = "click"
        if name == "drag":
            cmd = "drag-start" if i == 0 else "drag-end" if i == len(targets) - 1 else "drag-move"
        yield cmd, round(rect["x"] + rect["w"] * seconds / video.SECONDS, 2), round(rect["y"] + rect["h"] / 2, 2)


def remaining(start):
    left = start + TIMEOUT - time.perf_counter()
    if left <= 0:
        raise TimeoutError("observation")
    return left


def timeline(session):
    ui["reveal_dock"](session)
    return ui["wait"](lambda: ui["interaction"](session)["timeline"],
                      lambda r: r and r["w"] > 100 and r["h"] > 0, "timeline")


def gesture(session, a, targets, interval):
    rect = timeline(session)
    a.update(rect=rect, inputs=[], interval_ms=interval)
    epoch = time.perf_counter()
    # Schedule all inputs independently of the control pipe's acknowledgement latency.
    for i, (cmd, x, y) in enumerate(controls(a["name"], targets, rect)):
        delay = epoch + i * interval / 1000 - time.perf_counter()
        if delay > 0:
            time.sleep(delay)
        sent = time.perf_counter()
        session.send(f"{cmd} {x} {y}")
        a["inputs"].append(dict(command=cmd, x=x, y=y, sent_ms=ms(epoch, sent)))
    for event in a["inputs"]:
        prefix = bench.PREFIX + event["command"] + " "
        when, line = session.wait_for(prefix, remaining(sent))
        event["ack_ms"] = round(ms(epoch, when) - event["sent_ms"], 3)
        answer = line[len(prefix):]
        if event["command"] == "click":
            check(all(abs(float(u) - event[k]) < .02 for u, k in zip(answer.split(), ("x", "y"), strict=True)),
                  "incorrect-click-ack")
        else:
            check(answer == "ok", "drag-rejected")
    return sent


def resources(session):
    try:
        rss, _, cpu = perf.JIT["sample_process_metrics"](session.proc)
    except (OSError, subprocess.SubprocessError):
        rss = cpu = None
    return dict(rss_bytes=rss, cpu_s=cpu, at_s=time.perf_counter())


def state(session, start, rows):
    before = time.perf_counter()
    session.send("state")
    when, line = session.wait_for(bench.PREFIX + "state ", remaining(start))
    pos, duration, paused = re.search(r"pos=([\d.-]+) dur=([\d.-]+) paused=(true|false)", line).groups()
    p = dict(pos=float(pos), duration=float(duration), paused=paused == "true",
             size=list(map(int, re.search(r"\bvideo=\((\d+), (\d+)\)", line).groups())),
             rect=bench.frames.video_rect(line), width=bench.frames.window_width(line),
             visibility=bench.window_state(line), at_ms=ms(start, when), reply_ms=ms(before, when))
    rows.append(p)
    check(when >= before and p["visibility"] in bench.DISPLAYABLE, "stale-or-hidden-window")
    return p


def playback(session, row):
    def boundary():
        return dict(**resources(session), hwdec=session.get_prop("hwdec-current"),
                    **{key: ui["number"](session, key) for key in (*COUNTERS, "avsync", "time-pos")})

    # No screenshots or synchronous mpv queries during the five-second playback interval.
    play = row["play"] = dict(before=boundary(), states=[])
    start = time.perf_counter()
    while state(session, start, play["states"])["at_ms"] < 5000:
        time.sleep(.1)
    play["after"] = boundary()


def cache_matches(p, size, target):
    return (p["size"] == size and abs(p["duration"] - video.SECONDS) < .06
            and (target is None or p["paused"] and abs(p["pos"] - target) <= TOLERANCE))


def frame_matches(n, target, previous):
    return (n is not None and (previous is None or n >= previous + 5)
            and (target is None or abs(n / video.FPS - target) <= TOLERANCE))


def settled(q, target):
    check(q["seeking"] in ("yes", "no"), "missing-seeking")
    if q["seeking"] == "yes":
        return False
    check(q["confirmed"] in ("yes", "no") and q["pause"] in ("yes", "no"), "missing-confirmation")
    return (q["confirmed"] == "no" and q["pause"] == ("yes" if target is not None else "no")
            and q["pos"] is not None and 0 <= q["pos"] < video.SECONDS
            and (target is None or abs(q["pos"] - target) <= TOLERANCE))


def observe(session, path, start, action, pixels, previous):
    """One shared action deadline. Time starts at open or the final input, including its ACK."""
    case, target = path.stem, action["target"]
    size = list(video.CASES[case][:2])
    shot = session.private_dir / "video-frame.png"
    action.update(states=[], frames=[], probes=[])

    def read(fn, *args):
        session.timeout = remaining(start)
        return fn(*args)

    timeout = session.timeout
    try:
        while True:
            p = state(session, start, action["states"])
            ready = cache_matches(p, size, target)
            if ready and "cache_ms" not in action:
                p["media_ready"] = read(ui["interaction"], session)["media_ready"]
                if p["media_ready"]:
                    action["cache_ms"] = ms(start)
            if ready and action["name"] == "keyboard":
                # A correct frame observed before the old timer fires can be lost again.
                ready = not read(ui["interaction"], session)["timeline_activity"]["queued_click"]
            if pixels:
                if not (p["rect"] and min(p["rect"][2:]) > 0 and p["width"]):
                    time.sleep(min(.025, remaining(start)))
                    continue
                shot.unlink(missing_ok=True)
                f = dict(start_ms=ms(start))
                action["frames"].append(f)
                check(read(session.snap, shot), "snapshot-failed")
                f["finish_ms"] = ms(start)
                image = bench.decode_snapshot(shot)
                rgb = video.colors(image, p["rect"], p["width"], case)
                f.update(rgb=rgb, frame=video.marker(rgb, case), decoded_ms=ms(start), size=[image.width, image.height])
                if not frame_matches(f["frame"], target, previous):
                    continue
                action.setdefault("pixels_ms", f["finish_ms"])
            # In the pixel pass, defer all mpv property reads until a matching screenshot.
            if ready and "cache_ms" in action:
                q = dict(start_ms=ms(start))
                action["probes"].append(q)
                q["seeking"] = read(session.get_prop, "seeking")
                if q["seeking"] == "no" or len(action["probes"]) == 1:
                    q["pos"] = read(ui["number"], session, "time-pos")
                if q["seeking"] == "no":
                    q["pause"] = read(session.get_prop, "pause")
                    q["confirmed"] = read(session.get_prop, "seeking")
                q["finish_ms"] = ms(start)
                if settled(q, target):
                    action["mpv_ms"] = q["finish_ms"]
                    break
            time.sleep(min(.025, remaining(start)))

        action["path_match"] = read(ui["at_path"], session, path)
        action["vo"] = read(session.get_prop, "vo-configured")
        action["output"] = [read(ui["number"], session, "video-out-params/" + k) for k in ("dw", "dh")]
        last = state(session, start, action["states"])
        interaction = read(ui["interaction"], session)
        last["media_ready"] = interaction["media_ready"]
        check("timeline_activity" in interaction, "requires-timeline-counters")
        action["activity"] = interaction["timeline_activity"]
        action["verified_ms"] = ms(start)
        remaining(start)
    finally:
        shot.unlink(missing_ok=True)
        session.timeout = timeout


def exercise(session, path, row):
    pixels = row["pass"] == "presentation"
    ui["wait"](session.query_ui_json, lambda q: q["renders"] > 0, "first UI", timeout=TIMEOUT)
    row["first_ui_ms"] = ui["elapsed_ms"](session.launch_started_ns)
    bench.prepare_window(session, row)
    check(row["visibility_at_start"] in bench.DISPLAYABLE, "hidden-window")
    for name, targets, interval in workload(pixels):
        if name == "keyboard" and "queued_click" not in row["actions"][0]["activity"]:
            break  # Older builds can measure gestures but cannot prove this race.
        if name == "single":
            if not pixels:
                row["phase"] = "continuous"
                playback(session, row)
                playback_summary(row["play"], row["case"])
            row["phase"] = "pause"
            check(session.pause_playback(), "pause-rejected")
            ui["wait"](lambda: ui["reply"](session, "state"), lambda s: "paused=true" in s, "paused")
        row["phase"] = name
        action = dict(name=name, target=targets[-1] if targets else None, before=resources(session))
        row["actions"].append(action)
        start = gesture(session, action, targets, interval) if targets else time.perf_counter()
        if name == "open":
            session.send(f"open {path}")
        if name == "keyboard":
            action["target"] = 0
            action["pending"] = ui["interaction"](session)["timeline_activity"]
            check(action["pending"]["queued_click"] is True, "missed-queued-click")
            # Default Shift+Left steps back 30 seconds in a 16-second clip.
            action["handled"] = session.send_key("shift-left")
            check(action["handled"], "key-unhandled")
        previous = row["actions"][0]["frames"][-1]["frame"] if name == "motion" else None
        observe(session, path, start, action, pixels, previous)
        action["after"] = resources(session)
        validate_action(row, len(row["actions"]) - 1)

    # Check an uncached second after all timings, with the same real hover used in normal playback.
    row["phase"] = "hover"
    rect = timeline(session)
    session.move_mouse(rect["x"] + rect["w"] * 15.5 / video.SECONDS, rect["y"] + rect["h"] / 2)
    row["painted"] = ui["wait"](lambda: ui["interaction"](session)["painted_preview"],
                                lambda p: p and p["bucket"] == 15, "hover at 15 seconds")
    row["phase"] = "done"


def validate_action(row, index):
    case, pixels = row["case"], row["pass"] == "presentation"
    a = row["actions"][index]
    name, targets, interval = list(workload(pixels))[index]
    size = list(video.CASES[case][:2])
    target = 0 if name == "keyboard" else targets[-1] if targets else None
    check(a["name"] == name and a["target"] == target, "unexpected-target")
    if targets:
        check(a["interval_ms"] == interval, "unexpected-rate")
        sent = -1
        for e, expected in zip(a["inputs"], controls(name, targets, a["rect"]), strict=True):
            check((e["command"], e["x"], e["y"]) == expected and sent < e["sent_ms"]
                  and 0 <= e["ack_ms"] <= TIMEOUT * 1000, "invalid-input")
            sent = e["sent_ms"]
        check(max(e["sent_ms"] + e["ack_ms"] for e in a["inputs"]) <= sent + a["states"][0]["at_ms"] + .002,
              "observation-before-ack")
    check(a["path_match"] is True and a["vo"] == "yes" and a["output"] == size, "wrong-media-or-output")
    check(all(p["visibility"] in bench.DISPLAYABLE for p in a["states"]), "hidden-window")
    last = a["states"][-1]
    check(last["media_ready"] is True and cache_matches(last, size, target), "lost-ready-state")
    check(any(p.get("media_ready") is True and cache_matches(p, size, target) and p["at_ms"] <= a["cache_ms"]
              for p in a["states"][:-1]), "missing-cache-evidence")
    check(0 <= a["cache_ms"] <= a["mpv_ms"] <= last["at_ms"] <= a["verified_ms"] <= TIMEOUT * 1000,
          "invalid-timing")
    previous_ms = max(a["cache_ms"], a.get("pixels_ms", 0))
    for i, q in enumerate(a["probes"]):
        check(previous_ms <= q["start_ms"] <= q["finish_ms"] <= a["mpv_ms"], "invalid-mpv-timing")
        check(settled(q, target) == (i == len(a["probes"]) - 1), "unsettled-or-late")
        previous_ms = q["finish_ms"]
    check(a["probes"] and previous_ms == a["mpv_ms"], "missing-mpv-evidence")
    if pixels:
        previous = row["actions"][0]["frames"][-1]["frame"] if name == "motion" else None
        hits = []
        for f in a["frames"]:
            n = video.marker(f["rgb"], case)
            check(n == f["frame"] and 0 <= f["start_ms"] <= f["finish_ms"] <= f["decoded_ms"]
                  <= a["probes"][-1]["start_ms"], "invalid-frame")
            if frame_matches(n, target, previous):
                hits.append(f)
        check(hits and hits[0]["finish_ms"] == a["pixels_ms"] and a["frames"][-1] == hits[-1],
              "missing-or-stale-pixels")
        if target is not None:
            check(abs(hits[-1]["frame"] / video.FPS - a["probes"][-1]["pos"]) <= 2 / video.FPS,
                  "picture-and-time-disagree")
    else:
        check(not a["frames"] and "pixels_ms" not in a, "unexpected-screenshot")
    check(a["activity"]["held"] is False and not a["activity"].get("queued_click"), "unfinished-input")
    if targets:
        changes = {k: a["activity"][k] - row["actions"][index - 1]["activity"][k] for k in ACTIVITY}
        check(min(changes.values()) >= 0, "counter-regression")
        if name == "keyboard":
            check(a["handled"] is True and a["pending"]["queued_click"] is True
                  and a["activity"]["queued_click"] is False and a["pending"]["exact"] == a["activity"]["exact"],
                  "stale-click-overrode-key")
        else:
            check(changes["exact"] > 0, "no-timeline-seek")
        if name == "drag":
            check(changes["drag_moves"] > 0 and changes["fast"] > 0, "missing-drag")
        return changes
    return {}


def delta(a, b, key):
    x, y = a[key], b[key]
    return round(y - x, 3) if None not in (x, y) and y >= x else None


def playback_summary(play, case):
    states, first, last = play["states"], play["before"], play["after"]
    wall = delta(states[0], states[-1], "at_ms")
    check(states[-1]["at_ms"] >= 5000 and wall and len(states) >= 3, "short-playback")
    check(all(p["visibility"] in bench.DISPLAYABLE and not p["paused"]
              and cache_matches(p, list(video.CASES[case][:2]), None) for p in states), "unstable-playback")
    check(all(a["at_ms"] < b["at_ms"] and a["pos"] <= b["pos"] for a, b in zip(states, states[1:]))
          and states[0]["pos"] < states[-1]["pos"], "no-progress")
    speed = delta(states[0], states[-1], "pos") * 1000 / wall
    change, gap = states[0], 0
    for p in states:
        gap = max(gap, p["at_ms"] - change["at_ms"])
        if p["pos"] > change["pos"]:
            change = p
    cpu_s = delta(first, last, "cpu_s")
    cpu = round(100 * cpu_s / (last["at_s"] - first["at_s"]), 2) if cpu_s is not None else None
    drops = ", ".join(f"{key} Δ {delta(first, last, key)}" for key in COUNTERS)
    return (f"Progress {speed:.3f}×. Longest progress gap {gap:.1f} ms. "
            f"Slowest state reply {max(p['reply_ms'] for p in states):.1f} ms. "
            f"hwdec-current {first['hwdec']} → {last['hwdec']}. "
            f"CPU {cpu}% of one core. {drops}.")


def schedule(data):
    for run in range(1, data["runs"] + 1):
        for case in data["cases"]:
            for mode in ("playback", "presentation"):
                yield run, case, mode


def verify(data, fixtures):
    check(data["schema"] == SCHEMA and data["receipt_sha256"] == perf.receipt_digest(data), "invalid-receipt")
    b = data["binary"]
    check(re.fullmatch("[0-9a-f]{40}", b["source_commit"]) and re.fullmatch("[0-9a-f]{64}", b["sha256"])
          and b["build"] in ("debug", "release") and b["arch"] and data["host"]
          and all(re.fullmatch("[0-9a-f]{64}", data["harness"][s]) for s in HARNESSES), "invalid-identity")
    check(data["fixtures"] == fixtures and set(fixtures) == set(video.CASES)
          and data["cases"] and len(set(data["cases"])) == len(data["cases"])
          and set(data["cases"]) <= set(video.CASES) and data["hwdec"] in ("auto-safe", "no")
          and 1 <= data["runs"] <= 5, "invalid-workload")
    lines = [f"# Video · {data['label']} · {b['source_commit'][:12]} · {b['build']} · {data['hwdec']}",
             "Times in ms from open or final pointer input. Each pass uses a fresh process. Cache may be predictive.",
             "Presentation queries mpv after the first correct screenshot. Pixels include IPC and capture.",
             "None indicates an unavailable or reset counter. RSS is sampled. CPU seconds cover the entire gesture."]
    for expected, row in zip(schedule(data), data["samples"], strict=True):
        check(expected == (row["run"], row["case"], row["pass"]), "unexpected-sample")
        lines.extend(["", f"## {row['case']} {row['pass']} #{row['run']}"])
        if "error" in row:
            lines.append(f"FAILED in {row['phase']} — {row['error']}")
            continue
        pixels = row["pass"] == "presentation"
        queue_probe = "queued_click" in row["actions"][0]["activity"]
        check(row["phase"] == "done" and row["visibility_at_start"] in bench.DISPLAYABLE
              and row["top_at_start"] is True and row["painted"]["bucket"] == 15
              and len(row["actions"]) == len(list(workload(pixels))) - int(not queue_probe), "incomplete-run")
        lines.append(f"First UI ≤ {row['first_ui_ms']:.1f} ms. Painted hover at 15 s.")
        if not queue_probe:
            lines.append("Keyboard interruption not observed on this build.")
        if not pixels:
            lines.append(playback_summary(row["play"], row["case"]))
        lines += ["", "| Action | Last / max ACK | Cache ≤ | mpv ≤ | Pixels ≤ | Position s | Frame | "
                  "Exact / fast | Preview requests | CPU s | RSS MiB |",
                  "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
        for i, a in enumerate(row["actions"]):
            activity = validate_action(row, i)
            ack = [q["ack_ms"] for q in a.get("inputs", [])]
            rss = a["after"]["rss_bytes"]
            lines.append("| " + " | ".join(map(str, [
                a["name"], f"{ack[-1]} / {max(ack)}" if ack else "—", a["cache_ms"], a["mpv_ms"],
                a.get("pixels_ms", "—"), a["probes"][-1]["pos"], a["frames"][-1]["frame"] if pixels else "—",
                f"{activity['exact']} / {activity['fast']}" if activity else "—", activity.get("previews", "—"),
                delta(a["before"], a["after"], "cpu_s"), round(rss / 2**20, 1) if rss else None])) + " |")
    return "\n".join(lines) + "\n"


def capture(args):
    source = perf.commit(args.commit)
    binary = (args.bin or perf.ROOT / "target" / args.build / ("iris.exe" if os.name == "nt" else "iris")).resolve()
    identity = perf.binary_identity(binary, "devtools", args.build, source, perf.version_at(source))
    harness = {s: perf.digest(perf.SCRIPTS / s) for s in HARNESSES}
    for tool in ("ffmpeg", "ffprobe"):
        executable = shutil.which(tool)
        check(executable, f"{tool} required")
        harness[tool] = perf.digest(Path(executable))
    data = dict(schema=SCHEMA, label=args.label, captured_utc=datetime.now(timezone.utc).isoformat(),
                host=perf.host(), binary=identity, harness=harness, harness_commit=perf.commit("HEAD"),
                dirty=bool(perf.output("git", "status", "--porcelain")), hwdec=args.hwdec,
                capture="desktop-rectangle" if os.name == "nt" else "own-window",
                cases=args.cases, runs=args.runs, fixtures=video.fixtures(args.fixtures_dir, create=True), samples=[])
    for run, case, mode in schedule(data):
        print(run, case, mode, flush=True)
        row = {"run": run, "case": case, "pass": mode, "phase": "startup", "actions": []}
        data["samples"].append(row)
        try:
            with perf.ui_profile() as profile:
                with (Path(profile.name) / "settings.conf").open("a", encoding="utf-8") as f:
                    f.write(f"resume_playback = false\nhwdec = {args.hwdec}\n")
                with ui["IrisHarnessSession"](binary, profile=profile, timeout=TIMEOUT) as session:
                    exercise(session, args.fixtures_dir / f"{case}.mp4", row)
        except bench.CAPTURE_ERRORS as exc:
            # Keep partial evidence and the failing phase without exporting stderr or user paths.
            row["error"] = type(exc).__name__
            if type(exc) is ValueError and re.fullmatch("[a-z-]+", str(exc)):
                row["error"] += " " + str(exc)
    check(perf.digest(binary) == identity["sha256"], "binary-changed")
    data["receipt_sha256"] = perf.receipt_digest(data)
    return data


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("capture")
    run.add_argument("--commit", default="HEAD", help="declared source of the supplied binary")
    run.add_argument("--bin", type=Path)
    run.add_argument("--build", choices=("debug", "release"), default="debug")
    run.add_argument("--hwdec", choices=("auto-safe", "no"), default="auto-safe")
    run.add_argument("--cases", choices=video.CASES, nargs="+", default=list(video.CASES))
    run.add_argument("--runs", type=int, default=1)
    run.add_argument("--allow-desktop-capture", action="store_true")
    for sub in (run, commands.add_parser("verify")):
        sub.add_argument("label", type=perf.label)
        sub.add_argument("--results-dir", type=Path, default=perf.ROOT / "target/performance/video")
        sub.add_argument("--fixtures-dir", type=Path)
    args = parser.parse_args(argv)
    args.fixtures_dir = (args.fixtures_dir or args.results_dir / "fixtures").absolute()
    raw, report = (args.results_dir / f"{args.label}.{ext}" for ext in ("json", "md"))
    try:
        if args.command == "capture":
            if os.name == "nt" and not args.allow_desktop_capture:
                parser.error("Windows requires --allow-desktop-capture with the window unobscured")
            if sys.platform != "darwin" and os.name != "nt":
                parser.error("requires macOS or Windows")
            if not 1 <= args.runs <= 5 or len(set(args.cases)) != len(args.cases):
                parser.error("use 1–5 runs and distinct cases")
            if raw.exists() or report.exists():
                parser.error("use a fresh label")
            args.results_dir.mkdir(parents=True, exist_ok=True)
            data = capture(args)
            with raw.open("x", encoding="utf-8") as f:
                json.dump(data, f, allow_nan=False, indent=2)
        else:
            data = json.loads(raw.read_text(encoding="utf-8"))
            check(data["label"] == args.label, "wrong-label")
        summary = verify(data, video.fixtures(args.fixtures_dir))
        if args.command == "capture":
            with report.open("x", encoding="utf-8") as f:
                f.write(summary)
        print(summary, end="")
        return int(any("error" in row for row in data["samples"]))
    except bench.CAPTURE_ERRORS as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
