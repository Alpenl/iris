"""Offline WebView investigation. No player dependency and no production grants."""
from base64 import b64encode
import json
from pathlib import Path
import platform
import subprocess
import sys
import tempfile

from fixture import HERE, glb, page


def compile_mac(root):
    source = root / "Page.swift"
    source.write_text('import Foundation\nlet pinnedPage = Data(base64Encoded: "'
                      + b64encode(page()).decode() + '")!\n', encoding="ascii")
    executable = root / "Preview"
    subprocess.run(["/usr/bin/swiftc", "-swift-version", "6", "-warnings-as-errors",
                    "-module-cache-path", str(root / "modules"), "-parse-as-library",
                    str(HERE / "Host.swift"), str(source), "-o", str(executable)],
                   cwd=root, check=True, timeout=120)
    return executable


def environment(root):
    # Keep the standalone child away from stored preferences, tokens and
    # package-manager configuration. The WK data store itself is ephemeral.
    return {"PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8", "HOME": str(root),
            "CFFIXED_USER_HOME": str(root), "TMPDIR": str(root) + "/"}


def launch(executable, root, manual):
    command = [str(executable), "-ApplePersistenceIgnoreState", "YES"]
    if manual:
        command.append("--manual")
    result = subprocess.run(command, cwd=root, env=environment(root), stdin=subprocess.DEVNULL,
                            capture_output=True, timeout=240 if manual else 35)
    output = result.stdout.strip()
    if result.returncode or len(output) > 400:
        if output.startswith(b"failure ") and len(output) < 64 and output[8:].replace(b"-", b"").isalpha():
            raise RuntimeError("native_" + output[8:].decode("ascii"))
        raise RuntimeError("native_process_or_receipt")
    if manual and output == b"manual-closed":
        return {"receipt": "manual-closed"}
    if not manual:
        try:
            received = json.loads(output)
        except (UnicodeError, ValueError):
            received = None
        if received == {"webgl_pixel_changes": 4, "synthetic_keyboard_returns": 4, "blocked_links": 4,
                        "late_messages_denied": ["navigate", "revoke", "graphics", "close"],
                        "focus_returns": ["escape", "tab", "backtab", "escape"],
                        "fallback_recovered": ["simulated_missing", "webgl_context_lost"]}:
            return received
    raise RuntimeError("invalid_native_receipt")


def probe(mode):
    record = {
        "task": "M0-6d", "mode": mode, "system": platform.system(), "arch": platform.machine(),
        "scope": "synthetic_only", "player_enabled": False, "acceptance": False,
        "unverified": ["screen_reader", "physical_keyboard", "player_composition", "native_playback",
                       "webkit_auxiliary_processes", "windows", "linux_wayland", "linux_x11"],
    }
    # Do not even create a child or access a fixture if the backend is disabled.
    if mode == "missing":
        return {**record, "state": "disabled", "reason": "simulated_missing_backend"}
    if mode == "offline":
        # Give Node's synchronous fd 0 reader a finite file. In parallel Windows
        # probes an inherited pipe writer can postpone EOF past the deadline.
        with tempfile.TemporaryFile() as sample:
            sample.write(glb())
            sample.seek(0)
            result = subprocess.run(["node", str(HERE / "check_model.js")], stdin=sample,
                                    capture_output=True, check=True, timeout=10)
        return {**record, "state": "decoder_only", **json.loads(result.stdout)}
    if sys.platform != "darwin" or not Path("/usr/bin/swiftc").is_file():
        return {**record, "state": "disabled", "reason": "no_supported_native_probe"}
    record["os_version"] = platform.mac_ver()[0]
    with tempfile.TemporaryDirectory(prefix="iris-webview-") as tmp:
        root = Path(tmp).resolve()
        executable = compile_mac(root)
        if mode == "compile":
            return {**record, "state": "compiled_only"}
        receipt = launch(executable, root, mode == "manual")
        record.update(state="host_process_exited", **receipt)
        return record


def main():
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("offline", "missing", "compile", "native", "manual"),
                        nargs="?", default="offline",
                        help="Only native and manual explicitly open an independent app window.")
    args = parser.parse_args()
    try:
        report = probe(args.mode)
    except (RuntimeError, OSError, subprocess.SubprocessError) as exc:
        reason = str(exc) if isinstance(exc, RuntimeError) else type(exc).__name__
        report = {"mode": args.mode, "state": "failed", "reason": reason,
                  "player_enabled": False, "acceptance": False}
    print(json.dumps(report, ensure_ascii=False))
    if report["state"] == "failed":
        return 1
    return 2 if report["state"] == "disabled" and args.mode != "missing" else 0


if __name__ == "__main__":
    raise SystemExit(main())
