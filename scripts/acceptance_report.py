"""Recheck the selected checkout's receipts. Never promote an old benchmark or an unrun case."""
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import sys
import tempfile
import tomllib

from acceptance_bundle import write_bundle
import behavior_walk as walk
import run_evidence as evidence
from media_receipts import measurement
from rust_tests import PLUGIN_SUITES

ROOT = Path(__file__).resolve().parents[1]
# Reuse the very same domain checks as the producers, without running their main functions.
CI = runpy.run_path(str(ROOT / "scripts/run-plugin-v2-ci.py"))
AB = runpy.run_path(str(ROOT / "scripts/test-ab-playback.py"))
FOLDER = runpy.run_path(str(ROOT / "scripts/test-folder-skips.py"))
PHOTOS = runpy.run_path(str(ROOT / "scripts/test-photo-mode.py"))
CULLING = runpy.run_path(str(ROOT / "scripts/test-photo-culling.py"))
PIPELINE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
DETAIL = runpy.run_path(str(ROOT / "scripts/test-photo-detail.py"))
PHOTO_MATRIX = runpy.run_path(str(ROOT / "scripts/test-photo-matrix.py"))
PLAYBACK = runpy.run_path(str(ROOT / "scripts/test-plugin-v2-playback.py"))
TRANSPORT = runpy.run_path(str(ROOT / "scripts/test-plugin-v2-transport.py"))
PLUGINS = ("jit-smoke", "ignored-tests")
MATRIX_RECORDS = (*PLUGINS, "adaptive-receipt", "transport-receipt", "ab-receipt")
COLLECTION = {
    "photo-reading": "Width-fit and scrolling, transparency, unreadable files, capture dates and shuffled playback.",
    "photo-previews": "JPEG XL and DNG pixels, verified embedded previews and recovery from corrupt files.",
    "photo-animation": "Looping, pause, resume, frame composition and returning to still photos.",
    "photo-gallery": "Virtual rows, navigation, filtered selections and return from a full-size photo.",
    "photo-transfer": "Oriented pixels, file references and exporting without overwriting existing files.",
}
RECORDS = (*MATRIX_RECORDS, "folder-skips", "photo-mode", "photo-culling", "photo-pipeline", "photo-matrix", "photo-detail",
           *COLLECTION, walk.KIND)
ARCHIVES = ("plugin-v2-windows-jit-2026-11-24.json", "plugin-v2-windows-4k-transport-2026-11-25.json")

# These are the reviewed observations, not a baseline count. Manual inventory rows
# and unrelated future tests confer no coverage just by appearing in a green run.
CASES = {
    "lib": {
        "tests::guest_contracts::rust_and_c_share_decimal_and_ownership_vectors": "A02",
        "tests::guest_contracts::control_io_and_dead_loop_do_not_block_four_stream_reads": "A03",
        "tests::guest_contracts::cancelling_does_not_release_running_io_quota_early": "A04 A10",
        "tests::guest_contracts::random_access_relay_refresh_preserves_inflight_context_and_cancellation": "A07 A09",
        "tests::guest_contracts::multi_window_enforces_isolation_cancellation_and_four_window_cap": "A04 A10",
        "tests::guest_contracts::individual_source_request_cancel_survives_async_callbacks_without_cancelling_its_neighbor": "A04",
    },
    "plugin_v2_contracts": {
        "installed_guest_persists_state_without_read_state_and_cannot_receive_local_snapshot": "A04",
        "admitted_playback_survives_request_cancel_and_control_timeout_until_explicit_stop": "A03 A04",
        "coordinator_routes_live_source_requests_and_stops_stream_on_window_close": "A04",
    },
    "plugin_v2_read_memory": {
        "completed_wasm_reads_do_not_accumulate_unaccounted_host_memory": "A10",
    },
    "plugin_v2_examples": {
        "user_packages_provide_theme_timer_and_real_random_access_pcm": "A07",
    },
    "plugin_v2_official": {
        "bootstrap::embedded_distribution_bootstraps_before_window_start_and_respects_disabled_plugins": "A14 L-08",
        "webdav::official_webdav_wasm_requires_host_consent_and_preserves_sources_across_reopen": "A05 A14",
        "webdav_config::official_webdav_long_named_connection_can_be_saved_and_edited": "A14",
        "official_guides_wasm_supports_concurrent_windows_and_persists_state_across_reopen": "A14",
    },
}
SCOPES = {
    "jit-smoke": "A15 L-03",
    "adaptive-receipt": "A08",
    "ab-receipt": "A13 L-06",
    "transport-receipt": "A07 A15 L-04",
}


def requirements() -> dict:
    """Read the actual numbered obligations and retain version-specific source line references."""
    rows = {}
    for name, prefix, count in (("PLUGIN_V2_ARCHITECTURE.md", "A", 15), ("TESTING.md", "L-", 9)):
        path = ROOT / "docs" / name
        ids = {f"{prefix}{i:02d}" for i in range(1, count + 1)}
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if not line.startswith("| "):
                continue
            cells = [cell.strip() for cell in line.strip("|").split("|")]
            code, _, title = cells[0].replace("`", "").partition(" ")
            if code not in ids:
                continue
            if code in rows or len(cells) != (3 if prefix == "A" else 7):
                raise ValueError(f"Unexpected acceptance table entry {code}")
            rows[code] = {"title": title or cells[1], "requirement": cells[-1], "scenario": cells[1],
                          "reference": f"docs/{name}#L{number}"}
        if ids - rows.keys():
            raise ValueError(f"Incomplete acceptance table in docs/{name}")
    return rows


def _matches(path: Path, sha: str) -> bool:
    return not path.is_symlink() and path.is_file() and evidence.file_sha256(path) == sha


def _profile(target: Path, mode: str) -> Path:
    return ROOT / Path(os.environ.get("CARGO_TARGET_DIR", "").strip() or target) / mode


def _harness(target: Path, mode: str, crate: str, suite: str, digest: str) -> bool:
    # Match recorded bytes, never choose the most recent file in a reused target directory.
    if not all(re.fullmatch("[a-z0-9_-]+", s) for s in (crate, suite)):
        return False
    stem = (crate if suite == "lib" else suite).replace("-", "_")
    suffix = r"\.exe" if os.name == "nt" else ""
    profile = _profile(target, mode)
    # Cargo 1.100 also emits test executables in build/<crate>/<hash>/out/.
    for pattern in (f"deps/{stem}-*", f"build/{crate}/*/out/{stem}-*"):
        for path in profile.glob(pattern):
            if re.fullmatch(stem + "-[a-f0-9]+" + suffix, path.name) and _matches(path, digest):
                return True
    return False


def _inventory(target: Path, fixtures: dict, rows: list) -> dict:
    inventory, passed = {}, {}
    for row in rows:
        key = row["crate"], row["target"]
        inventory.setdefault(key, set()).add(row["test"])
        if "suite" in row:
            if (row["suite"] not in PLUGIN_SUITES or (*key, row["test"]) in CI["MANUAL_TESTS"]
                    or (row["suite"] == "lib" and not row["test"].startswith("tests::guest_contracts::"))):
                raise ValueError("unknown or manual-only suite case")
            passed.setdefault(row["suite"], set()).add(row["test"])
    # Rebuild canonical records to reject duplicates, cross-crate credit, unregistered
    # manual rows and attempts to recast a manual benchmark as executed.
    if (rows != CI["audit_ignored"](inventory, passed)
            or not all(test in inventory.get((crate, suite), ()) for crate, suite, test in CI["MANUAL_TESTS"])
            or not all(names.keys() <= passed.get(suite, set()) for suite, names in CASES.items())):
        raise ValueError("incomplete or inconsistent inventory")
    prebuilt = os.environ.get("IRIS_V2_PREBUILT_FIXTURES", "").strip()
    examples = Path(prebuilt) / "examples" if prebuilt else target / "plugin-v2/examples"
    contracts = Path(prebuilt) / "contracts" if prebuilt else target / "v2-contracts"
    rust = contracts if prebuilt else contracts / "rust/wasm32-unknown-unknown/release"
    files = [contracts / "contract-c.wasm", rust / "iris_v2_contract_guest.wasm"]
    for manifest in (ROOT / "examples/plugins").glob("*/plugin.json"):
        files.append(examples / (json.loads(manifest.read_bytes())["id"] + ".irisplugin"))
    if any(not _matches(file, fixtures[file.name]) for file in files):
        raise ValueError("guest fixture mismatch")
    required = {file.name for file in files}
    for name in ("iris.guides.irisplugin", "iris.webdav.irisplugin"):
        # Native guard builds and canonical container archives may differ byte-for-byte.
        if not any(_matches(folder / name, fixtures[name]) for folder in
                   (ROOT / "Resources/Plugins", target / "plugin-v2/official")):
            raise ValueError("official package mismatch")
        required.add(name)
    for crate, suite in inventory:
        key = f"harness.{crate}.{suite}"
        if not _harness(target, "debug", crate, suite, fixtures[key]):
            raise ValueError("test harness mismatch")
        required.add(key)
    manual = len(CI["MANUAL_TESTS"])
    return {"summary": f"{len(rows) - manual} plugin cases passed, {manual} manual cases not run by this driver",
            "fixtures": {name: fixtures[name] for name in sorted(required)}}


def _verify(target: Path, meta: dict, raw) -> dict:
    kind, fixtures = meta["kind"], meta["fixtures"]
    if kind == "ignored-tests":
        return _inventory(target, fixtures, raw)
    if kind in ("jit-smoke", "folder-skips", "photo-mode", "photo-matrix", *evidence.PHOTO_INPUTS, walk.KIND):
        binary = _profile(target, meta["build_mode"]) / ("iris.exe" if os.name == "nt" else "iris")
        if not _matches(binary, meta["executable_sha256"]):
            raise ValueError("host identity mismatch")
    if kind == walk.KIND:
        walk.verify_observations(raw, meta["platform"])
        # The walk discards its private inputs. Recreate them instead of trusting
        # two matching declarations of the same digests in the receipt pair.
        with tempfile.TemporaryDirectory(prefix="iris-walk-check-") as folder:
            expected = {p.name: evidence.file_sha256(p) for p in walk.fixtures(Path(folder))}
        if fixtures != expected:
            raise ValueError("walk fixture mismatch")
        primary = raw["trials"][0]
        observed = dict(seed=raw["seed"], steps=len(primary["frames"]))
        if raw["status"] == "failed":
            fault = raw["failure"]
            observed.update(failure=fault, shortest=raw["shortest"])
            outcome = {"displayed-content": "displayed card", "committed-index": "committed index",
                       "media-reloaded": "observed media generation"}[fault["check"]]
            replay = raw["trials"][1]
            detail = {
                "reproduced": "reproduced the same failure at this step",
                "passed": "passed through this step",
                "incomplete": f"incomplete ({replay.get('reason')})",
                "different": "differed in step or outcome",
            }[walk.replay_outcome(replay, meta["platform"], fault)]
            summary = (f"Seed {raw['seed']}, step {observed['steps']} ({fault['action']}) "
                       f"{outcome} {fault['actual']} instead of {fault['expected']}. Replay {detail}.")
        else:
            control = raw["control"]
            observed.update(control=control, control_steps=len(raw["trials"][1]["frames"]))
            summary = (f"Seed {raw['seed']}, {observed['steps']} steps with synthetic input in two windows. "
                       f"Opposite-target control detected card {control['actual']} instead of {control['expected']}.")
        return {"summary": summary, "observations": observed}
    if kind in COLLECTION:
        observed = raw["observations"]
        suite = runpy.run_path(str(ROOT / f"scripts/test-{kind}.py"))
        if kind in {"photo-transfer", "photo-previews", "photo-reading"}:
            suite["verify_observations"](observed, meta["platform"])
        else:
            suite["verify_observations"](observed)
        return {"summary": COLLECTION[kind], "observations": observed}
    if kind == "photo-detail":
        observed = raw["observations"]
        DETAIL["verify_observations"](observed)
        times = {key: observed[key] for key in ("ack_ms", "ready_upper_ms", "visible_upper_ms")}
        return {"summary": f'Centered 1:1 single-pixel detail verified. First matching capture within '
                           f'{times["visible_upper_ms"]:.1f} ms.',
                "observations": times}
    if kind == "photo-matrix":
        measured = PHOTO_MATRIX["verify_observations"](raw["observations"], meta["platform"])
        if set(fixtures) - {"display"} != PHOTO_MATRIX["expected_fixtures"](measured):
            raise ValueError("missing matrix digests")
        subset = "portable subset without HEIC and wide gamut" if measured["portable"] else "including HEIC and ICC"
        pair = "case-sensitive pair included" if measured["case_pair"] else "case-sensitive pair not run"
        return {"summary": f'{measured["frames"]} screenshot states, {measured["native"]} native, '
                           f'{measured["fallback"]} fallback, {measured["rejected"]} rejected. '
                           f'Max channel error {measured["max_error"]}, {subset}, {pair}.',
                "observations": measured}
    if kind == "photo-pipeline":
        observed = raw["observations"]
        PIPELINE["verify_observations"](observed, meta["platform"])
        return {"summary": "Native photos, screen samples, side-by-side comparison, hold to inspect, 100 queued keys, "
                           "private mode, replacement and disconnection verified.",
                "observations": observed}
    if kind == "photo-culling":
        observed = raw["observations"]
        CULLING["verify_observations"](observed)
        if type(observed["windows"]) is not int:
            raise ValueError("invalid photo window count")
        return {"summary": "Photo rating and colour filters, auto-advance, undo and redo, "
                           "two-window conflicts and private mode verified.",
                "observations": observed}
    if kind == "photo-mode":
        observed = raw["observations"]
        PHOTOS["verify_observations"](observed)
        return {"summary": f"Photo controls, ratings, equal-size frame changes and mixed-media slideshow, "
                           f"{observed['thumbnails']} thumbnails, "
                           f"double-click anchor error {observed['anchor_error_px']:.3f} source px. "
                           "Verified 1:1 on a 32 px icon and a downscaled 40000 px panorama.",
                "observations": observed}
    if kind == "folder-skips":
        observed = raw["observations_seconds"]
        FOLDER["verify_observations"](observed)
        return {"summary": f"Folder playback opened at {observed['intro']:.2f}s, "
                           f"outro {observed['before_outro']:.2f}s to EOF {observed['after_outro']:.2f}s. "
                           "Manual seeks, nested folder, privacy and unchanged media checked.",
                "observations_seconds": observed}
    if kind == "jit-smoke":
        CI["verify_smoke_output"](raw)
        # The wire version is independent of the Rust crate's SemVer.
        source = (ROOT / "crates/iris-api/src/lib.rs").read_text(encoding="utf-8")
        versions = re.findall(r'^pub const PLUGIN_API_VERSION: &str = "([^"]+)";$', source, re.MULTILINE)
        if versions != [raw["api_version"]] or meta["build_mode"] != "debug":
            raise ValueError("host identity mismatch")
        return {"summary": "Two embedded Pulley64 plugins compiled, cached and called in one debug process",
                "timings_ms": {row["plugin"]: {k: v for k, v in row.items() if k.endswith("_ms")}
                               for row in raw["plugins"]}}

    folder = target / "v2-contracts"
    if (raw["platform"].split("-", 1)[0].lower() != meta["platform"]
            or not _harness(target, meta["build_mode"], "iris-app", "player_scoped_plugin", meta["executable_sha256"])):
        raise ValueError("media host mismatch")
    if kind == "adaptive-receipt":
        files = fixtures.keys() - {"reference.mp4", "hls.m3u8"}
        if (not files or not {"reference.mp4", "hls.m3u8"} <= fixtures.keys()
                or any(not re.fullmatch(r"hls-[0-9]{2}\.ts", name) for name in files)
                or not evidence.DIGEST.fullmatch(raw["ffmpeg_sha256"])
                or not all(_matches(folder / "adaptive" / name, sha) for name, sha in fixtures.items())):
            raise ValueError("HLS fixture mismatch")
        PLAYBACK["verify_playback"](raw["output"])
        value = measurement(raw["output"], PLAYBACK["HLS_TEST"],
                            "hls.m3u8: native decode/seek passed; null output |avsync| p95=")
        return {"summary": f"Synthetic HLS decode and seek, null output, absolute A/V sync p95 {value}"}

    fixture = raw["fixture"]
    machine = raw["machine"].lower()
    if {"aarch64": "arm64", "amd64": "x86_64"}.get(machine, machine) != meta["arch"]:
        raise ValueError("media architecture mismatch")
    if kind == "ab-receipt":
        observed = AB["verify_ab"](raw, meta["elapsed_seconds"])
        if (observed != raw["measurements"]
                or not _matches(folder / "ab-loop/reference.mp4", fixture["sha256"])):
            raise ValueError("A-B evidence mismatch")
        errors = ", ".join(f"{r['start_error_ms']:+d}/{r['end_error_ms']:+d}" for r in observed["loops"])
        return {"summary": f"Native A/B event errors (ms) {errors}, 40 ms/frame, 5 ms polling, "
                           f"max event gap {observed['max_event_gap_ms']} ms. "
                           "Marker reopened in a new process, source unchanged. Audio cuts unmeasured.",
                "measurements": observed, "timeline": fixture["timeline"]}

    reference = folder / "transport-4k/reference.mp4"
    rss = raw["peak_rss_bytes"]
    if (not _matches(reference, fixture["sha256"]) or reference.stat().st_size != fixture["bytes"]
            or json.loads(reference.with_name("fixture.json").read_bytes()) != fixture
            or type(fixture["peak_one_second_bytes"]) is not int
            or max(fixture["packet_bytes_per_second"].values()) != fixture["peak_one_second_bytes"]
            or (fixture["width"], fixture["height"], fixture["codec"]) != (3840, 2160, "h264")
            or not all(evidence.DIGEST.fullmatch(fixture[key]) for key in ("ffmpeg_sha256", "ffprobe_sha256"))
            or type(rss) is not int or rss <= 0):
        raise ValueError("transport fixture mismatch")
    measured = TRANSPORT["verify_transport"](raw["output"], fixture, meta["build_mode"] == "debug",
                                              meta["elapsed_seconds"], require_paced_budget=False)
    if measured != raw["transport"]:
        raise ValueError("transport log mismatch")
    paced, budget = measured["paced_bytes_per_second"], measured["target_bytes_per_second"]
    return {"status": "passed" if paced >= budget else "failed",
            "summary": f"4K loopback {measured['elapsed_seconds']:.1f}s, {len(measured['samples'])} reads, "
                       f"paced {paced:.2f} B/s, target {budget:.2f} B/s, peak RSS {rss} B, "
                       "zero transport deadline misses, player underruns unmeasured",
            "peak_one_second_bytes": fixture["peak_one_second_bytes"],
            "target_bytes_per_second": measured["target_bytes_per_second"],
            "paced_bytes_per_second": measured["paced_bytes_per_second"],
            "minimum_fetch_bytes_per_second": min(sample["bytes_per_second"] for sample in measured["samples"]),
            "peak_rss_bytes": rss}


def _record(target: Path, kind: str, origin: dict) -> dict:
    path = target / ("v2-ci" if kind in PLUGINS else "v2-contracts") / f"{kind}.json"
    item = {"path": "target/" + path.relative_to(target).as_posix(), "command": evidence.command_for(kind, origin["platform"])}
    try:
        meta, raw = evidence.load_evidence(path, kind)
    except FileNotFoundError:
        return dict(item, status="invalid" if path.exists() else "not_run",
                    summary="Missing provenance" if path.exists() else "No run recorded")
    except (OSError, ValueError, RecursionError):
        return dict(item, status="invalid", summary="Malformed, incomplete or changed record")
    # Only project safe fields into the public report. Raw media logs, machine
    # descriptions and any unrecognized keys stay local.
    for key in ("command", "source_commit", "source_dirty", "platform", "arch", "run_id", "run_attempt",
                "build_mode", "started_at", "elapsed_seconds", "result_sha256", "executable_sha256"):
        item[key] = meta[key]
    if origin["source_commit"] and meta["source_commit"] and meta["source_commit"] != origin["source_commit"]:
        return dict(item, status="historical", summary="Different source commit")
    if (origin["source_dirty"] is not False or not origin["source_commit"] or origin["ci_verified"] is False
            or any(meta[key] != origin[key] for key in ("source_commit", "source_dirty", "platform", "arch",
                                                        "run_id", "run_attempt"))
            or datetime.fromisoformat(meta["started_at"]) > datetime.now(timezone.utc)):
        return dict(item, status="invalid", summary="Unverified checkout, platform or run identity")
    # A completed counterexample carries observations to verify even on failure.
    if raw is None or meta["status"] == "skipped":
        reason = meta["reason"]
        if reason not in {"source-unavailable", "unexpected-ci-source", "invalid-ci-identity", "source-changed",
                          "input-changed", "result-changed", "incomplete-run", "interrupted", "missing-input",
                          "timeout", "process-failed", "run-failed", "workspace-inventory-not-run",
                          "unsupported-platform", "desktop-permission-required", "control-inconclusive"}:
            reason = "No verified result"
        return dict(item, status=meta["status"], summary=reason)
    try:
        facts = _verify(target, meta, raw)
    except (OSError, KeyError, TypeError, ValueError, RuntimeError, ArithmeticError, AttributeError, IndexError):
        return dict(item, status="invalid", summary="Result, binary or fixture verification failed")
    facts.setdefault("fixtures", meta["fixtures"])
    return {**item, "status": meta["status"], **facts}


def _history() -> list:
    result = []
    for name in ARCHIVES:
        item = {"path": "docs/benchmarks/" + name, "status": "historical"}
        try:
            data = (ROOT / item["path"]).read_bytes()
            commit = json.loads(data)["source_commit"]
            if not evidence.COMMIT.fullmatch(commit):
                raise ValueError("invalid archive source")
            item.update(source_commit=commit, result_sha256=hashlib.sha256(data).hexdigest())
        except (OSError, TypeError, ValueError, KeyError):
            item["status"] = "unavailable"
        result.append(item)
    return result


def collect(target: Path) -> dict:
    commit, dirty = evidence.source_state(ROOT)
    system, arch = evidence.host()
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    ci = os.environ.get("GITHUB_ACTIONS") == "true"
    identity = [os.environ.get(key, "") if ci else None for key in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT")]
    valid_ci = not ci or (all(evidence.RUN_NUMBER.fullmatch(v) for v in identity)
                          and os.environ.get("GITHUB_SHA") == commit)
    if not valid_ci:
        identity = [None, None]
    origin = {"version": version, "source_commit": commit, "source_dirty": dirty, "platform": system, "arch": arch,
              "run_id": identity[0], "run_attempt": identity[1], "ci_verified": valid_ci if ci else None}
    records = {kind: _record(target, kind, origin) for kind in RECORDS}
    smoke, audit = (records[kind] for kind in PLUGINS)
    if (smoke.get("started_at") != audit.get("started_at") or smoke["status"] != "passed"
            or audit["status"] not in ("passed", "skipped")):
        for row in (smoke, audit):
            if row["status"] == "passed":
                row.update(status="invalid", summary="Plugin records do not belong to one successful invocation")
                row.pop("timings_ms", None)
                row.pop("fixtures", None)

    matrix = requirements()
    for code, row in matrix.items():
        cases = [f"{suite}/{name}" for suite, tests in CASES.items() for name, ids in tests.items()
                 if code in ids.split()]
        sources = [kind for kind, ids in SCOPES.items() if code in ids.split()]
        if cases:
            sources.append("ignored-tests")
        if code == "L-01":
            sources = list(MATRIX_RECORDS)
        states = {records[kind]["status"] for kind in sources}
        status = next((state for state in ("invalid", "failed") if state in states),
                      "partial" if "passed" in states else "not_run")
        row.update(status=status, records=sources,
                   observed_cases=cases if audit["status"] == "passed" else [])
    history = _history()
    if evidence.source_state(ROOT) != (commit, dirty):
        raise ValueError("Checkout changed while preparing the report")
    return {"schema": 1, **origin, "records": records, "matrix": matrix, "history": history}


def markdown(data: dict) -> str:
    run = "invalid CI" if data["ci_verified"] is False else (data["run_id"] or "local")
    lines = [f"## Iris v{data['version']} 验收记录", "",
             f"提交 `{data['source_commit'] or 'unavailable'}` · 工作树有改动 `{data['source_dirty']}` · "
             f"{data['platform']}/{data['arch']} · run {run} · attempt {data['run_attempt'] or '—'}",
             "", "### 本次记录", ""]
    for kind, row in data["records"].items():
        lines.append(f"- **{kind}** · `{row['status']}` · {row['summary']}")
        lines.append(f"  - `{row['command']}`")
        if row.get("source_commit") and row["source_commit"] != data["source_commit"]:
            lines.append(f"  - 历史提交 `{row['source_commit']}`")
        if row.get("result_sha256"):
            lines.append(f"  - `{row['path']}` · SHA-256 `{row['result_sha256']}`")
        if row.get("timings_ms"):
            for name, times in row["timings_ms"].items():
                lines.append(f"  - `{name}` · 编译 {times['compile_ms']} ms · 实例化 {times['instantiate_ms']} ms")
        if row.get("executable_sha256"):
            lines.append(f"  - `{row['build_mode']}` · 可执行文件 SHA-256 `{row['executable_sha256']}`")
    lines += ["", "### 验收矩阵", "",
              "`partial` 仅覆盖部分条件。关联记录失败或校验无效时，保留对应状态。"
              "未取得当前提交证据的项目列为 `not_run`。各项仍需按文档独立验收。", "",
              "| 编号与项目 | 证据状态 | 关联记录 | 完成条件 |", "|---|---|---|---|"]
    for code, row in data["matrix"].items():
        ref = row["reference"]
        link = f"https://github.com/Alpenl/iris/blob/{data['source_commit']}/{ref}" if data["source_commit"] else ref
        lines.append(f"| [{code}]({link}) {row['title']} | `{row['status']}` | "
                     f"{', '.join(row['records']) or '—'} | {row['requirement']} |")
    cases = {test: [] for row in data["matrix"].values() for test in row["observed_cases"]}
    for code, row in data["matrix"].items():
        for test in row["observed_cases"]:
            cases[test].append(code)
    if cases:
        lines += ["", "<details><summary>本轮专项实际通过的关联用例</summary>", ""]
        lines.extend(f"- `{test}` · {', '.join(ids)}" for test, ids in cases.items())
        lines += ["", "</details>"]
    lines += ["", "### 历史归档（不计入本轮）", ""]
    for row in data["history"]:
        lines.append(f"- `{row['path']}` · `{row.get('source_commit', 'unavailable')}`")
    return "\n".join(lines) + "\n"


def _check_destinations(data, output, bundle, summary, attachments):
    """Validate all output names together, before publishing or appending anything."""
    if not (output or bundle or summary):
        return
    sources = [ROOT / row["path"] for row in [*data["records"].values(), *data["history"]]]
    sources += list(map(evidence.evidence_path, sources))
    if summary is None and os.environ.get("GITHUB_STEP_SUMMARY"):
        sources.append(Path(os.environ["GITHUB_STEP_SUMMARY"]))
    for mode in ("debug", "release"):
        profile = _profile(ROOT / "target", mode)
        sources.append(profile / ("iris.exe" if os.name == "nt" else "iris"))

    def key(path):
        try:
            resolved = path.resolve()
        except RuntimeError as error:
            raise ValueError("Unable to resolve an output path") from error
        return Path(str(resolved).casefold()) if sys.platform == "darwin" else resolved

    reserved = {key(path) for path in (*sources, *attachments)}
    for path in (output, bundle, summary):
        if path is None:
            continue
        if (path.is_symlink() or (path.exists() and (not path.is_file() or path.stat().st_nlink != 1))
                or any(p.exists() and not p.is_dir() for p in path.parents)):
            raise ValueError("Report destinations must be private regular files")
        location = key(path)
        if any(location.is_relative_to(other) or other.is_relative_to(location) for other in reserved):
            raise ValueError("Report outputs must be distinct from evidence, attachments and each other")
        reserved.add(location)


def report(output: Path | None, fmt: str | None, github_summary: bool, require_plugins: bool,
           require_photo: bool = False, *, require_culling: bool = False, require_collection: bool = False,
           require_pipeline: bool = False, require_matrix: bool = False, require_detail: bool = False,
           require_behavior: bool = False, bundle: Path | None = None, attachments: list[Path] | None = None) -> int:
    attachments = attachments or []
    if attachments and bundle is None:
        raise ValueError("--attach requires --bundle")
    summary = None
    if github_summary:
        path = os.environ.get("GITHUB_STEP_SUMMARY")
        if not path:
            raise ValueError("GITHUB_STEP_SUMMARY is unset")
        summary = Path(path)
        if not summary.parent.is_dir():
            raise ValueError("GITHUB_STEP_SUMMARY directory is missing")
    data = collect(ROOT / "target")
    _check_destinations(data, output, bundle, summary, attachments)
    md = markdown(data)
    if fmt is None:
        fmt = "json" if output and output.suffix == ".json" else "markdown"
    text = json.dumps(data, ensure_ascii=False, indent=2, allow_nan=False) + "\n" if fmt == "json" else md
    if bundle is not None:
        write_bundle(bundle, data, attachments)
    if output is None:
        print(text, end="")
    else:
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
            staged = Path(tmp) / "report"
            staged.write_text(text, encoding="utf-8", newline="\n")
            staged.replace(output)
    if summary is not None:
        with summary.open("a", encoding="utf-8", newline="\n") as stream:
            stream.write(md)
    records = data["records"]
    failed = any(row["status"] in ("failed", "invalid") for row in records.values())
    missing_plugins = require_plugins and any(records[name]["status"] != "passed" for name in PLUGINS)
    missing_photo = require_photo and records["photo-mode"]["status"] != "passed"
    missing_culling = require_culling and records["photo-culling"]["status"] != "passed"
    missing_pipeline = require_pipeline and records["photo-pipeline"]["status"] != "passed"
    missing_matrix = require_matrix and records["photo-matrix"]["status"] != "passed"
    missing_detail = require_detail and records["photo-detail"]["status"] != "passed"
    missing_collection = require_collection and any(records[k]["status"] != "passed" for k in COLLECTION)
    missing_behavior = require_behavior and records[walk.KIND]["status"] != "passed"
    return int(failed or missing_plugins or missing_collection or missing_photo or missing_culling or missing_pipeline
               or missing_matrix or missing_detail or missing_behavior)
