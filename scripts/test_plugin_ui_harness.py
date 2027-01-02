#!/usr/bin/env python3
"""Unit tests for scripts/plugin-ui-harness.py validation, codecs, and CLI helpers."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import contextlib
import copy
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import math
import os
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch
import zipfile
import zlib

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent


def _load_harness_module():
    path = SCRIPT_DIR / "plugin-ui-harness.py"
    spec = spec_from_file_location("plugin_ui_harness", path)
    assert spec is not None and spec.loader is not None
    module = module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


harness = _load_harness_module()


def _make_snapshot(**overrides) -> dict:
    snap = {
        "theme_id": "graphite",
        "ui_size": "small",
        "layout_scale": 1.,
        "sizes": {"titlebar_h": 36},
        "active_plugin_theme_loaded": False,
        "window_frame": "standard",
        "dock_style": "standard",
        "directory_open": False,
        "dock_visible": True,
        "chrome_visible": True,
        "consent_open": False,
        "installed_plugins": [],
        "renders": 14,
        "window": {"w": 1440.0, "h": 900.0},
        "shell": {
            "frameless": False,
            "titlebar_mode": "docked",
            "titlebar_visible": True,
            "hide_dividers": False,
            "viewport_drag_window": True,
            "fit_window_to_video": False,
            "effective_sidebar_width": 280.0,
            "floating_dock_max_width": None,
            "dock_margin": None,
        },
        "colors": {
            "window_bg": "#0E0F11",
            "dock_bg": "#0E0F11",
            "text": "#E6E8EB",
            "text_dim": "#8D939A",
            "accent": "#FF5B1F",
            "danger": "#F05252",
            "line": "#2A2E33",
            "line_strong": "#3A3F46",
        },
        "bounds": {
            "settings": {"x": 1404.0, "y": 4.0, "w": 28.0, "h": 28.0},
            "presets": {"x": 160., "y": 4., "w": 80., "h": 28.},
            "frame_toggle": {"x": 248., "y": 4., "w": 28., "h": 28.},
            "sidebar_toggle": {"x": 80.0, "y": 4.0, "w": 28.0, "h": 28.0},
            "dock": {"x": 0.0, "y": 856.0, "w": 1440.0, "h": 44.0},
            "more_menu": {"x": 1364.0, "y": 864.0, "w": 28.0, "h": 28.0},
            "app_menu": None,
        },
        "plugins": {
            "toolbar_total": 0,
            "toolbar_visible": 0,
            "toolbar_inline": False,
            "toolbar_buttons": [],
            "toolbar_overflow_buttons": [],
            "status_total": 0,
            "status_visible": 0,
            "overlay_nodes": 0,
            "timed_cues": 0,
        },
    }
    for key, value in overrides.items():
        if isinstance(value, dict) and isinstance(snap.get(key), dict):
            snap[key] = {**snap[key], **value}
        else:
            snap[key] = value
    return snap


def _toolbar_button(plugin_id: str, index: int, y: float = 864.0) -> dict:
    return {
        "plugin_id": plugin_id,
        "id": f"button-{index}",
        "action_id": f"action-{index}",
        "bounds": [120.0 + 30 * index, y, 28.0, 28.0],
    }


def _toolbar_snapshot(size: str, scale: float, width: float, visible: int, *, total=12, inline=True) -> dict:
    return _make_snapshot(
        ui_size=size,
        layout_scale=scale,
        window={"w": max(1440, width)},
        bounds={
            "dock": [0.0, 856.0, width, 44.0],
            "more_menu": None,
            "plugin_overflow": [520.0, 864.0, 28.0, 28.0] if inline and total > visible else None,
        },
        plugins={
            "toolbar_total": total,
            "toolbar_visible": visible,
            "toolbar_inline": inline,
            "toolbar_buttons": [_toolbar_button("test.plugin", i) for i in range(visible)],
            "toolbar_overflow_buttons": [],
        },
    )


def _make_filtered_png(
    width: int,
    height: int,
    color_type: int,
    raw_rows: list[bytes],
    filter_types: list[int],
) -> bytes:
    bpp_map = {0: 1, 2: 3, 4: 2, 6: 4}
    bpp = bpp_map[color_type]
    row_len = width * bpp
    encoded = bytearray()
    prev = bytes(row_len)
    for y, row in enumerate(raw_rows):
        assert len(row) == row_len
        ft = filter_types[y]
        encoded.append(ft)
        out = bytearray(row_len)
        for i in range(row_len):
            left = row[i - bpp] if i >= bpp else 0
            up = prev[i]
            up_left = prev[i - bpp] if i >= bpp else 0
            if ft == 0:
                out[i] = row[i]
            elif ft == 1:
                out[i] = (row[i] - left) & 0xFF
            elif ft == 2:
                out[i] = (row[i] - up) & 0xFF
            elif ft == 3:
                out[i] = (row[i] - ((left + up) >> 1)) & 0xFF
            elif ft == 4:
                out[i] = (row[i] - harness._paeth_predictor(left, up, up_left)) & 0xFF
            else:
                raise ValueError(ft)
        encoded.extend(out)
        prev = row
    ihdr = struct.pack(">IIBBBBB", width, height, 8, color_type, 0, 0, 0)
    idat = zlib.compress(bytes(encoded))
    return (
        harness._PNG_SIGNATURE
        + harness._png_chunk(b"IHDR", ihdr)
        + harness._png_chunk(b"IDAT", idat)
        + harness._png_chunk(b"IEND", b"")
    )


def _make_bmp(width: int, height: int, rgb: bytes, *, bpp: int = 24, top_down: bool = False) -> bytes:
    bytes_per_px = bpp // 8
    row_stride = ((width * bytes_per_px) + 3) & ~3
    pixel_data = bytearray(row_stride * height)
    for y in range(height):
        dst_row = y if top_down else (height - 1 - y)
        row_offset = dst_row * row_stride
        for x in range(width):
            src = (y * width + x) * 3
            r, g, b = rgb[src], rgb[src + 1], rgb[src + 2]
            pos = row_offset + x * bytes_per_px
            pixel_data[pos] = b
            pixel_data[pos + 1] = g
            pixel_data[pos + 2] = r
            if bpp == 32:
                pixel_data[pos + 3] = 255
    file_size = 14 + 40 + len(pixel_data)
    file_header = struct.pack("<2sIHHI", b"BM", file_size, 0, 0, 54)
    dib_header = struct.pack(
        "<IiiHHIIIIII",
        40,
        width,
        -height if top_down else height,
        1,
        bpp,
        0,
        len(pixel_data),
        2835,
        2835,
        0,
        0,
    )
    return file_header + dib_header + bytes(pixel_data)


class ParseUiJsonReplyTests(unittest.TestCase):
    def test_parses_standard_and_timestamped_lines(self):
        payload = _make_snapshot()
        raw = json.dumps(payload, separators=(",", ":"))
        self.assertEqual(harness.parse_ui_json_reply(f"[iris/control] ui_json {raw}\n"), payload)
        self.assertEqual(
            harness.parse_ui_json_reply(f"12.3456 [iris/control] ui_json {raw}\r\n"),
            payload,
        )

    def test_rejects_unrelated_malformed_and_incomplete_lines(self):
        for bad in (
            "[iris/control] state pos=0.00",
            "random log [iris/control] ui_json {}",
            "[iris/control] ui_json ",
            "[iris/control] ui_json {not json}",
            "[iris/control] ui_json [1, 2, 3]",
            "[iris/control] ui_json {\"theme_id\": \"graphite\"}",
        ):
            with self.assertRaises(ValueError, msg=f"expected failure for {bad!r}"):
                harness.parse_ui_json_reply(bad)

        with self.assertRaises(ValueError):
            harness.parse_ui_json_reply(123)  # type: ignore[arg-type]


class ColorAndLuminanceTests(unittest.TestCase):
    def test_hex_to_rgba_valid_and_invalid(self):
        r, g, b, a = harness.hex_to_rgba("#FF5B1F")
        self.assertAlmostEqual(r, 1.0)
        self.assertAlmostEqual(g, 0x5B / 255.0)
        self.assertAlmostEqual(b, 0x1F / 255.0)
        self.assertAlmostEqual(a, 1.0)

        r2, g2, b2, a2 = harness.hex_to_rgba("  #1e1813eb ")
        self.assertAlmostEqual(r2, 0x1E / 255.0)
        self.assertAlmostEqual(g2, 0x18 / 255.0)
        self.assertAlmostEqual(b2, 0x13 / 255.0)
        self.assertAlmostEqual(a2, 0xEB / 255.0)

        for bad in ("FF5B1F", "#FFF", "#12345", "#1234567", "#GGGGGG", "", None, 42):
            with self.assertRaises(ValueError, msg=f"expected rejection for {bad!r}"):
                harness.hex_to_rgba(bad)  # type: ignore[arg-type]

    def test_relative_luminance_and_contrast_ratio(self):
        black = harness.hex_to_rgba("#000000")
        white = harness.hex_to_rgba("#FFFFFF")
        self.assertAlmostEqual(harness.relative_luminance(black), 0.0, places=6)
        self.assertAlmostEqual(harness.relative_luminance(white), 1.0, places=6)
        self.assertAlmostEqual(harness.contrast_ratio(white, black), 21.0, places=3)
        self.assertAlmostEqual(harness.contrast_ratio(black, black), 1.0, places=6)
        # Exercise sRGB linear segment <= 0.04045
        dark_grey = harness.hex_to_rgba("#080808")
        self.assertGreater(harness.relative_luminance(dark_grey), 0.0)
        self.assertLess(harness.relative_luminance(dark_grey), 0.005)

    def test_red_hue_detection(self):
        for red in ("#F05252", "#DC2626", "#F87171", "#C81E1E"):
            self.assertTrue(harness.is_red_hue(harness.hex_to_rgba(red)), msg=red)
        for non_red in ("#F2F4F8", "#111317", "#808080", "#38BDF8", "#34D399", "#F0525240"):
            self.assertFalse(harness.is_red_hue(harness.hex_to_rgba(non_red)), msg=non_red)


class BoundsGeometryTests(unittest.TestCase):
    def test_bounds_within_window_strict_and_tolerant(self):
        win = {"w": 1440.0, "h": 900.0}
        self.assertTrue(harness.bounds_within_window({"x": 0, "y": 0, "w": 28, "h": 28}, win))
        self.assertTrue(harness.bounds_within_window([1412, 872, 28, 28], win))
        self.assertFalse(
            harness.bounds_within_window({"x": 10, "y": 10, "width": 50, "height": 20}, {"w": 560, "h": 320})
        )
        self.assertFalse(
            harness.bounds_within_window({"x": 10, "y": 10, "w": 50, "h": 20}, {"width": 560, "height": 320})
        )
        # Edge overflow & invalid shapes
        self.assertFalse(harness.bounds_within_window({"x": 1413, "y": 0, "w": 28, "h": 28}, win))
        self.assertTrue(
            harness.bounds_within_window({"x": 1412.4, "y": 0, "w": 28, "h": 28}, win, tolerance=0.5)
        )
        for bad in (
            None,
            {"x": -1, "y": 0, "w": 28, "h": 28},
            {"x": 0, "y": -0.5, "w": 28, "h": 28},
            {"x": 10, "y": 10, "w": 0, "h": 28},
            {"x": 10, "y": 10, "w": 28, "h": -4},
            {"x": float("nan"), "y": 0, "w": 20, "h": 20},
            {"x": True, "y": 0, "w": 20, "h": 20},
        ):
            self.assertFalse(harness.bounds_within_window(bad, win), msg=f"bad={bad!r}")

    def test_bounds_overlap(self):
        a = {"x": 10.0, "y": 10.0, "w": 40.0, "h": 20.0}
        # Touching right edge (x=50) does NOT overlap.
        self.assertFalse(harness.bounds_overlap(a, {"x": 50.0, "y": 10.0, "w": 40.0, "h": 20.0}))
        # Touching bottom edge (y=30) does NOT overlap.
        self.assertFalse(harness.bounds_overlap(a, {"x": 10.0, "y": 30.0, "w": 40.0, "h": 20.0}))
        # Partial intersection overlaps.
        self.assertTrue(harness.bounds_overlap(a, {"x": 49.0, "y": 15.0, "w": 20.0, "h": 20.0}))
        # Nested rectangle overlaps.
        self.assertTrue(harness.bounds_overlap(a, [20.0, 15.0, 5.0, 5.0]))
        # Null or zero-area never overlaps.
        self.assertFalse(harness.bounds_overlap(a, None))
        self.assertFalse(harness.bounds_overlap(a, {"x": 20.0, "y": 15.0, "w": 0.0, "h": 10.0}))

    def test_bounds_within_rect_and_more_menu_inside_dock(self):
        dock = {"x": 0.0, "y": 856.0, "w": 1440.0, "h": 44.0}
        # Button cleanly inside dock
        self.assertTrue(
            harness.bounds_within_rect({"x": 1364.0, "y": 864.0, "w": 28.0, "h": 28.0}, dock)
        )
        # Tolerance allows sub-pixel rounding at edge
        self.assertTrue(
            harness.bounds_within_rect(
                {"x": 1364.0, "y": 872.4, "w": 28.0, "h": 28.0}, dock, tolerance=0.5
            )
        )
        # Shifted down by one button height (Issue #153 regression) fails
        self.assertFalse(
            harness.bounds_within_rect(
                {"x": 1364.0, "y": 892.0, "w": 28.0, "h": 28.0}, dock, tolerance=0.5
            )
        )
        # Floating dock centered above bottom edge: shifted more_menu stays inside window but leaves dock!
        floating_dock = {"x": 340.0, "y": 816.0, "w": 760.0, "h": 56.0}
        shifted_more = {"x": 1056.0, "y": 864.0, "w": 28.0, "h": 28.0}
        self.assertTrue(harness.bounds_within_window(shifted_more, {"w": 1440.0, "h": 900.0}))
        self.assertFalse(harness.bounds_within_rect(shifted_more, floating_dock, tolerance=0.5))
        # Left/top overflow & degenerate rectangles
        self.assertFalse(harness.bounds_within_rect({"x": 330.0, "y": 824.0, "w": 28.0, "h": 28.0}, floating_dock))
        self.assertFalse(harness.bounds_within_rect(None, dock))
        self.assertFalse(harness.bounds_within_rect({"x": 10.0, "y": 860.0, "w": 0.0, "h": 28.0}, dock))

        # validate_ui_snapshot rejects more_menu shifted outside dock even when inside window
        snap_shifted = _make_snapshot(
            bounds={
                "dock": floating_dock,
                "more_menu": shifted_more,
            }
        )
        errs = harness.validate_ui_snapshot(snap_shifted, expect_dock_visible=True, bounds_tolerance=0.5)
        self.assertTrue(any("more_menu" in e and "lies outside bounds.dock" in e for e in errs), msg=errs)


class ValidateUiSnapshotTests(unittest.TestCase):
    def test_valid_empty_state_passes_and_invalid_empty_state_fails(self):
        empty = _make_snapshot(
            directory_open=False,
            dock_visible=False,
            bounds={
                "settings": {"x": 1404.0, "y": 4.0, "w": 28.0, "h": 28.0},
                "sidebar_toggle": {"x": 80.0, "y": 4.0, "w": 28.0, "h": 28.0},
                "dock": None,
                "more_menu": None,
            },
        )
        self.assertEqual(harness.validate_ui_snapshot(empty, expect_empty_state=True), [])

        # Dock still visible in empty state must fail.
        bad_dock = copy.deepcopy(empty)
        bad_dock["dock_visible"] = True
        bad_dock["bounds"]["dock"] = {"x": 0.0, "y": 856.0, "w": 1440.0, "h": 44.0}
        errors = harness.validate_ui_snapshot(bad_dock, expect_empty_state=True)
        self.assertTrue(any("dock_visible" in e for e in errors), msg=errors)
        self.assertTrue(any("bounds.dock must be null" in e for e in errors), msg=errors)

        # Sidebar open on first-launch empty state must fail.
        bad_dir = copy.deepcopy(empty)
        bad_dir["directory_open"] = True
        errors_dir = harness.validate_ui_snapshot(bad_dir, expect_empty_state=True)
        self.assertTrue(any("directory_open=False" in e for e in errors_dir), msg=errors_dir)

    def test_valid_dark_light_and_translucent_theme_snapshots(self):
        # Dark default graphite
        self.assertEqual(harness.validate_ui_snapshot(_make_snapshot(), expect_dock_visible=True), [])

        # Light theme (daylight-studio) — lum(text) < lum(text_dim) < lum(window_bg)
        light = _make_snapshot(
            theme_id="example.daylight-studio",
            colors={
                "window_bg": "#F7F8FA",
                "dock_bg": "#FFFFFF",
                "text": "#14181F",
                "text_dim": "#454F5E",
                "accent": "#B43B0A",
                "danger": "#DC2626",
            },
        )
        self.assertEqual(
            harness.validate_ui_snapshot(
                light,
                expect_dock_visible=True,
                expected_theme_id="example.daylight-studio",
                expected_window_frame="standard",
                expected_dock_style="standard",
            ),
            [],
        )

        # Translucent floating cinema-ui
        cinema = _make_snapshot(
            theme_id="example.cinema-ui",
            window_frame="standard",
            dock_style="floating",
            colors={
                "window_bg": "#161310",
                "dock_bg": "#1E1813EB",
                "text": "#F4EEE5",
                "text_dim": "#8D939A",
                "accent": "#E7AB55",
                "danger": "#F87171",
            },
            bounds={
                "settings": {"x": 524.0, "y": 4.0, "w": 28.0, "h": 28.0},
                "sidebar_toggle": {"x": 76.0, "y": 4.0, "w": 28.0, "h": 28.0},
                "dock": {"x": 20.0, "y": 248.0, "w": 520.0, "h": 60.0},
                "more_menu": {"x": 496.0, "y": 274.0, "w": 28.0, "h": 28.0},
            },
            window={"w": 560.0, "h": 320.0},
        )
        self.assertEqual(
            harness.validate_ui_snapshot(
                cinema,
                expect_dock_visible=True,
                expected_window_frame="standard",
                expected_dock_style="floating",
                expect_translucent_dock=True,
            ),
            [],
        )

        # Regression: opaque dock_bg (#1E1813FF) must fail when translucency is expected.
        opaque_cinema = copy.deepcopy(cinema)
        opaque_cinema["colors"]["dock_bg"] = "#1E1813FF"
        errs = harness.validate_ui_snapshot(opaque_cinema, expect_translucent_dock=True)
        self.assertTrue(any("translucent dock_bg" in e for e in errs), msg=errs)

    def test_detects_danger_red_hue_and_luminance_monotonicity_violations(self):
        # Danger washed out to near-white (#F2F4F8)
        washed = _make_snapshot(colors={"danger": "#F2F4F8"})
        errs = harness.validate_ui_snapshot(washed)
        self.assertTrue(any("lost red hue" in e for e in errs), msg=errs)

        # Dark theme inverted luminance: text darker than text_dim
        inverted_dark = _make_snapshot(colors={"text": "#7A8088", "text_dim": "#E6E8EB"})
        errs_dark = harness.validate_ui_snapshot(inverted_dark)
        self.assertTrue(any("dark theme luminance monotonicity" in e for e in errs_dark), msg=errs_dark)

        # Light theme inverted luminance: text lighter than text_dim
        inverted_light = _make_snapshot(
            colors={
                "window_bg": "#F5F6F8",
                "dock_bg": "#FFFFFF",
                "text": "#5C6472",
                "text_dim": "#16181D",
                "accent": "#D9480F",
                "danger": "#DC2626",
            }
        )
        errs_light = harness.validate_ui_snapshot(inverted_light)
        self.assertTrue(any("light theme luminance monotonicity" in e for e in errs_light), msg=errs_light)

    def test_detects_bounds_overlaps_and_plugin_slot_violations(self):
        overlapping = _make_snapshot(
            bounds={
                "settings": {"x": 80.0, "y": 4.0, "w": 28.0, "h": 28.0},
                "sidebar_toggle": {"x": 90.0, "y": 4.0, "w": 28.0, "h": 28.0},
                "dock": {"x": 0.0, "y": 10.0, "w": 1440.0, "h": 44.0},
            },
            plugins={
                "toolbar_total": 14,
                "toolbar_visible": 13,
                "status_total": 0,
                "overlay_nodes": 0,
                "timed_cues": 0,
            },
        )
        overlapping["sidebar_tabs"] = ["playlist"]
        errs = harness.validate_ui_snapshot(
            overlapping,
            min_status_total=1,
        )
        self.assertTrue(any("settings" in e and "sidebar_toggle" in e for e in errs), msg=errs)
        self.assertTrue(any("overlaps bounds.dock" in e for e in errs), msg=errs)
        self.assertTrue(any("toolbar_visible=13 exceeds cap 8" in e for e in errs), msg=errs)
        self.assertTrue(any("sidebar_tabs" in e for e in errs), msg=errs)
        self.assertTrue(any("status_total=0 < expected minimum 1" in e for e in errs), msg=errs)

    def test_responsive_toolbar_cap_requires_measured_geometry(self):
        for width, expected in (
            (float("nan"), 2),
            (float("inf"), 2),
            (-100.0, 2),
            (0.0, 2),
            (560.0, 2),
            (960.0, 2),
            (1119.9, 2),
            (1120.0, 4),
            (1439.9, 4),
            (1440.0, 8),
            (1759.9, 8),
            (1760.0, 12),
        ):
            self.assertEqual(harness.visible_toolbar_limit(width), expected, msg=f"width={width!r}")

        for width, cap in ((560., 2), (1200., 4), (1440., 8)):
            at_cap = _toolbar_snapshot("small", 1., width, cap, total=cap + 2)
            self.assertEqual(harness.validate_ui_snapshot(at_cap), [])
            over_cap = _toolbar_snapshot("small", 1., width, cap + 1, total=cap + 2)
            self.assertIn(f"toolbar_visible={cap + 1} exceeds cap {cap}",
                          str(harness.validate_ui_snapshot(over_cap)))

        impossible = _make_snapshot(
            window={"w": 1440.0, "h": 900.0},
            plugins={"toolbar_total": 3, "toolbar_visible": 4},
        )
        errs_impossible = harness.validate_ui_snapshot(impossible)
        self.assertTrue(any("toolbar_visible=4 > toolbar_total=3" in e for e in errs_impossible), msg=errs_impossible)

        for field in ("ui_size", "layout_scale"):
            missing = _make_snapshot()
            del missing[field]
            self.assertIn(field, str(harness.validate_ui_snapshot(missing)))

    def test_toolbar_budget_uses_measured_dock_at_each_scale_and_breakpoint(self):
        # Fixed measured inputs and independently calculated capacities. The
        # last pair straddles the actual f32 breakpoint at Standard size.
        for size, scale, width, cap in (
            ("small", 1, 1119.9999, 2),
            ("small", 1, 1120, 4),
            ("small", 1, 1439.99, 4),
            ("small", 1, 1440, 8),
            ("small", 1, 1759.99, 8),
            ("small", 1, 1760, 12),
            ("standard", 13/12, 1440, 4),
            ("standard", 13/12, 1560, 8),
            ("large", 1.25, 1399.99, 2),
            ("large", 1.25, 1400, 4),
            ("xlarge", 17/12, 1440, 2),
            ("xlarge", 17/12, 2040, 8),
            ("standard", 13/12, 1906.6666, 8),
            ("standard", 13/12, 1906.6668, 12),
        ):
            with self.subTest(size=size, width=width):
                snapshot = _toolbar_snapshot(size, scale, width, cap, total=15)
                self.assertEqual(harness.validate_ui_snapshot(snapshot), [])
                bad = _toolbar_snapshot(size, scale, width, cap + 1, total=15)
                self.assertIn(f"exceeds cap {cap}", str(harness.validate_ui_snapshot(bad)))

        for visible in (2, 8):
            snapshot = _toolbar_snapshot("xlarge", 17/12, 1440, visible)
            snapshot["plugins"]["toolbar_cap"] = 8  # A model prediction must not decide the test.
            errors = harness.validate_ui_snapshot(snapshot)
            if visible == 2:
                self.assertEqual(errors, [])
            else:
                self.assertIn("toolbar_visible=8 exceeds cap 2", str(errors))

    def test_toolbar_respects_sidebar_and_floating_dock_without_subtracting_twice(self):
        sidebar = _toolbar_snapshot("small", 1, 1160, 4)
        sidebar["directory_open"] = True
        self.assertEqual(harness.validate_ui_snapshot(sidebar), [])
        sidebar["plugins"]["toolbar_visible"] = 8
        self.assertIn("exceeds cap 4", str(harness.validate_ui_snapshot(sidebar)))

        floating = _toolbar_snapshot("standard", 13/12, 760, 2)
        floating["dock_style"] = "floating"
        floating["shell"].update(dock_margin=12, floating_dock_max_width=760)
        self.assertEqual(harness.validate_ui_snapshot(floating), [])
        floating["plugins"]["toolbar_visible"] = 4
        self.assertIn("exceeds cap 2", str(harness.validate_ui_snapshot(floating)))

    def test_toolbar_distinguishes_hidden_empty_and_unmeasured_snapshots(self):
        empty = _toolbar_snapshot("small", 1, 1440, 0, total=0)
        self.assertEqual(harness.validate_ui_snapshot(empty), [])
        narrow = _toolbar_snapshot("standard", 13/12, 560, 0, inline=False)
        self.assertEqual(harness.validate_ui_snapshot(narrow), [])
        narrow["dock_visible"] = False
        narrow["bounds"]["dock"] = None
        self.assertEqual(harness.validate_ui_snapshot(narrow, expect_empty_state=True), [])
        narrow["plugins"]["toolbar_visible"] = 2
        self.assertIn("must be zero", str(harness.validate_ui_snapshot(narrow)))

        for dock in (
            None, [0, 856, 0, 44], [0, 856, -10, 44], [0, 856, math.nan, 44],
            [0, 856, math.inf, 44], [0, 856, True, 44], {"w": 1440},
            [0, 856, 1e40, 44], [0, 856, 10**400, 44],
        ):
            with self.subTest(dock=dock):
                bad = _toolbar_snapshot("small", 1, 1440, 8)
                bad["bounds"]["dock"] = dock
                self.assertIn("toolbar width unmeasured", str(harness.validate_ui_snapshot(bad)))
        for field, value in (("ui_size", "unknown"), ("ui_size", []), ("layout_scale", 0),
                             ("layout_scale", True), ("layout_scale", math.nan), ("layout_scale", 1)):
            bad = _toolbar_snapshot("xlarge", 17/12, 1440, 2)
            bad[field] = value
            self.assertIn(field, str(harness.validate_ui_snapshot(bad)))

    def test_status_slot_count_tracks_visibility_separately_from_registered_badges(self):
        snapshot = _make_snapshot(plugins={"status_total": 1, "status_visible": 0})
        self.assertEqual(harness.validate_ui_snapshot(snapshot), [])
        snapshot["plugins"]["status_visible"] = 2
        self.assertIn("status_visible=2 exceeds status_total", str(harness.validate_ui_snapshot(snapshot)))
        snapshot["plugins"]["status_visible"] = 1
        snapshot["dock_visible"] = False
        self.assertIn("status_visible must be zero", str(harness.validate_ui_snapshot(snapshot)))

    def test_toolbar_probes_are_distinct_from_the_model_and_scoped_to_the_plugin(self):
        snapshot = _toolbar_snapshot("xlarge", 17/12, 1440, 2)
        plugins = snapshot["plugins"]
        plugins["toolbar_overflow_buttons"] = [_toolbar_button("another.plugin", 0, 802)]
        self.assertEqual(harness.validate_ui_snapshot(snapshot), [])
        plugins["toolbar_overflow_buttons"][0]["plugin_id"] = "test.plugin"
        self.assertIn("duplicate toolbar button", str(harness.validate_ui_snapshot(snapshot)))
        plugins["toolbar_overflow_buttons"] = []
        plugins["toolbar_buttons"].pop()
        self.assertIn("measured 1 inline buttons", str(harness.validate_ui_snapshot(snapshot)))
        plugins["toolbar_buttons"].append(_toolbar_button("test.plugin", 1, 804))
        self.assertIn("bounds outside dock", str(harness.validate_ui_snapshot(snapshot)))
        snapshot["bounds"]["plugin_overflow"] = None
        self.assertIn("bounds.plugin_overflow is missing", str(harness.validate_ui_snapshot(snapshot)))
        del plugins["toolbar_inline"]
        self.assertIn("toolbar_inline missing", str(harness.validate_ui_snapshot(snapshot)))
        underfilled = _toolbar_snapshot("standard", 13/12, 1440, 2)
        self.assertIn("below expected inline count 4", str(harness.validate_ui_snapshot(underfilled)))

    def test_expected_shell_contract_themes_never_override_structure(self):
        std = harness.expected_shell_contract("graphite", "standard", "standard")
        self.assertFalse(std["frameless"])
        self.assertEqual(std["titlebar_mode"], "docked")
        self.assertTrue(std["titlebar_visible"])
        self.assertFalse(std["hide_dividers"])
        self.assertTrue(std["viewport_drag_window"])
        self.assertIsNone(std["dock_margin"])

        # Themes never override window frame or dock style, only appearance hints.
        cinema_std = harness.expected_shell_contract("example.cinema-ui", "standard", "standard")
        self.assertEqual(cinema_std, std)

        slate_std = harness.expected_shell_contract("example.slate-minimal", "standard", "standard")
        self.assertFalse(slate_std["frameless"])
        self.assertEqual(slate_std["titlebar_mode"], "docked")
        self.assertTrue(slate_std["titlebar_visible"])
        self.assertTrue(slate_std["hide_dividers"])
        self.assertTrue(slate_std["viewport_drag_window"])
        self.assertEqual(slate_std["dock_margin"], 0.0)

        slate_frameless = harness.expected_shell_contract("example.slate-minimal", "frameless", "floating")
        self.assertTrue(slate_frameless["frameless"])
        self.assertEqual(slate_frameless["titlebar_mode"], "overlay_hover")
        self.assertFalse(slate_frameless["titlebar_visible"])
        self.assertTrue(slate_frameless["hide_dividers"])
        self.assertTrue(slate_frameless["viewport_drag_window"])
        self.assertEqual(slate_frameless["dock_margin"], 0.0)

    def test_frameless_slate_shell_probes_and_reset_appearance_overlay_clear(self):
        slate_closed = _make_snapshot(
            theme_id="example.slate-minimal",
            window_frame="frameless",
            dock_style="standard",
            directory_open=False,
            dock_visible=True,
            shell={
                "frameless": True,
                "titlebar_mode": "overlay_hover",
                "titlebar_visible": False,
                "hide_dividers": True,
                "viewport_drag_window": True,
                "fit_window_to_video": False,
                "effective_sidebar_width": 280.0,
                "floating_dock_max_width": None,
                "dock_margin": 0.0,
            },
            colors={
                "window_bg": "#0B0D10",
                "dock_bg": "#101318E6",
                "text": "#ECEFF4",
                "text_dim": "#96A1B2",
                "accent": "#60A5FA",
                "danger": "#F87171",
                "line": "#00000000",
                "line_strong": "#00000000",
            },
            bounds={
                "settings": None,
                "presets": None,
                "frame_toggle": None,
                "sidebar_toggle": None,
                "dock": {"x": 0.0, "y": 864.0, "w": 1440.0, "h": 36.0},
                "more_menu": {"x": 1400.0, "y": 864.0, "w": 28.0, "h": 28.0},
                "app_menu": None,
            },
            plugins={
                "toolbar_total": 0,
                "toolbar_visible": 0,
                "status_total": 1,
                "overlay_nodes": 4,
                "timed_cues": 2,
            },
        )
        self.assertEqual(
            harness.validate_ui_snapshot(
                slate_closed,
                expect_dock_visible=True,
                expect_directory_open=False,
                expected_theme_id="example.slate-minimal",
                expected_window_frame="frameless",
                expected_dock_style="standard",
                expect_translucent_dock=True,
                expect_borderless_line=True,
                expected_frameless=True,
                expected_titlebar_mode="overlay_hover",
                expect_titlebar_visible=False,
                expect_hide_dividers=True,
                expect_viewport_drag_window=True,
                expected_dock_margin=0.0,
            ),
            [],
        )

        # The same tools appear on top hover and while browsing a docked sidebar.
        for sidebar in (False, True):
            shown = copy.deepcopy(slate_closed)
            shown["directory_open"] = sidebar
            mode = "docked" if sidebar else "overlay_hover"
            shown["shell"].update(titlebar_mode=mode, titlebar_visible=True)
            shown["bounds"].update(_make_snapshot()["bounds"])
            self.assertEqual(harness.validate_ui_snapshot(
                shown, expect_directory_open=sidebar, expected_titlebar_mode=mode,
                expect_titlebar_visible=True,
            ), [])
            for name in ("settings", "frame_toggle", "presets", "sidebar_toggle"):
                broken = copy.deepcopy(shown)
                broken["bounds"][name] = None
                self.assertIn(f"bounds.{name} must be non-null", str(harness.validate_ui_snapshot(broken)))
                misplaced = [120., 770., 24., 24.]
                broken["bounds"][name] = misplaced
                self.assertIn("outside titlebar", str(harness.validate_ui_snapshot(broken)))
                stale = copy.deepcopy(slate_closed)
                stale["bounds"][name] = misplaced
                self.assertIn(f"bounds.{name} must be null", str(harness.validate_ui_snapshot(stale)))

        floating = copy.deepcopy(slate_closed)
        floating["dock_style"] = "floating"
        floating["bounds"]["dock"] = [340, 832, 760, 60]
        floating["bounds"]["more_menu"] = [1040, 840, 28, 28]
        self.assertEqual(harness.validate_ui_snapshot(
            floating, expected_titlebar_mode="overlay_hover", expect_titlebar_visible=False,
        ), [])

        # Non-transparent border and unexpected legacy shell keys fail.
        bad_border = copy.deepcopy(slate_closed)
        bad_border["colors"]["line"] = "#2A2E33"
        bad_border["shell"]["titlebar_hidden"] = True
        bad_border["shell"]["dock_mode"] = "bottom_hover"
        errs_bad = harness.validate_ui_snapshot(bad_border, expect_borderless_line=True)
        self.assertTrue(any("transparent borderless colors.line" in e for e in errs_bad), msg=errs_bad)
        self.assertTrue(any("unexpected keys" in e for e in errs_bad), msg=errs_bad)

        # ResetAppearance recovery validates both shell reset and overlay/timed-cue clearing.
        restored = _make_snapshot(
            plugins={
                "toolbar_total": 0,
                "toolbar_visible": 0,
                "status_total": 0,
                "overlay_nodes": 0,
                "timed_cues": 0,
            }
        )
        self.assertEqual(harness.validate_reset_appearance_recovery(slate_closed, restored), [])

        drag_disabled = copy.deepcopy(restored)
        drag_disabled["shell"]["viewport_drag_window"] = False
        self.assertIn("viewport_drag_window",
                      str(harness.validate_reset_appearance_recovery(slate_closed, drag_disabled)))

        leaked_overlay = copy.deepcopy(restored)
        leaked_overlay["plugins"]["overlay_nodes"] = 2
        leaked_overlay["plugins"]["timed_cues"] = 1
        errs_leaked = harness.validate_reset_appearance_recovery(slate_closed, leaked_overlay)
        self.assertTrue(any("overlay_nodes" in e for e in errs_leaked), msg=errs_leaked)
        self.assertTrue(any("timed_cues" in e for e in errs_leaked), msg=errs_leaked)

        # ResetAppearance must fail closed if before_snapshot never left default chrome/overlay state (IR-125).
        unchanged_default = _make_snapshot(
            theme_id="graphite",
            window_frame="standard",
            dock_style="standard",
            plugins={
                "toolbar_total": 0,
                "toolbar_visible": 0,
                "status_total": 0,
                "overlay_nodes": 0,
                "timed_cues": 0,
            },
        )
        errs_noop = harness.validate_reset_appearance_recovery(unchanged_default, restored)
        self.assertTrue(any("not exercised" in e for e in errs_noop), msg=errs_noop)

        # ResetAppearance must also unload any active plugin theme.
        still_loaded = copy.deepcopy(restored)
        still_loaded["active_plugin_theme_loaded"] = True
        errs_loaded = harness.validate_reset_appearance_recovery(slate_closed, still_loaded)
        self.assertTrue(any("active_plugin_theme_loaded" in e for e in errs_loaded), msg=errs_loaded)

    def test_validates_active_plugin_theme_flag_and_manifest_colors(self):
        # Verify expected_manifest_theme_colors reads all 5 real example plugin manifests.
        repo_root = SCRIPT_DIR.parent
        for spec in harness.EXAMPLE_THEMES:
            artifact = repo_root / "examples" / "plugins" / spec.dir_name
            colors = harness.expected_manifest_theme_colors(artifact)
            self.assertIn("window_bg", colors, msg=spec.plugin_id)
            self.assertRegex(colors["window_bg"], r"^#[0-9A-F]{6}$")

        # Normalize handles lowercase, #RRGGBBFF -> #RRGGBB, and force_opaque for window_bg.
        self.assertEqual(harness.normalize_hex_color("#161310ff"), "#161310")
        self.assertEqual(harness.normalize_hex_color("#1e1813eb"), "#1E1813EB")
        self.assertEqual(harness.normalize_hex_color("#16131080", force_opaque=True), "#161310")

        # Mismatched active_plugin_theme_loaded or colors fails validate_ui_snapshot.
        echoed_only = _make_snapshot(
            theme_id="example.cinema-ui",
            active_plugin_theme_loaded=False,
        )
        errs = harness.validate_ui_snapshot(
            echoed_only,
            expected_theme_id="example.cinema-ui",
            expect_active_plugin_theme_loaded=True,
            expected_colors={"window_bg": "#161310", "dock_bg": "#1E1813EB"},
        )
        self.assertTrue(any("active_plugin_theme_loaded" in e for e in errs), msg=errs)
        self.assertTrue(any("colors.window_bg" in e for e in errs), msg=errs)
        self.assertTrue(any("colors.dock_bg" in e for e in errs), msg=errs)


class HiddenPanelRenderDeltaTests(unittest.TestCase):
    def test_render_delta_zero_passes_and_nonzero_fails(self):
        before = _make_snapshot(directory_open=False, renders=42)
        after_ok = _make_snapshot(directory_open=False, renders=42)
        after_storm = _make_snapshot(directory_open=False, renders=45)
        after_open = _make_snapshot(directory_open=True, renders=42)
        after_decrease = _make_snapshot(directory_open=False, renders=40)

        self.assertEqual(harness.validate_hidden_panel_render_delta(before, after_ok), [])
        storm_errs = harness.validate_hidden_panel_render_delta(before, after_storm)
        self.assertTrue(any("redraw storm" in e for e in storm_errs), msg=storm_errs)
        open_errs = harness.validate_hidden_panel_render_delta(before, after_open)
        self.assertTrue(any("directory_open=False" in e for e in open_errs), msg=open_errs)
        dec_errs = harness.validate_hidden_panel_render_delta(before, after_decrease)
        self.assertTrue(any("decreased" in e for e in dec_errs), msg=dec_errs)


class ImageCodecAndVisualRecoveryTests(unittest.TestCase):
    def test_synthetic_png_write_and_decode_roundtrip(self):
        with tempfile.TemporaryDirectory() as td:
            path = harness.write_synthetic_test_png(Path(td) / "card.png", width=40, height=20)
            img = harness.decode_png(path.read_bytes())
            self.assertEqual((img.width, img.height), (40, 20))
            # Check first and last horizontal bars
            self.assertEqual(tuple(img.rgb[0:3]), (36, 40, 48))
            last_bar = 35 * 3
            self.assertEqual(tuple(img.rgb[last_bar : last_bar + 3]), (52, 168, 124))

    def test_decode_png_all_five_filters_and_rgba_gray(self):
        # 4x5 RGB image using filter types 0, 1, 2, 3, 4 on successive rows
        rows = [
            bytes([10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]),
            bytes([15, 25, 35, 65, 75, 85, 115, 125, 135, 165, 175, 185]),
            bytes([20, 40, 60, 80, 100, 120, 140, 160, 180, 200, 220, 240]),
            bytes([250, 200, 150, 100, 50, 0, 12, 34, 56, 78, 90, 123]),
            bytes([5, 15, 25, 35, 45, 55, 65, 75, 85, 95, 105, 115]),
        ]
        png_rgb = _make_filtered_png(4, 5, 2, rows, [0, 1, 2, 3, 4])
        decoded = harness.decode_png(png_rgb)
        self.assertEqual((decoded.width, decoded.height), (4, 5))
        self.assertEqual(decoded.rgb, b"".join(rows))

        # 2x2 RGBA image with Paeth & Sub filters
        rgba_rows = [
            bytes([255, 10, 20, 255, 30, 40, 50, 200]),
            bytes([60, 70, 80, 255, 90, 100, 110, 128]),
        ]
        png_rgba = _make_filtered_png(2, 2, 6, rgba_rows, [1, 4])
        decoded_rgba = harness.decode_png(png_rgba)
        self.assertEqual(decoded_rgba.rgb, bytes([255, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110]))

        # 2x1 Grayscale image
        png_gray = _make_filtered_png(2, 1, 0, [bytes([42, 200])], [0])
        self.assertEqual(harness.decode_png(png_gray).rgb, bytes([42, 42, 42, 200, 200, 200]))

    def test_decode_bmp_24bit_padded_and_32bit_top_down(self):
        # 3x2 image exercises 4-byte row padding on 24-bit BMP (3*3=9 -> padded to 12 bytes)
        rgb = bytes([
            255, 0, 0, 0, 255, 0, 0, 0, 255,
            10, 20, 30, 40, 50, 60, 70, 80, 90,
        ])
        bmp24 = _make_bmp(3, 2, rgb, bpp=24, top_down=False)
        dec24 = harness.decode_bmp(bmp24)
        self.assertEqual((dec24.width, dec24.height), (3, 2))
        self.assertEqual(dec24.rgb, rgb)

        bmp32 = _make_bmp(3, 2, rgb, bpp=32, top_down=True)
        dec32 = harness.decode_bmp(bmp32)
        self.assertEqual((dec32.width, dec32.height), (3, 2))
        self.assertEqual(dec32.rgb, rgb)

        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "snap.bmp"
            p.write_bytes(bmp32)
            self.assertEqual(harness.load_image_rgb(p), dec32)

    def test_verify_visual_recovery(self):
        dark = harness.ImageBuffer(4, 4, bytes([14, 15, 17] * 16))
        near_dark = harness.ImageBuffer(4, 4, bytes([16, 17, 19] * 16))
        light = harness.ImageBuffer(4, 4, bytes([245, 246, 248] * 16))

        errs, metrics = harness.verify_visual_recovery(dark, near_dark, changed_sample=light, stride=1)
        self.assertEqual(errs, [])
        self.assertLessEqual(metrics["baseline_vs_restored_mad"], 8.0)
        self.assertGreaterEqual(metrics["baseline_vs_changed_mad"], 12.0)

        # Restored stayed light -> recovery failure
        errs_bad_restore, _ = harness.verify_visual_recovery(dark, light, changed_sample=light, stride=1)
        self.assertTrue(any("visual recovery mismatch" in e for e in errs_bad_restore), msg=errs_bad_restore)

        # Changed sample never visually changed -> failure
        errs_no_change, _ = harness.verify_visual_recovery(dark, near_dark, changed_sample=near_dark, stride=1)
        self.assertTrue(any("did not visibly change" in e for e in errs_no_change), msg=errs_no_change)


class PluginDiscoveryAndCliTests(unittest.TestCase):
    def test_discover_plugin_artifact(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            theme_dir = root / "examples" / "plugins" / "cinema-ui"
            theme_dir.mkdir(parents=True)
            (theme_dir / "plugin.json").write_text(
                json.dumps({"id": "example.cinema-ui", "entry": None}),
                encoding="utf-8",
            )
            self.assertEqual(
                harness.discover_plugin_artifact(root, "cinema-ui", "example.cinema-ui"),
                theme_dir.resolve(),
            )

            # Wasm plugin without wasm or archive returns None
            ws_dir = root / "examples" / "plugins" / "watch-stats"
            ws_dir.mkdir(parents=True)
            (ws_dir / "plugin.json").write_text(
                json.dumps({"id": "example.watch-stats", "entry": "plugin.wasm"}),
                encoding="utf-8",
            )
            self.assertIsNone(harness.discover_plugin_artifact(root, "watch-stats", "example.watch-stats"))

            # Providing --plugins-dir archive resolves to that archive
            plugins_dir = root / "prebuilt"
            plugins_dir.mkdir()
            archive = plugins_dir / "example.watch-stats.irisplugin"
            archive.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
            self.assertEqual(
                harness.discover_plugin_artifact(
                    root, "watch-stats", "example.watch-stats", plugins_dir=plugins_dir
                ),
                archive.resolve(),
            )

    def test_cli_argument_parsing_and_missing_binary_report(self):
        args = harness.parse_args(
            [
                "--bin",
                "/tmp/iris",
                "--media",
                "/tmp/sample.png",
                "--plugins-dir",
                "/tmp/plugins",
                "--output-report",
                "/tmp/report.json",
                "--skip-snap",
                "--timeout",
                "12.5",
                "--idle-wait",
                "1.5",
                "--settle-ms",
                "80",
            ]
        )
        self.assertEqual(args.bin, "/tmp/iris")
        self.assertEqual(args.media, "/tmp/sample.png")
        self.assertEqual(args.plugins_dir, "/tmp/plugins")
        self.assertEqual(args.output_report, "/tmp/report.json")
        self.assertTrue(args.skip_snap)
        self.assertEqual(args.timeout, 12.5)
        self.assertEqual(args.idle_wait, 1.5)
        self.assertEqual(args.settle_ms, 80)

        with self.assertRaises(SystemExit):
            harness.parse_args(["--timeout", "0"])
        with self.assertRaises(SystemExit):
            harness.parse_args(["--idle-wait", "-1"])

        with tempfile.TemporaryDirectory() as td:
            report_path = Path(td) / "out.json"
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = harness.main(
                    ["--bin", str(Path(td) / "missing-iris"), "--output-report", str(report_path)]
                )
            self.assertEqual(code, 1)
            written = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertFalse(written["ok"])
            self.assertIn("not found", written["error"])
            self.assertEqual(json.loads(out.getvalue()), written)


_MOCK_IRIS_SCRIPT = """#!{python}
import json, os, socket, struct, sys, zipfile, zlib
from pathlib import Path

THEMES = {{
    "graphite": {{"window_bg": "#0E0F11", "dock_bg": "#0E0F11", "text": "#E6E8EB", "text_muted": "#B4B9BF", "text_dim": "#8D939A", "text_faint": "#676D75", "accent": "#FF5B1F", "accent_text": "#0E0F11", "danger": "#F05252", "line": "#2A2E33", "line_strong": "#3A3F46"}},
    "oled": {{"window_bg": "#000000", "dock_bg": "#000000", "text": "#E0E2E6", "text_muted": "#A6ABB3", "text_dim": "#7A8088", "text_faint": "#646A73", "accent": "#FF5B1F", "accent_text": "#000000", "danger": "#F05252", "line": "#242830", "line_strong": "#343A45"}},
    "studio": {{"window_bg": "#141312", "dock_bg": "#141312", "text": "#EAE6E1", "text_muted": "#B8B2AA", "text_dim": "#8F8981", "text_faint": "#746E67", "accent": "#E59934", "accent_text": "#141312", "danger": "#F05252", "line": "#36322E", "line_strong": "#4A453F"}},
    "glacier": {{"window_bg": "#0B0E14", "dock_bg": "#0B0E14", "text": "#ECF2FA", "text_muted": "#B6C2D4", "text_dim": "#8695AB", "text_faint": "#64738A", "accent": "#38BDF8", "accent_text": "#0B0E14", "danger": "#F05252", "line": "#263145", "line_strong": "#374661"}},
    "daylight": {{"window_bg": "#F5F6F8", "dock_bg": "#FFFFFF", "text": "#16181D", "text_muted": "#3D434F", "text_dim": "#5C6472", "text_faint": "#7A8290", "accent": "#D9480F", "accent_text": "#F5F6F8", "danger": "#DC2626", "line": "#D8DCE3", "line_strong": "#BFC6D1"}},
    "paper": {{"window_bg": "#EFECE6", "dock_bg": "#F8F6F1", "text": "#1E1B18", "text_muted": "#45403A", "text_dim": "#625C54", "text_faint": "#80796F", "accent": "#B45309", "accent_text": "#EFECE6", "danger": "#C81E1E", "line": "#D0C9BD", "line_strong": "#B8B0A2"}},
    "example.cinema-ui": {{"window_bg": "#161310", "dock_bg": "#1E1813EB", "text": "#F4EEE5", "text_muted": "#B4B9BF", "text_dim": "#8D939A", "text_faint": "#676D75", "accent": "#E7AB55", "accent_text": "#161310", "danger": "#F87171", "line": "#2A2E33", "line_strong": "#3A3F46"}},
    "example.daylight-studio": {{"window_bg": "#F7F8FA", "dock_bg": "#FFFFFF", "text": "#14181F", "text_muted": "#2F3744", "text_dim": "#454F5E", "text_faint": "#556070", "accent": "#B43B0A", "accent_text": "#F7F8FA", "danger": "#DC2626", "line": "#C4CCD8", "line_strong": "#9AA5B6"}},
    "example.nordic-glass": {{"window_bg": "#0C1118", "dock_bg": "#131C28E6", "text": "#EDF4FC", "text_muted": "#C4D6EA", "text_dim": "#A9C1DB", "text_faint": "#9BB5D2", "accent": "#67D5FA", "accent_text": "#0C1118", "danger": "#F87171", "line": "#2E4059", "line_strong": "#445C7E"}},
    "example.pot-studio": {{"window_bg": "#111315", "dock_bg": "#16191D", "text": "#ECEFF2", "text_muted": "#C9D1D9", "text_dim": "#B0BAC5", "text_faint": "#A0ABB7", "accent": "#34D399", "accent_text": "#111315", "danger": "#F87171", "line": "#383F48", "line_strong": "#525B67"}},
    "example.slate-minimal": {{"window_bg": "#0B0D10", "dock_bg": "#101318E6", "text": "#ECEFF4", "text_muted": "#C0C8D4", "text_dim": "#96A1B2", "text_faint": "#7A8598", "accent": "#60A5FA", "accent_text": "#0B0D10", "danger": "#F87171", "line": "#00000000", "line_strong": "#00000000"}},
}}
BUILTINS = {{"graphite", "oled", "studio", "glacier", "daylight", "paper"}}

def write_png(path, rgb_tuple):
    # Keep fixtures tiny but preserve the effect of a one-shot aspect fit.
    w, h = round(state["w"] / 10), round(state["h"] / 10)
    row = bytes([0] + list(rgb_tuple) * w)
    idat = zlib.compress(row * h)
    def chunk(t, d):
        c = zlib.crc32(d, zlib.crc32(t)) & 0xFFFFFFFF
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", c)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    Path(path).write_bytes(b"\\x89PNG\\r\\n\\x1a\\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b""))

for env_key in ("IRIS_CONTROL", "IRIS_SETTINGS", "IRIS_LOG_DIR", "IRIS_PLUGINS_V2", "IRIS_TEST_VAULT"):
    assert os.environ.get(env_key), f"missing isolated env {{env_key}}"

sock_path = os.environ["IRIS_CONTROL"]
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(1)
conn, _ = srv.accept()

state = {{
    "w": 1440.0,
    "h": 900.0,
    "media": None,
    "committed_generation": 0,
    "theme_id": "graphite",
    "window_frame": "standard",
    "dock_style": "standard",
    "dir_open": False,
    "renders": 10,
    "installed": set(),
    "pending_review": None,
    "watch_stats": False,
    "approved_workbenches": set(),
    "pending_workbench": None,
    "workbench": "-",
    "aux": set(),
    "hovered": False,
    "bottom_hovered": False,
    "overlay_nodes": 0,
    "timed_cues": 0,
    "storm": os.environ.get("MOCK_IRIS_STORM") == "1",
    "leak_overlay": os.environ.get("MOCK_IRIS_LEAK_OVERLAY") == "1",
    "no_consent": os.environ.get("MOCK_IRIS_NO_CONSENT") == "1",
    "consent_no_disk": os.environ.get("MOCK_IRIS_CONSENT_NO_DISK") == "1",
    "consent_no_catalog": os.environ.get("MOCK_IRIS_CONSENT_NO_CATALOG") == "1",
    "echo_unloaded_theme": os.environ.get("MOCK_IRIS_ECHO_UNLOADED_THEME") == "1",
    "mismatch_colors": os.environ.get("MOCK_IRIS_MISMATCH_COLORS") == "1",
    "shift_more_menu": os.environ.get("MOCK_IRIS_SHIFT_MORE_MENU") == "1",
}}
plugins_v2_dir = Path(os.environ["IRIS_PLUGINS_V2"])

# Inject one broken artifact per run. The rest of the matrix must still work.
FAULT_THEME = "example.cinema-ui"

def active_plugin_theme_loaded():
    tid = state["theme_id"]
    if tid in BUILTINS:
        return False
    if tid == FAULT_THEME and state["echo_unloaded_theme"]:
        return False
    return tid in state["installed"]

def effective_shell():
    frameless = state["window_frame"] == "frameless"
    cfg = {{
        "frameless": frameless,
        "titlebar_mode": "overlay_hover" if frameless and state["media"] and not state["dir_open"] else "docked",
        "hide_dividers": frameless,
        "viewport_drag_window": True,
        "fit_window_to_video": False,
        "dock_margin": None,
    }}
    if state["theme_id"] == "example.slate-minimal" and active_plugin_theme_loaded():
        cfg["hide_dividers"] = True
        cfg["dock_margin"] = 0.0
    return cfg

def emit(msg):
    sys.stderr.write(msg + "\\n")
    sys.stderr.flush()

def load_plugin_id(path_str):
    p = Path(path_str)
    if p.is_dir():
        return json.loads((p / "plugin.json").read_text(encoding="utf-8"))["id"]
    with zipfile.ZipFile(p) as zf:
        return json.loads(zf.read("plugin.json").decode("utf-8"))["id"]

buf = b""
while True:
    chunk = conn.recv(4096)
    if not chunk:
        break
    buf += chunk
    while b"\\n" in buf:
        raw, buf = buf.split(b"\\n", 1)
        line = raw.decode("utf-8").strip()
        if not line:
            continue
        parts = line.split(" ", 1)
        cmd, arg = parts[0], (parts[1].strip() if len(parts) > 1 else "")
        if cmd == "focus-window":
            emit(f"[iris/control] focus-window {{arg}} ok")
        elif cmd == "resize":
            w, h = [float(x) for x in arg.split()]
            state["w"], state["h"] = w, h
            state["renders"] += 1
            emit(f"[iris/control] resize {{w}}x{{h}}")
        elif cmd == "open":
            emit(f"[iris/control] open {{state['committed_generation']}}")
            state["committed_generation"] += 1
            state["media"] = arg
            state["renders"] += 1
        elif cmd == "interaction":
            native = state["media"].endswith(".png")
            emit("[iris/control] interaction " + json.dumps(dict(
                committed_generation=state["committed_generation"],
                media_ready=bool(state["media"]), photo_native=native, photo_upgrading=False, privacy=False,
            )))
        elif cmd == "photo-path-matches":
            matches = Path(arg).resolve() == Path(state["media"]).resolve()
            emit("[iris/control] photo-path-matches " + str(matches).lower())
        elif cmd == "get":
            if arg == "path" and state["media"]:
                emit(f"[iris/control] get path = {{state['media']}}")
            elif arg == "video-params/w" and state["media"]:
                emit("[iris/control] get video-params/w = 640")
            else:
                emit(f"[iris/control] get {{arg}} failed: unavailable")
        elif cmd == "mpv":
            emit(f"[iris/control] mpv {{arg}} ok")
        elif cmd == "plugin-start":
            ok = arg in state["installed"]
            if ok and arg == "example.watch-stats":
                state["watch_stats"] = True
                state["overlay_nodes"] = 3
                state["timed_cues"] = 1
            emit("[iris/control] plugin-start " + str(ok).lower())
        elif cmd == "workbench":
            action, _, target = arg.partition(" ")
            if action == "open" and target in state["installed"]:
                if target in state["approved_workbenches"]:
                    state["workbench"] = target
                    state["aux"].clear()
                else:
                    state["pending_workbench"] = target
            elif action == "aux" and state["workbench"] != "-":
                state["aux"].add(target)
            elif action == "exit":
                state["workbench"] = "-"
                state["aux"].clear()
            pending = str(state["pending_workbench"] is not None).lower()
            emit(f"[iris/control] workbench {{state['workbench']}} {{pending}} {{1 + len(state['aux'])}}")
        elif cmd == "plugin_dev_open":
            pid = load_plugin_id(arg)
            if pid != FAULT_THEME or not state["no_consent"]:
                state["pending_review"] = pid
            emit(f"[iris/control] plugin_dev_open {{arg}} ok review=1")
        elif cmd == "key":
            if arg == "enter" and state["pending_review"]:
                pid = state["pending_review"]
                state["pending_review"] = None
                if pid != FAULT_THEME or not state["consent_no_catalog"]:
                    state["installed"].add(pid)
                if pid != FAULT_THEME or not state["consent_no_disk"]:
                    inst_dir = plugins_v2_dir / "installed"
                    inst_dir.mkdir(parents=True, exist_ok=True)
                    (inst_dir / f"{{pid}}.json").write_text(
                        json.dumps({{"plugin_id": pid, "installation_id": "mock-inst"}}),
                        encoding="utf-8",
                    )
                state["renders"] += 1
                emit("[iris/control] key enter handled=true")
            elif arg == "enter" and state["pending_workbench"]:
                state["workbench"] = state["pending_workbench"]
                state["approved_workbenches"].add(state["workbench"])
                state["pending_workbench"] = None
                state["aux"].clear()
                state["renders"] += 1
                emit("[iris/control] key enter handled=true")
            elif arg == "enter":
                # Simulate workspace cycle_window_size binding eating Enter when no consent is open!
                emit("[iris/control] key enter handled=true")
            elif arg == "secondary-alt-shift-r":
                state["theme_id"] = "graphite"
                state["window_frame"] = "standard"
                state["dock_style"] = "standard"
                if not state["leak_overlay"]:
                    state["overlay_nodes"] = 0
                    state["timed_cues"] = 0
                state["renders"] += 1
                emit("[iris/control] key secondary-alt-shift-r handled=true")
            elif arg == "i":
                state["info"] = not state.get("info", False)
                emit("[iris/control] key i handled=true")
            elif arg == "tab":
                state["dir_open"] = not state["dir_open"]
                state["renders"] += 1
                emit("[iris/control] key tab handled=true")
            else:
                emit(f"[iris/control] key {{arg}} handled=false")
        elif cmd == "set_theme":
            if arg in BUILTINS or arg in state["installed"]:
                state["theme_id"] = arg
                state["renders"] += 1
                emit(f"[iris/control] set_theme {{arg}} ok")
            else:
                emit(f"[iris/control] set_theme {{arg}} failed: denied")
        elif cmd == "set_window_frame":
            if arg == "frameless" and state["window_frame"] != arg and state["media"]:
                state["h"] = round(state["w"] * 9 / 16)
            state["window_frame"] = arg
            state["hovered"] = False
            state["bottom_hovered"] = False
            state["renders"] += 1
            emit(f"[iris/control] set_window_frame {{arg}} ok")
        elif cmd == "set_dock_style":
            if arg in ("standard", "floating"):
                state["dock_style"] = arg
                state["hovered"] = False
                state["bottom_hovered"] = False
                state["renders"] += 1
                emit(f"[iris/control] set_dock_style {{arg}} ok")
            else:
                emit(f"[iris/control] set_dock_style {{arg}} failed: invalid")
        elif cmd == "move":
            x, y = [float(v) for v in arg.split()]
            state["hovered"] = y <= 44.0
            in_bottom = y >= (state["h"] - 48.0)
            state["bottom_hovered"] = in_bottom and (not state["dir_open"] or x >= 280.0)
            emit(f"[iris/control] move {{x}} {{y}}")
        elif cmd == "snap":
            bg = THEMES[state["theme_id"]]["window_bg"].lstrip("#")
            rgb = (int(bg[0:2], 16), int(bg[2:4], 16), int(bg[4:6], 16))
            write_png(arg, rgb)
            emit(f"[iris/control] snap {{arg}} ok")
        elif cmd == "ui":
            consent_str = "true" if state["pending_review"] else "false"
            emit(f"[iris/control] ui theme={{state['theme_id']}} modal=false consent={{consent_str}} tb_hover={{str(state['hovered']).lower()}} toast=None")
        elif cmd == "ui_json":
            if state["storm"]:
                state["renders"] += 1
            sh = effective_shell()
            w, h = state["w"], state["h"]
            sb_w = 280.0
            dock_vis = state["media"] is not None and state["bottom_hovered"]
            title_vis = sh["titlebar_mode"] == "docked" or state["hovered"]
            dock_h = 36.0 if state["window_frame"] == "frameless" else 44.0
            dock_x = sb_w if state["dir_open"] else 0.0
            dock_w = max(0.0, w - dock_x)
            dock = {{"x": dock_x, "y": h - dock_h, "w": dock_w, "h": dock_h}} if dock_vis else None
            more_y = (h - 8.0) if state["shift_more_menu"] else (h - 36.0)
            more = {{"x": w - 68.0, "y": more_y, "w": 28.0, "h": 28.0}} if dock_vis else None
            def control(x):
                return {{"x": x, "y": 4., "w": 28., "h": 28.}} if title_vis else None
            toolbar_active = bool(state["watch_stats"] and dock_vis)
            loaded = active_plugin_theme_loaded()
            if state["theme_id"] in BUILTINS:
                colors = THEMES[state["theme_id"]]
            elif loaded and (state["theme_id"] != FAULT_THEME or not state["mismatch_colors"]):
                colors = THEMES[state["theme_id"]]
            else:
                colors = THEMES["graphite"]
            payload = {{
                "theme_id": state["theme_id"],
                "active_plugin_theme_loaded": loaded,
                "window_frame": state["window_frame"],
                "dock_style": state["dock_style"],
                "directory_open": state["dir_open"],
                "dock_visible": dock_vis,
                "chrome_visible": True,
                "consent_open": state["pending_review"] is not None,
                "installed_plugins": sorted(state["installed"]),
                "renders": state["renders"],
                "window": {{"w": w, "h": h}},
                "shell": {{
                    "frameless": sh["frameless"],
                    "titlebar_mode": sh["titlebar_mode"],
                    "titlebar_visible": title_vis,
                    "hide_dividers": sh["hide_dividers"],
                    "viewport_drag_window": sh["viewport_drag_window"],
                    "fit_window_to_video": sh["fit_window_to_video"],
                    "effective_sidebar_width": sb_w,
                    "floating_dock_max_width": None,
                    "dock_margin": sh["dock_margin"],
                }},
                "colors": colors,
                "sizes": {{"titlebar_h": 36}},
                "ui_size": "small",
                "layout_scale": 1.,
                "bounds": {{
                    "info": [12, 48, 330, 240] if state.get("info") else None,
                    "settings": control(w - 36.),
                    "frame_toggle": control(w - 68.),
                    "presets": control(w - 100.),
                    "sidebar_toggle": control(76.),
                    "dock": dock,
                    "more_menu": more,
                    "app_menu": None,
                }},
                "plugins": {{
                    "toolbar_total": 2 if state["watch_stats"] else 0,
                    "toolbar_visible": 2 if toolbar_active else 0,
                    "toolbar_inline": toolbar_active,
                    "toolbar_buttons": [
                        {{"plugin_id": "stats", "id": str(i), "action_id": str(i),
                          "bounds": [dock_x + 10 + i * 32, h - dock_h + 2, 28, 28]}}
                        for i in range(2) if toolbar_active
                    ],
                    "toolbar_overflow_buttons": [],
                    "status_total": 1 if state["watch_stats"] else 0,
                    "status_visible": 1 if toolbar_active and dock_w >= 760 else 0,
                    "overlay_nodes": state["overlay_nodes"],
                    "timed_cues": state["timed_cues"],
                }},
            }}
            emit("[iris/control] ui_json " + json.dumps(payload, separators=(",", ":")))
        elif cmd == "quit":
            conn.close()
            srv.close()
            sys.exit(0)
        else:
            emit(f"[iris/control] unknown command: {{line}}")
"""


class EndToEndMockIpcTests(unittest.TestCase):
    def _write_mock_iris_and_watch_stats(self, root: Path) -> tuple[Path, Path]:
        fake_bin = root / "mock-iris"
        fake_bin.write_text(_MOCK_IRIS_SCRIPT.format(python=sys.executable), encoding="utf-8")
        fake_bin.chmod(fake_bin.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

        plugins_dir = root / "plugins"
        plugins_dir.mkdir()
        ws_archive = plugins_dir / "example.watch-stats.irisplugin"
        with zipfile.ZipFile(ws_archive, "w", compression=zipfile.ZIP_STORED) as zf:
            zf.writestr(
                "plugin.json",
                json.dumps({"id": "example.watch-stats", "entry": "plugin.wasm"}),
            )
            zf.writestr("plugin.wasm", b"\x00asm\x01\x00\x00\x00")
        return fake_bin, plugins_dir

    def test_full_sweep_and_redraw_storm_detection(self):
        if os.name == "nt":
            self.skipTest("Unix domain socket mock IPC test")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            fake_bin, plugins_dir = self._write_mock_iris_and_watch_stats(root)
            report_ok = root / "report-ok.json"

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = harness.main(
                    [
                        "--bin",
                        str(fake_bin),
                        "--plugins-dir",
                        str(plugins_dir),
                        "--output-report",
                        str(report_ok),
                        "--idle-wait",
                        "0.02",
                        "--settle-ms",
                        "0",
                        "--timeout",
                        "10",
                    ]
                )
            data = json.loads(report_ok.read_text(encoding="utf-8"))
            self.assertEqual(code, 0, msg=f"unexpected failures: {data.get('failures')}")
            self.assertTrue(data["ok"])
            self.assertEqual(data["stages"]["matrix_sweep"]["total"], 132)
            self.assertEqual(data["stages"]["matrix_sweep"]["passed"], 132)
            self.assertTrue(data["stages"]["frameless_shell"]["ok"])
            self.assertEqual(data["stages"]["frameless_shell"]["theme_id"], "example.slate-minimal")
            self.assertTrue(data["stages"]["reset_appearance"]["ok"])
            self.assertEqual(data["stages"]["reset_appearance"]["metrics"]["baseline_vs_restored_mad"], 0.0)
            self.assertGreater(data["stages"]["reset_appearance"]["metrics"]["baseline_vs_changed_mad"], 100.0)
            self.assertTrue(data["stages"]["plugins_and_idle"]["watch_stats_loaded"])
            self.assertTrue(data["stages"]["workbench_windows"]["ok"])
            self.assertEqual(data["stages"]["plugins_and_idle"]["renders_delta"], 0)

            # Verify a leaked overlay after ResetAppearance and a hidden-panel redraw storm
            # both cause exit code 1 with clear diagnostics (run in isolated subprocesses concurrently).
            with ThreadPoolExecutor(max_workers=2) as pool:
                leak_fut = pool.submit(
                    self._run_mock_subprocess_with_env,
                    fake_bin,
                    plugins_dir,
                    root / "report-leak.json",
                    {"MOCK_IRIS_LEAK_OVERLAY": "1"},
                )
                storm_fut = pool.submit(
                    self._run_mock_subprocess_with_env,
                    fake_bin,
                    plugins_dir,
                    root / "report-storm.json",
                    {"MOCK_IRIS_STORM": "1"},
                )
                leak_code, leak_data = leak_fut.result()
                storm_code, storm_data = storm_fut.result()

            self.assertEqual(leak_code, 1)
            self.assertFalse(leak_data["ok"])
            self.assertTrue(
                any("overlay_nodes" in msg for msg in leak_data["failures"]),
                msg=leak_data["failures"],
            )

            self.assertEqual(storm_code, 1)
            self.assertFalse(storm_data["ok"])
            self.assertTrue(
                any("redraw storm" in msg for msg in storm_data["failures"]),
                msg=storm_data["failures"],
            )

    def _run_mock_subprocess_with_env(
        self,
        fake_bin: Path,
        plugins_dir: Path,
        report_path: Path,
        env_overrides: dict[str, str],
    ) -> tuple[int, dict]:
        env = dict(os.environ)
        env.update(env_overrides)
        proc = subprocess.run(
            [
                sys.executable,
                "-B",
                str(SCRIPT_DIR / "plugin-ui-harness.py"),
                "--bin",
                str(fake_bin),
                "--plugins-dir",
                str(plugins_dir),
                "--output-report",
                str(report_path),
                "--skip-snap",
                "--idle-wait",
                "0",
                "--settle-ms",
                "0",
                # Use the full sweep IPC budget even when a single consent or theme times out.
                "--timeout",
                "10",
            ],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        if not report_path.is_file():
            raise AssertionError(
                f"harness exited {proc.returncode} without writing {report_path.name}:\n{proc.stdout}"
            )
        return proc.returncode, json.loads(report_path.read_text(encoding="utf-8"))

    def test_issue_156_and_153_fault_injection_fail_closed_over_mock_ipc(self):
        if os.name == "nt":
            self.skipTest("Unix domain socket mock IPC test")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            fake_bin, plugins_dir = self._write_mock_iris_and_watch_stats(root)
            cases = [
                # 1. Consent never opens (even though workspace Enter reports handled=true) -> fail closed!
                ("no-consent.json", {"MOCK_IRIS_NO_CONSENT": "1"}, ("never opened",)),
                # 2. Consent closes without writing plugins-v2/installed/<id>.json on disk -> fail closed!
                ("no-disk.json", {"MOCK_IRIS_CONSENT_NO_DISK": "1"}, ("disk record check failed",)),
                # 3. Consent closes & writes disk record, but host never reports <id> in installed_plugins -> fail closed!
                (
                    "no-catalog.json",
                    {"MOCK_IRIS_CONSENT_NO_CATALOG": "1"},
                    ("missing from ui_json.installed_plugins",),
                ),
                # 4. Theme ID echoed while active_plugin_theme_loaded stays False -> fail closed!
                (
                    "unloaded-theme.json",
                    {"MOCK_IRIS_ECHO_UNLOADED_THEME": "1"},
                    ("active_plugin_theme_loaded=False",),
                ),
                # 5. Theme ID echoed & active_plugin_theme_loaded=True, but colors still graphite -> fail closed!
                ("mismatch-colors.json", {"MOCK_IRIS_MISMATCH_COLORS": "1"}, ("colors.window_bg",)),
                # 6. Issue #153 regression: more_menu shifted below dock -> fail closed!
                (
                    "shifted-more.json",
                    {"MOCK_IRIS_SHIFT_MORE_MENU": "1"},
                    ("bounds.more_menu", "bounds.dock"),
                ),
            ]
            # Cap concurrency to avoid overloading 3-core CI runners (each case spawns harness + mock-iris).
            with ThreadPoolExecutor(max_workers=min(3, len(cases))) as pool:
                futures = [
                    (
                        env_overrides, expected_tokens,
                        pool.submit(
                            self._run_mock_subprocess_with_env,
                            fake_bin,
                            plugins_dir,
                            root / report_name,
                            env_overrides,
                        ),
                    )
                    for report_name, env_overrides, expected_tokens in cases
                ]
                for fault, expected_tokens, fut in futures:
                    code, data = fut.result()
                    self.assertEqual(code, 1)
                    self.assertFalse(data["ok"])
                    self.assertIn("stages", data, msg=data["failures"])
                    if "MOCK_IRIS_SHIFT_MORE_MENU" not in fault:
                        themes = data["stages"]["plugin_loading"]["example_themes"]
                        self.assertEqual([tid for tid, result in themes.items() if not result["ok"]],
                                         ["example.cinema-ui"], msg=data["failures"])
                        self.assertTrue(data["stages"]["matrix_sweep"]["ok"], msg=data["failures"])
                    self.assertTrue(
                        any(all(tok in msg for tok in expected_tokens) for msg in data["failures"]),
                        msg=data["failures"],
                    )

    def test_missing_watch_stats_under_explicit_plugins_dir_and_stage5_ipc_reject_fail_closed(self):
        if os.name == "nt":
            self.skipTest("Unix domain socket mock IPC test")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            fake_bin, plugins_dir = self._write_mock_iris_and_watch_stats(root)

            # 1. Explicit --plugins-dir missing example.watch-stats MUST fail closed (IR-125)
            empty_plugins = root / "plugins-without-watch-stats"
            empty_plugins.mkdir()
            code, data = self._run_mock_subprocess_with_env(
                fake_bin,
                empty_plugins,
                root / "missing-watch-stats.json",
                {},
            )
            self.assertEqual(code, 1)
            self.assertFalse(data["ok"])
            self.assertTrue(
                any("watch_stats_load:" in f and "example.watch-stats" in f for f in data["failures"]),
                msg=data["failures"],
            )

            # 2. Stage 5 rejecting set_window_frame 'frameless' MUST fail closed even with --skip-snap (IR-125)
            orig_script = fake_bin.read_text(encoding="utf-8")
            self.assertIn('elif cmd == "set_window_frame":', orig_script)
            self.assertIn('elif arg == "i":', orig_script)
            reject_script = orig_script.replace(
                '            elif arg == "i":\n',
                '            elif arg == "i":\n'
                '                state["saw_inspector"] = True\n',
                1,
            ).replace(
                '        elif cmd == "set_window_frame":\n',
                '        elif cmd == "set_window_frame":\n'
                '            if os.environ.get("MOCK_REJECT_STAGE5_FRAME") == "1" and state.get("saw_inspector") and arg == "frameless":\n'
                '                emit(f"[iris/control] set_window_frame {arg} failed: rejected")\n'
                '                continue\n',
                1,
            )
            reject_bin = root / "mock-iris-stage5-reject.py"
            reject_bin.write_text(reject_script, encoding="utf-8")
            reject_bin.chmod(0o755)
            code2, data2 = self._run_mock_subprocess_with_env(
                reject_bin,
                plugins_dir,
                root / "stage5-reject.json",
                {"MOCK_REJECT_STAGE5_FRAME": "1"},
            )
            self.assertEqual(code2, 1)
            self.assertFalse(data2["ok"])
            self.assertTrue(data2["stages"]["matrix_sweep"]["ok"], msg=data2["failures"])
            self.assertTrue(data2["stages"]["frameless_shell"]["ok"], msg=data2["failures"])
            self.assertFalse(data2["stages"]["reset_appearance"]["ok"])
            self.assertTrue(
                any("pre-reset set_window_frame 'frameless' rejected" in f for f in data2["failures"]),
                msg=data2["failures"],
            )


class _StubHarnessSession:
    """In-memory IrisHarnessSession stand-in for cross-platform unit tests of install & theme guards."""

    def __init__(self, plugins_v2_dir: Path, *, snapshots: list[dict], enter_handled: bool = True):
        self.plugins_v2_dir = plugins_v2_dir
        self.timeout = 2.0
        self._snapshots = list(snapshots)
        self._snap_idx = 0
        self._enter_handled = enter_handled
        self.sent_commands: list[str] = []
        self.sent_keys: list[str] = []
        self.on_enter: object | None = None

    def send(self, command: str) -> None:
        self.sent_commands.append(command)

    def wait_for(self, prefixes, timeout=None):
        prefix = prefixes[0] if isinstance(prefixes, tuple) else prefixes
        if prefix.startswith("[iris/control] plugin_dev_open"):
            return 0.0, "[iris/control] plugin_dev_open /fake ok review=1"
        if prefix.startswith("[iris/control] ui"):
            return 0.0, "[iris/control] ui theme=graphite modal=false consent=false toast=None"
        return 0.0, f"{prefix} ok"

    def query_ui_json(self) -> dict:
        snap = self._snapshots[min(self._snap_idx, len(self._snapshots) - 1)]
        if self._snap_idx < len(self._snapshots) - 1:
            self._snap_idx += 1
        return snap

    def send_key(self, keystroke: str) -> bool:
        self.sent_keys.append(keystroke)
        if callable(self.on_enter):
            self.on_enter()
        return self._enter_handled

    def set_theme(self, theme_id: str, settle_s: float = 0.0) -> tuple[bool, str]:
        self.sent_commands.append(f"set_theme {theme_id}")
        return True, f"[iris/control] set_theme {theme_id} ok"

    def _safe_ui_summary(self) -> str:
        return "[iris/control] ui theme=graphite modal=false consent=false toast=None"


class DirectGuardUnitTests(unittest.TestCase):
    def test_native_readiness_requires_committed_nonprivate_matching_photo(self):
        session = object.__new__(harness.IrisHarnessSession)
        path = Path("an image.png")
        session.get_prop = Mock(side_effect=AssertionError("stale mpv path"))
        state = dict(media_ready=True, photo_native=True, photo_upgrading=False, privacy=False)
        for changed, matches, ready in [
            ({"media_ready": False}, True, False),
            ({"photo_upgrading": True}, True, False),
            ({"privacy": True}, True, False),
            ({}, False, False),
            ({}, True, True),
        ]:
            with self.subTest(changed=changed, matches=matches):
                session.send = Mock()
                replies = iter((state | changed, matches))
                session.wait_for = lambda prefix: (0, prefix + json.dumps(next(replies)))
                self.assertIs(session.media_is_ready(path), ready)
                expected = [call("interaction")]
                if not changed:
                    expected.append(call(f"photo-path-matches {path.resolve()}"))
                self.assertEqual(session.send.call_args_list, expected)

    def test_video_readiness_requires_matching_mpv_path_and_size(self):
        session = object.__new__(harness.IrisHarnessSession)
        path = Path("test.mp4")
        session.send = Mock()
        state = dict(media_ready=True, photo_native=False)
        session.wait_for = lambda prefix: (0, prefix + json.dumps(state))
        for current, width, ready in [("previous.mp4", "10", False), (str(path), None, False),
                                      (str(path), "1920", True)]:
            with self.subTest(current=current, width=width):
                session.get_prop = {"path": current, "video-params/w": width}.get
                self.assertIs(session.media_is_ready(path), ready)

    def test_reopening_same_video_waits_for_a_new_commit(self):
        session = object.__new__(harness.IrisHarnessSession)
        path = Path("same.mp4")
        session.send = Mock()
        session.get_prop = Mock(side_effect={"path": str(path), "video-params/w": "640"}.get)
        # The old video can still be ready after a failed preparation advances
        # photo_generation. Only a new committed item can satisfy open.
        old = dict(media_ready=True, photo_native=False, photo_generation=9, committed_generation=7)
        current = dict(old, photo_generation=11, committed_generation=11)
        replies = iter([7, old, dict(current, media_ready=False), current])
        session.wait_for = lambda prefix, **kw: (0, prefix + json.dumps(next(replies)))
        with patch.object(harness.time, "sleep"):
            session.open_and_wait(path, timeout=1)
        self.assertEqual(session.send.call_args_list, [call(f"open {path}")] + [call("interaction")] * 3)
        self.assertEqual(session.get_prop.call_args_list, [call("path"), call("video-params/w")])

    def test_reveal_dock_waits_for_visibility_and_layout_together(self):
        session = object.__new__(harness.IrisHarnessSession)
        session.timeout = 1
        session.move_mouse = Mock()
        measured = {"dock": [0, 500, 960, 40]}
        window = {"w": 960, "h": 540}
        painted = dict(window=window, dock_visible=True, bounds=measured)
        session.query_ui_json = Mock(side_effect=[
            {"window": window},
            dict(window=window, dock_visible=False, bounds=measured),
            dict(window=window, dock_visible=True, bounds={"dock": None}),
            painted,
        ])
        with patch.object(harness.time, "sleep"):
            self.assertIs(session.reveal_dock(), painted)
        self.assertEqual(session.move_mouse.call_args_list, [call(468, 530), call(480, 530)])

    def test_shell_transition_requires_a_new_paint_and_targets_the_resized_dock(self):
        session = object.__new__(harness.IrisHarnessSession)
        session.timeout = 1
        session.move_mouse = Mock()
        stale = dict(window={"w": 960, "h": 540}, renders=192, dock_visible=True,
                     bounds={"dock": [0, 500, 960, 40]})
        painted = dict(window={"w": 800, "h": 450}, renders=193, dock_visible=True,
                       bounds={"dock": [0, 410, 800, 40]})
        session.query_ui_json = Mock(side_effect=[stale, stale, painted, painted])
        with patch.object(harness.time, "sleep"):
            self.assertIs(session.reveal_dock(after_render=192), painted)
        self.assertEqual(session.move_mouse.call_args_list,
                         [call(468, 530), call(480, 530), call(388, 440), call(400, 440)])

    def test_surface_diagnostic_never_echoes_the_log_or_media_path(self):
        session = object.__new__(harness.IrisHarnessSession)
        session.stderr_tail = ["opening /tmp/private.png", "video surface failed: CGLChoosePixelFormat failed secret"]
        with patch.object(session, "close"), contextlib.redirect_stderr(io.StringIO()) as output:
            session.__exit__(None, None, None)
            self.assertEqual("", output.getvalue())
            session.__exit__(RuntimeError, None, None)
        self.assertEqual("Iris startup diagnostic: CGLChoosePixelFormat failed\n", output.getvalue())

    def test_profile_requires_a_live_temporary_directory_before_launch(self):
        profile = tempfile.TemporaryDirectory(prefix="iris-profile-guard-")
        with patch.object(harness.subprocess, "Popen") as popen:
            with profile as folder:
                # Path.name is only the basename and would redirect writes to the cwd.
                for invalid in (Path(folder), folder):
                    with self.subTest(profile=invalid), self.assertRaisesRegex(TypeError, "TemporaryDirectory"):
                        harness.IrisHarnessSession(Path("iris"), profile=invalid)
            with self.assertRaisesRegex(ValueError, "profile"):
                harness.IrisHarnessSession(Path("iris"), profile=profile)
            popen.assert_not_called()

    def _write_theme_dir(self, root: Path, plugin_id: str = "example.cinema-ui") -> Path:
        dev_dir = root / "cinema-ui"
        dev_dir.mkdir(parents=True, exist_ok=True)
        (dev_dir / "plugin.json").write_text(
            json.dumps(
                {
                    "id": plugin_id,
                    "version": "0.1.0",
                    "api_version": "0.0.2",
                    "entry": None,
                    "permissions": ["ui_theme"],
                    "theme": {"window_bg": "#161310", "dock_bg": "#1E1813EB"},
                }
            ),
            encoding="utf-8",
        )
        return dev_dir

    def test_install_dev_plugin_never_sends_enter_when_consent_never_opens(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            artifact = self._write_theme_dir(root)
            stub = _StubHarnessSession(
                root / "plugins-v2",
                snapshots=[_make_snapshot(consent_open=False, installed_plugins=[])],
                enter_handled=True,
            )
            with self.assertRaises(TimeoutError) as ctx:
                harness.IrisHarnessSession.install_dev_plugin(
                    stub, artifact, approve_timeout=0.04, settle_s=0.0
                )
            self.assertIn("never opened", str(ctx.exception))
            self.assertEqual(stub.sent_keys, [], "must never send 'enter' before consent_open is True")

    def test_install_dev_plugin_fails_if_consent_never_closes_after_enter(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            artifact = self._write_theme_dir(root)
            stub = _StubHarnessSession(
                root / "plugins-v2",
                snapshots=[_make_snapshot(consent_open=True, installed_plugins=[])],
                enter_handled=True,
            )
            with self.assertRaises(TimeoutError) as ctx:
                harness.IrisHarnessSession.install_dev_plugin(
                    stub, artifact, approve_timeout=0.04, settle_s=0.0
                )
            self.assertIn("never closed", str(ctx.exception))
            self.assertEqual(stub.sent_keys, ["enter"])

    def test_install_dev_plugin_requires_both_disk_record_and_installed_plugins(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            artifact = self._write_theme_dir(root)
            p2 = root / "plugins-v2"

            # Missing disk record even when installed_plugins contains id
            stub_no_disk = _StubHarnessSession(
                p2,
                snapshots=[
                    _make_snapshot(consent_open=True, installed_plugins=[]),
                    _make_snapshot(consent_open=False, installed_plugins=["example.cinema-ui"]),
                ],
            )
            with self.assertRaises(RuntimeError) as ctx1:
                harness.IrisHarnessSession.install_dev_plugin(
                    stub_no_disk, artifact, approve_timeout=0.04, settle_s=0.0
                )
            self.assertIn("disk record check failed", str(ctx1.exception))

            # Disk record exists but installed_plugins omits id
            rec = p2 / "installed" / "example.cinema-ui.json"
            rec.parent.mkdir(parents=True, exist_ok=True)
            rec.write_text(json.dumps({"plugin_id": "example.cinema-ui"}), encoding="utf-8")
            stub_no_host = _StubHarnessSession(
                p2,
                snapshots=[
                    _make_snapshot(consent_open=True, installed_plugins=[]),
                    _make_snapshot(consent_open=False, installed_plugins=[]),
                ],
            )
            with self.assertRaises(RuntimeError) as ctx2:
                harness.IrisHarnessSession.install_dev_plugin(
                    stub_no_host, artifact, approve_timeout=0.04, settle_s=0.0
                )
            self.assertIn("missing from ui_json.installed_plugins", str(ctx2.exception))

            # Both disk record and installed_plugins present -> succeeds!
            stub_ok = _StubHarnessSession(
                p2,
                snapshots=[
                    _make_snapshot(consent_open=False, installed_plugins=[]),
                    _make_snapshot(consent_open=True, installed_plugins=[]),
                    _make_snapshot(consent_open=False, installed_plugins=["example.cinema-ui"]),
                ],
            )
            installed_id = harness.IrisHarnessSession.install_dev_plugin(
                stub_ok, artifact, approve_timeout=0.5, settle_s=0.0
            )
            self.assertEqual(installed_id, "example.cinema-ui")
            self.assertEqual(stub_ok.sent_keys, ["enter"])

    def test_select_theme_with_retry_rejects_unloaded_or_color_mismatched_plugin_theme(self):
        expected = {"window_bg": "#161310", "dock_bg": "#1E1813EB"}
        with tempfile.TemporaryDirectory() as td:
            p2 = Path(td) / "plugins-v2"

            # 1. Echoed theme_id with active_plugin_theme_loaded=False -> rejected
            stub_unloaded = _StubHarnessSession(
                p2,
                snapshots=[
                    _make_snapshot(
                        theme_id="example.cinema-ui",
                        active_plugin_theme_loaded=False,
                        colors={"window_bg": "#161310", "dock_bg": "#1E1813EB"},
                    )
                ],
            )
            with self.assertRaises(RuntimeError) as ctx1:
                harness._select_theme_with_retry(
                    stub_unloaded,
                    "example.cinema-ui",
                    timeout=0.04,
                    settle_s=0.0,
                    expected_colors=expected,
                )
            self.assertIn("active_plugin_theme_loaded=False", str(ctx1.exception))

            # 2. active_plugin_theme_loaded=True but graphite fallback colors -> rejected
            stub_wrong_color = _StubHarnessSession(
                p2,
                snapshots=[
                    _make_snapshot(
                        theme_id="example.cinema-ui",
                        active_plugin_theme_loaded=True,
                        colors={"window_bg": "#0E0F11", "dock_bg": "#0E0F11"},
                    )
                ],
            )
            with self.assertRaises(RuntimeError) as ctx2:
                harness._select_theme_with_retry(
                    stub_wrong_color,
                    "example.cinema-ui",
                    timeout=0.04,
                    settle_s=0.0,
                    expected_colors=expected,
                )
            self.assertIn("colors.window_bg='#0E0F11' != expected '#161310'", str(ctx2.exception))

            # 3. Transient unloaded state then loaded + matching colors -> retries and succeeds
            stub_eventual = _StubHarnessSession(
                p2,
                snapshots=[
                    _make_snapshot(
                        theme_id="example.cinema-ui",
                        active_plugin_theme_loaded=False,
                        colors={"window_bg": "#0E0F11", "dock_bg": "#0E0F11"},
                    ),
                    _make_snapshot(
                        theme_id="example.cinema-ui",
                        active_plugin_theme_loaded=True,
                        colors={"window_bg": "#161310", "dock_bg": "#1E1813EB"},
                    ),
                ],
            )
            snap = harness._select_theme_with_retry(
                stub_eventual,
                "example.cinema-ui",
                timeout=1.0,
                settle_s=0.0,
                expected_colors=expected,
            )
            self.assertEqual(snap["theme_id"], "example.cinema-ui")
            self.assertTrue(snap["active_plugin_theme_loaded"])

    def test_harness_session_exit_fails_closed_on_nonzero_exit_or_quit_timeout(self):
        class _FakePrivate:
            def __init__(self):
                self.cleaned = False

            def cleanup(self):
                self.cleaned = True

        class _FakeControl:
            def __init__(self):
                self.closed = False

            def close(self):
                self.closed = True

        def _make_session(proc, *, send_raises=None):
            s = object.__new__(harness.IrisHarnessSession)
            s.proc = proc
            s.control = _FakeControl()
            s.reader = None
            s._log_fh = None
            s.endpoint = ""
            s.private = _FakePrivate()
            s.stderr_tail = []
            if send_raises is not None:
                s.send = lambda cmd: (_ for _ in ()).throw(send_raises)
            else:
                s.send = lambda cmd: None
            return s

        # 1. Clean exit (returncode == 0) succeeds and cleans up
        class _CleanProc:
            returncode = 0

            def poll(self):
                return None

            def wait(self, timeout=None):
                return 0

            def kill(self):
                raise AssertionError("should not kill clean proc")

        s_ok = _make_session(_CleanProc())
        with s_ok:
            pass
        self.assertTrue(s_ok.private.cleaned)

        # 2. Non-zero exit code on quit MUST raise RuntimeError on __exit__ (IR-139)
        class _CrashProc:
            returncode = 101

            def poll(self):
                return None

            def wait(self, timeout=None):
                return 101

            def kill(self):
                pass

        s_crash = _make_session(_CrashProc())
        with self.assertRaisesRegex(RuntimeError, "non-zero status 101"):
            with s_crash:
                pass
        self.assertTrue(s_crash.private.cleaned)

        # 3. Timeout waiting for quit MUST kill and raise RuntimeError on __exit__ (IR-139)
        class _HungProc:
            def __init__(self):
                self.killed = False
                self.returncode = -9

            def poll(self):
                return None

            def wait(self, timeout=None):
                if not self.killed:
                    raise subprocess.TimeoutExpired("iris", timeout or 5)
                return -9

            def kill(self):
                self.killed = True

        hung = _HungProc()
        s_hung = _make_session(hung)
        with self.assertRaisesRegex(RuntimeError, "did not exit cleanly after quit"):
            with s_hung:
                pass
        self.assertTrue(hung.killed)
        self.assertTrue(s_hung.private.cleaned)

        # 4. In-body exception MUST NOT be masked by non-zero exit during cleanup
        s_body = _make_session(_CrashProc())
        with self.assertRaisesRegex(ValueError, "body failure"):
            with s_body:
                raise ValueError("body failure")
        self.assertTrue(s_body.private.cleaned)


if __name__ == "__main__":
    unittest.main()
