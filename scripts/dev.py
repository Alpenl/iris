#!/usr/bin/env python3
"""Local Iris development checks. Run from any directory with Python 3.11+.

On Windows, `check` and `test` automatically prepend `MPV_LIB_DIR` (defaulting to
`target/deps/mpv`) to `PATH` so test binaries linking `libmpv` do not fail with
`STATUS_DLL_NOT_FOUND` (0xc0000135) when `target/deps/mpv` is not in the shell PATH.
"""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

if sys.version_info < (3, 11):
    sys.exit("Iris development scripts require Python 3.11 or newer (CI uses Python 3.12).")
import tomllib

sys.dont_write_bytecode = True

import dev_disk
from run_evidence import host, source_state
from rust_tests import (LIBTEST_FORMAT, WORKSPACE_TARGETS, configure_mpv_env, passed_tests,
                        resolve_workspace_test_executables)

ROOT = Path(__file__).resolve().parents[1]
PYTHON = [sys.executable, "-B"]
TEST_GROUPS = {
    "playback": [
        ("iris-core", ["--lib"], ["tests::generation_never_wraps_or_revives_a_closed_session",
                                  "tests::input_is_bounded_and_cannot_advance_the_clock",
                                  "tests::eof_completes_progress_without_rewriting_the_source_clock",
                                  "tests::track_numbers_are_local_to_a_load_and_rate_requests_are_bounded",
                                  "tests::stills_never_accept_transport_and_a_fresh_video_recovers_it"]),
        ("iris-app", ["--test", "playback_headless"],
         ["a_reopened_path_gets_a_distinct_load_and_rejects_late_completion",
          "closing_revokes_in_flight_work_before_backend_release",
          "two_windows_reject_each_others_frames_and_closed_results",
          "a_new_file_keeps_window_volume_even_before_a_pending_change_is_observed",
          "rapid_steps_follow_the_last_queued_target_without_predicting_the_clock",
          "frame_steps_and_relative_seeks_stay_bound_to_the_loaded_video",
          "a_hold_restores_the_last_accepted_speed_once_even_if_paused_or_busy",
          "an_explicit_speed_or_a_new_load_supersedes_a_pending_restore",
          "a_rejected_restore_retries_the_original_target_once_and_never_replays_an_old_hold"]),
        ("iris-app", ["--test", "chapters"],
         ["reopening_a_file_revokes_chapter_and_loop_commands_even_with_identical_ordinals"]),
        ("iris-app", ["--test", "queue"],
         ["a_mixed_gesture_keeps_the_first_picture_and_restores_its_kind_after_selection",
          "duplicate_paths_and_late_callbacks_do_not_move_the_committed_row",
          "a_failed_switch_keeps_both_the_successful_row_and_the_manual_navigation_target",
          "directory_rows_never_join_explicit_inputs_or_another_directory",
          "single_file_modes_pause_replay_once_and_restore_the_interrupted_mode",
          "shuffle_visits_every_row_once_per_round_and_never_repeats_at_the_seam",
          "row_selection_preserves_queue_state_only_in_the_same_gesture",
          "a_replaced_browser_does_not_stop_the_queue_or_revive_superseded_loads"]),
        ("iris-mpv", ["--test", "software"],
         ["renders_real_updates_as_tight_opaque_bgra",
          "replacing_and_dropping_renderer_detaches_callbacks_and_releases_player",
          "hidden_surface_skips_then_cancels_with_an_outstanding_frame"]),
        ("iris-media", ["--lib"],
         ["timeline::track_switch_fences_immediate_seeks_and_eof_keeps_the_clock",
          "timeline::consecutive_relative_seeks_and_steps_use_real_frame_times",
          "timeline::chapters::consecutive_chapters_reverse_marks_three_native_loops_then_normal_eof",
          "timeline::explicit_track_mute_gain_and_sync_roundtrip_on_the_null_sink",
          "worker::color::tests::streams::switching_equal_sized_tracks_and_stopping_revoke_the_previous_source",
          "worker::transport::tests::frame_back_waits_for_both_seek_restart_and_its_own_reply",
          "worker::transport::tests::forward_step_requires_a_pause_and_timeouts_revoke_late_replies",
          "worker::transport::tests::a_timed_out_native_step_restores_pause_before_another_input",
          "worker::tests::audio_only_does_not_wait_for_a_video_frame",
          "worker::tests::loading_a_file_is_not_a_video_frame",
          "worker::still::tests::cancelled_or_replaced_file_cannot_publish_a_late_frame",
          "worker::still::tests::no_still_cover_for_animated_inputs_or_disguised_movies",
          "worker::tests::playing_switches_reach_the_expected_decoded_audio",
          "worker::tests::initial_mute_and_gain_are_applied_before_loading",
          "worker::tests::audio_only_requires_decoded_samples_and_an_output",
          "worker::tests::decoded_peak_requires_a_fresh_marker_and_a_completed_seek",
          "worker::transport::tests::switching_reads_the_route_even_when_no_new_sample_rate_notification_arrives",
          "worker::transport::tests::paused_video_resyncs_once_and_waits_for_restore_before_seeking",
          "worker::transport::tests::paused_resync_ignores_an_unrelated_restart_and_waits_for_seek_completion",
          "worker::transport::tests::direct_selection_checks_the_actual_list_again_before_a_deferred_switch",
          "worker::transport::tests::a_selected_track_keeps_its_own_failure_identity_through_pause_and_resume",
          "worker::transport::tests::in_flight_seek_precedes_selection_and_failed_restore_retires_the_client",
          "worker::transport::tests::reconfiguration_must_match_the_track_clock_and_current_request",
          "worker::transport::tests::missing_paused_pts_requires_new_format_and_timeout_revokes_the_read",
          "worker::transport::tests::paused_switch_needs_a_clock_after_a_later_resume",
          "worker::transport::tests::resumed_clock_rechecks_after_a_seek_and_keeps_control_receipts",
          "worker::transport::tests::resumed_clock_survives_pausing_and_eof_but_rejects_removed_or_changed_tracks",
          "preview::tests::real_preview_decodes_a_different_frame_without_moving_the_paused_player",
          "worker::audio_output::captured::locked_engine_accepts_effect_specs_on_the_null_sink",
          "worker::audio_output::null_playback::stale_settings_are_rejected_and_the_same_null_sink_playback_keeps_moving",
          "worker::subtitles::playback_test::a_rejected_track_change_keeps_the_local_movie_and_previous_cue",
          "worker::subtitles::playback_test::audio_card_uses_only_observed_tags_and_explicit_lyrics"]),
        ("iris-media", ["--test", "playback"],
         ["pixels_and_transport_are_observed_on_the_real_backend",
          "bad_input_and_immediate_close_release_the_worker",
          "restoring_a_hidden_surface_repaints_a_paused_seek",
          "local_playlists_cannot_open_other_inputs_implicitly"]),
        ("iris-media", ["--test", "video_geometry"],
         ["paused_transforms_redraw_real_pixels_without_moving_the_clock"]),
        ("iris-media", ["--test", "video_decoding"],
         ["interlaced_raw_video_keeps_the_same_paused_load_through_software_fallback",
          "auto_deinterlace_follows_the_linked_decoder_and_preserves_the_paused_video"]),
        ("iris-media", ["--test", "video_color"],
         ["decoded_source_color_follows_vui_and_does_not_invent_missing_tags"]),
        ("iris-media", ["--test", "animated_image"],
         ["three_formats_advance_pause_resume_and_loop_from_the_opened_bytes",
          "one_frame_is_a_still_even_with_loop_metadata",
          "finite_picture_stops_on_the_last_frame_and_toggle_replays_without_eof",
          "hidden_and_paused_clocks_cancel_without_reusing_their_command_or_pixels",
          "damaged_second_frame_retains_the_first_and_reports_interruption",
          "rejects_excess_frames_and_a_webp_subframe_larger_than_its_declared_surface",
          "gif_previous_and_background_disposals_apply_before_the_following_patch",
          "apng_over_and_source_modes_keep_unpremultiplied_alpha_and_offsets"]),
        ("iris-media", ["--test", "still_images"],
         ["replaced_png_keeps_each_loads_unpremultiplied_alpha",
          "webp_alpha_survives_a_horizontal_exif_flip",
          "jpeg_clockwise_exif_moves_red_to_top_and_blue_to_bottom",
          "truncated_images_fail_without_poisoning_the_next_open",
          "rejects_a_large_snapshot_or_canvas_before_decoding_pixels",
          "palette_transparency_and_high_bit_grayscale_have_the_right_stride",
          "long_extensionless_png_retains_single_pixel_detail_after_orientation",
          "lossy_webp_preserves_alpha_and_channel_order"]),
        ("iris", ["--test", "startup"],
         ["startup_and_shutdown_use_a_private_namespace_even_with_a_legacy_lock",
          "inherited_profile_overrides_are_rejected", "old_control_and_credential_endpoints_are_never_used",
          "a_directory_missing_file_or_address_is_not_a_local_file",
          "mixed_batch_routes_every_item_in_order_and_reports_no_private_paths",
          "a_package_alone_is_never_prepared_as_media",
          "ordinary_build_rejects_the_video_probe_before_opening_a_window",
          "command_line_decodes_local_urls_only_before_the_literal_separator",
          "refused_inputs_cannot_preempt_a_later_image_or_disclose_paths",
          "subtitle_probe_distinguishes_a_valid_pair_from_ambiguous_or_invalid_companions",
          "safe_mode_keeps_local_media_and_does_not_install_a_package",
          "restricted_launch_never_adopts_an_inherited_profile"]),
    ],
    "photo": [
        ("iris-core", ["--lib"], ["photo::", "geometry::tests::", "player::machine::tests::photo_",
                                  "player::prepare::tests::native_photo_",
                                  "player::tests::photo_", "keymap::tests::photo_rating_",
                                  "keymap::tests::builtin_schemes_have_zero_conflicts_"]),
        ("iris-app", ["--lib"], ["catalog::tests::photo_", "catalog::tests::filmstrip_",
                                 "catalog::photo_prefetch::tests::", "playback::slideshow::tests::",
                                 "playback::tests::photo_", "model::tests::photo_", "model::tests::photo_edits::",
                                 "plugins::tests::late_decode_cannot_claim_media_opened_"]),
        ("iris", ["--bin", "iris"], ["ui::state::tests::filmstrip_", "ui::contract_tests::thumb_cache_",
                                     "ui::contract_tests::photo_", "ui::viewport::tests::",
                                     "ui::viewport_cards::filmstrip_tests::", "ui::info::tests::photo_",
                                     "ui::context_menu::tests::photo_", "ui::native_photo::tests::",
                                     "platform::photo::tests::"]),
    ],
}


def _probe(command: list[str]) -> tuple[str, str]:
    """Never echo tool banners, environment values or stderr, which can contain user paths."""
    if not shutil.which(command[0]):
        return "missing", ""
    try:
        probe = subprocess.run(command, cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace",
                               timeout=10, env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))
    except (OSError, subprocess.TimeoutExpired):
        return "unavailable", ""
    if probe.returncode:
        return "unavailable", ""
    return "ok", probe.stdout


def _mpv(system: str, arch: str) -> str:
    override = os.environ.get("MPV_LIB_DIR")
    if system == "windows":
        folder = Path(override) if override else ROOT / "target/deps/mpv"
        if not (folder / "mpv.lib").is_file():
            return "missing mpv.lib"
        env = configure_mpv_env(os.environ.copy())
        if not any((Path(part) / name).is_file() for part in env["PATH"].split(os.pathsep)
                   for name in ("mpv-2.dll", "libmpv-2.dll")):
            return "missing runtime DLL"
    elif system == "macos":
        folder = Path(override) if override else Path("/opt/homebrew/lib" if arch == "arm64" else "/usr/local/lib")
        if not (folder / "libmpv.dylib").is_file():
            return "missing libmpv.dylib"
    elif system == "linux":
        if override:
            folder = Path(override)
        else:
            status, value = _probe(["pkg-config", "--variable=libdir", "mpv"])
            folder = Path(value.strip())
            if status != "ok" or not folder.is_absolute():
                return "missing mpv development metadata (pkg-config or MPV_LIB_DIR)"
        if not (folder / "libmpv.so").is_file():
            return "missing libmpv.so"
    else:
        return "unsupported host for Iris app"
    return "found (link/load untested)"


def doctor() -> int:
    system, arch = host()
    commit, dirty = source_state(ROOT)
    pinned = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    print(f"Host {system}/{arch}    Python {sys.version.split()[0]}    Rust pin {pinned}")
    print(f"Checkout {commit or 'unavailable'}    dirty={dirty}")
    print("Environment " + "  ".join(f"{key}={'set' if os.environ.get(key) else 'unset'}"
                                      for key in ("MPV_LIB_DIR", "CARGO_TARGET_DIR", "RUSTUP_TOOLCHAIN")))
    failed = commit is None
    for name in ("git", "rustc", "cargo", "cargo-clippy", "rustfmt", "ffmpeg", "ffprobe", "cargo-deny"):
        optional = name in ("ffmpeg", "ffprobe", "cargo-deny")
        status, out = _probe([name, "-version" if name in ("ffmpeg", "ffprobe") else "--version"])
        version = re.search(r"[0-9]+\.[0-9]+(?:\.[0-9]+)?", out.split("\n", 1)[0])
        if status == "ok" and not version:
            status = "version unknown"
        if name in ("cargo", "rustc") and version and version[0] != pinned:
            status = "version mismatch"
        print(f"{name:14} {status} {version[0] if version else ''}{' (optional)' if optional else ''}")
        failed |= not optional and status != "ok"
    status, encoders = _probe(["ffmpeg", "-hide_banner", "-encoders"])
    if status == "ok":
        status = "available" if re.search(r"\blibx264\b", encoders) else "missing"
    print(f"libx264        {status} (optional media tests)")
    status, targets = _probe(["rustup", "target", "list", "--installed", "--toolchain", pinned])
    if status == "ok":
        status = "installed" if "wasm32-unknown-unknown" in targets.splitlines() else "missing"
    else:
        status = "unknown (rustup unavailable)"
    print(f"wasm32-unknown-unknown {status} (plugin builds)")
    mpv = _mpv(system, arch)
    print(f"libmpv         {mpv}")
    return int(failed or not mpv.startswith("found"))


def _show(command: list[str]):
    shown = ["python3", *command[1:]] if command[0] == sys.executable else command
    print("$ " + " ".join(shown), flush=True)


def _platform_checks(scope: list[str]) -> bool:
    cmd = [*PYTHON, "scripts/ci-changes.py", *scope]
    _show(cmd)
    selection = subprocess.run(
        cmd, cwd=ROOT, check=True, stdout=subprocess.PIPE, encoding="utf-8", errors="replace"
    )
    print("CI selection (local commands follow)")
    print(selection.stdout, end="")
    flags = re.findall(r"^(docs_only|scripts_only|official_plugins_changed)=(true|false)$", selection.stdout, re.M)
    if len(flags) != 3 or len(dict(flags)) != 3 or sum(value == "true" for _, value in flags) > 1:
        raise ValueError("invalid CI selection")
    return not any(dict(flags)[name] == "true" for name in ("docs_only", "scripts_only"))


def check(base: str | None, dry_run: bool) -> int:
    """A branch comparison cannot hide staged, unstaged or untracked local changes."""
    if base is None:
        full = _platform_checks(["--local"])
    else:
        full = _platform_checks(["--base", base])
        if source_state(ROOT)[1] is not False:
            full = _platform_checks(["--local"]) or full
    # check-project already verifies the checked-in official Wasm and runs every offline Python suite.
    commands = [[*PYTHON, "scripts/check-project.py"]]
    if full:
        if not dry_run:
            dev_disk.check_build_space(ROOT)
        commands.extend([
            ["cargo", "fmt", "--all", "--", "--check"],
            # Compile once with the unified feature set. Run the narrow,
            # counted checks first, then reuse those binaries for the full suite.
            [*PYTHON, "scripts/dev.py", "test", "playback", "--workspace"],
            ["cargo", "test", "--locked", "--workspace"],
            # The ordinary suite cannot exercise development-only probes or the gallery.
            ["cargo", "test", "--locked", "-p", "iris", "--features", "devtools",
             "--bin", "iris", "--example", "ui_gallery"],
            ["cargo", "clippy", "--locked", "--workspace", "--all-targets", "--features", "iris/devtools",
             "--", "-D", "warnings"],
        ])
    print("Local checks (offline)")
    env = configure_mpv_env(dict(os.environ, CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0"))
    for command in commands:
        _show(command)
        if not dry_run:
            subprocess.run(command, cwd=ROOT, env=env, check=True)
    return 0


def focused_tests(scope: str, dry_run: bool, workspace: bool = False) -> int:
    if not dry_run:
        dev_disk.check_build_space(ROOT)
    env = configure_mpv_env(os.environ.copy())
    suites = TEST_GROUPS[scope]
    binaries = {}
    if workspace:
        # Build with the same unified features as Checks. Selecting individual
        # packages here can otherwise recompile much of the dependency graph.
        _show(WORKSPACE_TARGETS)
        keys = [(crate, "lib" if target == ["--lib"] else
                 "bin:" + target[1] if target[0] == "--bin" else target[1]) for crate, target, _ in suites]
        if not dry_run:
            binaries = resolve_workspace_test_executables(env, keys)
    for index, (crate, target, filters) in enumerate(suites):
        if workspace:
            key = keys[index]
            command = [str(binaries[key]) if not dry_run else f"<{key[0]}/{key[1]}>"]
        else:
            command = ["cargo", "test", "--locked", "-p", crate, *target, "--"]
        command.extend([*filters, "--test-threads=1", *LIBTEST_FORMAT])
        if scope == "playback" or "--test" in target:
            command.append("--exact")
        _show(command)
        if dry_run:
            continue
        run = subprocess.run(command, cwd=ROOT, env=env,
                             stdout=subprocess.PIPE, encoding="utf-8", errors="replace")
        print(run.stdout, end="", flush=True)
        run.check_returncode()
        names = passed_tests(crate, run.stdout)
        if (scope == "playback" or "--test" in target) and names != set(filters):
            raise ValueError(f"{crate} {target}: missing or unexpected tests: {sorted(names ^ set(filters))}")
        # One nested suite cannot also satisfy its more general parent.
        covered = {max((p for p in filters if name.startswith(p)), key=len, default=None) for name in names}
        for prefix in filters:
            if prefix not in covered:
                raise ValueError(f"no passing test for {crate} {prefix}")
    return 0


def playback_desktop(args) -> int:
    """Run the requested display only. Never select a window for a headless check."""
    from playback_probes import failure, probes, verify

    if args.scope != "playback" or not args.session or not args.bin or args.desktop or args.workspace:
        raise ValueError("Use test playback --session SESSION --bin DEVTOOLS_BINARY without --desktop or --workspace")
    if args.weston and args.session != "linux-wayland":
        raise ValueError("--weston requires --session linux-wayland")
    system = args.session.split("-")[0]
    binary = args.bin.resolve()
    if not args.dry_run and (host()[0] != system or not binary.is_file()):
        raise ValueError("The selected session needs a matching host and a devtools binary")
    env = os.environ.copy()
    if system == "windows":
        configure_mpv_env(env, windows=True)
    # On Linux each driver isolates its display and checks the selected library
    # with ldd. Do not modify LD_LIBRARY_PATH for Python, X11 or Weston.
    for driver, options, markers in probes(args.session, args.weston):
        command = [*PYTHON, f"scripts/probe_{driver}.py", "--bin", str(binary), *options]
        _show(command)
        if args.dry_run:
            continue
        result = subprocess.run(command, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, encoding="utf-8", errors="replace")
        if result.returncode:
            raise RuntimeError(failure(driver, result.returncode, result.stderr))
        for line in verify(driver, options, markers, result.stdout, result.stderr):
            print(line, flush=True)
    return 0


def photo_desktop(args) -> int:
    """Run all requested suites independently so one failure cannot hide the next."""
    from legacy_snapshot import require_frozen_checkout
    require_frozen_checkout(
        ROOT,
        "dev.py test photo --desktop",
        replacement="dev.py test photo or dev.py test playback --session ...",
    )
    windows = host()[0] == "windows"
    if windows and not args.allow_desktop_capture and not args.dry_run:
        raise ValueError("Windows captures a desktop rectangle. Use --allow-desktop-capture on an isolated desktop.")
    target = ROOT / (os.environ.get("CARGO_TARGET_DIR", "").strip() or "target")
    binary = target / ("release" if args.release else "debug") / ("iris.exe" if windows else "iris")
    if not args.dry_run and not binary.is_file():
        raise ValueError("Build iris with --features iris/devtools before running desktop tests")
    suites = {"pipeline": [], "detail": [], "culling": []}
    if args.collection:
        suites.update({"animation": [], "gallery": [], "transfer": ["--allow-desktop"], "previews": [], "reading": []})
    if args.mixed_media:
        suites["mode"] = []
    if args.matrix:
        suites["matrix"] = ["--matrix", str(args.matrix.resolve())]
    failed = []
    for name, extra in suites.items():
        command = [*PYTHON, f"scripts/test-photo-{name}.py", "--bin", str(binary), *extra]
        if args.release:
            command.append("--release")
        if windows and args.allow_desktop_capture and name not in {"culling", "transfer"}:
            command.append("--allow-desktop-capture")
        _show(command)
        if not args.dry_run and subprocess.run(command, cwd=ROOT).returncode:
            failed.append(name)
    if failed:
        raise ValueError("Failed photo suites: " + ", ".join(failed))
    return 0


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="action", required=True)
    dev_disk.register(commands)
    maintenance = commands.add_parser("maintain", allow_abbrev=False,
                                      help="Coordinate worktrees and review local maintenance records offline")
    if argv and argv[0] == "maintain":
        from iris_maintenance import run
        return run(maintenance, argv[1:])
    evidence = commands.add_parser("evidence", help="Audit history or prepare offline registration drafts")
    operations = evidence.add_subparsers(dest="operation", required=True)
    operations.add_parser("audit", help="Validate effective approvals against full Git history")
    prepare = operations.add_parser("prepare", help="Generate proposed table changes and receipts outside Git")
    prepare.add_argument("batch", type=Path)
    prepare.add_argument("--out", type=Path, required=True)
    task = commands.add_parser("task", allow_abbrev=False, help="Read Iris Next task/feature context as JSON")
    task.add_argument("id", help="Task (M3-2c), feature (F40), or ready for unblocked work")
    modes = task.add_mutually_exclusive_group()
    modes.add_argument("--verify-receipt", type=Path, metavar="JSON", help="Preflight a public receipt on the tested revision")
    modes.add_argument("--registration", action="store_true", help="Verify tested revision to current registration commit")
    modes.add_argument("--verify", type=Path, metavar="JSON", help="Check one task evidence summary for review")
    task.add_argument("--base", help="Expected baseline commit for evidence or receipt preflight")
    commands.add_parser("doctor", help="Check local prerequisites without building or installing")
    checks = commands.add_parser("check", help="Select local gates using the Checks path policy")
    checks.add_argument("--base", help="Include changes between the named local revision and HEAD")
    checks.add_argument("--dry-run", action="store_true", help="Show the selected commands only")
    tests = commands.add_parser("test", help="Run focused Rust tests or explicit desktop checks", allow_abbrev=False)
    tests.add_argument("scope", choices=TEST_GROUPS)
    tests.add_argument("--dry-run", action="store_true")
    tests.add_argument("--workspace", action="store_true",
                       help="Use test executables from a locked workspace build, as in CI")
    tests.add_argument("--session", choices=("linux-x11", "linux-wayland", "macos", "windows"),
                       help="Run playback window probes only on this visible desktop, including UIA on Windows")
    tests.add_argument("--bin", type=Path, help="Iris devtools binary for an explicit playback --session")
    tests.add_argument("--weston", action="store_true", help="Start private Weston on Xvfb for linux-wayland")
    tests.add_argument("--collection", action="store_true", help="Include animation, gallery, reading, preview and isolated clipboard checks")
    tests.add_argument("--desktop", action="store_true", help="Photo windows, original-size pixels and culling")
    tests.add_argument("--matrix", type=Path, help="Also display a verified photo_matrix.py corpus")
    tests.add_argument("--mixed-media", action="store_true", help="Also test slideshows and mixed media with ffmpeg")
    tests.add_argument("--release", action="store_true", help="Use a release devtools binary for desktop tests")
    tests.add_argument("--allow-desktop-capture", action="store_true", help="Opt in on an isolated Windows desktop")
    report = commands.add_parser("report", allow_abbrev=False, help="Legacy A01–A15 and L-01–L-09 evidence report (not Iris Next sign-off)")
    report.add_argument("--format", choices=["markdown", "json"])
    report.add_argument("--output", type=Path, help="Write to this file (default stdout)")
    report.add_argument("--github-summary", action="store_true", help="Append Markdown to GITHUB_STEP_SUMMARY")
    report.add_argument("--require-plugins", action="store_true", help="Require the complete runtime and inventory pair")
    report.add_argument("--require-behavior", action="store_true", help="Require a verified two-window walk and opposite-target control")
    report.add_argument("--require-photo", action="store_true", help="Require a current, verified photo-mode result")
    report.add_argument("--require-collection", action="store_true", help="Require animation, gallery, reading, preview and transfer checks")
    report.add_argument("--require-culling", action="store_true", help="Require a current photo-culling result")
    report.add_argument("--require-pipeline", action="store_true", help="Require a current native photo window result")
    report.add_argument("--require-detail", action="store_true", help="Require a centered 1:1 photo detail run")
    report.add_argument("--require-matrix", action="store_true", help="Require a verified photo matrix window run")
    report.add_argument("--bundle", type=Path, metavar="OUT.zip", help="Create a new offline evidence ZIP")
    report.add_argument("--attach", type=Path, action="extend", nargs="+", default=[], metavar="FILE",
                        help="Add explicit JSON receipts or synthetic PNG/JPEG screenshots to --bundle. "
                             "Pixels remain visible. Attach benchmark baseline before candidate.")
    verify = commands.add_parser("verify-bundle", help="Check offline ZIP integrity without running tests")
    verify.add_argument("path", type=Path)
    bench = commands.add_parser("bench", help="Measure a built application on isolated photo or video fixtures")
    bench.add_argument("suite", choices=["photo", "video"])
    bench.add_argument("options", nargs=argparse.REMAINDER, help="Photo options, or video capture / verify and options")
    compare = commands.add_parser("compare", help="Compare two measured revisions using performance.py")
    compare.add_argument("base")
    compare.add_argument("candidate")
    compare.add_argument("options", nargs=argparse.REMAINDER, help="Additional performance.py options, e.g. --results-dir")
    args = parser.parse_args(argv)
    try:
        if args.action in ("disk", "clean"):
            return dev_disk.execute(args, ROOT)
        if args.action == "evidence":
            from iris_evidence import execute
            return execute(ROOT, args, source_state(ROOT))
        if args.action == "task":
            from iris_tasks import print_task
            return print_task(ROOT, args, source_state(ROOT))
        if args.action == "doctor":
            return doctor()
        if args.action == "check":
            return check(args.base, args.dry_run)
        if args.action == "test":
            if args.session or args.bin or args.weston:
                if args.collection or args.mixed_media or args.matrix or args.release or args.allow_desktop_capture:
                    raise ValueError("Photo desktop options cannot be used with playback probes")
                return playback_desktop(args)
            if args.desktop:
                if args.scope != "photo" or args.workspace:
                    raise ValueError("--desktop requires test photo and cannot use --workspace")
                return photo_desktop(args)
            if args.collection or args.mixed_media or args.matrix or args.release or args.allow_desktop_capture:
                raise ValueError("Desktop options require test photo --desktop")
            return focused_tests(args.scope, args.dry_run, args.workspace)
        if args.action == "report":
            print("Legacy acceptance report only. Use task for Iris Next.", file=sys.stderr)
            from acceptance_report import report
            return report(args.output, args.format, args.github_summary,
                          require_plugins=args.require_plugins, require_photo=args.require_photo,
                          require_culling=args.require_culling, require_pipeline=args.require_pipeline,
                          require_matrix=args.require_matrix, require_detail=args.require_detail,
                          require_collection=args.require_collection, require_behavior=args.require_behavior,
                          bundle=args.bundle, attachments=args.attach)
        if args.action == "verify-bundle":
            from acceptance_bundle import verify_bundle
            data = verify_bundle(args.path)
            print(f"Bundle integrity verified (records={len(data['records'])}, "
                  f"attachments={len(data['attachments'])}). See index.html for acceptance results.")
            return 0
        if args.action == "bench":
            command = ["scripts/bench_video.py"] if args.suite == "video" else ["scripts/bench_photo.py", "bench"]
            return subprocess.run([*PYTHON, *command, *args.options],
                                  cwd=ROOT).returncode
        script = "scripts/performance.py"
        if "--photo" in args.options:
            script = "scripts/bench_photo.py"
            args.options.remove("--photo")
        return subprocess.run([*PYTHON, script, "compare", args.base, args.candidate, *args.options],
                              cwd=ROOT).returncode
    except subprocess.CalledProcessError as error:
        return error.returncode
    except (ValueError, OSError, RuntimeError) as error:
        print(f"dev {args.action} failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
