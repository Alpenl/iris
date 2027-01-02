"""M0-3e counterexamples. No desktop, hardware, build, or network required."""

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("_iris_platform", Path(__file__).with_name("run.py"))
run = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run)

REV = "a" * 40


class MatrixPlan(unittest.TestCase):
    def test_all_native_targets_uncommitted(self):
        result = subprocess.run(
            [sys.executable, "-B", Path(__file__).with_name("run.py"), "--plan"],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=15,
        )
        self.assertEqual(result.returncode, 0, "no usable platform inventory")
        plan = json.loads(result.stdout)
        self.assertEqual(set(plan["targets"]), {
            "macos-arm64", "macos-x86_64", "windows-x86_64", "linux-wayland", "linux-x11",
        })
        self.assertEqual(plan["prerequisites"], ["M0-3c", "M0-3d"])
        self.assertTrue(plan["manual_review_required"])
        for row in plan["targets"].values():
            self.assertEqual(row["decision"], "pending")
            for key in ("minimum_os", "minimum_gpu", "minimum_libraries", "driver", "owner",
                        "oldest_device", "software_fallback", "hardware_decode", "hdr"):
                self.assertIsNone(row[key])

    def setUp(self):
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(run, "source_state", return_value=(REV, False)))
        # A legitimate recipe-editing branch may temporarily have stale pins.
        # Exercise the repository's real offline checks with an isolated lock.
        self.pin = self.directory / "lock.json"
        digest = run.SDK["normalized_sha256"]
        self.lock = {
            "schema": 1, "release_tag": "media-sdk-v1",
            "sources_lock_sha256": digest(run.SDK["SOURCES_LOCK"]),
            "build_media_sha256": digest(run.SDK["BUILD_MEDIA"]),
            "targets": {
                target: {"url": "https://github.com/Alpenl/iris/releases/download/"
                                f"media-sdk-v1/media-sdk-{target}.tar.gz", "sha256": "a" * 64}
                for target in ("windows-x86_64", "macos-arm64", "macos-x86_64")
            },
        }
        self.pin.write_text(json.dumps(self.lock), encoding="utf-8")
        self.enterContext(patch.dict(run.SDK, PREBUILT_LOCK=self.pin))

    def invoke(self, code, *args):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            self.assertEqual(run.main([str(a) for a in args]), code)
        self.assertNotIn("private", out.getvalue() + err.getvalue())
        if code == 2:
            self.assertFalse(out.getvalue())
            return
        return json.loads(out.getvalue())

    def sample(self, target):
        # Simulated platform calls, real collector, offline recipe and shape checks.
        system, arch, _, _ = run.TARGETS[target]
        env = {"DISPLAY": "private"}
        if target == "linux-wayland":
            env["WAYLAND_DISPLAY"] = "private"

        def probe(args):
            if args[-1] == "sysctl.proc_translated":
                return "ok", "0"
            if args[-1] == "hw.model":
                return "ok", "Mac14,8"
            return "ok", "1.2"

        with (patch.dict(os.environ, env, clear=True),
              patch.object(run.dev, "host", return_value=(system, arch)),
              patch.object(run.dev, "_mpv", return_value="found (link/load untested)"),
              patch.object(run.dev, "_probe", side_effect=probe),
              patch.object(sys, "getwindowsversion", create=True) as win,
              patch.object(os, "confstr", create=True, return_value="glibc 2.39"),
              patch.object(run.platform, "freedesktop_os_release",
                           return_value={"ID": "ubuntu", "VERSION_ID": "24.04", "NAME": "private"})):
            win.return_value.platform_version = (10, 0, 26100)
            return self.invoke(0, "--target", target)

    def store(self, obj):
        path = self.directory / (obj["target"] + ".json")
        path.write_text(json.dumps(obj), encoding="utf-8")
        return path

    def test_environment_is_not_a_support_decision(self):
        files = [self.store(self.sample(key)) for key in run.TARGETS]
        matrix = self.invoke(0, "--matrix", *files)
        self.assertTrue(matrix["inventory_complete"])
        self.assertTrue(matrix["manual_review_required"])
        self.assertEqual((matrix["tested_support"], matrix["unsupported"]), ([], []))
        for row in matrix["targets"].values():
            self.assertIsNone(row["minimum_os"])
            self.assertEqual(row["decision"], "pending")
        linux = matrix["targets"]["linux-wayland"]["observation"]
        self.assertEqual(linux["observed"]["glibc"], "2.39")
        self.assertIn("pkg_config_wayland-client", linux["observed"])
        self.assertEqual(linux["sdk"]["state"], "system-development-library-only")
        self.assertEqual(matrix["targets"]["windows-x86_64"]["observation"]["observed"]["os_version"],
                         "10.0.26100")

    def test_unobserved_linux_graphics_metadata_stays_unknown_and_incomplete(self):
        files = [self.store(self.sample(key)) for key in run.TARGETS]
        row = self.sample("linux-wayland")
        row["observed"]["pkg_config_wayland-client"] = None
        self.store(row)
        result = self.invoke(1, "--matrix", *files)
        self.assertEqual(result["missing_targets"], [])
        self.assertFalse(result["inventory_complete"])
        self.assertIsNone(result["targets"]["linux-wayland"]["minimum_libraries"])

    def test_wayland_cannot_be_relabelled_as_x11(self):
        row = dict(self.sample("linux-wayland"), target="linux-x11")
        self.invoke(2, "--matrix", self.store(row))

    def test_missing_duplicate_dirty_and_unrelated_inputs_do_not_cover_a_target(self):
        files = [self.store(self.sample(key)) for key in run.TARGETS]
        self.assertEqual(self.invoke(1, "--matrix", *files[:-1])["missing_targets"], ["linux-wayland"])
        self.invoke(2, "--matrix", *files, files[0])
        with patch.object(run, "source_state", return_value=(REV, True)):
            self.assertFalse(self.invoke(1, "--matrix", *files)["inventory_complete"])
        row = self.sample("linux-x11")
        self.store(dict(row, dirty=True))
        self.assertFalse(self.invoke(1, "--matrix", *files)["inventory_complete"])
        self.store(dict(row, commit="c" * 40))
        self.invoke(2, "--matrix", *files)

    def test_reject_untrusted_fields_cross_target_and_changes_to_recipe_or_collector(self):
        row = self.sample("macos-arm64")
        for bad in (dict(row, target="macos-x86_64"), dict(row, decision="supported"),
                    dict(row, collector_sha256="0" * 64), dict(row, manual_review_required=1),
                    dict(row, sdk=dict(row["sdk"], archive_sha256="1" * 64)),
                    dict(row, observed=dict(row["observed"], model_family="private")),
                    dict(row, observed=dict(row["observed"], serial="private"))):
            with self.subTest(keys=list(bad)):
                self.invoke(2, "--matrix", self.store(bad))
        path = self.store(row)
        path.write_text('{"dirty":true,' + json.dumps(row)[1:], encoding="utf-8")
        self.invoke(2, "--matrix", path)

    def test_do_not_count_xwayland_as_x11_or_headless_as_either(self):
        with patch.object(run.dev, "host", return_value=("linux", "x86_64")):
            for env in ({}, {"DISPLAY": "private", "WAYLAND_DISPLAY": "private"},
                        {"DISPLAY": "private", "XDG_SESSION_TYPE": "wayland"}):
                with patch.dict(os.environ, env, clear=True):
                    self.invoke(2, "--target", "linux-x11")
            with patch.dict(os.environ, {"DISPLAY": "private"}, clear=True):
                self.invoke(2, "--target", "linux-wayland")
                self.invoke(2, "--target", "macos-arm64")

    def test_do_not_count_translated_process_as_native_intel(self):
        with (patch.object(run.dev, "host", return_value=("macos", "x86_64")),
              patch.object(run.dev, "_probe", return_value=("ok", "1"))):
            self.invoke(2, "--target", "macos-x86_64")

    def test_missing_development_file_is_a_real_failure_without_paths(self):
        private = self.directory / "private"
        with (patch.dict(os.environ, MPV_LIB_DIR=str(private)),
              patch.object(run.dev, "host", return_value=("macos", "arm64")),
              patch.object(run.dev, "_probe", return_value=("ok", "14.1"))):
            data = self.invoke(1, "--target", "macos-arm64")["observed"]
            self.assertEqual(data["mpv_files"], "missing-or-unavailable")
            self.assertIsNone(data["model_family"])

    def test_diagnostics_and_identifiers_never_become_versions_or_models(self):
        with (patch.object(run.dev, "host", return_value=("macos", "arm64")),
              patch.object(run.dev, "_mpv", return_value="found (link/load untested)"),
              patch.object(run.dev, "_probe", return_value=("ok", "14.1\nprivate")) as probe):
            data = self.invoke(1, "--target", "macos-arm64")["observed"]
            self.assertIsNone(data["os_version"])
            self.assertIsNone(data["model_family"])
            self.assertEqual([c.args[0] for c in probe.call_args_list],
                             [["/usr/bin/sw_vers", "-productVersion"], ["/usr/sbin/sysctl", "-n", "hw.model"]])

    def test_macos_virtual_model_is_accepted_and_missing_model_family_is_incomplete(self):
        def probe_for(model):
            def _probe(args):
                if args[-1] == "hw.model":
                    return model
                return "ok", "15.4"
            return _probe

        # VirtualMac2,1 (Apple Virtualization / macos-15 CI runner) must be accepted and complete.
        with (patch.object(run.dev, "host", return_value=("macos", "arm64")),
              patch.object(run.dev, "_mpv", return_value="found (link/load untested)"),
              patch.object(run.dev, "_probe", side_effect=probe_for(("ok", "VirtualMac2,1")))):
            row = self.invoke(0, "--target", "macos-arm64")
            self.assertEqual(row["observed"]["model_family"], "VirtualMac2,1")
            self.assertTrue(run.complete(row))

        # Missing or unrecognized hw.model with otherwise valid macOS metadata must fail completeness.
        for bad_model in (("error", ""), ("ok", "Unknown9,9")):
            with (self.subTest(bad_model=bad_model),
                  patch.object(run.dev, "host", return_value=("macos", "arm64")),
                  patch.object(run.dev, "_mpv", return_value="found (link/load untested)"),
                  patch.object(run.dev, "_probe", side_effect=probe_for(bad_model))):
                row = self.invoke(1, "--target", "macos-arm64")
                self.assertEqual(row["observed"]["os_version"], "15.4")
                self.assertEqual(row["observed"]["mpv_files"], "found-load-untested")
                self.assertIsNone(row["observed"]["model_family"])
                self.assertFalse(run.complete(row))
                files = [self.store(row if key == "macos-arm64" else self.sample(key)) for key in run.TARGETS]
                result = self.invoke(1, "--matrix", *files)
                self.assertFalse(result["inventory_complete"])

    def test_stale_sdk_never_uses_installed_mpv_as_proof(self):
        previous = self.store(self.sample("macos-arm64"))
        self.lock["build_media_sha256"] = "0" * 64
        self.pin.write_text(json.dumps(self.lock), encoding="utf-8")
        self.invoke(2, "--matrix", previous)
        with (patch.object(run.dev, "host", return_value=("macos", "arm64")),
              patch.object(run.dev, "_mpv", return_value="found (link/load untested)"),
              patch.object(run.dev, "_probe", return_value=("ok", "14.1"))):
            row = self.invoke(1, "--target", "macos-arm64")
            self.assertEqual(row["sdk"], {"state": "missing-or-stale-pin"})


if __name__ == "__main__":
    unittest.main()
