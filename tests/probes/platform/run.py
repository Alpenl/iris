"""M0-3e native desktop inventory. Never starts Iris or tests platform support.

--plan lists the five targets. Run --target in each matching environment and
redirect stdout to separate JSON files outside the checkout. --matrix FILE ...
checks the records against this checkout. Its exit status covers inventory only.
"""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import re
import runpy
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
try:
    import dev
    from run_evidence import COMMIT, source_state
finally:
    del sys.path[0]

# Only inspect the checkout's existing offline lock and recipe. Never fetch.
SDK = runpy.run_path(str(ROOT / "scripts/release/fetch-media-sdk.py"))
# CI runner names are reproduction hints, not vendor or Iris version floors.
TARGETS = {
    "macos-arm64": ("macos", "arm64", "macos-15", "AX / VoiceOver"),
    "macos-x86_64": ("macos", "x86_64", "macos-15-intel", "AX / VoiceOver"),
    "windows-x86_64": ("windows", "x86_64", "windows-2025", "UIA / Narrator or NVDA"),
    "linux-x11": ("linux", "x86_64", "ubuntu-24.04", "AT-SPI / Orca"),
    "linux-wayland": ("linux", "x86_64", "ubuntu-24.04", "AT-SPI / Orca"),
}
MANUAL = (
    "owner", "oldest_device", "regression_device", "sampling_conditions", "minimum_os",
    "reference_distribution", "minimum_libraries", "minimum_gpu", "gpu", "driver", "graphics_stack",
    "hardware_decode", "hdr", "software_fallback", "low_spec", "missing_dependency",
    "startup_failure", "composition_and_scaling", "ime", "screen_reader", "media_sdk",
    "M0-3c_evidence", "M0-3d_evidence",
)
VERSION = r"[0-9]{1,6}(?:\.[0-9]{1,6}){0,4}"
MODEL = r"(?:Mac(?:Book(?:Air|Pro)?|mini|Pro|Studio)?|iMac(?:Pro)?)[0-9]{1,3},[0-9]{1,3}"
DISTROS = r"ubuntu|debian|fedora|arch|rhel|opensuse-(?:leap|tumbleweed)|linuxmint|alpine"
STAMP = "%Y-%m-%dT%H:%M:%SZ"


class InvalidInventory(ValueError):
    """Fixed diagnostics only. Never forward exception text from tools or input."""


def plan():
    return {
        "task": "M0-3e", "scope": "native-environment-only", "manual_review_required": True,
        "prerequisites": ["M0-3c", "M0-3d"], "tested_support": [], "unsupported": [],
        "targets": {
            name: dict(system=system, architecture=arch, ci_runner_hint=runner,
                       accessibility_to_test=accessibility, decision="pending",
                       observation=None, **dict.fromkeys(MANUAL))
            for name, (system, arch, runner, accessibility) in TARGETS.items()
        },
    }


def recipe(target):
    lock = json.loads(SDK["PREBUILT_LOCK"].read_text(encoding="utf-8"))
    SDK["validate_prebuilt_lock"](lock)
    if target.startswith("linux-"):
        return {"state": "system-development-library-only"}
    if SDK["freshness_reason"](lock, target) is not None:
        return {"state": "missing-or-stale-pin"}
    return {
        "state": "recipe-matches-pin-only", "archive_sha256": lock["targets"][target]["sha256"],
        "sources_sha256": lock["sources_lock_sha256"], "recipe_sha256": lock["build_media_sha256"],
    }


def select_host(system, arch, env):
    if system == "linux" and arch == "x86_64":
        # XWayland often sets DISPLAY too. Do not count it as a second X11 run.
        session = "wayland" if env.get("WAYLAND_DISPLAY") else "x11" if env.get("DISPLAY") else None
        if session and env.get("XDG_SESSION_TYPE", session) == session:
            return "linux-" + session
    elif system in ("macos", "windows"):
        if system == "macos" and arch == "x86_64":
            if query("/usr/sbin/sysctl", "-n", "sysctl.proc_translated") == "1":
                return None
        if system == "windows" and env.get("PROCESSOR_ARCHITEW6432", "").lower() == "arm64":
            return None
        return f"{system}-{arch}"
    return None


def allowed(value, pattern=VERSION):
    return value if isinstance(value, str) and re.fullmatch(pattern, value) else None


def query(*command, pattern=VERSION):
    status, out = dev._probe(list(command))
    return allowed(out.strip(), pattern) if status == "ok" else None


def packages(target):
    return ("mpv", "fontconfig", "xkbcommon", "vulkan",
            "wayland-client" if target == "linux-wayland" else "x11-xcb")


def observe(target):
    system, arch = dev.host()
    if select_host(system, arch, os.environ) != target:
        raise InvalidInventory("host architecture or display session does not match the requested target")
    data = {"system": system, "architecture": arch}
    # Doctor checks development files only, not what a running player loads.
    data["mpv_files"] = ("found-load-untested" if dev._mpv(system, arch).startswith("found")
                         else "missing-or-unavailable")
    if system == "macos":
        data["os_version"] = query("/usr/bin/sw_vers", "-productVersion")
        data["model_family"] = query("/usr/sbin/sysctl", "-n", "hw.model", pattern=MODEL)
    elif system == "windows":
        data["os_version"] = ".".join(map(str, sys.getwindowsversion().platform_version))
    else:
        data["session_hint"] = target
        try:
            release = platform.freedesktop_os_release()
        except (OSError, UnicodeError):
            release = {}
        data["distribution"] = allowed(release.get("ID"), DISTROS)
        data["os_version"] = allowed(release.get("VERSION_ID"))
        try:
            data["glibc"] = allowed(os.confstr("CS_GNU_LIBC_VERSION").removeprefix("glibc "))
        except (OSError, ValueError, AttributeError):
            data["glibc"] = None
        for name in packages(target):
            data["pkg_config_" + name] = query("pkg-config", "--modversion", name)
    return data


def record(target, data, commit, dirty, captured):
    return {
        "schema": 1, "task": "M0-3e", "kind": "environment-only", "target": target,
        "captured_utc": captured, "commit": commit, "dirty": dirty,
        "collector_sha256": SDK["normalized_sha256"](Path(__file__)),
        "sdk": recipe(target), "observed": data, "manual_review_required": True,
        "not_measured": list(MANUAL),
    }


def complete(sample):
    data = sample["observed"]
    if not sample["commit"] or not data["os_version"] or data["mpv_files"] != "found-load-untested":
        return False
    if data["system"] == "linux":
        return all(data.values())
    return sample["sdk"]["state"] == "recipe-matches-pin-only"


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise InvalidInventory("duplicate JSON key")
    return result


def verify(sample):
    """Reject unknown fields, mismatched targets and stale recipes before displaying any record."""
    target = sample["target"]
    system, arch, _, _ = TARGETS[target]
    data = sample["observed"]
    fixed = {"system": system, "architecture": arch}
    fields = {"os_version": VERSION}
    if system == "macos":
        fields["model_family"] = MODEL
    if system == "linux":
        fixed["session_hint"] = target
        fields.update(distribution=DISTROS, glibc=VERSION)
        fields.update({"pkg_config_" + name: VERSION for name in packages(target)})
    if data["mpv_files"] not in ("found-load-untested", "missing-or-unavailable"):
        raise InvalidInventory("unknown dependency state")
    fixed["mpv_files"] = data["mpv_files"]
    for key, pattern in fields.items():
        fixed[key] = allowed(data[key], pattern)
    commit, dirty = sample["commit"], sample["dirty"]
    if not COMMIT.fullmatch(commit) or type(dirty) is not bool:
        raise InvalidInventory("unknown source")
    captured = sample["captured_utc"]
    datetime.strptime(captured, STAMP)
    expected = record(target, fixed, commit, dirty, captured)
    if json.dumps(sample, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise InvalidInventory("changed probe, SDK, target or report fields")
    return expected


def matrix(files):
    result = plan()
    commit, dirty = source_state(ROOT)
    usable = commit is not None and dirty is False
    for path in files:
        if not path.is_file() or path.stat().st_size > 16384:
            raise InvalidInventory("expected a small regular report")
        row = verify(json.loads(path.read_bytes(), object_pairs_hook=unique))
        slot = result["targets"][row["target"]]
        if slot["observation"] is not None or row["commit"] != commit:
            raise InvalidInventory("duplicate target or unrelated source revision")
        slot["observation"] = row
        usable &= complete(row) and not row["dirty"]
    result["missing_targets"] = [key for key, slot in result["targets"].items() if not slot["observation"]]
    result["inventory_complete"] = usable and not result["missing_targets"]
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--target", choices=TARGETS)
    action.add_argument("--plan", action="store_true")
    action.add_argument("--matrix", nargs="+", type=Path, metavar="REPORT")
    args = parser.parse_args(argv)
    try:
        if args.plan:
            result, ok = plan(), True
        elif args.target:
            data = observe(args.target)
            result = record(args.target, data, *source_state(ROOT), datetime.now(timezone.utc).strftime(STAMP))
            ok = complete(result)
        else:
            result = matrix(args.matrix)
            ok = result["inventory_complete"]
    except InvalidInventory as error:
        print(f"Platform inventory rejected. {error}.", file=sys.stderr)
        return 2
    except (OSError, TypeError, KeyError, ValueError, RuntimeError, AttributeError):
        print("Platform inventory rejected. Check host, session, source, SDK lock and report shape.", file=sys.stderr)
        return 2
    print(json.dumps(result, indent=2))
    return int(not ok)


if __name__ == "__main__":
    raise SystemExit(main())
