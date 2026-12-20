#!/usr/bin/env python3
"""Generate deterministic latest.json client auto-update manifest from verified release assets."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import sys

sys.dont_write_bytecode = True

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
CLIENT_BINARY_SUFFIXES = (".zip", "-setup.exe", ".dmg")


def is_client_binary_asset(name: str) -> bool:
    if not name.startswith("Iris-") or name.endswith(".build-manifest.json") or name.endswith(".delta.zip"):
        return False
    return any(name.endswith(suffix) for suffix in CLIENT_BINARY_SUFFIXES)


def is_safe_release_filename(name: str) -> bool:
    """Accept only a plain archive basename, never a path supplied by release metadata."""
    return (
        bool(name)
        and name not in {".", ".."}
        and all(char.isascii() and (char.isalnum() or char in "._-+") for char in name)
    )


def is_safe_repository_slug(repo: str) -> bool:
    """Accept the owner/repo form used in GitHub release URLs."""
    parts = repo.split("/")
    return (
        len(parts) == 2
        and all(
            part
            and len(part) <= 100
            and all(char.isascii() and (char.isalnum() or char in "._-") for char in part)
            for part in parts
        )
    )


def _sha256_file(path: Path) -> str:
    with path.open("rb") as fh:
        return hashlib.file_digest(fh, "sha256").hexdigest()


def _hash_paths(paths: list[Path]) -> dict[Path, str]:
    unique = list(dict.fromkeys(paths))
    if len(unique) <= 1:
        return {p: _sha256_file(p) for p in unique}
    workers = min(8, len(unique), max(1, os.cpu_count() or 4))
    with ThreadPoolExecutor(max_workers=workers) as pool:
        return dict(zip(unique, pool.map(_sha256_file, unique)))


def build_latest_manifest(
    assets_dir: Path,
    sums_file: Path,
    repo: str,
    version: str,
    notes: str = "",
    deltas: list[dict] | None = None,
) -> dict:
    clean_ver = version.strip().removeprefix("v")
    if not SEMVER_RE.fullmatch(clean_ver):
        raise ValueError(f"Invalid stable semantic version: {version!r}")
    clean_repo = repo.strip().strip("/")
    if not is_safe_repository_slug(clean_repo):
        raise ValueError(f"Invalid GitHub repository slug: {repo!r}")

    expected_assets = {
        f"Iris-{clean_ver}-macos-arm64.dmg",
        f"Iris-{clean_ver}-macos-arm64.zip",
        f"Iris-{clean_ver}-macos-x86_64.dmg",
        f"Iris-{clean_ver}-macos-x86_64.zip",
        f"Iris-{clean_ver}-windows-x86_64-setup.exe",
        f"Iris-{clean_ver}-windows-x86_64.zip",
    }

    tag = f"v{clean_ver}"
    seen = set()
    all_sums: dict[str, str] = {}
    pending_assets: list[tuple[str, str, Path]] = []

    for raw_line in sums_file.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) != 2:
            raise ValueError(f"Malformed SHA256SUMS entry: {raw_line!r}")
        digest = parts[0].strip().lower()
        filename = parts[1].strip().lstrip("*")
        if not HEX64_RE.fullmatch(digest):
            raise ValueError(f"Malformed SHA-256 digest in {sums_file}: {digest!r}")
        if not is_safe_release_filename(filename):
            raise ValueError(f"Unsafe release asset filename: {filename!r}")
        if filename in all_sums:
            raise ValueError(f"Duplicate SHA256SUMS entry: {filename!r}")
        all_sums[filename] = digest
        if not is_client_binary_asset(filename) or filename in seen:
            continue
        if filename not in expected_assets:
            raise ValueError(
                f"Release asset filename does not match version {clean_ver}: {filename!r}"
            )
        file_path = assets_dir / filename
        if not file_path.is_file():
            raise FileNotFoundError(f"Listed release binary missing on disk: {file_path}")
        seen.add(filename)
        pending_assets.append((filename, digest, file_path))

    if not pending_assets:
        raise ValueError("No client binary packages (.zip / -setup.exe / .dmg) found for latest.json")

    pending_deltas: list[tuple[dict, str, str, str, str, str, Path]] = []
    if deltas:
        seen_deltas = set()
        for item in deltas:
            name = str(item["name"])
            if (not name.startswith("Iris-") or not name.endswith(".delta.zip")
                    or not is_safe_release_filename(name) or name in seen_deltas):
                raise ValueError(f"Invalid or duplicate delta filename: {name!r}")
            from_ver = str(item["from_version"]).strip().removeprefix("v")
            if not SEMVER_RE.fullmatch(from_ver):
                raise ValueError(f"Invalid delta from_version: {from_ver!r}")
            platform = str(item["platform"])
            target_kind = str(item["target_kind"])
            if target_kind not in ("mac_app_zip", "windows_dir"):
                raise ValueError(f"Invalid delta target_kind: {target_kind!r}")
            tree_sha = str(item["target_tree_sha256"]).strip().lower()
            if not HEX64_RE.fullmatch(tree_sha):
                raise ValueError(f"Invalid delta target_tree_sha256 for {name}: {tree_sha!r}")
            file_path = assets_dir / name
            if not file_path.is_file():
                raise FileNotFoundError(f"Delta archive missing on disk: {file_path}")
            seen_deltas.add(name)
            pending_deltas.append((item, name, from_ver, platform, target_kind, tree_sha, file_path))

    digests = _hash_paths(
        [file_path for _, _, file_path in pending_assets]
        + [file_path for _, _, _, _, _, _, file_path in pending_deltas]
    )

    assets = []
    for filename, digest, file_path in pending_assets:
        actual = digests[file_path]
        if actual != digest:
            raise ValueError(f"SHA-256 mismatch for {filename}: expected {digest}, got {actual}")
        assets.append(
            {
                "name": filename,
                "url": f"https://github.com/{clean_repo}/releases/download/{tag}/{filename}",
                "sha256": digest,
                "size": file_path.stat().st_size,
            }
        )
    assets.sort(key=lambda item: item["name"])

    verified_deltas = []
    for item, name, from_ver, platform, target_kind, tree_sha, file_path in pending_deltas:
        actual = digests[file_path]
        declared_sha = str(item["sha256"]).strip().lower()
        if actual != declared_sha or all_sums.get(name) != actual:
            raise ValueError(f"Delta SHA-256 mismatch for {name}")
        actual_size = file_path.stat().st_size
        if actual_size <= 0 or actual_size != int(item["size"]):
            raise ValueError(f"Delta size mismatch for {name}")
        entry = {
            "from_version": from_ver,
            "platform": platform,
            "target_kind": target_kind,
            "inno_compatible": bool(item.get("inno_compatible", False)),
            "name": name,
            "url": f"https://github.com/{clean_repo}/releases/download/{tag}/{name}",
            "sha256": actual,
            "size": actual_size,
            "target_tree_sha256": tree_sha,
        }
        if item.get("full_size") is not None:
            entry["full_size"] = int(item["full_size"])
        verified_deltas.append(entry)
    verified_deltas.sort(key=lambda item: item["name"])

    doc = {
        "schema": 1,
        "version": clean_ver,
        "tag": tag,
        "html_url": f"https://github.com/{clean_repo}/releases/tag/{tag}",
        "notes": notes.strip(),
        "assets": assets,
    }
    if verified_deltas:
        doc["deltas"] = verified_deltas
    return doc


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets-dir", type=Path, required=True)
    parser.add_argument("--sums-file", type=Path, required=True)
    parser.add_argument("--repo", required=True, help="GitHub owner/repo slug")
    parser.add_argument("--version", required=True, help="Release version X.Y.Z")
    parser.add_argument("--notes-file", type=Path, default=None)
    parser.add_argument("--deltas-file", type=Path, default=None)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    notes = args.notes_file.read_text(encoding="utf-8") if args.notes_file else ""
    deltas = json.loads(args.deltas_file.read_text(encoding="utf-8")) if args.deltas_file else None
    doc = build_latest_manifest(
        assets_dir=args.assets_dir.resolve(),
        sums_file=args.sums_file.resolve(),
        repo=args.repo,
        version=args.version,
        notes=notes,
        deltas=deltas,
    )
    args.output.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
