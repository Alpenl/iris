#!/usr/bin/env python3
"""Open the interactive kit preview in a disposable Iris devtools window.

    python3 -B scripts/preview-controls.py --bin target/debug/iris
"""

import argparse
import json
from pathlib import Path
import runpy
import sys
import tempfile
import time

PREFIX = "[iris/control] preview "


def open_preview(iris):
    deadline = time.monotonic() + iris.timeout
    command = "open"
    while time.monotonic() < deadline:
        iris.send(f"preview {command}")
        _, line = iris.wait_for(PREFIX)
        state = json.loads(line[len(PREFIX):])
        if not state.get("open"):
            raise RuntimeError("Preview requires an idle Iris window.")
        if state.get("ready"):
            return
        command = "state"
        time.sleep(0.04)
    raise TimeoutError("The controls did not appear in the preview window.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris debug or devtools binary")
    args = parser.parse_args()
    binary = args.bin.resolve(strict=True)
    harness = runpy.run_path(str(Path(__file__).resolve().with_name("plugin-ui-harness.py")))
    profile = tempfile.TemporaryDirectory(prefix="iris-control-preview-")
    with profile:
        (Path(profile.name) / "settings.conf").write_text(
            "privacy_mode = true\nauto_update = off\n", encoding="utf-8"
        )
        with harness["IrisHarnessSession"](binary, profile=profile) as iris:
            open_preview(iris)
            print(
                "控件预览已就绪。按 Esc 退出预览，或在终端按 Ctrl-C。\n"
                "Control preview ready. Press Esc to exit or Ctrl-C in this terminal.",
                flush=True,
            )
            while iris.proc.poll() is None:
                try:
                    iris.wait_for("[iris/control] preview-ended", timeout=1.0)
                    return
                except TimeoutError:
                    continue
                except RuntimeError:
                    if iris.proc.wait(timeout=1.0) == 0:
                        return
                    raise
            if iris.proc.returncode:
                raise RuntimeError(f"Iris exited with code {iris.proc.returncode}.")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
    except (OSError, RuntimeError, TimeoutError, ValueError) as exc:
        print(f"Control preview failed: {exc}", file=sys.stderr)
        sys.exit(1)
