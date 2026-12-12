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
import math
import os
from pathlib import Path
import queue
import re
import runpy
import struct
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any
import zipfile
import zlib

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_REPO = SCRIPT_DIR.parent

UI_JSON_PREFIX = "[iris/control] ui_json "
CONTROL_PREFIX = "[iris/control] "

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

WINDOW_FRAMES: tuple[str, ...] = ("standard", "frameless")
DOCK_STYLES: tuple[str, ...] = ("standard", "floating", "dual_row")
WINDOW_LAYOUTS: tuple[tuple[str, str], ...] = tuple(
    (frame, dock) for frame in WINDOW_FRAMES for dock in DOCK_STYLES
)
TITLEBAR_MODES: frozenset[str] = frozenset({"docked", "overlay_hover", "hidden"})
DOCK_MODES: frozenset[str] = frozenset({"docked", "floating_auto_hide", "bottom_hover", "hidden"})

MIN_TEXT_CONTRAST = 4.5
MIN_DIM_TEXT_CONTRAST = 3.0
MIN_DANGER_CONTRAST = 3.0
MIN_TRANSLUCENT_ALPHA = 0.78
MAX_TRANSLUCENT_ALPHA = 0.99

REQUIRED_UI_JSON_KEYS: tuple[str, ...] = (
    "theme_id",
    "active_plugin_theme_loaded",
    "window_frame",
    "dock_style",
    "directory_open",
    "sidebar_tabs",
    "dock_visible",
    "chrome_visible",
    "consent_open",
    "installed_plugins",
    "renders",
    "window",
    "shell",
    "colors",
    "bounds",
    "plugins",
)
REQUIRED_SHELL_KEYS: tuple[str, ...] = (
    "frameless",
    "titlebar_mode",
    "titlebar_hidden",
    "titlebar_visible",
    "dock_mode",
    "hide_dividers",
    "sidebar_entries_visible",
    "viewport_drag_window",
    "effective_sidebar_width",
    "floating_dock_max_width",
    "dock_margin",
)
REQUIRED_COLOR_KEYS: tuple[str, ...] = (
    "window_bg",
    "dock_bg",
    "text",
    "text_dim",
    "accent",
    "danger",
)
UI_JSON_COLOR_KEYS: tuple[str, ...] = (
    "window_bg",
    "dock_bg",
    "text",
    "text_muted",
    "text_dim",
    "text_faint",
    "accent",
    "accent_text",
    "danger",
    "line",
    "line_strong",
)
REQUIRED_PLUGIN_KEYS: tuple[str, ...] = (
    "toolbar_total",
    "toolbar_visible",
    "status_total",
    "overlay_nodes",
    "timed_cues",
)

# Logical text sizes relative to the 12px dock design. Derive the expected
# scale from the selected setting independently of the renderer's reported scale.
UI_LAYOUT_SCALES = {"small": 1.0, "standard": 13 / 12, "large": 15 / 12, "xlarge": 17 / 12}

_HEX_COLOR_RE = re.compile(r"^#([0-9a-fA-F]{6}|[0-9a-fA-F]{8})$")
_LOG_TIMESTAMP_PREFIX_RE = re.compile(r"^\s*(?:\d+(?:\.\d+)?\s+)?$")
_PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


@functools.lru_cache(maxsize=1)
def _load_control_client_class():
    return runpy.run_path(str(SCRIPT_DIR / "control-client.py"))["ControlClient"]


def _is_real_number(value: Any) -> bool:
    try:
        return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)
    except OverflowError:
        return False


def _is_non_negative_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def visible_toolbar_limit(width: float) -> int:
    """Return the button cap for a dock width normalized to 1.0× UI scale."""
    if not _is_real_number(width) or width < 0.0:
        return 2
    w = float(width)
    if w >= 1760.0:
        return 12
    if w >= 1440.0:
        return 8
    if w >= 1120.0:
        return 4
    return 2


# ---------------------------------------------------------------------------
# Pure color, geometry, snapshot, and render-delta validation helpers
# ---------------------------------------------------------------------------


def hex_to_rgba(value: str) -> tuple[float, float, float, float]:
    """Parse ``#RRGGBB`` or ``#RRGGBBAA`` into normalized RGBA floats in ``[0, 1]``."""
    if not isinstance(value, str):
        raise ValueError(f"hex color must be a string, got {type(value).__name__}")
    trimmed = value.strip()
    match = _HEX_COLOR_RE.match(trimmed)
    if not match:
        raise ValueError(f"invalid hex color {value!r}; expected #RRGGBB or #RRGGBBAA")
    digits = match.group(1)
    r = int(digits[0:2], 16) / 255.0
    g = int(digits[2:4], 16) / 255.0
    b = int(digits[4:6], 16) / 255.0
    a = int(digits[6:8], 16) / 255.0 if len(digits) == 8 else 1.0
    return (r, g, b, a)


def normalize_hex_color(value: str, *, force_opaque: bool = False) -> str:
    """Normalize ``#RRGGBB`` or ``#RRGGBBAA`` to Iris's ``rgba_to_hex`` canonical uppercase form."""
    if not isinstance(value, str):
        raise ValueError(f"hex color must be a string, got {type(value).__name__}")
    trimmed = value.strip()
    match = _HEX_COLOR_RE.match(trimmed)
    if not match:
        raise ValueError(f"invalid hex color {value!r}; expected #RRGGBB or #RRGGBBAA")
    digits = match.group(1).upper()
    if len(digits) == 6:
        return f"#{digits}"
    if force_opaque or digits[6:8] == "FF":
        return f"#{digits[:6]}"
    return f"#{digits}"


def check_expected_colors(actual_colors: Any, expected_colors: dict[str, str]) -> list[str]:
    """Verify every manifest-declared color token in ``expected_colors`` matches ``ui_json.colors``."""
    if not expected_colors:
        return []
    if not isinstance(actual_colors, dict):
        return [f"colors must be a dict, got {type(actual_colors).__name__}"]
    errors: list[str] = []
    for key, expected_raw in expected_colors.items():
        try:
            expected_norm = normalize_hex_color(expected_raw, force_opaque=(key == "window_bg"))
        except ValueError as exc:
            errors.append(f"invalid expected colors.{key}: {exc}")
            continue
        actual_raw = actual_colors.get(key)
        if actual_raw is None:
            errors.append(f"colors.{key} missing (expected {expected_norm!r})")
            continue
        try:
            actual_norm = normalize_hex_color(actual_raw)
        except ValueError as exc:
            errors.append(f"invalid colors.{key}: {exc}")
            continue
        if actual_norm != expected_norm:
            errors.append(f"colors.{key}={actual_norm!r} != expected {expected_norm!r}")
    return errors


def _linearize_srgb(channel: float) -> float:
    c = min(1.0, max(0.0, float(channel)))
    if c <= 0.04045:
        return c / 12.92
    return ((c + 0.055) / 1.055) ** 2.4


def relative_luminance(
    rgba: tuple[float, float, float, float] | tuple[float, float, float],
) -> float:
    """Compute WCAG 2.1 relative luminance matching ``crates/iris/src/theme.rs``."""
    if not isinstance(rgba, (tuple, list)) or len(rgba) not in (3, 4):
        raise ValueError(f"expected RGB or RGBA tuple, got {rgba!r}")
    r, g, b = rgba[0], rgba[1], rgba[2]
    for channel in (r, g, b):
        if not _is_real_number(channel):
            raise ValueError(f"non-numeric RGBA channel in {rgba!r}")
    return (
        0.2126 * _linearize_srgb(float(r))
        + 0.7152 * _linearize_srgb(float(g))
        + 0.0722 * _linearize_srgb(float(b))
    )


def composite_rgba(
    foreground: tuple[float, float, float, float],
    background: tuple[float, float, float, float],
) -> tuple[float, float, float, float]:
    """Composite ``foreground`` over opaque ``background``."""
    a = min(1.0, max(0.0, float(foreground[3])))
    inv = 1.0 - a
    return (
        foreground[0] * a + background[0] * inv,
        foreground[1] * a + background[1] * inv,
        foreground[2] * a + background[2] * inv,
        1.0,
    )


def contrast_ratio(
    foreground: tuple[float, float, float, float],
    background: tuple[float, float, float, float],
) -> float:
    """Compute WCAG contrast ratio of ``foreground`` composited over ``background``."""
    fg_lum = relative_luminance(composite_rgba(foreground, background))
    bg_lum = relative_luminance(background)
    hi = max(fg_lum, bg_lum)
    lo = min(fg_lum, bg_lum)
    return (hi + 0.05) / (lo + 0.05)


def is_red_hue(
    rgba: tuple[float, float, float, float] | tuple[float, float, float],
) -> bool:
    """Return True iff the color preserves a red hue (``r > g and r > b``) and is opaque."""
    if not isinstance(rgba, (tuple, list)) or len(rgba) not in (3, 4):
        return False
    if not all(_is_real_number(c) for c in rgba):
        return False
    r, g, b = float(rgba[0]), float(rgba[1]), float(rgba[2])
    a = float(rgba[3]) if len(rgba) == 4 else 1.0
    return a >= 0.9 and r > g and r > b


def normalize_rect(rect: Any) -> tuple[float, float, float, float] | None:
    """Normalize a bounds rectangle to ``(x, y, w, h)`` floats, or ``None``."""
    if rect is None:
        return None
    if isinstance(rect, dict):
        x = rect.get("x")
        y = rect.get("y")
        w = rect.get("w") if "w" in rect else rect.get("width")
        h = rect.get("h") if "h" in rect else rect.get("height")
        vals = (x, y, w, h)
    elif isinstance(rect, (list, tuple)) and len(rect) == 4:
        vals = tuple(rect)
    else:
        raise ValueError(f"unsupported bounds rectangle format: {rect!r}")
    if not all(_is_real_number(v) for v in vals):
        raise ValueError(f"bounds rectangle contains non-numeric values: {rect!r}")
    return (float(vals[0]), float(vals[1]), float(vals[2]), float(vals[3]))


def normalize_window_size(window: Any) -> tuple[float, float]:
    """Normalize a window size object to positive ``(w, h)`` floats."""
    if isinstance(window, dict):
        w = window.get("w") if "w" in window else window.get("width")
        h = window.get("h") if "h" in window else window.get("height")
        vals = (w, h)
    elif isinstance(window, (list, tuple)) and len(window) == 2:
        vals = tuple(window)
    else:
        raise ValueError(f"unsupported window size format: {window!r}")
    if not all(_is_real_number(v) for v in vals):
        raise ValueError(f"window size contains non-numeric values: {window!r}")
    fw, fh = float(vals[0]), float(vals[1])
    if fw <= 0.0 or fh <= 0.0:
        raise ValueError(f"window size must be positive: {(fw, fh)!r}")
    return (fw, fh)


def bounds_within_window(rect: Any, window: Any, *, tolerance: float = 0.0) -> bool:
    """Return True iff ``rect`` has positive size and lies inside ``window``."""
    if not _is_real_number(tolerance) or tolerance < 0.0:
        raise ValueError(f"tolerance must be a non-negative finite number, got {tolerance!r}")
    try:
        norm_rect = normalize_rect(rect)
        win_w, win_h = normalize_window_size(window)
    except ValueError:
        return False
    if norm_rect is None:
        return False
    x, y, w, h = norm_rect
    if w <= 0.0 or h <= 0.0:
        return False
    return (
        x >= -tolerance
        and y >= -tolerance
        and (x + w) <= (win_w + tolerance)
        and (y + h) <= (win_h + tolerance)
    )


def bounds_within_rect(inner: Any, outer: Any, *, tolerance: float = 0.0) -> bool:
    """Return True iff positive-area ``inner`` lies inside positive-area ``outer``."""
    if not _is_real_number(tolerance) or tolerance < 0.0:
        raise ValueError(f"tolerance must be a non-negative finite number, got {tolerance!r}")
    try:
        a = normalize_rect(inner)
        b = normalize_rect(outer)
    except ValueError:
        return False
    if a is None or b is None:
        return False
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    if aw <= 0.0 or ah <= 0.0 or bw <= 0.0 or bh <= 0.0:
        return False
    return (
        ax >= (bx - tolerance)
        and ay >= (by - tolerance)
        and (ax + aw) <= (bx + bw + tolerance)
        and (ay + ah) <= (by + bh + tolerance)
    )


def bounds_overlap(rect_a: Any, rect_b: Any) -> bool:
    """Return True iff two positive-area axis-aligned bounds strictly overlap."""
    try:
        a = normalize_rect(rect_a)
        b = normalize_rect(rect_b)
    except ValueError:
        return False
    if a is None or b is None:
        return False
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    if aw <= 0.0 or ah <= 0.0 or bw <= 0.0 or bh <= 0.0:
        return False
    return ax < bx + bw and bx < ax + aw and ay < by + bh and by < ay + ah


def parse_ui_json_reply(line: str) -> dict[str, Any]:
    """Parse a single ``[iris/control] ui_json {...}`` reply line into a dict."""
    if not isinstance(line, str):
        raise ValueError(f"ui_json reply line must be a string, got {type(line).__name__}")
    stripped = line.rstrip("\r\n")
    idx = stripped.find(UI_JSON_PREFIX)
    if idx == -1 or not _LOG_TIMESTAMP_PREFIX_RE.match(stripped[:idx]):
        raise ValueError(f"line is not a ui_json reply: {stripped!r}")
    raw_json = stripped[idx + len(UI_JSON_PREFIX) :].strip()
    if not raw_json:
        raise ValueError("empty ui_json payload")
    try:
        payload = json.loads(raw_json)
    except json.JSONDecodeError as exc:
        raise ValueError(f"invalid ui_json payload: {exc}") from exc
    if not isinstance(payload, dict):
        raise ValueError(f"ui_json payload must be a JSON object, got {type(payload).__name__}")
    missing = [key for key in REQUIRED_UI_JSON_KEYS if key not in payload]
    if missing:
        raise ValueError(f"ui_json payload missing required keys: {', '.join(missing)}")
    return payload


def check_luminance_monotonicity(colors: dict[str, Any]) -> list[str]:
    """Validate foreground luminance monotonicity relative to ``window_bg`` polarity."""
    errors: list[str] = []
    if not isinstance(colors, dict):
        return ["colors must be a JSON object"]
    try:
        bg = hex_to_rgba(colors["window_bg"])
        text = hex_to_rgba(colors["text"])
        text_dim = hex_to_rgba(colors["text_dim"])
    except (KeyError, ValueError) as exc:
        return [f"invalid base luminance color token: {exc}"]

    lum_bg = relative_luminance(bg)
    lum_text = relative_luminance(text)
    lum_dim = relative_luminance(text_dim)
    is_dark = lum_bg < 0.5

    if is_dark:
        if not (lum_text > lum_dim):
            errors.append(
                f"dark theme luminance monotonicity violated: lum(text)={lum_text:.4f} <= lum(text_dim)={lum_dim:.4f}"
            )
        if not (lum_text > lum_bg):
            errors.append(
                f"dark theme text darker than window_bg: lum(text)={lum_text:.4f} <= lum(window_bg)={lum_bg:.4f}"
            )
    else:
        if not (lum_text < lum_dim):
            errors.append(
                f"light theme luminance monotonicity violated: lum(text)={lum_text:.4f} >= lum(text_dim)={lum_dim:.4f}"
            )
        if not (lum_text < lum_bg):
            errors.append(
                f"light theme text lighter than window_bg: lum(text)={lum_text:.4f} >= lum(window_bg)={lum_bg:.4f}"
            )

    if "text_muted" in colors and colors["text_muted"] is not None:
        try:
            lum_muted = relative_luminance(hex_to_rgba(colors["text_muted"]))
        except ValueError as exc:
            errors.append(f"invalid colors.text_muted: {exc}")
        else:
            if is_dark and not (lum_text > lum_muted > lum_dim):
                errors.append(
                    f"dark theme text_muted out of order: text={lum_text:.4f}, muted={lum_muted:.4f}, dim={lum_dim:.4f}"
                )
            elif not is_dark and not (lum_text < lum_muted < lum_dim):
                errors.append(
                    f"light theme text_muted out of order: text={lum_text:.4f}, muted={lum_muted:.4f}, dim={lum_dim:.4f}"
                )

    if "text_faint" in colors and colors["text_faint"] is not None:
        try:
            lum_faint = relative_luminance(hex_to_rgba(colors["text_faint"]))
        except ValueError as exc:
            errors.append(f"invalid colors.text_faint: {exc}")
        else:
            if is_dark and not (lum_dim >= lum_faint):
                errors.append(
                    f"dark theme text_faint brighter than text_dim: dim={lum_dim:.4f}, faint={lum_faint:.4f}"
                )
            elif not is_dark and not (lum_dim <= lum_faint):
                errors.append(
                    f"light theme text_faint darker than text_dim: dim={lum_dim:.4f}, faint={lum_faint:.4f}"
                )

    return errors


def _f32(value: float) -> float:
    # GPUI measures in f32. A double-only division at a fractional scale can
    # cross a breakpoint even when the JSON width round-trips exactly.
    return struct.unpack("f", struct.pack("f", value))[0]


def _toolbar_cap(snapshot: dict[str, Any], errors: list[str]) -> int | None:
    size = snapshot.get("ui_size")
    scale = UI_LAYOUT_SCALES.get(size) if isinstance(size, str) else None
    measured = "toolbar_inline" in snapshot["plugins"]
    if scale is None and ("ui_size" in snapshot or measured or "layout_scale" in snapshot):
        errors.append(f"missing or invalid ui_size for toolbar measurement: {size!r}")
        return None
    if "layout_scale" in snapshot or measured:
        actual = snapshot.get("layout_scale")
        if not _is_real_number(actual) or not math.isclose(actual, scale, abs_tol=1e-6):
            errors.append(f"layout_scale={actual!r} disagrees with ui_size={size!r}")
    if snapshot["dock_visible"] is not True:
        return None
    bounds = snapshot["bounds"]
    try:
        dock = normalize_rect(bounds.get("dock")) if isinstance(bounds, dict) else None
        if dock is None or dock[2] <= 0 or dock[3] <= 0:
            raise ValueError("missing or non-positive dock bounds")
        # Legacy snapshots without ui_size can only prove the most permissive
        # cap. A floating dock or docked sidebar is already reflected in dock.w.
        normalized = _f32(_f32(dock[2]) / _f32(scale or 1.0))
        if not math.isfinite(normalized) or normalized <= 0:
            raise ValueError("dock width outside the f32 range")
    except (OverflowError, ValueError) as exc:
        errors.append(f"toolbar width unmeasured: {exc}")
        return None
    return visible_toolbar_limit(normalized)


def _validate_toolbar(snapshot: dict[str, Any], tolerance: float) -> list[str]:
    errors: list[str] = []
    plugins = snapshot["plugins"]
    total, visible = plugins["toolbar_total"], plugins["toolbar_visible"]
    cap = _toolbar_cap(snapshot, errors)
    if visible > total:
        errors.append(f"plugins.toolbar_visible={visible} > toolbar_total={total}")
    if cap is not None and visible > cap:
        errors.append(f"plugins.toolbar_visible={visible} exceeds cap {cap} for measured dock")
    if "toolbar_inline" not in plugins:
        # Earlier devtools reported a theoretical slot count even when hidden.
        if "toolbar_buttons" in plugins or "toolbar_overflow_buttons" in plugins:
            errors.append("plugins.toolbar_inline missing from measured toolbar snapshot")
        if cap is None and visible > 12:
            errors.append(f"plugins.toolbar_visible={visible} exceeds global cap 12")
        return errors

    inline = plugins["toolbar_inline"]
    if not isinstance(inline, bool):
        return errors + ["plugins.toolbar_inline must be a bool"]
    if inline and snapshot["dock_visible"] is not True:
        errors.append("plugins.toolbar_inline cannot be true with a hidden dock")
    if not inline and visible:
        errors.append("plugins.toolbar_visible must be zero when the toolbar slot is hidden")
    if inline and cap is not None and visible < min(total, cap):
        errors.append(f"plugins.toolbar_visible={visible} below expected inline count {min(total, cap)}")

    bounds = snapshot["bounds"] if isinstance(snapshot["bounds"], dict) else {}
    dock = bounds.get("dock")
    trigger = bounds.get("plugin_overflow")
    has_overflow = inline and total > visible
    if has_overflow and not bounds_within_rect(trigger, dock, tolerance=tolerance):
        errors.append("bounds.plugin_overflow is missing or outside the dock")
    if not has_overflow and trigger is not None:
        errors.append("unexpected bounds.plugin_overflow without inline overflow")

    seen: set[tuple[str, str]] = set()
    for field in ("toolbar_buttons", "toolbar_overflow_buttons"):
        buttons = plugins.get(field)
        if not isinstance(buttons, list):
            errors.append(f"plugins.{field} must be a list of measured buttons")
            continue
        if field == "toolbar_buttons":
            if len(buttons) != visible:
                errors.append(f"measured {len(buttons)} inline buttons, expected toolbar_visible={visible}")
        elif buttons and (not has_overflow or len(buttons) > total - visible):
            errors.append("measured toolbar overflow buttons exceed available overflow")
        for index, button in enumerate(buttons):
            label = f"plugins.{field}[{index}]"
            if not isinstance(button, dict) or not all(
                isinstance(button.get(key), str) and button[key] for key in ("plugin_id", "id", "action_id")
            ):
                errors.append(f"{label} missing button identity")
                continue
            key = (button["plugin_id"], button["id"])
            if key in seen:
                errors.append(f"duplicate toolbar button {key!r}")
            seen.add(key)
            rect = button.get("bounds")
            if not bounds_within_window(rect, snapshot["window"], tolerance=tolerance):
                errors.append(f"{label}.bounds missing or outside window")
            elif field == "toolbar_buttons" and not bounds_within_rect(rect, dock, tolerance=tolerance):
                errors.append(f"{label}.bounds outside dock")
    return errors


def validate_ui_snapshot(
    snapshot: dict[str, Any],
    *,
    expect_empty_state: bool = False,
    expect_dock_visible: bool | None = None,
    expected_theme_id: str | None = None,
    expect_active_plugin_theme_loaded: bool | None = None,
    expected_colors: dict[str, str] | None = None,
    expected_window_frame: str | None = None,
    expected_dock_style: str | None = None,
    expect_directory_open: bool | None = None,
    expect_translucent_dock: bool = False,
    expect_borderless_line: bool = False,
    expected_frameless: bool | None = None,
    expected_titlebar_mode: str | None = None,
    expect_titlebar_hidden: bool | None = None,
    expected_dock_mode: str | None = None,
    expect_hide_dividers: bool | None = None,
    expect_sidebar_entries_visible: bool | None = None,
    expect_viewport_drag_window: bool | None = None,
    expected_dock_margin: float | None = None,
    require_plugins_tab: bool = False,
    min_status_total: int | None = None,
    max_overlay_nodes: int | None = None,
    max_timed_cues: int | None = None,
    bounds_tolerance: float = 0.0,
) -> list[str]:
    """Validate a parsed ``ui_json`` snapshot against Layer 2 geometry, shell & color invariants.

    Returns a list of violation descriptions; an empty list means all assertions passed.
    """
    errors: list[str] = []
    if not isinstance(snapshot, dict):
        return [f"snapshot must be a dict, got {type(snapshot).__name__}"]

    missing = [key for key in REQUIRED_UI_JSON_KEYS if key not in snapshot]
    if missing:
        return [f"snapshot missing required keys: {', '.join(missing)}"]

    # 1. Scalar state fields
    theme_id = snapshot["theme_id"]
    if not isinstance(theme_id, str) or not theme_id.strip():
        errors.append(f"theme_id must be a non-empty string, got {theme_id!r}")
    elif expected_theme_id is not None and theme_id != expected_theme_id:
        errors.append(f"expected theme_id={expected_theme_id!r}, got {theme_id!r}")

    window_frame = snapshot["window_frame"]
    if window_frame not in WINDOW_FRAMES:
        errors.append(f"invalid window_frame={window_frame!r}; expected one of {WINDOW_FRAMES}")
    elif expected_window_frame is not None and window_frame != expected_window_frame:
        errors.append(f"expected window_frame={expected_window_frame!r}, got {window_frame!r}")

    dock_style = snapshot["dock_style"]
    if dock_style not in DOCK_STYLES:
        errors.append(f"invalid dock_style={dock_style!r}; expected one of {DOCK_STYLES}")
    elif expected_dock_style is not None and dock_style != expected_dock_style:
        errors.append(f"expected dock_style={expected_dock_style!r}, got {dock_style!r}")

    for bool_key in (
        "active_plugin_theme_loaded",
        "directory_open",
        "dock_visible",
        "chrome_visible",
        "consent_open",
    ):
        if not isinstance(snapshot[bool_key], bool):
            errors.append(f"{bool_key} must be a bool, got {snapshot[bool_key]!r}")

    if (
        expect_active_plugin_theme_loaded is not None
        and snapshot["active_plugin_theme_loaded"] is not expect_active_plugin_theme_loaded
    ):
        errors.append(
            f"expected active_plugin_theme_loaded={expect_active_plugin_theme_loaded!r}, "
            f"got {snapshot['active_plugin_theme_loaded']!r}"
        )

    installed_plugins = snapshot["installed_plugins"]
    if not isinstance(installed_plugins, list) or not all(
        isinstance(pid, str) and bool(pid.strip()) for pid in installed_plugins
    ):
        errors.append(f"installed_plugins must be a list of non-empty strings, got {installed_plugins!r}")

    if not _is_non_negative_int(snapshot["renders"]):
        errors.append(f"renders must be a non-negative int, got {snapshot['renders']!r}")

    sidebar_tabs = snapshot["sidebar_tabs"]
    if not isinstance(sidebar_tabs, list) or not all(isinstance(t, str) for t in sidebar_tabs):
        errors.append(f"sidebar_tabs must be a list of strings, got {sidebar_tabs!r}")
    elif require_plugins_tab and "browse" not in sidebar_tabs:
        errors.append(f"expected 'browse' page (plugins live there) in sidebar_tabs, got {sidebar_tabs!r}")

    if expect_empty_state:
        if expect_directory_open is None and snapshot["directory_open"] is not False:
            errors.append(f"empty state expected directory_open=False, got {snapshot['directory_open']!r}")
        if expect_dock_visible is None:
            expect_dock_visible = False

    if expect_directory_open is not None and snapshot["directory_open"] is not expect_directory_open:
        errors.append(
            f"expected directory_open={expect_directory_open!r}, got {snapshot['directory_open']!r}"
        )

    if expect_dock_visible is not None and snapshot["dock_visible"] is not expect_dock_visible:
        errors.append(f"expected dock_visible={expect_dock_visible!r}, got {snapshot['dock_visible']!r}")

    # 1b. Shell layout probes (`ui_json.shell.*`)
    shell = snapshot["shell"]
    titlebar_hidden = False
    sidebar_entries_visible = False
    if not isinstance(shell, dict):
        errors.append(f"shell must be a dict, got {type(shell).__name__}")
    else:
        missing_shell = [key for key in REQUIRED_SHELL_KEYS if key not in shell]
        if missing_shell:
            errors.append(f"shell missing required keys: {', '.join(missing_shell)}")
        else:
            for bkey in (
                "frameless",
                "titlebar_hidden",
                "titlebar_visible",
                "hide_dividers",
                "sidebar_entries_visible",
                "viewport_drag_window",
            ):
                if not isinstance(shell[bkey], bool):
                    errors.append(f"shell.{bkey} must be a bool, got {shell[bkey]!r}")

            if shell["titlebar_mode"] not in TITLEBAR_MODES:
                errors.append(f"invalid shell.titlebar_mode={shell['titlebar_mode']!r}")
            if shell["dock_mode"] not in DOCK_MODES:
                errors.append(f"invalid shell.dock_mode={shell['dock_mode']!r}")
            if (
                isinstance(shell["titlebar_hidden"], bool)
                and isinstance(shell["titlebar_visible"], bool)
                and shell["titlebar_hidden"] == shell["titlebar_visible"]
            ):
                errors.append(
                    f"shell.titlebar_hidden={shell['titlebar_hidden']!r} contradicts "
                    f"shell.titlebar_visible={shell['titlebar_visible']!r}"
                )
            if isinstance(shell["frameless"], bool) and window_frame in WINDOW_FRAMES:
                if shell["frameless"] != (window_frame == "frameless"):
                    errors.append(
                        f"shell.frameless={shell['frameless']!r} disagrees with window_frame={window_frame!r}"
                    )
            if not _is_real_number(shell["effective_sidebar_width"]) or shell["effective_sidebar_width"] <= 0.0:
                errors.append(
                    f"shell.effective_sidebar_width must be positive finite, got {shell['effective_sidebar_width']!r}"
                )
            for opt_num in ("floating_dock_max_width", "dock_margin"):
                val = shell[opt_num]
                if val is not None and (not _is_real_number(val) or float(val) < 0.0):
                    errors.append(f"shell.{opt_num} must be null or non-negative finite, got {val!r}")

            titlebar_hidden = shell["titlebar_hidden"] is True
            sidebar_entries_visible = shell["sidebar_entries_visible"] is True

            if expected_frameless is not None and shell["frameless"] is not expected_frameless:
                errors.append(f"expected shell.frameless={expected_frameless!r}, got {shell['frameless']!r}")
            if expected_titlebar_mode is not None and shell["titlebar_mode"] != expected_titlebar_mode:
                errors.append(
                    f"expected shell.titlebar_mode={expected_titlebar_mode!r}, got {shell['titlebar_mode']!r}"
                )
            if expect_titlebar_hidden is not None and shell["titlebar_hidden"] is not expect_titlebar_hidden:
                errors.append(
                    f"expected shell.titlebar_hidden={expect_titlebar_hidden!r}, got {shell['titlebar_hidden']!r}"
                )
            if expected_dock_mode is not None and shell["dock_mode"] != expected_dock_mode:
                errors.append(
                    f"expected shell.dock_mode={expected_dock_mode!r}, got {shell['dock_mode']!r}"
                )
            if expect_hide_dividers is not None and shell["hide_dividers"] is not expect_hide_dividers:
                errors.append(
                    f"expected shell.hide_dividers={expect_hide_dividers!r}, got {shell['hide_dividers']!r}"
                )
            if (
                expect_sidebar_entries_visible is not None
                and shell["sidebar_entries_visible"] is not expect_sidebar_entries_visible
            ):
                errors.append(
                    f"expected shell.sidebar_entries_visible={expect_sidebar_entries_visible!r}, "
                    f"got {shell['sidebar_entries_visible']!r}"
                )
            if (
                expect_viewport_drag_window is not None
                and shell["viewport_drag_window"] is not expect_viewport_drag_window
            ):
                errors.append(
                    f"expected shell.viewport_drag_window={expect_viewport_drag_window!r}, "
                    f"got {shell['viewport_drag_window']!r}"
                )
            if expected_dock_margin is not None:
                actual_margin = shell["dock_margin"]
                if not _is_real_number(actual_margin) or abs(float(actual_margin) - expected_dock_margin) > 0.01:
                    errors.append(
                        f"expected shell.dock_margin={expected_dock_margin!r}, got {actual_margin!r}"
                    )

    # 2. Window & bounds geometry invariants
    window_size: tuple[float, float] | None = None
    try:
        window_size = normalize_window_size(snapshot["window"])
    except ValueError as exc:
        errors.append(f"invalid window size: {exc}")

    bounds = snapshot["bounds"]
    if not isinstance(bounds, dict):
        errors.append(f"bounds must be a dict, got {type(bounds).__name__}")
    else:
        settings_rect = bounds.get("settings")
        sidebar_rect = bounds.get("sidebar_toggle")
        dock_rect = bounds.get("dock")
        more_rect = bounds.get("more_menu")
        app_menu_rect = bounds.get("app_menu")

        titlebar_mode = shell.get("titlebar_mode") if isinstance(shell, dict) else None
        settings_required = (not titlebar_hidden) or sidebar_entries_visible
        sidebar_toggle_required = (not titlebar_hidden) or (
            titlebar_mode == "hidden" and snapshot["dock_visible"] is True
        )

        if settings_rect is None:
            if settings_required:
                errors.append("bounds.settings must be non-null")
        elif window_size is not None and not bounds_within_window(
            settings_rect, window_size, tolerance=bounds_tolerance
        ):
            errors.append(
                f"bounds.settings {settings_rect!r} is non-positive or outside window {window_size!r}"
            )

        if sidebar_rect is None:
            if sidebar_toggle_required:
                errors.append("bounds.sidebar_toggle must be non-null")
        elif window_size is not None and not bounds_within_window(
            sidebar_rect, window_size, tolerance=bounds_tolerance
        ):
            errors.append(
                f"bounds.sidebar_toggle {sidebar_rect!r} is non-positive or outside window {window_size!r}"
            )

        if settings_rect is not None and sidebar_rect is not None:
            if bounds_overlap(settings_rect, sidebar_rect):
                errors.append(
                    f"bounds.settings {settings_rect!r} overlaps bounds.sidebar_toggle {sidebar_rect!r}"
                )

        if expect_empty_state or snapshot["dock_visible"] is False:
            if dock_rect is not None:
                errors.append(f"bounds.dock must be null when dock is hidden/empty, got {dock_rect!r}")
        elif snapshot["dock_visible"] is True:
            if dock_rect is None:
                errors.append("bounds.dock must be non-null when dock_visible is True")
            elif window_size is not None and not bounds_within_window(
                dock_rect, window_size, tolerance=bounds_tolerance
            ):
                errors.append(f"bounds.dock {dock_rect!r} outside window {window_size!r}")

        if dock_rect is not None:
            if settings_rect is not None and bounds_overlap(settings_rect, dock_rect):
                errors.append(f"bounds.settings {settings_rect!r} overlaps bounds.dock {dock_rect!r}")
            # When the titlebar is visible, sidebar_toggle lives in the titlebar and must stay disjoint
            # from the dock. When the titlebar is hidden (Minimal), sidebar_toggle is hosted inside the dock.
            if not titlebar_hidden and sidebar_rect is not None and bounds_overlap(sidebar_rect, dock_rect):
                errors.append(
                    f"bounds.sidebar_toggle {sidebar_rect!r} overlaps bounds.dock {dock_rect!r}"
                )

        if more_rect is not None:
            if window_size is not None and not bounds_within_window(
                more_rect, window_size, tolerance=bounds_tolerance
            ):
                errors.append(f"bounds.more_menu {more_rect!r} outside window {window_size!r}")
            if dock_rect is not None and not bounds_within_rect(
                more_rect, dock_rect, tolerance=bounds_tolerance
            ):
                errors.append(
                    f"bounds.more_menu {more_rect!r} lies outside bounds.dock {dock_rect!r}"
                )
            if settings_rect is not None and bounds_overlap(settings_rect, more_rect):
                errors.append(
                    f"bounds.settings {settings_rect!r} overlaps bounds.more_menu {more_rect!r}"
                )
            if sidebar_rect is not None and bounds_overlap(sidebar_rect, more_rect):
                errors.append(
                    f"bounds.sidebar_toggle {sidebar_rect!r} overlaps bounds.more_menu {more_rect!r}"
                )

        if app_menu_rect is not None:
            if window_size is not None and not bounds_within_window(
                app_menu_rect, window_size, tolerance=bounds_tolerance
            ):
                errors.append(f"bounds.app_menu {app_menu_rect!r} outside window {window_size!r}")

    # 3. Color guardrails (danger red hue, contrast, luminance monotonicity, dock translucency)
    colors = snapshot["colors"]
    if not isinstance(colors, dict):
        errors.append(f"colors must be a dict, got {type(colors).__name__}")
    else:
        parsed_colors: dict[str, tuple[float, float, float, float]] = {}
        for key in REQUIRED_COLOR_KEYS:
            if key not in colors:
                errors.append(f"colors missing required key {key!r}")
                continue
            try:
                parsed_colors[key] = hex_to_rgba(colors[key])
            except ValueError as exc:
                errors.append(f"invalid colors.{key}: {exc}")

        if "danger" in parsed_colors:
            danger = parsed_colors["danger"]
            if not is_red_hue(danger):
                errors.append(
                    f"colors.danger {colors['danger']!r} lost red hue (rgba={danger!r}; expected r > g and r > b)"
                )

        if "accent" in parsed_colors and parsed_colors["accent"][3] < 0.9:
            errors.append(
                f"colors.accent {colors['accent']!r} alpha too low ({parsed_colors['accent'][3]:.2f})"
            )

        if {"window_bg", "text", "text_dim"}.issubset(parsed_colors):
            errors.extend(check_luminance_monotonicity(colors))
            bg = parsed_colors["window_bg"]
            cr_text = contrast_ratio(parsed_colors["text"], bg)
            cr_dim = contrast_ratio(parsed_colors["text_dim"], bg)
            if cr_text < MIN_TEXT_CONTRAST:
                errors.append(
                    f"text/window_bg contrast {cr_text:.2f} < {MIN_TEXT_CONTRAST:.1f} "
                    f"({colors['text']} on {colors['window_bg']})"
                )
            if cr_dim < MIN_DIM_TEXT_CONTRAST:
                errors.append(
                    f"text_dim/window_bg contrast {cr_dim:.2f} < {MIN_DIM_TEXT_CONTRAST:.1f} "
                    f"({colors['text_dim']} on {colors['window_bg']})"
                )
            if "danger" in parsed_colors:
                cr_danger = contrast_ratio(parsed_colors["danger"], bg)
                if cr_danger < MIN_DANGER_CONTRAST:
                    errors.append(
                        f"danger/window_bg contrast {cr_danger:.2f} < {MIN_DANGER_CONTRAST:.1f} "
                        f"({colors['danger']} on {colors['window_bg']})"
                    )

        if expect_translucent_dock and "dock_bg" in parsed_colors:
            dock_alpha = parsed_colors["dock_bg"][3]
            if not (MIN_TRANSLUCENT_ALPHA <= dock_alpha < MAX_TRANSLUCENT_ALPHA):
                errors.append(
                    f"expected translucent dock_bg alpha in [{MIN_TRANSLUCENT_ALPHA}, {MAX_TRANSLUCENT_ALPHA}), "
                    f"got {dock_alpha:.3f} ({colors['dock_bg']!r})"
                )

        if expect_borderless_line:
            line_raw = colors.get("line")
            if line_raw is None:
                errors.append("expected transparent colors.line for borderless theme, got missing key")
            else:
                try:
                    line_alpha = hex_to_rgba(line_raw)[3]
                except ValueError as exc:
                    errors.append(f"invalid colors.line: {exc}")
                else:
                    if line_alpha > 0.01:
                        errors.append(
                            f"expected transparent borderless colors.line alpha == 0.0, got {line_alpha:.3f} ({line_raw!r})"
                        )

        if expected_colors:
            errors.extend(check_expected_colors(colors, expected_colors))

    # 4. Plugin UI slot counts & overlay recovery caps
    plugins = snapshot["plugins"]
    if not isinstance(plugins, dict):
        errors.append(f"plugins must be a dict, got {type(plugins).__name__}")
    else:
        for key in REQUIRED_PLUGIN_KEYS:
            if key not in plugins:
                errors.append(f"plugins missing required key {key!r}")
            elif not _is_non_negative_int(plugins[key]):
                errors.append(f"plugins.{key} must be a non-negative int, got {plugins[key]!r}")
        if (
            _is_non_negative_int(plugins.get("toolbar_visible"))
            and _is_non_negative_int(plugins.get("toolbar_total"))
        ):
            errors.extend(_validate_toolbar(snapshot, bounds_tolerance))
        if (
            min_status_total is not None
            and _is_non_negative_int(plugins.get("status_total"))
            and plugins["status_total"] < min_status_total
        ):
            errors.append(
                f"plugins.status_total={plugins['status_total']} < expected minimum {min_status_total}"
            )
        if (
            max_overlay_nodes is not None
            and _is_non_negative_int(plugins.get("overlay_nodes"))
            and plugins["overlay_nodes"] > max_overlay_nodes
        ):
            errors.append(
                f"plugins.overlay_nodes={plugins['overlay_nodes']} exceeds expected maximum {max_overlay_nodes}"
            )
        if (
            max_timed_cues is not None
            and _is_non_negative_int(plugins.get("timed_cues"))
            and plugins["timed_cues"] > max_timed_cues
        ):
            errors.append(
                f"plugins.timed_cues={plugins['timed_cues']} exceeds expected maximum {max_timed_cues}"
            )

    return errors


def validate_reset_appearance_recovery(
    before_snapshot: dict[str, Any] | None,
    after_snapshot: dict[str, Any],
    *,
    bounds_tolerance: float = 0.0,
) -> list[str]:
    """Validate that ``ResetAppearance`` restores graphite/standard chrome AND clears all overlays."""
    errors = validate_ui_snapshot(
        after_snapshot,
        expect_dock_visible=True,
        expected_theme_id="graphite",
        expect_active_plugin_theme_loaded=False,
        expected_window_frame="standard",
        expected_dock_style="standard",
        expected_frameless=False,
        expected_titlebar_mode="docked",
        expect_titlebar_hidden=False,
        expected_dock_mode="bottom_hover",
        expect_hide_dividers=False,
        expect_viewport_drag_window=False,
        max_overlay_nodes=0,
        max_timed_cues=0,
        bounds_tolerance=bounds_tolerance,
    )
    if before_snapshot is not None:
        before_plugins = before_snapshot.get("plugins")
        after_plugins = after_snapshot.get("plugins")
        if isinstance(before_plugins, dict) and isinstance(after_plugins, dict):
            if (
                _is_non_negative_int(before_plugins.get("overlay_nodes"))
                and before_plugins["overlay_nodes"] > 0
                and after_plugins.get("overlay_nodes") != 0
            ):
                errors.append(
                    f"ResetAppearance failed to clear active overlay nodes "
                    f"({before_plugins['overlay_nodes']} -> {after_plugins.get('overlay_nodes')!r})"
                )
            if (
                _is_non_negative_int(before_plugins.get("timed_cues"))
                and before_plugins["timed_cues"] > 0
                and after_plugins.get("timed_cues") != 0
            ):
                errors.append(
                    f"ResetAppearance failed to clear active timed overlay cues "
                    f"({before_plugins['timed_cues']} -> {after_plugins.get('timed_cues')!r})"
                )
    return errors


def validate_hidden_panel_render_delta(
    before_snapshot: dict[str, Any],
    after_snapshot: dict[str, Any],
    *,
    max_delta: int = 0,
) -> list[str]:
    """Assert that a hidden plugin sidebar causes no redraw storm over an idle window."""
    errors: list[str] = []
    if before_snapshot.get("directory_open") is not False:
        errors.append(
            f"before_snapshot expected directory_open=False, got {before_snapshot.get('directory_open')!r}"
        )
    if after_snapshot.get("directory_open") is not False:
        errors.append(
            f"after_snapshot expected directory_open=False, got {after_snapshot.get('directory_open')!r}"
        )
    before_renders = before_snapshot.get("renders")
    after_renders = after_snapshot.get("renders")
    if not _is_non_negative_int(before_renders):
        errors.append(f"invalid before renders count: {before_renders!r}")
    if not _is_non_negative_int(after_renders):
        errors.append(f"invalid after renders count: {after_renders!r}")
    if errors:
        return errors
    delta = after_renders - before_renders
    if delta < 0:
        errors.append(f"renders counter decreased from {before_renders} to {after_renders}")
    elif delta > max_delta:
        errors.append(
            f"hidden-panel redraw storm detected: renders increased by {delta} "
            f"({before_renders} -> {after_renders}, max allowed {max_delta})"
        )
    return errors


# ---------------------------------------------------------------------------
# Pure-Python synthetic PNG writer & PNG/BMP snapshot decoder + pixel diff
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class ImageBuffer:
    width: int
    height: int
    rgb: bytes

    def __post_init__(self) -> None:
        expected = self.width * self.height * 3
        if self.width <= 0 or self.height <= 0 or len(self.rgb) != expected:
            raise ValueError(
                f"invalid ImageBuffer {self.width}x{self.height} with {len(self.rgb)} bytes"
            )


def _png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type)
    crc = zlib.crc32(data, crc) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)


def encode_rgb_png(width: int, height: int, rgb: bytes) -> bytes:
    """Encode an 8-bit RGB pixel buffer into a valid PNG byte stream."""
    if width <= 0 or height <= 0 or len(rgb) != width * height * 3:
        raise ValueError(f"invalid RGB buffer dimensions {width}x{height}")
    stride = width * 3
    rows = bytearray()
    for y in range(height):
        rows.append(0)  # Filter type 0 (None)
        start = y * stride
        rows.extend(rgb[start : start + stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(bytes(rows), level=6)
    return (
        _PNG_SIGNATURE
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", idat)
        + _png_chunk(b"IEND", b"")
    )


def write_synthetic_test_png(path: Path, width: int = 640, height: int = 360) -> Path:
    """Generate a deterministic local 4-bar test card PNG so playback chrome activates."""
    palette = (
        (36, 40, 48),
        (56, 118, 184),
        (214, 148, 52),
        (52, 168, 124),
    )
    row = bytearray(width * 3)
    for x in range(width):
        color = palette[min(len(palette) - 1, (x * len(palette)) // width)]
        offset = x * 3
        row[offset] = color[0]
        row[offset + 1] = color[1]
        row[offset + 2] = color[2]
    rgb = bytes(row) * height
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(encode_rgb_png(width, height, rgb))
    return path


def _paeth_predictor(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png(data: bytes) -> ImageBuffer:
    """Decode an uncompressed/filtered 8-bit non-interlaced PNG (Gray/RGB/GA/RGBA) to RGB."""
    if not data.startswith(_PNG_SIGNATURE):
        raise ValueError("data is not a valid PNG (missing signature)")
    pos = len(_PNG_SIGNATURE)
    width = height = bit_depth = color_type = compression = filter_method = interlace = -1
    idat_parts: list[bytes] = []
    saw_ihdr = False
    while pos + 8 <= len(data):
        length, chunk_type = struct.unpack(">I4s", data[pos : pos + 8])
        pos += 8
        if pos + length + 4 > len(data):
            raise ValueError(f"truncated PNG chunk {chunk_type!r}")
        payload = data[pos : pos + length]
        pos += length + 4  # skip CRC
        if chunk_type == b"IHDR":
            if length != 13:
                raise ValueError(f"invalid IHDR length {length}")
            width, height, bit_depth, color_type, compression, filter_method, interlace = (
                struct.unpack(">IIBBBBB", payload)
            )
            saw_ihdr = True
        elif chunk_type == b"IDAT":
            idat_parts.append(payload)
        elif chunk_type == b"IEND":
            break
    if not saw_ihdr or width <= 0 or height <= 0:
        raise ValueError("PNG missing valid IHDR chunk")
    if bit_depth != 8 or compression != 0 or filter_method != 0 or interlace != 0:
        raise ValueError(
            f"unsupported PNG mode: bit_depth={bit_depth}, color_type={color_type}, interlace={interlace}"
        )
    channels_by_type = {0: 1, 2: 3, 4: 2, 6: 4}
    if color_type not in channels_by_type:
        raise ValueError(f"unsupported PNG color_type={color_type}")
    bpp = channels_by_type[color_type]
    row_bytes = width * bpp
    raw = zlib.decompress(b"".join(idat_parts))
    expected_raw = height * (1 + row_bytes)
    if len(raw) < expected_raw:
        raise ValueError(f"PNG IDAT truncated: got {len(raw)} bytes, expected {expected_raw}")

    prev = bytearray(row_bytes)
    rgb = bytearray(width * height * 3)
    src = 0
    dst = 0
    for _ in range(height):
        ftype = raw[src]
        src += 1
        line = bytearray(raw[src : src + row_bytes])
        src += row_bytes
        if ftype == 0:
            pass
        elif ftype == 1:
            for i in range(bpp, row_bytes):
                line[i] = (line[i] + line[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(row_bytes):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(row_bytes):
                left = line[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(row_bytes):
                left = line[i - bpp] if i >= bpp else 0
                up = prev[i]
                up_left = prev[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + _paeth_predictor(left, up, up_left)) & 0xFF
        else:
            raise ValueError(f"unsupported PNG filter type {ftype}")

        if color_type == 2:
            rgb[dst : dst + row_bytes] = line
            dst += row_bytes
        elif color_type == 6:
            end = dst + width * 3
            rgb[dst:end:3] = line[0:row_bytes:4]
            rgb[dst + 1 : end : 3] = line[1:row_bytes:4]
            rgb[dst + 2 : end : 3] = line[2:row_bytes:4]
            dst = end
        elif color_type == 0:
            end = dst + width * 3
            rgb[dst:end:3] = line
            rgb[dst + 1 : end : 3] = line
            rgb[dst + 2 : end : 3] = line
            dst = end
        elif color_type == 4:
            end = dst + width * 3
            gray = line[0:row_bytes:2]
            rgb[dst:end:3] = gray
            rgb[dst + 1 : end : 3] = gray
            rgb[dst + 2 : end : 3] = gray
            dst = end
        prev = line
    return ImageBuffer(width=width, height=height, rgb=bytes(rgb))


def decode_bmp(data: bytes) -> ImageBuffer:
    """Decode an uncompressed 24-bit or 32-bit BMP (top-down or bottom-up) to RGB."""
    if len(data) < 54 or data[:2] != b"BM":
        raise ValueError("data is not a valid BMP")
    pixel_offset = struct.unpack_from("<I", data, 10)[0]
    dib_size = struct.unpack_from("<I", data, 14)[0]
    if dib_size < 40:
        raise ValueError(f"unsupported BMP DIB header size {dib_size}")
    width, raw_height = struct.unpack_from("<ii", data, 18)
    planes, bpp = struct.unpack_from("<HH", data, 26)
    compression = struct.unpack_from("<I", data, 30)[0]
    if width <= 0 or raw_height == 0 or planes != 1:
        raise ValueError(f"invalid BMP geometry {width}x{raw_height}, planes={planes}")
    if bpp not in (24, 32):
        raise ValueError(f"unsupported BMP bit depth {bpp}; expected 24 or 32")
    if compression not in (0, 3):
        raise ValueError(f"unsupported BMP compression {compression}")
    height = abs(raw_height)
    top_down = raw_height < 0
    bytes_per_px = bpp // 8
    row_stride = ((width * bytes_per_px) + 3) & ~3
    if pixel_offset + row_stride * height > len(data):
        raise ValueError("truncated BMP pixel buffer")

    rgb = bytearray(width * height * 3)
    row_rgb = width * 3
    row_payload = width * bytes_per_px
    for y in range(height):
        src_row = y if top_down else (height - 1 - y)
        row_start = pixel_offset + src_row * row_stride
        row = data[row_start : row_start + row_payload]
        dst = y * row_rgb
        end = dst + row_rgb
        rgb[dst:end:3] = row[2::bytes_per_px]
        rgb[dst + 1 : end : 3] = row[1::bytes_per_px]
        rgb[dst + 2 : end : 3] = row[0::bytes_per_px]
    return ImageBuffer(width=width, height=height, rgb=bytes(rgb))


def load_image_rgb(path: Path) -> ImageBuffer:
    """Load a PNG or BMP screenshot into an ``ImageBuffer`` (stdlib-only with optional Pillow fast path)."""
    raw = Path(path).read_bytes()
    if raw[:2] == b"BM":
        return decode_bmp(raw)
    if raw.startswith(_PNG_SIGNATURE):
        try:
            from PIL import Image  # type: ignore[import-not-found]
        except ImportError:
            return decode_png(raw)
        with Image.open(path) as img:
            converted = img.convert("RGB")
            return ImageBuffer(
                width=converted.width,
                height=converted.height,
                rgb=converted.tobytes(),
            )
    raise ValueError(f"unsupported snapshot format for {path} (expected PNG or BMP)")


def image_mean_abs_diff(
    img_a: ImageBuffer,
    img_b: ImageBuffer,
    *,
    stride: int | None = None,
) -> float:
    """Compute mean absolute per-channel RGB difference in ``[0, 255]`` between two images."""
    if img_a.width != img_b.width or img_a.height != img_b.height:
        raise ValueError(
            f"image dimension mismatch: {img_a.width}x{img_a.height} vs {img_b.width}x{img_b.height}"
        )
    pixel_count = img_a.width * img_a.height
    if stride is None:
        stride = 4 if pixel_count > 1_000_000 else 1
    if stride <= 0:
        raise ValueError(f"stride must be positive, got {stride}")
    buf_a = img_a.rgb
    buf_b = img_b.rgb
    if buf_a == buf_b:
        return 0.0
    if stride == 1:
        total_diff = sum(map(abs, map(int.__sub__, buf_a, buf_b)))
        return total_diff / len(buf_a) if buf_a else 0.0
    step = stride * 3
    r_a, r_b = buf_a[0::step], buf_b[0::step]
    g_a, g_b = buf_a[1::step], buf_b[1::step]
    b_a, b_b = buf_a[2::step], buf_b[2::step]
    total_diff = (
        sum(map(abs, map(int.__sub__, r_a, r_b)))
        + sum(map(abs, map(int.__sub__, g_a, g_b)))
        + sum(map(abs, map(int.__sub__, b_a, b_b)))
    )
    sampled_channels = len(r_a) * 3
    return total_diff / sampled_channels if sampled_channels else 0.0


def verify_visual_recovery(
    baseline: ImageBuffer,
    restored: ImageBuffer,
    *,
    changed_sample: ImageBuffer | None = None,
    max_mean_diff: float = 8.0,
    min_change_diff: float = 12.0,
    stride: int | None = None,
) -> tuple[list[str], dict[str, float]]:
    """Verify visual recovery after ``reset_appearance`` using snapshot pixel diffs."""
    errors: list[str] = []
    metrics: dict[str, float] = {}
    try:
        recovery_diff = image_mean_abs_diff(baseline, restored, stride=stride)
    except ValueError as exc:
        return [f"baseline vs restored comparison failed: {exc}"], metrics
    metrics["baseline_vs_restored_mad"] = round(recovery_diff, 3)
    if recovery_diff > max_mean_diff:
        errors.append(
            f"visual recovery mismatch: baseline vs restored mean abs diff {recovery_diff:.2f} > {max_mean_diff:.2f}"
        )
    if changed_sample is not None:
        try:
            change_diff = image_mean_abs_diff(baseline, changed_sample, stride=stride)
        except ValueError as exc:
            errors.append(f"baseline vs changed comparison failed: {exc}")
        else:
            metrics["baseline_vs_changed_mad"] = round(change_diff, 3)
            if change_diff < min_change_diff:
                errors.append(
                    f"theme switch snapshot did not visibly change: mean abs diff {change_diff:.2f} < {min_change_diff:.2f}"
                )
    return errors, metrics


# ---------------------------------------------------------------------------
# Path & plugin discovery helpers
# ---------------------------------------------------------------------------


def normalized_media_path(path: str | os.PathLike[str]) -> str:
    """Normalize a media file path for cross-platform comparison with mpv ``path``."""
    text = os.path.normcase(os.path.normpath(os.fspath(path)))
    if sys.platform == "darwin" and os.path.isabs(text):
        return os.path.realpath(text)
    if os.name == "nt":
        if text.startswith("\\\\?\\unc\\"):
            text = "\\\\" + text[8:]
        elif text.startswith("\\\\?\\"):
            text = text[4:]
    return text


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
    """Compute expected ``ui_json.shell.*`` probe values matching ``EffectiveShellConfig::resolve``."""
    frameless = window_frame == "frameless"
    contract: dict[str, Any] = {
        "frameless": frameless,
        "titlebar_mode": "hidden" if frameless else "docked",
        "titlebar_hidden": frameless,
        "dock_mode": "floating_auto_hide" if dock_style == "floating" else "bottom_hover",
        "hide_dividers": frameless,
        "viewport_drag_window": frameless,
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
        native_photos: bool | None = False,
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
                "IRIS_PLUGINS",
                "IRIS_KEYMAP",
                "IRIS_PRESETS",
                "IRIS_EVENTS_LOG",
                "GPUI_DISABLE_DIRECT_COMPOSITION",
            ):
                env.pop(stale_var, None)
            # Baselines explicitly select the backend. None exercises the
            # platform default without inheriting an override from the shell.
            if native_photos is None:
                env.pop("IRIS_NATIVE_PHOTOS", None)
            else:
                env["IRIS_NATIVE_PHOTOS"] = "1" if native_photos else "0"
            self.launch_started_ns = time.perf_counter_ns()
            self.proc = subprocess.Popen(
                [str(self.binary)],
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
        self.wait_for("[iris/control] move ")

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

    def set_chrome_style(self, style: str, settle_s: float = 0.12) -> tuple[bool, str]:
        self.send(f"set_chrome_style {style}")
        _, line = self.wait_for("[iris/control] set_chrome_style")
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

    def open_and_wait(self, media_path: Path, timeout: float | None = None) -> float:
        deadline = time.perf_counter() + (self.timeout if timeout is None else timeout)
        t0 = time.perf_counter()
        self.send(f"open {media_path}")
        wanted = normalized_media_path(media_path)
        while time.perf_counter() < deadline:
            current = self.get_prop("path")
            if current is not None and normalized_media_path(current) == wanted:
                vw = self.get_prop("video-params/w")
                if vw is not None:
                    return time.perf_counter() - t0
            time.sleep(0.05)
        raise TimeoutError(f"media failed to load within timeout: {media_path}")

    def _safe_ui_summary(self) -> str:
        try:
            self.send("ui")
            _, line = self.wait_for("[iris/control] ui ", timeout=min(self.timeout, 1.5))
            return line
        except Exception as exc:  # noqa: BLE001
            return f"<unavailable: {exc}>"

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

    def close(self) -> None:
        try:
            if self.proc is not None and self.proc.poll() is None:
                try:
                    if self.control is not None:
                        self.send("quit")
                        self.proc.wait(timeout=5)
                    else:
                        self.proc.kill()
                        self.proc.wait(timeout=5)
                except (OSError, subprocess.TimeoutExpired):
                    self.proc.kill()
                    self.proc.wait(timeout=5)
        finally:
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

    def __enter__(self) -> IrisHarnessSession:
        return self

    def __exit__(self, exc_type: object, *_: object) -> None:
        self.close()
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
        if sys.platform == "darwin":
            iris.send("focus-window 0")
            iris.wait_for("[iris/control] focus-window 0 ok")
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
        initial_snap = iris.query_ui_json()
        win_info = initial_snap.get("window") if isinstance(initial_snap, dict) else None
        init_w = (
            float(win_info["w"])
            if isinstance(win_info, dict) and isinstance(win_info.get("w"), (int, float))
            else 1280.0
        )
        init_h = (
            float(win_info["h"])
            if isinstance(win_info, dict) and isinstance(win_info.get("h"), (int, float))
            else 800.0
        )
        cx_init = max(20.0, init_w / 2.0)
        cy_init = max(20.0, init_h - 10.0)
        iris.move_mouse(max(20.0, cx_init - 12.0), cy_init)
        iris.move_mouse(cx_init, cy_init)
        if settle_s > 0:
            time.sleep(settle_s)
        playback_snap = iris.query_ui_json()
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
            iris.move_mouse(baseline_w / 2 - 12, baseline_h - 10)
            iris.move_mouse(baseline_w / 2, baseline_h - 10)
            deadline = time.perf_counter() + args.timeout
            while time.perf_counter() < deadline:
                snap = iris.query_ui_json()
                if snap["dock_visible"] and snap["bounds"]["dock"] is not None:
                    return iris.snap(path)
                time.sleep(0.05)
            return False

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
                    ok_frame, reply_frame = iris.set_window_frame(frame, settle_s=0.0)
                    ok_dock, reply_dock = iris.set_dock_style(dock_style, settle_s=settle_s)
                    cell_errors: list[str] = []
                    if not ok_frame:
                        cell_errors.append(f"set_window_frame {frame!r} rejected: {reply_frame}")
                    if not ok_dock:
                        cell_errors.append(f"set_dock_style {dock_style!r} rejected: {reply_dock}")
                    # Wake bottom-hover / floating dock inside the bottom reveal zone with >2px travel.
                    # Frame changes may fit a video to its aspect ratio, and the OS
                    # may clamp the requested size to the visible desktop.
                    win_w, win_h = normalize_window_size(iris.query_ui_json()["window"])
                    cx = max(20.0, win_w / 2.0)
                    cy_bot = max(20.0, win_h - 10.0)
                    iris.move_mouse(max(20.0, cx - 12.0), cy_bot)
                    iris.move_mouse(cx, cy_bot)
                    if settle_s > 0:
                        time.sleep(settle_s)
                    snap = iris.query_ui_json()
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
                            expect_titlebar_hidden=shell_expect["titlebar_hidden"],
                            expected_dock_mode=shell_expect["dock_mode"],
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

        # Stage 4b: Frameless / slate-minimal hidden-titlebar & sidebar fallback entry strip probe.
        iris.resize(1440, 900, settle_s=resize_settle_s)
        slate_loaded = any(spec.plugin_id == "example.slate-minimal" for spec in loaded_example_themes)
        minimal_theme = "example.slate-minimal" if slate_loaded else "graphite"
        minimal_expected_colors = example_theme_colors.get(minimal_theme)
        minimal_errors: list[str] = []
        _select_theme_with_retry(
            iris,
            minimal_theme,
            timeout=args.timeout,
            settle_s=settle_s,
            expect_plugin_theme=slate_loaded,
            expected_colors=minimal_expected_colors,
        )
        iris.set_window_frame("frameless", settle_s=0.0)
        iris.set_dock_style("standard", settle_s=settle_s)
        win_w, win_h = normalize_window_size(iris.query_ui_json()["window"])
        iris.move_mouse(win_w / 2 - 12, win_h - 10)
        iris.move_mouse(win_w / 2, win_h - 10)
        if settle_s > 0:
            time.sleep(settle_s)
        minimal_closed = iris.query_ui_json()
        if minimal_closed.get("directory_open") is True:
            iris.send_key("tab")
            if settle_s > 0:
                time.sleep(settle_s)
            iris.move_mouse(win_w / 2 - 12, win_h - 10)
            iris.move_mouse(win_w / 2, win_h - 10)
            minimal_closed = iris.query_ui_json()
        minimal_contract = expected_shell_contract(minimal_theme, "frameless", "standard")
        minimal_errors.extend(
            validate_ui_snapshot(
                minimal_closed,
                expect_dock_visible=True,
                expect_directory_open=False,
                expected_theme_id=minimal_theme,
                expect_active_plugin_theme_loaded=slate_loaded,
                expected_colors=minimal_expected_colors,
                expected_window_frame="frameless",
                expected_dock_style="standard",
                expect_translucent_dock=slate_loaded,
                expect_borderless_line=slate_loaded,
                expected_frameless=True,
                expected_titlebar_mode="hidden",
                expect_titlebar_hidden=True,
                expected_dock_mode="bottom_hover",
                expect_hide_dividers=True,
                expect_sidebar_entries_visible=False,
                expect_viewport_drag_window=True,
                expected_dock_margin=minimal_contract["dock_margin"],
                bounds_tolerance=bounds_tolerance,
            )
        )
        iris.send_key("tab")
        if settle_s > 0:
            time.sleep(max(settle_s, 0.12))
        # Probe 1: hover video bottom reveal zone -> window bottom dock visible alongside open sidebar.
        win_w, win_h = normalize_window_size(iris.query_ui_json()["window"])
        iris.move_mouse(win_w / 2 - 12, win_h - 10)
        iris.move_mouse(win_w / 2, win_h - 10)
        if settle_s > 0:
            time.sleep(settle_s)
        minimal_open = iris.query_ui_json()
        minimal_errors.extend(
            validate_ui_snapshot(
                minimal_open,
                expect_dock_visible=True,
                expect_directory_open=True,
                expected_theme_id=minimal_theme,
                expect_active_plugin_theme_loaded=slate_loaded,
                expected_colors=minimal_expected_colors,
                expected_window_frame="frameless",
                expected_dock_style="standard",
                expect_translucent_dock=slate_loaded,
                expect_borderless_line=slate_loaded,
                expected_frameless=True,
                expected_titlebar_mode="hidden",
                expect_titlebar_hidden=True,
                expected_dock_mode="bottom_hover",
                expect_hide_dividers=True,
                expect_viewport_drag_window=True,
                expected_dock_margin=minimal_contract["dock_margin"],
                bounds_tolerance=bounds_tolerance,
            )
        )
        # Probe 2: hover inside sidebar bottom hotzone -> hover-revealed sidebar-entries-bottom
        # exposes bounds.settings while window bottom dock hides immediately.
        sb_shell = minimal_open.get("shell") if isinstance(minimal_open, dict) else None
        sb_w = (
            float(sb_shell["effective_sidebar_width"])
            if isinstance(sb_shell, dict)
            and _is_real_number(sb_shell.get("effective_sidebar_width"))
            and float(sb_shell["effective_sidebar_width"]) > 40.0
            else 256.0
        )
        sb_x = max(24.0, min(sb_w * 0.5, 120.0))
        iris.move_mouse(max(10.0, sb_x - 12.0), win_h - 10)
        iris.move_mouse(sb_x, win_h - 10)
        if settle_s > 0:
            time.sleep(settle_s)
        minimal_open_sidebar = iris.query_ui_json()
        minimal_errors.extend(
            validate_ui_snapshot(
                minimal_open_sidebar,
                expect_dock_visible=False,
                expect_directory_open=True,
                expected_theme_id=minimal_theme,
                expect_active_plugin_theme_loaded=slate_loaded,
                expected_colors=minimal_expected_colors,
                expected_window_frame="frameless",
                expected_dock_style="standard",
                expect_translucent_dock=slate_loaded,
                expect_borderless_line=slate_loaded,
                expected_frameless=True,
                expected_titlebar_mode="hidden",
                expect_titlebar_hidden=True,
                expected_dock_mode="bottom_hover",
                expect_hide_dividers=True,
                expect_sidebar_entries_visible=True,
                expect_viewport_drag_window=True,
                expected_dock_margin=minimal_contract["dock_margin"],
                bounds_tolerance=bounds_tolerance,
            )
        )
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
                        minimal_errors.append(f"expected titlebar hover={hover} at y={y}")
                    rect = normalize_rect(snap["bounds"].get("info"))
                    if rect is None or rect[1] < snap["sizes"]["titlebar_h"]:
                        minimal_errors.append(f"inspector overlaps top controls or is missing: {rect}")
                    else:
                        inspector_y.append(rect[1])
                if len(set(inspector_y)) > 1:
                    minimal_errors.append(f"inspector moved during top hover: {inspector_y}")
            finally:
                iris.send_key("i")
        else:
            minimal_errors.append("could not open inspector in frameless mode")
        if minimal_open_sidebar.get("directory_open") is True:
            iris.send_key("tab")
            if settle_s > 0:
                time.sleep(settle_s)
        report["stages"]["minimal_shell"] = {
            "ok": not minimal_errors,
            "theme_id": minimal_theme,
            "errors": minimal_errors,
        }
        report["failures"].extend(f"minimal_shell: {e}" for e in minimal_errors)

        # Stage 5: ResetAppearance, overlay-clear & visual pixel recovery verification.
        iris.resize(1440, 900, settle_s=resize_settle_s)
        _select_theme_with_retry(iris, "daylight", timeout=args.timeout, settle_s=settle_s)
        iris.set_window_frame("frameless", settle_s=0.0)
        iris.set_dock_style("floating", settle_s=settle_s)
        pre_reset_snap = iris.query_ui_json()
        reset_errors: list[str] = []
        reset_metrics: dict[str, Any] = {}
        handled_reset = iris.send_key("secondary-alt-shift-r")
        if resize_settle_s > 0:
            time.sleep(resize_settle_s)
        win_w, win_h = normalize_window_size(iris.query_ui_json()["window"])
        iris.move_mouse(win_w / 2 - 12, win_h - 10)
        iris.move_mouse(win_w / 2, win_h - 10)
        if settle_s > 0:
            time.sleep(settle_s)
        restored_snap = iris.query_ui_json()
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
        win_w, win_h = normalize_window_size(iris.query_ui_json()["window"])
        iris.move_mouse(win_w / 2 - 12, win_h - 10)
        iris.move_mouse(win_w / 2, win_h - 10)
        if settle_s > 0:
            time.sleep(settle_s)
        plugin_check_snap = iris.query_ui_json()
        if plugin_check_snap.get("directory_open") is True:
            iris.send_key("tab")
            time.sleep(0.25)
            iris.move_mouse(win_w / 2 - 12, win_h - 10)
            iris.move_mouse(win_w / 2, win_h - 10)
            if settle_s > 0:
                time.sleep(settle_s)
            plugin_check_snap = iris.query_ui_json()

        plugin_errors = validate_ui_snapshot(
            plugin_check_snap,
            expect_dock_visible=True,
            expect_directory_open=False,
            require_plugins_tab=True,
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
            "sidebar_tabs": idle_after.get("sidebar_tabs"),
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
