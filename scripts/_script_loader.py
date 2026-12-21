"""Shared loader for hyphenated CLI scripts under `scripts/`."""

from __future__ import annotations

from pathlib import Path
import runpy
import sys
from typing import Any

SCRIPTS_DIR = Path(__file__).resolve().parent


def load_script(name: str) -> dict[str, Any]:
    """Execute a script under ``scripts/`` via ``runpy.run_path`` with ``scripts/`` on ``sys.path``."""
    scripts_str = str(SCRIPTS_DIR)
    inserted = False
    if not sys.path or sys.path[0] != scripts_str:
        sys.path.insert(0, scripts_str)
        inserted = True
    try:
        return runpy.run_path(str(SCRIPTS_DIR / name))
    finally:
        if inserted and sys.path and sys.path[0] == scripts_str:
            sys.path.pop(0)
