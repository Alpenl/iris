"""Install a Windows distribution on a clean runner and verify its shell registrations."""

import argparse
from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

try:
    import winreg
except ImportError:
    winreg = None

sys.dont_write_bytecode = True
os.environ.setdefault("NoDefaultCurrentDirectoryInExePath", "1")

_pkg_spec = spec_from_file_location("iris_release_package", Path(__file__).resolve().parent / "release/package.py")
_pkg_mod = module_from_spec(_pkg_spec)
_pkg_spec.loader.exec_module(_pkg_mod)


REGISTRATION = r"Software\RegisteredApplications"
APP_ROOT = r"Software\Iris"
CAPABILITIES = r"Software\Iris\Capabilities"
PROGID = "Iris.Media"
CLASSES = r"Software\Classes"
UNINSTALL = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{D8B2D853-0F4D-490C-B55E-61F686D0C1E8}_is1"


def _installer_extensions():
    iss = Path(__file__).resolve().parent / "release/windows-installer.iss"
    match = re.search(r'(?m)^#define Extensions "([^"]+)"', iss.read_text(encoding="utf-8"))
    if not match or not match.group(1).endswith(" "):
        raise RuntimeError(f"Malformed Extensions definition in {iss}")
    return tuple(match.group(1).split())


THUMBNAILS = _pkg_mod.thumbnails
THUMB_CLASS = rf"{CLASSES}\CLSID\{{{THUMBNAILS.CLASS_ID}}}"
THUMB_KEYS = [rf"{CLASSES}\.{ext}\ShellEx\{{E357FCCD-A995-4576-B01F-234630154E96}}"
              for ext in THUMBNAILS.FORMATS]
EXTENSIONS = _installer_extensions()
# Exercise every advertised media extension from the installer manifest.
OPEN_WITH = [rf"{CLASSES}\.{ext}\OpenWithProgids" for ext in EXTENSIONS]


def value(key, name=None):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as handle:
            return winreg.QueryValueEx(handle, name)
    except FileNotFoundError:
        return None


def key_exists(key):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key):
            return True
    except FileNotFoundError:
        return False


def residue():
    keys = [key for key in (UNINSTALL, CAPABILITIES, APP_ROOT, THUMB_CLASS, rf"{CLASSES}\{PROGID}") if key_exists(key)]
    keys.extend(key for key in OPEN_WITH if value(key, PROGID) is not None)
    if value(REGISTRATION, "Iris") is not None:
        keys.append(REGISTRATION)
    return keys


def find_signtool():
    return _pkg_mod._windows_signtool()


def verify_signed(exe):
    subprocess.run([str(find_signtool()), "verify", "/pa", "/all", str(exe)], check=True, timeout=45)


def run_setup(exe, *args):
    subprocess.run([str(exe), "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", *args],
                   check=True, timeout=180)


def check(installer, signed, wait_timeout=30.0, *, portable=None):
    if not installer.is_file():
        raise FileNotFoundError(installer)
    if signed:
        verify_signed(installer)
    with tempfile.TemporaryDirectory(prefix="iris-installer-", ignore_cleanup_errors=True) as tmp:
        dest = Path(tmp) / "Iris"
        exe = dest / "iris.exe"
        command = rf"{CLASSES}\{PROGID}\shell\open\command"
        if residue():
            raise RuntimeError("An Iris installation already exists. Use a clean runner.")
        initial = [value(key) for key in THUMB_KEYS]
        primary_error = None
        try:
            run_setup(installer, f"/DIR={dest}", "/NOICONS")
            if (
                not exe.is_file()
                or not (dest / "iris-updater.exe").is_file()
                or not (dest / "iris-pdf-worker.exe").is_file()
                or not (dest / "iris-pdf-worker.sha256").is_file()
                or not (dest / "unins000.exe").is_file()
                or not key_exists(UNINSTALL)
            ):
                raise RuntimeError("Installation is incomplete")
            controller = dest / THUMBNAILS.CONTROL
            provider = dest / THUMBNAILS.SERVER
            if not controller.is_file() or not provider.is_file():
                raise RuntimeError("Missing Explorer thumbnail components")

            def thumbnails(action):
                return subprocess.check_output([controller, action], text=True, timeout=15).strip()

            if thumbnails("status") not in {"off", "blocked"} or [value(k) for k in THUMB_KEYS] != initial:
                raise RuntimeError("Unexpected thumbnail registration on first install")
            if portable is not None:
                from release.verify_payload import verify_installed
                verify_installed(portable, dest, windows=True)
            if signed:
                verify_signed(exe)
                verify_signed(dest / "iris-updater.exe")
                verify_signed(dest / "iris-pdf-worker.exe")
                verify_signed(controller)
                verify_signed(provider)
                verify_signed(dest / "unins000.exe")
            if value(REGISTRATION, "Iris") != (CAPABILITIES, winreg.REG_SZ):
                raise RuntimeError("Missing RegisteredApplications entry")
            if value(command) != (f'"{exe}" "%1"', winreg.REG_SZ):
                raise RuntimeError("Wrong shell open command")
            for key in OPEN_WITH:
                extension = key.split("\\")[-2]
                if value(CAPABILITIES + r"\FileAssociations", extension) != (PROGID, winreg.REG_SZ):
                    raise RuntimeError(f"Missing application capability for {extension}")
                if value(key, PROGID) != ("", winreg.REG_SZ):
                    raise RuntimeError(f"Missing Open With registration in {key}")
            # Only on this disposable runner, exercise opt-in, reinstall and the real uninstaller.
            if thumbnails("enable") not in {"on", "partial"}:
                raise RuntimeError("No free thumbnail format on clean installer runner")
            active = [value(key) for key in THUMB_KEYS]
            if initial == active or any(a is not None and a != b for a, b in zip(initial, active)):
                raise RuntimeError("Existing thumbnail association overwritten or no registration")
            run_setup(installer, f"/DIR={dest}", "/NOICONS")
            if thumbnails("status") not in {"on", "partial"} or [value(k) for k in THUMB_KEYS] != active:
                raise RuntimeError("Thumbnail bindings changed during reinstall")
        except BaseException as exc:
            primary_error = exc
            raise
        finally:
            uninstall_error = None
            try:
                uninstaller = dest / "unins000.exe"
                if uninstaller.is_file():
                    run_setup(uninstaller)
            except BaseException as exc:
                uninstall_error = exc
            finally:
                deadline = time.monotonic() + wait_timeout
                # Inno delegates to a temporary child. Wait for the complete install tree and registrations.
                while dest.exists() or residue() or [value(k) for k in THUMB_KEYS] != initial:
                    if time.monotonic() >= deadline:
                        if primary_error is None and uninstall_error is None:
                            raise RuntimeError(
                                f"Uninstall left installation files or registry entries: {dest}, {residue()}"
                            )
                        break
                    time.sleep(0.1)
            if primary_error is None and uninstall_error is not None:
                raise uninstall_error


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installer", type=Path)
    parser.add_argument("--portable", type=Path, help="compare installed files with this exact portable ZIP")
    parser.add_argument("--signed", action="store_true", help="Verify installer, app and uninstaller signatures")
    args = parser.parse_args()
    check(args.installer.resolve(), args.signed, portable=args.portable)
