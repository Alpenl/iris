#!/usr/bin/env python3
"""Generate and self-verify deterministic IRIS-DELTA v1 incremental update packages.

Pure Python 3.12 standard library implementation (zero external packages):
- Compares two verified release `.zip` trees (`Iris.app/...` on macOS, `Iris/...` on Windows).
- Reuses byte-identical files from the user's installed app (`op: copy`).
- Encodes large modified binaries with a 3-stream anchored binary diff (`ctrl`, `diff`, `extra`,
  DEFLATE-compressed natively inside `.delta.zip`) matching `crates/iris-updater/src/delta.rs`.
- Embeds small modified/added files directly (`op: replace`) and preserves symlinks (`op: symlink`).
- Self-verifies every generated `.delta.zip` by reconstructing the entire target tree from `old_zip`
  and asserting exact byte-for-byte SHA-256 identity before accepting the output.
"""
import argparse
import base64
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor, as_completed
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import json
import multiprocessing
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import zipfile
import zlib

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[2]
DELTA_MANIFEST_SCHEMA = 1
MIN_PATCH_FILE_BYTES = 64 * 1024
DEFAULT_MAX_RATIO = 0.85
ZIP_FIXED_DT = (2026, 1, 1, 0, 0, 0)
SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
RESERVED_UNINSTALLER_RE = re.compile(r"^unins[0-9]{3}\.(?:exe|dat|msg)$")


def _is_reserved_uninstaller(rel: str) -> bool:
    return bool(RESERVED_UNINSTALLER_RE.fullmatch(rel.lower()))

PLATFORM_SPECS = {
    "macos-arm64": ("Iris.app", "mac_app_zip"),
    "macos-x86_64": ("Iris.app", "mac_app_zip"),
    "windows-x86_64": ("Iris", "windows_dir"),
}


def parse_semver(raw: str) -> tuple[int, int, int] | None:
    clean = raw.strip().removeprefix("v")
    m = SEMVER_RE.fullmatch(clean)
    if not m:
        return None
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    with path.open("rb") as fh:
        return hashlib.file_digest(fh, "sha256").hexdigest()


def canonical_tree_sha256(entries: list[dict]) -> str:
    """Matches `crates/iris-updater/src/delta.rs::compute_canonical_tree_sha256` byte-for-byte."""
    rows = []
    for entry in entries:
        rel = entry["path"]
        op = entry["op"]
        if op in ("copy", "replace"):
            rows.append((rel, f"F\t{rel}\t{entry['size']}\t{entry['sha256']}\n"))
        elif op == "patch":
            rows.append((rel, f"F\t{rel}\t{entry['target_size']}\t{entry['target_sha256']}\n"))
        elif op == "symlink":
            rows.append((rel, f"L\t{rel}\t{entry['link_target']}\n"))
        else:
            raise ValueError(f"Unsupported delta op: {op!r}")
    rows.sort(key=lambda item: item[0])
    h = hashlib.sha256()
    for _, row in rows:
        h.update(row.encode("utf-8"))
    return h.hexdigest()


_SWAR_CHUNK = 4096
_SWAR_LOW_FULL = int.from_bytes(b"\x7f" * _SWAR_CHUNK, "little")
_SWAR_HIGH_FULL = int.from_bytes(b"\x80" * _SWAR_CHUNK, "little")
_SWAR_ZERO_FULL = b"\x00" * _SWAR_CHUNK


def _bytes_sub_mod256(a_bytes: bytes | memoryview, b_bytes: bytes | memoryview) -> bytes:
    """Exact bytewise `(a - b) & 0xFF` using chunked SWAR integer arithmetic (zero lane carries)."""
    n = len(a_bytes)
    if n == 0:
        return b""
    out = bytearray(n)
    mv_a = memoryview(a_bytes)
    mv_b = memoryview(b_bytes)
    mv_out = memoryview(out)
    pos = 0
    while pos < n:
        end = pos + _SWAR_CHUNK
        if end > n:
            end = n
        sa = mv_a[pos:end]
        sb = mv_b[pos:end]
        if sa != sb:
            clen = end - pos
            if clen == _SWAR_CHUNK:
                low_m, high_m = _SWAR_LOW_FULL, _SWAR_HIGH_FULL
            else:
                low_m = int.from_bytes(b"\x7f" * clen, "little")
                high_m = int.from_bytes(b"\x80" * clen, "little")
            ai = int.from_bytes(sa, "little")
            bi = int.from_bytes(sb, "little")
            ri = (((ai & low_m) | high_m) - (bi & low_m)) ^ (((ai ^ bi) & high_m) ^ high_m)
            mv_out[pos:end] = ri.to_bytes(clen, "little")
        pos = end
    return bytes(out)


def _bytes_add_mod256(a_bytes: bytes | memoryview, b_bytes: bytes | memoryview) -> bytes:
    """Exact bytewise `(a + b) & 0xFF` using chunked SWAR integer arithmetic (zero lane carries)."""
    n = len(a_bytes)
    if n == 0:
        return b""
    out = bytearray(n)
    mv_a = memoryview(a_bytes)
    mv_b = memoryview(b_bytes)
    mv_out = memoryview(out)
    pos = 0
    while pos < n:
        end = pos + _SWAR_CHUNK
        if end > n:
            end = n
        sa = mv_a[pos:end]
        sb = mv_b[pos:end]
        clen = end - pos
        if clen == _SWAR_CHUNK and sb == _SWAR_ZERO_FULL:
            mv_out[pos:end] = sa
        else:
            bi = int.from_bytes(sb, "little")
            if bi == 0:
                mv_out[pos:end] = sa
            else:
                if clen == _SWAR_CHUNK:
                    low_m, high_m = _SWAR_LOW_FULL, _SWAR_HIGH_FULL
                else:
                    low_m = int.from_bytes(b"\x7f" * clen, "little")
                    high_m = int.from_bytes(b"\x80" * clen, "little")
                ai = int.from_bytes(sa, "little")
                ri = ((ai & low_m) + (bi & low_m)) ^ ((ai ^ bi) & high_m)
                mv_out[pos:end] = ri.to_bytes(clen, "little")
        pos = end
    return bytes(out)


def compute_binary_patch(old: bytes, new: bytes) -> tuple[bytes, bytes, bytes]:
    """Compute a 3-stream `(ctrl, diff, extra)` binary patch from `old` to `new`.

    `ctrl` stores 16-byte little-endian records `(extra_len: u32, add_len: u32, seek_delta: i64)`.
    """
    n = len(new)
    m = len(old)
    anchor = 12
    stride = 16
    index: dict[bytes, int] | None = None

    old_mv = memoryview(old)
    new_mv = memoryview(new)
    ctrl = bytearray()
    diff_b = bytearray()
    extra_b = bytearray()
    last_old = 0
    lit_start = 0
    i = 0
    pack = struct.pack

    while i <= n - anchor:
        needle = new[i:i + anchor]
        pos = -1
        if last_old < m:
            lo = last_old - 2048 if last_old > 2048 else 0
            hi = last_old + 8192 if last_old + 8192 < m else m
            pos = old.find(needle, lo, hi)
        if pos == -1:
            if index is None:
                if m >= anchor:
                    last_pos = ((m - anchor) // stride) * stride
                    rev = range(last_pos, -1, -stride)
                    index = dict(zip((old[p:p + anchor] for p in rev), rev))
                else:
                    index = {}
            pos = index.get(needle, -1)
        if pos != -1:
            # Extend match backwards (exact) using chunked memcmp.
            max_back = i - lit_start
            if pos < max_back:
                max_back = pos
            back = 0
            while back + 256 <= max_back and new_mv[i - back - 256:i - back] == old_mv[pos - back - 256:pos - back]:
                back += 256
            for step in (128, 64, 32, 16, 8, 4, 2, 1):
                if back + step <= max_back and new_mv[i - back - step:i - back] == old_mv[pos - back - step:pos - back]:
                    back += step
            ms = i - back
            os_ = pos - back
            # Extend match forwards, bridging small relocation / address diffs (<= 12 bytes).
            me = i + anchor
            oe = pos + anchor
            while me < n and oe < m:
                if new[me] == old[oe]:
                    rem = n - me
                    if m - oe < rem:
                        rem = m - oe
                    while rem >= 4096 and new_mv[me:me + 4096] == old_mv[oe:oe + 4096]:
                        me += 4096
                        oe += 4096
                        rem -= 4096
                    for step in (2048, 1024, 512, 256, 128, 64, 32, 16, 8, 4, 2, 1):
                        if rem >= step and new_mv[me:me + step] == old_mv[oe:oe + step]:
                            me += step
                            oe += step
                            rem -= step
                else:
                    resumed = False
                    for skip in (1, 2, 3, 4, 5, 6, 7, 8, 12):
                        if (
                            me + skip + 6 <= n
                            and oe + skip + 6 <= m
                            and new_mv[me + skip:me + skip + 6] == old_mv[oe + skip:oe + skip + 6]
                        ):
                            me += skip + 6
                            oe += skip + 6
                            resumed = True
                            break
                    if not resumed:
                        break
            if me - ms >= 16:
                extra_len = ms - lit_start
                if extra_len:
                    extra_b.extend(new_mv[lit_start:ms])
                add_len = me - ms
                old_sl = old_mv[os_:oe]
                new_sl = new_mv[ms:me]
                if old_sl == new_sl:
                    diff_b.extend(bytes(add_len))
                else:
                    diff_b.extend(_bytes_sub_mod256(new_sl, old_sl))
                ctrl.extend(pack("<IIq", extra_len, add_len, os_ - last_old))
                last_old = oe
                i = me
                lit_start = me
                continue
        i += 4 if (i - lit_start) > 64 else 1

    if lit_start < n:
        rem = n - lit_start
        extra_b.extend(new_mv[lit_start:])
        ctrl.extend(pack("<IIq", rem, 0, 0))

    return bytes(ctrl), bytes(diff_b), bytes(extra_b)


def apply_binary_patch(
    old: bytes,
    ctrl: bytes,
    diff: bytes,
    extra: bytes,
    expected_size: int,
) -> bytes:
    """Reference Python decoder mirroring `crates/iris-updater/src/delta.rs::apply_binary_patch`."""
    if len(ctrl) % 16 != 0:
        raise ValueError("Invalid control stream alignment")
    out = bytearray()
    old_mv = memoryview(old)
    diff_mv = memoryview(diff)
    extra_mv = memoryview(extra)
    old_pos = 0
    diff_pos = 0
    extra_pos = 0
    old_len = len(old)
    unpack_from = struct.unpack_from

    for off in range(0, len(ctrl), 16):
        extra_len, add_len, seek_delta = unpack_from("<IIq", ctrl, off)
        if extra_len:
            next_extra = extra_pos + extra_len
            if next_extra > len(extra):
                raise ValueError("Truncated extra stream")
            out.extend(extra_mv[extra_pos:next_extra])
            extra_pos = next_extra
        old_pos += seek_delta
        if old_pos < 0 or old_pos > old_len:
            raise ValueError("Base cursor out of bounds")
        if add_len:
            next_old = old_pos + add_len
            next_diff = diff_pos + add_len
            if next_old > old_len or next_diff > len(diff):
                raise ValueError("Patch add slice out of bounds")
            out.extend(_bytes_add_mod256(old_mv[old_pos:next_old], diff_mv[diff_pos:next_diff]))
            old_pos = next_old
            diff_pos = next_diff

    if extra_pos != len(extra) or diff_pos != len(diff) or len(out) != expected_size:
        raise ValueError(f"Reconstructed patch size mismatch (expected {expected_size}, got {len(out)})")
    return bytes(out)


def _read_zip_tree(zip_path: Path, root_dir: str) -> dict[str, dict]:
    """Reads all regular files & symlinks under `root_dir/` from `zip_path`."""
    prefix = root_dir.rstrip("/") + "/"
    tree: dict[str, dict] = {}
    seen_paths: set[str] = set()
    with zipfile.ZipFile(zip_path, "r") as zf:
        for info in zf.infolist():
            name = info.filename
            if root_dir == "Iris.app" and name.startswith("__MACOSX/"):
                continue
            if not name.startswith(prefix):
                raise ValueError(f"Unexpected ZIP entry outside {prefix!r} in {zip_path.name}: {name!r}")
            if info.is_dir() or name.endswith("/"):
                continue
            rel = name[len(prefix):]
            posix = PurePosixPath(rel)
            if not rel or "\\" in rel or posix.is_absolute() or ".." in posix.parts:
                raise ValueError(f"Unsafe ZIP path in {zip_path.name}: {name!r}")
            folded = rel.lower()
            if folded in seen_paths:
                raise ValueError(f"Duplicate or case-colliding ZIP path in {zip_path.name}: {name!r}")
            seen_paths.add(folded)
            unix_attr = info.external_attr >> 16
            is_symlink = stat.S_ISLNK(unix_attr)
            raw = zf.read(info)
            if is_symlink:
                tree[rel] = {"kind": "symlink", "link_target": raw.decode("utf-8")}
            else:
                mode = (unix_attr & 0o777) or None
                tree[rel] = {
                    "kind": "file",
                    "data": raw,
                    "size": len(raw),
                    "sha256": _sha256_bytes(raw),
                    "mode": mode,
                }
    if not tree:
        raise ValueError(f"No entries found under {prefix!r} in {zip_path}")
    return tree


def _write_deterministic_zip_entry(zf: zipfile.ZipFile, arcname: str, data: bytes) -> None:
    info = zipfile.ZipInfo(filename=arcname, date_time=ZIP_FIXED_DT)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    zf.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)


def _verify_delta_zip(delta_zip: Path, old_tree: dict[str, dict], new_tree: dict[str, dict], expected_tree_sha: str) -> None:
    with zipfile.ZipFile(delta_zip, "r") as zf:
        manifest = json.loads(zf.read("delta-manifest.json").decode("utf-8"))
        if canonical_tree_sha256(manifest["entries"]) != expected_tree_sha:
            raise RuntimeError("Self-verification failed: canonical tree digest mismatch")
        reconstructed: dict[str, dict] = {}
        for entry in manifest["entries"]:
            rel = entry["path"]
            op = entry["op"]
            if op == "copy":
                base = old_tree.get(rel)
                if not base or base["kind"] != "file" or base["sha256"] != entry["sha256"]:
                    raise RuntimeError(f"Self-verification failed on copy entry: {rel}")
                reconstructed[rel] = {"kind": "file", "sha256": base["sha256"], "size": base["size"]}
            elif op == "patch":
                base = old_tree.get(rel)
                if not base or base["kind"] != "file" or base["sha256"] != entry["base_sha256"]:
                    raise RuntimeError(f"Self-verification failed on patch base: {rel}")
                pid = entry["patch_id"]
                ctrl = zf.read(f"patches/{pid}.ctrl")
                diff = zf.read(f"patches/{pid}.diff")
                extra = zf.read(f"patches/{pid}.extra")
                out = apply_binary_patch(base["data"], ctrl, diff, extra, entry["target_size"])
                if _sha256_bytes(out) != entry["target_sha256"]:
                    raise RuntimeError(f"Self-verification failed on patch output SHA-256: {rel}")
                reconstructed[rel] = {"kind": "file", "sha256": entry["target_sha256"], "size": len(out)}
            elif op == "replace":
                raw = zf.read(f"blobs/{entry['blob_id']}")
                if len(raw) != entry["size"] or _sha256_bytes(raw) != entry["sha256"]:
                    raise RuntimeError(f"Self-verification failed on replace blob: {rel}")
                reconstructed[rel] = {"kind": "file", "sha256": entry["sha256"], "size": len(raw)}
            elif op == "symlink":
                reconstructed[rel] = {"kind": "symlink", "link_target": entry["link_target"]}
            else:
                raise RuntimeError(f"Unknown op during self-verification: {op!r}")

    expected_view = {
        rel: (
            {"kind": "symlink", "link_target": item["link_target"]}
            if item["kind"] == "symlink"
            else {"kind": "file", "sha256": item["sha256"], "size": item["size"]}
        )
        for rel, item in new_tree.items()
    }
    if reconstructed != expected_view:
        raise RuntimeError("Self-verification failed: reconstructed file tree differs from new release archive")


def build_delta_archive(
    old_zip: Path,
    new_zip: Path,
    output_zip: Path,
    from_version: str,
    to_version: str,
    platform: str,
    *,
    inno_compatible: bool = False,
    max_ratio: float = DEFAULT_MAX_RATIO,
    full_reference_size: int | None = None,
) -> dict | None:
    if platform not in PLATFORM_SPECS:
        raise ValueError(f"Unsupported delta platform: {platform!r}")
    root_dir, target_kind = PLATFORM_SPECS[platform]
    clean_from = from_version.strip().removeprefix("v")
    clean_to = to_version.strip().removeprefix("v")
    if not parse_semver(clean_from) or not parse_semver(clean_to):
        raise ValueError(f"Invalid semantic version pair: {from_version!r} -> {to_version!r}")

    with ThreadPoolExecutor(max_workers=2) as pool:
        old_fut = pool.submit(_read_zip_tree, old_zip, root_dir)
        new_fut = pool.submit(_read_zip_tree, new_zip, root_dir)
        old_tree = old_fut.result()
        new_tree = new_fut.result()

    entries: list[dict] = []
    blobs: list[tuple[str, bytes]] = []
    patches: list[tuple[str, bytes, bytes, bytes]] = []
    next_patch_id = 0
    next_blob_id = 0

    for rel in sorted(new_tree):
        new_item = new_tree[rel]
        if _is_reserved_uninstaller(rel):
            raise ValueError(f"Release archive must not contain reserved uninstaller file: {rel}")
        if new_item["kind"] == "symlink":
            entries.append({"op": "symlink", "path": rel, "link_target": new_item["link_target"]})
            continue

        old_item = old_tree.get(rel)
        mode = new_item["mode"]
        if old_item and old_item["kind"] == "file" and old_item["sha256"] == new_item["sha256"]:
            entry = {
                "op": "copy",
                "path": rel,
                "sha256": new_item["sha256"],
                "size": new_item["size"],
            }
            if mode is not None:
                entry["mode"] = mode
            entries.append(entry)
            continue

        use_patch = False
        if (
            old_item
            and old_item["kind"] == "file"
            and new_item["size"] >= MIN_PATCH_FILE_BYTES
            and old_item["size"] >= MIN_PATCH_FILE_BYTES
        ):
            ctrl, diff_b, extra_b = compute_binary_patch(old_item["data"], new_item["data"])
            with ThreadPoolExecutor(max_workers=4) as cmp_pool:
                c_ctrl = cmp_pool.submit(zlib.compress, ctrl, 9)
                c_diff = cmp_pool.submit(zlib.compress, diff_b, 9)
                c_extra = cmp_pool.submit(zlib.compress, extra_b, 9)
                c_full = cmp_pool.submit(zlib.compress, new_item["data"], 9)
                patch_cmp_size = len(c_ctrl.result()) + len(c_diff.result()) + len(c_extra.result())
                full_cmp_size = len(c_full.result())
            if patch_cmp_size < full_cmp_size:
                pid = str(next_patch_id)
                next_patch_id += 1
                patches.append((pid, ctrl, diff_b, extra_b))
                entry = {
                    "op": "patch",
                    "path": rel,
                    "base_sha256": old_item["sha256"],
                    "target_sha256": new_item["sha256"],
                    "target_size": new_item["size"],
                    "patch_id": pid,
                }
                if mode is not None:
                    entry["mode"] = mode
                entries.append(entry)
                use_patch = True

        if not use_patch:
            bid = str(next_blob_id)
            next_blob_id += 1
            blobs.append((bid, new_item["data"]))
            entry = {
                "op": "replace",
                "path": rel,
                "sha256": new_item["sha256"],
                "size": new_item["size"],
                "blob_id": bid,
            }
            if mode is not None:
                entry["mode"] = mode
            entries.append(entry)

    deleted = sorted(
        rel
        for rel, item in old_tree.items()
        if rel not in new_tree and item["kind"] == "file" and not _is_reserved_uninstaller(rel)
    )
    target_tree_sha = canonical_tree_sha256(entries)
    manifest = {
        "schema": DELTA_MANIFEST_SCHEMA,
        "from_version": clean_from,
        "to_version": clean_to,
        "platform": platform,
        "root_dir": root_dir,
        "entries": entries,
        "deleted": deleted,
    }
    manifest_bytes = (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode("utf-8")

    output_zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        _write_deterministic_zip_entry(zf, "delta-manifest.json", manifest_bytes)
        for pid, ctrl, diff_b, extra_b in patches:
            _write_deterministic_zip_entry(zf, f"patches/{pid}.ctrl", ctrl)
            _write_deterministic_zip_entry(zf, f"patches/{pid}.diff", diff_b)
            _write_deterministic_zip_entry(zf, f"patches/{pid}.extra", extra_b)
        for bid, raw in blobs:
            _write_deterministic_zip_entry(zf, f"blobs/{bid}", raw)

    _verify_delta_zip(output_zip, old_tree, new_tree, target_tree_sha)

    delta_size = output_zip.stat().st_size
    ref_size = full_reference_size if full_reference_size is not None else new_zip.stat().st_size
    if ref_size > 0 and delta_size >= int(ref_size * max_ratio):
        output_zip.unlink(missing_ok=True)
        print(
            f"skipping {output_zip.name}: delta {delta_size} B >= {int(max_ratio * 100)}% of full {ref_size} B",
            flush=True,
        )
        return None

    return {
        "from_version": clean_from,
        "platform": platform,
        "target_kind": target_kind,
        "inno_compatible": bool(inno_compatible and platform == "windows-x86_64"),
        "name": output_zip.name,
        "sha256": _sha256_file(output_zip),
        "size": delta_size,
        "full_size": ref_size,
        "target_tree_sha256": target_tree_sha,
    }


def _load_sign_module():
    path = Path(__file__).with_name("sign-latest-manifest.py")
    spec = spec_from_file_location("sign_latest_manifest_mod", path)
    mod = module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _gh_json(args: list[str]) -> object:
    res = subprocess.run(["gh", *args], capture_output=True, text=True, encoding="utf-8", check=False)
    if res.returncode != 0:
        raise RuntimeError(f"gh {' '.join(args)} failed: {res.stderr.strip()}")
    return json.loads(res.stdout)


def _normalize_text_newlines(data: bytes) -> bytes:
    """Normalize CRLF/CR to LF so Git blob vs working-tree checkout EOL settings
    (e.g. `.gitattributes` `*.iss text eol=crlf`) do not cause false mismatches."""
    return data.replace(b"\r\n", b"\n").replace(b"\r", b"\n")


def _check_inno_script_unchanged(repo: str, prev_tag: str) -> bool:
    local_iss = ROOT / "scripts/release/windows-installer.iss"
    if not local_iss.is_file():
        return False
    try:
        resp = _gh_json(["api", f"repos/{repo}/contents/scripts/release/windows-installer.iss?ref={prev_tag}"])
        if not isinstance(resp, dict) or resp.get("encoding") != "base64":
            return False
        prior_bytes = base64.b64decode(resp["content"])
        return _normalize_text_newlines(prior_bytes) == _normalize_text_newlines(local_iss.read_bytes())
    except Exception as err:
        print(f"warning: could not compare windows-installer.iss against {prev_tag}: {err}", flush=True)
        return False


def _build_delta_worker(task: tuple) -> dict | None:
    old_zip, new_zip, out_zip, from_ver, to_ver, platform, inno_ok, max_ratio, full_ref = task
    return build_delta_archive(
        Path(old_zip),
        Path(new_zip),
        Path(out_zip),
        from_ver,
        to_ver,
        platform,
        inno_compatible=inno_ok,
        max_ratio=max_ratio,
        full_reference_size=full_ref,
    )


def _list_releases(repo: str) -> list[dict]:
    releases: list[dict] = []
    for page in range(1, 11):
        rows = _gh_json(["api", f"repos/{repo}/releases?per_page=100&page={page}"])
        if not isinstance(rows, list) or len(rows) > 100:
            raise RuntimeError(f"Invalid GitHub releases page {page} for {repo}")
        for row in rows:
            if not isinstance(row, dict):
                raise RuntimeError(f"Invalid GitHub release entry on page {page} for {repo}")
            releases.append(row)
        if len(rows) < 100:
            return releases
    raise RuntimeError(f"GitHub releases list truncated after 1000 entries for {repo}")


def generate_release_deltas(
    repo: str,
    version: str,
    assets_dir: Path,
    sums_file: Path,
    output_meta: Path,
    public_keys_path: Path,
    max_ratio: float = DEFAULT_MAX_RATIO,
    retain_base: Path | None = None,
) -> list[dict]:
    cur_sem = parse_semver(version)
    if cur_sem is None:
        raise ValueError(f"Invalid current release version: {version!r}")
    clean_cur = f"{cur_sem[0]}.{cur_sem[1]}.{cur_sem[2]}"

    sign_mod = _load_sign_module()
    public_keys = sign_mod.parse_public_keys(public_keys_path.read_text(encoding="utf-8"))
    if not public_keys:
        raise RuntimeError(f"No embedded update signing public keys found in {public_keys_path}")

    releases = _list_releases(repo)

    candidates = []
    for rel in releases:
        if rel.get("draft") or rel.get("prerelease"):
            continue
        tag = str(rel.get("tag_name") or "")
        sem = parse_semver(tag)
        if sem is not None and sem < cur_sem:
            candidates.append((sem, tag))
    candidates.sort(reverse=True)
    if not candidates:
        if retain_base is not None:
            raise RuntimeError(
                f"No prior stable release found before v{clean_cur}; cannot retain signed base"
            )
        print(f"no prior stable release found before v{clean_cur}; skipping delta generation", flush=True)
        output_meta.write_text("[]\n", encoding="utf-8", newline="\n")
        return []

    prev_sem, prev_tag = candidates[0]
    clean_prev = f"{prev_sem[0]}.{prev_sem[1]}.{prev_sem[2]}"
    print(f"generating incremental deltas from verified prior release {prev_tag} -> v{clean_cur}", flush=True)

    with tempfile.TemporaryDirectory(prefix="iris-delta-base-") as tmp_str:
        tmp = Path(tmp_str)
        dl = subprocess.run(
            ["gh", "release", "download", prev_tag, "--repo", repo, "-p", "latest.json", "-p", "latest.json.sig", "-D", str(tmp)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
        )
        prior_manifest_path = tmp / "latest.json"
        prior_sig_path = tmp / "latest.json.sig"
        if dl.returncode != 0 or not prior_manifest_path.is_file() or not prior_sig_path.is_file():
            detail = (dl.stderr or dl.stdout or "").strip()
            raise RuntimeError(
                f"Prior release {prev_tag} lacks downloadable latest.json / latest.json.sig"
                + (f": {detail}" if detail else "")
            )

        prior_manifest_bytes = prior_manifest_path.read_bytes()
        prior_sig_bytes = prior_sig_path.read_bytes()
        if not sign_mod.verify_manifest_signature(prior_manifest_bytes, prior_sig_bytes, public_keys):
            raise RuntimeError(
                f"Ed25519 signature verification failed for prior {prev_tag} latest.json"
            )

        prior_doc = json.loads(prior_manifest_bytes.decode("utf-8"))
        if prior_doc.get("version") != clean_prev or prior_doc.get("tag") != prev_tag:
            raise ValueError("prior signed manifest does not match the selected stable release")
        prior_assets = {
            a["name"]: a
            for a in prior_doc.get("assets", [])
            if isinstance(a, dict) and isinstance(a.get("name"), str) and isinstance(a.get("sha256"), str)
        }

        def _download_and_verify(platform: str) -> tuple[str, Path, Path, int] | None:
            old_name = f"Iris-{clean_prev}-{platform}.zip"
            new_name = f"Iris-{clean_cur}-{platform}.zip"
            new_zip = assets_dir / new_name
            prior_meta = prior_assets.get(old_name)
            if not new_zip.is_file() or not prior_meta:
                print(f"skipping delta for {platform}: missing prior or current archive ({old_name} / {new_name})", flush=True)
                return None
            dl_zip = subprocess.run(
                ["gh", "release", "download", prev_tag, "--repo", repo, "-p", old_name, "-D", str(tmp)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                check=False,
            )
            old_zip = tmp / old_name
            if dl_zip.returncode != 0 or not old_zip.is_file():
                detail = (dl_zip.stderr or dl_zip.stdout or "").strip()
                raise RuntimeError(
                    f"Failed to download prior release asset {old_name} from {prev_tag}"
                    + (f": {detail}" if detail else "")
                )
            expected_old_sha = prior_meta["sha256"].strip().lower()
            actual_old_sha = _sha256_file(old_zip)
            if not HEX64_RE.fullmatch(expected_old_sha) or actual_old_sha != expected_old_sha:
                raise RuntimeError(
                    f"Prior release asset {old_name} SHA-256 mismatch (expected {expected_old_sha}, got {actual_old_sha})"
                )
            # For Windows, compare against the Inno setup.exe if present (smallest full download reference).
            full_ref = new_zip.stat().st_size
            if platform == "windows-x86_64":
                setup_exe = assets_dir / f"Iris-{clean_cur}-{platform}-setup.exe"
                if setup_exe.is_file():
                    full_ref = min(full_ref, setup_exe.stat().st_size)
            return (platform, old_zip, new_zip, full_ref)

        platforms = ("macos-arm64", "macos-x86_64", "windows-x86_64")
        # Drain the download/hash thread pool completely before creating ProcessPoolExecutor
        # so Linux Python 3.12 never forks with live threads; also prefer `spawn` under CLI.
        with ThreadPoolExecutor(max_workers=4) as dl_pool:
            inno_fut = dl_pool.submit(_check_inno_script_unchanged, repo, prev_tag)
            dl_futs = [dl_pool.submit(_download_and_verify, platform) for platform in platforms]
            prepared_list = [dl_fut.result() for dl_fut in dl_futs]
            inno_ok = inno_fut.result()

        if retain_base is not None:
            if None in prepared_list:
                raise ValueError("prior updater verification requires every signed base archive")
            retain_base.mkdir(parents=True, exist_ok=False)
            for item in [prior_manifest_path, prior_sig_path, *(p[1] for p in prepared_list)]:
                shutil.copyfile(item, retain_base / item.name)

        tasks = []
        for prepared in prepared_list:
            if prepared is None:
                continue
            platform, old_zip, new_zip, full_ref = prepared
            out_name = f"Iris-{clean_prev}-to-{clean_cur}-{platform}.delta.zip"
            tasks.append((
                str(old_zip),
                str(new_zip),
                str(assets_dir / out_name),
                clean_prev,
                clean_cur,
                platform,
                inno_ok if platform == "windows-x86_64" else False,
                max_ratio,
                full_ref,
            ))

        results: list[dict] = []
        if tasks:
            mp_ctx = multiprocessing.get_context("spawn") if __name__ == "__main__" else None
            with ProcessPoolExecutor(max_workers=min(len(platforms), len(tasks)), mp_context=mp_ctx) as cpu_pool:
                cpu_futs = [cpu_pool.submit(_build_delta_worker, task) for task in tasks]
                for cpu_fut in as_completed(cpu_futs):
                    item = cpu_fut.result()
                    if item is not None:
                        pct = (1.0 - (item["size"] / max(item["full_size"], 1))) * 100.0
                        print(
                            f"built verified delta {item['name']}: "
                            f"{item['size'] / 1024 / 1024:.2f} MiB vs {item['full_size'] / 1024 / 1024:.2f} MiB "
                            f"(-{pct:.1f}%)",
                            flush=True,
                        )
                        results.append(item)

    results.sort(key=lambda item: item["name"])
    if results:
        with sums_file.open("a", encoding="utf-8", newline="\n") as fh:
            for item in results:
                fh.write(f"{item['sha256']}  {item['name']}\n")
    output_meta.write_text(json.dumps(results, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    return results


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)

    p_build = sub.add_parser("build", help="Build and self-verify a single .delta.zip from two release ZIPs")
    p_build.add_argument("--old-zip", type=Path, required=True)
    p_build.add_argument("--new-zip", type=Path, required=True)
    p_build.add_argument("--output", type=Path, required=True)
    p_build.add_argument("--from-version", required=True)
    p_build.add_argument("--to-version", required=True)
    p_build.add_argument("--platform", choices=sorted(PLATFORM_SPECS), required=True)
    p_build.add_argument("--inno-compatible", action="store_true")
    p_build.add_argument("--max-ratio", type=float, default=DEFAULT_MAX_RATIO)
    p_build.add_argument("--meta-output", type=Path, default=None)

    p_rel = sub.add_parser("release", help="Discover signed prior GitHub Release and build deltas for all targets")
    p_rel.add_argument("--repo", required=True)
    p_rel.add_argument("--version", required=True)
    p_rel.add_argument("--assets-dir", type=Path, required=True)
    p_rel.add_argument("--sums-file", type=Path, required=True)
    p_rel.add_argument("--output-meta", type=Path, required=True)
    p_rel.add_argument("--retain-base", type=Path, help="new directory for verified prior client inputs")
    p_rel.add_argument("--public-keys", type=Path, default=ROOT / "crates/iris-updater/update-signing.pub")
    p_rel.add_argument("--max-ratio", type=float, default=DEFAULT_MAX_RATIO)

    args = parser.parse_args(argv)
    if args.command == "build":
        meta = build_delta_archive(
            args.old_zip.resolve(),
            args.new_zip.resolve(),
            args.output.resolve(),
            args.from_version,
            args.to_version,
            args.platform,
            inno_compatible=args.inno_compatible,
            max_ratio=args.max_ratio,
        )
        if args.meta_output:
            args.meta_output.write_text(json.dumps(meta, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
        return 0
    if args.command == "release":
        generate_release_deltas(
            repo=args.repo,
            version=args.version,
            assets_dir=args.assets_dir.resolve(),
            sums_file=args.sums_file.resolve(),
            output_meta=args.output_meta.resolve(),
            public_keys_path=args.public_keys.resolve(),
            max_ratio=args.max_ratio,
            retain_base=args.retain_base,
        )
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
