#!/usr/bin/env python3
"""Generate deterministic latest.json client auto-update manifest from verified release assets."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

sys.dont_write_bytecode = True

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
CLIENT_BINARY_SUFFIXES = (".zip", "-setup.exe", ".dmg")


def is_client_binary_asset(name: str) -> bool:
    if not name.startswith("Iris-") or name.endswith(".build-manifest.json"):
        return False
    return any(name.endswith(suffix) for suffix in CLIENT_BINARY_SUFFIXES)


def build_latest_manifest(
    assets_dir: Path,
    sums_file: Path,
    repo: str,
    version: str,
    notes: str = "",
) -> dict:
    clean_ver = version.strip().removeprefix("v")
    if not SEMVER_RE.fullmatch(clean_ver):
        raise ValueError(f"Invalid stable semantic version: {version!r}")
    clean_repo = repo.strip().strip("/")
    if clean_repo.count("/") != 1:
        raise ValueError(f"Invalid GitHub repository slug: {repo!r}")

    tag = f"v{clean_ver}"
    assets = []
    seen = set()

    for raw_line in sums_file.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) < 2:
            continue
        digest = parts[0].strip().lower()
        filename = parts[1].strip().lstrip("*")
        if not HEX64_RE.fullmatch(digest):
            raise ValueError(f"Malformed SHA-256 digest in {sums_file}: {digest!r}")
        if not is_client_binary_asset(filename) or filename in seen:
            continue
        file_path = assets_dir / filename
        if not file_path.is_file():
            raise FileNotFoundError(f"Listed release binary missing on disk: {file_path}")
        with file_path.open("rb") as fh:
            actual = hashlib.file_digest(fh, "sha256").hexdigest()
        if actual != digest:
            raise ValueError(f"SHA-256 mismatch for {filename}: expected {digest}, got {actual}")
        seen.add(filename)
        assets.append(
            {
                "name": filename,
                "url": f"https://github.com/{clean_repo}/releases/download/{tag}/{filename}",
                "sha256": digest,
                "size": file_path.stat().st_size,
            }
        )

    if not assets:
        raise ValueError("No client binary packages (.zip / -setup.exe / .dmg) found for latest.json")

    assets.sort(key=lambda item: item["name"])
    return {
        "schema": 1,
        "version": clean_ver,
        "tag": tag,
        "html_url": f"https://github.com/{clean_repo}/releases/tag/{tag}",
        "notes": notes.strip(),
        "assets": assets,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets-dir", type=Path, required=True)
    parser.add_argument("--sums-file", type=Path, required=True)
    parser.add_argument("--repo", required=True, help="GitHub owner/repo slug")
    parser.add_argument("--version", required=True, help="Release version X.Y.Z")
    parser.add_argument("--notes-file", type=Path, default=None)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    notes = args.notes_file.read_text(encoding="utf-8") if args.notes_file else ""
    doc = build_latest_manifest(
        assets_dir=args.assets_dir.resolve(),
        sums_file=args.sums_file.resolve(),
        repo=args.repo,
        version=args.version,
        notes=notes,
    )
    args.output.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
