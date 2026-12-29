"""Schedule the existing Iris devtools window drivers. No implicit desktop sessions."""
import re


VIDEO = "Verified macOS synthetic H.264 window and cleanup"
SHUTDOWN = "iris-probe: shutdown finished"
# All four runs print the same final verdict. Identify them by the actual
# outputs and injected events rather than crediting one run four times.
VIDEO_MODES = {
    "--require-surface": [("output iosurface", "output iosurface")],
    "--require-software": [("output software", "output software")],
    "--simulate-surface-loss": [("output iosurface", "injected surface loss", "output software")],
    "--simulate-release-error": [
        (backend, "injected release failure", backend, "AX release pending")
        for backend in ("output iosurface", "output software")
    ],
}


def failure(driver: str, status: int, diagnostics: str) -> str:
    """Never print arbitrary subprocess text, paths or UI labels in a failure."""
    message = f"{driver} exited with status {status}"
    if driver != "profile_uia":
        return message
    stage = re.fullmatch(r"(save|private|resume) UIA failed \(UIA "
                         r"(window|resume|foreground|palette-search|profile-dialog|"
                         r"query-results|plugin-inventory|shutdown) line ([1-9][0-9]{0,3}) "
                         r"[A-Za-z]{1,60}\)", diagnostics.strip())
    if not stage:
        return message
    return f"{message} ({stage[1]}, {stage[2]}, line {stage[3]})"


def probes(session: str, weston: bool):
    """Use the same display for single-window input and independent playback."""
    display = ["--session", session]
    if weston:
        display.append("--weston")
    if session == "macos":
        for flag in VIDEO_MODES:
            yield "video", [flag], (VIDEO,)
        yield "photo_window", [], ("Verified composited photo samples, GPUI input, native AX controls and cleanup",)
    else:
        yield "native_window", display, (f"Verified {session} window, decoded frames, keyboard and cleanup",)
    yield "native_window", [*display, "--two-windows"], (
        f"Verified {session} independent playback, focus, single-window closure and quit",)
    if session == "windows":
        yield "windows_uia", ["--m2"], (
            "Verified Windows UIA controls, focus, text, playback, retired nodes and cleanup",
            "Verified M2 Tab order, audio controls, queue shortcuts and chapter navigation")
        yield "profile_uia", [], ("Verified Windows UIA command and plugin panels, private isolation and automatic resume",)
        yield "gallery_uia", [], ("Verified Windows gallery UIA selection, filmstrip, zoom, stale controls and missing-file recovery",)
        yield "feedback_uia", [], ("Verified Windows UIA local feedback, peer drafts, private isolation and deletion after restart",)


def verify(driver: str, options: list[str], expected: tuple[str, ...], output: str, diagnostics: str) -> list[str]:
    """The driver checks the sample sequence. Require its own completion after app shutdown."""
    if ("iris-probe:" in diagnostics or "Verified " in diagnostics
            or any(tag in stream for stream in (output, diagnostics)
                   for tag in ("iris-probe failed:", "iris-next-dev:", "panicked at"))):
        raise RuntimeError(f"{driver} reported an error or unexpected diagnostics")
    if not output.endswith("\n"):
        raise RuntimeError(f"missing or truncated {driver} completion")
    lines = output.splitlines()
    records = lines[:-len(expected)]
    markers = lines[-len(expected):]
    if driver.endswith("_uia"):
        # UIA drivers check the child PID and close before printing only the verdict.
        if records:
            raise RuntimeError(f"unexpected {driver} output")
    elif (not records or records[-1] != SHUTDOWN or records.count(SHUTDOWN) != 1
          or any(not line.startswith("iris-probe: ") for line in records)):
        raise RuntimeError(f"{driver} needs exactly one final window shutdown")
    evidence = []
    if driver == "native_window":
        session = options[options.index("--session") + 1]
        devices = ("native",) if session == "macos" else ("hardware", "software")
        backends = [line for line in records if line.startswith("iris-probe: backend ")]
        if backends != records[:1] or records[0] not in {f"iris-probe: backend {session} {d}" for d in devices}:
            raise RuntimeError(f"missing or incorrect backend for {session}")
        last = "quit both windows" if "--two-windows" in options else "resumed once"
        if records[-2:-1] != [f"iris-probe: {last}"]:
            raise RuntimeError(f"missing final playback action for {session}")
        evidence.extend(backends)
    if driver == "photo_window" and not records[0].startswith("iris-probe: photo single "):
        raise RuntimeError("missing macOS photo sample")
    if driver == "video":
        events = tuple(line.removeprefix("iris-probe: ") for line in records
                       if line.startswith(("iris-probe: output ", "iris-probe: injected ", "iris-probe: AX release ")))
        if events not in VIDEO_MODES[options[0]]:
            raise RuntimeError(f"missing or incorrect video markers for {options[0]}")
        evidence.extend(f"iris-probe: {event}" for event in events)
        if len(markers) != 1 or not re.fullmatch(re.escape(VIDEO) + r" in [0-9]+\.[0-9]{2}s", markers[0]):
            raise RuntimeError("missing macOS video completion")
    elif tuple(markers) != expected:
        raise RuntimeError(f"missing or incorrect {driver} completion")
    if records:
        evidence.append(SHUTDOWN)
    return evidence + markers
