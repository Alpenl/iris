"""M1-2c Linux X11/Wayland baseline & pressure probe using synthetic media only.

Runs Iris on an isolated private Linux display (Xvfb for X11, Weston for
Wayland) with a PID-bound AT-SPI tree, reads real media-statistics telemetry
and /proc/<pid> resource counters, exercises seek + large-photo zoom/paging +
return-to-video recovery, and emits a tamper-evident JSON receipt.
"""

import argparse
from contextlib import closing
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import runpy
import struct
import subprocess
import sys
import tempfile
import time
import zlib

ROOT = Path(__file__).resolve().parents[3]
PROBES = ROOT / "tests/probes"
sys.path.insert(0, str(ROOT / "scripts"))
try:
    import performance as perf
    import probe_linux_atspi as ax
    import probe_linux_session as linux
    import probe_native_window as native
    import probe_photo_window as photo
    from run_evidence import DIGEST, source_state
finally:
    del sys.path[0]

platform = runpy.run_path(str(PROBES / "platform/run.py"))
gallery = runpy.run_path(str(PROBES / "linux_gallery/run.py"))
SESSIONS = ("linux-x11", "linux-wayland")
SCHEMA = "iris.linux-media-pressure/1"
ROUNDS = range(1, 9)

_STAT_RECEIVED = re.compile(r"^(?:窗口接收 ([0-9]+) 帧|Window received ([0-9]+) frames)$")
_STAT_DROPPED = re.compile(
    r"^(?:丢帧 VO ([0-9]+|-) / 解码 ([0-9]+|-)|Dropped VO ([0-9]+|-) / decoder ([0-9]+|-))$"
)
_STAT_AUDIO = re.compile(r"^(?:音频输出 (活跃|未激活|无音轨)|Audio output (active|inactive|none))$")
_STAT_QUEUE = re.compile(
    r"^(?:预览队列 活跃 ([0-9]+) / 待处理 ([0-9]+)|Preview queue active ([0-9]+) / pending ([0-9]+))$"
)
_STAT_TEXTURES = re.compile(
    r"^(?:活动纹理 ([0-9]+)（画面 ([0-9]+) / 缩略图 ([0-9]+)）|"
    r"Active textures ([0-9]+) \(stage ([0-9]+) / tiles ([0-9]+)\))$"
)
_AUDIO_MAP = {
    "活跃": "active",
    "未激活": "inactive",
    "无音轨": "none",
    "active": "active",
    "inactive": "inactive",
    "none": "none",
}


class InvalidMeasurement(ValueError):
    """Fixed error messages only; never leak paths, titles or subprocess output."""


def require(condition, reason):
    if not condition:
        raise InvalidMeasurement(reason)


def parse_stats_text(text):
    """Parse real media-statistics ARIA value in either Chinese or English."""
    require(isinstance(text, str) and 0 < len(text) <= 4096, "invalid statistics text")
    received = None
    dropped = None
    audio = None
    queue = None
    textures = None
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if m := _STAT_RECEIVED.fullmatch(line):
            received = int(m.group(1) or m.group(2))
        elif m := _STAT_DROPPED.fullmatch(line):
            vo = m.group(1) or m.group(3)
            dec = m.group(2) or m.group(4)
            dropped = {
                "vo": None if vo == "-" else int(vo),
                "decoder": None if dec == "-" else int(dec),
            }
        elif m := _STAT_AUDIO.fullmatch(line):
            audio = _AUDIO_MAP[m.group(1) or m.group(2)]
        elif m := _STAT_QUEUE.fullmatch(line):
            queue = {
                "active": int(m.group(1) or m.group(3)),
                "pending": int(m.group(2) or m.group(4)),
            }
        elif m := _STAT_TEXTURES.fullmatch(line):
            total = int(m.group(1) or m.group(4))
            stage = int(m.group(2) or m.group(5))
            tiles = int(m.group(3) or m.group(6))
            require(total == stage + tiles, "inconsistent texture counts")
            textures = {"total": total, "stage": stage, "tiles": tiles}
    require(
        received is not None and queue is not None and textures is not None,
        "incomplete media statistics",
    )
    result = {
        "received_frames": received,
        "worker_backlog": queue,
        "textures": textures,
    }
    if dropped is not None:
        result["dropped_frames"] = dropped
    if audio is not None:
        result["audio_output"] = audio
    return result


def parse_proc_status(status_text, fd_count):
    """Parse Linux /proc/<pid>/status RSS and Threads alongside open FD count."""
    require(type(fd_count) is int and fd_count > 0, "invalid fd count")
    rss_kb = None
    threads = None
    for line in status_text.splitlines():
        if line.startswith("VmRSS:"):
            parts = line.split()
            require(len(parts) >= 2 and parts[1].isdigit(), "invalid VmRSS")
            rss_kb = int(parts[1])
        elif line.startswith("Threads:"):
            parts = line.split()
            require(len(parts) >= 2 and parts[1].isdigit(), "invalid Threads")
            threads = int(parts[1])
    require(rss_kb is not None and rss_kb > 0 and threads is not None and threads > 0,
            "missing /proc resource counters")
    return {"rss_bytes": rss_kb * 1024, "threads": threads, "fds": fd_count}


def sample_process(pid):
    status = Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace")
    fds = len(list(Path(f"/proc/{pid}/fd").iterdir()))
    return parse_proc_status(status, fds)


def make_inputs(root):
    folder = root / "media"
    folder.mkdir()
    clip = folder / "probe.y4m"
    native.write_clip(clip)
    images = []
    for pair in ("RG", "GB", "BR"):
        outer, inner = (bytes(photo.RGB[key]) for key in pair)
        row = b"\0" + outer * (1024 - 72) + inner * 144 + outer * (1024 - 72)
        encoder = zlib.compressobj(1)
        content = b"".join(encoder.compress(row) for _ in range(768)) + encoder.flush()
        path = folder / (pair + ".png")
        with path.open("xb") as stream:
            stream.write(b"\x89PNG\r\n\x1a\n")
            stream.write(photo._chunk(b"IHDR", struct.pack(">2I5B", 2048, 768, 8, 2, 0, 0, 0)))
            stream.write(photo._chunk(b"IDAT", content))
            stream.write(photo._chunk(b"IEND", b""))
        images.append(path)
    return clip, images


def _check_resources(item):
    require(isinstance(item, dict) and set(item) == {"rss_bytes", "threads", "fds"},
            "invalid resource sample")
    require(all(type(item[k]) is int and item[k] > 0 for k in ("rss_bytes", "threads", "fds")),
            "non-positive resource counter")


def _check_telemetry(item):
    require(isinstance(item, dict), "missing telemetry")
    require(type(item.get("received_frames")) is int and item["received_frames"] >= 0,
            "invalid received_frames")
    dropped = item.get("dropped_frames")
    require(isinstance(dropped, dict) and set(dropped) == {"vo", "decoder"},
            "missing dropped_frames telemetry")
    for k in ("vo", "decoder"):
        v = dropped[k]
        require(v is None or (type(v) is int and v >= 0), "invalid drop counter")
    require(item.get("audio_output") in ("active", "inactive", "none"),
            "invalid audio_output state")
    backlog = item.get("worker_backlog")
    require(isinstance(backlog, dict) and set(backlog) == {"active", "pending"}
            and all(type(backlog[k]) is int and backlog[k] >= 0 for k in ("active", "pending")),
            "invalid worker_backlog")
    textures = item.get("textures")
    require(isinstance(textures, dict) and set(textures) == {"total", "stage", "tiles"}
            and all(type(textures[k]) is int and textures[k] >= 0 for k in ("total", "stage", "tiles"))
            and textures["total"] == textures["stage"] + textures["tiles"],
            "invalid texture telemetry")


def record(inventory, binary_sha256, input_sha256, baseline, rounds, final_telemetry,
           final_resources, profile_released, created_at=None):
    inventory = platform["verify"](inventory)
    session = inventory["target"]
    require(session in SESSIONS, "invalid Linux session")
    require(DIGEST.fullmatch(binary_sha256), "invalid binary digest")
    require(isinstance(input_sha256, list) and len(input_sha256) == 4
            and len(set(input_sha256)) == 4 and all(DIGEST.fullmatch(h) for h in input_sha256),
            "invalid input digests")
    require(type(profile_released) is bool and profile_released, "profile must be released")
    require(isinstance(baseline, dict) and set(baseline) == {"resources", "telemetry", "clock_s"},
            "invalid baseline record")
    _check_resources(baseline["resources"])
    _check_telemetry(baseline["telemetry"])
    require(isinstance(baseline["clock_s"], (int, float)) and baseline["clock_s"] >= 0,
            "invalid baseline clock")
    require(isinstance(rounds, list) and len(rounds) in ROUNDS, "invalid round count")
    for idx, item in enumerate(rounds, 1):
        require(isinstance(item, dict) and set(item) == {
            "round", "seek_ms", "photo_switch_ms", "zoom_ack_ms", "recovery_clock_s", "resources"
        }, "invalid round record")
        require(item["round"] == idx, "out-of-order round")
        for key in ("seek_ms", "photo_switch_ms", "zoom_ack_ms"):
            require(type(item[key]) is int and 0 <= item[key] <= 15_000, f"invalid {key}")
        require(isinstance(item["recovery_clock_s"], (int, float)) and item["recovery_clock_s"] >= 0,
                "invalid recovery clock")
        _check_resources(item["resources"])
    _check_telemetry(final_telemetry)
    _check_resources(final_resources)
    unmeasured = ["scheduler_priority"]
    if final_telemetry["audio_output"] == "none":
        unmeasured.append("audio")
    sample = {
        "schema": SCHEMA,
        "tasks": ["M0-2b", "M1-2c"],
        "created_at": created_at or datetime.now(timezone.utc).isoformat(),
        "collector_sha256": perf.digest(Path(__file__)),
        "session": session,
        "inventory": inventory,
        "binary_sha256": binary_sha256,
        "input_sha256": input_sha256,
        "baseline": baseline,
        "rounds": rounds,
        "final": {
            "telemetry": final_telemetry,
            "resources": final_resources,
            "rss_delta_bytes": final_resources["rss_bytes"] - baseline["resources"]["rss_bytes"],
        },
        "profile_released": True,
        "unmeasured": unmeasured,
    }
    sample["receipt_sha256"] = perf.receipt_digest(sample)
    return sample


def verify(data):
    expected = record(
        data["inventory"],
        data["binary_sha256"],
        data["input_sha256"],
        data["baseline"],
        data["rounds"],
        data["final"]["telemetry"],
        data["final"]["resources"],
        data["profile_released"],
        created_at=data["created_at"],
    )
    require(json.dumps(data, sort_keys=True) == json.dumps(expected, sort_keys=True),
            "tampered or invalid Linux media pressure receipt")
    return expected


class PressureProbe(gallery["Gallery"]):
    def toggle_stats(self, expect_visible):
        palette_btn = self.control("open-palette", "命令面板")
        self.click(palette_btn)
        toggle_row = self.wait(
            "stats palette entry",
            lambda: self._find_by_id("palette-toggle_stats_hud"),
        )
        self.click(toggle_row)
        if expect_visible:
            node = self.wait("media-statistics", lambda: self._find_by_id("media-statistics"))
            text = self.property(node, "Accessible", "Description")
            if not text:
                text = self.property(node, "Value", "Text") or self.property(node, "Accessible", "Name")
            return parse_stats_text(text)
        self.wait("media-statistics hidden", lambda: self._find_by_id("media-statistics") is None)
        return None

    def _find_by_id(self, automation_id):
        tree = self.tree()
        for node in tree.nodes.values():
            try:
                if self.property(node, "Accessible", "AccessibleId") == automation_id:
                    return node
            except Exception:
                continue
        return None

    def read_stats(self):
        stats = self.toggle_stats(True)
        self.toggle_stats(False)
        return stats

    def exercise(self, rounds):
        self.slider("position", 1.5, write=True)
        slider = self.slider("position", 1.5)
        baseline_clock = float(self.property(slider, "Value", "CurrentValue"))
        baseline_telemetry = self.read_stats()
        baseline_resources = sample_process(self.player.pid)
        baseline = {
            "clock_s": baseline_clock,
            "telemetry": baseline_telemetry,
            "resources": baseline_resources,
        }
        results = []
        for idx in range(1, rounds + 1):
            t0 = time.monotonic_ns()
            target = 1.5 if idx % 2 else 7.5
            self.slider("position", target, write=True)
            self.slider("position", target)
            seek_ms = (time.monotonic_ns() - t0) // 1_000_000

            t1 = time.monotonic_ns()
            self.key("Page_Down")
            image = self.special("photo-image", "图片，2048 × 768 像素", gallery["IMAGE"])
            photo_switch_ms = (time.monotonic_ns() - t1) // 1_000_000

            t2 = time.monotonic_ns()
            actual = self.special(*gallery["ACTUAL"], gallery["TOGGLE"], pressed=False)
            self.click(actual)
            self.control("photo-scale", "缩放比例 100%", ax.STATUS)
            zoom_in = self.control(*gallery["ZOOM"])
            self.click(zoom_in)
            self.control("photo-scale", "缩放比例 119%", ax.STATUS)
            zoom_ack_ms = (time.monotonic_ns() - t2) // 1_000_000

            self.key("Page_Up")
            self.retired(image)
            back = self.slider("position", target)
            recovery_clock = float(self.property(back, "Value", "CurrentValue"))
            results.append({
                "round": idx,
                "seek_ms": seek_ms,
                "photo_switch_ms": photo_switch_ms,
                "zoom_ack_ms": zoom_ack_ms,
                "recovery_clock_s": recovery_clock,
                "resources": sample_process(self.player.pid),
            })
        final_telemetry = self.read_stats()
        final_resources = sample_process(self.player.pid)
        self.shutdown()
        return baseline, results, final_telemetry, final_resources


def inventory_at(root, session, env):
    result = subprocess.run(
        [sys.executable, "-B", PROBES / "platform/run.py", "--target", session],
        cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=60,
    )
    require(result.returncode in (0, 1), "inventory unavailable")
    data = platform["verify"](json.loads(result.stdout, object_pairs_hook=platform["unique"]))
    require(data["target"] == session, "unrelated platform inventory")
    return data


def capture(binary, session, rounds=3):
    require(sys.platform == "linux" and session in SESSIONS, "Linux session required")
    require(rounds in ROUNDS, "invalid Linux pressure round count")
    binary = binary.resolve(strict=True)
    before = perf.digest(binary)
    with tempfile.TemporaryDirectory(prefix="iris-linux-pressure-", dir="/tmp") as folder:
        root = Path(folder).resolve()
        clip, images = make_inputs(root)
        paths = [clip, *images]
        input_digests = [perf.digest(p) for p in paths]
        profile_parent = root / "profile"
        profile_parent.mkdir()
        selector = ("--profile-dir", str(profile_parent))
        with linux.desktop(root, session) as (display, env):
            override = os.environ.get("MPV_LIB_DIR")
            env = native.linux_player_environment(binary, env, override)
            inventory = inventory_at(root, session, dict(env, MPV_LIB_DIR=override) if override else env)
            init = subprocess.run(
                [binary, *selector, "--init-profile"], cwd=root, env=env,
                stdin=subprocess.DEVNULL, capture_output=True, timeout=20,
            )
            require(init.returncode == 0 and init.stdout == b"iris-next: profile initialized\n",
                    "profile initialization failed")
            address = ax.accessibility_address(env["DBUS_SESSION_BUS_ADDRESS"])
            with closing(linux.Bus(address)) as bus, linux.child(
                [binary, *selector, "--", *paths], root, env
            ) as player:
                ui = PressureProbe(player, display, bus)
                baseline, results, final_telemetry, final_resources = ui.exercise(rounds)
            verify_prof = subprocess.run(
                [binary, *selector, "--verify-profile"], cwd=root, env=env,
                stdin=subprocess.DEVNULL, capture_output=True, timeout=20,
            )
            profile_released = (
                verify_prof.returncode == 0
                and verify_prof.stdout == b"iris-next: profile verified\n"
                and not any(root.glob("iris-next-dev-*"))
            )
            require(profile_released, "profile lease was not released")
        require(
            input_digests == [perf.digest(p) for p in paths]
            and before == perf.digest(binary)
            and source_state(ROOT) == (inventory["commit"], inventory["dirty"]),
            "source, binary or fixture changed",
        )
        return record(
            inventory, before, input_digests, baseline, results,
            final_telemetry, final_resources, profile_released,
        )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--session", choices=SESSIONS, required=True)
    parser.add_argument("--rounds", type=int, default=3, choices=list(ROUNDS))
    parser.add_argument("--output", type=Path, help="optional new JSON file outside checkout")
    args = parser.parse_args(argv)
    try:
        if args.output is not None:
            require(
                not args.output.resolve().is_relative_to(ROOT)
                and not args.output.exists()
                and not args.output.is_symlink(),
                "expected a new external output path",
            )
        sample = capture(args.bin, args.session, args.rounds)
        rendered = json.dumps(verify(sample), sort_keys=True, indent=2, allow_nan=False) + "\n"
        if args.output is not None:
            with args.output.open("x", encoding="utf-8") as stream:
                stream.write(rendered)
        print(rendered, end="")
        return 0
    except InvalidMeasurement as error:
        print(f"Linux media pressure rejected ({error}).", file=sys.stderr)
        return 1
    except (OSError, RuntimeError, KeyError, TypeError, ValueError, subprocess.SubprocessError):
        print("Linux media pressure unavailable or invalid.", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
