"""Bind the host's runtime smoke result to the official plugins in this checkout."""
import json
from pathlib import Path
import re

INDEX = Path(__file__).resolve().parents[2] / "Resources/Plugins/index.json"


def _digests(rows, name_field: str) -> dict[str, str]:
    if not isinstance(rows, list) or len(rows) != 2:
        raise RuntimeError("Expected both official plugins exactly once")
    digests = {}
    for row in rows:
        if not isinstance(row, dict) or row.get(name_field) not in ("iris.guides", "iris.webdav"):
            raise RuntimeError("Invalid official plugin identity")
        name = row[name_field]
        digest = row.get("content_sha256")
        if name in digests or not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
            raise RuntimeError(f"Duplicate plugin or invalid content_sha256 for {name}")
        digests[name] = digest
    return digests


def verify_runtime_receipt(receipt: dict) -> None:
    if (not isinstance(receipt, dict) or receipt.get("status") != "ok"
            or receipt.get("protocol") != 2 or receipt.get("abi") != 2):
        raise RuntimeError("Plugin runtime smoke test failed or reported the wrong protocol or ABI")
    # A stale executable can pass its own embedded checks and still ship old Wasm.
    index = json.loads(INDEX.read_text(encoding="utf-8"))
    expected = _digests(index["packages"], "id")
    actual = _digests(receipt.get("plugins"), "plugin")
    for name, digest in expected.items():
        if actual[name] != digest:
            raise RuntimeError(f"{name} runtime content_sha256 differs from Resources/Plugins/index.json")
