"""M0-6a experiment using fixed, synthetic fixtures, with no installed plugin runtime."""
import argparse
import os
from pathlib import Path
import select
import shutil
import time
import subprocess
import sys
import tempfile

if __package__:
    from .run_evidence import parse_evidence_json
else:
    from run_evidence import parse_evidence_json

SAMPLES = Path(__file__).resolve().parents[1] / "tests/probes/plugin_ui"
DELAY_STEPS = {
    "revoke": ["revoked"],
    "regrant": ["revoked", "regranted"],
    "remount": ["revoked", "restored", "remounted"],
    "unmount": ["restored"],
}


def validate_panel(panel: dict) -> dict:
    """A single button and two permanent host commands. No product schema or general loader."""
    if not isinstance(panel, dict) or set(panel) != {"layout", "button"}:
        raise ValueError("unexpected probe workspace")
    button = panel["button"]
    label = button.get("label") if isinstance(button, dict) else None
    if not isinstance(label, str) or not label.strip() or not label.isprintable() or len(label.encode()) > 256:
        raise ValueError("missing or invalid accessible name")
    if button != {"id": "mark", "role": "button", "label": label, "command": "bookmark.add"}:
        raise ValueError("unknown probe contribution")
    layout = panel["layout"]
    if (not isinstance(layout, list) or len(layout) != 3
            or any(layout.count(name) != 1 for name in ("restore", "close", button["id"]))):
        raise ValueError("missing or duplicate probe slot")
    return panel


def configuration() -> dict:
    return validate_panel(parse_evidence_json((SAMPLES / "plugin.json").read_bytes()))


def command_id() -> str:
    with (SAMPLES / "command.js").open(encoding="utf-8") as source:
        header = source.readline(1025)
    if not header.startswith("// @iris ") or len(header) > 1024:
        raise ValueError("missing command header")
    declaration = parse_evidence_json(header.removeprefix("// @iris "))
    if declaration != {"id": "probe.mark", "contributes": {"commands": ["probe.mark"]}}:
        raise ValueError("unsupported probe declaration")
    return declaration["id"]


def environment(home: Path) -> dict:
    env = {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "SystemRoot") if key in os.environ}
    env.update(HOME=str(home), TMP=str(home), TEMP=str(home), TMPDIR=str(home) + os.sep,
               XDG_CONFIG_HOME=str(home), XDG_CACHE_HOME=str(home),
               DENO_DIR=str(home / "cache"), DENO_NO_UPDATE_CHECK="1")
    return env


def sample(*, panel: bool, omit_label: bool = False):
    deno = shutil.which("deno")
    if not deno:
        raise RuntimeError("script fixtures need Deno with the transpile command")
    with tempfile.TemporaryDirectory(prefix="iris-js-") as temp:
        home = Path(temp).resolve()
        env = environment(home)
        offline = ["--no-config", "--no-lock", "--no-remote", "--no-npm"]
        if panel:
            jsx = (SAMPLES / "panel.jsx").read_text(encoding="utf-8")
            if omit_label:
                jsx = jsx.replace(' label="标记片段"', '')
            (home / "panel.jsx").write_text(jsx, encoding="utf-8")
            subprocess.run([deno, "transpile", *offline, "--source-map=none", "-o", "panel.js", "panel.jsx"],
                           env=env, cwd=home, check=True, timeout=10, capture_output=True)
            source = (home / "panel.js").read_text(encoding="utf-8")
            harness = """
const createElement = (control, props) => control(props)
const ui = { Button: props => ({ role: "button", ...props }) }
console.log(JSON.stringify(panel(ui)))
"""
        else:
            source = (SAMPLES / "command.js").read_text(encoding="utf-8")
            harness = """
const calls = []
await activate({ commands: { run: command => calls.push(command) } })
console.log(JSON.stringify(calls))
"""
        result = subprocess.run(
            [deno, "run", *offline, "--cached-only", "--no-prompt", "--deny-read", "--deny-write",
             "--deny-net", "--deny-env", "--deny-run", "--deny-sys", "--deny-ffi", "--deny-import", "-"],
            env=env, cwd=home, input=(source + "\n" + harness).encode(), capture_output=True, timeout=10,
            check=True,
        )
        return parse_evidence_json(result.stdout)


def activate(command: str, *, allowed: bool) -> str | None:
    if command != command_id() or not allowed:
        return None
    calls = sample(panel=False)
    if calls != ["bookmark.add"]:
        raise RuntimeError("expected one authorized command")
    return calls[0]


def jsx(*, omit_label=False) -> dict:
    return validate_panel(sample(panel=True, omit_label=omit_label))


def followups(delay):
    """Every new accepted press needs its own JS invocation, including after remount."""
    if delay is None:
        return [["keyboard", "activate probe.mark"],
                ["assistive", "denied", "restored", "retired AX rejected", "activate probe.mark"]]
    reason = "reply denied" if delay == "revoke" else "reply expired"
    return [[reason, *(["remounted"] if delay == "unmount" else []), "activate probe.mark"]]


def validate_native(status: int, output: str, diagnostics: str = "", *, scripted=False, delay=None) -> None:
    if status or "plugin-ui failed:" in diagnostics or "plugin-ui failed:" in output:
        raise RuntimeError(f"native panel probe failed (exit {status})")
    events = [line.removeprefix("plugin-ui: ") for line in output.splitlines() if line.startswith("plugin-ui: ")]
    expected = ["layout", "tab", "keyboard", "assistive", "denied", "restored", "retired AX rejected", "retired", "closed"]
    if delay is not None and (not scripted or delay not in DELAY_STEPS):
        raise RuntimeError("unexpected late reply test")
    if scripted:
        expected = ["layout", "tab", "activate probe.mark", *DELAY_STEPS.get(delay, [])]
        for checkpoint in followups(delay):
            expected.extend(checkpoint)
        expected.extend(["fresh" if delay else "retired", "closed"])
    if events != expected:
        raise RuntimeError(f"native window evidence missing, duplicated or out of sequence (exit {status})")


def expect_events(child, expected):
    """Wait for a fixed checkpoint. The window must still be waiting for our input."""
    started = time.monotonic()
    prefix = b""
    expected = [b"plugin-ui: " + step.encode() for step in expected]
    while len(prefix) < 8192:
        remaining = max(0, 10 - (time.monotonic() - started))
        if not select.select([child.stdout], [], [], remaining)[0]:
            break
        part = os.read(child.stdout.fileno(), 8192 - len(prefix))
        if not part:
            break
        prefix += part
        lines = prefix.split(b"\n")
        events = [s for s in lines[:-1] if s.startswith(b"plugin-ui: ")]
        if b"plugin-ui failed:" in prefix or events != expected[:len(events)]:
            raise RuntimeError("unexpected native panel events")
        if events == expected:
            if lines[-1] or child.poll() is not None or select.select([child.stdout], [], [], 0)[0]:
                raise RuntimeError("extra output or closed window at native checkpoint")
            return prefix
    raise RuntimeError("missing native panel checkpoint")


def request(child, entry, *, delay=None):
    """One bounded test request. Never pass code or ambient authority to the window."""
    if delay is not None and delay not in DELAY_STEPS:
        raise RuntimeError("unexpected late reply test")
    prefix = expect_events(child, ["layout", "tab", "activate " + entry])
    reply = activate(entry, allowed=True)
    if not reply:
        raise RuntimeError("missing script command")
    if delay is not None:
        # JS has run. Hold the real command here until the window changes state.
        child.stdin.write(b"!")
        child.stdin.flush()
        prefix += expect_events(child, DELAY_STEPS[delay])
    return prefix, reply.encode()


def commands(child, entry, *, delay=None):
    prefix, reply = request(child, entry, delay=delay)
    for checkpoint in followups(delay):
        child.stdin.write(reply + b"\n")
        child.stdin.flush()
        prefix += expect_events(child, checkpoint)
        command = activate(entry, allowed=True)
        if not command:
            raise RuntimeError("missing follow-up command")
        reply = command.encode()
    return prefix, reply + b"\n"


def native(binary: Path, panel: dict, entry=None, *, delay=None) -> None:
    button = panel["button"]
    with tempfile.TemporaryDirectory(prefix="iris-panel-") as temp:
        home = Path(temp).resolve()
        args = [binary, *panel["layout"], button["id"], button["label"], button["command"]]
        if entry:
            args.append(entry)
        if delay is not None:
            args.append(delay)
        with subprocess.Popen(args, cwd=home, env=environment(home), stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, stdin=subprocess.PIPE) as child:
            try:
                prefix, reply = commands(child, entry, delay=delay) if entry else (b"", b"")
                tail, _ = child.communicate(input=reply, timeout=15)
            finally:
                if child.poll() is None:
                    child.kill()
            output = (prefix + tail).decode("utf-8", errors="replace")
            for line in output.splitlines():
                if line.startswith(("plugin-ui: ", "plugin-ui failed: ")):
                    print(line)
            validate_native(child.returncode, output, scripted=entry is not None, delay=delay)


def run(binary: Path) -> None:
    if sys.platform != "darwin":
        raise RuntimeError("the native M0-6a window requires macOS and a visible desktop")
    binary = binary.resolve(strict=True)
    config = configuration()
    print("Configuration without a script worker")
    native(binary, config)
    command = command_id()
    if activate(command, allowed=False) is not None:
        raise RuntimeError("denied command started a script")
    print("Single-file header scanned and activation denied")
    panel = jsx()
    if panel != config:
        raise RuntimeError("compiled JSX and configuration differ")
    try:
        jsx(omit_label=True)
    except ValueError as exc:
        if "accessible name" not in str(exc):
            raise
    else:
        raise RuntimeError("unnamed button was accepted")
    print("Compiled JSX, missing name rejected")
    native(binary, panel, command)
    for delay in DELAY_STEPS:
        print(f"Withholding a key-triggered JS reply until {delay}")
        native(binary, panel, command, delay=delay)
    print("Verified config and JSX markers, JS on each accepted press and four rejected late replies")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Cargo example plugin_ui_probe with devtools")
    try:
        run(parser.parse_args().bin)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
