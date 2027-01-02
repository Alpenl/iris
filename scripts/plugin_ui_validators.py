"""Pure color, geometry, snapshot, and render-delta validators for ``plugin-ui-harness.py``.

Extracted from ``scripts/plugin-ui-harness.py`` and re-exported there for backwards
compatibility with existing harnesses and tests.
"""

from __future__ import annotations

import json
import math
import re
import struct
from typing import Any

UI_JSON_PREFIX = "[iris/control] ui_json "
CONTROL_PREFIX = "[iris/control] "

WINDOW_FRAMES: tuple[str, ...] = ("standard", "frameless")
DOCK_STYLES: tuple[str, ...] = ("standard", "floating")
WINDOW_LAYOUTS: tuple[tuple[str, str], ...] = tuple(
    (frame, dock) for frame in WINDOW_FRAMES for dock in DOCK_STYLES
)
TITLEBAR_MODES: frozenset[str] = frozenset({"docked", "overlay_hover", "hidden"})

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
    "titlebar_visible",
    "hide_dividers",
    "viewport_drag_window",
    "fit_window_to_video",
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
    "status_visible",
    "overlay_nodes",
    "timed_cues",
)

# Logical text sizes relative to the 12px dock design. Derive the expected
# scale from the selected setting independently of the renderer's reported scale.
UI_LAYOUT_SCALES = {"small": 1.0, "standard": 13 / 12, "large": 15 / 12, "xlarge": 17 / 12}

_HEX_COLOR_RE = re.compile(r"^#([0-9a-fA-F]{6}|[0-9a-fA-F]{8})$")
_LOG_TIMESTAMP_PREFIX_RE = re.compile(r"^\s*(?:\d+(?:\.\d+)?\s+)?$")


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
        vals = (rect.get("x"), rect.get("y"), rect.get("w"), rect.get("h"))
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
        vals = (window.get("w"), window.get("h"))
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
    if scale is None:
        errors.append(f"missing or invalid ui_size for toolbar measurement: {size!r}")
        return None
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
        normalized = _f32(_f32(dock[2]) / _f32(scale))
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
        return errors + ["plugins.toolbar_inline missing from measured toolbar snapshot"]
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
    expect_titlebar_visible: bool | None = None,
    expect_hide_dividers: bool | None = None,
    expect_viewport_drag_window: bool | None = None,
    expected_dock_margin: float | None = None,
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

    if "sidebar_tabs" in snapshot:
        errors.append("snapshot contains retired key: sidebar_tabs")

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
    titlebar_visible = True
    if not isinstance(shell, dict):
        errors.append(f"shell must be a dict, got {type(shell).__name__}")
    else:
        missing_shell = [key for key in REQUIRED_SHELL_KEYS if key not in shell]
        unexpected_shell = [key for key in shell if key not in REQUIRED_SHELL_KEYS]
        if missing_shell:
            errors.append(f"shell missing required keys: {', '.join(missing_shell)}")
        if unexpected_shell:
            errors.append(f"shell has unexpected keys: {', '.join(sorted(unexpected_shell))}")
        if not missing_shell:
            for bkey in (
                "frameless",
                "titlebar_visible",
                "hide_dividers",
                "viewport_drag_window",
                "fit_window_to_video",
            ):
                if not isinstance(shell[bkey], bool):
                    errors.append(f"shell.{bkey} must be a bool, got {shell[bkey]!r}")

            if shell["titlebar_mode"] not in TITLEBAR_MODES:
                errors.append(f"invalid shell.titlebar_mode={shell['titlebar_mode']!r}")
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

            titlebar_visible = shell["titlebar_visible"] is True

            if expected_frameless is not None and shell["frameless"] is not expected_frameless:
                errors.append(f"expected shell.frameless={expected_frameless!r}, got {shell['frameless']!r}")
            if expected_titlebar_mode is not None and shell["titlebar_mode"] != expected_titlebar_mode:
                errors.append(
                    f"expected shell.titlebar_mode={expected_titlebar_mode!r}, got {shell['titlebar_mode']!r}"
                )
            if expect_titlebar_visible is not None and shell["titlebar_visible"] is not expect_titlebar_visible:
                errors.append(
                    f"expected shell.titlebar_visible={expect_titlebar_visible!r}, got {shell['titlebar_visible']!r}"
                )
            if expect_hide_dividers is not None and shell["hide_dividers"] is not expect_hide_dividers:
                errors.append(
                    f"expected shell.hide_dividers={expect_hide_dividers!r}, got {shell['hide_dividers']!r}"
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
        dock_rect = bounds.get("dock")
        more_rect = bounds.get("more_menu")
        controls = ["settings", "frame_toggle", "presets", "sidebar_toggle"]
        if bounds.get("app_menu") is not None:
            controls.append("app_menu")
        bar_h = snapshot.get("sizes", {}).get("titlebar_h") if isinstance(snapshot.get("sizes"), dict) else None
        for index, name in enumerate(controls):
            rect = bounds.get(name)
            if not titlebar_visible:
                if rect is not None:
                    errors.append(f"bounds.{name} must be null when the titlebar is hidden")
                continue
            if rect is None:
                errors.append(f"bounds.{name} must be non-null")
                continue
            if window_size is not None and not bounds_within_window(rect, window_size, tolerance=bounds_tolerance):
                errors.append(f"bounds.{name} {rect!r} is non-positive or outside window {window_size!r}")
            elif _is_real_number(bar_h) and window_size and not bounds_within_rect(
                rect, (0, 0, window_size[0], bar_h), tolerance=bounds_tolerance
            ):
                errors.append(f"bounds.{name} {rect!r} outside titlebar")
            for other in controls[:index] + ["dock", "more_menu"]:
                if bounds_overlap(rect, bounds.get(other)):
                    errors.append(f"bounds.{name} {rect!r} overlaps bounds.{other} {bounds[other]!r}")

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
        if _is_non_negative_int(plugins.get("status_visible")):
            visible = plugins["status_visible"]
            if _is_non_negative_int(plugins.get("status_total")) and visible > plugins["status_total"]:
                errors.append(f"plugins.status_visible={visible} exceeds status_total")
            if visible and snapshot["dock_visible"] is not True:
                errors.append("plugins.status_visible must be zero with a hidden dock")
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
        expect_titlebar_visible=True,
        expect_hide_dividers=False,
        expect_viewport_drag_window=True,
        max_overlay_nodes=0,
        max_timed_cues=0,
        bounds_tolerance=bounds_tolerance,
    )
    if before_snapshot is not None:
        before_plugins = before_snapshot.get("plugins")
        after_plugins = after_snapshot.get("plugins")
        had_non_default_chrome = (
            before_snapshot.get("theme_id") != "graphite"
            or before_snapshot.get("window_frame") != "standard"
            or before_snapshot.get("dock_style") != "standard"
            or before_snapshot.get("active_plugin_theme_loaded") is True
        )
        had_active_overlays = isinstance(before_plugins, dict) and (
            (
                _is_non_negative_int(before_plugins.get("overlay_nodes"))
                and before_plugins["overlay_nodes"] > 0
            )
            or (
                _is_non_negative_int(before_plugins.get("timed_cues"))
                and before_plugins["timed_cues"] > 0
            )
        )
        if not had_non_default_chrome and not had_active_overlays:
            errors.append(
                "before_snapshot was already in default graphite/standard chrome with no active overlays; "
                "ResetAppearance recovery was not exercised"
            )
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
