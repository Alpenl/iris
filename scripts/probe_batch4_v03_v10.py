#!/usr/bin/env python3
"""V03 (M3-1c + M3-2h single-control change replay) and V10 (M0-6h + M3-2e joint scenario) probe harness.

Pure Python standard library only (runs identically on macOS Python 3 and
Windows Vicon embedded Python 3.12). NEVER modifies the live repository
checkout; all V03 source mutations and rebuilds happen strictly inside a
disposable off-repo `--work-dir`.

Subcommands:
  v03  Replay single native-control UI edit before/after on a disposable
       off-repo copy of the repository, proving contract/SDK/reference and
       signed-package SHA-256 digests stay byte-identical, `api_version` /
       `min_iris_version` / permissions are unchanged (not re-prompted),
       signed packages run identically BEFORE and AFTER, and a semantic
       contract break IS caught and rejected.
  v10  Exercise the V10 joint architecture scenario against the ordinary
       desktop binary and desktop test binary (background music + dual-window
       media key isolation + multi-track audio switch & reorder rejecting
       stale callbacks with `StaleHandle` + native feed prepend/reorder/stable
       locator + attachment auto-pause/resume & manual-pause preservation +
       zero WebView dependency + optional real WebDAV PDF & `--windows-uia`).
"""
from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import zipfile

if __package__:
    from . import probe_batch3_plugins as b3
    from . import probe_batch4_webdav_v02 as b4_webdav
    from . import rust_tests
else:
    import probe_batch3_plugins as b3
    import probe_batch4_webdav_v02 as b4_webdav
    import rust_tests


REPO_ROOT = Path(__file__).resolve().parents[1]

# Isolated native-control visual spacing tweak in `apps/desktop/src/ui/controls.rs`.
# Changes ONLY the gap between transport footer groups (12px -> 14px) without
# touching any public contract, ARIA role, AutomationId, api_version, or permission.
V03_CONTROL_FILE = Path("apps/desktop/src/ui/controls.rs")
V03_CONTROL_BEFORE = (
    "            .px(px(pad_x))\n"
    "            .gap(px(if vis.compact { 6. } else { 12. }))\n"
)
V03_CONTROL_AFTER = (
    "            .px(px(pad_x))\n"
    "            .gap(px(if vis.compact { 6. } else { 14. }))\n"
)

# Exact non-ignored tests run on BOTH BEFORE and AFTER desktop binaries during V03
# to confirm native controls accessibility AND unchanged-permission non-reprompt behavior.
V03_DESKTOP_INVARIANT_TESTS: tuple[str, ...] = (
    "ui::controls::tests::accessibility_uses_absolute_seconds_and_percent_with_the_advertised_bounds",
    "ui::controls::tests::slider_maps_only_the_visible_track_and_time_preserves_hours",
    "ui::controls::tests::live_clock_exposes_elapsed_text_through_accesskit_value_for_role_label",
    "ui::plugins::offline::package::tests::update_distinguishes_removed_permissions_and_changes_to_existing_access",
    "ui::plugins::activation::tests::m0_6a_declarative_and_scripted_controls_share_validation_aria_permission_and_staleness_rules",
)

# Exact non-ignored V10 joint architecture tests in the ordinary desktop binary.
V10_DESKTOP_TESTS: tuple[str, ...] = (
    "ui::study::transcription::tests::v10_joint_music_document_track_switch_feed_locator_attachment_and_zero_webview",
    "ui::study::transcription::tests::cycle_audio_increments_generation_cancels_work_and_rejects_late_callbacks_without_mutation",
    "ui::study::transcription::tests::track_reorder_with_same_ordinal_increments_generation_and_rejects_old_order_callbacks",
    "ui::study::transcription::tests::seek_and_speed_changes_preserve_exact_pts_intervals_and_reject_stale_or_regressed_results",
    "ui::study::transcription::tests::ordinary_controller_gates_on_explicit_local_provider_survives_seek_and_cancels_on_track_switch",
    "ui::study::transcription::tests::unapproved_cloud_translation_is_refused_with_zero_egress_and_unknown_note_append_dedups",
    "ui::feed::clip::tests::feed_attachment_handoff_preserves_locator_auto_resumes_or_respects_manual_pause",
    "ui::feed::clip::tests::pulse_reader_and_prepare_are_bounded_offline_and_revoked_on_cancel",
    "ui::feed::clip::tests::trip_matches_requires_exact_lane_occurrence_post_and_attachment_and_formats_labels",
    "ui::media_keys::route::tests::m3_2e_background_music_keeps_media_key_ownership_while_pdf_view_is_open",
    "ui::media_keys::route::tests::document_selection_and_muted_preview_leave_native_pause_and_play_on_music",
    "ui::media_keys::route::tests::automatic_return_republishes_for_music_and_rejects_the_fallbacks_queued_pause",
    "ui::media_keys::route::tests::fallback_preserves_music_without_retargeting_commands_for_closed_windows",
)

# Forbidden WebView / browser engine library tokens for zero-WebView binary verification.
FORBIDDEN_WEBVIEW_TOKENS: tuple[str, ...] = (
    "webkit",
    "wkwebview",
    "webview2loader",
    "embeddedbrowserwebview",
    "libwebkit2gtk",
    "libcef",
    "mshtml.dll",
)

COPY_SKIP_DIRS: frozenset[str] = frozenset(
    {
        ".git",
        "target",
        "node_modules",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
    }
)


def _load_sdk_reference(repo_root: Path):
    tools_parent = str(repo_root.resolve())
    if tools_parent not in sys.path:
        sys.path.insert(0, tools_parent)
    from tools.cli import sdk_reference as sdk

    return sdk


def _make_owner_writable(path: Path) -> None:
    """Ensure copied files and directories are owner-writable even from read-only source checkouts."""
    if path.is_symlink():
        return
    if path.is_dir():
        for current, subdirs, files in os.walk(path):
            cur = Path(current)
            cur.chmod(cur.stat().st_mode | stat.S_IRUSR | stat.S_IWUSR | stat.S_IXUSR)
            for name in files:
                fpath = cur / name
                if not fpath.is_symlink():
                    fpath.chmod(fpath.stat().st_mode | stat.S_IRUSR | stat.S_IWUSR)
    elif path.is_file():
        path.chmod(path.stat().st_mode | stat.S_IRUSR | stat.S_IWUSR)


def _run_normal_rust_test(binary: Path, test_name: str, env: dict[str, str], cwd: Path) -> str:
    result = subprocess.run(
        [str(binary), "--exact", test_name, "--test-threads=1", *rust_tests.LIBTEST_FORMAT],
        cwd=cwd,
        env=env,
        capture_output=True,
        timeout=180,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    try:
        if result.returncode != 0:
            raise ValueError(f"non-zero exit {result.returncode}")
        count, body = rust_tests.successful_run(test_name, result.stdout)
        if count != 1 or body != [f"test {test_name} ... ok"]:
            raise ValueError(f"expected exact single passing test `{test_name}`, got {body!r}")
    except ValueError as err:
        raise RuntimeError(
            f"exact test `{test_name}` failed (exit {result.returncode}; {err}):\n"
            f"STDOUT:\n{result.stdout}\nSTDERR:\n{result.stderr}"
        ) from None
    return result.stdout


def _runtime_env_with_mpv(
    root: Path,
    *,
    mpv_lib_dir: Path | None = None,
    extra: dict[str, str] | None = None,
) -> dict[str, str]:
    return b4_webdav.isolated_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir, extra=extra)


def _hash_tree(root: Path, *, skip_dirs: frozenset[str] = COPY_SKIP_DIRS) -> dict[str, str]:
    hashes: dict[str, str] = {}
    for current, subdirs, files in os.walk(root):
        subdirs[:] = sorted(d for d in subdirs if d not in skip_dirs)
        for name in sorted(files):
            if name == ".DS_Store":
                continue
            path = Path(current) / name
            if path.is_symlink() or not path.is_file():
                continue
            hashes[path.relative_to(root).as_posix()] = b3.sha256_file(path)
    return hashes


def collect_contract_digests(repo_root: Path) -> dict[str, str]:
    """Hash all public SDK sources, contract files, and reviewed SDK reference fixtures."""
    sdk = _load_sdk_reference(repo_root)
    digests: dict[str, str] = {}
    for rel in sdk.SOURCES:
        rel_path = Path(rel)
        full = repo_root / rel_path
        if not full.is_file():
            raise FileNotFoundError(f"missing SDK contract input: {full}")
        digests[rel_path.as_posix()] = b3.sha256_file(full)
    for rel, sha in _hash_tree(repo_root / sdk.FIXTURES).items():
        digests[(sdk.FIXTURES / rel).as_posix()] = sha
    for crate_rel in (sdk.API, sdk.SDK):
        for rel, sha in _hash_tree(repo_root / crate_rel).items():
            digests[(crate_rel / rel).as_posix()] = sha
    return dict(sorted(digests.items()))


def inspect_package_contracts(packages_dir: Path, external_package: Path | None = None) -> dict[str, dict]:
    """Record SHA-256, api_version, min_iris_version, version, and permissions for every signed package."""
    packages_dir = packages_dir.resolve(strict=True)
    result: dict[str, dict] = {}

    def record(label: str, archive_path: Path) -> None:
        archive_path = archive_path.resolve(strict=True)
        with zipfile.ZipFile(archive_path, "r") as zf:
            manifest = json.loads(zf.read("plugin.json").decode("utf-8"))
        result[label] = {
            "path": str(archive_path),
            "sha256": b3.sha256_file(archive_path),
            "id": manifest.get("id"),
            "version": manifest.get("version"),
            "api_version": manifest.get("api_version"),
            "min_iris_version": manifest.get("min_iris_version"),
            "protocol": manifest.get("protocol"),
            "abi": manifest.get("abi"),
            "permissions": list(manifest.get("permissions", [])),
        }

    scripts_json = packages_dir / "scripts_probe.json"
    if scripts_json.is_file():
        spec = json.loads(scripts_json.read_text(encoding="utf-8"))
        for key in sorted(spec):
            entry = spec[key]
            if not isinstance(entry, dict) or "release_dir" not in entry:
                continue
            archive = b3.verify_signed_spec(packages_dir, entry)
            record(f"{entry['plugin_id']}@{entry['version']}", archive)

    pdf_json = packages_dir / "pdf_probe.json"
    if pdf_json.is_file():
        spec = json.loads(pdf_json.read_text(encoding="utf-8"))
        for key in sorted(spec):
            entry = spec[key]
            if not isinstance(entry, dict) or "release_dir" not in entry:
                continue
            archive = b3.verify_signed_spec(packages_dir, entry)
            record(f"{entry['plugin_id']}@{entry['version']}", archive)

    if external_package is not None:
        ext_manifest = b4_webdav.inspect_irisplugin_manifest(external_package)
        record(f"external:{ext_manifest.get('id')}@{ext_manifest.get('version')}", external_package)

    if not result:
        raise ValueError(f"no signed packages discovered under {packages_dir}")
    return dict(sorted(result.items()))


def apply_single_control_edit(copy_root: Path) -> str:
    """Apply ONE isolated visual spacing edit to `apps/desktop/src/ui/controls.rs` in `copy_root`."""
    controls_path = copy_root / V03_CONTROL_FILE
    if not controls_path.is_file():
        raise FileNotFoundError(f"missing {controls_path}")
    original = controls_path.read_text(encoding="utf-8")
    count = original.count(V03_CONTROL_BEFORE)
    if count != 1:
        raise ValueError(
            f"expected exactly 1 occurrence of V03 control anchor in {controls_path}, found {count}"
        )
    updated = original.replace(V03_CONTROL_BEFORE, V03_CONTROL_AFTER, 1)
    controls_path.write_text(updated, encoding="utf-8")
    diff = "".join(
        difflib.unified_diff(
            original.splitlines(keepends=True),
            updated.splitlines(keepends=True),
            fromfile=f"a/{V03_CONTROL_FILE.as_posix()}",
            tofile=f"b/{V03_CONTROL_FILE.as_posix()}",
            n=2,
        )
    )
    return diff


def verify_semantic_break_rejected(repo_root: Path, scratch_dir: Path) -> dict:
    """Negative V03/M3-1c check: prove semantic contract breaks ARE caught and rejected."""
    sdk = _load_sdk_reference(repo_root)
    neg_root = scratch_dir / "negative-contract-break"
    if neg_root.exists():
        shutil.rmtree(neg_root)
    neg_root.mkdir(parents=True)

    for rel in sdk.SOURCES:
        src = repo_root / rel
        dst = neg_root / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        _make_owner_writable(dst)
    snapshot = neg_root / sdk.FIXTURES
    shutil.copytree(repo_root / sdk.FIXTURES, snapshot)
    _make_owner_writable(snapshot)

    # Baseline copy MUST pass before injecting any break.
    sdk.verify(neg_root, snapshot)

    cases = [
        (
            "seek_unit_seconds_to_ms",
            sdk.SDK / "src/ui.rs",
            "HostCommand::SeekAbsolute { seconds }",
            "HostCommand::SeekAbsolute { seconds: seconds * 1000.0 }",
            "seek_absolute",
        ),
        (
            "viewer_read_budget_drift",
            sdk.API / "src/v2/viewer.rs",
            "VIEWER_MAX_READS: usize = 8",
            "VIEWER_MAX_READS: usize = 9",
            "viewer_wire",
        ),
        (
            "permission_scope_downgrade",
            sdk.API / "src/v2/wire.rs",
            "=> grants.contains(&Capability::ControlPlayback),",
            "=> grants.contains(&Capability::ReadState),",
            "seek_absolute",
        ),
    ]
    rejected: dict[str, dict] = {}
    for label, rel_path, old, new, expected_field in cases:
        target = neg_root / rel_path
        before_bytes = target.read_bytes()
        if old.encode("utf-8") not in before_bytes:
            raise RuntimeError(f"negative-break anchor missing in {rel_path}: {old!r}")
        try:
            target.write_bytes(before_bytes.replace(old.encode("utf-8"), new.encode("utf-8"), 1))
            try:
                sdk.verify(neg_root, snapshot)
            except sdk.Drift as caught:
                issue = caught.issue
                if issue.get("code") != "IRIS-PLUGIN-003" or issue.get("field") != expected_field:
                    raise RuntimeError(
                        f"unexpected drift diagnostic for {label}: {issue!r}"
                    ) from None
                rejected[label] = {
                    "rejected": True,
                    "code": issue["code"],
                    "field": issue["field"],
                    "reason": issue["reason"],
                }
            else:
                raise RuntimeError(f"semantic contract break `{label}` was NOT rejected by M3-1c gate!")
        finally:
            target.write_bytes(before_bytes)

    return {"all_semantic_breaks_rejected": True, "cases": rejected}


def stage_disposable_repo_copy(repo_root: Path, dest_dir: Path) -> None:
    """Copy workspace sources into an off-repo disposable directory (skipping `.git`/`target`)."""
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True)
    for entry in sorted(repo_root.iterdir()):
        if entry.name in COPY_SKIP_DIRS or entry.name == ".DS_Store":
            continue
        if entry.is_symlink():
            continue
        target = dest_dir / entry.name
        if entry.is_dir():
            shutil.copytree(
                entry,
                target,
                symlinks=False,
                ignore=shutil.ignore_patterns(
                    "target", "__pycache__", "node_modules", ".git", ".DS_Store", "*.pyc"
                ),
            )
        elif entry.is_file():
            shutil.copy2(entry, target)
    _make_owner_writable(dest_dir)


def rebuild_ordinary_desktop(
    copy_root: Path,
    *,
    cargo_target_dir: Path,
    out_bin_dir: Path,
    mpv_lib_dir: Path | None = None,
) -> tuple[Path, Path]:
    """Rebuild ordinary `iris` binary and `iris` desktop test binary OFFLINE (zero devtools).

    Stages the rebuilt executables into `out_bin_dir` and restores any pre-existing
    `debug/iris` binary inside `cargo_target_dir` so sharing a warm Cargo dependency
    cache never leaves a V03-edited binary behind in the caller's target directory.
    """
    cargo_target_dir = cargo_target_dir.resolve()
    out_bin_dir = out_bin_dir.resolve()
    out_bin_dir.mkdir(parents=True, exist_ok=True)

    exe_suffix = ".exe" if sys.platform == "win32" else ""
    shared_iris = cargo_target_dir / "debug" / f"iris{exe_suffix}"
    backup_iris: Path | None = None
    if shared_iris.is_file():
        backup_iris = out_bin_dir / f".orig-iris{exe_suffix}"
        shutil.copy2(shared_iris, backup_iris)

    env = dict(os.environ)
    env["CARGO_NET_OFFLINE"] = "true"
    env["CARGO_INCREMENTAL"] = "0"
    env["CARGO_TARGET_DIR"] = str(cargo_target_dir)
    if mpv_lib_dir is not None:
        env["MPV_LIB_DIR"] = str(mpv_lib_dir.resolve())
    elif sys.platform == "darwin" and not env.get("MPV_LIB_DIR") and Path("/opt/homebrew/lib").is_dir():
        env["MPV_LIB_DIR"] = "/opt/homebrew/lib"

    try:
        build_bin = subprocess.run(
            ["cargo", "build", "--offline", "--locked", "-p", "iris", "--bin", "iris", "--message-format=json"],
            cwd=copy_root,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=600,
        )
        if build_bin.returncode != 0:
            raise RuntimeError(f"V03 ordinary `iris` rebuild failed:\n{build_bin.stderr}")

        built_iris: Path | None = None
        for line in build_bin.stdout.splitlines():
            if not line.startswith("{"):
                continue
            msg = json.loads(line)
            if msg.get("reason") == "compiler-artifact" and msg.get("target", {}).get("name") == "iris":
                exe = msg.get("executable")
                if exe and "bin" in msg.get("target", {}).get("kind", []):
                    built_iris = Path(exe).resolve(strict=True)
        if built_iris is None:
            raise RuntimeError("failed to locate rebuilt ordinary `iris` executable from cargo JSON output")

        build_test = subprocess.run(
            [
                "cargo",
                "test",
                "--offline",
                "--locked",
                "--no-run",
                "-p",
                "iris",
                "--bin",
                "iris",
                "--message-format=json",
            ],
            cwd=copy_root,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=600,
        )
        if build_test.returncode != 0:
            raise RuntimeError(f"V03 ordinary `iris` test rebuild failed:\n{build_test.stderr}")

        built_test: Path | None = None
        for line in build_test.stdout.splitlines():
            if not line.startswith("{"):
                continue
            msg = json.loads(line)
            if (
                msg.get("reason") == "compiler-artifact"
                and msg.get("target", {}).get("name") == "iris"
                and msg.get("profile", {}).get("test") is True
            ):
                exe = msg.get("executable")
                if exe:
                    built_test = Path(exe).resolve(strict=True)
        if built_test is None:
            raise RuntimeError("failed to locate rebuilt ordinary `iris` test binary from cargo JSON output")

        staged_iris = out_bin_dir / built_iris.name
        staged_test = out_bin_dir / built_test.name
        shutil.copy2(built_iris, staged_iris)
        shutil.copy2(built_test, staged_test)
        return staged_iris, staged_test
    finally:
        if backup_iris is not None and backup_iris.is_file():
            shutil.copy2(backup_iris, shared_iris)
            backup_iris.unlink(missing_ok=True)


def _run_v03_execution_pass(
    *,
    phase: str,
    iris_bin: Path,
    desktop_test: Path,
    pdf_worker: Path,
    packages_dir: Path,
    mpv_lib_dir: Path | None,
    external_package: Path | None,
    external_file: Path | None,
    external_expect: str | None,
) -> dict:
    with tempfile.TemporaryDirectory(prefix=f"iris-v03-{phase}-") as tmp:
        root = Path(tmp).resolve()
        env = _runtime_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir)

        # 1. Ordinary binary startup + dev-profile rejection
        b4_webdav._verify_ordinary_binary_baseline(iris_bin, root, mpv_lib_dir=mpv_lib_dir)

        # 2. Desktop native-control & unchanged-permission non-reprompt invariants
        for test_name in V03_DESKTOP_INVARIANT_TESTS:
            _run_normal_rust_test(desktop_test, test_name, env, root)

        # 3. Signed JS/TSX script packages and signed PDF viewer package (with mpv env)
        scripts_spec = json.loads((packages_dir / "scripts_probe.json").read_text(encoding="utf-8"))
        for key in ("counter", "tsx_panel", "hostile"):
            b3.verify_signed_spec(packages_dir, scripts_spec[key])
        b3.run_exact_rust_test(
            desktop_test,
            "ui::plugins::script_panel::tests::probe_batch3_external_signed_scripts",
            _runtime_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir, extra={"IRIS_BATCH3_PROBE_DIR": str(packages_dir)}),
            root,
        )
        pdf_spec = json.loads((packages_dir / "pdf_probe.json").read_text(encoding="utf-8"))
        for key in ("v1", "v2"):
            b3.verify_signed_spec(packages_dir, pdf_spec[key])
        b3.run_exact_rust_test(
            desktop_test,
            "ui::plugins::script_panel::tests::probe_batch3_external_signed_pdf_viewer",
            _runtime_env_with_mpv(
                root,
                mpv_lib_dir=mpv_lib_dir,
                extra={
                    "IRIS_BATCH3_PROBE_DIR": str(packages_dir),
                    "IRIS_PDF_WORKER_BIN": str(pdf_worker),
                    "IRIS_REQUIRE_PDF_WORKER": "1",
                },
            ),
            root,
        )

    # 4. Optional external-author package over real authenticated WebDAV
    webdav_res = None
    if external_package is not None:
        webdav_res = b4_webdav.verify_webdav(
            iris_bin=iris_bin,
            desktop_test=desktop_test,
            pdf_worker=pdf_worker,
            packages_dir=packages_dir,
            external_package=external_package,
            external_file=external_file,
            external_expect=external_expect,
            mpv_lib_dir=mpv_lib_dir,
        )

    return {
        "phase": phase,
        "iris_bin": str(iris_bin),
        "iris_bin_sha256": b3.sha256_file(iris_bin),
        "desktop_test": str(desktop_test),
        "invariant_tests_passed": len(V03_DESKTOP_INVARIANT_TESTS),
        "scripts_passed": True,
        "pdf_passed": True,
        "external_webdav_passed": None if webdav_res is None else bool(webdav_res.get("passed")),
    }


def run_v03(
    *,
    work_dir: Path,
    iris_bin: Path,
    desktop_test: Path,
    pdf_worker: Path,
    packages_dir: Path,
    cargo_target_dir: Path | None = None,
    mpv_lib_dir: Path | None = None,
    external_package: Path | None = None,
    external_file: Path | None = None,
    external_expect: str | None = None,
    repo_root: Path = REPO_ROOT,
) -> dict:
    """Replay V03 (M3-1c + M3-2h) single-control change before/after in a disposable off-repo copy."""
    repo_root = repo_root.resolve(strict=True)
    work_dir = work_dir.resolve()
    if work_dir == repo_root or work_dir.is_relative_to(repo_root):
        raise ValueError(f"--work-dir must be OUTSIDE the repository checkout ({repo_root}), got: {work_dir}")
    work_dir.mkdir(parents=True, exist_ok=True)

    iris_bin = iris_bin.resolve(strict=True)
    desktop_test = desktop_test.resolve(strict=True)
    pdf_worker = pdf_worker.resolve(strict=True)
    packages_dir = packages_dir.resolve(strict=True)
    if external_package is not None:
        external_package = external_package.resolve(strict=True)
        if external_file is None or not external_expect:
            raise ValueError("--external-package requires --external-file and --external-expect")
        external_file = external_file.resolve(strict=True)

    sdk = _load_sdk_reference(repo_root)

    # 1. BEFORE contract/SDK/reference/package digests and SDK reference verification
    before_contracts = collect_contract_digests(repo_root)
    before_packages = inspect_package_contracts(packages_dir, external_package)
    before_ref_artifacts = sdk.verify(repo_root, repo_root / sdk.FIXTURES)
    before_ref_hashes = {k: b3.sha256_bytes(v) for k, v in sorted(before_ref_artifacts.items())}

    # 2. Execute all signed packages against the BEFORE binary
    before_run = _run_v03_execution_pass(
        phase="before",
        iris_bin=iris_bin,
        desktop_test=desktop_test,
        pdf_worker=pdf_worker,
        packages_dir=packages_dir,
        mpv_lib_dir=mpv_lib_dir,
        external_package=external_package,
        external_file=external_file,
        external_expect=external_expect,
    )

    # 3. Copy repository to disposable off-repo work dir and apply ONE visual spacing tweak
    copy_root = work_dir / "src-copy"
    stage_disposable_repo_copy(repo_root, copy_root)
    edit_diff = apply_single_control_edit(copy_root)

    # Verify live repo checkout was NOT touched
    if collect_contract_digests(repo_root) != before_contracts:
        raise RuntimeError("live repository unexpectedly changed during V03 setup")

    # 4. Verify contract/SDK/reference digests in the edited copy are 100% byte-identical
    after_contracts = collect_contract_digests(copy_root)
    if after_contracts != before_contracts:
        raise RuntimeError("V03 single native-control edit unexpectedly altered SDK/contract files!")
    after_ref_artifacts = sdk.verify(copy_root, copy_root / sdk.FIXTURES)
    after_ref_hashes = {k: b3.sha256_bytes(v) for k, v in sorted(after_ref_artifacts.items())}
    if after_ref_hashes != before_ref_hashes:
        raise RuntimeError("V03 single native-control edit altered generated SDK reference artifacts!")

    # 5. Rebuild ordinary `iris` + desktop test binary offline in disposable copy
    target_dir = cargo_target_dir.resolve() if cargo_target_dir is not None else (work_dir / "target")
    after_iris_bin, after_desktop_test = rebuild_ordinary_desktop(
        copy_root,
        cargo_target_dir=target_dir,
        out_bin_dir=work_dir / "after-bin",
        mpv_lib_dir=mpv_lib_dir,
    )

    # 6. Execute the EXACT SAME signed packages against the AFTER binary
    after_run = _run_v03_execution_pass(
        phase="after",
        iris_bin=after_iris_bin,
        desktop_test=after_desktop_test,
        pdf_worker=pdf_worker,
        packages_dir=packages_dir,
        mpv_lib_dir=mpv_lib_dir,
        external_package=external_package,
        external_file=external_file,
        external_expect=external_expect,
    )

    # 7. Confirm rebuilt binary actually changed and ALL package SHA-256 digests/contracts stayed identical
    if before_run["iris_bin_sha256"] == after_run["iris_bin_sha256"]:
        raise RuntimeError(
            "rebuilt V03 binary SHA-256 is identical to BEFORE binary; single-control edit did not take effect"
        )
    after_packages = inspect_package_contracts(packages_dir, external_package)
    if after_packages != before_packages:
        raise RuntimeError("signed package digests or contract metadata changed across V03 replay!")

    # 8. Negative check: prove a semantic contract break IS rejected
    negative = verify_semantic_break_rejected(repo_root, work_dir)

    return {
        "command": "v03",
        "single_control_file": V03_CONTROL_FILE.as_posix(),
        "single_control_diff": edit_diff,
        "contracts_file_count": len(before_contracts),
        "contracts_byte_identical": after_contracts == before_contracts,
        "sdk_reference_byte_identical": after_ref_hashes == before_ref_hashes,
        "packages_byte_identical": after_packages == before_packages,
        "unchanged_permissions_contract_tests_passed": True,
        "permission_non_reprompt_basis": "before_and_after_invariant_tests_with_byte_identical_package_manifests",
        "packages": {
            name: {
                "sha256": meta["sha256"],
                "api_version": meta["api_version"],
                "min_iris_version": meta["min_iris_version"],
                "permissions": meta["permissions"],
            }
            for name, meta in before_packages.items()
        },
        "before": before_run,
        "after": after_run,
        "binary_rebuilt_with_change": True,
        "negative_semantic_break_check": negative,
        "passed": True,
    }


# ---------------------------------------------------------------------------
# Subcommand `v10`: Joint Architecture Scenario (M0-6h + M3-2e)
# ---------------------------------------------------------------------------
def check_zero_webview_linkage(iris_bin: Path) -> dict:
    """Inspect native binary imports/linked libraries to confirm zero WebView dependency."""
    iris_bin = iris_bin.resolve(strict=True)
    method = "binary-scan"
    inspected: list[str] = []
    if sys.platform == "darwin" and shutil.which("otool"):
        method = "otool-L"
        out = subprocess.run(
            ["otool", "-L", str(iris_bin)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=True,
            timeout=20,
        ).stdout
        inspected = [
            line.strip().split(" (", 1)[0].strip()
            for line in out.splitlines()[1:]
            if line.strip()
        ]
        if not inspected:
            raise RuntimeError(f"otool -L returned zero linked libraries for {iris_bin}")
        joined = "\n".join(inspected).lower()
    elif sys.platform.startswith("linux") and shutil.which("ldd"):
        method = "ldd"
        out = subprocess.run(
            ["ldd", str(iris_bin)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=True,
            timeout=20,
        ).stdout
        inspected = [line.strip() for line in out.splitlines() if line.strip()]
        if not inspected:
            raise RuntimeError(f"ldd returned zero linked libraries for {iris_bin}")
        joined = out.lower()
    else:
        raw = iris_bin.read_bytes().lower()
        found = [tok for tok in FORBIDDEN_WEBVIEW_TOKENS if tok.encode("ascii") in raw]
        if found:
            raise RuntimeError(f"forbidden WebView dependency token found in {iris_bin}: {found}")
        return {"method": method, "forbidden_found": [], "zero_webview_verified": True}

    found = [tok for tok in FORBIDDEN_WEBVIEW_TOKENS if tok in joined]
    if found:
        raise RuntimeError(f"forbidden WebView library linked into {iris_bin}: {found}")
    return {
        "method": method,
        "linked_library_count": len(inspected),
        "forbidden_found": [],
        "zero_webview_verified": True,
    }


WINDOWS_V10_UIA = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]::Descendants
$types = [System.Windows.Automation.ControlType]
$invokePat = [System.Windows.Automation.InvokePattern]::Pattern
$valuePat = [System.Windows.Automation.ValuePattern]::Pattern
$player = [Diagnostics.Process]::GetProcessById([int]$env:IRIS_UIA_PID)

function Wait-Window {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($player.HasExited) { throw 'player exited early' }
        $player.Refresh()
        if ($player.MainWindowHandle -ne [IntPtr]::Zero) {
            return $element::FromHandle($player.MainWindowHandle)
        }
        Start-Sleep -Milliseconds 60
    } while ($timer.ElapsedMilliseconds -lt 10000)
    throw 'timed out waiting for main window'
}

function Find-Id($root, $id) {
    $cond = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
    try {
        $node = $root.FindFirst($scope, $cond)
        if ($node -and $node.Current.ProcessId -eq $player.Id) { return $node }
    } catch [System.Windows.Automation.ElementNotAvailableException] {}
    return $null
}

function Wait-Id($root, $id, $timeoutMs = 10000) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($player.HasExited) { throw "player exited waiting for $id" }
        $node = Find-Id $root $id
        if ($node) { return $node }
        Start-Sleep -Milliseconds 70
    } while ($timer.ElapsedMilliseconds -lt $timeoutMs)
    throw "timed out waiting for AutomationId: $id"
}

function Wait-Absent($root, $id, $timeoutMs = 10000) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($player.HasExited) { throw "player exited waiting for $id removal" }
        if (-not (Find-Id $root $id)) { return }
        Start-Sleep -Milliseconds 70
    } while ($timer.ElapsedMilliseconds -lt $timeoutMs)
    throw "timed out waiting for AutomationId removal: $id"
}

function Wait-PaletteDialog($root, $timeoutMs = 10000) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $winCond = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Window)
    do {
        if ($player.HasExited) { throw 'player exited waiting for palette dialog' }
        foreach ($dlg in $root.FindAll($scope, $winCond)) {
            try {
                if ($dlg.Current.ProcessId -eq $player.Id -and (Find-Id $dlg 'palette-search')) {
                    return $dlg
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        Start-Sleep -Milliseconds 60
    } while ($timer.ElapsedMilliseconds -lt $timeoutMs)
    throw 'timed out waiting for palette dialog'
}

function Invoke-Btn($node) {
    $node.GetCurrentPattern($invokePat).Invoke()
}

$win = Wait-Window
# Open native synthetic feed through Command Palette (zero WebView)
Invoke-Btn (Wait-Id $win 'open-palette')
$palette = Wait-PaletteDialog $win
$search = Wait-Id $palette 'palette-search'
$searchPat = $search.GetCurrentPattern($valuePat)
$searchPat.SetValue('sample feed')

# Wait for search value AND filtered palette rows to settle to exactly 2 buttons
# (palette-back + palette-feed) before invoking palette-feed, avoiding pre-filter stale handles.
$btnCond = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
$timer = [Diagnostics.Stopwatch]::StartNew()
$feedRow = $null
do {
    if ($player.HasExited) { throw 'player exited waiting for filtered palette-feed' }
    try {
        if ($searchPat.Current.Value -ceq 'sample feed') {
            $buttons = $palette.FindAll($scope, $btnCond)
            if ($buttons.Count -eq 2 -and (Find-Id $palette 'palette-back')) {
                $candidate = Find-Id $palette 'palette-feed'
                if ($candidate) {
                    $feedRow = $candidate
                    break
                }
            }
        }
    } catch [System.Windows.Automation.ElementNotAvailableException] {}
    Start-Sleep -Milliseconds 60
} while ($timer.ElapsedMilliseconds -lt 10000)
if (-not $feedRow) {
    throw 'timed out waiting for filtered palette-feed button'
}
Invoke-Btn $feedRow

# Wait for native feed dialog to mount before exercising save/prepend/sort/reorder/restore
$null = Wait-Id $win 'feed-panel'
Invoke-Btn (Wait-Id $win 'feed-save')
$null = Wait-Id $win 'feed-status'
Invoke-Btn (Wait-Id $win 'feed-insert')
$timer = [Diagnostics.Stopwatch]::StartNew()
$inserted = $false
do {
    if ($player.HasExited) { throw 'player exited waiting for feed-insert status' }
    $st = Find-Id $win 'feed-status'
    if ($st -and ($st.Current.Name -cmatch '顶部已新增|Added a row')) {
        $inserted = $true
        break
    }
    Start-Sleep -Milliseconds 50
} while ($timer.ElapsedMilliseconds -lt 5000)
if (-not $inserted) {
    throw 'timed out waiting for feed-insert status'
}
Invoke-Btn (Wait-Id $win 'feed-sort')
$null = Wait-Id $win 'feed-status'
Invoke-Btn (Wait-Id $win 'feed-reorder')
$null = Wait-Id $win 'feed-status'
Invoke-Btn (Wait-Id $win 'feed-restore')
$null = Wait-Id $win 'feed-status'

# Play audio attachment, wait for return button to appear, return to post, and close feed cleanly
Invoke-Btn (Wait-Id $win 'feed-play')
Invoke-Btn (Wait-Id $win 'feed-back')
Wait-Absent $win 'feed-back'
Invoke-Btn (Wait-Id $win 'feed-close')
Wait-Absent $win 'feed-panel'
$null = Wait-Id $win 'open-palette'

# Ensure no WebView2 host process was spawned by or after player startup
$webviewProcs = @(Get-Process -Name 'msedgewebview2' -ErrorAction SilentlyContinue | Where-Object {
    try { $_.StartTime -ge $player.StartTime } catch { $false }
})
$webviewChildren = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.ParentProcessId -eq $player.Id })
if ($webviewProcs.Count -gt 0 -or $webviewChildren.Count -gt 0) {
    throw "unexpected msedgewebview2 process spawned during V10 native feed"
}
[Console]::WriteLine('v10-uia-ok')
"""


def run_v10_windows_uia(iris_bin: Path, *, mpv_lib_dir: Path | None = None) -> dict:
    if sys.platform != "win32":
        raise RuntimeError("--windows-uia requires Windows")

    with tempfile.TemporaryDirectory(prefix="iris-b4-v10-uia-") as tmp:
        root = Path(tmp).resolve()
        profile_dir = root / "profile"
        profile_dir.mkdir(mode=0o700)
        env = _runtime_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir)
        shell = b4_webdav.find_windows_powershell(env)
        b4_webdav.initialize_isolated_profile(iris_bin, profile_dir, env=env, cwd=root)
        stdout_log = root / "iris-v10.stdout.log"
        stderr_log = root / "iris-v10.stderr.log"
        with stdout_log.open("wb") as out_fh, stderr_log.open("wb") as err_fh:
            proc = subprocess.Popen(
                [str(iris_bin), "--profile-dir", str(profile_dir)],
                cwd=profile_dir,
                env=env,
                stdout=out_fh,
                stderr=err_fh,
            )
            try:
                ps_env = dict(env, IRIS_UIA_PID=str(proc.pid))
                check = subprocess.run(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", WINDOWS_V10_UIA],
                    env=ps_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=45,
                )
                if check.returncode != 0 or "v10-uia-ok" not in check.stdout:
                    raise RuntimeError(
                        f"Windows UIA V10 check failed (exit {check.returncode}):\n"
                        f"STDOUT:\n{check.stdout}\nSTDERR:\n{check.stderr}"
                    )
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
    return {"windows_uia_native_feed": True, "zero_webview2_spawned": True}


def run_v10(
    *,
    iris_bin: Path,
    desktop_test: Path,
    pdf_worker: Path | None = None,
    packages_dir: Path | None = None,
    mpv_lib_dir: Path | None = None,
    windows_uia: bool = False,
) -> dict:
    """Exercise V10 (M0-6h + M3-2e joint architecture scenario) against ordinary desktop."""
    if (pdf_worker is None) != (packages_dir is None):
        raise ValueError("--pdf-worker and --packages-dir must be provided together")
    iris_bin = iris_bin.resolve(strict=True)
    desktop_test = desktop_test.resolve(strict=True)

    webview_check = check_zero_webview_linkage(iris_bin)

    executed_tests: list[str] = []
    with tempfile.TemporaryDirectory(prefix="iris-b4-v10-") as tmp:
        root = Path(tmp).resolve()
        b4_webdav._verify_ordinary_binary_baseline(iris_bin, root, mpv_lib_dir=mpv_lib_dir)
        env = _runtime_env_with_mpv(root, mpv_lib_dir=mpv_lib_dir)
        for test_name in V10_DESKTOP_TESTS:
            _run_normal_rust_test(desktop_test, test_name, env, root)
            executed_tests.append(test_name)

    webdav_pdf_joint = None
    if pdf_worker is not None and packages_dir is not None:
        webdav_pdf_joint = b4_webdav.verify_webdav(
            iris_bin=iris_bin,
            desktop_test=desktop_test,
            pdf_worker=pdf_worker,
            packages_dir=packages_dir,
            mpv_lib_dir=mpv_lib_dir,
        )

    uia_result = run_v10_windows_uia(iris_bin, mpv_lib_dir=mpv_lib_dir) if windows_uia else None

    return {
        "command": "v10",
        "ordinary_binary": str(iris_bin),
        "desktop_test": str(desktop_test),
        "zero_webview_check": webview_check,
        "tests_passed": len(executed_tests),
        "executed_tests": executed_tests,
        "webdav_pdf_joint": None if webdav_pdf_joint is None else bool(webdav_pdf_joint.get("passed")),
        "windows_uia": uia_result,
        "passed": True,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    v03 = sub.add_parser("v03")
    v03.add_argument("--work-dir", type=Path, required=True)
    v03.add_argument("--iris-bin", type=Path, required=True)
    v03.add_argument("--desktop-test", type=Path, required=True)
    v03.add_argument("--pdf-worker", type=Path, required=True)
    v03.add_argument("--packages-dir", type=Path, required=True)
    v03.add_argument("--cargo-target-dir", type=Path, default=None)
    v03.add_argument("--mpv-lib-dir", type=Path, default=None)
    v03.add_argument("--external-package", type=Path, default=None)
    v03.add_argument("--external-file", type=Path, default=None)
    v03.add_argument("--external-expect", type=str, default=None)

    v10 = sub.add_parser("v10")
    v10.add_argument("--iris-bin", type=Path, required=True)
    v10.add_argument("--desktop-test", type=Path, required=True)
    v10.add_argument("--pdf-worker", type=Path, default=None)
    v10.add_argument("--packages-dir", type=Path, default=None)
    v10.add_argument("--mpv-lib-dir", type=Path, default=None)
    v10.add_argument("--windows-uia", action="store_true")

    args = parser.parse_args(argv)
    try:
        if args.command == "v03":
            summary = run_v03(
                work_dir=args.work_dir,
                iris_bin=args.iris_bin,
                desktop_test=args.desktop_test,
                pdf_worker=args.pdf_worker,
                packages_dir=args.packages_dir,
                cargo_target_dir=args.cargo_target_dir,
                mpv_lib_dir=args.mpv_lib_dir,
                external_package=args.external_package,
                external_file=args.external_file,
                external_expect=args.external_expect,
            )
        elif args.command == "v10":
            summary = run_v10(
                iris_bin=args.iris_bin,
                desktop_test=args.desktop_test,
                pdf_worker=args.pdf_worker,
                packages_dir=args.packages_dir,
                mpv_lib_dir=args.mpv_lib_dir,
                windows_uia=args.windows_uia,
            )
        else:
            parser.error(f"unknown command: {args.command}")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.stderr.write(f"batch4 v03/v10 probe failed: {error}\n")
        return 1

    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
