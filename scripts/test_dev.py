"""Offline development-entry and evidence regression tests. No Rust or media processes."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import Mock, call, patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import acceptance_bundle as bundle  # noqa: E402
import acceptance_report as report  # noqa: E402
import behavior_walk as walk  # noqa: E402
import dev  # noqa: E402
import run_evidence as evidence  # noqa: E402
from test_behavior_walk import trial as walk_trial  # noqa: E402


def libtest(*names, code=0):
    log = f"running {len(names)} tests\n" + "".join(f"test {name} ... ok\n" for name in names)
    log += (f"test result: ok. {len(names)} passed; 0 failed; 0 ignored; 0 measured; "
            "1 filtered out; finished in 0.02s\n")
    return subprocess.CompletedProcess([], code, log)


class Commands(unittest.TestCase):
    def test_windows_capture_instructions_only_accompany_real_desktop_sampling(self):
        for kind in ("behavior-walk", "photo-pipeline", "photo-detail", "photo-matrix", "photo-mode",
                     "photo-gallery", "photo-animation", "photo-previews", "photo-reading"):
            self.assertIn("--allow-desktop-capture", evidence.command_for(kind, "windows", "release"))
            self.assertNotIn("--allow-desktop-capture", evidence.command_for(kind, "macos"))
        self.assertNotIn("--allow-desktop-capture", evidence.command_for("photo-culling", "windows"))

    def setUp(self):
        self.space = self.enterContext(patch.object(dev.dev_disk, "check_build_space"))
        self.out = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(contextlib.redirect_stderr(io.StringIO()))

    def test_linux_checks_link_file_and_scopes_loader_to_the_selected_sdk(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(sys, "platform", "linux"):
            root = Path(tmp).resolve()
            with patch.dict(os.environ, {"MPV_LIB_DIR": str(root)}):
                (root / "libmpv.so.2").touch()
                self.assertIn("missing", dev._mpv("linux", "arm64"))
                (root / "libmpv.so").touch()
                self.assertIn("found", dev._mpv("linux", "arm64"))
                for previous in ("", "/existing"):
                    env = dev.configure_mpv_env({"MPV_LIB_DIR": str(root), "LD_LIBRARY_PATH": previous}, windows=False)
                    self.assertEqual(env["LD_LIBRARY_PATH"].split(os.pathsep), [str(root)] + ([previous] if previous else []))
            with patch.dict(os.environ, {}, clear=True), patch.object(dev, "_probe") as probe:
                probe.return_value = "ok", str(root) + "\n"
                self.assertIn("found", dev._mpv("linux", "x86_64"))
                probe.assert_called_once_with(["pkg-config", "--variable=libdir", "mpv"])
                probe.return_value = "ok", ""
                self.assertIn("missing", dev._mpv("linux", "x86_64"))
                self.assertEqual(dev.configure_mpv_env({}, windows=False), {})

    def test_doctor_hides_banners_and_environment_and_distinguishes_optional_tools(self):
        pin = tomllib.loads((SCRIPTS.parent / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]

        def probe(command):
            if command[0] in ("cargo-deny", "ffmpeg", "ffprobe"):
                return "missing", ""
            return "ok", pin + " private-banner"

        with (patch.dict(os.environ, MPV_LIB_DIR="private-folder"), patch.object(dev, "_probe", side_effect=probe),
              patch.object(dev, "source_state", return_value=("f" * 40, False)),
              patch.object(dev, "_mpv", return_value="found (link/load untested)")):
            self.assertEqual(dev.main(["doctor"]), 0)
            self.assertIn("MPV_LIB_DIR=set", self.out.getvalue())
            self.assertIn("missing", self.out.getvalue())
            self.assertNotIn("private-", self.out.getvalue())
            with patch.object(dev, "_probe", return_value=("ok", "0.1.0")):
                self.assertEqual(dev.main(["doctor"]), 1)
                self.assertIn("version mismatch", self.out.getvalue())

    def test_dry_run_unions_local_edits_with_the_committed_base_offline(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "GITHUB_"))}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

        def git(*args):
            subprocess.run(["git", *args], env=env, cwd=root, check=True, capture_output=True)

        def preview(*args):
            return subprocess.check_output(
                [sys.executable, "-B", str(root / "scripts/dev.py"), "check", "--dry-run", *args],
                cwd=root.parent, env=env, text=True, encoding="utf-8", errors="replace",
            )

        git("init", "-q")
        git("config", "user.name", "Fixture")
        git("config", "user.email", "fixture@example.invalid")
        (root / "scripts").mkdir()
        for name in ("dev.py", "dev_disk.py", "ci-changes.py", "rust_tests.py", "run_evidence.py", "build-official-plugins.py"):
            shutil.copyfile(SCRIPTS / name, root / "scripts" / name)
        git("add", ".")
        git("commit", "-qm", "base")
        (root / "guide.md").write_text("documentation")
        self.assertIn("docs_only=true", preview())
        git("add", ".")
        git("commit", "-qm", "documentation")
        docs = preview("--base", "HEAD^")
        self.assertIn("CI selection", docs)
        self.assertIn("Local checks (offline)", docs)
        self.assertNotIn("cargo test", docs)
        self.assertIn("check-project.py", docs)
        (root / "scripts/test_sample.py").touch()
        self.assertIn("scripts_only=true", preview())
        edit = root / "code.rs"
        edit.write_text("test")
        self.assertIn("cargo test --locked --workspace", preview("--base", "HEAD^"))
        git("add", "code.rs")
        edit.unlink()
        self.assertIn("cargo clippy", preview())
        self.assertIn("official_plugins_changed=true", preview("--base", "missing-ref"))

    def test_check_uses_hard_gates_and_stops_at_first_failure(self):
        selection = "docs_only=false\nscripts_only=false\nofficial_plugins_changed=true\n"
        with patch.object(subprocess, "run", side_effect=[
                subprocess.CompletedProcess([], 0, selection), subprocess.CalledProcessError(13, "gate")]) as run:
            self.assertEqual(dev.main(["check"]), 13)
            self.assertEqual(run.call_count, 2)
            self.assertIn("scripts/check-project.py", run.call_args.args[0])
            self.assertEqual(run.call_args.kwargs["env"]["CARGO_NET_OFFLINE"], "true")
            self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_AUTO_INSTALL"], "0")

    def test_full_local_check_requires_the_focused_workspace_run(self):
        with (patch.object(dev, "_platform_checks", return_value=True),
              patch.object(subprocess, "run") as run):
            self.assertEqual(dev.main(["check"]), 0)
            commands = [invocation.args[0] for invocation in run.call_args_list]
            cargo = commands.index(["cargo", "test", "--locked", "--workspace"])
            self.assertGreater(cargo, 0)
            self.assertEqual(commands[cargo - 1], [sys.executable, "-B", "scripts/dev.py",
                                                    "test", "playback", "--workspace"])
            self.assertTrue(run.call_args_list[cargo - 1].kwargs["check"])
            self.assertTrue(run.call_args_list[cargo].kwargs["check"])
            self.assertEqual(commands[cargo + 1], [
                "cargo", "test", "--locked", "-p", "iris", "--features", "devtools",
                "--bin", "iris", "--example", "ui_gallery",
            ])
            self.assertTrue(run.call_args_list[cargo + 1].kwargs["check"])
        with (patch.object(dev, "_platform_checks", return_value=False),
              patch.object(subprocess, "run") as run):
            self.assertEqual(dev.main(["check"]), 0)
            self.assertEqual([c.args[0] for c in run.call_args_list],
                             [[sys.executable, "-B", "scripts/check-project.py"]])

    def test_no_cargo_on_space_preflight_failure_and_previews_are_read_only(self):
        self.space.side_effect = ValueError("low disk")
        with patch.object(subprocess, "run") as run:
            self.assertEqual(dev.main(["test", "photo", "--dry-run"]), 0)
            self.space.assert_not_called()
            self.assertEqual(dev.main(["test", "photo"]), 1)
            self.space.assert_called_once_with(dev.ROOT)
            run.assert_not_called()
        with patch.object(dev.dev_disk, "execute", return_value=0) as execute:
            for args in (["disk"], ["clean"], ["clean", "--dry-run"], ["clean", "--apply"]):
                self.assertEqual(dev.main(args), 0)
                options, root = execute.call_args.args
                self.assertEqual(root, dev.ROOT)
                self.assertEqual(getattr(options, "apply", False), "--apply" in args)

    def test_playback_rejects_empty_filters_partial_coverage_and_failing_processes(self):
        core = ["tests::generation_never_wraps_or_revives_a_closed_session",
                "tests::input_is_bounded_and_cannot_advance_the_clock",
                "tests::eof_completes_progress_without_rewriting_the_source_clock",
                "tests::track_numbers_are_local_to_a_load_and_rate_requests_are_bounded",
                "tests::stills_never_accept_transport_and_a_fresh_video_recovers_it"]
        sessions = ["a_reopened_path_gets_a_distinct_load_and_rejects_late_completion",
                    "closing_revokes_in_flight_work_before_backend_release",
                    "two_windows_reject_each_others_frames_and_closed_results",
                    "a_new_file_keeps_window_volume_even_before_a_pending_change_is_observed",
                    "rapid_steps_follow_the_last_queued_target_without_predicting_the_clock",
                    "frame_steps_and_relative_seeks_stay_bound_to_the_loaded_video",
                    "a_hold_restores_the_last_accepted_speed_once_even_if_paused_or_busy",
                    "an_explicit_speed_or_a_new_load_supersedes_a_pending_restore",
                    "a_rejected_restore_retries_the_original_target_once_and_never_replays_an_old_hold"]
        chapters = ["reopening_a_file_revokes_chapter_and_loop_commands_even_with_identical_ordinals"]
        queue = ["a_mixed_gesture_keeps_the_first_picture_and_restores_its_kind_after_selection",
                 "duplicate_paths_and_late_callbacks_do_not_move_the_committed_row",
                 "a_failed_switch_keeps_both_the_successful_row_and_the_manual_navigation_target",
                 "directory_rows_never_join_explicit_inputs_or_another_directory",
                 "single_file_modes_pause_replay_once_and_restore_the_interrupted_mode",
                 "shuffle_visits_every_row_once_per_round_and_never_repeats_at_the_seam",
                 "row_selection_preserves_queue_state_only_in_the_same_gesture",
                 "a_replaced_browser_does_not_stop_the_queue_or_revive_superseded_loads"]
        software = ["renders_real_updates_as_tight_opaque_bgra",
                    "replacing_and_dropping_renderer_detaches_callbacks_and_releases_player",
                    "hidden_surface_skips_then_cancels_with_an_outstanding_frame"]
        control = ["timeline::track_switch_fences_immediate_seeks_and_eof_keeps_the_clock",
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
                   "worker::subtitles::playback_test::audio_card_uses_only_observed_tags_and_explicit_lyrics"]
        media = ["pixels_and_transport_are_observed_on_the_real_backend",
                 "bad_input_and_immediate_close_release_the_worker",
                 "restoring_a_hidden_surface_repaints_a_paused_seek",
                 "local_playlists_cannot_open_other_inputs_implicitly"]
        geometry = ["paused_transforms_redraw_real_pixels_without_moving_the_clock"]
        decoding = ["interlaced_raw_video_keeps_the_same_paused_load_through_software_fallback",
                    "auto_deinterlace_follows_the_linked_decoder_and_preserves_the_paused_video"]
        colors = ["decoded_source_color_follows_vui_and_does_not_invent_missing_tags"]
        animations = ["three_formats_advance_pause_resume_and_loop_from_the_opened_bytes",
                      "one_frame_is_a_still_even_with_loop_metadata",
                      "finite_picture_stops_on_the_last_frame_and_toggle_replays_without_eof",
                      "hidden_and_paused_clocks_cancel_without_reusing_their_command_or_pixels",
                      "damaged_second_frame_retains_the_first_and_reports_interruption",
                      "rejects_excess_frames_and_a_webp_subframe_larger_than_its_declared_surface",
                      "gif_previous_and_background_disposals_apply_before_the_following_patch",
                      "apng_over_and_source_modes_keep_unpremultiplied_alpha_and_offsets"]
        stills = ["replaced_png_keeps_each_loads_unpremultiplied_alpha",
                  "webp_alpha_survives_a_horizontal_exif_flip",
                  "jpeg_clockwise_exif_moves_red_to_top_and_blue_to_bottom",
                  "truncated_images_fail_without_poisoning_the_next_open",
                  "rejects_a_large_snapshot_or_canvas_before_decoding_pixels",
                  "palette_transparency_and_high_bit_grayscale_have_the_right_stride",
                  "long_extensionless_png_retains_single_pixel_detail_after_orientation",
                  "lossy_webp_preserves_alpha_and_channel_order"]
        startup = ["startup_and_shutdown_use_a_private_namespace_even_with_a_legacy_lock",
                   "inherited_profile_overrides_are_rejected", "old_control_and_credential_endpoints_are_never_used",
                   "a_directory_missing_file_or_address_is_not_a_local_file",
                   "mixed_batch_routes_every_item_in_order_and_reports_no_private_paths",
                   "a_package_alone_is_never_prepared_as_media",
                   "ordinary_build_rejects_the_video_probe_before_opening_a_window",
                   "command_line_decodes_local_urls_only_before_the_literal_separator",
                   "refused_inputs_cannot_preempt_a_later_image_or_disclose_paths",
                   "subtitle_probe_distinguishes_a_valid_pair_from_ambiguous_or_invalid_companions",
                   "safe_mode_keeps_local_media_and_does_not_install_a_package",
                   "restricted_launch_never_adopts_an_inherited_profile"]
        groups = {("iris-core", "lib"): core,
                  ("iris-app", "playback_headless"): sessions, ("iris-app", "chapters"): chapters,
                  ("iris-app", "queue"): queue, ("iris-mpv", "software"): software,
                  ("iris-media", "lib"): control, ("iris-media", "playback"): media,
                  ("iris-media", "video_geometry"): geometry, ("iris-media", "video_decoding"): decoding,
                  ("iris-media", "video_color"): colors, ("iris-media", "animated_image"): animations,
                  ("iris-media", "still_images"): stills,
                  ("iris", "startup"): startup}
        outputs = [libtest(*names) for names in groups.values()]
        with patch.object(subprocess, "run", side_effect=outputs) as run:
            self.assertEqual(dev.main(["test", "playback"]), 0)
            commands = [invocation.args[0] for invocation in run.call_args_list]
            for ((crate, suite), names), command in zip(groups.items(), commands, strict=True):
                target = ["--lib"] if suite == "lib" else ["--test", suite]
                self.assertEqual(command, ["cargo", "test", "--locked", "-p", crate, *target, "--",
                                           *names, "--test-threads=1", *dev.LIBTEST_FORMAT, "--exact"])
        binaries = {key: Path("-".join(key)) for key in groups}
        with (patch.object(dev, "resolve_workspace_test_executables", return_value=binaries) as resolve,
              patch.object(subprocess, "run", side_effect=outputs) as run):
            self.assertEqual(dev.main(["test", "playback", "--workspace"]), 0)
            self.assertEqual(resolve.call_args.args[1], list(groups))
            for binary, invocation, command in zip(binaries.values(), run.call_args_list, commands, strict=True):
                self.assertEqual(invocation.args[0], [str(binary), *command[command.index("--") + 1:]])
        for index, names in enumerate(groups.values()):
            for missing in names:
                partial = libtest(*(name for name in names if name != missing))
                for flags in ([], ["--workspace"]):
                    with (self.subTest(missing=missing, flags=flags),
                          patch.object(dev, "resolve_workspace_test_executables", return_value=binaries),
                          patch.object(subprocess, "run", side_effect=outputs[:index] + [partial])):
                        self.assertEqual(dev.main(["test", "playback", *flags]), 1)
            # Even a single-case target can return the right count for a different test.
            wrong = libtest(*names[:-1], names[-1] + "_other")
            with (self.subTest(mismatched=names[-1]),
                  patch.object(dev, "resolve_workspace_test_executables", return_value=binaries),
                  patch.object(subprocess, "run", side_effect=outputs[:index] + [wrong])):
                self.assertEqual(dev.main(["test", "playback", "--workspace"]), 1)
        for result, expected in [(libtest(), 1), (libtest(*core, "unrelated"), 1), (libtest(*core, code=101), 101)]:
            for flags in ([], ["--workspace"]):
                with (patch.object(dev, "resolve_workspace_test_executables", return_value=binaries),
                      patch.object(subprocess, "run", return_value=result)):
                    self.assertEqual(dev.main(["test", "playback", *flags]), expected)
        with patch.object(subprocess, "run") as run:
            self.assertEqual(dev.main(["test", "playback", "--dry-run"]), 0)
            run.assert_not_called()

    def test_photo_requires_every_group_and_only_runs_rust_harnesses(self):
        groups = [
            ["photo::exif::tests::orientation", "geometry::tests::zoom",
             "player::prepare::tests::native_photo_identity",
             "player::machine::tests::photo_load", "player::tests::photo_restart",
             "keymap::tests::photo_rating_bindings", "keymap::tests::builtin_schemes_have_zero_conflicts_test"],
            ["catalog::tests::photo_navigation", "catalog::tests::filmstrip_edges",
             "catalog::photo_prefetch::tests::priority", "playback::slideshow::tests::toggle",
             "playback::tests::photo_transform", "model::tests::photo_navigation_preserves_rating",
             "model::tests::photo_edits::photo_history",
             "plugins::tests::late_decode_cannot_claim_media_opened_during_the_next_prepare"],
            ["ui::state::tests::filmstrip_clear", "ui::contract_tests::thumb_cache_lru",
             "ui::contract_tests::photo_ratings", "ui::viewport::tests::photo_zoom",
             "ui::viewport_cards::filmstrip_tests::label", "ui::info::tests::photo_format",
             "ui::context_menu::tests::photo_menu", "ui::native_photo::tests::cancel",
             "platform::photo::tests::photo_budget"],
        ]
        outputs = [libtest(*group) for group in groups]
        with patch.object(subprocess, "run", side_effect=outputs) as run:
            self.assertEqual(dev.main(["test", "photo"]), 0)
            commands = [call.args[0] for call in run.call_args_list]
            self.assertEqual([cmd[4:cmd.index("--")] for cmd in commands],
                             [["iris-core", "--lib"], ["iris-app", "--lib"], ["iris", "--bin", "iris"]])
            for cmd in commands:
                self.assertEqual(cmd[:4], ["cargo", "test", "--locked", "-p"])
                self.assertIn("--test-threads=1", cmd)
                self.assertNotIn("--ignored", cmd)
        binaries = {("iris-core", "lib"): Path("core-test"), ("iris-app", "lib"): Path("app-test"),
                    ("iris", "bin:iris"): Path("iris-test")}
        with (patch.object(dev, "resolve_workspace_test_executables", return_value=binaries) as resolve,
              patch.object(subprocess, "run", side_effect=outputs) as run):
            self.assertEqual(dev.main(["test", "photo", "--workspace"]), 0)
            self.assertEqual(resolve.call_args.args[1], list(binaries))
            for (_, binary), invocation, command in zip(binaries.items(), run.call_args_list, commands, strict=True):
                self.assertEqual(invocation.args[0], [str(binary), *command[command.index("--") + 1:]])
        for index, group in enumerate(groups):
            for missing in group:
                partial = libtest(*(name for name in group if name != missing))
                with (self.subTest(missing=missing),
                      patch.object(subprocess, "run", side_effect=outputs[:index] + [partial])):
                    self.assertEqual(dev.main(["test", "photo"]), 1)
        for result, expected in [(libtest(), 1), (libtest(code=101), 101)]:
            with patch.object(subprocess, "run", return_value=result):
                self.assertEqual(dev.main(["test", "photo"]), expected)
        with patch.object(subprocess, "run") as run:
            self.assertEqual(dev.main(["test", "photo", "--dry-run"]), 0)
            run.assert_not_called()

    def test_compare_delegates_exact_arguments_and_exit_status(self):
        args = ["compare", "v0.0.34", "v0.0.35", "--results-dir", "a path"]
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 3)) as run:
            self.assertEqual(dev.main(args), 3)
            self.assertEqual(run.call_args.args[0], [sys.executable, "-B", "scripts/performance.py", *args])

    def test_desktop_runs_every_requested_suite_with_an_explicit_windows_capture_grant(self):
        with (patch.object(dev, "host", return_value=("windows", "x86_64")),
              patch.object(Path, "is_file", return_value=True),
              patch.object(dev.subprocess, "run", return_value=Mock(returncode=0)) as run):
            for command in (["test", "playback", "--desktop"], ["test", "photo", "--release"],
                            ["test", "photo", "--workspace", "--desktop"], ["test", "photo", "--desktop"]):
                self.assertEqual(dev.main(command), 1)
            common = ["test", "photo", "--desktop", "--allow-desktop-capture"]
            self.assertEqual(dev.main([*common, "--dry-run"]), 0)
            run.assert_not_called()
            self.assertEqual(dev.main([*common, "--matrix", "test corpus", "--mixed-media", "--release"]), 0)
            self.assertEqual(len(run.call_args_list), 5)
            for name, invocation in zip(("pipeline", "detail", "culling", "mode", "matrix"),
                                        run.call_args_list, strict=True):
                command = invocation.args[0]
                self.assertIn(f"scripts/test-photo-{name}.py", command)
                self.assertEqual("--allow-desktop-capture" in command, name != "culling")
                self.assertIn("--release", command)
                self.assertEqual(Path(command[command.index("--bin") + 1]).name, "iris.exe")
            self.assertIn(str(Path("test corpus").resolve()), run.call_args.args[0])
            run.reset_mock()
            self.assertEqual(dev.main([*common, "--collection"]), 0)
            commands = [call.args[0] for call in run.call_args_list]
            self.assertEqual(len(commands), 8)
            for name, cmd in zip(("animation", "gallery", "transfer", "previews", "reading"), commands[3:], strict=True):
                self.assertIn(f"scripts/test-photo-{name}.py", cmd)
                self.assertEqual("--allow-desktop-capture" in cmd, name != "transfer")
                self.assertEqual("--allow-desktop" in cmd, name == "transfer")
            run.reset_mock()
            run.side_effect = [Mock(returncode=code) for code in (1, 0, 0)]
            self.assertEqual(dev.main(common), 1)
            self.assertEqual(run.call_count, 3)

    def test_photo_desktop_rejects_iris_next_checkout_without_frozen_crate(self):
        with contextlib.redirect_stderr(io.StringIO()) as err, patch.object(dev.subprocess, "run") as run:
            self.assertEqual(dev.main(["test", "photo", "--desktop", "--dry-run"]), 1)
        run.assert_not_called()
        self.assertIn("frozen 0.0.67 checkout", err.getvalue())

    def test_bench_video_forwards_capture_and_offline_verification(self):
        for mode in ("capture", "verify"):
            with self.subTest(mode=mode), patch.object(dev.subprocess, "run") as run:
                run.return_value.returncode = 0
                self.assertEqual(dev.main(["bench", "video", mode, "example"]), 0)
                run.assert_called_once_with([sys.executable, "-B", "scripts/bench_video.py", mode, "example"], cwd=dev.ROOT)

    def test_bench_and_compare_photo_use_the_same_harness(self):
        for args, expected in [
            (["bench", "photo"], ["bench"]),
            (["bench", "photo", "--smoke", "--bin", "a path"], ["bench", "--smoke", "--bin", "a path"]),
            (["compare", "a", "b", "--photo", "--json"], ["compare", "a", "b", "--json"]),
        ]:
            with self.subTest(args=args), patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 4)) as run:
                self.assertEqual(dev.main(args), 4)
                run.assert_called_once_with([sys.executable, "-B", "scripts/bench_photo.py", *expected], cwd=dev.ROOT)


class Reports(unittest.TestCase):
    def setUp(self):
        self.target = Path(self.enterContext(tempfile.TemporaryDirectory())) / "target"
        self.prebuilt = self.target / "prebuilt"
        self.env = self.enterContext(patch.dict(os.environ, GITHUB_ACTIONS="false", CARGO_TARGET_DIR="",
                                               IRIS_V2_PREBUILT_FIXTURES=str(self.prebuilt)))
        self.commit = "a" * 40
        self.source = self.enterContext(patch.object(evidence, "source_state", return_value=(self.commit, False)))
        self.paths = {name: self.target / f"v2-ci/{name}.json" for name in report.PLUGINS}
        self.binary = self.target / "debug" / ("iris.exe" if os.name == "nt" else "iris")
        self.binary.parent.mkdir(parents=True)
        self.binary.write_bytes(b"debug binary")

    def harness(self, name):
        binary = self.binary.parent / "deps" / (name.replace("-", "_") + "-abc" + self.binary.suffix)
        binary.parent.mkdir(exist_ok=True)
        binary.write_bytes(name.encode())
        return evidence.file_sha256(binary)

    def test_per_crate_harness_layout_still_requires_correct_package_and_bytes(self):
        for package, suite in (("iris-app", "player_scoped_plugin"), ("iris-core", "lib")):
            stem = (package if suite == "lib" else suite).replace("-", "_")
            file = self.binary.parent / "build" / package / "a0b1" / "out" / (stem + "-a0b1" + self.binary.suffix)
            file.parent.mkdir(parents=True)
            file.write_bytes(b"tested executable")
            digest = evidence.file_sha256(file)
            self.assertTrue(report._harness(self.target, "debug", package, suite, digest))
            self.assertFalse(report._harness(self.target, "debug", "another", suite, digest))
            self.assertFalse(report._harness(self.target, "release", package, suite, digest))
            file.write_bytes(b"recompiled executable")
            self.assertFalse(report._harness(self.target, "debug", package, suite, digest))

    def publish_plugins(self):
        packages = json.loads((SCRIPTS.parent / "Resources/Plugins/index.json").read_bytes())["packages"]
        system, arch = evidence.host()
        # The debug receipt describes the host. Released guests keep
        # their lower API floor when the host adds optional capabilities.
        api = "0.0.10"
        smoke = {"status": "ok", "protocol": 2, "abi": 2, "api_version": api, "engine": "pulley64",
                 "os": system, "arch": "aarch64" if arch == "arm64" else arch, "debug": True,
                 "plugins": [{"plugin": row["id"], "content_sha256": row["content_sha256"], "wasm_bytes": 100,
                              "compile_ms": 1.0, "cache_hit_ms": 0.0, "instantiate_ms": 0.1, "callback_ms": 0.2}
                             for row in packages]}
        suites = {suite: set(names) for suite, names in report.CASES.items()}
        inventory = {("iris-plugin-host", suite): names.copy() for suite, names in suites.items()}
        for crate, suite, name in report.CI["MANUAL_TESTS"]:
            inventory.setdefault((crate, suite), set()).add(name)
        rows = report.CI["audit_ignored"](inventory, suites)
        fixtures = {package["file"]: package["sha256"] for package in packages}
        guests = ["contracts/contract-c.wasm", "contracts/iris_v2_contract_guest.wasm"]
        for manifest in (SCRIPTS.parent / "examples/plugins").glob("*/plugin.json"):
            guests.append("examples/" + json.loads(manifest.read_bytes())["id"] + ".irisplugin")
        for relative in guests:
            guest = self.prebuilt / relative
            guest.parent.mkdir(parents=True, exist_ok=True)
            guest.write_bytes(relative.encode())
            fixtures[guest.name] = evidence.file_sha256(guest)
        for crate, suite in inventory:
            fixtures[f"harness.{crate}.{suite}"] = self.harness(crate if suite == "lib" else suite)
        fixtures["private"] = "4" * 64
        with evidence.record_run(SCRIPTS.parent, self.paths) as run:
            run.passed("jit-smoke", smoke, run.watch(self.binary),
                       {row["plugin"]: row["content_sha256"] for row in smoke["plugins"]})
            run.passed("ignored-tests", rows, None, fixtures)

    def test_folder_playback_rechecks_observations_and_host_without_plugin_credit(self):
        path = self.target / "v2-contracts/folder-skips.json"
        observed = dict(intro=6, before_outro=10.9, after_outro=18, rewind=1.5,
                        manual_outro=11.9, nested_folder=0.7, privacy=0.7)
        fixtures = {"episode.mp4": "c" * 64, "ffmpeg": "d" * 64}
        with evidence.record_run(SCRIPTS.parent, {"folder-skips": path}) as run:
            binary = run.watch(self.binary)
            raw = dict(observations_seconds=observed, fixtures=fixtures, executable_sha256=binary,
                       checks=["intro", "natural-eof", "rewind", "manual-outro", "nested-folder",
                               "privacy", "media-unchanged"])
            run.passed("folder-skips", raw, binary, fixtures)
        data = report.collect(self.target)
        self.assertEqual(data["records"]["folder-skips"]["status"], "passed")
        self.assertEqual({r["status"] for r in data["matrix"].values()}, {"not_run"})
        self.binary.write_bytes(b"different player")
        self.assertEqual(report.collect(self.target)["records"]["folder-skips"]["status"], "invalid")
        self.binary.write_bytes(b"debug binary")
        observed["privacy"] = 6
        with evidence.record_run(SCRIPTS.parent, {"folder-skips": path}) as run:
            run.passed("folder-skips", raw, binary, fixtures)
        self.assertEqual(report.collect(self.target)["records"]["folder-skips"]["status"], "invalid")

    def test_photo_rating_queues_navigation_before_waiting_and_checks_both_replies(self):
        script = report.PHOTOS["queue_keys"]
        rated = (0.0, "[iris/control] key 4 handled=true")
        advanced = (0.1, "[iris/control] key right handled=true")
        session = Mock()
        session.wait_for.side_effect = [rated, advanced]
        script(session, "4", "right")
        self.assertEqual(session.mock_calls[:2], [call.send("key 4"), call.send("key right")])
        self.assertEqual(session.wait_for.call_count, 2)
        for replies in ([advanced, rated], [rated, (0.1, "[iris/control] key right handled=false")],
                        [(0.0, "[iris/control] key 4 handled=false"), advanced]):
            session.wait_for.side_effect = replies
            with self.subTest(replies=replies), self.assertRaises(AssertionError):
                script(session, "4", "right")

    def test_photo_marks_wait_for_writer_before_one_disk_read(self):
        read = report.PHOTOS["UI"]["read_photo_marks"]
        window = Mock()
        probes = iter([(False, None), (False, False), (True, True), (True, False)])

        def reply(prefix):
            ready, busy = next(probes)
            controls = None if busy is None else {"busy": busy}
            return 0, prefix + json.dumps({"media_ready": ready, "photo_culling": controls})

        window.wait_for.side_effect = reply
        db = Mock()

        def load(encoding):
            self.assertEqual(window.send.call_count, 4)
            return '{"rating": 4}'

        db.read_text.side_effect = load
        self.assertEqual(read(window, db), {"rating": 4})
        db.read_text.assert_called_once_with(encoding="utf-8")
        # A genuine failure after acknowledgment must propagate immediately.
        probes = iter([(True, False)])
        db.read_text.side_effect = PermissionError()
        with self.assertRaises(PermissionError):
            read(window, db)
        self.assertEqual(db.read_text.call_count, 2)

    def test_culling_posted_click_must_change_membership_before_one_disk_read(self):
        read = report.CULLING["read_saved_mark"]
        mark = report.CULLING["marks"]
        for button, color, count in (("label-5", "blue", 0), ("photo_undo-0", "green", 1),
                                     ("photo_redo-0", "blue", 0)):
            with self.subTest(button=button):
                window, db = Mock(), Mock()
                # A posted Windows click may still be idle. A fast commit may
                # also finish between two samples, with no observable busy pulse.
                before = dict(busy=False, filter=True, matches=1 - count, undo=True, redo=button == "photo_redo-0")
                after = dict(before, matches=count, redo=button == "photo_undo-0")
                states = [before, after]
                if button == "label-5":
                    states.insert(1, dict(after, busy=True))

                def reply(prefix):
                    ui = states.pop(0) if states else after
                    return 0, prefix + json.dumps(dict(media_ready=True, photo_culling=ui))

                window.wait_for.side_effect = reply
                old_color = "green" if count == 0 else "blue"
                db.read_text.side_effect = lambda encoding: json.dumps({"a": mark(4, old_color if states else color)})
                result = read(window, db, {}, "a", 4, color, after_click=(button, count))
                self.assertEqual(result, (mark(4, color), count))
                self.assertFalse(states)
                db.read_text.assert_called_once_with(encoding="utf-8")

    def test_culling_failure_diagnoses_actual_marks_without_paths_or_marker_contents(self):
        read = report.CULLING["read_saved_mark"]
        mark = report.CULLING["marks"]
        seed = {"private-sibling": mark(4, "red")}
        row = mark(4, "green")
        row["markers"]["seed"]["label"] = "private-text"
        records = {"private-target": row, "private-extra": mark(2, "red")}
        window, db = Mock(), Mock()
        state = dict(media_ready=True, photo_culling=dict(busy=False, filter=True, matches=0, undo=True, redo=False))
        window.wait_for.side_effect = lambda prefix: (0, prefix + json.dumps(state))
        db.read_text.return_value = json.dumps(records)
        with self.assertRaises(AssertionError) as failure:
            read(window, db, seed, "private-target", 4, "blue", after_click=("label-5", 0))
        message = str(failure.exception)
        self.assertIn("label-5", message)
        self.assertIn("rating=4, color=green, markers_match=False", message)
        self.assertIn("changed_siblings=1, extra_records=1", message)
        self.assertNotIn("private-", message)
        db.read_text.assert_called_once_with(encoding="utf-8")
        for change in ({"private-field": "private-data"}, {"rating": 4.0}, {"color": "private-data"}):
            db.read_text.return_value = json.dumps({**seed, "private-target": dict(mark(4, "blue"), **change)})
            with self.assertRaises(AssertionError) as failure:
                read(window, db, seed, "private-target", 4, "blue")
            self.assertNotIn("private-", str(failure.exception))

    def test_culling_rejection_requires_a_boolean_and_preserves_all_previous_fields(self):
        read = report.CULLING["read_saved_mark"]
        mark = report.CULLING["marks"]
        window, db = Mock(), Mock()
        state = dict(media_ready=True, photo_culling=dict(busy=False))
        window.wait_for.side_effect = lambda prefix: (0, prefix + json.dumps(state))
        unflagged = mark(2, "green")
        rejected = dict(unflagged, rejected=True)
        for expected, saved in [(False, unflagged), (True, rejected)]:
            db.read_text.return_value = json.dumps({"a": saved})
            self.assertEqual(read(window, db, {}, "a", 2, "green", rejected=expected), (saved, None))
        for broken in [unflagged, dict(rejected, rejected=1), dict(rejected, rejected="private-data"),
                       dict(rejected, markers={}), dict(rejected, rating=0), dict(rejected, color=None)]:
            db.read_text.return_value = json.dumps({"a": broken})
            with self.assertRaises(AssertionError) as failure:
                read(window, db, {}, "a", 2, "green", rejected=True)
            self.assertNotIn("private-data", str(failure.exception))

    def test_photo_report_checks_physical_scaling_and_does_not_grant_plugin_credit(self):
        path = self.target / "v2-contracts/photo-mode.json"
        red, green, blue, yellow = [237, 38, 40], [40, 223, 76], [34, 59, 237], [237, 214, 40]
        first = [red, green, blue, yellow]
        second = [green, blue, yellow, red]
        last = [blue, yellow, red, green]
        observed = dict(navigation=["03.png", "01.png", "02.mp4", "01.png", "03.png"],
                        rating_navigation=["03.png", "01.png"],
                        manual_to_next_ms=5170, ready_to_next_ms=5020,
                        frames=[first, second, first, last],
                        info_size=[328, 336], private_info_size=[328, 268],
                        ratings=[dict(rating=n, color="green", rejected=False, markers={
                            "seed": dict(id="seed", position_ms="0", label="keep", color="orange"),
                        }) for n in (4, 0)],
                        thumbnails=13, anchor_error_px=0.25, anchor_error_unit="source_px",
                        preview_width=82, preview_height=8200)
        for name, surface, zoom, label in [
            ("menu", [1800, 1200], 2, "200%"),
            ("resized", [900, 600], 3, "200%"),
            ("double_click", [900, 600], 2, "100%"),
            ("tiny", [1024, 1024], -5, "100%"),
            ("panorama", [900, 625], 6, "100%"),
        ]:
            observed[name] = dict(surface=surface, zoom=zoom, label=label)
        # At 2x backing scale this click is (440, -304) source pixels from
        # center at fit. At 1:1 pan restores X exactly and misses Y by 0.25.
        click = observed["double_click"]
        pan_x, pan_y = -330 / 3600, 228.25 / 2400
        click.update(viewport=[450, 300], click=[280, 112], pan=[pan_x, pan_y])
        fixtures = {f"{i:02d}.png": "c" * 64 for i in range(1, 16) if i != 2}
        fixtures.update({key: "d" * 64 for key in ("long.png", "02.mp4", "ffmpeg")})

        def publish():
            with evidence.record_run(SCRIPTS.parent, {"photo-mode": path}) as run:
                binary = run.watch(self.binary)
                raw = dict(observations=observed, fixtures=fixtures, executable_sha256=binary)
                run.passed("photo-mode", raw, binary, fixtures)
            return report.collect(self.target)

        data = publish()
        self.assertEqual(data["records"]["photo-mode"]["status"], "passed")
        self.assertEqual({r["status"] for r in data["matrix"].values()}, {"not_run"})
        for entry in (observed, observed["menu"], observed["double_click"]):
            with patch.dict(entry, path="/private-home/user-picture.jpg"):
                invalid = publish()["records"]["photo-mode"]
                self.assertEqual(invalid["status"], "invalid")
                self.assertNotIn("private-home", json.dumps(invalid))
        for field, value in [("label", "98%"), ("zoom", 3.71), ("zoom", True), ("surface", [0, 0])]:
            with self.subTest(field=field, value=value), patch.dict(observed["panorama"], {field: value}):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        for private in ([328, 336], [328, 345], [290, 200], [328, 0], [328, True], []):
            with self.subTest(private=private), patch.dict(observed, private_info_size=private):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        with patch.dict(observed, preview_height=8192):
            self.assertEqual(publish()["records"]["photo-mode"]["status"], "passed")
        for width, height in [(32, 32), (400, 40000), (82, 39999), (82, 1), (8200, 82),
                              (400, 8200), (82.0, 8200), (82, 8200.0)]:
            with (self.subTest(size=(width, height)),
                  patch.dict(observed, preview_width=width, preview_height=height)):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        with patch.dict(observed, rating_navigation=["01.png"]):
            self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        for manual, ready in ((4999, 4900), (5100, 5200), (5300, 0), (5000, True)):
            with (self.subTest(manual=manual, ready=ready),
                  patch.dict(observed, manual_to_next_ms=manual, ready_to_next_ms=ready)):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        for stale in (first, [[0, 0, 0]] * 4, second[:3], second[:3] + [blue],
                      second[:3] + [[236, 45, True]]):
            with (self.subTest(corners=stale),
                  patch.dict(observed, frames=[first, stale, first, last])):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        with patch.dict(observed, frames=[first, second, first]):
            self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        for record in observed["ratings"]:
            with self.subTest(rating=record["rating"]), patch.dict(record, markers={}):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        for changed in (dict(color=None), dict(rating=4), dict(rating=False), dict(markers={"extra": {}})):
            with self.subTest(changed=changed), patch.dict(observed["ratings"][1], changed):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        # Letterboxing must not change the fitted source scale. X is exactly at the limit.
        with (patch.dict(click, surface=[900, 750], viewport=[450, 375], click=[280, 140],
                         pan=[-331 / 3600, 285 / 2400]), patch.dict(observed, anchor_error_px=1)):
            self.assertEqual(publish()["records"]["photo-mode"]["status"], "passed")
        for changes, error in [
            ({}, 0),  # A plausible but fabricated summary.
            ({"pan": [pan_x, 229.25 / 2400]}, 1.25),
            ({"pan": [pan_x, 228 / 2400]}, 0.25),
            ({"pan": [pan_x + 1 / 3600, pan_y]}, 0.25),
            ({"pan": [pan_x]}, 0.25),
            ({"pan": [False, pan_y]}, 0.25),
            ({"click": [225.1, 112], "pan": [-0.6 / 3600, pan_y]}, 0.25),
            ({"click": [225, 112], "pan": [0, pan_y]}, 0.25),
            ({"click": [280, 150], "pan": [pan_x, 0]}, 0),
            ({"click": [225, 150], "pan": [0, 0]}, 0),
            ({"click": [280, -1]}, 0.25),
            ({"viewport": [450, 0]}, 0.25),
            ({"viewport": [450, 350], "click": [280, 137]}, 0.25),
        ]:
            with (self.subTest(changes=changes, error=error), patch.dict(click, changes),
                  patch.dict(observed, anchor_error_px=error)):
                self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        with patch.dict(click):
            del click["pan"]
            self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        with patch.dict(observed, anchor_error_unit="screen_px"):
            self.assertEqual(publish()["records"]["photo-mode"]["status"], "invalid")
        # The writer itself disallows non-finite JSON. Exercise replay directly.
        for field, value in [("pan", [pan_x, float("nan")]), ("click", [float("inf"), 112]),
                             ("viewport", [450, float("nan")]), ("zoom", float("inf"))]:
            with (self.subTest(field=field), patch.dict(click, {field: value}), self.assertRaises(ValueError)):
                report.PHOTOS["verify_observations"](observed)
        self.assertEqual(publish()["records"]["photo-mode"]["status"], "passed")
        self.binary.write_bytes(b"replaced")
        self.assertEqual(report.collect(self.target)["records"]["photo-mode"]["status"], "invalid")

    def test_no_receipts_keeps_all_gaps_and_history_separate(self):
        data = report.collect(self.target)
        self.assertEqual(set(data["records"]),
                         {"jit-smoke", "ignored-tests", "adaptive-receipt", "transport-receipt",
                          "ab-receipt", "folder-skips", "photo-mode", "photo-culling", "photo-pipeline", "photo-matrix", "photo-detail",
                          "photo-gallery", "photo-transfer", "photo-animation", "photo-previews", "photo-reading",
                          "behavior-walk"})
        self.assertEqual(set(data["matrix"]), {f"A{i:02d}" for i in range(1, 16)} | {f"L-{i:02d}" for i in range(1, 10)})
        self.assertEqual({row["status"] for row in data["matrix"].values()}, {"not_run"})
        self.assertIn("1.25", data["matrix"]["L-04"]["title"])
        self.assertEqual(len(data["history"]), 2)
        self.assertEqual({row["status"] for row in data["history"]}, {"historical"})
        self.assertIsNone(data["ci_verified"])
        with patch.object(report, "collect", return_value=data), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(dev.main(["report"]), 0)
            self.assertEqual(dev.main(["report", "--require-plugins"]), 1)

    def test_require_photo_checks_current_evidence_independently_of_plugins(self):
        data = report.collect(self.target)
        photo = data["records"]["photo-mode"]
        both = ["report", "--require-photo", "--require-plugins"]
        with (patch.object(report, "collect", return_value=data), contextlib.redirect_stdout(io.StringIO()),
              patch.object(subprocess, "run") as run):
            self.assertEqual(dev.main(["report"]), 0)
            for status in ("not_run", "historical", "skipped", "invalid", "failed"):
                with self.subTest(status=status), patch.dict(photo, status=status):
                    self.assertEqual(dev.main(["report", "--require-photo"]), 1)
            with patch.dict(photo, status="passed"):
                self.assertEqual(dev.main(["report", "--require-photo"]), 0)
                self.assertEqual(dev.main(both), 1)
                self.assertEqual({row["status"] for row in data["matrix"].values()}, {"not_run"})
            for kind in report.PLUGINS:
                data["records"][kind]["status"] = "passed"
            self.assertEqual(dev.main(["report", "--require-plugins"]), 0)
            self.assertEqual(dev.main(both), 1)
            with patch.dict(photo, status="passed"):
                self.assertEqual(dev.main(both), 0)
            run.assert_not_called()

    def test_valid_pair_partial_coverage_and_safe_ci_outputs(self):
        self.env.update(GITHUB_ACTIONS="true", GITHUB_RUN_ID="123", GITHUB_RUN_ATTEMPT="2", GITHUB_SHA=self.commit)
        self.publish_plugins()
        data = report.collect(self.target)
        self.assertEqual(data["records"]["ignored-tests"]["status"], "passed")
        self.assertEqual(data["matrix"]["A03"]["status"], "partial")
        self.assertEqual(data["matrix"]["L-04"]["status"], "not_run")
        self.assertEqual(data["matrix"]["L-06"]["status"], "not_run")
        self.assertEqual(data["matrix"]["L-09"]["status"], "not_run")
        self.assertTrue(data["matrix"]["A02"]["observed_cases"])
        self.assertFalse(any(row["status"] == "passed" for row in data["matrix"].values()))
        self.assertNotIn('"private"', json.dumps(data))
        out = self.target / "summary.json"
        summary = self.target / "step.md"
        summary.write_text("keep\n")
        self.env.update(GITHUB_STEP_SUMMARY=str(summary))
        with patch.object(report, "collect", return_value=data):
            self.assertEqual(dev.main(["report", "--output", str(out), "--github-summary", "--require-plugins"]), 0)
        self.assertEqual(json.loads(out.read_bytes()), data)
        self.assertIn("keep\n## Iris", summary.read_text(encoding="utf-8"))
        self.assertNotIn(str(self.target), summary.read_text(encoding="utf-8"))
        self.env["GITHUB_RUN_ATTEMPT"] = "3"
        self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "invalid")

    def test_mixed_runs_stale_source_dirty_tree_and_binary_substitution(self):
        self.publish_plugins()
        self.source.return_value = ("b" * 40, False)
        self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "historical")
        for state in ((self.commit, True), (None, None)):
            self.source.return_value = state
            self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "invalid")
        self.source.return_value = (self.commit, False)
        original = self.binary.read_bytes()
        self.binary.write_bytes(b"replaced")
        self.assertEqual(report.collect(self.target)["records"]["ignored-tests"]["status"], "invalid")
        self.binary.write_bytes(original)
        path = evidence.evidence_path(self.paths["ignored-tests"])
        saved = json.loads(path.read_bytes())
        for key, value in (("started_at", "2020-01-01T00:00:00Z"), ("arch", "another"),
                           ("source_dirty", True), ("run_id", "1")):
            evidence.write_json(path, {**saved, key: value})
            self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "invalid")

    def test_changed_guest_or_test_host_and_protected_evidence_paths(self):
        self.publish_plugins()
        current = report.collect(self.target)
        path = self.paths["ignored-tests"]
        original = path.read_bytes()
        with (patch.object(report, "ROOT", self.target.parent), patch.object(report, "collect", return_value=current),
              contextlib.redirect_stderr(io.StringIO())):
            for protected in (path, evidence.evidence_path(path)):
                self.assertEqual(dev.main(["report", "--output", str(protected)]), 1)
        self.assertEqual(path.read_bytes(), original)
        guest = self.prebuilt / "contracts/contract-c.wasm"
        guest.write_bytes(b"different")
        self.assertEqual(report.collect(self.target)["records"]["ignored-tests"]["status"], "invalid")
        self.publish_plugins()
        next((self.binary.parent / "deps").glob("plugin_v2_examples-*")).unlink()
        self.assertEqual(report.collect(self.target)["records"]["ignored-tests"]["status"], "invalid")

    def test_plugin_report_checks_wire_version_independently_of_rust_package(self):
        self.publish_plugins()
        self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "passed")
        path = self.paths["jit-smoke"]
        raw = json.loads(path.read_bytes())
        crate = tomllib.loads((SCRIPTS.parent / "crates/iris-api/Cargo.toml").read_text(encoding="utf-8"))
        floor = json.loads((SCRIPTS.parent / "crates/iris-plugin-guides/plugin.json").read_bytes())["api_version"]
        self.assertEqual(floor, "0.0.9")
        self.assertNotEqual(floor, raw["api_version"])
        for stale in {floor, crate["package"]["version"]} - {raw["api_version"]}:
            sidecar = evidence.evidence_path(path)
            sha = evidence.write_json(path, {**raw, "api_version": stale})
            evidence.write_json(sidecar, {**json.loads(sidecar.read_bytes()), "result_sha256": sha})
            self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "invalid")

    def test_rehashed_fake_inventory_and_wrong_api_never_receive_credit(self):
        self.publish_plugins()
        path = self.paths["ignored-tests"]
        sidecar = evidence.evidence_path(path)
        meta = json.loads(sidecar.read_bytes())
        rows = json.loads(path.read_bytes())
        fake = [dict(row) for row in rows]
        benchmark = next(row for row in fake if row.get("manual") == "engine benchmark")
        del benchmark["manual"]
        benchmark["suite"] = "lib"
        for forged in (rows[1:], rows + [rows[0]], [{**rows[0], "suite": "lib"}, *rows[1:]], fake):
            sha = evidence.write_json(path, forged)
            evidence.write_json(sidecar, {**meta, "result_sha256": sha})
            self.assertEqual(report.collect(self.target)["records"]["ignored-tests"]["status"], "invalid")
        self.publish_plugins()
        path = self.paths["jit-smoke"]
        sidecar = evidence.evidence_path(path)
        sha = evidence.write_json(path, {**json.loads(path.read_bytes()), "api_version": "99.0.0"})
        evidence.write_json(sidecar, {**json.loads(sidecar.read_bytes()), "result_sha256": sha})
        self.assertEqual(report.collect(self.target)["records"]["jit-smoke"]["status"], "invalid")

    def test_ab_requires_three_native_wraps_new_reader_and_unchanged_media_and_marker(self):
        driver = report.AB
        self.harness("player_scoped_plugin")
        executable = next((self.binary.parent / "deps").glob("player_scoped_plugin-*"))
        path = self.target / "v2-contracts/ab-receipt.json"
        directory = path.parent / "ab-loop"
        directory.mkdir(parents=True)
        samples = [[i * 40000, p / 25] for i, p in enumerate([*range(78), *range(35, 78), *range(35, 78), 35])]
        timeline = {"fps": 25, "sample_rate": 48000, "frame_count": 150, "keyframes": [0, 100]}
        calls = []

        def generate(work, *_):
            (Path(work) / "reference.mp4").write_bytes(b"synthetic")
            return timeline

        def launch(cmd, cwd, env, **options):
            self.assertEqual(cmd[:3], [str(executable), driver["TEST"], "--exact"])
            self.assertNotIn("--ignored", cmd)
            phase = env["IRIS_AB_PROBE_PHASE"]
            calls.append((phase, cwd))
            if phase == "writer":
                (Path(cwd) / "store").mkdir()
                evidence.write_json(Path(cwd) / "store/annotations.json",
                                    {"media": {"markers": {"ab-start": driver["MARKER"]}}})
            result = dict(phase=phase, pid=len(calls), marker=driver["MARKER"], start=1.375, end=3.125,
                          poll_ms=5, samples=samples if phase == "writer" else [])
            log = (f"running 1 test\ntest {driver['TEST']} ... IRIS_AB_PROBE=" + json.dumps(result)
                   + "\nok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 6.56s\n")
            return subprocess.CompletedProcess(cmd, 0, log)

        with (patch.dict(driver["run"].__globals__, generate=generate, build_media_test=lambda *_: executable),
              patch.object(driver["platform"], "platform", return_value=evidence.host()[0] + "-test"),
              patch.object(subprocess, "run", side_effect=launch),
              driver["record_receipt"](SCRIPTS.parent, path, "ab-receipt") as (raw, run)):
            run.started -= 7
            driver["run"](self.binary, self.binary, directory, raw, run)
        self.assertEqual([item[0] for item in calls], ["writer", "reader"])
        self.assertEqual(calls[0][1], calls[1][1])
        self.assertFalse(Path(calls[0][1]).exists())
        data = report.collect(self.target)
        self.assertEqual(data["records"]["ab-receipt"]["status"], "passed")
        self.assertEqual(data["matrix"]["A13"]["status"], "partial")
        self.assertEqual(data["matrix"]["L-06"]["status"], "partial")
        self.assertEqual(data["matrix"]["L-04"]["status"], "not_run")
        self.assertEqual(raw["measurements"]["loops"],
                         [{"start_error_ms": 25, "end_error_ms": -45, "event_gap_ms": 40}] * 3)
        self.assertNotIn(calls[0][1], json.dumps(data))

        writer, reader = raw["writer"], raw["reader"]
        for phase, forged in [
            ("reader", dict(reader, output=reader["output"].replace('"pid": 2', '"pid": 1'))),
            ("reader", dict(reader, output=reader["output"].replace("1375", "1376"))),
            ("reader", dict(reader, source_sha256="1" * 64)),
            ("reader", dict(reader, store_sha256="2" * 64)),
            ("writer", dict(writer, output=writer["output"].replace(json.dumps(samples), json.dumps(samples[:-1])))),
            ("writer", dict(writer, output=writer["output"].replace("[3120000, 1.4]", "[3120000, 0]"))),
            ("writer", dict(writer, output=writer["output"].replace("1 passed", "0 passed"))),
            ("fixture", dict(raw["fixture"], timeline=dict(timeline, keyframes=[0, 25, 50]))),
        ]:
            with self.subTest(phase=phase), self.assertRaises(ValueError):
                driver["verify_ab"]({**raw, phase: forged}, 7)
        with self.assertRaises(ValueError):
            driver["verify_ab"](raw, 1)
        (directory / "reference.mp4").write_bytes(b"changed")
        self.assertEqual(report.collect(self.target)["matrix"]["L-06"]["status"], "invalid")

    def test_transport_replays_measurements_without_claiming_display_or_underflow(self):
        kind = "transport-receipt"
        path = self.target / f"v2-contracts/{kind}.json"
        binary = path.parent / "transport-4k/reference.mp4"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"sample")
        fixture = {"sha256": evidence.file_sha256(binary), "bytes": 6, "width": 3840, "height": 2160,
                   "codec": "h264", "ffmpeg_sha256": "c" * 64, "ffprobe_sha256": "f" * 64,
                   "peak_one_second_bytes": 4, "packet_bytes_per_second": {"0": 4}}
        evidence.write_json(binary.with_name("fixture.json"), fixture)
        digest = self.harness("player_scoped_plugin")
        measured = {"samples": [{"bytes": 6, "fetch_ms": 500, "bytes_per_second": 12, "deadline_missed": False}] * 500,
                    "elapsed_seconds": 600, "debug": True, "scope": "transport", "cleanup_ms": 1,
                    "sampled_host_ledger_bytes": 1, "target_bytes_per_second": 5, "total_bytes": 3000,
                    "paced_bytes_per_second": 5, "deadline_misses": 0}
        log = ("running 1 test\nIRIS_V2_TRANSPORT_RECEIPT=" + json.dumps(measured)
               + f"\ntest {report.TRANSPORT['TRANSPORT_TEST']} ... ok\n"
               + "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 600.00s\n")
        for elapsed, expected in ((1, "invalid"), (601, "passed")):
            with evidence.record_run(SCRIPTS.parent, {kind: path}) as run:
                run.started -= elapsed
                raw = {"output": log, "exit_code": 0, "source_commit": self.commit, "source_dirty": False,
                       "test_executable_sha256": digest, "platform": evidence.host()[0] + "-test",
                       "machine": evidence.host()[1], "transport": measured, "fixture": fixture, "peak_rss_bytes": 42}
                run.passed(kind, raw, digest, {"reference.mp4": fixture["sha256"]})
            data = report.collect(self.target)
            self.assertEqual(data["records"][kind]["status"], expected)
        self.assertEqual(data["matrix"]["L-04"]["status"], "partial")
        self.assertEqual(data["matrix"]["L-05"]["status"], "not_run")
        slower = dict(measured, samples=measured["samples"][:250], total_bytes=1500, paced_bytes_per_second=2.5)
        raw.update(output=log.replace(json.dumps(measured), json.dumps(slower)), transport=slower)
        with evidence.record_run(SCRIPTS.parent, {kind: path}) as run:
            run.started -= 601
            run.passed(kind, raw, digest, {"reference.mp4": fixture["sha256"]})
        data = report.collect(self.target)
        self.assertEqual(data["matrix"]["L-04"]["status"], "failed")
        self.assertEqual(data["records"][kind]["paced_bytes_per_second"], 2.5)

    def test_media_needs_real_measurement_and_matching_fixture_bytes(self):
        kind = "adaptive-receipt"
        path = self.target / f"v2-contracts/{kind}.json"
        digest = self.harness("player_scoped_plugin")
        directory = path.parent / "adaptive"
        directory.mkdir(parents=True)
        files = {}
        for name in ("reference.mp4", "hls.m3u8", "hls-00.ts"):
            (directory / name).write_bytes(b"fixture")
            files[name] = hashlib.sha256(b"fixture").hexdigest()
        log = ("running 1 test\nhls.m3u8: native decode/seek passed; null output |avsync| p95=0.012345s n=50\n"
               f"test {report.PLAYBACK['HLS_TEST']} ... ok\n"
               "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 2.64s\n")
        for output, status in ((log, "passed"), (log.replace("n=50", "n=2"), "invalid"), (log, "passed")):
            with evidence.record_run(SCRIPTS.parent, {kind: path}) as run:
                raw = {"output": output, "exit_code": 0, "files": files, "source_commit": self.commit,
                       "platform": evidence.host()[0] + "-test",
                       "source_dirty": False, "ffmpeg_sha256": "a" * 64, "test_executable_sha256": digest}
                run.passed(kind, raw, digest, files)
            self.assertEqual(report.collect(self.target)["records"][kind]["status"], status)
        (directory / "hls-00.ts").write_bytes(b"stale")
        self.assertEqual(report.collect(self.target)["records"][kind]["status"], "invalid")
        evidence.evidence_path(path).unlink()
        self.assertEqual(report.collect(self.target)["records"][kind]["status"], "invalid")
        with self.assertRaises(KeyboardInterrupt), evidence.record_run(SCRIPTS.parent, {kind: path}):
            raise KeyboardInterrupt
        self.assertEqual(report.collect(self.target)["records"][kind]["status"], "failed")


class CullingAndBundle(unittest.TestCase):
    """Replay the producer's receipt format in a real, isolated Git checkout without opening a window."""

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "GITHUB_", "CARGO_TARGET_DIR"))}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.enterContext(patch.object(report, "ROOT", self.root))
        self.out = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.err = self.enterContext(contextlib.redirect_stderr(io.StringIO()))
        (self.root / ".gitignore").write_text("/target\n")
        (self.root / "docs").mkdir()
        for name in ("Cargo.toml", "docs/TESTING.md", "docs/PLUGIN_V2_ARCHITECTURE.md"):
            shutil.copyfile(SCRIPTS.parent / name, self.root / name)
        for args in (("init", "-q"), ("add", "."),
                     ("-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-qm", "sample")):
            subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)
        self.target = self.root / "target"
        self.path = self.target / "v2-contracts/photo-culling.json"
        self.sidecar = evidence.evidence_path(self.path)
        self.binary = self.target / "release" / ("iris.exe" if os.name == "nt" else "iris")
        self.binary.parent.mkdir(parents=True)
        self.binary.write_bytes(b"release test host")
        self.zip = self.target / "results.zip"
        self.output = self.target / "report.json"
        self.summary = self.target / "step.md"
        os.environ["GITHUB_STEP_SUMMARY"] = str(self.summary)

    def publish(self):
        observed = {
            "counts": [4, 2, 1, 2, 1, 4, 3, 2, 1, 0, 1, 0, 4, 2, 1, 4, 4, 3, 4, 3, 4, 3, 4, 4, 3],
            "ratings": [4, 0, 4, 2, 2, 2],
            "labels": ["blue", "green", "blue", "green"],
            "opened": ["a.png", "b.png", "a.png"],
            "rejections": [True, False, True, False, True],
            "reopened": {"matches": 3, "next": "b.png", "previous": "d.png"},
            "originals_unchanged": True,
            "private_controls": None, "windows": 2,
        }
        report.CULLING["verify_observations"](observed)
        write_card = report.CULLING["UI"]["ui"]["write_synthetic_test_png"]
        with evidence.record_run(self.root, {"photo-culling": self.path}, "release") as run:
            cards = [write_card(self.target / f"{name}.png", 480 + 40 * i, 360) for i, name in enumerate("abcd")]
            fixtures = {p.name: run.watch(p) for p in cards}
            host = run.watch(self.binary)
            raw = dict(observations=observed, fixtures=fixtures, executable_sha256=host)
            run.passed("photo-culling", raw, host, fixtures)

    def publish_walk(self, replay=walk_trial):
        path = self.path.with_name("behavior-walk.json")
        with (patch.object(walk, "ROOT", self.root),
              patch.object(walk, "play", side_effect=lambda binary, paths, steps: replay(steps))):
            walk.collect(self.binary, path, 17, release=True)
        return path

    def test_walk_requires_both_trials_and_exports_only_verified_facts(self):
        self.enterContext(patch.object(evidence, "host", return_value=("macos", "arm64")))
        args = ["report", "--require-behavior", "--output", str(self.output)]
        self.assertEqual(dev.main(["report"]), 0)
        self.assertEqual(dev.main(args), 1)
        path = self.publish_walk()
        sidecar = evidence.evidence_path(path)
        meta = json.loads(sidecar.read_bytes())
        evidence.write_json(sidecar, dict(meta, log="/private-home/sample.png"))
        self.assertEqual(dev.main([*args, "--github-summary", "--bundle", str(self.zip)]), 0, self.err.getvalue())
        data = json.loads(self.output.read_bytes())
        row = data["records"][walk.KIND]
        self.assertEqual(row["status"], "passed")
        self.assertEqual(row["observations"]["seed"], 17)
        self.assertEqual(row["observations"]["steps"], len(walk.schedule(17)))
        self.assertEqual(row["observations"]["control_steps"], 3)
        self.assertEqual(row["observations"]["control"]["check"], "displayed-content")
        self.assertEqual({r["status"] for k, r in data["records"].items() if k != walk.KIND}, {"not_run"})
        self.assertEqual({r["status"] for r in data["matrix"].values()}, {"not_run"})
        archive = bundle.verify_bundle(self.zip)
        self.assertEqual(archive["records"][walk.KIND]["status"], "passed")
        self.assertEqual(archive["attachments"], [])
        self.assertIn("Seed 17", self.summary.read_text(encoding="utf-8"))
        for private in ("private-home", '"trials"', '"samples"', str(self.root)):
            self.assertNotIn(private, json.dumps([data, archive]))
        self.assertEqual(dev.main([*args, "--require-photo"]), 1)

        original = path.read_bytes()
        for label, change in (
            ("empty run", lambda d: d.update(trials=[])),
            ("no primary frames", lambda d: d["trials"][0].update(frames=[])),
            ("unfinished primary", lambda d: d["trials"][0]["frames"].pop()),
            ("missing control", lambda d: d["trials"].pop()),
            ("reused primary", lambda d: d["trials"][1].update(frames=d["trials"][0]["frames"][:3])),
            ("control exit", lambda d: d["trials"][1].update(exit_code=1)),
            ("forged verdict", lambda d: d["control"].update(actual=d["control"]["expected"])),
            ("wrong inputs", lambda d: d["fixtures"].update({"guard.png": "9" * 64})),
            ("wrong host", lambda d: d.update(executable_sha256="7" * 64)),
        ):
            with self.subTest(label=label):
                raw = json.loads(original)
                change(raw)
                evidence.write_json(sidecar, dict(meta, result_sha256=evidence.write_json(path, raw),
                                                  fixtures=raw["fixtures"], executable_sha256=raw["executable_sha256"]))
                self.assertEqual(dev.main(args), 1)
                self.assertEqual(json.loads(self.output.read_bytes())["records"][walk.KIND]["status"], "invalid")
        path.write_bytes(original)
        evidence.write_json(sidecar, meta)
        self.binary.write_bytes(b"rebuilt")
        self.assertEqual(dev.main(args), 1)

    def test_walk_cannot_cross_checkouts_platforms_or_ci_attempts(self):
        self.enterContext(patch.object(evidence, "host", return_value=("macos", "arm64")))
        path = self.publish_walk()
        sidecar = evidence.evidence_path(path)
        meta = json.loads(sidecar.read_bytes())

        def status():
            return report.collect(self.target)["records"][walk.KIND]["status"]

        for key, value in (("arch", "x86_64"), ("source_dirty", True), ("source_commit", "b" * 40)):
            evidence.write_json(sidecar, dict(meta, **{key: value}))
            self.assertEqual(status(), "historical" if key == "source_commit" else "invalid")
        evidence.write_json(sidecar, meta)
        with patch.object(evidence, "host", return_value=("windows", "arm64")):
            self.assertEqual(status(), "invalid")
        with patch.dict(os.environ, GITHUB_ACTIONS="true", GITHUB_RUN_ID="17", GITHUB_RUN_ATTEMPT="1",
                        GITHUB_SHA=meta["source_commit"]):
            self.assertEqual(status(), "invalid")
            self.publish_walk()
            self.assertEqual(status(), "passed")
            for key, value in (("GITHUB_RUN_ID", "18"), ("GITHUB_RUN_ATTEMPT", "2"), ("GITHUB_SHA", "c" * 40)):
                with patch.dict(os.environ, {key: value}):
                    self.assertEqual(status(), "invalid")
        self.assertEqual(status(), "invalid")

    def test_walk_distinguishes_confirmed_mismatch_from_incomplete_evidence(self):
        self.enterContext(patch.object(evidence, "host", return_value=("macos", "arm64")))

        def mismatch(steps):
            trial = walk_trial(steps)
            trial["frames"] = trial["frames"][:3]
            trial["frames"][-1]["samples"] = trial["frames"][1]["samples"] * 2
            return trial

        def timeout(steps):
            trial = walk_trial(steps)
            if len(steps) == 3:
                trial.update(reason="timeout", stage="observe", exit_code=None)
            return trial

        def rejected(status):
            self.assertEqual(dev.main(["report", "--require-behavior", "--output", str(self.output)]), 1)
            row = json.loads(self.output.read_bytes())["records"][walk.KIND]
            self.assertEqual(row["status"], status)
            return row

        path = self.publish_walk(mismatch)
        failed = rejected("failed")
        self.assertEqual(failed["observations"]["shortest"], walk.schedule(17)[:3])
        self.assertIn("Replay reproduced", failed["summary"])
        sidecar = evidence.evidence_path(path)
        raw = json.loads(path.read_bytes())
        digest = evidence.write_json(path, dict(raw, shortest=[]))
        evidence.write_json(sidecar, dict(json.loads(sidecar.read_bytes()), result_sha256=digest))
        rejected("invalid")
        for action, changed, check, label in (
            ("click-1", dict(index=2), "committed-index", "index"),
            ("guard", dict(generation=2), "media-reloaded", "generation"),
        ):
            def wrong_state(steps):
                trial = walk_trial(steps)
                if action in steps:
                    trial["frames"] = trial["frames"][:steps.index(action) + 1]
                    trial["frames"][-1].update(changed)
                return trial

            with self.subTest(check=check):
                self.publish_walk(wrong_state)
                failed = rejected("failed")
                self.assertEqual(failed["observations"]["failure"]["check"], check)
                self.assertIn(label, failed["summary"])
                self.assertNotIn("displayed card", failed["summary"])
        self.publish_walk(timeout)
        self.assertEqual(rejected("skipped")["summary"], "timeout")
        with self.assertRaises(InterruptedError), evidence.record_run(self.root, {walk.KIND: path}):
            raise InterruptedError("private")
        self.assertFalse(path.exists())
        self.assertEqual(rejected("skipped")["summary"], "interrupted")

    def test_walk_report_keeps_the_first_failure_and_distinguishes_replay_outcomes(self):
        self.enterContext(patch.object(evidence, "host", return_value=("macos", "arm64")))
        for replay, label in (("pass", "Replay passed"), ("timeout", "Replay incomplete"),
                              ("different", "Replay differed")):
            def attempt(steps):
                result = walk_trial(steps)
                if len(steps) == 18 or replay == "different":
                    result["frames"] = result["frames"][:3]
                    source = 1 if len(steps) == 18 else 0
                    result["frames"][-1]["samples"] = result["frames"][source]["samples"] * 2
                elif replay == "timeout":
                    result.update(reason="timeout", stage="observe", frames=[], exit_code=None)
                return result

            with self.subTest(replay=replay):
                self.publish_walk(attempt)
                self.assertEqual(dev.main(["report", "--require-behavior", "--output", str(self.output)]), 1)
                row = json.loads(self.output.read_bytes())["records"][walk.KIND]
                self.assertEqual(row["status"], "failed")
                self.assertEqual(row["observations"]["failure"]["actual"], 1)
                self.assertIsNone(row["observations"]["shortest"])
                self.assertIn(label, row["summary"])

    def test_real_receipt_and_synthetic_cards_round_trip_without_plugin_or_photo_mode_credit(self):
        self.assertEqual(dev.main(["report", "--require-culling"]), 1)
        self.publish()
        args = ["report", "--bundle", str(self.zip), "--attach", str(self.target / "a.png"),
                str(self.target / "b.png"), "--attach", str(self.sidecar), "--require-culling",
                "--github-summary", "--output", str(self.output)]
        self.assertEqual(dev.main(args), 0, self.err.getvalue())
        data = json.loads(self.output.read_bytes())
        row = data["records"]["photo-culling"]
        self.assertEqual(row["status"], "passed")
        self.assertEqual(row["observations"]["windows"], 2)
        self.assertEqual(row["executable_sha256"], evidence.file_sha256(self.binary))
        self.assertEqual(row["build_mode"], "release")
        self.assertIn("--release", row["command"])
        self.assertIn("photo-culling", self.summary.read_text(encoding="utf-8"))
        self.assertEqual({m["status"] for m in data["matrix"].values()}, {"not_run"})
        self.assertEqual(dev.main(["report", "--require-culling", "--require-photo"]), 1)
        self.assertEqual(dev.main(["report", "--require-photo"]), 1)
        (self.root / "untracked").write_bytes(b"dirty")
        self.assertEqual(dev.main(["report", "--require-culling"]), 1)
        self.assertEqual(dev.main(["verify-bundle", str(self.zip)]), 0)
        verified = bundle.verify_bundle(self.zip)
        self.assertEqual(verified["records"]["photo-culling"]["status"], "passed")
        self.assertEqual([a["kind"] for a in verified["attachments"]], ["screenshot", "screenshot", "unverified"])
        self.zip.write_bytes(self.zip.read_bytes()[:-1])
        self.assertEqual(dev.main(["verify-bundle", str(self.zip)]), 1)

    def test_pipeline_must_have_the_right_corners_and_release_state_even_after_rehashing(self):
        self.assertEqual(dev.main(["report", "--require-pipeline"]), 1)
        pipeline = report.PIPELINE
        swatches = pipeline["frames"].SWATCHES
        frames = {step: [[list(swatches[k]) for k in card] for card in layouts]
                  for step, layouts in pipeline["VISIBLE"].items()}
        observed = dict(frames=frames, sequence=[0, 1, 2, 1, 0, 2, 1, 1], burst=[51, 49], windows=2,
                        full=[[3600, 2400], [3600, 2400]], resident=69120000,
                        peek=["100%", "100%"], held=["100%", "100%"], released=True, restored=[0, 0, 0],
                        private_reuse=False, private_history=False)
        if evidence.host()[0] == "macos":
            occluded = [[list(swatches[k]) for k in card] for card in pipeline["OCCLUDED_LAYOUT"]]
            observed["occlusion"] = [10, 11, occluded]
        path = self.path.with_name("photo-pipeline.json")
        fixtures = {}
        with evidence.record_run(self.root, {"photo-pipeline": path}, "release") as run:
            for name in pipeline["CARDS"]:
                card = self.target / name
                card.write_bytes(name.encode())
                fixtures[name] = run.watch(card)
            digest = run.watch(self.binary)
            run.passed("photo-pipeline", dict(executable_sha256=digest, fixtures=fixtures,
                                              observations=observed), digest, fixtures)
        self.assertEqual(dev.main(["report", "--require-pipeline"]), 0, self.err.getvalue())
        self.assertEqual(dev.main(["report", "--require-photo"]), 1)
        sidecar = evidence.evidence_path(path)
        meta = json.loads(sidecar.read_bytes())
        raw = json.loads(path.read_bytes())
        for change in ({"private_history": True}, {"released": False}, {"burst": [49, 51]},
                       {"private_path": "secret"}, {"windows": 2.0}, {"occlusion": {}},
                       {"frames": dict(frames, pair=frames["pair"][::-1])}):
            changed = dict(raw, observations=dict(observed, **change))
            evidence.write_json(sidecar, dict(meta, result_sha256=evidence.write_json(path, changed)))
            self.assertEqual(report.collect(self.target)["records"]["photo-pipeline"]["status"], "invalid")

    def test_invalid_observations_cannot_be_resealed_and_failure_survives_export(self):
        self.publish()
        original = self.path.read_bytes()
        meta = json.loads(self.sidecar.read_bytes())
        for changes in ({"windows": 2.0}, {"ratings": [4, False, 4, 2, 2, 2]},
                        {"rejections": [1, False, True, False, True]}, {"originals_unchanged": 1},
                        {"rejections": [True, False, True, True, True]}, {"originals_unchanged": False},
                        {"reopened": {"matches": 3, "next": "b.png", "previous": "a.png"}},
                        {"private_controls": {}}, {"opened": ["b.png", "a.png", "b.png"]}):
            raw = json.loads(original)
            raw["observations"].update(changes)
            meta["result_sha256"] = evidence.write_json(self.path, raw)
            evidence.write_json(self.sidecar, meta)
            self.assertEqual(report.collect(self.target)["records"]["photo-culling"]["status"], "invalid")
        self.publish()
        self.binary.write_bytes(b"substituted")
        self.assertEqual(dev.main(["report", "--bundle", str(self.zip), "--require-culling"]), 1)
        self.assertEqual(dev.main(["verify-bundle", str(self.zip)]), 0)
        self.assertEqual(bundle.verify_bundle(self.zip)["records"]["photo-culling"]["status"], "invalid")
        self.publish()
        self.sidecar.unlink()
        self.assertEqual(dev.main(["report", "--require-culling"]), 1)

    def test_report_collisions_and_existing_archives_never_modify_inputs_or_other_outputs(self):
        self.publish()
        self.summary.write_bytes(b"earlier step")
        self.output.write_bytes(b"earlier report")
        attached = self.target / "extra.json"
        attached.write_bytes(b'{"status":"failed"}')
        old = self.target / "existing.zip"
        old.write_bytes(b"earlier evidence")
        snapshot = {p: p.read_bytes() for p in (self.path, self.sidecar, self.binary, attached, old,
                                                 self.output, self.summary)}
        data = report.collect(self.target)
        with patch.object(report, "collect", return_value=data):
            for output, archive, summary in [
                (attached, self.zip, self.summary), (self.output, self.zip, attached),
                (self.output, self.zip, self.output), (self.zip, self.zip, self.summary),
                (self.output, self.zip, self.zip), (self.output, old, self.summary),
                (self.output, self.zip, None), (self.output, self.zip, self.sidecar),
                (self.path, self.zip, self.summary), (self.binary, self.zip, self.summary),
                (self.sidecar, self.zip, self.summary),
            ]:
                with self.subTest(output=output.name, archive=archive.name, summary=summary):
                    os.environ["GITHUB_STEP_SUMMARY"] = str(summary) if summary else ""
                    self.assertEqual(dev.main(["report", "--output", str(output), "--github-summary",
                                               "--attach", str(attached), "--bundle", str(archive)]), 1)
                    self.assertEqual({p: p.read_bytes() for p in snapshot}, snapshot)
                    self.assertFalse(self.zip.exists())
            self.assertEqual(dev.main(["report", "--attach", str(attached)]), 1)
            os.environ["GITHUB_STEP_SUMMARY"] = str(self.summary)
            self.assertEqual(dev.main(["report", "--output", str(self.summary), "--bundle", str(self.zip)]), 1)
            self.assertEqual(dev.main(["report", "--output", str(self.output), "--bundle", str(self.zip),
                                       "--attach", str(self.binary)]), 1)
            alias = self.target / "also.json"
            os.link(self.path, alias)
            os.environ["GITHUB_STEP_SUMMARY"] = str(alias)
            self.assertEqual(dev.main(["report", "--github-summary", "--bundle", str(self.zip)]), 1)
            self.assertFalse(self.zip.exists())
            self.assertEqual({p: p.read_bytes() for p in snapshot}, snapshot)


if __name__ == "__main__":
    unittest.main()
