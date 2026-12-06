#!/usr/bin/env python3
"""Unit tests for scripts/plugin-ui-harness.py validation, codecs, and CLI helpers."""

from __future__ import annotations

import contextlib
import copy
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import os
from pathlib import Path
import stat
import struct
import sys
import tempfile
import unittest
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
        "chrome_style_pref": "auto",
        "effective_chrome_style": "standard",
        "directory_open": False,
        "sidebar_tabs": ["files", "sources", "queue"],
        "dock_visible": True,
        "chrome_visible": True,
        "renders": 14,
        "window": {"w": 1440.0, "h": 900.0},
        "shell": {
            "minimal": False,
            "titlebar_mode": "docked",
            "titlebar_hidden": False,
            "titlebar_visible": True,
            "dock_mode": "docked",
            "hide_dividers": False,
            "sidebar_entries": "auto",
            "sidebar_entries_visible": False,
            "viewport_drag_window": False,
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
            "sidebar_toggle": {"x": 80.0, "y": 4.0, "w": 28.0, "h": 28.0},
            "dock": {"x": 0.0, "y": 856.0, "w": 1440.0, "h": 44.0},
            "more_menu": {"x": 1364.0, "y": 864.0, "w": 28.0, "h": 28.0},
            "app_menu": None,
        },
        "plugins": {
            "toolbar_total": 0,
            "toolbar_visible": 0,
            "status_total": 0,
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
        self.assertTrue(
            harness.bounds_within_window({"x": 10, "y": 10, "width": 50, "height": 20}, {"width": 560, "height": 320})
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
                expected_effective_chrome_style="standard",
            ),
            [],
        )

        # Translucent floating cinema-ui
        cinema = _make_snapshot(
            theme_id="example.cinema-ui",
            chrome_style_pref="auto",
            effective_chrome_style="floating",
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
                expected_effective_chrome_style="floating",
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
                "toolbar_total": 6,
                "toolbar_visible": 5,
                "status_total": 0,
                "overlay_nodes": 0,
                "timed_cues": 0,
            },
        )
        errs = harness.validate_ui_snapshot(
            overlapping,
            require_plugins_tab=True,
            min_status_total=1,
        )
        self.assertTrue(any("settings" in e and "sidebar_toggle" in e for e in errs), msg=errs)
        self.assertTrue(any("overlaps bounds.dock" in e for e in errs), msg=errs)
        self.assertTrue(any("toolbar_visible=5 exceeds cap 4" in e for e in errs), msg=errs)
        self.assertTrue(any("'plugins' tab" in e for e in errs), msg=errs)
        self.assertTrue(any("status_total=0 < expected minimum 1" in e for e in errs), msg=errs)

    def test_expected_effective_chrome_style_precedence(self):
        self.assertEqual(harness.expected_effective_chrome_style("graphite", "auto"), "standard")
        self.assertEqual(harness.expected_effective_chrome_style("example.cinema-ui", "auto"), "floating")
        self.assertEqual(harness.expected_effective_chrome_style("example.pot-studio", "auto"), "dual_row")
        self.assertEqual(harness.expected_effective_chrome_style("example.daylight-studio", "auto"), "standard")
        self.assertEqual(harness.expected_effective_chrome_style("example.slate-minimal", "auto"), "minimal")
        self.assertEqual(harness.expected_effective_chrome_style("example.cinema-ui", "standard"), "standard")
        self.assertEqual(harness.expected_effective_chrome_style("example.slate-minimal", "standard"), "standard")
        self.assertEqual(harness.expected_effective_chrome_style("graphite", "dual_row"), "dual_row")
        self.assertEqual(harness.expected_effective_chrome_style("graphite", "minimal"), "minimal")

        slate_auto = harness.expected_shell_contract("example.slate-minimal", "auto")
        self.assertTrue(slate_auto["minimal"])
        self.assertEqual(slate_auto["titlebar_mode"], "hidden")
        self.assertTrue(slate_auto["titlebar_hidden"])
        self.assertEqual(slate_auto["dock_mode"], "bottom_hover")
        self.assertTrue(slate_auto["hide_dividers"])
        self.assertEqual(slate_auto["sidebar_entries"], "bottom")
        self.assertTrue(slate_auto["viewport_drag_window"])
        self.assertEqual(slate_auto["dock_margin"], 0.0)

        # Explicit user preference overrides declarative `theme.shell`.
        slate_standard = harness.expected_shell_contract("example.slate-minimal", "standard")
        self.assertFalse(slate_standard["minimal"])
        self.assertEqual(slate_standard["titlebar_mode"], "docked")
        self.assertFalse(slate_standard["hide_dividers"])
        self.assertIsNone(slate_standard["dock_margin"])

    def test_minimal_slate_shell_probes_and_reset_appearance_overlay_clear(self):
        slate_closed = _make_snapshot(
            theme_id="example.slate-minimal",
            chrome_style_pref="auto",
            effective_chrome_style="minimal",
            directory_open=False,
            dock_visible=True,
            shell={
                "minimal": True,
                "titlebar_mode": "hidden",
                "titlebar_hidden": True,
                "titlebar_visible": False,
                "dock_mode": "bottom_hover",
                "hide_dividers": True,
                "sidebar_entries": "bottom",
                "sidebar_entries_visible": False,
                "viewport_drag_window": True,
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
                # Hosted inside bottom hover dock when titlebar is hidden.
                "sidebar_toggle": {"x": 12.0, "y": 864.0, "w": 28.0, "h": 28.0},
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
                expected_effective_chrome_style="minimal",
                expect_translucent_dock=True,
                expect_borderless_line=True,
                expected_minimal=True,
                expected_titlebar_mode="hidden",
                expect_titlebar_hidden=True,
                expected_dock_mode="bottom_hover",
                expect_hide_dividers=True,
                expected_sidebar_entries="bottom",
                expect_sidebar_entries_visible=False,
                expect_viewport_drag_window=True,
                expected_dock_margin=0.0,
            ),
            [],
        )

        # Open sidebar exposes sidebar fallback entry strip with valid settings & app_menu bounds.
        slate_open = copy.deepcopy(slate_closed)
        slate_open["directory_open"] = True
        slate_open["shell"]["sidebar_entries_visible"] = True
        slate_open["bounds"]["settings"] = {"x": 244.0, "y": 864.0, "w": 28.0, "h": 28.0}
        slate_open["bounds"]["app_menu"] = {"x": 6.0, "y": 864.0, "w": 28.0, "h": 28.0}
        slate_open["bounds"]["dock"] = {"x": 280.0, "y": 864.0, "w": 1160.0, "h": 36.0}
        slate_open["bounds"]["sidebar_toggle"] = {"x": 292.0, "y": 864.0, "w": 28.0, "h": 28.0}
        self.assertEqual(
            harness.validate_ui_snapshot(
                slate_open,
                expect_dock_visible=True,
                expect_directory_open=True,
                expected_minimal=True,
                expect_titlebar_hidden=True,
                expect_hide_dividers=True,
                expect_sidebar_entries_visible=True,
                expect_borderless_line=True,
            ),
            [],
        )

        # Missing settings anchor when sidebar entry strip is visible must fail.
        missing_settings = copy.deepcopy(slate_open)
        missing_settings["bounds"]["settings"] = None
        errs_missing = harness.validate_ui_snapshot(
            missing_settings,
            expect_sidebar_entries_visible=True,
        )
        self.assertTrue(any("bounds.settings must be non-null" in e for e in errs_missing), msg=errs_missing)

        # Non-transparent border fails borderless check; contradictory shell flags fail.
        bad_border = copy.deepcopy(slate_closed)
        bad_border["colors"]["line"] = "#2A2E33"
        bad_border["shell"]["titlebar_visible"] = True
        errs_bad = harness.validate_ui_snapshot(bad_border, expect_borderless_line=True)
        self.assertTrue(any("transparent borderless colors.line" in e for e in errs_bad), msg=errs_bad)
        self.assertTrue(any("contradicts" in e for e in errs_bad), msg=errs_bad)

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

        leaked_overlay = copy.deepcopy(restored)
        leaked_overlay["plugins"]["overlay_nodes"] = 2
        leaked_overlay["plugins"]["timed_cues"] = 1
        errs_leaked = harness.validate_reset_appearance_recovery(slate_closed, leaked_overlay)
        self.assertTrue(any("overlay_nodes" in e for e in errs_leaked), msg=errs_leaked)
        self.assertTrue(any("timed_cues" in e for e in errs_leaked), msg=errs_leaked)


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
    "graphite": ("standard", {{"window_bg": "#0E0F11", "dock_bg": "#0E0F11", "text": "#E6E8EB", "text_dim": "#8D939A", "accent": "#FF5B1F", "danger": "#F05252", "line": "#2A2E33", "line_strong": "#3A3F46"}}),
    "oled": ("standard", {{"window_bg": "#000000", "dock_bg": "#000000", "text": "#E0E2E6", "text_dim": "#7A8088", "accent": "#FF5B1F", "danger": "#F05252", "line": "#242830", "line_strong": "#343A45"}}),
    "studio": ("standard", {{"window_bg": "#141312", "dock_bg": "#141312", "text": "#EAE6E1", "text_dim": "#8F8981", "accent": "#E59934", "danger": "#F05252", "line": "#36322E", "line_strong": "#4A453F"}}),
    "glacier": ("standard", {{"window_bg": "#0B0E14", "dock_bg": "#0B0E14", "text": "#ECF2FA", "text_dim": "#8695AB", "accent": "#38BDF8", "danger": "#F05252", "line": "#263145", "line_strong": "#374661"}}),
    "daylight": ("standard", {{"window_bg": "#F5F6F8", "dock_bg": "#FFFFFF", "text": "#16181D", "text_dim": "#5C6472", "accent": "#D9480F", "danger": "#DC2626", "line": "#D8DCE3", "line_strong": "#BFC6D1"}}),
    "paper": ("standard", {{"window_bg": "#EFECE6", "dock_bg": "#F8F6F1", "text": "#1E1B18", "text_dim": "#625C54", "accent": "#B45309", "danger": "#C81E1E", "line": "#D0C9BD", "line_strong": "#B8B0A2"}}),
    "example.cinema-ui": ("floating", {{"window_bg": "#161310", "dock_bg": "#1E1813EB", "text": "#F4EEE5", "text_dim": "#8D939A", "accent": "#E7AB55", "danger": "#F87171", "line": "#2E251E", "line_strong": "#473A2F"}}),
    "example.daylight-studio": ("standard", {{"window_bg": "#F7F8FA", "dock_bg": "#FFFFFF", "text": "#14181F", "text_dim": "#454F5E", "accent": "#B43B0A", "danger": "#DC2626", "line": "#C4CCD8", "line_strong": "#9AA5B6"}}),
    "example.nordic-glass": ("floating", {{"window_bg": "#0C1118", "dock_bg": "#131C28E6", "text": "#EDF4FC", "text_dim": "#A9C1DB", "accent": "#67D5FA", "danger": "#F87171", "line": "#2E4059", "line_strong": "#445C7E"}}),
    "example.pot-studio": ("dual_row", {{"window_bg": "#111315", "dock_bg": "#16191D", "text": "#ECEFF2", "text_dim": "#B0BAC5", "accent": "#34D399", "danger": "#F87171", "line": "#383F48", "line_strong": "#525B67"}}),
    "example.slate-minimal": ("minimal", {{"window_bg": "#0B0D10", "dock_bg": "#101318E6", "text": "#ECEFF4", "text_dim": "#96A1B2", "accent": "#60A5FA", "danger": "#F87171", "line": "#00000000", "line_strong": "#00000000"}}),
}}

def write_png(path, rgb_tuple):
    w, h = 16, 16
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
    "theme_id": "graphite",
    "pref": "auto",
    "dir_open": False,
    "renders": 10,
    "installed": {{"graphite", "oled", "studio", "glacier", "daylight", "paper"}},
    "pending_review": None,
    "watch_stats": False,
    "hovered": False,
    "bottom_hovered": False,
    "overlay_nodes": 0,
    "timed_cues": 0,
    "storm": os.environ.get("MOCK_IRIS_STORM") == "1",
    "leak_overlay": os.environ.get("MOCK_IRIS_LEAK_OVERLAY") == "1",
}}

def effective_style():
    if state["pref"] != "auto":
        return state["pref"]
    return THEMES[state["theme_id"]][0]

def effective_shell():
    eff = effective_style()
    if eff in ("standard", "dual_row"):
        cfg = {{
            "minimal": False,
            "titlebar_mode": "docked",
            "dock_mode": "docked",
            "hide_dividers": False,
            "sidebar_entries": "auto",
            "viewport_drag_window": False,
            "dock_margin": None,
        }}
    elif eff == "floating":
        cfg = {{
            "minimal": False,
            "titlebar_mode": "overlay_hover",
            "dock_mode": "floating_auto_hide",
            "hide_dividers": False,
            "sidebar_entries": "auto",
            "viewport_drag_window": True,
            "dock_margin": None,
        }}
    else:
        cfg = {{
            "minimal": True,
            "titlebar_mode": "hidden",
            "dock_mode": "bottom_hover",
            "hide_dividers": True,
            "sidebar_entries": "auto",
            "viewport_drag_window": True,
            "dock_margin": None,
        }}
    if state["pref"] == "auto" and state["theme_id"] == "example.slate-minimal":
        cfg["sidebar_entries"] = "bottom"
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
        if cmd == "resize":
            w, h = [float(x) for x in arg.split()]
            state["w"], state["h"] = w, h
            state["renders"] += 1
            emit(f"[iris/control] resize {{w}}x{{h}}")
        elif cmd == "open":
            state["media"] = arg
            state["renders"] += 1
        elif cmd == "get":
            if arg == "path" and state["media"]:
                emit(f"[iris/control] get path = {{state['media']}}")
            elif arg == "video-params/w" and state["media"]:
                emit("[iris/control] get video-params/w = 640")
            else:
                emit(f"[iris/control] get {{arg}} failed: unavailable")
        elif cmd == "mpv":
            emit(f"[iris/control] mpv {{arg}} ok")
        elif cmd == "plugin_dev_open":
            pid = load_plugin_id(arg)
            state["pending_review"] = pid
            emit(f"[iris/control] plugin_dev_open {{arg}} ok review=1")
        elif cmd == "key":
            if arg == "enter" and state["pending_review"]:
                pid = state["pending_review"]
                state["pending_review"] = None
                state["installed"].add(pid)
                if pid == "example.watch-stats":
                    state["watch_stats"] = True
                    state["overlay_nodes"] = 3
                    state["timed_cues"] = 1
                state["renders"] += 1
                emit("[iris/control] key enter handled=true")
            elif arg == "secondary-alt-shift-r":
                state["theme_id"] = "graphite"
                state["pref"] = "auto"
                if not state["leak_overlay"]:
                    state["overlay_nodes"] = 0
                    state["timed_cues"] = 0
                state["renders"] += 1
                emit("[iris/control] key secondary-alt-shift-r handled=true")
            elif arg == "tab":
                state["dir_open"] = not state["dir_open"]
                state["renders"] += 1
                emit("[iris/control] key tab handled=true")
            else:
                emit(f"[iris/control] key {{arg}} handled=false")
        elif cmd == "set_theme":
            if arg in state["installed"]:
                state["theme_id"] = arg
                state["renders"] += 1
                emit(f"[iris/control] set_theme {{arg}} ok")
            else:
                emit(f"[iris/control] set_theme {{arg}} failed: denied")
        elif cmd == "set_chrome_style":
            state["pref"] = arg
            state["hovered"] = False
            state["bottom_hovered"] = False
            state["renders"] += 1
            emit(f"[iris/control] set_chrome_style {{arg}} ok")
        elif cmd == "move":
            x, y = [float(v) for v in arg.split()]
            state["hovered"] = y <= 44.0
            state["bottom_hovered"] = y >= (state["h"] - 48.0)
            emit(f"[iris/control] move {{x}} {{y}}")
        elif cmd == "snap":
            bg = THEMES[state["theme_id"]][1]["window_bg"].lstrip("#")
            rgb = (int(bg[0:2], 16), int(bg[2:4], 16), int(bg[4:6], 16))
            write_png(arg, rgb)
            emit(f"[iris/control] snap {{arg}} ok")
        elif cmd == "ui":
            emit("[iris/control] ui theme=" + state["theme_id"] + " toast=None")
        elif cmd == "ui_json":
            if state["storm"]:
                state["renders"] += 1
            eff = effective_style()
            sh = effective_shell()
            w, h = state["w"], state["h"]
            sb_w = 280.0
            dock_vis = state["media"] is not None and (sh["dock_mode"] != "bottom_hover" or state["bottom_hovered"])
            title_vis = (sh["titlebar_mode"] == "docked") or (sh["titlebar_mode"] == "overlay_hover" and (state["hovered"] or state["dir_open"]))
            title_hidden = not title_vis
            sb_entries_vis = state["dir_open"] and (sh["sidebar_entries"] in ("top", "bottom") or (sh["sidebar_entries"] == "auto" and sh["titlebar_mode"] == "hidden"))
            dock_h = 68.0 if eff == "dual_row" else (36.0 if eff == "minimal" else 44.0)
            dock_x = sb_w if state["dir_open"] else 0.0
            dock_w = max(0.0, w - dock_x)
            dock = {{"x": dock_x, "y": h - dock_h, "w": dock_w, "h": dock_h}} if dock_vis else None
            more = {{"x": w - 68.0, "y": h - 36.0, "w": 28.0, "h": 28.0}} if dock_vis else None
            if title_vis:
                settings_b = {{"x": w - 36.0, "y": 4.0, "w": 28.0, "h": 28.0}}
                sidebar_b = {{"x": 76.0, "y": 4.0, "w": 28.0, "h": 28.0}}
                app_menu_b = None
            else:
                settings_b = ({{"x": sb_w - 34.0, "y": h - 34.0, "w": 28.0, "h": 28.0}} if sb_entries_vis else None)
                sidebar_b = ({{"x": dock_x + 10.0, "y": h - dock_h + 4.0, "w": 28.0, "h": 28.0}} if dock_vis else None)
                app_menu_b = ({{"x": 6.0, "y": h - 34.0, "w": 28.0, "h": 28.0}} if sb_entries_vis else None)
            payload = {{
                "theme_id": state["theme_id"],
                "chrome_style_pref": state["pref"],
                "effective_chrome_style": eff,
                "directory_open": state["dir_open"],
                "sidebar_tabs": ["files", "sources", "queue", "plugins"],
                "dock_visible": dock_vis,
                "chrome_visible": True,
                "renders": state["renders"],
                "window": {{"w": w, "h": h}},
                "shell": {{
                    "minimal": sh["minimal"],
                    "titlebar_mode": sh["titlebar_mode"],
                    "titlebar_hidden": title_hidden,
                    "titlebar_visible": title_vis,
                    "dock_mode": sh["dock_mode"],
                    "hide_dividers": sh["hide_dividers"],
                    "sidebar_entries": sh["sidebar_entries"],
                    "sidebar_entries_visible": sb_entries_vis,
                    "viewport_drag_window": sh["viewport_drag_window"],
                    "effective_sidebar_width": sb_w,
                    "floating_dock_max_width": None,
                    "dock_margin": sh["dock_margin"],
                }},
                "colors": THEMES[state["theme_id"]][1],
                "bounds": {{
                    "settings": settings_b,
                    "sidebar_toggle": sidebar_b,
                    "dock": dock,
                    "more_menu": more,
                    "app_menu": app_menu_b,
                }},
                "plugins": {{
                    "toolbar_total": 2 if state["watch_stats"] else 0,
                    "toolbar_visible": 2 if state["watch_stats"] else 0,
                    "status_total": 1 if state["watch_stats"] else 0,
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

    def test_full_six_stage_sweep_and_redraw_storm_detection(self):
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
                        "0.05",
                        "--settle-ms",
                        "0",
                        "--timeout",
                        "10",
                    ]
                )
            data = json.loads(report_ok.read_text(encoding="utf-8"))
            self.assertEqual(code, 0, msg=f"unexpected failures: {data.get('failures')}")
            self.assertTrue(data["ok"])
            self.assertEqual(data["stages"]["matrix_sweep"]["total"], 165)
            self.assertEqual(data["stages"]["matrix_sweep"]["passed"], 165)
            self.assertTrue(data["stages"]["minimal_shell"]["ok"])
            self.assertEqual(data["stages"]["minimal_shell"]["theme_id"], "example.slate-minimal")
            self.assertTrue(data["stages"]["reset_appearance"]["ok"])
            self.assertEqual(data["stages"]["reset_appearance"]["metrics"]["baseline_vs_restored_mad"], 0.0)
            self.assertGreater(data["stages"]["reset_appearance"]["metrics"]["baseline_vs_changed_mad"], 100.0)
            self.assertTrue(data["stages"]["plugins_and_idle"]["watch_stats_loaded"])
            self.assertEqual(data["stages"]["plugins_and_idle"]["renders_delta"], 0)

            # Verify a leaked overlay after ResetAppearance causes exit code 1 with clear diagnostics.
            report_leak = root / "report-leak.json"
            old_leak = os.environ.get("MOCK_IRIS_LEAK_OVERLAY")
            os.environ["MOCK_IRIS_LEAK_OVERLAY"] = "1"
            try:
                out_leak = io.StringIO()
                with contextlib.redirect_stdout(out_leak):
                    leak_code = harness.main(
                        [
                            "--bin",
                            str(fake_bin),
                            "--plugins-dir",
                            str(plugins_dir),
                            "--output-report",
                            str(report_leak),
                            "--skip-snap",
                            "--idle-wait",
                            "0.05",
                            "--settle-ms",
                            "0",
                            "--timeout",
                            "10",
                        ]
                    )
            finally:
                if old_leak is None:
                    os.environ.pop("MOCK_IRIS_LEAK_OVERLAY", None)
                else:
                    os.environ["MOCK_IRIS_LEAK_OVERLAY"] = old_leak

            leak_data = json.loads(report_leak.read_text(encoding="utf-8"))
            self.assertEqual(leak_code, 1)
            self.assertFalse(leak_data["ok"])
            self.assertTrue(
                any("overlay_nodes" in msg for msg in leak_data["failures"]),
                msg=leak_data["failures"],
            )

            # Verify a hidden-panel redraw storm causes exit code 1 with clear failure diagnostics.
            report_storm = root / "report-storm.json"
            old_env = os.environ.get("MOCK_IRIS_STORM")
            os.environ["MOCK_IRIS_STORM"] = "1"
            try:
                out_storm = io.StringIO()
                with contextlib.redirect_stdout(out_storm):
                    storm_code = harness.main(
                        [
                            "--bin",
                            str(fake_bin),
                            "--plugins-dir",
                            str(plugins_dir),
                            "--output-report",
                            str(report_storm),
                            "--skip-snap",
                            "--idle-wait",
                            "0.05",
                            "--settle-ms",
                            "0",
                            "--timeout",
                            "10",
                        ]
                    )
            finally:
                if old_env is None:
                    os.environ.pop("MOCK_IRIS_STORM", None)
                else:
                    os.environ["MOCK_IRIS_STORM"] = old_env

            storm_data = json.loads(report_storm.read_text(encoding="utf-8"))
            self.assertEqual(storm_code, 1)
            self.assertFalse(storm_data["ok"])
            self.assertTrue(
                any("redraw storm" in msg for msg in storm_data["failures"]),
                msg=storm_data["failures"],
            )


if __name__ == "__main__":
    unittest.main()
