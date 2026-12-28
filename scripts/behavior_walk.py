#!/usr/bin/env python3
"""Replay seeded photo navigation in two real, isolated Iris windows.

A devtools build is required. Input is synthetic. Only four sampled RGB
triples per capture leave the disposable profile. Windows captures the desktop
rectangle and requires --allow-desktop-capture on an isolated desktop.
Exit 0 for verified, 1 for an observed violation, 2 for missing evidence.
"""

import argparse
import itertools
import json
from pathlib import Path
import random
import re
import runpy
import subprocess
import tempfile

import photo_frames as frames
import run_evidence as evidence
from plugin_ui_codecs import encode_rgb_png, load_image_rgb

ROOT = Path(__file__).resolve().parents[1]
UI = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
interaction, reply, wait = (UI[k] for k in ("interaction", "reply", "wait"))
KIND = "behavior-walk"
INPUTS = ["gpui-key", "synthetic-pointer", "window-activation"]
CAPTURES = {"macos": ("own-window", "own-window-sck"), "windows": ("desktop-rectangle",)}
LAYOUTS = ("RGBY", "GBYR", "BYRG", "YRGB")
NAMES = ("a.png", "b.png", "c.png", "guard.png")
SETUP = ["open-guard", "open-album"]
MAX_REPLAYS = 8
EXIT = {"passed": 0, "failed": 1, "skipped": 2}


def fixtures(folder):
    paths = []
    for name, layout in zip(NAMES, LAYOUTS, strict=True):
        path = folder / ("peer" if name == "guard.png" else "album") / name
        path.parent.mkdir(exist_ok=True)
        top, bottom = [b"".join(bytes(frames.SWATCHES[k]) * 480 for k in pair)
                       for pair in (layout[:2], layout[2:])]
        path.write_bytes(encode_rgb_png(960, 640, top * 320 + bottom * 320))
        paths.append(path)
    return paths


def schedule(seed):
    """Both routes traverse every directed edge. Vary the history before each turn."""
    rng = random.Random(seed)
    routes = ["key", "click"]
    rng.shuffle(routes)
    steps = SETUP.copy()
    for route in routes:
        for edge in rng.sample([0, 2], 2):
            if route == "key":
                steps += ["left", "right"] if edge == 0 else ["right", "left"]
            else:
                steps += [f"click-{edge}", "click-1"]
        steps += ["guard", "resume"]
    # Follow the second restoration with a cross-entry round trip.
    outward, back = rng.choice([("left", "click-1"), ("right", "click-1"),
                                 ("click-0", "right"), ("click-2", "left")])
    # Confirm the last turn did not also change the other window.
    return steps + [outward, back, "guard", "resume"]


def targets(steps):
    """A small independent oracle, also used to reject invalid reductions."""
    if not steps or steps[:2] != SETUP[:len(steps)]:
        raise ValueError("missing initial opens")
    result = [3, 1][:len(steps)]
    index = 1
    for action in steps[2:]:
        if (result[-1] == 3) != (action == "resume"):
            raise ValueError("wrong active window")
        if action == "guard":
            result.append(3)
            continue
        if action != "resume":
            target = {"left": index - 1, "right": index + 1,
                      "click-0": 0, "click-1": 1, "click-2": 2}[action]
            if target not in range(3) or abs(target - index) != 1:
                raise ValueError("turn must reach a different adjacent card")
            index = target
        result.append(index)
    return result


def swapped(steps):
    alternate = {"left": "right", "right": "left", "click-0": "click-2", "click-2": "click-0"}
    return SETUP + [alternate[steps[2]]]


def identify(rgb):
    if (not isinstance(rgb, list) or len(rgb) != 4
            or not all(isinstance(p, list) and len(p) == 3 and all(
                type(v) is int and 0 <= v <= 255 for v in p) for p in rgb)):
        raise ValueError("invalid RGB samples")
    pixels = dict(zip(frames.CORNERS, rgb))
    return next((i for i, layout in enumerate(LAYOUTS) if frames.layout_matches(pixels, layout)), None)


def wait_for_probe(read, description, **timing):
    # The shared poller signals expiry with AssertionError. Keep assertions from
    # the probe itself separate, and never publish the poller's last observation.
    def sample():
        try:
            return read()
        except AssertionError:
            raise RuntimeError("probe failed") from None

    try:
        return wait(sample, bool, description, **timing)
    except AssertionError:
        raise TimeoutError(description) from None


def active_player(session, owner):
    state = interaction(session)
    if state["window_id"] == owner and state["active"] and state["viewport_focus"] and state["privacy"]:
        return state


def visible(session, window_id, after, target):
    """Sample a committed, painted generation, without waiting for the intended identity."""
    path = session.private_dir / "sample.png"
    previous = None

    def ready():
        state = active_player(session, window_id)
        if not state:
            return None
        generation = state["photo_generation"]
        if (state["media_ready"] and state["photo_native"]
                and not state["photo_upgrading"] and generation > after
                and state["photo_viewport_scene"] == [generation, True]
                and state["photo_ready_index"] is not None
                and state["photo_ready_index"] == state["photo_committed_index"] == state["photo_target_index"]):
            return state

    def read():
        nonlocal previous
        state = ready()
        if not state:
            previous = None
            return None
        generation, index = state["photo_generation"], state["photo_ready_index"]
        line = reply(session, "state")
        rect, width = frames.video_rect(line), frames.window_width(line)
        backend = re.search(r"\bcapture=([a-z-]+) visibility=(visible|shown)\b", line)
        if not (backend and width and rect and len(rect) == 4 and min(rect[2:]) > 0):
            previous = None
            return None
        path.unlink(missing_ok=True)
        if not session.snap(path):
            raise RuntimeError("window capture unavailable")
        samples = frames.quadrants(load_image_rgb(path), rect, width)
        rgb = [list(samples[k]) for k in frames.CORNERS]
        actual = identify(rgb)
        fresh = ready()
        if (actual is None or not fresh
                or (fresh["photo_generation"], fresh["photo_ready_index"]) != (generation, index)):
            previous = None
            return None
        # One outdated compositor frame during handoff is inconclusive.
        shots = [rgb]
        if actual != target:
            if not previous or previous[:3] != (generation, index, actual):
                previous = (generation, index, actual, rgb)
                return None
            shots.insert(0, previous[3])
        return dict(window_id=window_id, generation=generation, index=index,
                    capture=backend[1], visibility=backend[2], active=fresh["active"],
                    viewport_focus=fresh["viewport_focus"], samples=shots)

    return wait_for_probe(read, "a visible, identifiable photo frame", timeout=12, interval=0.06)


def filmstrip_tile(session, owner, generation, target):
    before = session.query_ui_json()
    session.reveal_dock(after_render=None if before["dock_visible"] else before["renders"])
    hovered = None

    def read():
        nonlocal hovered
        layout = session.query_ui_json()
        state = active_player(session, owner)
        if not state or state["photo_generation"] != generation:
            raise RuntimeError("click source changed")
        strip, window, dock = state["filmstrip"], layout["window"], layout["bounds"]["dock"]
        if not (layout["dock_visible"] and dock and strip
                and state["photo_viewport_scene"] == [generation, True]
                and 0 <= strip["x"] < strip["x"] + strip["w"] <= window["w"]
                and 0 <= strip["y"] < strip["y"] + strip["h"] <= min(window["h"], dock["y"])):
            return None
        # A media fit can move the strip between hover and paint. Reacquire
        # the tile before pressing, without ever replaying the click.
        width = strip["w"] / 3
        tile = dict(strip, x=strip["x"] + target * width, w=width)
        if not hovered or hovered[0] != tile:
            session.move_mouse(tile["x"] + width / 2, tile["y"] + tile["h"] / 2)
            hovered = tile, layout["renders"]
        elif layout["renders"] > hovered[1]:
            return tile

    return wait_for_probe(read, "painted filmstrip under pointer")


def dispatch(session, windows, paths, action, target):
    if action in SETUP:
        owner = UI["new_player"](session) if action == "open-album" else interaction(session)["window_id"]
        windows[target == 3] = owner
        session.resize(840, 580)
    else:
        owner = windows[target == 3]
        if action in ("guard", "resume"):
            UI["focus_window"](session, owner)
    state = wait_for_probe(lambda: active_player(session, owner), "active isolated player")
    if action in SETUP:
        reply(session, f"open {paths[target]}")
    elif action in ("left", "right"):
        UI["key"](session, action)
    elif action.startswith("click-"):
        UI["click"](session, filmstrip_tile(session, owner, state["photo_generation"], target))
    return owner, -1 if action in ("guard", "resume") else state["photo_generation"]


def check_step(action, target, frame, generations, *, delivered):
    """Check the visible card and the state to preserve before sending another input."""
    shots = frame["samples"]
    if not isinstance(shots, list) or len(shots) not in (1, 2):
        raise ValueError("missing capture")
    actual = identify(shots[-1])
    if actual is None or any(identify(shot) != actual for shot in shots[:-1]):
        raise ValueError("unidentified or unstable frame")
    if actual != delivered and len(shots) != 2:
        raise ValueError("unconfirmed compositor handoff")
    owner, generation = frame["window_id"], frame["generation"]
    previous = generations.get(owner, -1)
    restoring = action in ("guard", "resume")
    if generation < previous or (not restoring and generation == previous):
        raise ValueError("stale generation")
    generations[owner] = generation
    if actual != target:
        return dict(check="displayed-content", expected=target, actual=actual)
    if restoring and generation != previous:
        return dict(check="media-reloaded", expected=previous, actual=generation)
    index = 0 if target == 3 else target
    if frame["index"] != index:
        return dict(check="committed-index", expected=index, actual=frame["index"])


def play(binary, paths, steps):
    """Every invocation, including minimization probes, starts from a fresh profile."""
    trial = dict(steps=steps, frames=[], exit_code=None)
    profile = tempfile.TemporaryDirectory(prefix="iris-walk-")
    stage = "startup"
    try:
        with profile as folder:
            (Path(folder) / "settings.conf").write_text(
                "auto_update=off\nprivacy_mode=true\nmuted=true\naudio_device=null\nphoto_filmstrip=true\n",
                encoding="utf-8")
            with UI["IrisHarnessSession"](binary, profile=profile) as session:
                UI["focus_test_window"](session)
                windows, generations = {}, {}
                for action, target in zip(steps, targets(steps), strict=True):
                    stage = "dispatch"
                    owner, after = dispatch(session, windows, paths, action, target)
                    stage = "observe"
                    frame = visible(session, owner, after, target)
                    trial["frames"].append(frame)
                    if check_step(action, target, frame, generations, delivered=target):
                        break
                stage = "shutdown"
                session.send("quit")
                trial["exit_code"] = session.proc.wait(timeout=12)
                if trial["exit_code"] != 0:
                    trial.update(reason="process-failed", stage=stage)
    except (OSError, subprocess.SubprocessError, RuntimeError, AssertionError, ValueError,
            KeyError, TypeError, IndexError, StopIteration) as exc:
        trial.update(reason=evidence.failure_reason(exc), stage=stage)
    return trial


def judge(intent, trial, platform):
    """Require a complete observation before an assertion can be a counterexample."""
    if "reason" in trial:
        if (trial["reason"] not in ("missing-input", "process-failed", "run-failed", "timeout")
                or trial["stage"] not in ("startup", "dispatch", "observe", "shutdown")):
            raise ValueError("unexpected interruption")
        return None
    observed = trial["frames"]
    if (set(trial) != {"steps", "frames", "exit_code"} or type(trial["exit_code"]) is not int or trial["exit_code"] != 0
            or not observed or len(observed) > len(intent)):
        raise ValueError("incomplete run")
    expected = targets(intent)
    delivered = targets(trial["steps"])
    windows, generations = {}, {}
    for i, frame in enumerate(observed):
        target, action = expected[i], intent[i]
        owner, generation = frame["window_id"], frame["generation"]
        peer = target == 3
        if (set(frame) != {"window_id", "generation", "index", "capture", "visibility",
                           "active", "viewport_focus", "samples"}
                or type(owner) is not int or type(generation) is not int or generation <= 0
                or type(frame["index"]) is not int or frame["index"] not in range(3)
                or frame["capture"] not in CAPTURES[platform]
                or frame["visibility"] not in ("visible", "shown")
                or frame["active"] is not True or frame["viewport_focus"] is not True
                or windows.setdefault(peer, owner) != owner or len(set(windows.values())) != len(windows)):
            raise ValueError("invalid window observation")
        if fault := check_step(action, target, frame, generations, delivered=delivered[i]):
            if i != len(observed) - 1:
                raise ValueError("continued after violation")
            return dict(fault, action=action, before=expected[i-1] if i else None)
    if len(observed) != len(intent):
        raise ValueError("missing observation")
    return None


def reductions(prefix):
    """Replay the failure first. Then check shortest valid subsequences first."""
    yield prefix
    seen = set()
    final_pair = targets(prefix)[-2:]
    for n in range(len(prefix) - 3):
        for middle in itertools.combinations(prefix[2:-1], n):
            if middle in seen:
                continue
            seen.add(middle)
            candidate = SETUP + list(middle) + prefix[-1:]
            try:
                if targets(candidate)[-2:] != final_pair:
                    continue
            except ValueError:
                continue
            yield candidate


def replay_outcome(trial, platform, fault):
    """An earlier occurrence of the same turn does not confirm the final step."""
    observed = judge(trial["steps"], trial, platform)
    if "reason" in trial:
        return "incomplete"
    if observed is None:
        return "passed"
    if observed != fault or len(trial["frames"]) != len(trial["steps"]):
        return "different"
    return "reproduced"


def exercise(seed, platform, replay):
    steps = schedule(seed)
    trials = []

    def run(actions):
        trial = replay(actions)
        if trial["steps"] != actions:
            raise ValueError("unexpected actions")
        trials.append(trial)
        return trial

    data = dict(seed=seed, platform=platform, input_modes=INPUTS, trials=trials)
    primary = run(steps)
    fault = judge(steps, primary, platform)
    if "reason" in primary:
        return dict(data, status="skipped", reason=primary["reason"])
    if fault:
        prefix = steps[:len(primary["frames"])]
        shortest = None
        for candidate in itertools.islice(reductions(prefix), MAX_REPLAYS):
            result = run(candidate)
            if replay_outcome(result, platform, fault) != "reproduced":
                if candidate == prefix:
                    break
                continue
            shortest = candidate
            if candidate != prefix:
                break
        return dict(data, status="failed", reason=fault["check"], failure=fault, shortest=shortest)

    # Replay the same setup and deliberately dispatch the opposite target.
    # A failed launch or an unrelated wrong image must never count as detection.
    alternate = swapped(steps)
    control = run(alternate)
    if judge(alternate, control, platform) or "reason" in control:
        return dict(data, status="skipped", reason=control.get("reason", "control-inconclusive"))
    detected = judge(steps[:3], control, platform)
    if not detected or detected["check"] != "displayed-content" or detected["actual"] != targets(alternate)[-1]:
        raise ValueError("control missed the swapped target")
    return dict(data, status="passed", control=detected)


def verify_observations(raw, platform):
    """Recompute the seeded plan, frame verdicts, negative control and bounded reduction offline."""
    try:
        if (type(raw["seed"]) is not int or platform != raw["platform"] or raw["input_modes"] != INPUTS
                or not isinstance(raw["trials"], list)):
            raise ValueError("invalid walk identity")
        if not raw["trials"]:
            if raw["status"] != "skipped" or raw["reason"] not in (
                    "unsupported-platform", "desktop-permission-required", "missing-input"):
                raise ValueError("empty walk")
            return
        if (platform not in CAPTURES or set(raw["fixtures"]) != set(NAMES)
                or not all(evidence.DIGEST.fullmatch(d) for d in raw["fixtures"].values())
                or len(set(raw["fixtures"].values())) != len(NAMES)
                or not evidence.DIGEST.fullmatch(raw["executable_sha256"])):
            raise ValueError("invalid walk input")
        trials = iter(raw["trials"])
        checked = exercise(raw["seed"], platform, lambda _: next(trials))
        checked.update(fixtures=raw["fixtures"], executable_sha256=raw["executable_sha256"])
        if json.dumps(checked, sort_keys=True, allow_nan=False) != json.dumps(raw, sort_keys=True, allow_nan=False):
            raise ValueError("walk verdict disagrees with observations")
    except (IndexError, KeyError, StopIteration, TypeError, AttributeError) as exc:
        raise ValueError("malformed walk") from exc


def collect(binary, output, seed, *, allow_desktop_capture=False, release=False):
    platform, _ = evidence.host()
    binary = binary.resolve()
    if binary in (output.resolve(), evidence.evidence_path(output).resolve()):
        raise ValueError("output aliases the executable")
    with (tempfile.TemporaryDirectory(prefix="iris-walk-inputs-") as folder,
          evidence.record_run(ROOT, {KIND: output}, "release" if release else "debug") as run):
        paths = fixtures(Path(folder).resolve())
        digests = {p.name: run.watch(p) for p in paths}
        exe = run.watch(binary) if binary.is_file() else None
        reason = None
        if not exe:
            reason = "missing-input"
        elif platform not in CAPTURES:
            reason = "unsupported-platform"
        elif platform == "windows" and not allow_desktop_capture:
            reason = "desktop-permission-required"
        if reason:
            raw = dict(seed=seed, platform=platform, input_modes=INPUTS, trials=[], status="skipped", reason=reason)
        else:
            raw = exercise(seed, platform, lambda steps: play(binary, paths, steps))
        raw.update(executable_sha256=exe, fixtures=digests)
        verify_observations(raw, platform)
        run.behavior_walk(raw)
    return raw


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--allow-desktop-capture", action="store_true")
    parser.add_argument("--release", action="store_true")
    args = parser.parse_args()
    try:
        raw = collect(args.binary.resolve(), args.output, args.seed,
                      allow_desktop_capture=args.allow_desktop_capture, release=args.release)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print("behavior-walk skipped", evidence.failure_reason(exc))
        return 2
    print("behavior-walk", raw["status"], raw.get("reason", ""), "seed", args.seed)
    return EXIT[raw["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
