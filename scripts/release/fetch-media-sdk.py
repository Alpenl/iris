#!/usr/bin/env python3
"""Fetch, verify, and generate pinned prebuilt LGPL media SDK lock manifests.

Allows normal Iris releases and CI jobs to reuse checksum-pinned prebuilt
`media-sdk-<target>.tar.gz` archives instead of recompiling 20 C/C++ upstream
sources on every release, while automatically falling back to a clean source
build whenever `sources.lock.json` or `build-media.py` changes.
The explicit consume-candidate and consume-pinned commands are strictly offline.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import copy
import hashlib
import http.client
import json
import os
from pathlib import Path, PurePosixPath
import re
import runpy
import shutil
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[2]
PREBUILT_LOCK = ROOT / "scripts/release/media-sdk-prebuilt.lock.json"
SOURCES_LOCK = ROOT / "scripts/release/sources.lock.json"
BUILD_MEDIA = ROOT / "scripts/release/build-media.py"
TARGETS = ("macos-arm64", "macos-x86_64", "windows-x86_64")
TRUSTED_REDIRECT_HOSTS = frozenset({
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
})
MAX_ARCHIVE_BYTES = 1024 * 1024 * 1024
DOWNLOAD_ATTEMPTS = 3
DOWNLOAD_RETRY_SECONDS = 10
RELEASE_TAG_RE = re.compile(r"^media-sdk-v[0-9A-Za-z._-]+$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
TOP_KEYS = frozenset({"schema", "release_tag", "sources_lock_sha256", "build_media_sha256", "targets"})
TARGET_KEYS = frozenset({"url", "sha256"})


def normalized_sha256(path: Path) -> str:
    data = path.read_bytes().replace(b"\r\n", b"\n")
    return hashlib.sha256(data).hexdigest()


def file_sha256(path: Path) -> str:
    with path.open("rb") as fh:
        return hashlib.file_digest(fh, "sha256").hexdigest()


def trusted_https_url(value: str, *, allow_redirect_hosts: bool = False) -> urllib.parse.SplitResult:
    if not isinstance(value, str) or not value:
        raise RuntimeError(f"Expected non-empty HTTPS URL, got {value!r}")
    url = urllib.parse.urlsplit(value)
    host = (url.hostname or "").lower()
    allowed_hosts = TRUSTED_REDIRECT_HOSTS if allow_redirect_hosts else frozenset({"github.com"})
    if (
        url.scheme != "https"
        or host not in allowed_hosts
        or url.username is not None
        or url.password is not None
        or url.fragment
    ):
        raise RuntimeError(f"Untrusted or non-HTTPS media SDK URL: {value!r}")
    return url


def validate_prebuilt_lock(lock: dict) -> None:
    if not isinstance(lock, dict):
        raise RuntimeError("Prebuilt media SDK lock must be a JSON object")
    unknown_top = set(lock.keys()) - TOP_KEYS
    missing_top = TOP_KEYS - set(lock.keys())
    if unknown_top or missing_top:
        raise RuntimeError(
            f"Prebuilt media SDK lock keys mismatch (unknown={sorted(unknown_top)}, missing={sorted(missing_top)})"
        )
    if lock["schema"] != 1:
        raise RuntimeError(f"Unsupported prebuilt media SDK lock schema: {lock['schema']!r}")
    targets = lock["targets"]
    if not isinstance(targets, dict):
        raise RuntimeError("Prebuilt media SDK lock `targets` must be an object")
    unknown_targets = set(targets.keys()) - set(TARGETS)
    if unknown_targets:
        raise RuntimeError(f"Unknown prebuilt media SDK targets: {sorted(unknown_targets)}")

    tag = lock["release_tag"]
    sources_hash = lock["sources_lock_sha256"]
    build_hash = lock["build_media_sha256"]
    if not targets:
        if tag != "" and not RELEASE_TAG_RE.fullmatch(str(tag)):
            raise RuntimeError(f"Invalid prebuilt media SDK release_tag: {tag!r}")
        for field_name, val in (("sources_lock_sha256", sources_hash), ("build_media_sha256", build_hash)):
            if val != "" and not SHA256_RE.fullmatch(str(val)):
                raise RuntimeError(f"Invalid {field_name}: {val!r}")
        return

    if not isinstance(tag, str) or not RELEASE_TAG_RE.fullmatch(tag):
        raise RuntimeError(f"Invalid prebuilt media SDK release_tag: {tag!r}")
    for field_name, val in (("sources_lock_sha256", sources_hash), ("build_media_sha256", build_hash)):
        if not isinstance(val, str) or not SHA256_RE.fullmatch(val):
            raise RuntimeError(f"Invalid {field_name}: {val!r}")

    for target, pin in targets.items():
        if not isinstance(pin, dict) or set(pin.keys()) != TARGET_KEYS:
            raise RuntimeError(f"Invalid prebuilt target pin for {target}")
        if not isinstance(pin["sha256"], str) or not SHA256_RE.fullmatch(pin["sha256"]):
            raise RuntimeError(f"Invalid SHA-256 digest for prebuilt target {target}")
        url = trusted_https_url(pin["url"], allow_redirect_hosts=False)
        expected_suffix = f"/releases/download/{tag}/media-sdk-{target}.tar.gz"
        if not url.path.endswith(expected_suffix) or url.query:
            raise RuntimeError(
                f"Prebuilt URL for {target} must end with {expected_suffix!r}: {pin['url']!r}"
            )


def freshness_reason(
    lock: dict,
    target: str,
    *,
    sources_lock: Path = SOURCES_LOCK,
    build_media: Path = BUILD_MEDIA,
) -> str | None:
    """Return `None` when `lock` has a valid, fresh pin for `target`; else a human-readable miss reason."""
    validate_prebuilt_lock(lock)
    if target not in TARGETS:
        raise RuntimeError(f"Unsupported media SDK target: {target!r}")
    if target not in lock["targets"]:
        return f"no prebuilt pin configured for {target}"
    cur_sources = normalized_sha256(sources_lock)
    if lock["sources_lock_sha256"] != cur_sources:
        return (
            f"sources.lock.json changed (locked {lock['sources_lock_sha256'][:12]} "
            f"!= current {cur_sources[:12]})"
        )
    cur_build = normalized_sha256(build_media)
    if lock["build_media_sha256"] != cur_build:
        return (
            f"build-media.py changed (locked {lock['build_media_sha256'][:12]} "
            f"!= current {cur_build[:12]})"
        )
    return None


class _TrustedHttpsRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        trusted_https_url(newurl, allow_redirect_hosts=True)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _is_transient_error(exc: BaseException) -> bool:
    if isinstance(exc, urllib.error.HTTPError):
        return exc.code in (408, 429) or exc.code >= 500
    return isinstance(exc, (urllib.error.URLError, http.client.HTTPException, ConnectionError, TimeoutError))


def _download_verified(url: str, expected_sha256: str, destination: Path) -> None:
    trusted_https_url(url, allow_redirect_hosts=False)
    destination.parent.mkdir(parents=True, exist_ok=True)
    partial = destination.with_suffix(destination.suffix + ".part")
    opener = urllib.request.build_opener(_TrustedHttpsRedirect())

    for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
        partial.unlink(missing_ok=True)
        try:
            hasher = hashlib.sha256()
            size = 0
            request = urllib.request.Request(url, headers={"User-Agent": "iris-media-sdk-fetch"})
            with opener.open(request, timeout=180) as response, partial.open("wb") as out:
                while chunk := response.read(1 << 20):
                    size += len(chunk)
                    if size > MAX_ARCHIVE_BYTES:
                        raise RuntimeError(f"Prebuilt media SDK exceeds {MAX_ARCHIVE_BYTES} bytes limit")
                    hasher.update(chunk)
                    out.write(chunk)
            actual = hasher.hexdigest()
            if actual != expected_sha256:
                raise RuntimeError(
                    f"Prebuilt media SDK SHA-256 mismatch for {url}: got {actual}, expected {expected_sha256}"
                )
            partial.replace(destination)
            return
        except BaseException as exc:
            partial.unlink(missing_ok=True)
            if attempt == DOWNLOAD_ATTEMPTS or not _is_transient_error(exc):
                raise
            delay = DOWNLOAD_RETRY_SECONDS * attempt
            print(
                f"Prebuilt media SDK download attempt {attempt}/{DOWNLOAD_ATTEMPTS} failed: {exc}; "
                f"retrying in {delay}s",
                file=sys.stderr,
                flush=True,
            )
            time.sleep(delay)


def _normalize_member_name(member_name: str) -> str:
    normalized = member_name.replace("\\", "/")
    while normalized.startswith("./"):
        normalized = normalized[2:]
    return normalized


WINDOWS_RUNTIME_FILES = frozenset({
    "media-sdk/prefix/lib/mpv.lib",
    "media-sdk/compliance/build-manifest.json",
})


def _is_test_runtime_member(member_name: str) -> bool:
    normalized = _normalize_member_name(member_name)
    parts = PurePosixPath(normalized).parts
    if not parts or parts[0] == "/" or ".." in parts:
        raise RuntimeError(f"Unsafe tar member path in prebuilt media SDK: {member_name!r}")
    return (parts[:3] in (("media-sdk", "prefix", "bin"), ("media-sdk", "prefix", "include"))
            or normalized in WINDOWS_RUNTIME_FILES)


def repack_test_runtime(full_archive: Path, output_archive: Path) -> None:
    """Keep Windows runtime binaries, thumbnail build headers, the import library and SDK checksums."""
    output_archive.parent.mkdir(parents=True, exist_ok=True)
    missing = set(WINDOWS_RUNTIME_FILES)
    try:
        with (
            tarfile.open(os.fspath(full_archive), "r|gz") as src,
            tarfile.open(os.fspath(output_archive), "w|gz", compresslevel=6) as dst,
        ):
            for member in src:
                if not _is_test_runtime_member(member.name):
                    continue
                if member.issym() or member.islnk():
                    raise RuntimeError(f"Unexpected symlink in Windows test runtime: {member.name!r}")
                normalized = _normalize_member_name(member.name)
                if normalized in WINDOWS_RUNTIME_FILES:
                    if not member.isfile() or normalized not in missing:
                        raise RuntimeError(f"Invalid or duplicate Windows runtime file: {normalized}")
                    missing.remove(normalized)
                info = copy.copy(member)
                info.name = normalized
                fileobj = src.extractfile(member) if member.isfile() else None
                dst.addfile(info, fileobj)
        if missing:
            raise RuntimeError(
                f"Prebuilt media SDK {full_archive} missing expected Windows test runtime files: {sorted(missing)}"
            )
    except BaseException:
        output_archive.unlink(missing_ok=True)
        raise


def _write_github_output(github_output: Path | None, reused: bool) -> None:
    if github_output is None:
        return
    with github_output.open("a", encoding="utf-8", newline="\n") as fh:
        fh.write(f"reused={'true' if reused else 'false'}\n")


def fetch_prebuilt(
    target: str,
    output: Path,
    *,
    lock_path: Path = PREBUILT_LOCK,
    sources_lock: Path = SOURCES_LOCK,
    build_media: Path = BUILD_MEDIA,
    test_runtime_only: bool = False,
    github_output: Path | None = None,
) -> bool:
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    reason = freshness_reason(lock, target, sources_lock=sources_lock, build_media=build_media)
    if reason is not None:
        print(f"Prebuilt media SDK not reused for {target}: {reason}; falling back to source build.", flush=True)
        _write_github_output(github_output, False)
        return False

    pin = lock["targets"][target]
    print(f"Reusing pinned prebuilt media SDK {lock['release_tag']} for {target} ({pin['sha256'][:12]}...)", flush=True)
    if test_runtime_only:
        with tempfile.TemporaryDirectory() as tmp:
            full = Path(tmp) / f"media-sdk-{target}.tar.gz"
            _download_verified(pin["url"], pin["sha256"], full)
            repack_test_runtime(full, output)
    else:
        _download_verified(pin["url"], pin["sha256"], output)
    _write_github_output(github_output, True)
    return True


def verify_candidate_archives(lock: dict, assets_dir: Path) -> None:
    """Check the bytes from a read-only build without following future publication URLs."""
    validate_prebuilt_lock(lock)
    for target in TARGETS:
        archive = assets_dir / f"media-sdk-{target}.tar.gz"
        pin = lock["targets"].get(target)
        if (not pin or archive.is_symlink() or not archive.is_file()
                or not 0 < archive.stat().st_size <= MAX_ARCHIVE_BYTES
                or file_sha256(archive) != pin["sha256"]):
            raise RuntimeError(f"Missing or inconsistent candidate SDK archive for {target}")


def _extract_build_inputs(archive: Path, destination: Path, *, packaging=False) -> None:
    """Keep compliance files in the original for build-only jobs and include them for packaging."""
    evidence = {"media-sdk/compliance/build-manifest.json", "media-sdk/compliance/sources.lock.json"}
    required = evidence | {"media-sdk/compliance/corresponding-source.tar.gz", "media-sdk/compliance/NOTICES.txt"}
    if packaging:
        evidence = required.copy()
    seen = set()
    total = 0

    def select(member, root):
        nonlocal total
        name = member.name
        parts = PurePosixPath(name).parts
        total += member.size
        if (parts[:1] != ("media-sdk",) or ".." in parts or "\\" in name or ":" in name
                or name != "/".join(parts) or name in seen or total > MAX_ARCHIVE_BYTES
                or len(seen) >= 100_000):
            raise RuntimeError(f"Unsafe, duplicate or oversized archive entry: {name}")
        seen.add(name)
        if name in required:
            if not member.isfile() or member.size == 0:
                raise RuntimeError(f"Invalid archive evidence: {name}")
            required.remove(name)
        # Let tarfile create parent directories. Directory attributes trigger a second filter call.
        license_file = packaging and name.startswith("media-sdk/compliance/licenses/")
        if member.isdir() or (not name.startswith("media-sdk/prefix/") and name not in evidence and not license_file):
            return None
        # macOS links library aliases to versioned files in the same directory.
        if member.issym():
            if (not name.startswith("media-sdk/prefix/lib/") or "/" in member.linkname
                    or "\\" in member.linkname or ":" in member.linkname or member.linkname in ("", ".", "..")):
                raise RuntimeError(f"Unsafe archive link: {name}")
        elif not member.isfile():
            raise RuntimeError(f"Unsupported archive entry: {name}")
        return tarfile.data_filter(member, root)

    with tarfile.open(archive, "r:gz") as tar:
        tar.extractall(destination, filter=select)
    if required:
        raise RuntimeError(f"Missing archive evidence: {sorted(required)}")


def _verify_build_inputs(directory: Path, target: str) -> None:
    compliance = directory / "compliance"
    manifest = json.loads((compliance / "build-manifest.json").read_bytes())
    if not isinstance(manifest, dict) or manifest.get("schema") != 1 or manifest.get("target") != target:
        raise RuntimeError(f"Wrong build-manifest schema or target for {target}")
    windows = target == "windows-x86_64"
    lock = json.loads(SOURCES_LOCK.read_bytes())
    # Match the target-specific source set selected by build-media.py.
    windows_only = {"shaderc", "spirv-cross", "spirv-headers", "spirv-tools",
                    "glslang", "llvm-mingw", "mingw-w64", "llvm-runtime"}
    sources = {k: v for k, v in lock["sources"].items() if windows or k not in windows_only}
    if (json.loads((compliance / "sources.lock.json").read_bytes()) != lock
            or manifest.get("source_date_epoch") != lock["source_date_epoch"]
            or manifest.get("sources") != sources):
        raise RuntimeError(f"Candidate SDK sources differ from the current recipe for {target}")
    if (manifest.get("ffmpeg") != {"gpl": False, "version3": False, "nonfree": False,
                                  "chromaprint": False, "shared": True}
            or manifest.get("mpv") != {"gpl": False, "libmpv": True, "cplayer": False, "d3d11": windows}):
        raise RuntimeError("Candidate SDK license or platform configuration mismatch")
    prefix = directory / "prefix"
    files = {}
    for path in prefix.rglob("*"):
        if path.is_symlink() and not path.is_file():
            raise RuntimeError(f"Invalid archive link: {path.name}")
        if path.is_file():
            files[path.relative_to(prefix).as_posix()] = file_sha256(path)
    if (files != manifest.get("files") or "include/mpv/client.h" not in files
            or (windows and "lib/mpv.lib" not in files)):
        raise RuntimeError(f"Candidate SDK files differ from the build-manifest or are incomplete for {target}")

    libraries = list(prefix.glob("bin/*mpv*.dll" if windows else "lib/libmpv.dylib"))
    if len(libraries) != 1:
        raise RuntimeError(f"Expected one libmpv for {target}")
    # Inspect the pinned recipe's thin library header without loading any candidate code.
    with libraries[0].open("rb") as library:
        if windows:
            header = library.read(64)
            library.seek(int.from_bytes(header[60:64], "little"))
            matches = len(header) == 64 and header.startswith(b"MZ") and library.read(6) == b"PE\0\0\x64\x86"
        else:
            cpu = 12 if target == "macos-arm64" else 7
            matches = library.read(8) == b"\xcf\xfa\xed\xfe" + bytes([cpu, 0, 0, 1])
        if not matches:
            raise RuntimeError(f"Wrong libmpv architecture for {target}")


def consume_pinned(archive: Path, target: str, output: Path) -> None:
    """Stage only a published SDK pinned by this checkout, including its distribution materials."""
    if archive.is_symlink() or not archive.is_file() or archive.stat().st_size > MAX_ARCHIVE_BYTES:
        raise RuntimeError("Expected a bounded local SDK archive")
    if output.exists() or output.is_symlink():
        raise RuntimeError("Use a fresh directory for the verified SDK")
    lock = json.loads(PREBUILT_LOCK.read_bytes())
    reason = freshness_reason(lock, target)
    if reason:
        raise RuntimeError(f"Stale prebuilt SDK for {target}: {reason}")
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        # Hash and extract the same private copy. The supplied path can be a shared cache.
        snapshot = Path(work) / "input.tar.gz"
        shutil.copyfile(archive, snapshot)
        if file_sha256(snapshot) != lock["targets"][target]["sha256"]:
            raise RuntimeError(f"Prebuilt archive does not match the pin for {target}")
        _extract_build_inputs(snapshot, Path(work), packaging=True)
        staged = Path(work) / "media-sdk"
        _verify_build_inputs(staged, target)
        staged.rename(output)


def consume_candidate(candidate: Path, digest: str, target: str, output: Path) -> None:
    """Consume the read-only candidate job's exact artifact without touching published SDK caches."""
    if candidate.is_symlink() or not candidate.is_dir():
        raise RuntimeError("Expected a local candidate directory")
    if (output.is_symlink() or output.exists() or output.resolve().is_relative_to(candidate.resolve())
            or output.name.casefold().endswith(".tar.gz")):
        raise RuntimeError("Use a fresh SDK directory outside the candidate and archive caches")
    assets = candidate / "media-sdk-release"
    lock_path = assets / PREBUILT_LOCK.name
    if assets.is_symlink() or lock_path.is_symlink() or not lock_path.is_file():
        raise RuntimeError("Missing or invalid candidate media SDK lock")
    lock = json.loads(lock_path.read_bytes())
    reason = freshness_reason(lock, target)
    if reason:
        raise RuntimeError(f"Stale candidate for {target}: {reason}")
    verify_candidate_archives(lock, assets)
    # The caller must supply needs.candidate.outputs.digest separately, never from the download.
    gate = runpy.run_path(str(Path(__file__).with_name("check-release-gate.py")))
    if not SHA256_RE.fullmatch(digest) or gate["candidate_digest"](candidate) != digest:
        raise RuntimeError("Candidate digest does not match the verified build")
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        _extract_build_inputs(assets / f"media-sdk-{target}.tar.gz", Path(work))
        staged = Path(work) / "media-sdk"
        _verify_build_inputs(staged, target)
        staged.rename(output)


def build_lock_document(
    release_tag: str,
    repo: str,
    assets_dir: Path,
    *,
    sources_lock: Path = SOURCES_LOCK,
    build_media: Path = BUILD_MEDIA,
) -> dict:
    if not RELEASE_TAG_RE.fullmatch(release_tag):
        raise RuntimeError(f"Release tag must match media-sdk-v*: {release_tag!r}")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise RuntimeError(f"Invalid GitHub repository slug: {repo!r}")
    archives = {}
    for target in TARGETS:
        archive = assets_dir / f"media-sdk-{target}.tar.gz"
        if not archive.is_file():
            raise RuntimeError(f"Missing media SDK archive for {target}: {archive}")
        archives[target] = archive
    with ThreadPoolExecutor(max_workers=len(TARGETS)) as pool:
        digests = dict(zip(TARGETS, pool.map(file_sha256, (archives[t] for t in TARGETS))))
    targets = {
        target: {
            "url": f"https://github.com/{repo}/releases/download/{release_tag}/media-sdk-{target}.tar.gz",
            "sha256": digests[target],
        }
        for target in TARGETS
    }
    doc = {
        "schema": 1,
        "release_tag": release_tag,
        "sources_lock_sha256": normalized_sha256(sources_lock),
        "build_media_sha256": normalized_sha256(build_media),
        "targets": targets,
    }
    validate_prebuilt_lock(doc)
    return doc


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_val = sub.add_parser("validate", help="Validate prebuilt media SDK lock syntax, pins, and freshness")
    p_val.add_argument("--lock", type=Path, default=PREBUILT_LOCK)
    p_val.add_argument("--assets-dir", type=Path, help="Also check the exact local candidate archives")

    p_fetch = sub.add_parser("fetch", help="Download verified prebuilt SDK if fresh, else signal fallback")
    p_fetch.add_argument("--target", required=True, choices=TARGETS)
    p_fetch.add_argument("--output", type=Path, required=True)
    p_fetch.add_argument("--lock", type=Path, default=PREBUILT_LOCK)
    p_fetch.add_argument("--test-runtime-only", action="store_true")
    p_fetch.add_argument("--github-output", type=Path, default=None)

    pinned = sub.add_parser("consume-pinned", help="Stage the exact locked SDK and compliance files offline")
    pinned.add_argument("--archive", required=True, type=Path)
    pinned.add_argument("--target", choices=TARGETS, required=True)
    pinned.add_argument("--output", required=True, type=Path, help="New, isolated SDK directory")

    candidate = sub.add_parser("consume-candidate", help="Stage verified, unpublished SDK build inputs offline")
    candidate.add_argument("--candidate-dir", required=True, type=Path, help="Root of the candidate job artifact")
    candidate.add_argument("--digest", required=True, help="Independent digest from the same candidate job")
    candidate.add_argument("--target", choices=TARGETS, required=True)
    candidate.add_argument("--output", required=True, type=Path, help="New, isolated SDK directory")

    p_write = sub.add_parser("write-lock", help="Generate media-sdk-prebuilt.lock.json from built tarballs")
    p_write.add_argument("--release-tag", required=True)
    p_write.add_argument("--repo", required=True)
    p_write.add_argument("--assets-dir", type=Path, required=True)
    p_write.add_argument("--output", type=Path, required=True)

    args = parser.parse_args(argv)
    if args.command == "consume-pinned":
        try:
            consume_pinned(args.archive, args.target, args.output)
        except (OSError, RuntimeError, ValueError, tarfile.TarError, EOFError) as exc:
            print(f"Pinned SDK rejected for {args.target}: {exc}", file=sys.stderr)
            return 1
        print(f"Staged pinned SDK for {args.target}: {args.output}")
        return 0
    if args.command == "consume-candidate":
        try:
            consume_candidate(args.candidate_dir, args.digest, args.target, args.output)
        except (OSError, RuntimeError, ValueError, tarfile.TarError, EOFError) as exc:
            print(f"Candidate SDK rejected for {args.target}: {exc}", file=sys.stderr)
            return 1
        print(f"Staged candidate SDK for {args.target}: {args.output}")
        return 0
    if args.command == "validate":
        lock = json.loads(args.lock.read_text(encoding="utf-8"))
        validate_prebuilt_lock(lock)
        for target in TARGETS:
            reason = freshness_reason(lock, target)
            if reason is not None:
                print(
                    f"Prebuilt media SDK lock is stale for {target}: {reason}. "
                    "Run media-sdk-release.yml via workflow_dispatch from this branch to build new prebuilt packages, "
                    "then run fetch-media-sdk.py write-lock and include the updated lock in the same PR.",
                    file=sys.stderr,
                )
                return 1
        if args.assets_dir:
            verify_candidate_archives(lock, args.assets_dir)
        print(f"Prebuilt media SDK lock valid ({len(lock['targets'])} target(s), tag={lock['release_tag'] or 'unpinned'})")
        return 0
    if args.command == "fetch":
        fetch_prebuilt(
            args.target,
            args.output,
            lock_path=args.lock,
            test_runtime_only=args.test_runtime_only,
            github_output=args.github_output,
        )
        return 0
    if args.command == "write-lock":
        doc = build_lock_document(args.release_tag, args.repo, args.assets_dir)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8", newline="\n")
        print(f"Wrote {args.output} for {args.release_tag}")
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
