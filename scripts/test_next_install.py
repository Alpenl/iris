"""Never launch, install, register or sign the fixture executables."""
from contextlib import redirect_stderr, redirect_stdout
import errno
from hashlib import sha256
import io
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import plistlib
import shlex
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile

if __package__:
    from .release import next_install as install
    from .release import package
else:
    from release import next_install as install
    from release import package


def header(target):
    """Inert headers for each target's native checks."""
    data = bytearray(512)
    if target.startswith("windows"):
        return windows_image("libmpv-2.dll", "KERNEL32.dll")
    elif target.startswith("macos"):
        machine = 0x100000c if target.endswith("arm64") else 0x1000007
        struct.pack_into("<IIII", data, 0, 0xfeedfacf, machine, 0, 2)
    else:
        data[:7] = b"\x7fELF\x02\x01\x01"
        struct.pack_into("<HHI", data, 16, 3, 62, 1)
    return bytes(data)


def windows_image(*imports, dll=False, delay=False, raw_offset=512):
    """Inert x64 headers and one import section. Never loaded as code."""
    data = bytearray(raw_offset + 512)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 128)
    struct.pack_into("<4sHH12xHHH", data, 128, b"PE\0\0", 0x8664, 1, 240, 2, 0x20b)
    optional = 128 + 24
    if dll:
        struct.pack_into("<H", data, 128 + 22, 0x2002)
    struct.pack_into("<I", data, optional + 108, 16)
    struct.pack_into("<8sIIII", data, optional + 240, b".rdata", 512, 4096, 512, raw_offset)
    if imports:
        index, width = (13, 32) if delay else (1, 20)
        struct.pack_into("<II", data, optional + 112 + 8 * index, 4096, width * (len(imports) + 1))
        for i, name in enumerate(imports):
            row = raw_offset + i * width
            entry = 192 + i * 64
            if delay:
                struct.pack_into("<II", data, row, 1, 4096 + entry)
            else:
                struct.pack_into("<I", data, row + 12, 4096 + entry)
            data[raw_offset + entry:raw_offset + entry + len(name)] = name.encode("ascii")
    return bytes(data)


def native_container(role):
    if role == "windows-x64-installer":
        return windows_image("USER32.dll")
    if role == "linux-x64-appimage":
        binary = bytearray(header("linux-x86_64"))
        binary[8:11] = b"AI\x02"
        squash = bytearray(b"hsqs" + bytes(128))
        struct.pack_into("<HH", squash, 28, 4, 0)
        struct.pack_into("<Q", squash, 40, 128)
        return bytes(binary) + squash
    block = plistlib.dumps({"resource-fork": {"blkx": [{"Name": role, "Data": b"mish" + bytes(256)}]}})
    footer = bytearray(512)
    struct.pack_into(">4sIIIQQQ", footer, 0, b"koly", 4, 512, 1, 0, 0, 512)
    struct.pack_into(">QQ", footer, 216, 512, len(block))
    return bytes(512) + block + bytes(footer)


class _Fixture(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix=""))).resolve()
        self.payload = self.root / "inputs"
        self.payload.mkdir()
        self.build = self.root / "build.json"
        self.out = self.root / "stage"

    def source(self, target="windows-x86_64", form="windows-setup", channel="dev", *, open_with=()):
        identity = install.identity(target, form, channel, open_with=open_with)
        manifest = dict(schema=1, version="0.0.68", commit="a1" * 20, build=7,
                        identity=identity, files={})
        self.add(manifest, identity["executable"], header(target))
        self.add(manifest, identity["compliance"] + "/LICENSE", b"fixture notice")
        directory = PurePosixPath(identity["executable"]).parent
        worker = directory / ("iris-pdf-worker.exe" if target.startswith("windows") else "iris-pdf-worker")
        data = windows_image("USER32.dll") if target.startswith("windows") else header(target) + b" worker"
        self.add(manifest, worker.as_posix(), data)
        manifest["files"][worker.as_posix()]["executable"] = True
        digest = PurePosixPath("Contents/Resources") if target.startswith("macos") else directory
        self.add(manifest, (digest / "iris-pdf-worker.sha256").as_posix(), sha256(data).hexdigest().encode() + b"\n")
        if target.startswith("windows"):
            self.add(manifest, "libmpv-2.dll", windows_image("USER32.dll", dll=True))
        return manifest

    def stage(self, manifest):
        raw = json.dumps(manifest, sort_keys=True).encode()
        self.build.write_bytes(raw)
        digest = sha256(raw).hexdigest()
        result = install.stage(self.payload, self.build, digest, self.out)
        self.assertEqual(result, install.verify(self.out, digest))
        return result, digest

    def add(self, manifest, name, data):
        path = self.payload / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        manifest["files"][name] = dict(size=len(data), sha256=sha256(data).hexdigest(),
                                       executable=name == manifest["identity"]["executable"])


class NextInstallTests(_Fixture):
    def test_pdf_worker_requires_native_sibling_and_exact_runtime_digest(self):
        for target, form, worker, digest in (
            ("windows-x86_64", "windows-zip", "iris-pdf-worker.exe", "iris-pdf-worker.sha256"),
            ("macos-arm64", "macos-app", "Contents/MacOS/iris-pdf-worker", "Contents/Resources/iris-pdf-worker.sha256"),
            ("linux-x86_64", "linux-extracted", "usr/bin/iris-pdf-worker", "usr/bin/iris-pdf-worker.sha256"),
        ):
            for fault in ("missing", "no-digest", "changed", "not-executable", "wrong-target"):
                manifest = self.source(target, form)
                if fault == "missing":
                    del manifest["files"][worker]
                elif fault == "no-digest":
                    del manifest["files"][digest]
                elif fault == "changed":
                    self.add(manifest, digest, b"0" * 64 + b"\n")
                elif fault == "not-executable":
                    manifest["files"][worker]["executable"] = False
                else:
                    data = header("macos-x86_64")
                    self.add(manifest, worker, data)
                    manifest["files"][worker]["executable"] = True
                    self.add(manifest, digest, sha256(data).hexdigest().encode() + b"\n")
                with self.subTest(target=target, fault=fault), self.assertRaises(ValueError):
                    self.stage(manifest)
                self.assertFalse(self.out.exists())

    def test_windows_worker_cannot_load_player_or_untracked_dll(self):
        for dll in ("libmpv-2.dll", "unknown.dll"):
            manifest = self.source()
            data = windows_image(dll, delay=True)
            self.add(manifest, "iris-pdf-worker.exe", data)
            manifest["files"]["iris-pdf-worker.exe"]["executable"] = True
            self.add(manifest, "iris-pdf-worker.sha256", sha256(data).hexdigest().encode() + b"\n")
            with self.subTest(dll=dll), self.assertRaises(ValueError):
                self.stage(manifest)
            self.assertFalse(self.out.exists())

    def test_missing_colocated_media_runtime_cannot_fall_back_to_the_builder(self):
        for form in ("windows-setup", "windows-zip"):
            manifest = self.source(form=form)
            self.add(manifest, "iris.exe", windows_image("KERNEL32.dll", "mpv-2.dll", raw_offset=65536))
            self.add(manifest, "other/mpv-2.dll", windows_image(dll=True))
            # Even an adjacent unlisted developer copy cannot help the installed program.
            (self.payload / "mpv-2.dll").write_bytes(windows_image(dll=True))
            with self.subTest(form=form), self.assertRaisesRegex(ValueError, "missing.*DLL"):
                self.stage(manifest)
            self.assertFalse(self.out.exists())

    def test_another_working_directory_cannot_supply_a_missing_indirect_dll(self):
        elsewhere = self.root / "other 工作 #"
        elsewhere.mkdir()
        (elsewhere / "codec.dll").write_bytes(windows_image(dll=True))
        manifest = self.source(form="windows-zip")
        self.add(manifest, "iris.exe", windows_image("LibMPV-2.DLL", "KERNEL32.DLL", raw_offset=65536))
        self.add(manifest, "libmpv-2.dll", windows_image("Codec.DLL", delay=True, dll=True))

        def command(action):
            raw = install.encode(manifest)
            self.build.write_bytes(raw)
            args = [sys.executable, "-E", "-S", "-B", str(Path(install.__file__).resolve()), action,
                    "--output", str(self.out), "--sha256", sha256(raw).hexdigest()]
            if action == "stage":
                args.extend(["--payload", str(self.payload), "--build-json", str(self.build)])
            return subprocess.run(args, cwd=elsewhere, capture_output=True, timeout=20)

        error = command("stage")
        self.assertEqual(error.returncode, 2)
        self.assertIn(b"missing colocated Windows DLL", error.stderr)
        self.assertNotIn(self.root.name.encode(), error.stderr)
        self.assertFalse(self.out.exists())
        # Case-insensitive names, SDK cycles, delay imports and OS API sets.
        codec = windows_image("LIBMPV-2.dll", "api-ms-win-core-file-l1-2-0.dll", dll=True)
        self.add(manifest, "codec.dll", codec)
        for action in ("stage", "verify"):
            result = command(action)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout)["version"], manifest["version"])
        with zipfile.ZipFile(next(self.out.glob("*.zip"))) as package:
            self.assertEqual(package.read("Iris Next Dev/codec.dll"), codec)
            binding = json.loads(package.read("Iris Next Dev/compliance/next-install.json"))
            self.assertEqual(binding["version"], manifest["version"])
            self.assertEqual(binding["build"], manifest["build"])
        self.assertEqual((elsewhere / "codec.dll").read_bytes(), windows_image(dll=True))

    def test_bad_images_and_out_of_range_imports_are_not_packaged(self):
        delayed = bytearray(windows_image("libmpv-2.dll", delay=True))
        struct.pack_into("<I", delayed, 512, 0)  # unsupported VA-based descriptor
        unbacked = bytearray(windows_image("libmpv-2.dll"))
        struct.pack_into("<I", unbacked, 512 + 12, 4096 + 512)  # one past section
        unterminated = bytearray(windows_image("libmpv-2.dll"))
        struct.pack_into("<I", unterminated, 128 + 24 + 112 + 8 + 4, 20)
        for replacement in (windows_image(), windows_image("kernel32.dll"), delayed, unbacked,
                            unterminated, windows_image("libmpv-2.dll", r"sub\codec.dll")):
            manifest = self.source()
            self.add(manifest, "iris.exe", replacement)
            with self.subTest(case=sha256(replacement).hexdigest()), self.assertRaises(ValueError):
                self.stage(manifest)
            self.assertFalse(self.out.exists())
        arm = bytearray(windows_image(dll=True))
        struct.pack_into("<H", arm, 128 + 4, 0xaa64)
        for dll in (windows_image(), arm, windows_image("missing.dll", dll=True)):
            manifest = self.source()
            self.add(manifest, "libmpv-2.dll", dll)
            with self.subTest(dll=sha256(dll).hexdigest()), self.assertRaises(ValueError):
                self.stage(manifest)
            self.assertFalse(self.out.exists())

    def test_packaging_cannot_claim_the_real_portable_profile_or_restart_marker(self):
        for name in ("iris-next-portable", "IRIS-NEXT-PORTABLE/profile.id", "iris-next/profile.lock",
                     "restart.fixture"):
            manifest = self.source()
            self.add(manifest, name, b"local data")
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "unsafe or private"):
                self.stage(manifest)
            self.assertFalse(self.out.exists())
            self.assertEqual((self.payload / name).read_bytes(), b"local data")
            (self.payload / name).unlink()

    def test_unpacked_input_keeps_its_original_modification_time(self):
        self.build.write_bytes(b"pinned")
        archived = 946684800123456700
        os.utime(self.build, ns=(archived, archived))
        before = self.build.lstat()
        self.assertEqual(install._small(self.build), b"pinned")
        self.assertEqual(self.build.lstat().st_mtime_ns, before.st_mtime_ns)

    def test_windows_path_and_handle_validate_their_own_change_times(self):
        # Python 3.12 on Windows can expose different ctimes for a single
        # extracted file. All other common fields must match before any read.
        self.build.write_bytes(b"pinned")
        attrs = dict(st_mode=stat.S_IFREG | 0o644, st_file_attributes=0, st_nlink=1,
                     st_dev=4, st_ino=2**70 + 3, st_size=6, st_mtime_ns=14, st_birthtime_ns=12)

        def snapshot(ctime, **changes):
            return SimpleNamespace(**(attrs | dict(st_ctime_ns=ctime) | changes))

        lstat = Path.lstat

        def read(*, path_changes=None, handle_changes=None, mismatch=None):
            paths = iter([snapshot(12), snapshot(12), snapshot(12, **(path_changes or {}))])
            handles = [snapshot(20, **(mismatch or {})), snapshot(20, **(handle_changes or {}))]
            with patch.object(Path, "lstat", lambda p: next(paths) if p == self.build else lstat(p)), \
                    patch.object(os, "fstat", side_effect=handles):
                return install._small(self.build)

        self.assertEqual(read(), b"pinned")
        for field in ("st_dev", "st_ino", "st_size", "st_mtime_ns", "st_birthtime_ns"):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "before read"):
                read(mismatch={field: attrs[field] + 1})
        for side in ("path_changes", "handle_changes"):
            with self.subTest(side=side), self.assertRaisesRegex(ValueError, "during read"):
                read(**{side: {"st_ctime_ns": 21}})
        for change in [dict(st_nlink=2), dict(st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT),
                       dict(st_reparse_tag=0xA0000003)]:  # IO_REPARSE_TAG_MOUNT_POINT
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "linked"):
                read(mismatch=change)
        with self.assertRaisesRegex(ValueError, "missing file identity"):
            read(mismatch={"st_ino": 0})

    def test_windows_streams_and_remote_paths_are_never_local_inputs(self):
        install._local(PureWindowsPath("C:/build/input.json"))
        for name in ["C:/build/input:alternate", "build:alternate", "C:/build:meta/file",
                     "//server/share/package", "//?/C:/stage", "C:/build/../stage"]:
            with self.subTest(name=name), self.assertRaises(ValueError):
                install._local(PureWindowsPath(name))

    def test_windows_limits_count_utf16_and_preserve_each_install_name(self):
        # Exclude the terminating NUL. A non-BMP character consumes two units.
        root = PureWindowsPath("C:/")
        install._windows_tree(root, ["x" * 254 + "\U0001f31f"], ["d" * 244])
        with self.assertRaisesRegex(ValueError, "Windows path too long"):
            install._windows_tree(root, ["x" * 255 + "\U0001f31f"])
        with self.assertRaisesRegex(ValueError, "Windows path too long"):
            install._windows_tree(root, ["d" * 245 + "/f"])
        with self.assertRaisesRegex(ValueError, "Windows path too long"):
            install._windows_tree(root, directories=["d" * 245])
        local = root / "Users" / ("a" * 32) / "AppData/Local"
        for channel, expected in (("stable", "Iris Next"), ("dev", "Iris Next Dev"),
                                  ("preview", "Iris Next Preview")):
            item = install.identity("windows-x86_64", "windows-setup", channel)
            self.assertEqual(item["install"], "LOCALAPPDATA/Programs/" + expected)
            install._windows_tree(local / "Programs" / expected, [item["executable"],
                                  "compliance/LICENSE", "compliance/next-install.json"])

    def test_path_too_long_never_means_missing_embedded_identity(self):
        manifest = self.source()
        raw = json.dumps(manifest).encode()
        self.build.write_bytes(raw)
        marker = self.payload / "compliance/next-install.json"
        lstat = Path.lstat

        def too_long(path):
            if path == marker:
                error = FileNotFoundError("private path omitted")
                error.winerror = 206
                raise error
            return lstat(path)

        stderr = io.StringIO()
        with patch.object(Path, "lstat", too_long), redirect_stderr(stderr), self.assertRaises(SystemExit):
            install.main(["stage", "--payload", str(self.payload), "--build-json", str(self.build),
                          "--sha256", sha256(raw).hexdigest(), "--output", str(self.out)])
        self.assertIn("Windows path too long", stderr.getvalue())
        self.assertNotIn(self.root.name, stderr.getvalue())
        self.assertFalse(self.out.exists())

    def test_input_replaced_between_inspection_and_open_is_rejected_before_read(self):
        self.build.write_bytes(b"pinned")
        other = self.root / "other"
        other.write_bytes(self.build.read_bytes())
        os.utime(other, ns=(self.build.stat().st_atime_ns, self.build.stat().st_mtime_ns))
        original_open = os.open

        def swap(path, flags):
            other.replace(path)
            return original_open(path, flags)

        with patch.object(os, "open", swap), self.assertRaisesRegex(ValueError, "before read"):
            with install._open(self.build, 6):
                self.fail("replacement was exposed")

    def test_hard_links_are_rejected_on_input_and_output(self):
        manifest = self.source()
        alias = self.root / "other"
        os.link(self.payload / "iris.exe", alias)
        with self.assertRaisesRegex(ValueError, "linked"):
            self.stage(manifest)
        self.assertFalse(self.out.exists())
        alias.unlink()
        _, pin = self.stage(manifest)
        os.link(self.out / "assembly.json", alias)
        with self.assertRaisesRegex(ValueError, "linked"):
            install.verify(self.out, pin)

    def test_channel_domains_and_non_replacing_handoff(self):
        for target, form in [
            ("windows-x86_64", "windows-setup"), ("windows-x86_64", "windows-zip"),
            ("macos-arm64", "macos-app"), ("macos-x86_64", "macos-app"),
            ("linux-x86_64", "linux-appimage"), ("linux-x86_64", "linux-extracted"),
        ]:
            rows = [install.identity(target, form, channel) for channel in ["stable", "preview", "dev"]]
            for field in ["app_id", "install", "profile", "portable_profile", "credential_prefix",
                          "instance_lock", "ipc", "plugin_activation", "registration", "update_namespace"]:
                self.assertEqual(len({r[field].casefold() for r in rows}), 3, field)
            for row in rows:
                self.assertFalse(any(row["system_integration"].values()))
                self.assertFalse(row["legacy_notice"])
                self.assertFalse(row["auto_update"])
                self.assertFalse(row["replace_legacy"])
                self.assertFalse(row["portable_default"])
                self.assertIsNone(row["manifest_url"])
                self.assertIsNone(row["signing_identity"])
                self.assertNotIn("latest", json.dumps(row).lower())
                self.assertNotIn("portable_data", row["portable_profile"].lower())

    def test_cli_binds_all_four_steps_without_disclosing_local_paths(self):
        def run(*argv):
            output = io.StringIO()
            with redirect_stdout(output):
                install.main([str(x) for x in argv])
            self.assertNotIn(self.root.name, output.getvalue())
            return json.loads(output.getvalue())

        manifest = self.source()
        self.assertEqual(run("identity", "--target", "windows-x86_64", "--install-type", "windows-setup",
                             "--channel", "dev"), manifest["identity"])
        raw = json.dumps(manifest).encode()
        self.build.write_bytes(raw)
        common = ["--output", self.out, "--sha256", sha256(raw).hexdigest()]
        stage = run("stage", "--payload", self.payload, "--build-json", self.build, *common)
        self.assertEqual(run("verify", *common), stage)
        self.assertEqual(stage["assembly_sha256"], sha256((self.out / "assembly.json").read_bytes()).hexdigest())
        scratch = self.root / "rehearsal"
        result = run("layout", "--scratch", scratch, "--portable", *common)
        self.assertEqual(result, json.loads((scratch / "layout.json").read_bytes()))
        self.assertEqual(result["program_tree_sha256"], stage["program_tree_sha256"])
        self.assertFalse(result["release_eligible"])

    def test_wrong_identity_promotion_old_pointer_or_untrusted_build_does_not_stage(self):
        for key, value in [("channel", "stable"), ("app_id", "io.github.alpenl.iris"),
                           ("profile", "APPDATA/Iris"), ("legacy_notice", True),
                           ("auto_update", 0), ("signing_identity", "borrowed"),
                           ("manifest_url", "https://api.github.com/repos/Alpenl/iris/releases/latest")]:
            with self.subTest(field=key), self.assertRaises(ValueError):
                manifest = self.source()
                manifest["identity"][key] = value
                self.stage(manifest)
            self.assertFalse(self.out.exists())
        self.build.write_bytes(b"{}")
        with self.assertRaisesRegex(ValueError, "digest"):
            install.stage(self.payload, self.build, "0" * 64, self.out)
        self.assertFalse(self.out.exists())

    def test_windows_source_is_current_user_and_never_takes_over_legacy(self):
        manifest = self.source()
        self.assertFalse(self.out.exists())
        result, _ = self.stage(manifest)
        setup = (self.out / "windows.iss").read_text(encoding="utf-8-sig")
        self.assertIn("AppId=io.github.alpenl.iris-next.dev\n", setup)
        self.assertIn("PrivilegesRequired=lowest\n", setup)
        self.assertIn("DefaultDirName={localappdata}\\Programs\\Iris Next Dev\n", setup)
        self.assertIn('Source: "payload\\Iris Next Dev\\iris.exe"', setup)
        self.assertIn('Source: "payload\\Iris Next Dev\\libmpv-2.dll"; DestDir: "{app}"', setup)
        self.assertIn("DirExists(Destination)", setup)
        self.assertIn("FileExists(ExpandConstant('{group}\\Iris Next Dev.lnk'))", setup)
        self.assertIn("function InitializeUninstall(): Boolean;", setup)
        self.assertIn("GetSHA256OfFile", setup)
        for forbidden in ["[Registry]", "[Run]", "[InstallDelete]", "[UninstallDelete]",
                          "D8B2D853", "Iris.Media", "iris-updater", "\\*"]:
            self.assertNotIn(forbidden, setup)
        self.assertFalse(result["release_eligible"])
        self.assertEqual((self.out / "payload/Iris Next Dev/iris.exe").read_bytes(), header("windows-x86_64"))
        self.assertEqual((self.payload / "iris.exe").read_bytes(), header("windows-x86_64"))

    def test_explicit_open_with_is_pinned_and_never_enables_other_options(self):
        output = io.StringIO()
        with redirect_stdout(output):
            install.main(["identity", "--target", "windows-x86_64", "--install-type", "windows-setup",
                          "--channel", "preview", "--open-with", "png", "--open-with", "mp4"])
        item = json.loads(output.getvalue())
        self.assertEqual(item["open_with"], ["mp4", "png"])
        self.assertFalse(any(item["system_integration"].values()))
        for bad in (["mp4", "mp4"], ["*"], ["pdf"], ["irisplugin"], ["mp4\n[Run]"], [True], "mp4"):
            manifest = self.source()
            manifest["identity"]["open_with"] = bad
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.stage(manifest)
            self.assertFalse(self.out.exists())
        with self.assertRaises(ValueError):
            install.identity("windows-x86_64", "windows-zip", "dev", open_with=["mp4"])

    def test_windows_open_with_tasks_are_optional_and_only_remove_owned_values(self):
        manifest = self.source(channel="preview", open_with=("png", "mp4"))
        _, pin = self.stage(manifest)
        path = self.out / "windows.iss"
        setup = path.read_text(encoding="utf-8-sig")
        self.assertIn("UsePreviousTasks=no", setup)
        self.assertEqual(setup.count("Flags: unchecked"), 2)
        self.assertEqual(setup.count("if not InstalledFileMatches("), 6)
        for row in manifest["files"].values():
            self.assertIn(row["sha256"], setup)
        self.assertIn('"""{app}\\iris.exe"" -- ""%1"""', setup)
        for extension in ("mp4", "png"):
            self.assertIn(f"Software\\Classes\\.{extension}\\OpenWithProgids", setup)
            self.assertIn(f"Tasks: openwith{extension}", setup)
        for entry in ("Iris.Next.preview.Media", "RegValueExists", "RegQueryStringValue", "RegDeleteValue",
                      "RegDeleteKeyIfEmpty", pin):
            self.assertIn(entry, setup)
        for forbidden in ("HKLM", "UserChoice", "Iris.Media", "Iris.Next.stable", "uninsdelete",
                          "RegDeleteKeyIncludingSubkeys", "Classes\\.mp3", "[Run]"):
            self.assertNotIn(forbidden, setup)
        path.write_bytes(path.read_bytes().replace(b" -- ", b"    "))
        with self.assertRaises(ValueError):
            install.verify(self.out, pin)

    def test_inno_selection_routes_one_literal_path_and_protects_other_owners(self):
        self.stage(self.source(channel="preview", open_with=("mp4", "png")))
        setup = (self.out / "windows.iss").read_text(encoding="utf-8-sig")
        rows = [line.split("; Tasks: ") for line in setup.splitlines() if line.startswith("Root: ")]
        for task, extension in [(None, None), ("openwithpng", ".png"), ("openwithmp4", ".mp4")]:
            chosen = [row for row, tasks in rows if task in tasks.split(" or ")]
            if not task:
                self.assertFalse(chosen)
                continue
            offers = [row for row in chosen if "OpenWithProgids" in row]
            self.assertEqual(len(offers), 1)
            self.assertIn(f'Classes\\{extension}\\OpenWithProgids"', offers[0])
            command, = [row for row in chosen if r"\shell\open\command" in row]
            raw = command.split('ValueData: "', 1)[1].split('"; Flags:', 1)[0].replace('""', '"')
            root = r"C:\Users\猫 # 3\Programs\Iris Next Preview"
            media = r"D:\作品 #1\“A & B” 100%" + extension
            line = raw.replace("{app}", root).replace("%1", media)
            self.assertEqual(line, f'"{root}\\iris.exe" -- "{media}"')
            if os.name == "nt":
                # Pure Windows argv conversion. No shell, application or registry.
                import ctypes
                parse = ctypes.windll.shell32.CommandLineToArgvW
                parse.argtypes = [ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_int)]
                parse.restype = ctypes.POINTER(ctypes.c_wchar_p)
                argc = ctypes.c_int()
                argv = parse(line, ctypes.byref(argc))
                self.assertTrue(argv)
                try:
                    self.assertEqual(argv[:argc.value], [root + r"\iris.exe", "--", media])
                finally:
                    ctypes.windll.kernel32.LocalFree(ctypes.cast(argv, ctypes.c_void_p))
        # One live ProgID serves all offered extensions. A stale unchecked
        # reference must not be reactivated by installing a different one.
        self.assertIn("OfferConflict('jpg')", setup)
        self.assertIn("Matches(MediaKey, '', 'Iris Next Preview media')", setup.split("RemoveOffer('.mp4')")[0])

    def test_finder_offers_only_requested_types_as_alternate_viewer(self):
        result, pin = self.stage(self.source("macos-arm64", "macos-app", open_with=["mp4", "mp3", "png"]))
        plist = self.out / "payload" / result["identity"]["root"] / "Contents/Info.plist"
        info = plistlib.loads(plist.read_bytes())
        self.assertEqual(info["CFBundleDocumentTypes"], [{
            "CFBundleTypeName": "Iris Next Dev media", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate",
            "LSItemContentTypes": ["public.mp3", "public.mpeg-4", "public.png"],
        }])
        self.assertNotIn("CFBundleURLTypes", info)
        info["CFBundleDocumentTypes"][0]["LSHandlerRank"] = "Owner"
        plist.write_bytes(plistlib.dumps(info))
        with self.assertRaises(ValueError):
            install.verify(self.out, pin)

    def test_existing_preview_bundle_cannot_be_relabelled_as_stable(self):
        preview, _ = self.stage(self.source(channel="preview"))
        bundled = self.out / "payload" / preview["identity"]["root"]
        stable = self.source(channel="stable")
        self.payload = bundled
        self.out = self.root / "renamed"
        with self.assertRaisesRegex(ValueError, "already assembled"):
            self.stage(stable)
        self.assertFalse(self.out.exists())

    def test_fresh_reproducible_windows_zip_and_no_unlisted_input(self):
        self.payload.joinpath("credential_index.json").write_text("not part of the inventory")
        build = self.source(form="windows-zip", channel="preview")
        first, digest = self.stage(build)
        archive = next(self.out.glob("*.zip"))
        original = archive.read_bytes()
        with zipfile.ZipFile(io.BytesIO(original)) as entries:
            self.assertIsNone(entries.testzip())
            self.assertEqual(sorted(entries.namelist()), [
                "Iris Next Preview/compliance/LICENSE",
                "Iris Next Preview/compliance/next-install.json",
                "Iris Next Preview/iris-pdf-worker.exe",
                "Iris Next Preview/iris-pdf-worker.sha256",
                "Iris Next Preview/iris.exe",
                "Iris Next Preview/libmpv-2.dll",
            ])
        self.assertFalse((self.out / "windows.iss").exists())
        self.out = self.root / "again"
        second, other = self.stage(build)
        self.assertEqual(other, digest)
        self.assertEqual(first, second)
        self.assertEqual(next(self.out.glob("*.zip")).read_bytes(), original)

    def test_each_mac_architecture_gets_one_unsigned_app_without_system_registration(self):
        for target in ["macos-arm64", "macos-x86_64"]:
            self.out = self.root / target
            result, _ = self.stage(self.source(target, "macos-app", "stable"))
            app = self.out / "payload/Iris Next.app/Contents"
            self.assertEqual((app / "MacOS/iris").read_bytes(), header(target))
            info = plistlib.loads((app / "Info.plist").read_bytes())
            self.assertEqual(info["CFBundleIdentifier"], "io.github.alpenl.iris-next.stable")
            self.assertEqual(info["CFBundleVersion"], "7")
            self.assertEqual(info["CFBundleShortVersionString"], "0.0.68")
            self.assertNotIn("CFBundleDocumentTypes", info)
            self.assertNotIn("CFBundleURLTypes", info)
            self.assertTrue((app / "Resources/AppIcon.icns").is_file())
            binding = json.loads((app / "Resources/compliance/next-install.json").read_bytes())
            self.assertEqual(binding["identity"], result["identity"])
            self.assertEqual(binding["stage"], "offline-unsigned")
            self.assertFalse((app / "_CodeSignature").exists())
            self.assertFalse(any(self.out.glob("*.dmg")))
            archive = self.out / f"Iris-Next-stable-0.0.68-b7-{target}.zip"
            with zipfile.ZipFile(archive) as zipped:
                self.assertIsNone(zipped.testzip())
                for member in zipped.infolist():
                    real = self.out / "payload" / member.filename
                    self.assertEqual(zipped.read(member), real.read_bytes())
                    expected = 0o755 if "Contents/MacOS/" in member.filename else 0o644
                    self.assertEqual(stat.S_IMODE(member.external_attr >> 16), expected)
                self.assertEqual(set(zipped.namelist()), {
                    f"Iris Next.app/Contents/{name}" for name in (
                        "MacOS/iris", "MacOS/iris-pdf-worker", "Resources/iris-pdf-worker.sha256",
                        "Resources/AppIcon.icns", "Resources/compliance/LICENSE",
                        "Resources/compliance/next-install.json", "Info.plist")
                })

    def test_linux_appdir_and_extracted_run_use_only_the_colocated_entry(self):
        for form in ["linux-appimage", "linux-extracted"]:
            self.out = self.root / form
            result, _ = self.stage(self.source("linux-x86_64", form))
            root = self.out / "payload/Iris Next Dev.AppDir"
            entry = root / "AppRun"
            self.assertIn('exec "$root/usr/bin/iris" "$@"', entry.read_text())
            if os.name != "nt":
                self.assertTrue(entry.stat().st_mode & 0o111)
            self.assertTrue((root / "usr/bin/iris").is_file())
            self.assertTrue((root / "usr/share/iris/compliance/next-install.json").is_file())
            archives = list(self.out.glob("*.AppDir.tar.gz"))
            self.assertEqual(bool(archives), form == "linux-extracted")
            if archives:
                with tarfile.open(archives[0], "r:gz") as tar:
                    self.assertEqual(set(tar.getnames()), {
                        p.relative_to(root.parent).as_posix() for p in root.rglob("*") if p.is_file()
                    })
                    for member in tar:
                        self.assertTrue(member.isfile())
                        self.assertEqual(tar.extractfile(member).read(), (root.parent / member.name).read_bytes())
                        self.assertEqual(member.mode, 0o755 if member.name.endswith(("/iris", "/iris-pdf-worker", "/AppRun")) else 0o644)
            app_id = result["identity"]["app_id"]
            self.assertTrue((root / (app_id + ".svg")).is_file())
            desktop = (root / (app_id + ".desktop")).read_text()
            self.assertIn("Exec=AppRun -- %F\n", desktop)
            self.assertNotIn("MimeType=", desktop)
            self.assertEqual((root / ".DirIcon").read_bytes(), (root / (app_id + ".svg")).read_bytes())
            self.assertEqual(result["identity"]["update_owner"], "manual" if form.endswith("extracted") else "unbound")
            self.assertFalse(result["identity"]["auto_update"])

    def test_linux_open_with_keeps_cli_and_desktop_arguments_distinct(self):
        manifest = self.source("linux-x86_64", "linux-extracted", open_with=["mp4", "png", "mp3", "jpg", "jpeg"])
        result, _ = self.stage(manifest)
        item = result["identity"]
        appdir = self.out / "payload" / item["root"]
        desktop = (appdir / item["registration"]).read_text()
        self.assertIn("Exec=AppRun -- %F\n", desktop)
        self.assertIn("MimeType=audio/mpeg;image/jpeg;image/png;video/mp4;\n", desktop)
        self.assertNotIn("x-scheme-handler", desktop)
        rendered = install.desktop_entry(item, install._small, PurePosixPath('/opt/100% "alpha" $dev')).decode()
        self.assertIn(r'Exec="/opt/100%% \\"alpha\\" \\$dev/AppRun" -- %F', rendered)
        for path in ["relative", "/tmp/evil\nExec=other"]:
            with self.assertRaises(ValueError):
                install.desktop_entry(item, install._small, PurePosixPath(path))
        with self.assertRaisesRegex(ValueError, "template changed"):
            install.desktop_entry(item, lambda _: b"Exec=other", PurePosixPath("/app"),
                                  expected=install.record(desktop.encode()))
        if os.name != "nt":
            # Exercise only the reviewed shell template with a local argv
            # recorder. Never execute a payload binary from an assembly.
            root = self.root / 'space # 猫 100% and "quotes"'
            recorder = root / "usr/bin/iris"
            recorder.parent.mkdir(parents=True)
            recorder.write_bytes(b'#!/bin/sh\nprintf "%s\\000" "$@"\n')
            recorder.chmod(0o700)
            entry = root / "AppRun"
            entry.write_bytes((appdir / "AppRun").read_bytes())
            # Decode this generated Exec line's string escapes and quoting
            # before substituting %F as separate arguments, never shell text.
            actual = install.desktop_entry(item, install._small, root).decode()
            command, = [line[5:] for line in actual.splitlines() if line.startswith("Exec=")]
            argv = shlex.split(command.replace("\\\\", "\\").replace("%%", "%"))
            self.assertEqual(argv, [str(entry), "--", "%F"])
            media = ['影片 "A" #1.mp4', "--profile-dir", "a & b.png"]
            run = subprocess.run(["/bin/sh", *argv[:-1], *media], check=True, capture_output=True, env={"PATH": ""})
            self.assertEqual(run.stdout.split(b"\0"), [b"--", *map(os.fsencode, media), b""])
            for args in [["--", "--portable", "--safe-mode", "猫 # %.mp4", "$(echo no)", "a\nb", ""],
                         ["--check-startup", "--", "clip.mp4"]]:
                run = subprocess.run(["/bin/sh", str(entry), *args], check=True, capture_output=True, env={"PATH": ""})
                self.assertEqual(run.stdout, b"".join(os.fsencode(arg) + b"\0" for arg in args))
            moved = self.root / "other"
            recorder.rename(moved)
            recorder.symlink_to(moved)
            run = subprocess.run(["/bin/sh", str(entry), "--", "file"], capture_output=True, env={"PATH": ""})
            self.assertNotEqual(run.returncode, 0)
            self.assertEqual(run.stdout, b"")

    def test_bad_revision_duplicate_keys_numbers_and_unknown_signing_fields_fail_closed(self):
        legacy = "a0453e7320117f7a67bff1612b89a83cf6a1cd97"
        for patch in [dict(schema=True), dict(build=True), dict(build=-1), dict(version="1.0.0"),
                      dict(version="0.0.001"), dict(commit=legacy), dict(commit="main"), dict(sign=True)]:
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                self.stage(self.source() | patch)
            self.assertFalse(self.out.exists())
        for raw in [b'{"schema": 1, "schema": 2}', b'{"schema": NaN}']:
            self.build.write_bytes(raw)
            with self.assertRaises(ValueError):
                install.stage(self.payload, self.build, sha256(raw).hexdigest(), self.out)
        for args in [("linux-arm64", "linux-appimage", "dev"),
                     ("windows-x86_64", "macos-app", "stable"),
                     ("linux-x86_64", "linux-appimage", "latest")]:
            with self.assertRaises(ValueError):
                install.identity(*args)

    def test_private_reserved_untrusted_paths_and_generated_file_collisions_abort(self):
        for name in ["../escape", "/absolute", r"folder\out", "C:/out", "com¹.txt", "Aux.mp4",
                     "ending. ", "quoted\"cmd", "{app}/nested", "x:y", "credential_index.json",
                     "unins001.exe", "unins002.dat", "recent.sqlite3-wal", "app.sqlite-shm",
                     "PORTABLE_DATA/settings.conf", "latest.json.sig", "key.pfx", "bad\u202ecmd",
                     "IRIS.EXE", "iris.exe/child", "COMPLIANCE/a", "compliance/next-install.json"]:
            manifest = self.source()
            manifest["files"][name] = dict(size=1, sha256="0" * 64, executable=False)
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.stage(manifest)
            self.assertFalse(self.out.exists())
        self.assertFalse((self.root / "escape").exists())

    def test_rejects_wrong_native_cpu_and_mismatched_or_missing_files(self):
        for target, form, other in [("windows-x86_64", "windows-zip", "linux-x86_64"),
                                    ("macos-arm64", "macos-app", "macos-x86_64"),
                                    ("linux-x86_64", "linux-appimage", "macos-arm64")]:
            manifest = self.source(target, form)
            exe = manifest["identity"]["executable"]
            data = header(other)
            (self.payload / exe).write_bytes(data)
            manifest["files"][exe]["sha256"] = sha256(data).hexdigest()
            with self.assertRaises(ValueError):
                self.stage(manifest)
            self.assertFalse(self.out.exists())
        manifest = self.source()
        (self.payload / "iris.exe").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "digest"):
            self.stage(manifest)
        self.assertFalse(self.out.exists())
        (self.payload / "iris.exe").unlink()
        with self.assertRaises(OSError):
            self.stage(manifest)
        self.assertFalse(self.out.exists())

    def test_primary_output_cannot_be_reused_or_placed_inside_input(self):
        manifest = self.source()
        self.stage(manifest)
        sentinel = self.out / "works"
        sentinel.write_bytes(b"keep")
        with self.assertRaises(ValueError):
            self.stage(manifest)
        self.assertEqual(sentinel.read_bytes(), b"keep")
        self.out = self.payload / "another"
        with self.assertRaises(ValueError):
            self.stage(manifest)
        self.assertFalse(self.out.exists())

    def test_late_arriving_file_is_not_replaced_during_stage_handoff(self):
        original = self.source()
        claimed = self.out / "next-build.json"
        mkdir = Path.mkdir

        def claim(path, *args, **kwargs):
            mkdir(path, *args, **kwargs)
            if path == self.out:
                claimed.write_bytes(b"another owner's file")

        with patch.object(Path, "mkdir", claim), self.assertRaises(FileExistsError):
            self.stage(original)
        self.assertEqual(claimed.read_bytes(), b"another owner's file")
        self.assertFalse((self.out / "assembly.json").exists())

    def test_late_empty_directory_is_not_replaced_by_the_preview_handoff(self):
        claimed = self.out / "artifacts"
        owner = []
        exists = os.path.lexists

        def claim(path):
            result = exists(path)
            if path == claimed and not result:
                claimed.mkdir()
                owner.append(install._directory_id(claimed))
            return result

        with patch.object(os.path, "lexists", claim), self.assertRaises(FileExistsError):
            with install._prepare(self.out, "dev-build.json") as work:
                (work / "artifacts").mkdir()
                (work / "artifacts/program.zip").write_bytes(b"test package")
                (work / "dev-build.json").write_bytes(b"build complete")
        self.assertEqual(owner, [install._directory_id(claimed)])
        self.assertEqual(list(claimed.iterdir()), [])
        self.assertFalse((self.out / "dev-build.json").exists())

    def test_fresh_install_on_a_volume_without_hard_links(self):
        manifest = self.source(form="windows-zip")
        unsupported = errno.EPERM if os.name == "nt" else errno.ENOTSUP
        with patch.object(os, "link", side_effect=OSError(unsupported, "no hard links")):
            _, digest = self.stage(manifest)
            report = install.rehearse([(self.out, digest)], self.root / "z")
        self.assertEqual(report["removed_files"], 6)
        install.verify(self.out, digest)

    @unittest.skipIf(os.name == "nt", "ordinary Windows accounts may lack symlink privilege")
    def test_input_and_output_links_cannot_escape(self):
        manifest = self.source()
        leaf = self.payload / "iris.exe"
        other = self.root / "unselected"
        leaf.rename(other)
        leaf.symlink_to(other)
        with self.assertRaises(ValueError):
            self.stage(manifest)
        leaf.unlink()
        other.rename(leaf)
        destination = self.root / "existing"
        destination.mkdir()
        alias = self.root / "alias"
        alias.symlink_to(destination, target_is_directory=True)
        self.out = alias / "out"
        with self.assertRaises(ValueError):
            self.stage(manifest)
        self.assertFalse(list(destination.iterdir()))
        self.out = self.root / "real"
        _, digest = self.stage(manifest)
        (self.out / "extra").symlink_to(other)
        with self.assertRaises(ValueError):
            install.verify(self.out, digest)

    def test_exact_tree_verification_refuses_missing_extra_altered_or_rebound_outputs(self):
        _, digest = self.stage(self.source(form="windows-zip"))
        for path in [self.out / "payload/Iris Next Dev/iris.exe", self.out / "assembly.json",
                     self.out / "payload/Iris Next Dev/compliance/next-install.json",
                     next(self.out.glob("*.zip")), self.out / "next-build.json"]:
            data = path.read_bytes()
            path.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
            with self.subTest(path=path.name), self.assertRaises(ValueError):
                install.verify(self.out, digest)
            path.write_bytes(data)
        extra = self.out / "payload/Iris Next Dev/config"
        extra.mkdir()
        with self.assertRaises(ValueError):
            install.verify(self.out, digest)
        extra.rmdir()
        (self.out / "assembly.json").unlink()
        with self.assertRaises(ValueError):
            install.verify(self.out, digest)

    def test_standalone_layout_has_no_selector_legacy_state_or_shared_data(self):
        index, digest = self.stage(self.source())
        legacy = self.root / "Iris"
        legacy.mkdir()
        work = legacy / "work"
        work.write_bytes(b"old profile and user files")
        for portable in (True, False):
            scratch = self.root / ("portable" if portable else "normal")
            report = install.layout(self.out, digest, scratch, portable=portable)
            self.assertEqual(json.loads((scratch / "layout.json").read_bytes()), report)
            self.assertEqual(report["program_tree_sha256"], index["program_tree_sha256"])
            roots = report["paths"]
            self.assertEqual(roots.keys(), {"control", "programs", "staging", "profiles",
                                            "revocations", "activations"})
            self.assertEqual(len(set(roots.values())), len(roots))
            for path in roots.values():
                self.assertTrue(path.startswith("BESIDE/" if portable else "APPDATA/"))
                self.assertFalse(list((scratch / path).iterdir()))
            with self.assertRaises(ValueError):
                install.layout(self.out, digest, scratch, portable=portable)
            self.assertEqual(work.read_bytes(), b"old profile and user files")
        with self.assertRaises(ValueError):
            install.layout(self.out, digest, self.out / "new")

    def test_unwritable_portable_data_never_falls_back_and_can_retry(self):
        _, digest = self.stage(self.source())
        scratch = self.root / "scratch"
        mkdir = Path.mkdir

        def refuse_portable(path, *args, **kwargs):
            if "BESIDE" in path.parts:
                raise PermissionError("read only")
            return mkdir(path, *args, **kwargs)

        with patch.object(Path, "mkdir", refuse_portable), self.assertRaises(PermissionError):
            install.layout(self.out, digest, scratch, portable=True)
        self.assertFalse(scratch.exists())
        self.assertFalse((self.root / "APPDATA").exists())
        self.assertTrue(install.layout(self.out, digest, scratch, portable=True)["portable"])

    def test_program_tree_uses_the_updater_rows_and_separate_executable_check(self):
        result, digest = self.stage(self.source("linux-x86_64", "linux-extracted"))
        base = self.out / "payload" / result["identity"]["root"]
        rows = []
        for path in base.rglob("*"):
            if path.is_file():
                data = path.read_bytes()
                name = path.relative_to(base).as_posix()
                rows.append(f"F\t{name}\t{len(data)}\t{sha256(data).hexdigest()}\n")
        self.assertEqual(result["program_tree_sha256"], sha256("".join(sorted(rows)).encode()).hexdigest())
        if os.name != "nt":
            (base / "AppRun").chmod(0o644)
            with self.assertRaisesRegex(ValueError, "executable"):
                install.verify(self.out, digest)


class DevPackageTests(_Fixture):
    """Exercise the real assembly/export paths, substituting only platform tools and Cargo."""

    launches = ["--check-startup", "--update-status", "--portable --verify-profile", "--portable --init-profile",
                "--portable --init-profile", "--portable --verify-profile", "--check-startup"]

    def setUp(self):
        super().setUp()
        self.commit = "be" * 20
        self.version = tomllib.loads((package.ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
        self.toolchain = tomllib.loads((package.ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
        self.target = "linux-x86_64"
        self.commands = []
        self.startup = []
        self.artifacts = self.out / "artifacts"
        self.cargo = self.root / "build-cache"
        env = {"CARGO_TARGET_DIR": str(self.cargo), "SYSTEMROOT": str(self.root / "Windows"),
               "DYLD_LIBRARY_PATH": "unrelated", "IRIS_SETTINGS": "never use"}
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.revision = self.enterContext(patch.object(package, "source_state", return_value=(self.commit, False)))
        self.enterContext(patch.object(package, "_next_sources", return_value="c" * 64))
        self.enterContext(patch.object(package, "run", side_effect=self.tool))
        self.enterContext(patch.object(package.subprocess, "run", side_effect=self.check_launch))
        self.missing_policy_code = 1
        self.host = None

    def invoke(self, *extra):
        argv = ["package.py", "--next-dev", "--version", self.version, "--commit", self.commit,
                "--build", "7", "--target", self.target, "--output", str(self.out), *map(str, extra)]
        platform = {"windows": "win32", "macos": "darwin", "linux": "linux"}[self.target.split("-")[0]]
        with (patch.object(sys, "argv", argv), patch.object(package, "sys", SimpleNamespace(platform=platform)),
              redirect_stdout(io.StringIO()) as stdout):
            package.main()
        receipt = json.loads(stdout.getvalue())
        self.assertNotIn(self.root.name, stdout.getvalue())
        self.assertEqual(receipt, json.loads((self.out / "dev-build.json").read_bytes()))
        self.assertEqual(receipt["stage"], "offline-unsigned")
        self.assertFalse(receipt["release_eligible"])
        self.assertEqual(receipt["channel"], "dev")
        self.assertEqual(receipt["commit"], self.commit)
        self.assertEqual(receipt["target"], self.target)
        self.assertEqual(receipt["source_tree_sha256"], "c" * 64)
        self.assertEqual(receipt["rust_host"], package.RUST_TARGETS[self.host or self.target])
        self.assertEqual(set(receipt["artifacts"]), {file.name for file in self.artifacts.iterdir()})
        for name, row in receipt["artifacts"].items():
            self.assertEqual(row, install.record((self.artifacts / name).read_bytes(), name.endswith(".AppImage")))
        for form, row in receipt["assemblies"].items():
            assembly = install.verify(self.out / form, row["build_sha256"])
            self.assertEqual(assembly["program_tree_sha256"], row["program_tree_sha256"])
            self.assertEqual(row["startup_checked"], self.host in (None, self.target))
            self.assertFalse(any("unrelated.dll" in name for name in assembly["files"]))
        return receipt

    def check_launch(self, command, *, cwd, env, **kwargs):
        if command[:2] == ["cargo", "metadata"]:
            self.assertIs(kwargs["stdout"], subprocess.PIPE)
            self.assertNotEqual(kwargs.get("stderr"), subprocess.STDOUT)
            self.assertIn("--offline", command)
            self.assertIn("--locked", command)
            self.assertEqual(command[command.index("--filter-platform") + 1], package.RUST_TARGETS[self.target])
            manifest = self.root / "cache with spaces/gpui/Cargo.toml"
            graph = dict(packages=[dict(name="gpui", version="0.3.0", source="registry+fixture",
                                        manifest_path=str(manifest))])
            return subprocess.CompletedProcess(command, 0, stdout=json.dumps(graph).encode(),
                                               stderr=b"Blocking waiting for file lock on package cache")
        executable, option, *arguments = command
        self.assertTrue(executable.is_file())
        self.assertEqual(env["HOME"], str(cwd))
        self.assertNotIn("DYLD_LIBRARY_PATH", env)
        self.assertNotIn("IRIS_SETTINGS", env)
        self.assertNotIn("IRIS_NEXT_DEV_PACKAGE", env)
        self.assertNotIn("build-cache", str(executable))
        self.assertTrue(cwd.is_relative_to(self.root))
        self.startup.append(" ".join(command[1:]))
        if not (bindings := list(cwd.parent.rglob("next-install.json"))):
            self.assertEqual(option, "--check-startup")
            return subprocess.CompletedProcess(command, self.missing_policy_code, stdout="")
        self.assertEqual(len(bindings), 1)
        item = json.loads(bindings[0].read_bytes())["identity"]
        self.assertEqual(item["channel"], "dev")
        self.assertFalse(item["auto_update"])
        self.assertFalse(item["legacy_notice"])
        form = item["install_type"]
        if form.startswith("linux-"):
            self.assertEqual(executable.name, "AppRun")
            form = "linux-extracted"
        if option == "--portable":
            base = bindings[0].parents[len(Path(item["compliance"]).parts) + 1]
            if form == "windows-setup":
                self.assertEqual(base, Path(env["LOCALAPPDATA"]) / "Programs")
            else:
                self.assertEqual(base, cwd.parent)
            data = base / "iris-next-dev-data"
            profile = data / "iris-next-portable"
            if arguments == ["--verify-profile"]:
                success = profile.is_dir()
                text = "iris-next: profile verified"
            else:
                self.assertEqual(arguments, ["--init-profile"])
                success = not data.exists()
                if success:
                    profile.mkdir(parents=True)
                    (profile / "profile.id").write_bytes(b"iris-next-v1\n78\n")
                    (profile / "library.sqlite3").write_bytes(b"fixture library")
                text = "iris-next: profile initialized"
            return subprocess.CompletedProcess(command, 0 if success else 1, stdout=text if success else "")
        text = {"--check-startup": "iris-next-dev: startup ok, idle, closed\n",
                "--update-status": f"scope=local-policy-only channel=dev install-type={form} version={self.version} "
                                   "build=7 package-policy=disabled signature=unsigned install=blocked\n"}[option]
        return subprocess.CompletedProcess(command, 0, stdout=text)

    def tool(self, command, cwd=None, env=None):
        self.commands.append([str(arg) for arg in command])
        if command == ["rustc", "-vV"]:
            return f"host: {package.RUST_TARGETS[self.host or self.target]}\nrelease: {self.toolchain}\n"
        if command == ["cargo", "--version"]:
            return f"cargo {self.toolchain} (fixture)"
        if command[:2] == ["cargo", "build"]:
            flags = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
            self.assertNotIn("RUSTFLAGS", env)
            vendor = self.root / "cache with spaces"
            for directory, stable in ((self.cargo, "/iris/target"), (vendor, "/cargo/deps"),
                                      (vendor / "gpui", "/cargo/deps/gpui-0.3.0")):
                self.assertIn(f"--remap-path-prefix={directory}={stable}", flags)
            if self.target.startswith("macos-"):
                self.assertIn("link-arg=-Wl,-headerpad_max_install_names", flags)
                self.assertIn("link-arg=-Wl,-S", flags)
            else:
                self.assertNotIn("link-arg=-Wl,-S", flags)
            if self.target.startswith("windows-"):
                self.assertIn("target-feature=+crt-static", flags)
                self.assertIn("link-arg=/PDBALTPATH:%_PDB%", flags)
            self.assertEqual(env["IRIS_NEXT_DEV_PACKAGE"], f"7:{self.commit}")
            self.assertEqual(env["CARGO_PROFILE_RELEASE_LTO"], "off")
            self.assertEqual(env["CARGO_PROFILE_RELEASE_DEBUG"], "0")
            self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
            self.assertIn("--locked", command)
            self.assertIn("--offline", command)
            self.assertIn("--release", command)
            cross = self.host is not None and self.host != self.target
            self.assertEqual("--target" in command, cross)
            self.assertNotIn("--features", command)
            self.assertNotIn("iris-updater", command)
            self.assertIn("iris-pdf-worker", command)
            self.assertIn("iris", command)
            folder = (self.cargo / package.RUST_TARGETS[self.target] if cross else self.cargo) / "release"
            folder.mkdir(parents=True, exist_ok=True)
            suffix = ".exe" if self.target.startswith("windows-") else ""
            (folder / ("iris" + suffix)).write_bytes(header(self.target))
            worker = windows_image("USER32.dll") if suffix else header(self.target) + b" worker"
            (folder / ("iris-pdf-worker" + suffix)).write_bytes(worker)
            (folder / "unrelated.dll").write_bytes(b"debug input")
            return ""
        if command[0] == "mksquashfs":
            self.appdir = command[1]
            command[2].write_bytes(b"hsqs" + bytes(256))
            return ""
        if command[0] == "unsquashfs":
            offset = int(command[command.index("-offset") + 1])
            self.assertEqual(command[-1].read_bytes()[offset:offset + 4], b"hsqs")
            shutil.copytree(self.appdir, command[command.index("-d") + 1])
            return ""
        if command[0] == "ISCC":
            self.assertEqual(command[2].name, "windows.iss")
            script = command[2].read_text(encoding="utf-8-sig")
            filename, = [line.partition("=")[2] for line in script.splitlines() if line.startswith("OutputBaseFilename=")]
            (Path(command[1][2:]) / (filename + ".exe")).write_bytes(windows_image())
            return ""
        if command[0] == "/usr/bin/codesign":
            if command[1] == "--force":
                self.assertEqual(command[2:5], ["--sign", "-", "--timestamp=none"])
                with command[-1].open("ab") as binary:
                    binary.write(b"local directory")
            else:
                self.assertEqual(command[1:3], ["--verify", "--strict"])
            return ""
        if command[0] == "/usr/bin/hdiutil":
            if command[1] == "create":
                root = command[command.index("-srcfolder") + 1]
                self.assertEqual([p.name for p in root.iterdir()], ["Iris Next Dev.app"])
                command[-1].write_bytes(b"fixture image")
            else:
                self.assertEqual(command[1], "verify")
                self.assertEqual(command[-1].read_bytes(), b"fixture image")
            return ""
        raise AssertionError(command)

    def sdk_args(self):
        sdk = self.root / "sdk"
        for name in ("NOTICES.txt", "sources.lock.json", "licenses/mpv/LICENSE", "corresponding-source.tar.gz"):
            path = sdk / "compliance" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"fixture notice")
        dll = sdk / "prefix/bin/libmpv-2.dll"
        dll.parent.mkdir(parents=True)
        dll.write_bytes(windows_image("USER32.dll", dll=True))
        manifest = dict(sources={"mpv": {}}, files={"bin/libmpv-2.dll": package.sha(dll)})
        self.enterContext(patch.object(package, "checked_sdk", return_value=manifest))
        return ["--sdk", sdk, "--sdk-manifest-sha256", "a" * 64]

    def test_dev_checkout_and_signing_boundaries_precede_all_tools(self):
        for dirty in (("ab" * 20, False), (self.commit, True), (None, None)):
            self.revision.return_value = dirty
            with self.subTest(dirty=dirty), self.assertRaisesRegex(RuntimeError, "clean"):
                self.invoke()
            self.assertFalse(self.out.exists())
        self.revision.return_value = (self.commit, False)
        with patch.dict(os.environ, {"IRIS_WINDOWS_PFX": "fixture"}), self.assertRaisesRegex(RuntimeError, "signing"):
            self.invoke()
        self.assertFalse(self.commands)
        self.assertFalse(self.out.exists())

    def test_build_outputs_cannot_overlap_the_checkout_or_sdk(self):
        self.target = "windows-x86_64"
        options = self.sdk_args()
        checkout = self.root / "source"
        checkout.mkdir()
        shutil.copyfile(package.ROOT / "Cargo.toml", checkout / "Cargo.toml")
        for parent in (checkout, self.root / "sdk"):
            self.out = parent / "new-package"
            with patch.object(package, "ROOT", checkout), self.assertRaisesRegex(ValueError, "fresh output"):
                self.invoke(*options)
            self.assertFalse(self.out.exists())
        self.assertFalse(self.commands)

    def test_linux_manual_archive_without_fuse_or_an_external_runtime(self):
        receipt = self.invoke()
        self.assertEqual(set(receipt["assemblies"]), {"linux-extracted"})
        self.assertEqual(set(receipt["artifacts"]), {f"Iris-Next-dev-{self.version}-b7-linux-x86_64.AppDir.tar.gz"})
        self.assertEqual(self.startup, self.launches)
        self.assertNotIn("mksquashfs", [c[0] for c in self.commands])
        with self.assertRaises(ValueError):
            self.invoke()

    def test_linux_type2_requires_exact_runtime_and_rechecks_the_extracted_image(self):
        runtime = self.root / "runtime"
        data = bytearray(header(self.target))
        data[8:11] = b"AI\x02"
        struct.pack_into("<Q10xHH", data, 40, len(data) - 64, 64, 1)
        options = ["--appimage-runtime", runtime, "--appimage-runtime-sha256"]
        for malformed, pin in ((data, "f" * 64), (data + b"old image", None), (header(self.target), None)):
            runtime.write_bytes(malformed)
            with self.assertRaises(ValueError):
                self.invoke(*options, pin or package.sha(runtime))
            self.assertFalse(self.out.exists())
            self.assertFalse(self.commands)
        runtime.write_bytes(data)
        receipt = self.invoke(*options, package.sha(runtime))
        self.assertEqual(set(receipt["assemblies"]), {"linux-extracted", "linux-appimage"})
        self.assertEqual(set(receipt["artifacts"]), {
            f"Iris-Next-dev-{self.version}-b7-linux-x86_64{ext}" for ext in (".AppImage", ".AppDir.tar.gz")
        })
        license_file, = (self.out / "linux-appimage").rglob("type2-runtime.LICENSE")
        self.assertEqual(package.sha(license_file), "aa154fc9070614bbe7921f89db11efd1dba7a1f3a41685958110e2230f9c0ca1")
        self.assertEqual(self.startup, self.launches * 2)

    def test_unbound_program_or_changed_checkout_never_produces_an_output(self):
        self.missing_policy_code = 0
        with self.assertRaisesRegex(RuntimeError, "missing-policy"):
            self.invoke()
        self.assertFalse(self.out.exists())
        self.missing_policy_code = 1
        self.revision.side_effect = [(self.commit, False), (self.commit, False), (self.commit, True)]
        with self.assertRaisesRegex(RuntimeError, "Checkout changed"):
            self.invoke()
        self.assertFalse(self.out.exists())

    def test_portable_startup_must_not_change_the_library_or_use_normal_profile_storage(self):
        for fault in ("mutate", "fallback"):
            def unexpected(command, **kwargs):
                result = self.check_launch(command, **kwargs)
                if command[1:] == ["--portable", "--verify-profile"] and not result.returncode:
                    home = kwargs["cwd"]
                    if fault == "mutate":
                        library, = home.parent.rglob("library.sqlite3")
                        library.write_bytes(b"unexpected edit")
                    else:
                        (home / "profile.id").write_bytes(b"fallback")
                return result

            with (self.subTest(fault=fault), patch.object(package.subprocess, "run", side_effect=unexpected),
                  self.assertRaisesRegex(RuntimeError, "portable profile moved or changed")):
                self.invoke()
            self.assertFalse(self.out.exists())

    def test_windows_setup_is_explicit_and_each_copy_has_its_own_installation_policy(self):
        self.target = "windows-x86_64"
        with patch.object(package, "_inno_compiler", return_value="ISCC"):
            receipt = self.invoke(*self.sdk_args(), "--windows-setup", "--open-with", "mp4")
        self.assertEqual(set(receipt["assemblies"]), {"windows-zip", "windows-setup"})
        self.assertEqual(set(receipt["artifacts"]), {
            f"Iris-Next-dev-{self.version}-b7-windows-x86_64{ext}" for ext in (".zip", "-setup.exe")
        })
        self.assertIn("openwithmp4", (self.out / "windows-setup/windows.iss").read_text(encoding="utf-8-sig"))
        with zipfile.ZipFile(next(self.artifacts.glob("*.zip"))) as archive:
            self.assertNotIn("iris-updater.exe", str(archive.namelist()))
            self.assertIn("Iris Next Dev/libmpv-2.dll", archive.namelist())
            self.assertNotIn("open_with", json.loads(archive.read("Iris Next Dev/compliance/next-install.json"))["identity"])

    def test_mac_uses_the_post_relocation_worker_and_never_invokes_developer_id(self):
        self.target = "macos-arm64"
        def relocate(player, prefix, manifest, frameworks, arch, **kwargs):
            (frameworks / "libmpv.2.dylib").write_bytes(b"fixture")
        with patch.object(package, "mac_dependencies", side_effect=relocate):
            receipt = self.invoke(*self.sdk_args())
            self.assertEqual(set(receipt["artifacts"]), {
                f"Iris-Next-dev-{self.version}-b7-macos-arm64{ext}" for ext in (".zip", ".dmg")
            })
            with zipfile.ZipFile(next(self.artifacts.glob("*.zip"))) as archive:
                worker = archive.read("Iris Next Dev.app/Contents/MacOS/iris-pdf-worker")
                self.assertNotEqual(receipt["unsigned"]["iris-pdf-worker"], sha256(worker).hexdigest())
                self.assertEqual(archive.read("Iris Next Dev.app/Contents/Resources/iris-pdf-worker.sha256"),
                                 sha256(worker).hexdigest().encode() + b"\n")
            self.out = self.root / "intel"
            self.artifacts = self.out / "artifacts"
            self.host, self.target = self.target, "macos-x86_64"
            self.startup.clear()
            receipt = self.invoke("--sdk", self.root / "sdk", "--sdk-manifest-sha256", "a" * 64)
            self.assertFalse(receipt["assemblies"]["macos-app"]["startup_checked"])
            self.assertEqual(self.startup, [])

    def test_dev_options_cannot_enter_the_original_packaging_or_signing_path(self):
        for extra in (["--mode", "release"], ["--mode", "local"], ["--resume"], ["--windows-setup"],
                      ["--build", 0], ["--build", 65536], ["--appimage-runtime", "missing"],
                      ["--appimage-runtime-sha256", "a" * 64], ["--target", "macos-arm64"]):
            with self.subTest(extra=extra), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                self.invoke(*extra)
            self.assertFalse(self.out.exists())
            self.assertFalse(self.commands)


class NextRehearsalTests(_Fixture):
    """Use only a fresh directory and package copies. Never invoke the programs."""

    def candidate(self, channel, build=7, target="windows-x86_64", form="windows-zip", *, open_with=()):
        self.out = self.root / f"out-{target}-{form}-{channel}-{build}"
        manifest = self.source(target, form, channel, open_with=open_with)
        manifest["build"] = build
        manifest["commit"] = f"{build:040x}"
        name = manifest["identity"]["executable"]
        data = header(target) + f" candidate {channel} b{build}".encode()
        (self.payload / name).write_bytes(data)
        manifest["files"][name] = dict(size=len(data), sha256=sha256(data).hexdigest(), executable=True)
        _, digest = self.stage(manifest)
        return self.out, digest

    def test_copied_channels_and_prior_versions_leave_every_profile_and_work_intact(self):
        inputs = [self.candidate(channel, number) for number in (7, 8)
                  for channel in ("stable", "preview", "dev")]
        for portable in (True, False):
            scratch = self.root / ("portable" if portable else "regular")
            trial = install._Rehearsal(inputs, scratch, portable=portable)
            originals = {}
            for base in ["LOCALAPPDATA/Programs/Iris", "APPDATA/Iris", "BESIDE/portable_data",
                         "APPDATA/Iris Next/profiles", "BESIDE/iris-next-preview-data/profiles",
                         "APPDATA/Iris Next Dev/security/revocations"]:
                work = scratch / base / "project" / "old-work.txt"
                work.parent.mkdir(parents=True)
                work.write_bytes(base.encode())
                originals[work] = work.stat(), work.read_bytes()
            trial.populate()
            trial.probe()
            self.assertEqual(len(trial.copies), 6)
            for instance in trial.copies:
                self.assertTrue(instance.folder.is_relative_to(scratch))
                if instance.build == 7:
                    self.assertEqual(instance.folder.parent, scratch / "EXTRACT")
                else:
                    self.assertIn("BESIDE" if portable else "APPDATA", instance.folder.parts)
                player = instance.folder / "iris.exe"
                suffix = f" candidate {instance.channel} b{instance.build}".encode()
                self.assertEqual(player.read_bytes(), header("windows-x86_64") + suffix)
                self.assertEqual(player.stat().st_nlink, 1)
            roots = [copy.folder for copy in trial.copies]
            trial.retire_previous()
            self.assertEqual([copy.build for copy in trial.copies], [8, 8, 8])
            self.assertTrue(all(not root.exists() for root in roots[:3]))
            trial.probe()
            for copy in trial.copies:
                work = copy.folder.parent.parent / "my-new-work.txt"
                work.write_bytes(b"new work")
                originals[work] = work.stat(), work.read_bytes()
            trial.clear()
            self.assertFalse(trial.copies)
            self.assertTrue(all(not root.exists() for root in roots))
            for work, (before, data) in originals.items():
                self.assertTrue(os.path.samestat(work.stat(), before))
                self.assertEqual(work.read_bytes(), data)
            for output, digest in inputs:
                install.verify(output, digest)

    def test_windows_mac_and_linux_keep_legacy_siblings_through_retirement(self):
        cases = [
            ("windows-x86_64", "windows-setup", "LOCALAPPDATA/Programs", "Iris/iris.exe"),
            ("windows-x86_64", "windows-zip", "EXTRACT", "Iris/iris.exe"),
            ("macos-arm64", "macos-app", "Applications", "Iris.app/Contents/MacOS/iris"),
            ("macos-x86_64", "macos-app", "Applications", "Iris.app/Contents/MacOS/iris"),
            ("linux-x86_64", "linux-appimage", "APPIMAGE_DIR", "other.AppImage"),
            ("linux-x86_64", "linux-extracted", "EXTRACT", "other.AppDir/AppRun"),
        ]
        for case, (target, form, parent, previous) in enumerate(cases):
            with self.subTest(target=target, form=form):
                inputs = [self.candidate(channel, build, target, form)
                          for channel, build in [("stable", 7), ("preview", 7), ("dev", 7), ("stable", 8)]]
                # Leave the full channel, generation and package paths intact
                # even when the runner already uses a deeply nested TEMP.
                scratch = self.root / str(case)
                trial = install._Rehearsal(inputs, scratch)
                legacy = scratch / parent / previous
                legacy.parent.mkdir(parents=True)
                legacy.write_bytes(b"previous version")
                old_profile = {"windows": "APPDATA/Iris", "linux": "XDG_CONFIG_HOME/other",
                               "macos": "HOME/Library/Application Support/Iris"}[target.split("-")[0]]
                work = scratch / old_profile / "project" / "my-work.txt"
                work.parent.mkdir(parents=True)
                work.write_bytes(b"private project")
                trial.populate()
                trial.probe()
                self.assertEqual(len(trial.copies), 4)
                for copy in trial.copies:
                    item = install.identity(target, form, copy.channel)
                    if copy.build == 7:
                        self.assertEqual(copy.folder, scratch / parent / item["root"])
                    data = (copy.folder / item["executable"]).read_bytes()
                    self.assertEqual(data, header(target) + f" candidate {copy.channel} b{copy.build}".encode())
                    binding = json.loads((copy.folder / item["compliance"] / "next-install.json").read_bytes())
                    self.assertEqual(binding["identity"], item)
                    self.assertEqual(binding["build"], copy.build)
                    self.assertFalse(binding["release_eligible"])
                retired = trial.copies[0].folder
                trial.retire_previous()
                self.assertFalse(retired.exists())
                self.assertEqual([(copy.channel, copy.build) for copy in trial.copies],
                                 [("preview", 7), ("dev", 7), ("stable", 8)])
                trial.clear()
                self.assertEqual(legacy.read_bytes(), b"previous version")
                self.assertEqual(work.read_bytes(), b"private project")
                self.assertEqual({p for p in scratch.rglob("*") if p.is_file()}, {legacy, work})

    def test_cli_reports_a_completed_rehearsal_only_after_file_removal(self):
        scratch = self.root / "rehearsal"
        arguments = ["rehearse", "--scratch", str(scratch), "--portable"]
        pins = {}
        for channel, build in [("stable", 7), ("dev", 7), ("preview", 7), ("dev", 8)]:
            output, pin = self.candidate(channel, build)
            pins[channel, build] = pin
            arguments.extend(["--candidate", str(output), pin])
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            install.main(arguments)
        self.assertNotIn(self.root.name, stdout.getvalue())
        report = json.loads(stdout.getvalue())
        path = scratch / "rehearsal.json"
        self.assertEqual(report, json.loads(path.read_bytes()))
        self.assertFalse(report["release_eligible"])
        self.assertEqual(report["stage"], "offline-rehearsal")
        self.assertTrue(report["portable"])
        self.assertEqual(report["verified_copies"], 4)
        self.assertEqual(report["after_retirement"], 3)
        self.assertEqual(report["removed_files"], 24)
        self.assertEqual([row["build"] for row in report["channels"]["dev"]], [7, 8])
        for channel, releases in report["channels"].items():
            for release in releases:
                number = release["build"]
                self.assertEqual(release["commit"], f"{number:040x}")
                self.assertEqual(release["build_sha256"], pins[channel, number])
        self.assertEqual([p for p in scratch.rglob("*") if p.is_file()], [path])

    def test_mixed_targets_or_nonascending_generations_never_create_a_scratch_root(self):
        a = self.candidate("dev")
        b = self.candidate("dev", 8)
        c = self.candidate("dev", 9)
        setup = self.candidate("stable", form="windows-setup")
        mac = self.candidate("stable", target="macos-arm64", form="macos-app")
        root = self.root / "scratch"
        for records in [[], [a, a], [b, a], [a, b, c], [a, setup], [a, mac]]:
            with self.assertRaises(ValueError):
                install.rehearse(records, root)
            self.assertFalse(root.exists())
        with self.assertRaises(ValueError):
            install.rehearse([a], a[0] / "scratch")

    def test_overlong_second_generation_stops_before_first_copy(self):
        inputs = [self.candidate("preview", build) for build in (7, 8)]
        scratch = self.root / "trial"
        original_check = install._windows_tree
        # Map only this fresh root to a deep Windows path. The first
        # installation fits, but the upgrade under programs/ will not.
        deep = PureWindowsPath("C:/") / ("p" * 157)
        checked = []

        def check(root, files=(), directories=()):
            if root.is_relative_to(scratch):
                root = deep / root.relative_to(scratch).as_posix()
                if "iris.exe" in files:
                    checked.append(root)
            original_check(root, files, directories)

        with patch.object(install, "_windows_tree", check), self.assertRaisesRegex(ValueError, "Windows path too long"):
            install.rehearse(inputs, scratch)
        self.assertEqual(checked, [deep / "EXTRACT/Iris Next Preview",
                                  deep / "APPDATA/Iris Next Preview/installations/windows-zip/programs"
                                  / "0.0.68-b8/Iris Next Preview"])
        self.assertFalse(scratch.exists())
        for source, pin in inputs:
            install.verify(source, pin)

    def test_upgrade_cannot_silently_expand_associations(self):
        inputs = [self.candidate("dev", n, form="windows-setup", open_with=types)
                  for n, types in [(7, ["mp4"]), (8, ["mp4", "png"])]]
        root = self.root / "trial"
        with self.assertRaisesRegex(ValueError, "choices"):
            install.rehearse(inputs, root)
        self.assertFalse(root.exists())

    def test_withdrawing_open_with_preserves_another_application_across_retirement(self):
        cases = [("windows-x86_64", "windows-setup"), ("macos-arm64", "macos-app"),
                 ("linux-x86_64", "linux-extracted")]
        for case, (target, form) in enumerate(cases):
            with self.subTest(form=form):
                old = self.candidate("dev", 7, target, form, open_with=["mp4", "png"])
                new = self.candidate("dev", 8, target, form)
                root = self.root / str(case)
                trial = install._Rehearsal([old, new], root)
                if form == "windows-setup":
                    setup = (new[0] / "windows.iss").read_text(encoding="utf-8-sig")
                    for forbidden in ("[Registry]", "OpenWithProgids", "RemoveOffer", "ChangesAssociations"):
                        self.assertNotIn(forbidden, setup)
                if form == "linux-extracted" and os.name == "nt":
                    with self.assertRaisesRegex(ValueError, "Linux application directory"):
                        trial.populate()
                    self.assertFalse(trial.copies)
                    continue
                trial.populate()
                old_copy, new_copy = trial.copies
                if form == "linux-extracted":
                    entry = old_copy.entry.path
                    self.assertIn("MimeType=image/png;video/mp4;", entry.read_text())
                    self.assertIsNone(new_copy.entry)
                    other = entry.with_name("mimeapps.list")
                    other.write_bytes(b"[Default Applications]\nvideo/mp4=other.desktop;\n")
                if form == "macos-app":
                    self.assertNotIn("CFBundleDocumentTypes",
                                     plistlib.loads((new_copy.folder / "Contents/Info.plist").read_bytes()))
                trial.retire_previous()
                if form == "linux-extracted":
                    self.assertFalse(entry.exists())
                    entry.write_bytes(b"third party")
                trial.clear()
                if form == "linux-extracted":
                    self.assertEqual(entry.read_bytes(), b"third party")
                    self.assertEqual(other.read_bytes(), b"[Default Applications]\nvideo/mp4=other.desktop;\n")

    def test_narrowing_finder_offers_removes_only_the_withdrawn_import(self):
        old = self.candidate("preview", 7, "macos-x86_64", "macos-app", open_with=["mkv", "webm"])
        new = self.candidate("preview", 8, "macos-x86_64", "macos-app", open_with=["webm"])
        trial = install._Rehearsal([old, new], self.root / "m")
        trial.populate()
        trial.retire_previous()
        current, = trial.copies
        info = plistlib.loads((current.folder / "Contents/Info.plist").read_bytes())
        self.assertEqual(info["CFBundleIdentifier"], "io.github.alpenl.iris-next.preview")
        executable = current.folder / "Contents/MacOS" / info["CFBundleExecutable"]
        self.assertEqual(executable.read_bytes(), header("macos-x86_64") + b" candidate preview b8")
        declaration, = info["UTImportedTypeDeclarations"]
        self.assertEqual(declaration["UTTypeTagSpecification"], {"public.filename-extension": ["webm"]})
        viewer, = info["CFBundleDocumentTypes"]
        self.assertEqual(viewer["LSItemContentTypes"], [declaration["UTTypeIdentifier"]])
        self.assertEqual((viewer["CFBundleTypeRole"], viewer["LSHandlerRank"]), ("Viewer", "Alternate"))
        trial.clear()

    def test_denied_uninstall_keeps_a_complete_program_and_its_desktop_entry_retryable(self):
        if os.name == "nt":
            self.skipTest("Linux desktop entry requires a POSIX path")
        candidate = self.candidate("dev", target="linux-x86_64", form="linux-extracted", open_with=["png"])
        trial = install._Rehearsal([candidate], self.root / "d")
        trial.populate()
        copy = trial.copies[0]
        path = copy.entry.path
        before = path.read_bytes()
        unlink = Path.unlink

        def locked(file, *args, **kwargs):
            if file.is_relative_to(copy.folder):
                raise PermissionError("program is in use")
            return unlink(file, *args, **kwargs)

        with patch.object(Path, "unlink", locked), self.assertRaises(PermissionError):
            trial.clear()
        self.assertEqual(path.read_bytes(), before)
        trial.probe()
        trial.clear()
        self.assertFalse(path.exists())
        self.assertFalse(copy.folder.exists())

        # A third party may have claimed the same name between withdrawal
        # and the refused program deletion. Never overwrite its new entry.
        trial = install._Rehearsal([candidate], self.root / "e")
        trial.populate()
        copy = trial.copies[0]
        path = copy.entry.path

        def taken_over(file, *args, **kwargs):
            if file.is_relative_to(copy.folder):
                path.write_bytes(b"other application")
                raise PermissionError("program is in use")
            return unlink(file, *args, **kwargs)

        with patch.object(Path, "unlink", taken_over), self.assertRaises(FileExistsError):
            trial.clear()
        self.assertEqual(path.read_bytes(), b"other application")
        self.assertTrue((copy.folder / "AppRun").is_file())

    def test_late_locked_file_during_upgrade_restores_old_program_and_can_retry(self):
        for case, (target, form) in enumerate([
            ("windows-x86_64", "windows-zip"), ("windows-x86_64", "windows-setup"),
            ("macos-arm64", "macos-app"), ("linux-x86_64", "linux-extracted"),
        ]):
            with self.subTest(form=form):
                offers = ["png"] if target.startswith("linux") and os.name != "nt" else []
                old = self.candidate("dev", 7, target, form, open_with=offers)
                new = self.candidate("dev", 8, target, form)
                trial = install._Rehearsal([old, new], self.root / str(case))
                trial.populate()
                previous, replacement = trial.copies
                originals = {previous.base / name: (previous.base / name).read_bytes()
                             for name in previous.stamps}
                if previous.entry:
                    originals[previous.entry.path] = previous.entry.data
                unlink = Path.unlink
                removed = []

                def block_second(path, *args, **kwargs):
                    if path.is_relative_to(previous.base):
                        if removed:
                            raise PermissionError("file busy")
                        removed.append(path)
                    return unlink(path, *args, **kwargs)

                with patch.object(Path, "unlink", block_second), self.assertRaises(PermissionError):
                    trial.retire_previous()
                self.assertEqual(len(removed), 1)
                self.assertTrue(all(path.is_file() for path in originals))
                for path, data in originals.items():
                    self.assertEqual(path.read_bytes(), data)
                trial.probe()
                trial.retire_previous()
                self.assertEqual(trial.copies, [replacement])
                trial.clear()

    def test_uninstall_stops_at_locked_directory_and_restores_the_verified_tree(self):
        inputs = [self.candidate("stable", number) for number in (7, 8)]
        trial = install._Rehearsal(inputs, self.root / "l")
        trial.populate()
        trial.retire_previous()
        current, = trial.copies
        rmdir = Path.rmdir

        def locked(path):
            if path == current.base:
                raise PermissionError("locked generation")
            return rmdir(path)

        with patch.object(Path, "rmdir", locked), self.assertRaises(PermissionError):
            trial.clear()
        self.assertTrue((current.folder / "iris.exe").is_file())
        trial.probe()
        trial.clear()

    def test_retry_only_retires_outdated_channels_that_are_still_present(self):
        candidates = [self.candidate(channel, number) for number in (7, 8)
                      for channel in ("stable", "preview")]
        trial = install._Rehearsal(candidates, self.root / "r")
        trial.populate()
        first, second, *current = trial.copies
        unlink = Path.unlink

        def locked(path, *args, **kwargs):
            if path.is_relative_to(second.base):
                raise PermissionError("other channel busy")
            return unlink(path, *args, **kwargs)

        with patch.object(Path, "unlink", locked), self.assertRaises(PermissionError):
            trial.retire_previous()
        self.assertFalse(first.base.exists())
        trial.probe()
        trial.retire_previous()
        self.assertEqual(trial.copies, current)
        trial.clear()

    def test_late_file_takeover_during_recovery_is_preserved(self):
        candidate = self.candidate("dev")
        trial = install._Rehearsal([candidate], self.root / "f")
        trial.populate()
        copy, = trial.copies
        unlink = Path.unlink
        removed = []

        def conflict(path, *args, **kwargs):
            if path.is_relative_to(copy.base):
                if removed:
                    removed[0].write_bytes(b"new user file")
                    raise PermissionError("busy")
                removed.append(path)
            return unlink(path, *args, **kwargs)

        with patch.object(Path, "unlink", conflict), self.assertRaises(FileExistsError):
            trial.clear()
        self.assertEqual(removed[0].read_bytes(), b"new user file")
        with self.assertRaises(ValueError):
            trial.clear()
        self.assertEqual(removed[0].read_bytes(), b"new user file")
        self.assertFalse((trial.scratch / "rehearsal.json").exists())
        install.verify(*candidate)

    def test_recovery_never_stages_inside_a_replaced_install_directory(self):
        trial = install._Rehearsal([self.candidate("stable")], self.root / "a")
        trial.populate()
        copy, = trial.copies
        parent = copy.base.parent
        unlink = Path.unlink
        removed = []

        def replace_parent(path, *args, **kwargs):
            if path.is_relative_to(copy.base):
                if removed:
                    parent.rename(self.root / "moved")
                    copy.base.mkdir(parents=True)
                    (copy.base / "new.txt").write_bytes(b"keep")
                    raise PermissionError("changed owner")
                removed.append(path)
            return unlink(path, *args, **kwargs)

        with patch.object(Path, "unlink", replace_parent), \
                patch.object(install, "TemporaryDirectory", wraps=tempfile.TemporaryDirectory) as work, \
                self.assertRaisesRegex(ValueError, "replaced rehearsal directory"):
            trial.clear()
        work.assert_not_called()
        self.assertEqual((copy.base / "new.txt").read_bytes(), b"keep")

    def test_desktop_entries_target_the_latest_generation_and_cleanup_is_exclusive(self):
        inputs = [self.candidate(channel, build, "linux-x86_64", "linux-extracted", open_with=["mp4"])
                  for channel, build in [("stable", 7), ("preview", 7), ("dev", 7), ("stable", 8)]]
        root = self.root / "t"
        trial = install._Rehearsal(inputs, root)
        shared = root / "XDG_DATA_HOME/applications"
        shared.mkdir(parents=True)
        for name in ("mimeapps.list", "io.github.alpenl.iris.desktop"):
            (shared / name).write_bytes(b"keep")
        if os.name == "nt":
            with self.assertRaisesRegex(ValueError, "Linux application directory"):
                trial.populate()
            self.assertFalse(trial.copies)
            return
        trial.populate()
        entries = [shared / f"io.github.alpenl.iris-next.{c}.desktop" for c in ("stable", "preview", "dev")]
        for entry, copy in zip(entries, [trial.copies[3], trial.copies[1], trial.copies[2]], strict=True):
            self.assertIn(f'Exec="{copy.folder}/AppRun" -- %F\n', entry.read_text())
        trial.retire_previous()
        self.assertTrue(all(p.is_file() for p in entries))
        trial.clear()
        self.assertEqual({p.name: p.read_bytes() for p in shared.iterdir()},
                         {"mimeapps.list": b"keep", "io.github.alpenl.iris.desktop": b"keep"})

    def test_existing_or_replaced_desktop_entries_are_not_removed(self):
        candidate = self.candidate("dev", 7, "linux-x86_64", "linux-appimage", open_with=["mp4"])
        root = self.root / "trial"
        trial = install._Rehearsal([candidate], root)
        entry = root / "XDG_DATA_HOME/applications/io.github.alpenl.iris-next.dev.desktop"
        entry.parent.mkdir(parents=True)
        entry.write_bytes(b"existing application")
        with self.assertRaisesRegex(ValueError, "existing desktop"):
            trial.populate()
        self.assertEqual(entry.read_bytes(), b"existing application")
        self.assertFalse(trial.copies)
        if os.name != "nt":
            entry.rename(entry.with_suffix(".saved"))
            trial.populate()
            other = self.root / "replacement"
            other.write_bytes(entry.read_bytes())
            other.replace(entry)
            with self.assertRaisesRegex(ValueError, "replaced desktop"):
                trial.clear()
            self.assertTrue(entry.is_file())
            self.assertTrue((trial.copies[0].folder / "AppRun").is_file())

    def test_replaced_directory_with_original_files_is_not_ours_to_delete(self):
        candidate = self.candidate("dev", target="macos-arm64", form="macos-app")
        trial = install._Rehearsal([candidate], self.root / "trial")
        trial.populate()
        bundle = trial.copies[0].folder
        original = self.root / "original"
        bundle.rename(original)
        bundle.mkdir()
        (original / "Contents").rename(bundle / "Contents")
        with self.assertRaisesRegex(ValueError, "replaced rehearsal directory"):
            trial.clear()
        self.assertTrue((bundle / "Contents/Info.plist").exists())

    def test_zip_changed_after_inspection_does_not_fall_back_to_an_unpacked_copy(self):
        candidate = self.candidate("stable")
        root = self.root / "scratch"
        trial = install._Rehearsal([candidate], root)
        archive = next(candidate[0].glob("*.zip"))
        data = archive.read_bytes()
        archive.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
        with self.assertRaisesRegex(ValueError, "digest"):
            trial.populate()
        self.assertFalse((root / "EXTRACT/Iris Next").exists())
        self.assertFalse(any(p.is_file() for p in root.rglob("*")))

    @unittest.skipIf(os.name == "nt", "ordinary Windows accounts may lack symlink privilege")
    def test_redirected_install_or_cleanup_path_cannot_reach_a_sibling(self):
        candidate = self.candidate("stable")
        root = self.root / "trial"
        trial = install._Rehearsal([candidate], root)
        elsewhere = self.root / "outside"
        elsewhere.mkdir()
        work = elsewhere / "iris.exe"
        work.write_bytes(b"keep")
        (root / "EXTRACT").symlink_to(elsewhere, target_is_directory=True)
        with self.assertRaises(ValueError):
            trial.populate()
        self.assertEqual(list(elsewhere.iterdir()), [work])
        (root / "EXTRACT").unlink()
        trial.populate()
        installed = trial.copies[0].folder
        installed.rename(self.root / "moved")
        installed.symlink_to(elsewhere, target_is_directory=True)
        with self.assertRaises(ValueError):
            trial.clear()
        self.assertEqual(work.read_bytes(), b"keep")
        self.assertTrue((self.root / "moved/iris.exe").is_file())

    def test_missing_upgrade_file_stops_retirement_before_previous_is_touched(self):
        previous = self.candidate("stable")
        upgrade = self.candidate("stable", 8)
        scratch = self.root / "trial"
        trial = install._Rehearsal([previous, upgrade], scratch)
        trial.populate()
        old, new = trial.copies
        missing = new.folder / "compliance/LICENSE"
        missing.unlink()
        for check in (trial.probe, trial.retire_previous, trial.clear):
            with self.assertRaises((OSError, ValueError)):
                check()
            self.assertTrue((old.folder / "iris.exe").is_file())
            self.assertTrue((new.folder / "iris.exe").is_file())
        self.assertFalse((scratch / "rehearsal.json").exists())

    def test_recovery_inputs_are_still_usable_before_any_generation_is_removed(self):
        candidates = [self.candidate(channel, build) for channel in ("dev", "stable") for build in (7, 8)]
        old, new = candidates[-2:]
        for attempt, artifact in enumerate((next(old[0].glob("*.zip")), new[0] / "next-build.json")):
            with self.subTest(artifact=artifact.name):
                trial = install._Rehearsal(candidates, self.root / str(attempt))
                trial.populate()
                work = trial.scratch / "APPDATA/Iris Next/old-work.txt"
                work.parent.mkdir(parents=True, exist_ok=True)
                work.write_bytes(b"kept edits")
                original = artifact.read_bytes()
                artifact.write_bytes(original[::-1])
                try:
                    with self.assertRaises(ValueError):
                        trial.retire_previous()
                    self.assertEqual(len(trial.copies), 4)
                    trial.probe()
                    self.assertFalse((trial.scratch / "rehearsal.json").exists())
                finally:
                    artifact.write_bytes(original)
                trial.retire_previous()
                self.assertEqual([copy.build for copy in trial.copies], [8, 8])
                # Once retired, the original archive is the only source of the prior version.
                old_zip = next(old[0].glob("*.zip"))
                contents = old_zip.read_bytes()
                try:
                    old_zip.write_bytes(contents[::-1])
                    with self.assertRaises(ValueError):
                        trial.clear()
                    self.assertEqual(len(trial.copies), 2)
                    trial.probe()
                finally:
                    old_zip.write_bytes(contents)
                trial.clear()
                self.assertEqual(work.read_bytes(), b"kept edits")

    def test_cleanup_denied_does_not_report_success_or_touch_originals(self):
        candidate = self.candidate("dev")
        scratch = self.root / "trial"
        unlink = Path.unlink

        def deny_removal(path, *args, **kwargs):
            # The adjacent private staging directory also unlinks each
            # published file on POSIX. Deny removal only after handoff.
            if path.is_relative_to(scratch / "EXTRACT/Iris Next Dev"):
                raise PermissionError("locked")
            return unlink(path, *args, **kwargs)

        with patch.object(Path, "unlink", deny_removal), self.assertRaises(PermissionError):
            install.rehearse([candidate], scratch)
        self.assertFalse((scratch / "rehearsal.json").exists())
        self.assertTrue((scratch / "EXTRACT/Iris Next Dev/iris.exe").is_file())
        self.assertTrue((scratch / "EXTRACT/Iris Next Dev/libmpv-2.dll").is_file())
        self.assertTrue((scratch / "EXTRACT/Iris Next Dev/compliance/next-install.json").is_file())
        install.verify(*candidate)
        with self.assertRaises(ValueError):
            install.rehearse([candidate], scratch)
        result = install.rehearse([candidate], self.root / "retry")
        self.assertEqual(result["removed_files"], 6)

    def test_handoff_refuses_a_preexisting_install_destination(self):
        originals = [self.candidate("dev"), self.candidate("stable")]
        scratch = self.root / "trial"
        trial = install._Rehearsal(originals, scratch)
        project = scratch / "EXTRACT/Iris Next/project.mp4"
        project.parent.mkdir(parents=True)
        project.write_bytes(b"existing project")
        with self.assertRaises((OSError, ValueError)):
            trial.populate()
        self.assertEqual(project.read_bytes(), b"existing project")
        self.assertFalse((scratch / "EXTRACT/Iris Next Dev").exists())
        self.assertFalse(trial.copies)

    def test_missing_packaged_input_or_existing_output_is_never_replaced(self):
        original = self.candidate("preview")
        upgrade = self.candidate("preview", 8)
        scratch = self.root / "existing"
        scratch.mkdir()
        work = scratch / "work.mp4"
        work.write_bytes(b"old project")
        with self.assertRaises(ValueError):
            install.rehearse([original, upgrade], scratch)
        self.assertEqual(work.read_bytes(), b"old project")
        next(upgrade[0].glob("*.zip")).unlink()
        with self.assertRaises((ValueError, OSError)):
            install.rehearse([original, upgrade], self.root / "new")
        self.assertFalse((self.root / "new").exists())
        install.verify(*original)

    def test_extra_work_or_replaced_identical_file_blocks_cleanup(self):
        original = self.candidate("dev")
        other = self.candidate("preview")
        trial = install._Rehearsal([original, other], self.root / "new")
        trial.populate()
        first, second = trial.copies
        work = second.folder / "project.mp4"
        work.write_bytes(b"private")
        with self.assertRaises(ValueError):
            trial.clear()
        self.assertEqual(work.read_bytes(), b"private")
        self.assertTrue((first.folder / "iris.exe").is_file())
        work.rename(self.root / "saved-work")
        path = second.folder / "compliance/LICENSE"
        temporary = self.root / "replacement"
        temporary.write_bytes(path.read_bytes())
        temporary.chmod(0o644)
        temporary.replace(path)
        with self.assertRaisesRegex(ValueError, "replaced"):
            trial.clear()
        self.assertTrue(path.is_file())
        self.assertTrue((first.folder / "iris.exe").is_file())


if __name__ == "__main__":
    unittest.main()
