"""Build a self-contained, read-only view of acceptance evidence. No external assets."""
from collections import Counter, defaultdict
import hashlib
from html import escape
import io
import json
import math
import os
from pathlib import Path
import re
import stat
import struct
import tempfile
import zipfile
import zlib

if __package__:
    from .run_evidence import COMMANDS, command_for
else:
    from run_evidence import COMMANDS, command_for

SCHEMA = "iris.acceptance-bundle/1"
FILE_LIMIT = 8 << 20
TOTAL_LIMIT = 32 << 20
MAX_FILES = 16
PLATFORMS = ("macos-arm64", "macos-x86_64", "windows-x86_64")
STATES = {"passed": "通过", "failed": "失败", "invalid": "无效", "partial": "部分覆盖",
          "skipped": "跳过", "not_run": "未测", "historical": "历史记录", "unavailable": "不可用"}
ASSET = re.compile(r"assets/[0-9]{2}\.(?:json|png|jpg)")
DIGEST = re.compile("[a-f0-9]{64}")
COMMIT = re.compile("[a-f0-9]{40}(?:[a-f0-9]{24})?")
PNG = b"\x89PNG\r\n\x1a\n"


def _require(condition, reason="Invalid acceptance bundle"):
    if not condition:
        raise ValueError(reason)


def _json(value):
    return (json.dumps(value, ensure_ascii=False, allow_nan=False, sort_keys=True, indent=2) + "\n").encode()


def _parse(raw):
    def unique(pairs):
        result = dict(pairs)
        _require(len(result) == len(pairs), "Duplicate JSON key")
        return result

    result = json.loads(raw.decode("utf-8"), object_pairs_hook=unique,
                        parse_constant=lambda _: _require(False, "Invalid JSON number"))
    _require(isinstance(result, dict), "Expected a JSON object")
    return result


def _digest(raw):
    return hashlib.sha256(raw).hexdigest()


def _check_path(path):
    _require(not path.drive.startswith("\\\\"), "Use a local file")
    if os.name == "nt":
        _require(all(":" not in part for part in path.parts if part != path.anchor), "No alternate data streams")
    for item in [*reversed(path.absolute().parents), path]:
        try:
            info = item.lstat()
        except FileNotFoundError:
            continue
        _require(not stat.S_ISLNK(info.st_mode)
                 and not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                 "Links and junctions are not allowed")


def _read(path, limit):
    _check_path(path)
    info = path.lstat()
    _require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size <= limit,
             "Expected a single regular file within the size limit")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_BINARY", 0)

    def stamp(value):
        return value.st_dev, value.st_ino, value.st_size, value.st_nlink, value.st_mtime_ns, value.st_ctime_ns

    with os.fdopen(os.open(path, flags), "rb") as stream:
        opened = os.fstat(stream.fileno())
        # Windows path and file-handle stamps can differ. Check each against
        # its own initial identity as well as checking byte counts on both.
        _require(stat.S_ISREG(opened.st_mode) and opened.st_size == info.st_size
                 and (os.name == "nt" or os.path.samestat(opened, info)), "Unexpected attachment identity")
        raw = stream.read(limit + 1)
        _require(len(raw) == info.st_size and stamp(opened) == stamp(os.fstat(stream.fileno()))
                 and stamp(info) == stamp(path.lstat()), "File changed during export")
    return raw


def _dimensions(w, h):
    _require(0 < w <= 8192 and 0 < h <= 8192 and w * h <= 16_777_216, "Unsupported screenshot dimensions")


def _png(raw):
    """Validate non-interlaced 8-bit screenshots. Drop text, EXIF, profiles and other metadata."""
    _require(raw.startswith(PNG), "Invalid PNG signature")
    pos, chunks, pixels = len(PNG), [], bytearray()
    for _ in range(4096):
        length, kind = struct.unpack_from(">I4s", raw, pos)
        end = pos + 12 + length
        _require(end <= len(raw) and zlib.crc32(raw[pos + 4:end - 4]) == int.from_bytes(raw[end - 4:end], "big"),
                 "Invalid PNG chunk")
        body = raw[pos + 8:end - 4]
        if not chunks:
            _require(kind == b"IHDR")
            w, h, bits, color, compression, filtering, interlace = struct.unpack(">IIBBBBB", body)
            _dimensions(w, h)
            _require(bits == 8 and color in (0, 2, 4, 6) and not (compression or filtering or interlace),
                     "Use a non-interlaced 8-bit gray, RGB or RGBA screenshot")
            stride = 1 + w * {0: 1, 2: 3, 4: 2, 6: 4}[color]
            chunks.append(raw[pos:end])
        elif kind == b"IDAT":
            pixels.extend(body)
            chunks.append(raw[pos:end])
        elif kind == b"IEND":
            _require(not length and end == len(raw) and pixels, "Invalid PNG ending")
            decoder = zlib.decompressobj()
            data = decoder.decompress(pixels, h * stride + 1)
            _require(decoder.eof and not decoder.unused_data and len(data) == h * stride
                     and max(data[::stride]) <= 4, "Invalid PNG pixels")
            return PNG + b"".join(chunks) + raw[pos:end]
        elif not kind[:1].islower() or kind in (b"acTL", b"tRNS"):
            raise ValueError("Unsupported PNG chunk")
        pos = end
    raise ValueError("Too many PNG chunks")


def _jpeg_codes(body):
    # Expand each canonical Huffman code to a 16-bit lookup prefix. At most
    # eight tables are used, regardless of the number of segments in the file.
    table = [None] * 65536
    index = 0
    symbols = iter(body[16:])
    for length, count in enumerate(body[:16], 1):
        step = 1 << (16 - length)
        _require(index + count * step < 65536, "Oversubscribed JPEG code table")
        for _ in range(count):
            table[index:index + step] = [(length, next(symbols))] * step
            index += step
    return table


def _jpeg_scan(scan, units, blocks, restart):
    """Walk coefficient lengths only. Disallow data hidden between the last block and EOI."""
    def symbol(table):
        nonlocal bit
        _require(bit < len(raw) * 8, "Truncated JPEG scan")
        start, shift = divmod(bit, 8)
        prefix = (int.from_bytes(data[start:start + 3], "big") >> (8 - shift)) & 65535
        entry = table[prefix]
        _require(entry is not None, "Invalid JPEG code")
        bit += entry[0]
        return entry[1]

    start = 0
    for index, marker in enumerate(re.finditer(rb"\xff(?!\0)", scan)):
        count = min(restart or units, units)
        units -= count
        expected = 0xD0 + index % 8 if units else 0xD9
        _require(scan[marker.end()] == expected, "Unexpected JPEG restart or ending")
        raw = scan[start:marker.start()].replace(b"\xff\0", b"\xff")
        data = raw + b"\xff\xff"
        bit = 0
        for _ in range(count):
            for dc, ac in blocks:
                size = symbol(dc)
                _require(size <= 11)
                bit += size
                coefficient = 1
                while coefficient < 64:
                    code = symbol(ac)
                    if code == 0:
                        break
                    zeros, size = divmod(code, 16)
                    coefficient += 1 + zeros
                    _require(coefficient <= 64 and (code == 0xF0 or 1 <= size <= 10))
                    bit += size
        padding = len(raw) * 8 - bit
        _require(0 <= padding <= 7 and (~raw[-1] & ((1 << padding) - 1)) == 0,
                 "Invalid JPEG scan length or padding")
        start = marker.end() + 1
        if not units:
            _require(start == len(scan))
            return
    raise ValueError("Missing JPEG ending")


def _jpeg(raw):
    """Keep only baseline image segments. EXIF, IPTC, comments and thumbnails never travel."""
    _require(raw.startswith(b"\xff\xd8") and raw.endswith(b"\xff\xd9"), "Invalid JPEG signature")
    chunks, pos, restart = [raw[:2]], 2, 0
    tables, components, quantizers = {}, {}, set()
    for _ in range(512):
        prefix, marker, length = struct.unpack_from(">BBH", raw, pos)
        end = pos + 2 + length
        _require(prefix == 255 and length >= 2 and end <= len(raw), "Invalid JPEG segment")
        body = raw[pos + 4:end]
        if marker == 0xDB:
            _require(body and len(body) % 65 == 0)
            for start in range(0, len(body), 65):
                _require(body[start] <= 3 and all(body[start + 1:start + 65]), "Invalid JPEG quantizer")
                quantizers.add(body[start])
        elif marker == 0xC4:
            start = 0
            while start < len(body):
                _require(start + 17 <= len(body) and body[start] & 0xEC == 0)
                symbols = sum(body[start + 1:start + 17])
                _require(0 < symbols <= 256)
                tables[body[start]] = body[start + 1:start + 17 + symbols]
                start += 17 + symbols
            _require(body and start == len(body), "Invalid JPEG Huffman table")
        elif marker == 0xDD:
            _require(length == 4)
            restart = int.from_bytes(body, "big")
        elif marker == 0xC0:
            bits, h, w, channels = struct.unpack_from(">BHHB", raw, pos + 4)
            _dimensions(w, h)
            _require(not components and bits == 8 and channels in (1, 3) and length == 8 + 3 * channels)
            for channel, factor, quantizer in struct.iter_unpack("BBB", body[6:]):
                x, y = divmod(factor, 16)
                _require(channel not in components and 1 <= x <= 4 and 1 <= y <= 4)
                components[channel] = (x, y, quantizer)
        elif marker == 0xDA:
            _require(components and length == 6 + 2 * channels
                     and body[0] == channels and body[-3:] == b"\0?\0", "Invalid JPEG scan")
            tables = {key: _jpeg_codes(value) for key, value in tables.items()}
            blocks = []
            width = height = 1
            for channel, selector in struct.iter_unpack("BB", body[1:-3]):
                x, y, quantizer = components.pop(channel)
                _require(quantizer in quantizers)
                if channels == 1:
                    x = y = 1
                width, height = max(width, x), max(height, y)
                dc, ac = divmod(selector, 16)
                _require(dc < 4 and ac < 4)
                blocks.extend([(tables[dc], tables[16 + ac])] * (x * y))
            _require(len(blocks) <= 10)
            units = math.ceil(w / (8 * width)) * math.ceil(h / (8 * height))
            _jpeg_scan(raw[end:], units, blocks, restart)
            return b"".join(chunks) + raw[pos:]
        elif 0xE0 <= marker <= 0xEF or marker == 0xFE:
            pos = end
            continue
        else:
            raise ValueError("Only single-scan baseline JPEG screenshots are supported")
        chunks.append(raw[pos:end])
        pos = end
    raise ValueError("Too many JPEG segments")


def _identifier(value):
    _require(isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,95}", value),
             "Invalid record identifier")
    return value


def _summary(text):
    # collect() already projects the domain results. Omit arbitrary paths and private details
    # even if a future producer accidentally interpolates them into a public summary.
    if isinstance(text, str):
        text = text.replace("A/V", "AV")
    if not isinstance(text, str) or len(text) > 320 or re.search(
            r"[\\/@<>\x00-\x1f]|(?:token|cookie|secret|password|authorization|bearer|api[_ -]?key)", text, re.I):
        return "详情保留在本地记录中"
    return text


def _identity(data):
    fields = {}
    for key, rule in (("source_commit", COMMIT), ("executable_sha256", DIGEST), ("result_sha256", DIGEST)):
        if data.get(key) is not None:
            _require(rule.fullmatch(data[key]), "Invalid evidence identity")
            fields[key] = data[key]
    if data.get("build_mode") in ("debug", "release"):
        fields["build_mode"] = data["build_mode"]
    return fields


def _project(data):
    _require(type(data["schema"]) is int and data["schema"] == 1)
    report = {key: _identifier(data[key]) for key in ("version", "platform", "arch")}
    report.update(schema=SCHEMA, source_commit=_identity(data).get("source_commit"), records={}, matrix={},
                  attachments=[], performance=[])
    for key in ("source_dirty", "ci_verified"):
        _require(data.get(key) is None or type(data[key]) is bool)
        report[key] = data.get(key)
    for key in ("run_id", "run_attempt"):
        if data.get(key) is not None:
            _require(re.fullmatch(r"[0-9]{1,30}", data[key]))
            report[key] = data[key]
    if report["ci_verified"] is True:
        _require(report.get("run_id") and report.get("run_attempt"), "Missing CI identity")
    for name, row in data["records"].items():
        _require(row["status"] in STATES)
        record = dict(_identity(row), status=row["status"], summary=_summary(row.get("summary")))
        harnesses = {key: sha for key, sha in row.get("fixtures", {}).items()
                     if re.fullmatch(r"harness\.[a-z0-9_-]+\.[a-z0-9_-]+", key) and DIGEST.fullmatch(sha)}
        if harnesses:
            record["harness_sha256"] = harnesses
        if row["status"] == "passed":
            _require(name in COMMANDS and report["source_dirty"] is False and report["ci_verified"] is not False
                     and record.get("source_commit") and record["source_commit"] == report["source_commit"]
                     and record.get("result_sha256") and record.get("build_mode")
                     and (harnesses if name == "ignored-tests" else record.get("executable_sha256")),
                     "Passed record lacks a matching verified source or binary")
            # Older bundles retained only the commit and digests. Never infer
            # a row's original run or target from the enclosing report.
            for key in ("version", "platform", "arch", "source_dirty", "run_id", "run_attempt"):
                if row.get(key) is not None:
                    _require(type(row[key]) is type(report.get(key)) and row[key] == report[key],
                             f"Passed record has a different {key}")
                    record[key] = row[key]
        if name in COMMANDS:
            record["command"] = command_for(name, report["platform"], row.get("build_mode"), row["status"])
        report["records"][_identifier(name)] = record
    for code, row in data["matrix"].items():
        _require(row["status"] in STATES)
        report["matrix"][_identifier(code)] = {"title": _summary(row["title"]), "status": row["status"],
                                               "records": [_identifier(k) for k in row["records"]]}
    report["history"] = [dict(_identity(row), status=row["status"]) for row in data["history"]
                         if row["status"] in ("historical", "unavailable")]
    attempted = any(r["status"] in ("passed", "failed") for r in report["records"].values())
    current = f"{report['platform']}-{report['arch']}"
    report["untested_platforms"] = [p for p in PLATFORMS if p != current or not attempted]
    return report


PHOTO_MISSING = {"process memory unavailable", "not exposed by this build",
                 "preview or fit output, no complete full-resolution sample"}


def _metric(row):
    result = {}
    for key in ("n", "p50", "p90", "p95", "maximum"):
        if key in row:
            value = row[key]
            _require(type(value) in (int, float) and math.isfinite(value), "Invalid metric")
            result[key] = value
    if "missing" in row:
        # Photo receipts derive these diagnostics from the measured state. Preserve
        # why a timing is absent without copying user-provided error strings.
        _require(row["missing"] in PHOTO_MISSING)
        result["missing"] = row["missing"]
    if row.get("status") in ("partial", "missing"):
        result["status"] = "partial" if row.get("status") == "partial" else "missing"
    return result


def _photo_failure(sample, window_states):
    # Users may attach older or externally collected receipts. Never export
    # free-form exceptions, filenames, raw control responses or image pixels.
    rows = sample["rows"]
    last = rows[-1] if rows else {}
    matched = last.get("path_match_after_failure", last.get("path_match"))
    checks = last.get("checks", [])
    visibility = (checks[-1].get("visibility") if checks else None)
    if visibility not in window_states or visibility in ("visible", "shown"):
        visibility = last.get("visibility_after_failure", sample.get("visibility_at_start"))
    error = sample["error"]
    category = error.split(" ", 1)[0] if isinstance(error, str) else ""
    return dict(format=sample["format"], run=sample["run"], phase=sample["pass"], step=len(rows),
                checks=len(last.get("checks", [])), captures=len(last.get("frames", [])),
                path_match=matched if type(matched) is bool else None,
                visibility=visibility if visibility in window_states else None,
                error=category if category in {"TimeoutError", "AssertionError", "ValueError",
                                              "RuntimeError", "OSError", "TimeoutExpired"} else "other")


def _attachment(data, runs):
    """Only original benchmark receipts get their observer's own verify/compare logic."""
    if data.get("schema") == "iris.photo-bench/1":
        if __package__:
            from . import bench_photo as observer
        else:
            import bench_photo as observer
        family = "photo"
        binaries = {"devtools": data["binary"]}
    elif "receipt_sha256" in data:
        if __package__:
            from . import performance as observer
        else:
            import performance as observer
        family = "performance"
        binaries = data["binaries"]
        _require("runtime" in binaries and binaries.keys() <= {"runtime", "workload", "devtools"})
    else:
        # No free text, filenames or raw logs from unsupported receipt types.
        _require(data.get("status") in STATES, "Unsupported JSON attachment")
        return dict(_identity(data), kind="unverified", declared_status=data["status"])
    try:
        observer.verify(data)
    except ValueError as error:
        # An observer may include a private devtools reply in its exception.
        raise ValueError("Invalid performance receipt") from error
    _require(len(runs[family]) < 2, "Attach at most two runs per benchmark")
    binary = binaries["devtools" if family == "photo" else "runtime"]
    failures = (len(observer.failures(data)) if family == "photo"
                else sum(len(rows) for rows in data["errors"].values()))
    runs[family].append((observer, data))
    item = dict(kind=family, source_commit=binary["source_commit"], executable_sha256=binary["sha256"],
                receipt_sha256=data["receipt_sha256"],
                binaries={role: {"build_mode": b["build"], "executable_sha256": b["sha256"]}
                          for role, b in binaries.items()},
                build_mode=binary["build"], failures=failures, runs=data["runs"],
                metrics={_identifier(name): _metric(row) for name, row in data["metrics"].items()})
    harness = data["harness"]
    if "commit" in harness:
        _require(COMMIT.fullmatch(harness["commit"]) and type(harness["dirty"]) is bool)
        item.update(harness_commit=harness["commit"], harness_dirty=harness["dirty"])
    if family == "photo":
        for sample in data["samples"]:
            if "error" not in sample:
                for row in sample["rows"]:
                    state = row["checks"][-1]["state"]
                    _require(type(state.get("photo_native", False)) is bool, "Invalid native photo state")
        # Timing alone cannot distinguish full detail from a reduced fit-sized frame.
        if data.get("directory_size") is not None:
            item["directory_size"] = data["directory_size"]
        item.update(smoke=data["smoke"], outputs=observer.quality(data),
                    window_policy=data["window_policy"], capture=data["capture"],
                    failed_samples=[_photo_failure(s, observer.WINDOW_STATES) for s in data["samples"] if "error" in s])
    return item


def _comparisons(runs):
    for family, receipts in runs.items():
        if len(receipts) != 2:
            continue
        (observer, before), (_, after) = receipts
        result = observer.compare(before, after)
        pairs = result["metrics"] if family == "photo" else result
        metrics = {}
        for key, pair in pairs.items():
            item = {"before": _metric(pair["before"]), "after": _metric(pair["after"])}
            if "delta" in pair:
                item["delta"] = _metric(pair["delta"])
            else:
                reason = pair.get("reason", "")
                item["reason"] = reason if reason in PHOTO_MISSING | {
                    "single observation", "incomplete capture", "different host or capture mechanism",
                    "different build profile or binary architecture", "different measurement tools",
                    "different window visibility policy",
                    "different photo workload", "different window or screenshot dimensions",
                    "different host or Python", "different build profile", "different binary architecture",
                    "different harness", "different fixture",
                    "different playback output", "different embedded plugins",
                } else "not comparable"
            metrics[_identifier(key)] = item
        yield {"kind": family, "before": before["receipt_sha256"], "after": after["receipt_sha256"],
               "metrics": metrics}


def _verify_comparisons(report):
    # The private raw receipts aren't published. Still check that the sanitized
    # comparisons agree with the actual ordered attachments and their summaries.
    grouped = defaultdict(list)
    for item in report["attachments"]:
        if item["kind"] in ("photo", "performance"):
            _require(DIGEST.fullmatch(item["receipt_sha256"]))
            if item["kind"] == "photo":
                if item.get("capture") is not None:
                    _require(item["capture"] in ("own-window", "own-window-sck", "desktop-rectangle"),
                             "Unknown snapshot backend")
                if "directory_size" in item:
                    size = item["directory_size"]
                    _require(type(size) is int and size in (20, 8192) and item["smoke"] is False,
                             "Invalid photo directory workload")
                _require(item["window_policy"] == "focus-and-pin"
                         and len(item["failed_samples"]) == item["failures"])
            grouped[item["kind"]].append(item)
    pairs = [(kind, runs) for kind, runs in grouped.items() if len(runs) > 1]
    for (kind, (before, after)), comparison in zip(pairs, report["performance"], strict=True):
        _require(comparison["kind"] == kind and comparison["before"] == before["receipt_sha256"]
                 and comparison["after"] == after["receipt_sha256"], "Mismatched benchmark receipts")
        _require(comparison["metrics"].keys() == before["metrics"].keys() | after["metrics"].keys())
        for key, pair in comparison["metrics"].items():
            old, new = before["metrics"].get(key, {}), after["metrics"].get(key, {})
            _require(pair["before"] == old and pair["after"] == new, "Mismatched metric")
            if "delta" in pair:
                if kind == "photo":
                    _require(before.get("capture") == after.get("capture"), "Mismatched snapshot backend")
                    _require(before.get("directory_size") == after.get("directory_size")
                             and before["smoke"] == after["smoke"], "Mismatched photo workload")
                stats = ("p50", "p90", "p95", "maximum") if kind == "photo" else ("p50", "p95")
                _require("reason" not in pair and min(old["n"], new["n"]) >= 2
                         and not (old.get("status") or new.get("status"))
                         and not (kind == "photo" and (before["failures"] or after["failures"]
                                                      or before["window_policy"] != after["window_policy"]))
                         and pair["delta"] == {k: new[k] - old[k] for k in stats}, "Invalid benchmark delta")


def _html(report):
    def h(value):
        return escape(str(value))

    def badge(state):
        return f'<b class="{h(state)}">{h(STATES[state])}</b>'

    def cell(row):
        if "p50" not in row:
            return h(row.get("missing", "—"))
        amount = f' · n={row["n"]}' if "n" in row else ""
        return h(f'{row["p50"]:.4g} / {row["p95"]:.4g}{amount}' + (" · 部分" if row.get("status") == "partial" else ""))

    counts = Counter(r["status"] for r in report["records"].values())
    dirty = {True: "有改动", False: "干净", None: "未知"}[report["source_dirty"]]
    ci = {True: "CI 身份一致", False: "CI 身份不匹配", None: "本地"}[report["ci_verified"]]
    parts = ['''<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>Iris · 离线验收</title>
<style>
body{margin:0 auto;padding:3vw;max-width:1050px;color:#203249;background:#f2f5f9;font:16px/1.6 system-ui,sans-serif}
article,details{margin:14px 0;padding:16px 20px;background:white;border:1px solid #dce5eb;border-radius:12px}
h1,h2,h3,p{margin:.4em 0}h2{margin-top:1.5em}a{color:#135b99}b{color:#52657d}
.passed{color:#076554}.failed,.invalid{color:#ae2933}.partial{color:#925300}
code,td,article{overflow-wrap:anywhere}code{font-size:.88em}summary{cursor:pointer;font-weight:600}
img{width:min(100%,420px);max-height:260px;object-fit:contain;background:#e4ebef}
table{width:100%;border-collapse:collapse;font-size:90%}th,td{text-align:left;padding:6px;border-bottom:1px solid #dce5eb}
</style></head><body><main>''',
             f'<h1>Iris {h(report["version"])} · 离线验收</h1>',
             '<a href="report.json">机器报告</a> · <a href="SHA256SUMS">文件 SHA-256 清单</a>',
             f'<article>提交 <code>{h(report["source_commit"] or "未知")}</code><br>',
             f'平台 {h(report["platform"])} / {h(report["arch"])} · 工作树 {dirty} · {ci}',
             f' · 运行 {h(report.get("run_id", "—"))} · 尝试 {h(report.get("run_attempt", "—"))}<p>',
             "　".join(f"{badge(s)} {counts[s]}" for s in STATES if counts[s]),
             f'</p>本包未实测的平台　{h("、".join(report["untested_platforms"]))}</article>',
             '<h2>实测记录与复现步骤</h2><p>在对应提交准备好构建依赖，按下列命令复现。'
             '随后运行 <code>python3 -B scripts/dev.py report</code> 复核。历史记录不计入本轮。</p>']
    for name, row in report["records"].items():
        parts.append(f'<article><h3>{h(name)}　{badge(row["status"])}</h3><p>{h(row["summary"])}</p>')
        if row.keys() & {"platform", "arch", "run_id", "run_attempt", "source_dirty"}:
            parts.append(f'记录平台 {h(row.get("platform", "未核对"))} / {h(row.get("arch", "未核对"))}<br>')
            if report["ci_verified"] or "run_id" in row or "run_attempt" in row:
                parts.append(f'运行编号 {h(row.get("run_id", "未核对"))} · 尝试 {h(row.get("run_attempt", "未核对"))}<br>')
        for key, title in (("version", "记录版本"), ("source_commit", "来源提交"), ("build_mode", "构建配置"),
                           ("executable_sha256", "二进制 SHA-256"),
                           ("result_sha256", "结果 SHA-256"), ("command", "复现命令")):
            if row.get(key):
                parts.append(f'{title} <code>{h(row[key])}</code><br>')
        for key, digest in row.get("harness_sha256", {}).items():
            parts.append(f'{h(key)} <code>{h(digest)}</code><br>')
        parts.append("</article>")
    parts.append('<details><summary>验收矩阵</summary><table>')
    for code, row in report["matrix"].items():
        parts.append(f'<tr><td>{h(code)}</td><td>{h(row["title"])}</td><td>{badge(row["status"])}</td></tr>')
    parts.append('</table></details><h2>附件与性能记录</h2><p>仅供查阅，附件不计入通过项。'
                 '截图已移除元数据，不作为色彩测量。性能收据校验摘要与观测值，不能认证来源。'
                 '时间单位为毫秒，内存单位为字节。可见时间上界包含截图开销。</p>')
    if not report["attachments"]:
        parts.append("<p>未附加材料。</p>")
    for item in report["attachments"]:
        path, kind = h(item["file"]), item["kind"]
        parts.append(f'<article><a href="{path}">{path}</a> · {h(kind)}')
        if kind == "screenshot":
            parts.append(f'<p><a href="{path}"><img src="{path}" alt="测试截图"></a></p>')
        elif kind == "unverified":
            parts.append(f'<p>附件自行声明 {h(item["declared_status"])}，未经核验。</p>')
        else:
            parts.append(f'<p>声明的提交 <code>{h(item["source_commit"])}</code><br>'
                         f'原始收据 SHA-256 <code>{h(item["receipt_sha256"])}</code><br>')
            for role, identity in item["binaries"].items():
                parts.append(f'{h(role)} · {h(identity["build_mode"])} · 二进制 SHA-256 '
                             f'<code>{h(identity["executable_sha256"])}</code><br>')
            if "harness_commit" in item:
                state = "有改动" if item["harness_dirty"] else "干净"
                parts.append(f'测量脚本提交 <code>{h(item["harness_commit"])}</code> · {state}<br>')
            parts.append(f'{h(item["runs"])} 轮 · 失败 {h(item["failures"])} 项</p>')
            if kind == "photo":
                parts.append(f'<p>冒烟测试 {h(item["smoke"])}'
                             f' · 窗口策略 {h(item["window_policy"])}</p>')
                if item.get("capture") is not None:
                    parts.append(f'<p>截图方式 {h(item["capture"])}</p>')
                if "directory_size" in item:
                    parts.append(f'<p>目录翻页测试 · {h(item["directory_size"])} 项</p>')
                for failure in item["failed_samples"]:
                    match = {True: "匹配", False: "不匹配", None: "未确认"}[failure["path_match"]]
                    parts.append(f'<p>{h(failure["format"])} · {h(failure["phase"])} · '
                                 f'第 {h(failure["run"])} 轮 · 已尝试 {h(failure["step"])} 步 · '
                                 f'{h(failure["error"])} · 最后一步查询 {h(failure["checks"])} 次，'
                                 f'截图 {h(failure["captures"])} 张，路径{match}，'
                                 f'窗口 {h(failure["visibility"] or "未确认")}</p>')
                parts.append('<details><summary>照片源尺寸 → 解码尺寸与次数</summary>')
                for size, count in item["outputs"].items():
                    parts.append(f'{h(size)}　{h(count)} 次<br>')
                parts.append('</details>')
            parts.append('<details><summary>指标 · p50 / p95</summary><table>')
            for name, metric in item["metrics"].items():
                parts.append(f'<tr><td>{h(name)}</td><td>{cell(metric)}</td></tr>')
            parts.append('</table></details>')
        parts.append('</article>')
    parts.append("<h2>性能对照</h2>")
    if not report["performance"]:
        parts.append("<p>需要同类基线、候选两份原始性能收据，按附件顺序对照。</p>")
    for comparison in report["performance"]:
        before, after = [item for item in report["attachments"] if item["kind"] == comparison["kind"]]
        parts.append(f'<article><h3>{h(comparison["kind"])} · p50 / p95</h3>'
                     f'<table><tr><th>指标</th><th>基线 {h(before["file"])}</th>'
                     f'<th>候选 {h(after["file"])}</th><th>候选减基线</th></tr>')
        for key, pair in comparison["metrics"].items():
            change = cell(pair["delta"]) if "delta" in pair else h(pair["reason"])
            parts.append(f'<tr><td>{h(key)}</td><td>{cell(pair["before"])}</td>'
                         f'<td>{cell(pair["after"])}</td><td>{change}</td></tr>')
        parts.append("</table></article>")
    parts.append("</main></body></html>")
    return "\n".join(parts).encode()


def _manifest(files):
    return "".join(f"{_digest(files[name])}  {name}\n" for name in sorted(files)).encode()


def _package(data, attachments):
    _require(len(attachments) <= MAX_FILES, "Too many attachments")
    report, files, runs = _project(data), {}, defaultdict(list)
    remaining = TOTAL_LIMIT
    for number, path in enumerate(attachments, 1):
        suffix = path.suffix.lower()
        _require(suffix in (".png", ".jpg", ".jpeg", ".json"), "Expected a PNG, JPEG or JSON attachment")
        # Repeated 48 MP runs can record thousands of checks on a timeout.
        # Raw JSON is never exported. Keep the aggregate input budget while
        # bounding both screenshots and each published member individually.
        raw = _read(path, remaining if suffix == ".json" else min(FILE_LIMIT, remaining))
        remaining -= len(raw)
        if suffix == ".json":
            item = _attachment(_parse(raw), runs)
            content = _json(item)
        else:
            item = {"kind": "screenshot"}
            content = _png(raw) if suffix == ".png" else _jpeg(raw)
        suffix = ".jpg" if suffix == ".jpeg" else suffix
        name = f"assets/{number:02d}{suffix}"
        files[name] = content
        report["attachments"].append(dict(item, file=name, sha256=_digest(content)))
    report["performance"] = list(_comparisons(runs))
    files["report.json"] = _json(report)
    files["index.html"] = _html(_parse(files["report.json"]))
    files["SHA256SUMS"] = _manifest(files)
    _require(all(len(member) <= FILE_LIMIT for member in files.values()), "Oversized bundle member")
    _require(sum(map(len, files.values())) <= TOTAL_LIMIT, "Bundle exceeds the size limit")
    return files


_ERRORS = (OSError, KeyError, TypeError, AttributeError, ArithmeticError, IndexError, RecursionError,
           struct.error, zlib.error, zipfile.BadZipFile, RuntimeError, ImportError)


def _archive(files):
    # Stored entries keep input limits meaningful and produce the same ZIP on all hosts.
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        for name, raw in sorted(files.items()):
            info = zipfile.ZipInfo(name)
            info.create_system = 3
            info.external_attr = (stat.S_IFREG | 0o644) << 16
            archive.writestr(info, raw)
    return stream.getvalue()


def write_bundle(output: Path, data: dict, attachments: list[Path]) -> None:
    """Publish once, without replacing existing files, even if two exporters race."""
    try:
        _require(output.suffix.lower() == ".zip" and not os.path.lexists(output),
                 "Choose a new .zip file for the evidence bundle")
        _check_path(output)
        files = _package(data, attachments)
        output.parent.mkdir(parents=True, exist_ok=True)
        _check_path(output.parent)
        with tempfile.TemporaryDirectory(dir=output.parent) as folder:
            staged = Path(folder) / "evidence.zip"
            staged.write_bytes(_archive(files))
            verify_bundle(staged)
            os.link(staged, output)
    except _ERRORS as error:
        raise ValueError("Could not create the evidence bundle") from error


def verify_bundle(path: Path) -> dict:
    """Check format and byte integrity offline. The checksum list is not a signature."""
    try:
        raw = _read(path, TOTAL_LIMIT + 4096)
        # Limit the central directory before zipfile creates one object per
        # entry. Canonical bundles have no archive comment or ZIP64 extensions.
        magic, entries, size, offset, comment = struct.unpack_from("<4s6xHIIH", raw, len(raw) - 22)
        _require(magic == b"PK\x05\x06" and not comment and entries <= MAX_FILES + 3
                 and size <= 4096 and offset + size == len(raw) - 22, "Unexpected ZIP directory")
        with zipfile.ZipFile(io.BytesIO(raw)) as archive:
            entries = archive.infolist()
            _require(len(entries) <= MAX_FILES + 3 and not archive.comment)
            files = {}
            for entry in entries:
                name = entry.filename
                _require(name not in files and entry.orig_filename == name and
                         (name in ("index.html", "report.json", "SHA256SUMS") or ASSET.fullmatch(name)),
                         "Unexpected archive member")
                _require(entry.compress_type == zipfile.ZIP_STORED and entry.file_size == entry.compress_size
                         and entry.file_size <= FILE_LIMIT and not entry.flag_bits
                         and stat.S_ISREG(entry.external_attr >> 16) and not entry.extra and not entry.comment)
                files[name] = archive.read(entry)
        _require(_archive(files) == raw, "Non-canonical archive data")
        checksums = files.pop("SHA256SUMS")
        _require(checksums == _manifest(files), "Evidence checksum mismatch")
        report = _parse(files.pop("report.json"))
        _require(report["schema"] == SCHEMA)
        # Rebuild commands and platform claims from the same allowlist used on export.
        # A fresh checksum alone cannot make arbitrary instructions safe to display.
        records = {name: dict(row, fixtures=row.get("harness_sha256", {}))
                   for name, row in report["records"].items()}
        projected = _project(dict(report, schema=1, records=records))
        for field in ("attachments", "performance"):
            projected[field] = report[field]
        _require(projected == report, "Unexpected evidence fields or provenance")
        page = files.pop("index.html")
        for item in report["attachments"]:
            name = item["file"]
            content = files.pop(name)
            _require(ASSET.fullmatch(name) and item["sha256"] == _digest(content))
            if name.endswith(".json"):
                _require(item["kind"] in ("photo", "performance", "unverified"))
                asset = {k: v for k, v in item.items() if k not in ("file", "sha256")}
                if item["kind"] == "unverified":
                    _require(item["declared_status"] in STATES and
                             asset == dict(_identity(item), kind="unverified", declared_status=item["declared_status"]))
                _require(content == _json(asset))
            else:
                _require(item["kind"] == "screenshot")
                _require((_png(content) if name.endswith(".png") else _jpeg(content)) == content)
        _verify_comparisons(report)
        _require(not files and page == _html(report), "Evidence page does not match report")
        return report
    except _ERRORS as error:
        raise ValueError("Could not verify the evidence bundle") from error
