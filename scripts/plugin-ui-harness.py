#!/usr/bin/env python3
"""Real-window UI & Plugin geometry/visual regression harness for Iris.

Drives a built devtools Iris binary over the same-user IRIS_CONTROL stream
(Unix domain socket on macOS/Unix, named pipe on Windows) inside an isolated
temporary IRIS_SETTINGS / IRIS_LOG_DIR / IRIS_PLUGINS_V2 directory so user
state and existing Iris windows are never touched.

Usage:
  python3 scripts/plugin-ui-harness.py --bin target/release/iris
  python3 scripts/plugin-ui-harness.py --bin target/release/iris --output-report report.json
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import functools
import json
import os
from pathlib import Path
import queue
import re
import runpy
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any
import zipfile

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_REPO = SCRIPT_DIR.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from plugin_ui_codecs import (  # noqa: E402
    _PNG_SIGNATURE,
    ImageBuffer,
    _paeth_predictor,
    _png_chunk,
    decode_bmp,
    decode_png,
    encode_rgb_png,
    image_mean_abs_diff,
    load_image_rgb,
    verify_visual_recovery,
    write_synthetic_test_png,
)
from plugin_ui_validators import (  # noqa: E402
    CONTROL_PREFIX,
    DOCK_STYLES,
    MAX_TRANSLUCENT_ALPHA,
    MIN_DANGER_CONTRAST,
    MIN_DIM_TEXT_CONTRAST,
    MIN_TEXT_CONTRAST,
    MIN_TRANSLUCENT_ALPHA,
    REQUIRED_COLOR_KEYS,
    REQUIRED_PLUGIN_KEYS,
    REQUIRED_SHELL_KEYS,
    REQUIRED_UI_JSON_KEYS,
    TITLEBAR_MODES,
    UI_JSON_COLOR_KEYS,
    UI_JSON_PREFIX,
    UI_LAYOUT_SCALES,
    WINDOW_FRAMES,
    WINDOW_LAYOUTS,
    _HEX_COLOR_RE,
    _LOG_TIMESTAMP_PREFIX_RE,
    _f32,
    _is_non_negative_int,
    _is_real_number,
    _linearize_srgb,
    _toolbar_cap,
    _validate_toolbar,
    bounds_overlap,
    bounds_within_rect,
    bounds_within_window,
    check_expected_colors,
    check_luminance_monotonicity,
    composite_rgba,
    contrast_ratio,
    hex_to_rgba,
    is_red_hue,
    normalize_hex_color,
    normalize_rect,
    normalize_window_size,
    parse_ui_json_reply,
    relative_luminance,
    validate_hidden_panel_render_delta,
    validate_reset_appearance_recovery,
    validate_ui_snapshot,
    visible_toolbar_limit,
)

WINDOW_SIZES: tuple[tuple[int, int], ...] = (
    (1440, 900),
    (960, 640),
    (560, 320),
)

BUILTIN_THEMES: tuple[str, ...] = (
    "graphite",
    "oled",
    "studio",
    "glacier",
    "daylight",
    "paper",
)


@dataclass(frozen=True)
class ExampleThemeSpec:
    dir_name: str
    plugin_id: str
    expect_translucent_dock: bool = False
    expect_hide_dividers: bool | None = None
    expect_dock_margin: float | None = None
    expect_borderless_line: bool = False


EXAMPLE_THEMES: tuple[ExampleThemeSpec, ...] = (
    ExampleThemeSpec("cinema-ui", "example.cinema-ui", True),
    ExampleThemeSpec("daylight-studio", "example.daylight-studio", False),
    ExampleThemeSpec("nordic-glass", "example.nordic-glass", True),
    ExampleThemeSpec("pot-studio", "example.pot-studio", False),
    ExampleThemeSpec(
        "slate-minimal",
        "example.slate-minimal",
        expect_translucent_dock=True,
        expect_hide_dividers=True,
        expect_dock_margin=0.0,
        expect_borderless_line=True,
    ),
)

WATCH_STATS_DIR_NAME = "watch-stats"
WATCH_STATS_PLUGIN_ID = "example.watch-stats"


@functools.lru_cache(maxsize=1)
def _load_control_client_class():
    return runpy.run_path(str(SCRIPT_DIR / "control-client.py"))["ControlClient"]


# ---------------------------------------------------------------------------
# Path & plugin discovery helpers
# ---------------------------------------------------------------------------


_frames = runpy.run_path(str(SCRIPT_DIR / "photo_frames.py"))
normalized_media_path = _frames["normalized_media_path"]


def read_plugin_manifest(artifact: Path) -> dict[str, Any]:
    """Read ``plugin.json`` from a local plugin directory or ``.irisplugin`` zip archive."""
    path = Path(artifact)
    if path.is_dir():
        manifest_path = path / "plugin.json"
        if not manifest_path.is_file():
            raise ValueError(f"plugin manifest not found: {manifest_path}")
        raw = manifest_path.read_text(encoding="utf-8")
    elif path.is_file():
        with zipfile.ZipFile(path) as zf:
            try:
                raw = zf.read("plugin.json").decode("utf-8")
            except KeyError as exc:
                raise ValueError(f"plugin archive missing plugin.json: {path}") from exc
    else:
        raise ValueError(f"plugin artifact does not exist: {path}")
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ValueError(f"invalid plugin.json in {path}: {exc}") from exc
    if not isinstance(data, dict):
        raise ValueError(f"plugin.json in {path} must be a JSON object")
    return data


def expected_manifest_theme_colors(artifact: Path) -> dict[str, str]:
    """Extract canonical expected ``ui_json.colors`` values declared by a theme plugin manifest."""
    manifest = read_plugin_manifest(artifact)
    theme = manifest.get("theme")
    if not isinstance(theme, dict):
        raise ValueError(f"theme plugin manifest missing 'theme' object: {artifact}")
    expected: dict[str, str] = {}
    for key in UI_JSON_COLOR_KEYS:
        raw = theme.get(key)
        if raw is not None:
            expected[key] = normalize_hex_color(raw, force_opaque=(key == "window_bg"))
    if "window_bg" not in expected:
        raise ValueError(f"theme plugin manifest missing 'theme.window_bg': {artifact}")
    return expected


def _check_installed_record_file(record_path: Path, expected_plugin_id: str) -> tuple[bool, str]:
    if not record_path.is_file():
        return False, f"installed record missing at {record_path}"
    try:
        data = json.loads(record_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return False, f"installed record unreadable at {record_path}: {exc}"
    if not isinstance(data, dict) or data.get("plugin_id") != expected_plugin_id:
        actual = repr(data.get("plugin_id")) if isinstance(data, dict) else type(data).__name__
        return (
            False,
            f"installed record at {record_path} has unexpected plugin_id={actual}",
        )
    return True, ""


def discover_plugin_artifact(
    repo_root: Path,
    dir_name: str,
    plugin_id: str,
    plugins_dir: Path | None = None,
) -> Path | None:
    """Find a loadable ``.irisplugin`` archive or dev directory for an example plugin."""
    archive_name = f"{plugin_id}.irisplugin"
    candidates: list[Path] = []
    if plugins_dir is not None:
        candidates.append(plugins_dir / archive_name)
    candidates.append(repo_root / "target" / "plugin-v2" / "examples" / archive_name)
    for archive in candidates:
        if archive.is_file():
            return archive.resolve()

    dev_dir = repo_root / "examples" / "plugins" / dir_name
    manifest_path = dev_dir / "plugin.json"
    if not manifest_path.is_file():
        return None
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    entry = manifest.get("entry")
    if entry is None:
        return dev_dir.resolve()
    if isinstance(entry, str) and (dev_dir / entry).is_file():
        return dev_dir.resolve()
    return None


def expected_shell_contract(theme_id: str, window_frame: str, dock_style: str) -> dict[str, Any]:
    """Both non-fullscreen frames allow a viewport drag in ShellPresentation."""
    _ = dock_style
    frameless = window_frame == "frameless"
    contract: dict[str, Any] = {
        "frameless": frameless,
        "titlebar_mode": "overlay_hover" if frameless else "docked",
        "titlebar_visible": not frameless,
        "hide_dividers": frameless,
        "viewport_drag_window": True,
        "dock_margin": None,
    }
    for spec in EXAMPLE_THEMES:
        if spec.plugin_id == theme_id:
            if spec.expect_hide_dividers is not None:
                contract["hide_dividers"] = spec.expect_hide_dividers
            if spec.expect_dock_margin is not None:
                contract["dock_margin"] = spec.expect_dock_margin
            break
    return contract


# ---------------------------------------------------------------------------
# Isolated live Iris process controller (mirrors scripts/photo-harness.py)
# ---------------------------------------------------------------------------


class IrisHarnessSession:
    """Manages an isolated devtools Iris instance via ``IRIS_CONTROL``."""

    def __init__(
        self,
        binary: Path,
        *,
        timeout: float = 20.0,
        log_path: Path | None = None,
        profile: tempfile.TemporaryDirectory[str] | None = None,
        safe_mode: bool = False,
        updater_port: int | None = None,
    ) -> None:
        # Path.name drops all parent directories. Reject that mistake before
        # launching Iris with a profile relative to the caller's checkout.
        if profile is not None:
            if not isinstance(profile, tempfile.TemporaryDirectory):
                raise TypeError("profile must be a tempfile.TemporaryDirectory")
            if not Path(profile.name).is_dir():
                raise ValueError("profile directory no longer exists")
        self.binary = binary
        self.timeout = timeout
        self.private = tempfile.TemporaryDirectory(
            prefix="iris-plugin-ui-",
            dir="/tmp" if sys.platform == "darwin" else None,
        )
        # A benchmark can relaunch with one disposable profile. Each process
        # still owns a fresh control endpoint, reader and stderr log.
        session_dir = Path(self.private.name)
        self.private_dir = Path(profile.name).absolute() if profile is not None else session_dir
        self.plugins_v2_dir = self.private_dir / "plugins-v2"
        self.endpoint = (
            r"\\.\pipe\iris-" + session_dir.name
            if os.name == "nt"
            else str(session_dir / "control.sock")
        )
        self.log_path = log_path or (session_dir / "iris-stderr.log")
        self.control: Any = None
        self.proc: subprocess.Popen[str] | None = None
        self.reader: threading.Thread | None = None
        self.lines: queue.Queue[tuple[float, str | None]] = queue.Queue()
        self.stderr_tail: list[str] = []
        self._log_fh: Any = None
        try:
            self.log_path.parent.mkdir(parents=True, exist_ok=True)
            self._log_fh = open(self.log_path, "a", encoding="utf-8", newline="\n")
            base = os.environ if profile is None else {
                k: v for k, v in os.environ.items() if not k.startswith("IRIS_")
            }
            env = dict(
                base,
                IRIS_CONTROL=self.endpoint,
                IRIS_SETTINGS=str(self.private_dir / "settings.conf"),
                IRIS_LOG_DIR=str(self.private_dir / "logs"),
                IRIS_PLUGINS_V2=str(self.plugins_v2_dir),
                IRIS_TEST_VAULT=str(self.private_dir / "vault.json"),
            )
            for stale_var in (
                "IRIS_LOG",
                "IRIS_KEYMAP",
                "IRIS_PRESETS",
                "IRIS_EVENTS_LOG",
                "GPUI_DISABLE_DIRECT_COMPOSITION",
            ):
                env.pop(stale_var, None)
            if updater_port is not None:
                if profile is None or not 0 < updater_port <= 65535:
                    raise ValueError("local updater requires a disposable profile and a valid port")
                env["IRIS_TEST_UPDATER_PORT"] = str(updater_port)
            self.launch_started_ns = time.perf_counter_ns()
            self.proc = subprocess.Popen(
                [str(self.binary), "--safe-mode"] if safe_mode else [str(self.binary)],
                env=env,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
            )
            self.reader = threading.Thread(target=self._read_stderr, daemon=True)
            self.reader.start()
            control_cls = _load_control_client_class()
            self.control = control_cls(
                self.endpoint, timeout=max(self.timeout, 5.0), process=self.proc,
                retry_interval=0.002 if profile is not None else 0.05,
            )
        except BaseException:
            self.close()
            raise

    def _read_stderr(self) -> None:
        assert self.proc is not None and self.proc.stderr is not None
        try:
            for line in self.proc.stderr:
                ts = time.perf_counter()
                if self._log_fh is not None:
                    self._log_fh.write(f"{ts:.4f} {line}")
                    self._log_fh.flush()
                clean = line.rstrip("\r\n")
                self.stderr_tail.append(clean)
                if len(self.stderr_tail) > 80:
                    del self.stderr_tail[:-80]
                self.lines.put((ts, clean))
        finally:
            self.proc.stderr.close()
            if self._log_fh is not None:
                self._log_fh.close()
                self._log_fh = None
            self.lines.put((time.perf_counter(), None))

    def drain_lines(self) -> None:
        while True:
            try:
                self.lines.get_nowait()
            except queue.Empty:
                return

    def send(self, command: str) -> None:
        self.control.send(command)

    def wait_for(self, prefixes: str | tuple[str, ...], timeout: float | None = None) -> tuple[float, str]:
        wanted = (prefixes,) if isinstance(prefixes, str) else prefixes
        deadline = time.perf_counter() + (self.timeout if timeout is None else timeout)
        while True:
            left = deadline - time.perf_counter()
            if left <= 0:
                raise TimeoutError(f"timed out waiting for {wanted!r}")
            try:
                ts, line = self.lines.get(timeout=left)
            except queue.Empty as exc:
                raise TimeoutError(f"timed out waiting for {wanted!r}") from exc
            if line is None:
                rc = self.proc.poll() if self.proc is not None else None
                raise RuntimeError(f"Iris process exited (code={rc}) while waiting for {wanted!r}")
            if any(line.startswith(prefix) for prefix in wanted):
                return ts, line
            if line.startswith("[iris/control] unknown command:"):
                raise RuntimeError(f"Iris binary rejected control command: {line}")

    def get_prop(self, prop: str) -> str | None:
        self.send(f"get {prop}")
        _, line = self.wait_for(f"[iris/control] get {prop} ")
        match = re.match(rf"\[iris/control\] get {re.escape(prop)} = (.*)$", line)
        return match.group(1) if match else None

    def query_ui_json(self) -> dict[str, Any]:
        self.send("ui_json")
        _, line = self.wait_for(UI_JSON_PREFIX)
        return parse_ui_json_reply(line)

    def query_ui_line(self) -> str:
        self.send("ui")
        _, line = self.wait_for("[iris/control] ui ")
        return line

    def send_key(self, keystroke: str) -> bool:
        self.send(f"key {keystroke}")
        _, line = self.wait_for((f"[iris/control] key {keystroke} ", f"[iris/control] bad keystroke {keystroke}"))
        if line.startswith("[iris/control] bad keystroke"):
            raise RuntimeError(line)
        return line.endswith("handled=true")

    def move_mouse(self, x: float, y: float) -> None:
        self.send(f"move {x:.1f} {y:.1f}")
        _, line = self.wait_for("[iris/control] move ")
        if line.endswith(" failed"):
            raise RuntimeError(f"mouse move rejected at {x:.1f}, {y:.1f}")

    def focus_main_window(self) -> None:
        if sys.platform == "darwin":
            self.send("focus-window 0")
            self.wait_for("[iris/control] focus-window 0 ok")

    def reveal_dock(self, *, after_render: int | None = None) -> dict[str, Any]:
        """Wait for the bottom hover to produce a measured, visible control bar."""
        # IPC reports new settings immediately, but geometry is sampled during
        # paint. An occluded macOS window can keep the previous frame's probes.
        start = time.perf_counter()
        size = None
        refocused = False
        while True:
            snap = self.query_ui_json()
            width, height = normalize_window_size(snap["window"])
            if size != (width, height):
                # A media fit or the desktop can resize the window after our move.
                self.move_mouse(width / 2 - 12, height - 10)
                self.move_mouse(width / 2, height - 10)
                size = (width, height)
            elif (after_render is None or snap["renders"] > after_render) and (
                snap["dock_visible"] and snap["bounds"]["dock"] is not None
            ):
                return snap
            elapsed = time.perf_counter() - start
            if elapsed >= self.timeout:
                raise TimeoutError(f"dock did not render at {width}x{height}, "
                                   f"visible={snap['dock_visible']}, bounds={snap['bounds']['dock']}, "
                                   f"renders={snap['renders']}, after={after_render}")
            if sys.platform == "darwin" and not refocused and elapsed >= 0.5:
                self.focus_main_window()
                refocused = True
                size = None
            time.sleep(0.02)

    def resize(self, width: int, height: int, settle_s: float = 0.25) -> dict[str, Any]:
        self.send(f"resize {width} {height}")
        self.wait_for("[iris/control] resize ")
        time.sleep(settle_s)
        deadline = time.perf_counter() + 1.5
        snap = self.query_ui_json()
        while time.perf_counter() < deadline:
            w, h = normalize_window_size(snap["window"])
            if abs(w - width) <= 2.0 and abs(h - height) <= 2.0:
                return snap
            time.sleep(0.08)
            snap = self.query_ui_json()
        return snap

    def set_theme(self, theme_id: str, settle_s: float = 0.12) -> tuple[bool, str]:
        self.send(f"set_theme {theme_id}")
        _, line = self.wait_for("[iris/control] set_theme")
        ok = re.search(r"\b(?:failed|error|denied)\b", line, re.IGNORECASE) is None
        if ok:
            time.sleep(settle_s)
        return ok, line

    def set_window_frame(self, frame: str, settle_s: float = 0.12) -> tuple[bool, str]:
        self.send(f"set_window_frame {frame}")
        _, line = self.wait_for("[iris/control] set_window_frame")
        ok = re.search(r"\b(?:failed|error)\b", line, re.IGNORECASE) is None
        if ok and settle_s > 0:
            time.sleep(settle_s)
        return ok, line

    def set_dock_style(self, style: str, settle_s: float = 0.12) -> tuple[bool, str]:
        self.send(f"set_dock_style {style}")
        _, line = self.wait_for("[iris/control] set_dock_style")
        ok = re.search(r"\b(?:failed|error)\b", line, re.IGNORECASE) is None
        if ok and settle_s > 0:
            time.sleep(settle_s)
        return ok, line

    def pause_playback(self) -> bool:
        self.send("mpv set pause yes")
        _, line = self.wait_for("[iris/control] mpv set pause yes")
        return line.endswith(" ok")

    def snap(self, path: Path) -> bool:
        path.parent.mkdir(parents=True, exist_ok=True)
        self.send(f"snap {path}")
        _, line = self.wait_for("[iris/control] snap")
        return line.endswith("ok") and path.is_file()

    def media_is_ready(self, media_path: Path) -> bool:
        """Match the committed image or video, never a previous decoder's cached path."""
        return _frames["media_matches"](self, media_path, _frames["interaction"](self))

    def open_and_wait(self, media_path: Path, timeout: float | None = None) -> float:
        limit = self.timeout if timeout is None else timeout
        elapsed = _frames["open_media"](self, media_path, limit, interval=0.05)
        if elapsed is None:
            raise TimeoutError(f"media failed to load within timeout: {media_path}")
        return elapsed

    def _safe_ui_summary(self) -> str:
        try:
            self.send("ui")
            _, line = self.wait_for("[iris/control] ui ", timeout=min(self.timeout, 1.5))
            return line
        except Exception as exc:  # noqa: BLE001
            return f"<unavailable: {exc}>"

    def start_plugin(self, plugin_id: str) -> None:
        """Explicit first use of a guest whose UI only exists after WindowOpened."""
        self.send(f"plugin-start {plugin_id}")
        _, line = self.wait_for("[iris/control] plugin-start ")
        if line != "[iris/control] plugin-start true":
            raise RuntimeError(f"Host rejected activation for {plugin_id}")

    def install_dev_plugin(
        self,
        artifact: Path,
        *,
        expected_plugin_id: str | None = None,
        approve_timeout: float | None = None,
        settle_s: float = 0.25,
    ) -> str:
        manifest = read_plugin_manifest(artifact)
        manifest_id = manifest.get("id")
        if not isinstance(manifest_id, str) or not manifest_id.strip():
            raise ValueError(f"plugin manifest missing non-empty 'id': {artifact}")
        if expected_plugin_id is not None and manifest_id != expected_plugin_id:
            raise ValueError(
                f"plugin artifact {artifact} declared id {manifest_id!r}, expected {expected_plugin_id!r}"
            )
        plugin_id = manifest_id
        record_path = self.plugins_v2_dir / "installed" / f"{plugin_id}.json"

        self.send(f"plugin_dev_open {artifact}")
        _, line = self.wait_for("[iris/control] plugin_dev_open ")
        if " failed:" in line or " ok " not in line:
            raise RuntimeError(f"plugin_dev_open failed for {plugin_id} ({artifact}): {line}")

        total_timeout = min(self.timeout, 12.0) if approve_timeout is None else approve_timeout
        deadline = time.perf_counter() + total_timeout

        # 1. Wait until HostConsent is visibly open before sending `key enter` so Enter can never
        #    leak to background workspace shortcuts (e.g. `cycle_window_size`) and false-pass.
        consent_opened = False
        while time.perf_counter() < deadline:
            snap = self.query_ui_json()
            if snap.get("consent_open") is True:
                consent_opened = True
                break
            remaining = deadline - time.perf_counter()
            if remaining > 0:
                time.sleep(min(0.05, remaining))
        if not consent_opened:
            raise TimeoutError(
                f"HostConsent review modal never opened (consent_open stayed False) for {plugin_id} "
                f"({artifact}); last ui: {self._safe_ui_summary()}"
            )

        # 2. Approve the open consent sheet once, never sending Enter while consent is closed.
        approved = False
        while time.perf_counter() < deadline:
            if self.send_key("enter"):
                approved = True
                break
            snap = self.query_ui_json()
            if snap.get("consent_open") is not True:
                break
            remaining = deadline - time.perf_counter()
            if remaining > 0:
                time.sleep(min(0.05, remaining))

        # 3. Wait until HostConsent closes (`consent_open == False`).
        closed_snap: dict[str, Any] | None = None
        while time.perf_counter() < deadline:
            snap = self.query_ui_json()
            if snap.get("consent_open") is False:
                closed_snap = snap
                break
            remaining = deadline - time.perf_counter()
            if remaining > 0:
                time.sleep(min(0.05, remaining))
        if closed_snap is None:
            if not approved:
                raise TimeoutError(
                    f"HostConsent review modal remained open and never accepted 'enter' for "
                    f"{plugin_id} ({artifact}); last ui: {self._safe_ui_summary()}"
                )
            raise TimeoutError(
                f"HostConsent review modal never closed (consent_open stayed True) after 'enter' "
                f"for {plugin_id} ({artifact}); last ui: {self._safe_ui_summary()}"
            )

        # 4. Assert BOTH on-disk `plugins-v2/installed/<id>.json` AND `<id>` in `ui_json.installed_plugins`.
        verify_deadline = min(deadline, time.perf_counter() + min(2.0, total_timeout))
        snap = closed_snap
        disk_ok, disk_detail = _check_installed_record_file(record_path, plugin_id)
        installed_list = snap.get("installed_plugins")
        host_ok = isinstance(installed_list, list) and plugin_id in installed_list
        while not (disk_ok and host_ok) and time.perf_counter() < verify_deadline:
            remaining = verify_deadline - time.perf_counter()
            if remaining > 0:
                time.sleep(min(0.05, remaining))
            snap = self.query_ui_json()
            disk_ok, disk_detail = _check_installed_record_file(record_path, plugin_id)
            installed_list = snap.get("installed_plugins")
            host_ok = isinstance(installed_list, list) and plugin_id in installed_list

        if not (disk_ok and host_ok):
            reasons: list[str] = []
            if not disk_ok:
                reasons.append(f"disk record check failed ({disk_detail})")
            if not host_ok:
                reasons.append(
                    f"{plugin_id!r} missing from ui_json.installed_plugins={installed_list!r}"
                )
            raise RuntimeError(
                f"plugin install verification failed for {plugin_id} ({artifact}) after consent closed: "
                f"{'; '.join(reasons)}; last ui: {self._safe_ui_summary()}"
            )

        if settle_s > 0:
            time.sleep(settle_s)
        return plugin_id

    def wait_for_toast_clear(self, max_wait: float = 4.0) -> None:
        deadline = time.perf_counter() + max_wait
        while time.perf_counter() < deadline:
            line = self.query_ui_line()
            if "toast=None" in line:
                return
            time.sleep(0.15)

    def close(self, *, require_clean_exit: bool = False) -> None:
        exit_error: str | None = None
        try:
            if self.proc is not None:
                if self.proc.poll() is None:
                    try:
                        if self.control is not None:
                            self.send("quit")
                            self.proc.wait(timeout=5)
                        else:
                            self.proc.kill()
                            self.proc.wait(timeout=5)
                            if require_clean_exit:
                                exit_error = "iris process closed without an active control socket"
                    except (OSError, subprocess.TimeoutExpired) as exc:
                        self.proc.kill()
                        self.proc.wait(timeout=5)
                        if require_clean_exit:
                            exit_error = f"iris did not exit cleanly after quit: {exc}"
                rc = self.proc.returncode
                if require_clean_exit and exit_error is None and rc != 0:
                    exit_error = f"iris exited with non-zero status {rc} (0x{rc & 0xffffffff:08X})"
        finally:
            self.proc = None
            if self.control is not None:
                self.control.close()
                self.control = None
            if self.reader is not None:
                self.reader.join(timeout=5)
                self.reader = None
            elif self._log_fh is not None:
                self._log_fh.close()
                self._log_fh = None
            if self.endpoint and os.name != "nt":
                try:
                    os.unlink(self.endpoint)
                except FileNotFoundError:
                    pass
            self.private.cleanup()
        if exit_error is not None:
            raise RuntimeError(exit_error)

    def __enter__(self) -> IrisHarnessSession:
        return self

    def __exit__(self, exc_type: object, *_: object) -> None:
        self.close(require_clean_exit=(exc_type is None))
        # A surface initialization failure can quit GPUI with exit code zero
        # before the next control reply. Never copy arbitrary stderr to CI.
        if exc_type is not None:
            for marker in (
                "CGLChoosePixelFormat failed", "CGLCreateContext failed",
                "could not activate the video CGL context", "creating mpv render context",
                "video surface failed", "opening initial window",
            ):
                if any(marker in line for line in self.stderr_tail):
                    print(f"Iris startup diagnostic: {marker}", file=sys.stderr)
                    break


# ---------------------------------------------------------------------------
# End-to-end Layer 2 regression workflow
# ---------------------------------------------------------------------------


def _select_theme_with_retry(
    iris: IrisHarnessSession,
    theme_id: str,
    *,
    timeout: float,
    settle_s: float,
    expect_plugin_theme: bool | None = None,
    expected_colors: dict[str, str] | None = None,
) -> dict[str, Any]:
    is_plugin_theme = (
        (theme_id not in BUILTIN_THEMES)
        if expect_plugin_theme is None
        else expect_plugin_theme
    )
    deadline = time.perf_counter() + timeout
    last_reply = ""
    last_mismatch = ""
    while time.perf_counter() < deadline:
        ok, reply = iris.set_theme(theme_id, settle_s=settle_s)
        last_reply = reply
        if ok:
            snap = iris.query_ui_json()
            mismatches: list[str] = []
            if snap.get("theme_id") != theme_id:
                mismatches.append(f"theme_id={snap.get('theme_id')!r} != {theme_id!r}")
            loaded = snap.get("active_plugin_theme_loaded")
            if loaded is not is_plugin_theme:
                mismatches.append(
                    f"active_plugin_theme_loaded={loaded!r} (expected {is_plugin_theme!r})"
                )
            if expected_colors:
                mismatches.extend(check_expected_colors(snap.get("colors"), expected_colors))
            if not mismatches:
                return snap
            last_mismatch = "; ".join(mismatches)
        remaining = deadline - time.perf_counter()
        if remaining > 0:
            time.sleep(min(0.15, remaining))
    detail = f"; last mismatch: {last_mismatch}" if last_mismatch else ""
    raise RuntimeError(
        f"failed to activate theme {theme_id!r} within {timeout:.1f}s "
        f"(last reply: {last_reply}{detail})"
    )


def check_workbench_windows(
    iris: IrisHarnessSession, repo_root: Path, plugins_dir: Path | None
) -> None:
    """Exercise first approval, auxiliary reuse, switching and exit on native windows."""
    dial, cinema = "example.amber-dial", "example.deep-cinema"
    for plugin in (dial, cinema):
        package = discover_plugin_artifact(repo_root, plugin.removeprefix("example."), plugin, plugins_dir)
        if package is None:
            raise FileNotFoundError(f"Missing workbench package {plugin}")
        iris.install_dev_plugin(package, expected_plugin_id=plugin)

    def state(command: str = "") -> str:
        iris.send(f"workbench {command}".strip())
        prefix = "[iris/control] workbench "
        return iris.wait_for(prefix)[1].removeprefix(prefix)

    def expect(expected: str) -> None:
        deadline = time.monotonic() + iris.timeout
        while (actual := state()) != expected:
            if time.monotonic() >= deadline:
                raise AssertionError(f"Expected workbench {expected!r}, observed {actual!r}")
            time.sleep(0.03)

    expect("- false 1")
    state(f"open {dial}")
    expect("- true 1")
    iris.send_key("enter")
    expect(f"{dial} false 1")
    state("aux lyrics")
    state("aux lyrics")
    expect(f"{dial} false 2")
    state(f"open {cinema}")
    expect(f"{dial} true 2")
    iris.send_key("enter")
    expect(f"{cinema} false 1")
    state(f"open {dial}")
    expect(f"{dial} false 1")
    state("aux lyrics")
    expect(f"{dial} false 2")
    state("exit")
    expect("- false 1")


def run_harness(args: argparse.Namespace) -> tuple[int, dict[str, Any]]:
    repo_root = Path(args.repo).resolve()
    default_bin = repo_root / "target" / "release" / ("iris.exe" if os.name == "nt" else "iris")
    binary = Path(args.bin).resolve() if args.bin else default_bin
    if not binary.is_file():
        raise FileNotFoundError(
            f"Iris binary not found at {binary}; build with `cargo build --release --features devtools` or pass --bin"
        )

    plugins_dir = Path(args.plugins_dir).resolve() if args.plugins_dir else None
    snapshots_dir = Path(args.snapshots_dir).resolve() if args.snapshots_dir else None
    settle_s = args.settle_ms / 1000.0
    resize_settle_s = min(0.25, settle_s * 2.1)
    bounds_tolerance = 0.5

    report: dict[str, Any] = {
        "binary": str(binary),
        "platform": sys.platform,
        "ok": False,
        "stages": {},
        "failures": [],
    }

    log_path = (snapshots_dir / "iris-stderr.log") if snapshots_dir else None
    with IrisHarnessSession(binary, timeout=args.timeout, log_path=log_path) as iris:
        snap_root = snapshots_dir or (iris.private_dir / "snaps")
        snap_root.mkdir(parents=True, exist_ok=True)

        # An occluded macOS window can stop presenting frames. Its settings
        # still change via IPC while the layout probes retain the previous frame.
        iris.focus_main_window()
        # Wait briefly for initial window paint.
        if settle_s > 0:
            time.sleep(min(0.6, settle_s * 5.0))
        iris.resize(1440, 900, settle_s=resize_settle_s)

        # Stage 1: Empty state verification.
        empty_snap = iris.query_ui_json()
        empty_errors = validate_ui_snapshot(
            empty_snap,
            expect_empty_state=True,
            expect_dock_visible=False,
            expect_directory_open=False,
            bounds_tolerance=bounds_tolerance,
        )
        iris.set_window_frame("frameless", settle_s=settle_s)
        empty_errors.extend(validate_ui_snapshot(
            iris.query_ui_json(), expect_empty_state=True, expect_dock_visible=False,
            expected_window_frame="frameless", expected_titlebar_mode="docked",
            expect_titlebar_visible=True, bounds_tolerance=bounds_tolerance,
        ))
        iris.set_window_frame("standard", settle_s=settle_s)
        report["stages"]["empty_state"] = {
            "ok": not empty_errors,
            "errors": empty_errors,
            "snapshot": empty_snap,
        }
        report["failures"].extend(f"empty_state: {e}" for e in empty_errors)

        # Stage 2: Open local media (provided or synthetic) so playback chrome activates.
        if args.media:
            media_path = Path(args.media).resolve()
            if not media_path.is_file():
                raise FileNotFoundError(f"media file not found: {media_path}")
        else:
            media_path = write_synthetic_test_png(iris.private_dir / "synthetic-test-card.png")
        load_seconds = iris.open_and_wait(media_path, timeout=max(args.timeout, 30.0))
        iris.pause_playback()
        if settle_s > 0:
            time.sleep(min(0.3, settle_s * 2.5))
        playback_snap = iris.reveal_dock()
        playback_errors = validate_ui_snapshot(
            playback_snap,
            expect_dock_visible=True,
            bounds_tolerance=bounds_tolerance,
        )
        report["stages"]["playback_activation"] = {
            "ok": not playback_errors,
            "media": str(media_path),
            "load_seconds": round(load_seconds, 3),
            "errors": playback_errors,
        }
        report["failures"].extend(f"playback_activation: {e}" for e in playback_errors)

        # Stage 3: Baseline graphite snapshot + load example themes & optional watch-stats.
        _select_theme_with_retry(iris, "graphite", timeout=args.timeout, settle_s=settle_s)
        iris.set_window_frame("standard", settle_s=0.0)
        iris.set_dock_style("standard", settle_s=settle_s)
        actual = iris.resize(1440, 900, settle_s=resize_settle_s)
        baseline_w, baseline_h = normalize_window_size(actual["window"])

        def snap_with_dock(path: Path) -> bool:
            # Frameless refits video. Keep all three captures at the desktop-
            # clamped baseline size and show the same chrome after toasts expire.
            iris.resize(round(baseline_w), round(baseline_h), settle_s=resize_settle_s)
            iris.wait_for_toast_clear(max_wait=4.0)
            iris.reveal_dock()
            return iris.snap(path)

        baseline_img: ImageBuffer | None = None
        changed_img: ImageBuffer | None = None
        if not args.skip_snap:
            baseline_path = snap_root / "baseline-graphite.png"
            if snap_with_dock(baseline_path):
                baseline_img = load_image_rgb(baseline_path)
            else:
                report["failures"].append("visual_recovery: failed to capture baseline graphite snapshot")

        loaded_example_themes: list[ExampleThemeSpec] = []
        example_theme_colors: dict[str, dict[str, str]] = {}
        theme_load_results: dict[str, Any] = {}
        for spec in EXAMPLE_THEMES:
            artifact = discover_plugin_artifact(repo_root, spec.dir_name, spec.plugin_id, plugins_dir)
            if artifact is None:
                msg = f"example theme artifact missing for {spec.plugin_id}"
                theme_load_results[spec.plugin_id] = {"ok": False, "error": msg}
                report["failures"].append(f"example_theme_load: {msg}")
                continue
            try:
                expected_colors = expected_manifest_theme_colors(artifact)
                iris.install_dev_plugin(
                    artifact,
                    expected_plugin_id=spec.plugin_id,
                    settle_s=resize_settle_s,
                )
                _select_theme_with_retry(
                    iris,
                    spec.plugin_id,
                    timeout=min(args.timeout, 10.0),
                    settle_s=settle_s,
                    expect_plugin_theme=True,
                    expected_colors=expected_colors,
                )
                loaded_example_themes.append(spec)
                example_theme_colors[spec.plugin_id] = expected_colors
                theme_load_results[spec.plugin_id] = {"ok": True, "artifact": str(artifact)}
            except Exception as exc:  # noqa: BLE001
                theme_load_results[spec.plugin_id] = {"ok": False, "error": str(exc)}
                report["failures"].append(f"example_theme_load({spec.plugin_id}): {exc}")

        watch_stats_artifact = discover_plugin_artifact(
            repo_root, WATCH_STATS_DIR_NAME, WATCH_STATS_PLUGIN_ID, plugins_dir
        )
        watch_stats_loaded = False
        watch_stats_info: dict[str, Any] = {"loaded": False, "artifact": None}
        if watch_stats_artifact is not None:
            try:
                iris.install_dev_plugin(
                    watch_stats_artifact,
                    expected_plugin_id=WATCH_STATS_PLUGIN_ID,
                    settle_s=resize_settle_s,
                )
                iris.start_plugin(WATCH_STATS_PLUGIN_ID)
                watch_stats_loaded = True
                watch_stats_info = {"loaded": True, "artifact": str(watch_stats_artifact)}
            except Exception as exc:  # noqa: BLE001
                watch_stats_info = {
                    "loaded": False,
                    "artifact": str(watch_stats_artifact),
                    "error": str(exc),
                }
                report["failures"].append(f"watch_stats_load: {exc}")
        else:
            if plugins_dir is not None:
                msg = (
                    f"{WATCH_STATS_PLUGIN_ID} artifact missing under explicit --plugins-dir "
                    f"({plugins_dir})"
                )
                watch_stats_info["error"] = msg
                report["failures"].append(f"watch_stats_load: {msg}")
            else:
                watch_stats_info["skipped_reason"] = (
                    "no built watch-stats wasm/archive found (pass --plugins-dir or run scripts/build-example-plugins.py)"
                )
        report["stages"]["plugin_loading"] = {
            "example_themes": theme_load_results,
            "watch_stats": watch_stats_info,
        }

        # Stage 4: Full matrix sweep across sizes x themes x chrome styles.
        sweep_themes: list[tuple[str, bool, bool]] = [(tid, False, False) for tid in BUILTIN_THEMES] + [
            (spec.plugin_id, spec.expect_translucent_dock, spec.expect_borderless_line)
            for spec in loaded_example_themes
        ]
        sweep_total = 0
        sweep_passed = 0
        sweep_failures: list[dict[str, Any]] = []

        for width, height in WINDOW_SIZES:
            iris.resize(width, height, settle_s=resize_settle_s)
            for theme_id, expect_translucent, expect_borderless in sweep_themes:
                is_plugin_theme = theme_id not in BUILTIN_THEMES
                expected_colors = example_theme_colors.get(theme_id)
                try:
                    _select_theme_with_retry(
                        iris,
                        theme_id,
                        timeout=min(args.timeout, 8.0),
                        settle_s=settle_s,
                        expect_plugin_theme=is_plugin_theme,
                        expected_colors=expected_colors,
                    )
                except Exception as exc:  # noqa: BLE001
                    sweep_total += len(WINDOW_LAYOUTS)
                    err = f"could not select theme {theme_id!r} at {width}x{height}: {exc}"
                    sweep_failures.append({"size": f"{width}x{height}", "theme": theme_id, "errors": [err]})
                    report["failures"].append(f"sweep: {err}")
                    continue

                for frame, dock_style in WINDOW_LAYOUTS:
                    sweep_total += 1
                    shell_expect = expected_shell_contract(theme_id, frame, dock_style)
                    before = iris.query_ui_json()
                    changed = (before["window_frame"], before["dock_style"]) != (frame, dock_style)
                    ok_frame, reply_frame = iris.set_window_frame(frame, settle_s=0.0)
                    ok_dock, reply_dock = iris.set_dock_style(dock_style, settle_s=settle_s)
                    cell_errors: list[str] = []
                    if not ok_frame:
                        cell_errors.append(f"set_window_frame {frame!r} rejected: {reply_frame}")
                    if not ok_dock:
                        cell_errors.append(f"set_dock_style {dock_style!r} rejected: {reply_dock}")
                    snap = iris.reveal_dock(after_render=before["renders"] if changed and ok_frame and ok_dock else None)
                    cell_errors.extend(
                        validate_ui_snapshot(
                            snap,
                            expect_dock_visible=True,
                            expected_theme_id=theme_id,
                            expect_active_plugin_theme_loaded=is_plugin_theme,
                            expected_colors=expected_colors,
                            expected_window_frame=frame,
                            expected_dock_style=dock_style,
                            expect_translucent_dock=expect_translucent,
                            expect_borderless_line=expect_borderless,
                            expected_frameless=shell_expect["frameless"],
                            expected_titlebar_mode=shell_expect["titlebar_mode"],
                            expect_titlebar_visible=shell_expect["titlebar_visible"],
                            expect_hide_dividers=shell_expect["hide_dividers"],
                            expect_viewport_drag_window=shell_expect["viewport_drag_window"],
                            expected_dock_margin=shell_expect["dock_margin"],
                            bounds_tolerance=bounds_tolerance,
                        )
                    )
                    if (
                        not args.skip_snap
                        and changed_img is None
                        and (width, height) == (1440, 900)
                        and theme_id == "daylight"
                        and frame == "standard"
                        and dock_style == "standard"
                    ):
                        changed_path = snap_root / "changed-daylight.png"
                        if snap_with_dock(changed_path):
                            changed_img = load_image_rgb(changed_path)
                        else:
                            cell_errors.append("failed to capture daylight snapshot with dock")
                    if cell_errors:
                        sweep_failures.append(
                            {
                                "size": f"{width}x{height}",
                                "theme": theme_id,
                                "window_frame": frame,
                                "dock_style": dock_style,
                                "errors": cell_errors,
                            }
                        )
                        report["failures"].extend(
                            f"sweep[{width}x{height}/{theme_id}/{frame}+{dock_style}]: {e}"
                            for e in cell_errors
                        )
                    else:
                        sweep_passed += 1

        report["stages"]["matrix_sweep"] = {
            "ok": not sweep_failures,
            "total": sweep_total,
            "passed": sweep_passed,
            "failed": len(sweep_failures),
            "failures": sweep_failures,
        }

        # Stage 4b: the same controls dock over the sidebar and float over the video.
        # Inactive windows intentionally clear the titlebar hover on the next timer tick.
        iris.focus_main_window()
        iris.resize(1440, 900, settle_s=resize_settle_s)
        slate_loaded = any(spec.plugin_id == "example.slate-minimal" for spec in loaded_example_themes)
        frameless_theme = "example.slate-minimal" if slate_loaded else "graphite"
        frameless_expected_colors = example_theme_colors.get(frameless_theme)
        frameless_errors: list[str] = []
        _select_theme_with_retry(
            iris,
            frameless_theme,
            timeout=args.timeout,
            settle_s=settle_s,
            expect_plugin_theme=slate_loaded,
            expected_colors=frameless_expected_colors,
        )
        ok_frame, reply_frame = iris.set_window_frame("frameless", settle_s=0.0)
        ok_dock, reply_dock = iris.set_dock_style("standard", settle_s=settle_s)
        if not ok_frame:
            frameless_errors.append(f"set_window_frame 'frameless' rejected: {reply_frame}")
        if not ok_dock:
            frameless_errors.append(f"set_dock_style 'standard' rejected: {reply_dock}")
        frameless_contract = expected_shell_contract(frameless_theme, "frameless", "standard")
        if iris.query_ui_json()["directory_open"]:
            iris.send_key("tab")
            time.sleep(settle_s)
        for sidebar, top in ((False, False), (False, True), (True, False)):
            if sidebar:
                iris.send_key("tab")
                time.sleep(settle_s)
            if top:
                win_w, _ = normalize_window_size(iris.query_ui_json()["window"])
                iris.move_mouse(win_w / 2 - 12, 8)
                iris.move_mouse(win_w / 2, 8)
                time.sleep(settle_s)
                snap = iris.query_ui_json()
            else:
                snap = iris.reveal_dock()
            frameless_errors.extend(validate_ui_snapshot(
                snap,
                expect_dock_visible=None if top else True,
                expect_directory_open=sidebar,
                expected_theme_id=frameless_theme,
                expect_active_plugin_theme_loaded=slate_loaded,
                expected_colors=frameless_expected_colors,
                expected_window_frame="frameless",
                expected_dock_style="standard",
                expect_translucent_dock=slate_loaded,
                expect_borderless_line=slate_loaded,
                expected_frameless=True,
                expected_titlebar_mode="docked" if sidebar else "overlay_hover",
                expect_titlebar_visible=sidebar or top,
                expect_hide_dividers=True,
                expect_viewport_drag_window=True,
                expected_dock_margin=frameless_contract["dock_margin"],
                bounds_tolerance=bounds_tolerance,
            ))
        if iris.query_ui_json()["directory_open"]:
            iris.send_key("tab")
            time.sleep(settle_s)
        win_w, win_h = normalize_window_size(iris.query_ui_json()["window"])
        # Issue #245: the top controls must never cover the inspector close button.
        # Check the rendered geometry both before and after revealing the titlebar.
        if iris.send_key("i"):
            try:
                inspector_y = []
                for y in (win_h / 2, 8.0):
                    iris.move_mouse(win_w / 2, y)
                    time.sleep(settle_s)
                    snap = iris.query_ui_json()
                    hover = "true" if y == 8.0 else "false"
                    if f"tb_hover={hover}" not in iris.query_ui_line():
                        frameless_errors.append(f"expected titlebar hover={hover} at y={y}")
                    rect = normalize_rect(snap["bounds"].get("info"))
                    if rect is None or rect[1] < snap["sizes"]["titlebar_h"]:
                        frameless_errors.append(f"inspector overlaps top controls or is missing: {rect}")
                    else:
                        inspector_y.append(rect[1])
                if len(set(inspector_y)) > 1:
                    frameless_errors.append(f"inspector moved during top hover: {inspector_y}")
            finally:
                iris.send_key("i")
        else:
            frameless_errors.append("could not open inspector in frameless mode")
        report["stages"]["frameless_shell"] = {
            "ok": not frameless_errors,
            "theme_id": frameless_theme,
            "errors": frameless_errors,
        }
        report["failures"].extend(f"frameless_shell: {e}" for e in frameless_errors)

        # Stage 5: ResetAppearance, overlay-clear & visual pixel recovery verification.
        iris.resize(1440, 900, settle_s=resize_settle_s)
        reset_errors: list[str] = []
        reset_metrics: dict[str, Any] = {}
        _select_theme_with_retry(iris, "daylight", timeout=args.timeout, settle_s=settle_s)
        ok_frame, reply_frame = iris.set_window_frame("frameless", settle_s=0.0)
        ok_dock, reply_dock = iris.set_dock_style("floating", settle_s=settle_s)
        if not ok_frame:
            reset_errors.append(f"pre-reset set_window_frame 'frameless' rejected: {reply_frame}")
        if not ok_dock:
            reset_errors.append(f"pre-reset set_dock_style 'floating' rejected: {reply_dock}")
        pre_reset_snap = iris.query_ui_json()
        if pre_reset_snap.get("theme_id") != "daylight":
            reset_errors.append(
                f"pre-reset expected theme_id='daylight', got {pre_reset_snap.get('theme_id')!r}"
            )
        if pre_reset_snap.get("window_frame") != "frameless":
            reset_errors.append(
                f"pre-reset expected window_frame='frameless', got {pre_reset_snap.get('window_frame')!r}"
            )
        if pre_reset_snap.get("dock_style") != "floating":
            reset_errors.append(
                f"pre-reset expected dock_style='floating', got {pre_reset_snap.get('dock_style')!r}"
            )
        handled_reset = iris.send_key("secondary-alt-shift-r")
        if resize_settle_s > 0:
            time.sleep(resize_settle_s)
        restored_snap = iris.reveal_dock()
        if not handled_reset:
            reset_errors.append("key 'secondary-alt-shift-r' (reset_appearance) was not handled")
        reset_errors.extend(
            validate_reset_appearance_recovery(
                pre_reset_snap,
                restored_snap,
                bounds_tolerance=bounds_tolerance,
            )
        )
        if not args.skip_snap:
            restored_path = snap_root / "restored-graphite.png"
            if baseline_img is None:
                reset_errors.append("cannot verify pixel recovery because baseline snapshot was missing")
            elif not snap_with_dock(restored_path):
                reset_errors.append("failed to capture post-reset graphite snapshot")
            else:
                restored_img = load_image_rgb(restored_path)
                diff_errors, diff_metrics = verify_visual_recovery(
                    baseline_img,
                    restored_img,
                    changed_sample=changed_img,
                )
                reset_errors.extend(diff_errors)
                reset_metrics.update(diff_metrics)
        report["stages"]["reset_appearance"] = {
            "ok": not reset_errors,
            "handled_shortcut": handled_reset,
            "metrics": reset_metrics,
            "errors": reset_errors,
        }
        report["failures"].extend(f"reset_appearance: {e}" for e in reset_errors)

        # Stage 6: Plugin counts & hidden-panel redraw-storm check (2s idle renders delta == 0).
        iris.set_window_frame("standard", settle_s=0.0)
        iris.set_dock_style("standard", settle_s=settle_s)
        plugin_check_snap = iris.reveal_dock()
        if plugin_check_snap["directory_open"]:
            iris.send_key("tab")
            time.sleep(0.25)
            plugin_check_snap = iris.reveal_dock()
        win_w, win_h = normalize_window_size(plugin_check_snap["window"])

        plugin_errors = validate_ui_snapshot(
            plugin_check_snap,
            expect_dock_visible=True,
            expect_directory_open=False,
            min_status_total=1 if watch_stats_loaded else None,
            bounds_tolerance=bounds_tolerance,
        )
        iris.move_mouse(win_w / 2, win_h / 2)
        iris.wait_for_toast_clear(max_wait=3.0)
        if settle_s > 0:
            time.sleep(min(0.4, settle_s * 3.5))
        idle_before = iris.query_ui_json()
        if args.idle_wait > 0:
            time.sleep(args.idle_wait)
        idle_after = iris.query_ui_json()
        delta_errors = validate_hidden_panel_render_delta(idle_before, idle_after, max_delta=0)
        plugin_errors.extend(delta_errors)

        report["stages"]["plugins_and_idle"] = {
            "ok": not plugin_errors,
            "watch_stats_loaded": watch_stats_loaded,
            "plugins": idle_after.get("plugins"),
            "renders_before": idle_before.get("renders"),
            "renders_after": idle_after.get("renders"),
            "renders_delta": (
                idle_after["renders"] - idle_before["renders"]
                if _is_non_negative_int(idle_before.get("renders"))
                and _is_non_negative_int(idle_after.get("renders"))
                else None
            ),
            "idle_wait_seconds": args.idle_wait,
            "errors": plugin_errors,
        }
        report["failures"].extend(f"plugins_and_idle: {e}" for e in plugin_errors)

        try:
            check_workbench_windows(iris, repo_root, plugins_dir)
            report["stages"]["workbench_windows"] = {"ok": True}
        except (AssertionError, OSError, RuntimeError, ValueError) as exc:
            report["stages"]["workbench_windows"] = {"ok": False}
            report["failures"].append(f"workbench_windows: {exc}")

        if report["failures"]:
            report["stderr_tail"] = list(iris.stderr_tail[-30:])

    report["ok"] = len(report["failures"]) == 0
    return (0 if report["ok"] else 1), report


# ---------------------------------------------------------------------------
# CLI entrypoint
# ---------------------------------------------------------------------------


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Real-window UI & Plugin geometry/visual regression harness for Iris "
            "(drives a devtools binary over IRIS_CONTROL inside an isolated temp dir)."
        )
    )
    parser.add_argument(
        "--bin",
        help="Path to built Iris debug/devtools binary (default: <repo>/target/release/iris[.exe])",
    )
    parser.add_argument(
        "--repo",
        default=str(DEFAULT_REPO),
        help="Repository root directory (default: parent of scripts/)",
    )
    parser.add_argument(
        "--media",
        help="Optional local media path to open (default: generates a synthetic local PNG in temp dir)",
    )
    parser.add_argument(
        "--plugins-dir",
        help="Optional directory with built .irisplugin archives (e.g. target/plugin-v2/examples)",
    )
    parser.add_argument(
        "--output-report",
        help="Optional file path to write the complete JSON report",
    )
    parser.add_argument(
        "--snapshots-dir",
        help="Optional directory to keep captured PNG snapshots and iris-stderr.log",
    )
    parser.add_argument(
        "--skip-snap",
        action="store_true",
        help="Skip window snap capture and pixel recovery assertions",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=20.0,
        help="Per-command / IPC connection timeout in seconds (default: 20.0)",
    )
    parser.add_argument(
        "--idle-wait",
        type=float,
        default=2.0,
        help="Seconds to observe hidden-panel render stability (default: 2.0)",
    )
    parser.add_argument(
        "--settle-ms",
        type=int,
        default=120,
        help="UI settle delay in milliseconds between sweep transitions (default: 120)",
    )
    return parser


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    args = build_arg_parser().parse_args(argv)
    if args.timeout <= 0:
        raise SystemExit("--timeout must be > 0")
    if args.idle_wait < 0:
        raise SystemExit("--idle-wait must be >= 0")
    if args.settle_ms < 0:
        raise SystemExit("--settle-ms must be >= 0")
    return args


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        code, report = run_harness(args)
    except Exception as exc:  # noqa: BLE001
        report = {
            "ok": False,
            "error": str(exc),
            "failures": [str(exc)],
        }
        code = 1

    if args.output_report:
        out_path = Path(args.output_report)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )

    print(json.dumps(report, ensure_ascii=False, indent=2))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
