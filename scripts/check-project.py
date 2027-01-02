#!/usr/bin/env python3
"""Fast, zero-network architectural & security invariant gates for Iris."""
import argparse
import ast
from concurrent.futures import ThreadPoolExecutor
import difflib
import hashlib
from importlib import import_module
import json
import os
import re
import runpy
import shlex
import subprocess
import threading
from pathlib import Path
import sys
import tomllib
import unittest

sys.dont_write_bytecode = True
if not __debug__:
    raise RuntimeError("Optimization (-O / PYTHONOPTIMIZE) disables project invariant gates")

ROOT = Path(__file__).resolve().parents[1]

# Additional scripts/test_*.py modules run automatically. Losing an established
# suite must not silently shrink the gate.
REQUIRED_PYTHON_SUITES = {
    "scripts/test_acceptance_bundle.py",
    "scripts/test_account_uia.py",
    "scripts/test_animation_uia.py",
    "scripts/test_arch_rules.py",
    "scripts/test_behavior_candidate.py",
    "scripts/test_behavior_walk.py",
    "scripts/test_bench_photo.py",
    "scripts/test_bench_video.py",
    "scripts/test_bench_video_interaction.py",
    "scripts/test_ci_changes.py",
    "scripts/test_ci_summary.py",
    "scripts/test_community_plugins.py",
    "scripts/test_community_recovery.py",
    "scripts/test_community_topics.py",
    "scripts/test_component_probe.py",
    "scripts/test_dev.py",
    "scripts/test_dev_disk.py",
    "scripts/test_diagnostics_uia.py",
    "scripts/test_display_walk.py",
    "scripts/test_docs.py",
    "scripts/test_feedback_uia.py",
    "scripts/test_fetch_media_sdk.py",
    "scripts/test_folder_skip_uia.py",
    "scripts/test_forward_uia.py",
    "scripts/test_gallery_uia.py",
    "scripts/test_iris_evidence.py",
    "scripts/test_iris_governance.py",
    "scripts/test_iris_handoff.py",
    "scripts/test_iris_maintenance.py",
    "scripts/test_iris_plugin_cli.py",
    "scripts/test_iris_tasks.py",
    "scripts/test_legacy_snapshot.py",
    "scripts/test_library_uia.py",
    "scripts/test_linux_atspi.py",
    "scripts/test_macos_identity.py",
    "scripts/test_macos_workflow.py",
    "scripts/test_media_receipts.py",
    "scripts/test_next_candidate.py",
    "scripts/test_next_install.py",
    "scripts/test_next_preview.py",
    "scripts/test_next_workspace.py",
    "scripts/test_official_packages.py",
    "scripts/test_official_source.py",
    "scripts/test_package.py",
    "scripts/test_performance.py",
    "scripts/test_photo_animation.py",
    "scripts/test_photo_detail.py",
    "scripts/test_photo_frames.py",
    "scripts/test_photo_gallery.py",
    "scripts/test_photo_marks_uia.py",
    "scripts/test_photo_matrix.py",
    "scripts/test_photo_previews.py",
    "scripts/test_photo_reading.py",
    "scripts/test_photo_transfer.py",
    "scripts/test_playback_probes.py",
    "scripts/test_playlist_end.py",
    "scripts/test_plugin_ui_harness.py",
    "scripts/test_plugin_ui_probe.py",
    "scripts/test_preference_outcomes.py",
    "scripts/test_preview_next_checks.py",
    "scripts/test_probe_batch3_plugins.py",
    "scripts/test_probe_batch4.py",
    "scripts/test_probe_drivers.py",
    "scripts/test_probe_settings.py",
    "scripts/test_profile_maintenance.py",
    "scripts/test_profile_restart.py",
    "scripts/test_profile_uia.py",
    "scripts/test_project_suites.py",
    "scripts/test_publish_release.py",
    "scripts/test_recovery_uia.py",
    "scripts/test_redelivery.py",
    "scripts/test_resume_uia.py",
    "scripts/test_run_evidence.py",
    "scripts/test_rust_tests.py",
    "scripts/test_sdk_reference.py",
    "scripts/test_site_preview.py",
    "scripts/test_slideshow_uia.py",
    "scripts/test_subtitle_fixtures.py",
    "scripts/test_timeline_probe.py",
    "scripts/test_ui_gallery.py",
    "scripts/test_update_preference.py",
    "scripts/test_user_docs.py",
    "scripts/test_verify_payload.py",
    "scripts/test_verify_upgrade.py",
    "scripts/test_video_probe.py",
    "scripts/test_viewer_starter.py",
    "scripts/test_webdav_probe.py",
    "scripts/test_windows_uia.py",
    "scripts/test_workspace_uia.py",
}


def _require(condition: bool, message: str):
    if not condition:
        raise AssertionError(message)


def _line_number(src: str, offset: int) -> int:
    return src.count("\n", 0, max(0, offset)) + 1


RULE_CATALOG: tuple[dict[str, object], ...] = (
    {
        "code": "IRIS-ARCH-001",
        "enforcement": "static",
        "summary": "Workspace manifest layer edges, forbidden backends/UI crates, and workspace-path pins",
        "hint": "Keep crate dependencies strictly one-way (iris -> iris-app -> iris-core -> iris-base) and resolve workspace members by local path.",
        "targets": ["Cargo.toml", "apps/desktop/Cargo.toml", "crates/"],
    },
    {
        "code": "IRIS-ARCH-002",
        "enforcement": "static",
        "summary": "Transitive crate graph isolation (zero GPUI/AccessKit/forbidden backends outside host)",
        "hint": "Remove the dependency edge or feature flag pulling native UI or backend crates into non-host targets.",
        "targets": ["crates/iris-app/Cargo.toml", "crates/iris-media/Cargo.toml"],
    },
    {
        "code": "IRIS-ARCH-003",
        "enforcement": "static",
        "summary": "Top-level crate module and UI submodule zero-cycle ratchets",
        "hint": "Break the cycle by extracting shared types or moving the reverse dependency to the caller.",
        "targets": ["crates/", "apps/desktop/src/ui/"],
    },
    {
        "code": "IRIS-ARCH-004",
        "enforcement": "static",
        "summary": "No lock-poisoning .unwrap()/.expect() in production code (including split local bindings)",
        "hint": "Recover poisoned locks explicitly with `.unwrap_or_else(PoisonError::into_inner)`.",
        "targets": ["crates/", "apps/desktop/src/"],
    },
    {
        "code": "IRIS-ARCH-005",
        "enforcement": "static",
        "summary": "No unregistered OS thread spawns (including std::thread module/item aliases)",
        "hint": "Spawn managed OS threads via `iris_base::rt::{spawn_thread, spawn_thread_named}` with a registered `ThreadRole`.",
        "targets": ["crates/iris-base/src/rt/mod.rs"],
    },
    {
        "code": "IRIS-ARCH-006",
        "enforcement": "static",
        "summary": "Clippy disallowed_methods/disallowed_types config and zero unauthorized disallowed_* suppressions",
        "hint": "Keep workspace clippy disallowed lints denied and remove unauthorized `#[allow(clippy::disallowed_*)]` attributes.",
        "targets": ["Cargo.toml", "crates/iris-core/clippy.toml", "crates/iris-app/clippy.toml", "apps/desktop/clippy.toml"],
    },
    {
        "code": "IRIS-ARCH-007",
        "enforcement": "static",
        "summary": "Zero target_os cfg scatter inside the UI layer",
        "hint": "Move OS-specific logic into `apps/desktop/src/platform/` and expose a platform-neutral helper to UI.",
        "targets": ["apps/desktop/src/ui/", "apps/desktop/src/platform/"],
    },
    {
        "code": "IRIS-ARCH-008",
        "enforcement": "static",
        "summary": "Release devtools cfg gating, default feature isolation, and release debug-assertions guard",
        "hint": "Gate debug/probe control symbols behind `#[cfg(feature = \"devtools\")]` and keep devtools off by default.",
        "targets": ["Cargo.toml", "apps/desktop/Cargo.toml"],
    },
    {
        "code": "IRIS-ARCH-009",
        "enforcement": "static",
        "summary": "ThreadRole enum in crates/iris-base/src/rt/mod.rs synced 1-to-1 with docs/ARCHITECTURE.md section 6",
        "hint": "Update section 6 of `docs/ARCHITECTURE.md` whenever adding, renaming, or retiring a `ThreadRole` variant.",
        "targets": ["crates/iris-base/src/rt/mod.rs", "docs/ARCHITECTURE.md"],
    },
    {
        "code": "IRIS-ARCH-010",
        "enforcement": "static",
        "summary": "bounded_json validator and Unicode Bidi sanitization single-source parity",
        "hint": "Keep `iris-base`, `iris-api`, and `iris-plugin-sdk` JSON depth/validation and Bidi codepoint tables identical.",
        "targets": ["crates/iris-base/src/bounded_json.rs", "crates/iris-plugin-sdk/src/json.rs", "crates/iris-base/src/text.rs", "crates/iris-api/src/manifest.rs"],
    },
    {
        "code": "IRIS-UI-001",
        "enforcement": "behavior",
        "summary": "Every interactive control/button must expose valid semantic labels and pass UI fault-oracle checks",
        "hint": "Build interactive controls through `semantic_control.rs` and verify with `apps/desktop/examples/ui_gallery/fault_oracle.rs`.",
        "targets": ["apps/desktop/src/ui/semantic_control.rs", "apps/desktop/examples/ui_gallery/fault_oracle.rs"],
    },
    {
        "code": "IRIS-TYPE-001",
        "enforcement": "type",
        "summary": "PlaybackView read-only playback snapshot boundary (UI reads snapshots without blocking media/mpv)",
        "hint": "Expose immutable playback projections (`iris_core::State`, `iris_core::Session`, `iris_app::OpenRequest`) instead of raw paths or handles.",
        "targets": ["crates/iris-core/src/lib.rs", "crates/iris-app/src/lib.rs"],
    },
    {
        "code": "IRIS-TYPE-002",
        "enforcement": "type",
        "summary": "SelectedFile non-symlink regular-file handle with FileStamp identity verification",
        "hint": "Pass user-selected files across boundaries as `iris_base::fs_util::selected_file::SelectedFile` rather than raw paths.",
        "targets": ["crates/iris-base/src/fs_util/selected_file.rs"],
    },
    {
        "code": "IRIS-TYPE-003",
        "enforcement": "type",
        "summary": "ReadHandle lease-scoped resource reader revoked on cancellation or host change",
        "hint": "Route remote/archive media reads through `iris_app::resources::ReadHandle` instead of ambient network or filesystem handles.",
        "targets": ["crates/iris-app/src/resources.rs"],
    },
)

REQUIRED_STATIC_RULES: frozenset[str] = frozenset(
    str(rule["code"]) for rule in RULE_CATALOG if rule["enforcement"] == "static"
)


def verify_rule_registry(active_rules) -> None:
    """Fail closed if any required static architecture rule is omitted or unregistered."""
    active = set(active_rules)
    missing = sorted(REQUIRED_STATIC_RULES - active)
    _require(
        not missing,
        f"IRIS-ARCH-REGISTRY missing required static architecture rules: {', '.join(missing)}\n"
        "  Restore every required rule in scripts/check-project.py; silently omitting a rule is forbidden.",
    )
    unknown = sorted(active - REQUIRED_STATIC_RULES)
    _require(
        not unknown,
        f"IRIS-ARCH-REGISTRY unknown static architecture rules: {', '.join(unknown)}\n"
        "  Register every static rule in RULE_CATALOG in scripts/check-project.py.",
    )


# Dependencies with no released fix, and the exact (code, message) warnings
# each one may report. A new package or a new warning still fails the gate.
KNOWN_FUTURE_INCOMPATIBILITIES = {
    # macOS only: Iris still depends on block 0.1.6 directly (snapshot.rs) and
    # through cocoa. It is the crate's last release (superseded by block2), and
    # its `_NSConcreteStackBlock` static has an uninhabited type,
    # rust-lang/rust#74840.
    "block@0.1.6": [
        ("", "static of uninhabited type"),
    ],
}
FUTURE_INCOMPAT_WARNING_RE = re.compile(r"(?m)^> warning(?:\[([^]]+)\])?: ([^\r\n]+)")

KNOWN_MODULE_CYCLE_EDGES: dict[str, frozenset[tuple[str, str]]] = {
    "iris-core": frozenset(),
    "iris-app": frozenset(),
    "iris-plugin-host": frozenset(),
}

# Frozen 0.0.67 config builds the form and modal reads config.secret_key.
# Never carry this exception over to a new path.
FROZEN_WEBDAV_CYCLE_EDGES = frozenset({("config", "modal"), ("modal", "config")})

# No inherited UI cycle or disallowed-lint exemptions in the new workspace.
KNOWN_UI_CYCLE_EDGES: frozenset[tuple[str, str]] = frozenset()
DISALLOWED_LINT_SUPPRESSION_RE = re.compile(
    r"(?:#\s*!?\s*\[\s*)?\b(?:allow|expect)\s*\([^)]*\b(?:(?:clippy\s*::\s*)?disallowed_[A-Za-z0-9_]+|clippy\s*::\s*(?:style|all))\b[^)]*\)",
    re.S,
)


def check_future_incompatibilities(report):
    if not report.is_file():
        return
    data = json.loads(report.read_text(encoding="utf-8"))
    if data["version"] != 0:
        raise RuntimeError(f"Unknown Cargo future incompatibility report format: {report}")
    for entry in data["reports"]:
        for package, warning in entry["per_package"].items():
            warning = re.sub(r"\x1b\[[0-9;]*m", "", warning)
            if FUTURE_INCOMPAT_WARNING_RE.findall(warning) != KNOWN_FUTURE_INCOMPATIBILITIES.get(package):
                raise RuntimeError(f"Unexpected Cargo future incompatibility in {package}:\n{warning}")


_RUST_SCAN_RE = re.compile(
    r"//[^\n]*"
    r"|/\*"
    r'|\x22'
    r"|'(?:\\[^\n][^'\n]*'|[^'\\\n]'|\\'\Z)"
)
_STRING_TAIL_RE = re.compile(r'(?:[^"\\]+|\\[\s\S]?)*"?')
_BLOCK_COMMENT_RE = re.compile(r"/\*|\*/|\n")
_BRACE_RE = re.compile(r"[{}]")
_STDERR_LOCK = threading.Lock()


def _strip_rust(rust_src: str, *, blank_literals: bool, keep: frozenset[str] = frozenset()) -> str:
    """Strip Rust // and nested /* ... */ comments, optionally blanking string/char literals."""
    out: list[str] = []
    append = out.append
    pos = 0
    n = len(rust_src)
    search = _RUST_SCAN_RE.search
    tail_match = _STRING_TAIL_RE.match
    block_iter = _BLOCK_COMMENT_RE.finditer
    while pos < n:
        match = search(rust_src, pos)
        if match is None:
            append(rust_src[pos:])
            break
        start = match.start()
        tok = match.group(0)
        c0 = tok[0]
        if c0 == "/":
            if start > pos:
                append(rust_src[pos:start])
            if tok[1] == "/":
                pos = match.end()
            else:
                depth = 1
                pos = match.end()
                for bm in block_iter(rust_src, pos):
                    bt = bm.group(0)
                    if bt == "\n":
                        append("\n")
                    elif bt == "/*":
                        depth += 1
                    else:
                        depth -= 1
                        if depth == 0:
                            pos = bm.end()
                            break
                else:
                    pos = n
        elif c0 == '"':
            j = start - 1
            while j >= pos and rust_src[j] == "#":
                j -= 1
            raw_start = -1
            if j >= pos and rust_src[j] == "r":
                if j - 1 >= pos and rust_src[j - 1] in ("b", "c"):
                    if j - 1 == 0 or not (rust_src[j - 2].isalnum() or rust_src[j - 2] == "_"):
                        raw_start = j - 1
                elif j == 0 or not (rust_src[j - 1].isalnum() or rust_src[j - 1] == "_"):
                    raw_start = j
            if raw_start != -1:
                if raw_start > pos:
                    append(rust_src[pos:raw_start])
                end_marker = '"' + ("#" * (start - j - 1))
                end = rust_src.find(end_marker, start + 1)
                if end == -1:
                    append('""' if blank_literals else rust_src[raw_start:])
                    break
                end_pos = end + len(end_marker)
                if keep and rust_src[start + 1:end] in keep:
                    append(rust_src[start:end + 1])
                elif blank_literals:
                    append('""')
                    nl = rust_src.count("\n", raw_start, end_pos)
                    if nl:
                        append("\n" * nl)
                else:
                    append(rust_src[raw_start:end_pos])
                pos = end_pos
            else:
                if start > pos:
                    append(rust_src[pos:start])
                tm = tail_match(rust_src, start + 1)
                end_pos = tm.end() if tm is not None else n
                if keep and rust_src[start + 1:end_pos - 1] in keep:
                    append(rust_src[start:end_pos])
                elif blank_literals:
                    append('""')
                    nl = rust_src.count("\n", start, end_pos)
                    if nl:
                        append("\n" * nl)
                else:
                    append(rust_src[start:end_pos])
                pos = end_pos
        else:
            if start > pos:
                append(rust_src[pos:start])
            append("'x'" if blank_literals else tok)
            pos = match.end()
    return "".join(out)


def strip_comments(rust_src: str) -> str:
    return _strip_rust(rust_src, blank_literals=False)


def strip_comments_and_literals(rust_src: str) -> str:
    return _strip_rust(rust_src, blank_literals=True)


def find_matching_brace(sanitized_src: str, open_idx: int) -> int:
    """Find matching `}` for `{` at `open_idx` in comment-and-literal-stripped Rust code."""
    n = len(sanitized_src)
    _require(0 <= open_idx < n and sanitized_src[open_idx] == "{", "expected `{` at open_idx")
    depth = 0
    for match in _BRACE_RE.finditer(sanitized_src, open_idx):
        if match.group(0) == "{":
            depth += 1
        else:
            depth -= 1
            if depth == 0:
                return match.start()
    raise AssertionError("Unclosed `{` in `#[cfg(test)]` block")


CFG_TEST_ATTR_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
OUTER_ATTR_RE = re.compile(r"#\s*\[[^\]]*\]")
SEMI_TERMINATED_ITEM_RE = re.compile(
    r"(?:pub(?:\s*\([^)]*\)\s*|\s+))?"
    r"(?:use|type|static|extern\s+crate|"
    r"const(?!\s+(?:unsafe\s+)?(?:extern(?:\s*\"[^\"]*\"\s*|\s+))?fn\b))\b"
)
_CFG_ITEM_DELIM_RE = re.compile(r"[{};]")


def strip_cfg_test_items(sanitized_src: str) -> str:
    """Remove all `#[cfg(test)]`-annotated items/blocks from comment-and-literal-stripped Rust code."""
    return _strip_cfg_items(sanitized_src, CFG_TEST_ATTR_RE)


def _strip_cfg_items(sanitized_src: str, attr: re.Pattern) -> str:
    match = attr.search(sanitized_src)
    if match is None:
        return sanitized_src
    chunks: list[str] = []
    cursor = 0
    n = len(sanitized_src)
    while match is not None:
        start = match.start()
        chunks.append(sanitized_src[cursor:start])
        pos = match.end()
        while pos < n:
            while pos < n and sanitized_src[pos].isspace():
                pos += 1
            attr_match = OUTER_ATTR_RE.match(sanitized_src, pos)
            if attr_match is None:
                break
            pos = attr_match.end()
        semi_only = SEMI_TERMINATED_ITEM_RE.match(sanitized_src, pos) is not None
        depth = 0
        end = n
        for delim in _CFG_ITEM_DELIM_RE.finditer(sanitized_src, pos):
            ch = delim.group(0)
            if ch == "{":
                if not semi_only and depth == 0:
                    end = find_matching_brace(sanitized_src, delim.start()) + 1
                    break
                depth += 1
            elif ch == "}":
                depth = max(0, depth - 1)
            elif ch == ";" and depth == 0:
                end = delim.start() + 1
                break
        nl = sanitized_src.count("\n", start, end)
        if nl:
            chunks.append("\n" * nl)
        cursor = end
        match = attr.search(sanitized_src, cursor)
    chunks.append(sanitized_src[cursor:])
    return "".join(chunks)


def prod_code_only(text: str) -> str:
    return strip_cfg_test_items(strip_comments_and_literals(text))


def is_standalone_test_file(path: Path, rel: Path) -> bool:
    name = path.name
    return (
        "/tests/" in rel.as_posix()
        or "tests" in rel.parts
        or name in ("tests.rs", "test_util.rs", "test_support.rs", "fixtures.rs")
        or name.endswith("_tests.rs")
    )


NEXT_PACKAGE_ROOTS = ("apps", "tools", "sdk", "contracts", "plugins/bundled")
SOURCE_ROOTS = ("crates", "examples", "scripts", "build", *NEXT_PACKAGE_ROOTS)
SDK_FIXTURE_MANIFEST = "crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.toml"
SDK_STANDALONE_MANIFESTS = (
    SDK_FIXTURE_MANIFEST,
    "crates/iris-plugin-sdk/examples/viewer/Cargo.toml",
)


def project_sources(root: Path, pattern: str, *, directories=SOURCE_ROOTS):
    """Use the same source roots for Rust policies and Cargo membership."""
    for directory in directories:
        base = root / directory
        if not base.is_dir():
            continue
        for current, subdirs, files in os.walk(base):
            subdirs[:] = sorted(set(subdirs) - {"target", "node_modules", ".git", "__pycache__"})
            for name in sorted(files):
                if Path(name).match(pattern):
                    yield Path(current) / name


def check_workspace_manifests(root: Path, packages: dict):
    """An unregistered local package cannot evade the workspace dependency rules."""
    on_disk = {path.relative_to(root).as_posix() for path in project_sources(root, "Cargo.toml")}
    on_disk.difference_update(SDK_STANDALONE_MANIFESTS)
    members = {Path(pkg["manifest_path"]).relative_to(root).as_posix() for pkg in packages.values()}
    _require(
        on_disk == members,
        f"IRIS-ARCH-001 Cargo.toml: Workspace manifest mismatch: {sorted(on_disk ^ members)}\n"
        "  Register every local package in workspace.members or remove orphaned Cargo.toml files.",
    )


TOP_MOD_DECL_RE = re.compile(r"(?m)^\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:;|\{)")
USE_STMT_RE = re.compile(r"(?<![A-Za-z0-9_])(?:pub(?:\s*\([^)]*\))?\s+)?use\s+(?!<)([^;]+);")
QUALIFIED_REL_PATH_RE = re.compile(r"(?<![A-Za-z0-9_:])((?:crate|super|self)(?:::[A-Za-z_][A-Za-z0-9_]*)+)")


def expand_use_tree(tree: str) -> list[str]:
    """Expand a Rust `use` tree (including nested braces and `as` aliases) into flat `::` paths."""
    return [path for path, _ in _use_bindings(tree)]


def _use_bindings(tree: str) -> list[tuple[str, str | None]]:
    """Return the original path and optional local name for each leaf."""
    def parse_group(text: str, idx: int) -> tuple[list[tuple[str, str | None]], int]:
        items = []
        n = len(text)
        while idx < n:
            while idx < n and text[idx].isspace():
                idx += 1
            if idx >= n or text[idx] == "}":
                break
            if text[idx] == ",":
                idx += 1
                continue
            buf: list[str] = []
            while idx < n and text[idx] not in "{,}":
                buf.append(text[idx])
                idx += 1
            raw_prefix = "".join(buf).strip()
            if idx < n and text[idx] == "{":
                children, idx = parse_group(text, idx + 1)
                if idx < n and text[idx] == "}":
                    idx += 1
                compact_base = re.sub(r"\s+", "", raw_prefix).removesuffix("::")
                for child, alias in children:
                    if child == "self":
                        if compact_base:
                            items.append((compact_base, alias))
                    else:
                        items.append((f"{compact_base}::{child}" if compact_base else child, alias))
            elif raw_prefix:
                before_alias, *alias = re.split(r"\s+as\s+", raw_prefix, maxsplit=1)
                compact = re.sub(r"\s+", "", before_alias)
                if compact:
                    items.append((compact, alias[0].strip() if alias else None))
        return items, idx

    expanded, _ = parse_group(tree, 0)
    return expanded


def _resolve_target_top_module(
    path_expr: str,
    mod_chain: list[str],
    top_mods: set[str],
) -> str | None:
    if path_expr.startswith("::"):
        return None
    segs = [seg for seg in path_expr.split("::") if seg]
    if not segs:
        return None
    if segs[0] == "crate":
        cur: list[str] = []
        rest = segs[1:]
    elif segs[0] in ("super", "self"):
        cur = list(mod_chain)
        rest = segs
    else:
        return None
    while rest and rest[0] in ("super", "self"):
        head = rest.pop(0)
        if head == "super":
            if not cur:
                return None
            cur.pop()
    resolved = cur + rest
    if resolved and resolved[0] in top_mods:
        return resolved[0]
    return None


def extract_crate_module_edges(
    src_dir: Path,
    *,
    prod_code_reader=None,
) -> tuple[set[str], set[tuple[str, str]]]:
    """Extract top-level modules and directed inter-module edges for a crate's `src/` directory."""
    read_prod = prod_code_reader or (lambda p: prod_code_only(p.read_text(encoding="utf-8")))
    top_mods: set[str] = set()
    for root_file in ("lib.rs", "main.rs"):
        rp = src_dir / root_file
        if rp.is_file():
            root_prod = read_prod(rp)
            for match in TOP_MOD_DECL_RE.finditer(root_prod):
                top_mods.add(match.group(1))

    edges: set[tuple[str, str]] = set()
    if not top_mods:
        return top_mods, edges

    for rs in sorted(src_dir.rglob("*.rs")):
        rel_src = rs.relative_to(src_dir)
        if is_standalone_test_file(rs, Path("src") / rel_src):
            continue
        parts = rel_src.parts
        if len(parts) == 1 and parts[0] in ("lib.rs", "main.rs"):
            continue
        src_mod = parts[0].removesuffix(".rs")
        if src_mod not in top_mods:
            continue
        mod_chain = list(parts[:-1])
        if parts[-1] != "mod.rs":
            mod_chain.append(parts[-1].removesuffix(".rs"))

        prod_code = read_prod(rs)
        for match in USE_STMT_RE.finditer(prod_code):
            for path_expr in expand_use_tree(match.group(1)):
                target = _resolve_target_top_module(path_expr, mod_chain, top_mods)
                if target is not None and target != src_mod:
                    edges.add((src_mod, target))
        for match in QUALIFIED_REL_PATH_RE.finditer(prod_code):
            target = _resolve_target_top_module(match.group(1), mod_chain, top_mods)
            if target is not None and target != src_mod:
                edges.add((src_mod, target))
    return top_mods, edges


def tarjan_sccs(nodes: set[str], edges: set[tuple[str, str]]) -> list[list[str]]:
    """Return non-trivial strongly connected components (each with >=2 modules) in deterministic order."""
    adj = {node: sorted(dst for src, dst in edges if src == node) for node in nodes}
    next_index = 0
    indices: dict[str, int] = {}
    lowlink: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    sccs: list[list[str]] = []

    def strongconnect(v: str):
        nonlocal next_index
        indices[v] = next_index
        lowlink[v] = next_index
        next_index += 1
        stack.append(v)
        on_stack.add(v)
        for w in adj.get(v, ()):
            if w not in indices:
                strongconnect(w)
                lowlink[v] = min(lowlink[v], lowlink[w])
            elif w in on_stack:
                lowlink[v] = min(lowlink[v], indices[w])
        if lowlink[v] == indices[v]:
            comp: list[str] = []
            while True:
                w = stack.pop()
                on_stack.remove(w)
                comp.append(w)
                if w == v:
                    break
            if len(comp) > 1:
                sccs.append(sorted(comp))

    for node in sorted(nodes):
        if node not in indices:
            strongconnect(node)
    return sorted(sccs)


def _format_edges(edge_set) -> str:
    ordered = sorted(edge_set)
    return ", ".join(f"{u} -> {v}" for u, v in ordered) if ordered else "none"


def check_module_cycle_ratchet(
    crates_dir: Path,
    baseline: dict[str, frozenset[tuple[str, str]]] = KNOWN_MODULE_CYCLE_EDGES,
    *,
    prod_code_reader=None,
):
    """Find conventional Rust roots at any depth, even before workspace registration."""
    roots = {p.parent.parent for p in project_sources(crates_dir, "*.rs", directories=(".",))
             if p.parent.name == "src" and p.name in {"lib.rs", "main.rs"}}
    seen_crates: set[str] = set()
    for crate_dir in sorted(roots):
        src_dir = crate_dir / "src"
        crate_name = crate_dir.relative_to(crates_dir).as_posix()
        seen_crates.add(crate_name)
        nodes, edges = extract_crate_module_edges(src_dir, prod_code_reader=prod_code_reader)
        sccs = tarjan_sccs(nodes, edges)
        cycle_edges = frozenset(
            (u, v)
            for scc in sccs
            for scc_set in (set(scc),)
            for (u, v) in edges
            if u in scc_set and v in scc_set
        )
        expected = baseline.get(crate_name, frozenset())
        legacy = baseline is KNOWN_MODULE_CYCLE_EDGES and crate_dir == ROOT / "crates/iris-plugin-webdav"
        if legacy:
            expected = FROZEN_WEBDAV_CYCLE_EDGES
        if cycle_edges != expected:
            added = cycle_edges - expected
            resolved = expected - cycle_edges
            scc_desc = "; ".join("[" + ", ".join(scc) + "]" for scc in sccs) if sccs else "none"
            lines = [
                f"IRIS-ARCH-003 {crate_name}: Module cycle ratchet mismatch in `{crate_name}`:",
                f"  SCCs ({len(sccs)}): {scc_desc}",
                f"  Current cycle edges ({len(cycle_edges)}): {_format_edges(cycle_edges)}",
            ]
            if added:
                lines.append(f"  New cycle edges (forbidden): {_format_edges(added)}")
            if resolved:
                source = "FROZEN_WEBDAV_CYCLE_EDGES" if legacy else "KNOWN_MODULE_CYCLE_EDGES"
                lines.append(f"  Resolved cycle edges (remove from {source}): {_format_edges(resolved)}")
            lines.append("  Break the cycle by extracting shared types or moving the reverse dependency to the caller.")
            raise AssertionError("\n".join(lines))

    stale_crates = sorted(name for name, edges in baseline.items() if edges and name not in seen_crates)
    _require(
        not stale_crates,
        f"IRIS-ARCH-003 scripts/check-project.py: KNOWN_MODULE_CYCLE_EDGES references missing crates: {', '.join(stale_crates)}",
    )


def _resolve_target_ui_submodule(
    path_expr: str,
    mod_chain: list[str],
    submods: set[str],
) -> str | None:
    if path_expr.startswith("::"):
        return None
    segs = [seg for seg in path_expr.split("::") if seg]
    if not segs:
        return None
    if segs[0] == "crate":
        cur: list[str] = []
        rest = segs[1:]
    elif segs[0] in ("super", "self"):
        cur = list(mod_chain)
        rest = segs
    else:
        return None
    while rest and rest[0] in ("super", "self"):
        head = rest.pop(0)
        if head == "super":
            if not cur:
                return None
            cur.pop()
    resolved = cur + rest
    if len(resolved) >= 2 and resolved[0] == "ui" and resolved[1] in submods:
        return resolved[1]
    return None


def extract_ui_submodule_edges(
    ui_dir: Path,
    *,
    prod_code_reader=None,
) -> tuple[set[str], set[tuple[str, str]]]:
    """Extract top-level submodules declared in `ui/mod.rs` and directed inter-submodule edges."""
    read_prod = prod_code_reader or (lambda p: prod_code_only(p.read_text(encoding="utf-8")))
    submods: set[str] = set()
    mod_rs = ui_dir / "mod.rs"
    if mod_rs.is_file():
        root_prod = read_prod(mod_rs)
        for match in TOP_MOD_DECL_RE.finditer(root_prod):
            submods.add(match.group(1))

    edges: set[tuple[str, str]] = set()
    if not submods:
        return submods, edges

    for rs in sorted(ui_dir.rglob("*.rs")):
        rel_ui = rs.relative_to(ui_dir)
        if is_standalone_test_file(rs, Path("src/ui") / rel_ui):
            continue
        parts = rel_ui.parts
        if len(parts) == 1 and parts[0] == "mod.rs":
            continue
        src_mod = parts[0].removesuffix(".rs")
        if src_mod not in submods:
            continue
        mod_chain = ["ui", *parts[:-1]]
        if parts[-1] != "mod.rs":
            mod_chain.append(parts[-1].removesuffix(".rs"))

        prod_code = read_prod(rs)
        for match in USE_STMT_RE.finditer(prod_code):
            for path_expr in expand_use_tree(match.group(1)):
                target = _resolve_target_ui_submodule(path_expr, mod_chain, submods)
                if target is not None and target != src_mod:
                    edges.add((src_mod, target))
        for match in QUALIFIED_REL_PATH_RE.finditer(prod_code):
            target = _resolve_target_ui_submodule(match.group(1), mod_chain, submods)
            if target is not None and target != src_mod:
                edges.add((src_mod, target))
    return submods, edges


def check_ui_submodule_cycles(
    ui_dir: Path,
    baseline: frozenset[tuple[str, str]] = KNOWN_UI_CYCLE_EDGES,
    *,
    prod_code_reader=None,
):
    """Enforce a one-way cycle ratchet on top-level submodules inside `apps/desktop/src/ui/`."""
    nodes, edges = extract_ui_submodule_edges(ui_dir, prod_code_reader=prod_code_reader)
    sccs = tarjan_sccs(nodes, edges)
    cycle_edges = frozenset(
        (u, v)
        for scc in sccs
        for scc_set in (set(scc),)
        for (u, v) in edges
        if u in scc_set and v in scc_set
    )
    if cycle_edges != baseline:
        added = cycle_edges - baseline
        resolved = baseline - cycle_edges
        scc_desc = "; ".join("[" + ", ".join(scc) + "]" for scc in sccs) if sccs else "none"
        lines = [
            "IRIS-ARCH-003 apps/desktop/src/ui/: UI submodule cycle ratchet mismatch in `apps/desktop/src/ui/`:",
            f"  SCCs ({len(sccs)}): {scc_desc}",
            f"  Current cycle edges ({len(cycle_edges)}): {_format_edges(cycle_edges)}",
        ]
        if added:
            lines.append(f"  New UI cycle edges (forbidden): {_format_edges(added)}")
        if resolved:
            lines.append(
                f"  Resolved UI cycle edges (remove from KNOWN_UI_CYCLE_EDGES): {_format_edges(resolved)}"
            )
        lines.append("  Break the UI submodule cycle by moving shared types up or keeping dependencies one-way.")
        raise AssertionError("\n".join(lines))


_LOCK_METHOD = r"\.\s*(?:lock|read|write)\s*\(\s*\)"
_UNWRAP = r"\.\s*(?:unwrap|expect)\s*\("
POISON_UNWRAP_RE = re.compile(_LOCK_METHOD + r"\s*" + _UNWRAP)
_LET_LOCAL = re.compile(r"let\s+(?:mut\s+)?(\w+)\b(?:\s*:[^=]+)?\s*=\s*")
_LOCK_RHS = re.compile(r"[\w:.\s()]+" + _LOCK_METHOD)
_LOCAL_UNWRAP = re.compile(r"\b(\w+)\s*" + _UNWRAP)
RAW_THREAD_SPAWN_RE = re.compile(
    r"\bthread\s*::\s*(?:spawn|Builder|scope)\b"
    r"|\buse\s+std::thread::(?:\{[^}]*\b(?:spawn|Builder|scope)\b|(?:spawn|Builder|scope)\b|\*)"
)
_THREAD_TOKENS = re.compile(USE_STMT_RE.pattern + r"|[{}]|\b(\w+)\s*::\s*(?:spawn|Builder|scope)\b")


def _unwraps_lock_local_offset(code: str) -> int | None:
    """Track simple let bindings in lexical blocks only and return the exact offending offset."""
    if not _LOCAL_UNWRAP.search(code):
        return None
    scopes = [set()]
    start = 0
    for end in _CFG_ITEM_DELIM_RE.finditer(code):
        raw_stmt = code[start:end.start()]
        leading = len(raw_stmt) - len(raw_stmt.lstrip())
        stmt_offset = start + leading
        statement = raw_stmt.strip()
        start = end.end()
        names = scopes[-1]
        if names:
            for call in _LOCAL_UNWRAP.finditer(statement):
                if call[1] in names and not statement[:call.start()].rstrip().endswith((".", "::")):
                    return stmt_offset + call.start()
        if end[0] == "{":
            scopes.append(names.copy())
        elif end[0] == "}":
            if len(scopes) > 1:
                scopes.pop()
        elif binding := _LET_LOCAL.match(statement):
            names.discard(binding[1])
            if _LOCK_RHS.fullmatch(statement, binding.end()):
                names.add(binding[1])
    return None


def _unwraps_lock_local(code: str) -> bool:
    return _unwraps_lock_local_offset(code) is not None


def _thread_via_alias(code: str) -> re.Match | None:
    """Recognize explicit std::thread aliases in the declaring block and nested blocks."""
    scopes = [set()]
    for token in _THREAD_TOKENS.finditer(code):
        names = scopes[-1]
        if token[0] == "{":
            scopes.append(names.copy())
        elif token[0] == "}":
            if len(scopes) > 1:
                scopes.pop()
        elif token[1]:
            for path, alias in _use_bindings(token[1]):
                path = path.removeprefix("::")
                module, _, item = path.rpartition("::")
                if (module == "std::thread" or module in names) and item in {"spawn", "scope", "Builder", "*"}:
                    return token
                name = alias or item
                if path == "std::thread":
                    names.add(name)
                else:
                    names.discard(name)
        elif token[2] in names and not code[:token.start()].rstrip().endswith("::"):
            return token
    return None


def check_lock_poisoning(rel: Path, text: str, *, prod_code: str | None = None):
    """Production code recovers a poisoned lock instead of cascading one panic into every later caller."""
    code = prod_code_only(text) if prod_code is None else prod_code
    match = POISON_UNWRAP_RE.search(code)
    offset = match.start() if match is not None else _unwraps_lock_local_offset(code)
    if offset is not None:
        line = _line_number(code, offset)
        raise AssertionError(
            f"IRIS-ARCH-004 {rel.as_posix()}:{line}: {rel} unwraps a lock result in production code; "
            "use `.unwrap_or_else(PoisonError::into_inner)`"
        )


# Register an exact tool path only with tests for bounds, cancellation, cleanup and redaction.
TOOL_THREAD_ENTRIES: frozenset[str] = frozenset()


def check_thread_spawns(rel: Path, text: str, *, prod_code: str | None = None):
    """Host threads use iris-base. Each reviewed standalone tool entry may open one scope."""
    path = rel.as_posix()
    if path == "crates/iris-base/src/rt/mod.rs":
        return
    code = prod_code_only(text) if prod_code is None else prod_code
    tool = path.startswith("tools/")
    if tool and path in TOOL_THREAD_ENTRIES:
        code = re.sub(r"\bstd\s*::\s*thread\s*::\s*scope\s*(?=\()", "", code, count=1)
    match = RAW_THREAD_SPAWN_RE.search(code)
    if match is None and "thread" in code:
        match = _thread_via_alias(code)
    if match is not None:
        line = _line_number(code, match.start())
        hint = (
            "use a single `std::thread::scope` in a reviewed tool entry (TOOL_THREAD_ENTRIES)"
            if tool
            else "use `iris_base::rt::{spawn_thread, spawn_thread_named}`"
        )
        raise AssertionError(
            f"IRIS-ARCH-005 {path}:{line}: {rel} spawns an unregistered OS thread via `{match.group(0)}`; {hint}"
        )


_THREAD_ROLE_ENTRY_RE = re.compile(r"([A-Z][A-Za-z0-9_]*)\s*=>\s*\(\s*\"([^\"]+)\"")
_ARCH_THREAD_ROW_RE = re.compile(r"^\|\s*`([A-Z][A-Za-z0-9_]*)`\s*\|\s*`([^`]+)`")


def check_thread_role_registry_sources(rt_src: str, arch_doc: str):
    """Verify every ThreadRole variant in iris-base/rt/mod.rs matches docs/ARCHITECTURE.md section 6."""
    stripped_rt = strip_comments(rt_src)
    macro_start = stripped_rt.find("thread_roles!")
    _require(
        macro_start != -1,
        "IRIS-ARCH-009 crates/iris-base/src/rt/mod.rs:1: missing `thread_roles!` registry macro",
    )
    open_brace = stripped_rt.find("{", macro_start)
    close_brace = find_matching_brace(stripped_rt, open_brace)
    body = stripped_rt[open_brace + 1:close_brace]
    registered: dict[str, str] = {}
    for match in _THREAD_ROLE_ENTRY_RE.finditer(body):
        role, base_name = match.group(1), match.group(2)
        _require(
            role not in registered,
            f"IRIS-ARCH-009 crates/iris-base/src/rt/mod.rs: duplicate ThreadRole `{role}`",
        )
        registered[role] = base_name
    _require(
        bool(registered),
        "IRIS-ARCH-009 crates/iris-base/src/rt/mod.rs: empty ThreadRole registry",
    )

    section_match = re.search(r"(?m)^## 6\.", arch_doc)
    _require(
        section_match is not None,
        "IRIS-ARCH-009 docs/ARCHITECTURE.md:1: missing section 6 thread registry table",
    )
    next_section = re.search(r"(?m)^## 7\.", arch_doc[section_match.end():])
    section_text = (
        arch_doc[section_match.start():section_match.end() + next_section.start()]
        if next_section is not None
        else arch_doc[section_match.start():]
    )
    section_start_line = _line_number(arch_doc, section_match.start())
    documented: dict[str, tuple[str, int]] = {}
    for rel_idx, line_text in enumerate(section_text.splitlines()):
        row = _ARCH_THREAD_ROW_RE.match(line_text.strip())
        if row:
            role, doc_name = row.group(1), row.group(2)
            line_no = section_start_line + rel_idx
            _require(
                role not in documented,
                f"IRIS-ARCH-009 docs/ARCHITECTURE.md:{line_no}: duplicate ThreadRole `{role}` row",
            )
            documented[role] = (doc_name, line_no)

    missing_in_docs = sorted(registered.keys() - documented.keys())
    extra_in_docs = sorted(documented.keys() - registered.keys())
    name_mismatches = sorted(
        f"{role} (rt={registered[role]!r}, doc={documented[role][0]!r} at line {documented[role][1]})"
        for role in registered.keys() & documented.keys()
        if registered[role] != documented[role][0]
    )
    if missing_in_docs or extra_in_docs or name_mismatches:
        parts = []
        if missing_in_docs:
            parts.append(f"undocumented roles: {', '.join(missing_in_docs)}")
        if extra_in_docs:
            parts.append(f"retired/extra roles in docs: {', '.join(extra_in_docs)}")
        if name_mismatches:
            parts.append(f"thread name mismatches: {', '.join(name_mismatches)}")
        raise AssertionError(
            f"IRIS-ARCH-009 docs/ARCHITECTURE.md:{section_start_line}: ThreadRole registry out of sync ({'; '.join(parts)})\n"
            "  Update section 6 of `docs/ARCHITECTURE.md` to match `thread_roles!` in `crates/iris-base/src/rt/mod.rs`."
        )


def check_thread_role_registry(root: Path, *, raw_code_reader=None):
    rt_path = root / "crates/iris-base/src/rt/mod.rs"
    arch_path = root / "docs/ARCHITECTURE.md"
    if not rt_path.is_file() or not arch_path.is_file():
        return
    read_raw = raw_code_reader or (lambda p: p.read_text(encoding="utf-8"))
    check_thread_role_registry_sources(read_raw(rt_path), read_raw(arch_path))


def check_clippy_disallowed_configs(root: Path):
    """Keep the workspace lints and crate boundaries active."""
    root_cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    clippy_lints = root_cargo.get("workspace", {}).get("lints", {}).get("clippy", {})
    for lint in ("disallowed_methods", "disallowed_types"):
        _require(
            clippy_lints.get(lint) == "deny",
            f"IRIS-ARCH-006 Cargo.toml: Workspace Cargo.toml must deny `clippy::{lint}`\n"
            "  Restore `[workspace.lints.clippy]` disallowed lint denials in root `Cargo.toml`.",
        )

    def configured_section_paths(rel_toml: str, key: str) -> set[str]:
        data = tomllib.loads((root / rel_toml).read_text(encoding="utf-8"))
        paths: set[str] = set()
        for entry in data.get(key, []):
            if isinstance(entry, str):
                paths.add(entry)
            elif isinstance(entry, dict) and isinstance(entry.get("path"), str):
                paths.add(entry["path"])
        return paths

    for crate in ("iris-core", "iris-app", "iris-script"):
        rel = f"crates/{crate}/clippy.toml"
        _require((root / rel).is_file(), f"IRIS-ARCH-006 {rel}: {rel} missing")
        types = configured_section_paths(rel, "disallowed-types")
        methods = configured_section_paths(rel, "disallowed-methods")
        for name in ("std::fs::File", "std::net::TcpStream", "std::net::UdpSocket", "std::process::Command"):
            _require(
                name in types,
                f"IRIS-ARCH-006 {rel}: {rel} must disallow type `{name}`\n"
                f"  Restore `{name}` in `{rel}` under `disallowed-types`.",
            )
        for name in ("std::fs::read", "std::fs::read_to_string", "std::fs::write",
                     "std::thread::sleep", "std::process::exit"):
            _require(
                name in methods,
                f"IRIS-ARCH-006 {rel}: {rel} must disallow method `{name}`\n"
                f"  Restore `{name}` in `{rel}` under `disallowed-methods`.",
            )
        if crate == "iris-script":
            for name in ("std::env::var", "std::env::var_os", "std::env::vars"):
                _require(
                    name in methods,
                    f"IRIS-ARCH-006 {rel}: {rel} must disallow method `{name}`\n"
                    f"  Restore `{name}` in `{rel}` under `disallowed-methods`.",
                )

    ui = "apps/desktop/clippy.toml"
    methods = configured_section_paths(ui, "disallowed-methods")
    for name in ("std::thread::sleep", "std::process::exit", "std::env::set_var", "std::env::remove_var",
                 "std::sync::mpsc::Receiver::recv"):
        _require(
            name in methods,
            f"IRIS-ARCH-006 {ui}: {ui} must disallow method `{name}`\n"
            f"  Restore `{name}` in `{ui}` under `disallowed-methods`.",
        )


def check_disallowed_lint_suppressions(rel: Path, raw_text: str, *, sanitized: str | None = None):
    sanitized_src = strip_comments_and_literals(raw_text) if sanitized is None else sanitized
    offending = DISALLOWED_LINT_SUPPRESSION_RE.search(sanitized_src)
    if offending is not None:
        line = _line_number(sanitized_src, offending.start())
        raise AssertionError(
            f"IRIS-ARCH-006 {rel.as_posix()}:{line}: {rel} suppresses `clippy::disallowed_*` "
            f"(or group style/all) without authorization: `{offending.group(0)}`\n"
            "  Remove the disallowed lint suppression and route through the approved boundary."
        )


UI_OS_KEY_RE = re.compile(r"\b(?:target_os|target_family)\b")
UI_CFG_HEAD_RE = re.compile(r"\bcfg(?:_attr)?!?\s*\(")
UI_OS_PRED_RE = re.compile(r"\b(?:windows|unix|macos|linux)\b")


def _find_ui_os_cfg(prod_code: str) -> tuple[int, str] | None:
    hit = UI_OS_KEY_RE.search(prod_code)
    best = (hit.start(), hit.group(0)) if hit is not None else None
    for head in UI_CFG_HEAD_RE.finditer(prod_code):
        if best is not None and head.start() >= best[0]:
            break
        depth = 0
        end = head.end()
        for idx in range(head.end() - 1, len(prod_code)):
            ch = prod_code[idx]
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    end = idx + 1
                    break
        snippet = prod_code[head.start():end]
        if UI_OS_PRED_RE.search(snippet):
            best = (head.start(), snippet)
            break
    return best


def check_ui_target_os(rel: Path, raw_text: str, *, prod_code: str | None = None):
    if "target_os" in raw_text:
        no_comments = strip_comments(raw_text)
        match = re.search(r"\btarget_os\b", no_comments)
        if match is not None:
            line = _line_number(no_comments, match.start())
            raise AssertionError(
                f"IRIS-ARCH-007 {rel.as_posix()}:{line}: {rel} scatters target_os cfg in UI layer\n"
                "  Move OS-specific logic into `apps/desktop/src/platform/` and expose a platform-neutral helper to UI."
            )
    if prod_code is None:
        prod_code = strip_cfg_test_items(strip_comments_and_literals(raw_text))
    found = _find_ui_os_cfg(prod_code)
    if found is not None:
        pos, snippet = found
        line = _line_number(prod_code, pos)
        raise AssertionError(
            f"IRIS-ARCH-007 {rel.as_posix()}:{line}: {rel} scatters OS-specific cfg in UI layer (`{snippet}`)\n"
            "  Move OS-specific logic into `apps/desktop/src/platform/` and expose a platform-neutral helper to UI."
        )


def check_rust_sources(root: Path, *, read_raw=None, read_no_literals=None, read_prod=None) -> list[Path]:
    paths = list(project_sources(root, "*.rs"))
    for path in paths:
        rel = path.relative_to(root)
        posix = rel.as_posix()
        raw = read_raw(path) if read_raw else path.read_text(encoding="utf-8")
        sanitized = read_no_literals(path) if read_no_literals else strip_comments_and_literals(raw)
        check_disallowed_lint_suppressions(rel, raw, sanitized=sanitized)
        if is_standalone_test_file(path, rel):
            if posix.startswith(("crates/iris/src/ui/", "apps/desktop/src/ui/")):
                check_ui_target_os(rel, raw, prod_code="")
            continue
        if CONTROL_SYMBOLS.search(raw):
            check_control_gate(posix, raw)
        prod = read_prod(path) if read_prod else strip_cfg_test_items(sanitized)
        if posix.startswith(("crates/iris/src/ui/", "apps/desktop/src/ui/")):
            check_ui_target_os(rel, raw, prod_code=prod)
        check_lock_poisoning(rel, raw, prod_code=prod)
        check_thread_spawns(rel, raw, prod_code=prod)
    for directory in NEXT_PACKAGE_ROOTS:
        if (root / directory).is_dir():
            check_module_cycle_ratchet(root / directory, baseline={}, prod_code_reader=read_prod)
    return paths


def check_scaffold_pins(packages: dict, pins: dict):
    for crate in ("iris-api", "iris-plugin-sdk"):
        _require(pins.get(crate) == packages[crate]["version"],
                 f"{crate} and its scaffold must agree on the Cargo version")


TREE_COMMAND = ["cargo", "tree", "--offline", "--locked"]


def run_cargo_tree(extra_args: list[str], *, cwd: Path = ROOT) -> str:
    """Only --prepare may fetch missing Cargo dependencies."""
    cmd = [*TREE_COMMAND, *extra_args]
    result = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if result.returncode:
        with _STDERR_LOCK:
            print(result.stderr, file=sys.stderr)
            print("If dependencies are missing, run scripts/check-project.py --prepare first.", file=sys.stderr)
        raise subprocess.CalledProcessError(result.returncode, cmd, output=result.stdout, stderr=result.stderr)
    return result.stdout


# Cargo's {p} prints the original package name even when a manifest renames the dependency.
TREE_OPTIONS = [
    "-e", "normal,build,dev", "--target", "all", "--all-features",
    "--color", "never", "--charset", "ascii", "--format", "{p}",
]


# Only edges already wired in the desktop are mandatory. See the direct
# dependency table at the start of docs/ARCHITECTURE.md, not the frozen graph.
HOST_EDGES = {
    "iris": {"iris-app", "iris-media", "iris-base", "iris-data", "iris-editor", "iris-plugin-host", "iris-updater"},
    "iris-app": {"iris-core", "iris-base"},
    "iris-core": set(),
    "iris-media": {"iris-base", "iris-core", "iris-mpv"},
    "iris-mpv": set(),
    "iris-base": set(),
    "iris-updater": {"iris-base"},
    "iris-data": {"iris-base", "iris-core"},
    # A standalone control, and the only package besides the desktop that may use GPUI.
    "iris-editor": set(),
    "iris-script": set(),
    "iris-plugin-host": {"iris-core", "iris-api", "iris-base", "iris-script"},
    "iris-cli": {"iris-api", "iris-script"},
    "iris-pdf-worker": set(),
}
WORKSPACE_EDGES = {**HOST_EDGES, "iris-api": set(), "iris-plugin-sdk": {"iris-api"}}


# Prepare the shared cache in batches, but audit each rooted tree separately.
# Cargo elides duplicate branches across roots in a combined tree.
ADAPTER_TREES = ("iris-data", "iris-script", "iris-plugin-host", "iris-cli", "iris-updater", "iris-pdf-worker")
TREE_ARGS = {owner: ["-p", owner, *TREE_OPTIONS] for owner in ("iris-app", "iris-media", *ADAPTER_TREES)}
IRIS_APP_TREE_ARGS = TREE_ARGS["iris-app"]
IRIS_MEDIA_TREE_ARGS = TREE_ARGS["iris-media"]


# Keep native control trees out of state and playback, including adapters and aliases.
NATIVE_UI_CRATE = r"(?:(?:gpui|accesskit)(?:_[A-Za-z0-9_-]*)?|gpui-macros)"
NATIVE_UI_TREE_RE = re.compile(rf"(?:^|\s)({NATIVE_UI_CRATE})\s+v[0-9]")


FORBIDDEN_BACKENDS = {
    "wasmtime", "rusqlite", "libsqlite3-sys", "reqwest", "winit", "raw-window-handle",
    "image", "windows", "objc2", "objc", "cocoa",
}
LAYER_BACKENDS = {
    "iris-data": {"image", "rusqlite", "libsqlite3-sys"},
    "iris-plugin-host": {"wasmtime"},
    "iris-pdf-worker": {"windows"},
}


def _forbidden_backend(owner: str, dependency: str) -> bool:
    return dependency in FORBIDDEN_BACKENDS and dependency not in LAYER_BACKENDS.get(owner, ())


def _manifest_label(pkg: dict) -> str:
    raw = pkg.get("manifest_path")
    if not raw:
        return str(pkg.get("name", "Cargo.toml"))
    path = Path(raw)
    return path.relative_to(ROOT).as_posix() if path.is_relative_to(ROOT) else path.name


def _dependency_error(pkg: dict, deps: list[dict], reason: str, remedy: str) -> AssertionError:
    # Cargo resolves package aliases, but the author edits the local key in a
    # target-specific table. Use that address even for dotted or multiline TOML.
    locations = []
    for dep in deps:
        table = "dependencies"
        if kind := dep.get("kind"):
            table = f"{kind}-{table}"
        if target := dep.get("target"):
            table = f"target.{target!r}.{table}"
        key = dep["name"]
        if alias := dep.get("rename"):
            key = f"{alias} (package {key})"
        locations.append(f"[{table}] {key}" + (" (optional)" if dep.get("optional") else ""))
    where = ", ".join(sorted(locations)) or "[dependencies]"
    return AssertionError(f"IRIS-ARCH-001 {_manifest_label(pkg)} {where}: {reason}.\n  {remedy}")


def check_workspace_edges(pkgs: dict):
    """Cargo resolves alias names. Include optional, target, build and test edges."""
    for name, pkg in pkgs.items():
        deps = pkg["dependencies"]
        permitted = WORKSPACE_EDGES.get(name, {"iris-plugin-sdk"})
        illegal = [d for d in deps if (d["name"] in pkgs or d["name"] == "iris" or d["name"].startswith("iris-"))
                   and d["name"] not in permitted]
        if illegal:
            allowed_names = ", ".join(sorted(permitted)) or "none"
            raise _dependency_error(pkg, illegal, f"{name} forbidden workspace dependencies",
                                    f"Remove the listed dependencies. Allowed workspace packages: {allowed_names}.")
        required = {d["name"] for d in deps if not d.get("kind") and not d.get("target") and not d.get("optional")}
        if missing := permitted - required:
            raise _dependency_error(pkg, [d for d in deps if d["name"] in missing],
                                    f"{name} missing required production edges: {sorted(missing)}",
                                    "Restore these workspace paths as non-optional, unconditional [dependencies].")
        if name == "iris":
            for example in ("plugin_ui_probe", "ui_gallery"):
                probes = [t for t in pkg["targets"] if t["name"] == example]
                _require(len(probes) == 1 and probes[0]["kind"] == ["example"]
                         and "devtools" in probes[0].get("required-features", []),
                         f"{example} must be a devtools-only example")
        if name == "iris-core" and deps:
            raise _dependency_error(pkg, deps, "iris-core must remain dependency-free",
                                    "Remove these dependencies. Keep adapters outside the domain model.")
        for dep in deps:
            if dep["name"] == "bindgen":
                raise _dependency_error(pkg, [dep], f"{name} must not depend on bindgen",
                                        "Remove bindgen and use the checked-in native bindings.")
            if dep["name"] == "tokio":
                raise _dependency_error(pkg, [dep], f"{name} must not depend directly on tokio",
                                        "Remove tokio and delegate scheduling to the host runtime.")
        if name in {"iris-api", "iris-mpv", "iris-script"}:
            normal = [d for d in deps if d.get("kind") is None]
            expected = (
                ["serde"]
                if name == "iris-api"
                else ["serde", "serde_json"]
                if name == "iris-script"
                else []
            )
            actual = sorted(d["name"] for d in normal)
            if actual != expected:
                remedy = (
                    "Restore serde as the only normal dependency."
                    if name == "iris-api"
                    else "Keep serde and serde_json as the only normal dependencies."
                    if name == "iris-script"
                    else "Remove all normal dependencies from the native bindings."
                )
                raise _dependency_error(pkg, normal, f"{name} expected normal dependencies {expected}, got {actual}",
                                        remedy)
        if name in WORKSPACE_EDGES and name != "iris":
            bad = [d for d in deps if _forbidden_backend(name, d["name"])
                   or (name != "iris-editor" and re.fullmatch(NATIVE_UI_CRATE, d["name"]))]
            if bad:
                raise _dependency_error(pkg, bad, f"{name} forbidden backend or UI",
                                        "Remove these dependencies and keep adapter wiring in apps/desktop.")
        for dep in deps:
            if dep["name"] in pkgs:
                member = pkgs[dep["name"]]
                directory = Path(member["manifest_path"]).parent.resolve()
                if not dep.get("path") or Path(dep["path"]).resolve() != directory:
                    base = Path(pkg["manifest_path"]).parent
                    fix = "Point the dependency path at the workspace member."
                    if directory.is_relative_to(ROOT) and base.is_relative_to(ROOT):
                        path = Path(os.path.relpath(directory, base)).as_posix()
                        fix = f'Set path = "{path}" to use {_manifest_label(member)}.'
                    raise _dependency_error(pkg, [dep], f"{name} must resolve {dep['name']} from the workspace", fix)


def check_no_transitive_gpui(tree_output: str, owner: str = "iris-app"):
    """Reject native UI and cross-layer backends, including build/dev edges."""
    # Each checked root depends only on workspace leaves (base, core, api, mpv).
    permitted = HOST_EDGES[owner] | {owner}
    path: list[str] = []
    for number, line in enumerate(tree_output.splitlines(), 1):
        # Both Cargo charsets use four columns per level. Headers belong to
        # the parent at that depth, and apply until its next dependency group.
        item = line.lstrip(" |`-│├└─")
        depth = (len(line) - len(item)) // 4
        if item in ("[build-dependencies]", "[dev-dependencies]"):
            if depth < len(path):
                path[depth] = f"{path[depth].split()[0]} {item}"
            continue
        if not item:
            continue
        package = item.split(maxsplit=1)[0]
        path[depth:] = [package]

        # Keep the actual ban independent of the indentation used for diagnostics.
        match = NATIVE_UI_TREE_RE.search(line)
        cross_layer = (package == "iris" or package.startswith("iris-")) and package not in permitted
        if match or cross_layer or _forbidden_backend(owner, package):
            matched_pkg = match.group(1) if match else package
            detail = " -> ".join(path) if package == matched_pkg else matched_pkg
            rerun = _rerun_command([*TREE_COMMAND, "-p", owner, *TREE_OPTIONS])
            raise AssertionError(
                f"IRIS-ARCH-002 cargo tree line {number}: {owner} transitive dependency graph "
                f"must never contain `{matched_pkg}`: {detail}.\n"
                f"  Remove the edge or feature that pulls in `{matched_pkg}` on this branch.\n"
                f"  Rerun: {rerun}"
            )


CONTROL_CRATES = tuple(WORKSPACE_EDGES)


def check_default_devtools(pkgs: dict):
    """Follow release feature aliases, including renamed build and target dependencies."""
    active = {name: {"default"} for name in CONTROL_CRATES if name in pkgs}
    while True:
        previous = {name: features.copy() for name, features in active.items()}
        for name, enabled in previous.items():
            pkg = pkgs[name]
            edges = {item for feature in enabled for item in pkg["features"].get(feature, [])}
            active[name].update(item for item in edges if "/" not in item and not item.startswith("dep:"))
            for dep in pkg.get("dependencies", []):
                if dep.get("kind") == "dev" or dep["name"] not in pkgs:
                    continue
                alias = dep.get("rename") or dep["name"]
                if (dep.get("optional") and f"dep:{alias}" not in edges
                        and not any(e.startswith(alias + "/") for e in edges)):
                    continue
                target = active.setdefault(dep["name"], set())
                if dep.get("uses_default_features", True):
                    target.add("default")
                target.update(dep.get("features", []))
                target.update(e.split("/", 1)[1] for e in edges if e.startswith((alias + "/", alias + "?/")))
        if active == previous:
            break
    for name, enabled in active.items():
        _require(
            "devtools" not in enabled,
            f"IRIS-ARCH-008 {_manifest_label(pkgs[name])}: {name} enables devtools by default\n"
            "  Remove `devtools` from default features and transitive default dependencies.",
        )
        if name == "iris-media":
            _require(
                "test-audio-clock" not in enabled,
                f"IRIS-ARCH-008 {_manifest_label(pkgs[name])}: iris-media enables test-audio-clock by default\n"
                "  Keep `test-audio-clock` gated to dev-dependencies only.",
            )


# Protect the channel wherever a module moves, including future service adapters.
CONTROL_SYMBOLS = re.compile(
    r"\b(?:IRIS_CONTROL|IRIS_TEST_VAULT|IRIS_PROBE_OUTPUT|IRIS_TEST_REQUIRE_SURFACE|"
    r"control_channel|ControlPipe|handle_debug_control_line|"
    r"debug_cmd|debug_(?:mpv_)?(?:property|command))\b|--(?:probe-video|probe-profile|dev-profile)\b"
)

# Only strip predicates known to be false in a normal release. An extra
# alternative in any(...) or an inverted predicate must not make the gate pass.
_NON_RELEASE = r'(?:debug_assertions|test|feature\s*=\s*"devtools")'
_DISABLED = rf"(?:{_NON_RELEASE}|any\s*\(\s*{_NON_RELEASE}(?:\s*,\s*{_NON_RELEASE})*\s*,?\s*\))"
_DISABLED_CFG = re.compile(
    rf"#\s*\[\s*cfg\s*\(\s*(?:{_DISABLED}|all\s*\(\s*{_DISABLED}\s*,[^\]]*\))\s*\)\s*\]"
)


def check_control_gate(rel: str, src: str):
    code = _strip_rust(src, blank_literals=True, keep=frozenset((
        "devtools", "IRIS_CONTROL", "IRIS_TEST_VAULT", "--probe-video", "--probe-profile", "--dev-profile",
        "IRIS_PROBE_OUTPUT",
        "IRIS_TEST_REQUIRE_SURFACE",
    )))
    # A file-level inner cfg applies to the entire module.
    if code.lstrip().startswith("#!") and _DISABLED_CFG.match(code.lstrip().replace("#!", "#", 1)):
        return
    release = _strip_cfg_items(code, _DISABLED_CFG)
    match = CONTROL_SYMBOLS.search(release)
    if match is not None:
        line = _line_number(release, match.start())
        raise AssertionError(
            f"IRIS-ARCH-008 {rel}:{line}: {rel} missing devtools cfg gate on the release control path\n"
            f"  Gate control/probe symbol `{match.group(0)}` behind `#[cfg(feature = \"devtools\")]`."
        )


def check_devtools_gates(pkgs: dict, root: Path):
    check_default_devtools(pkgs)
    # Line tables are harmless. Release debug assertions would switch on the
    # same control code as the opt-in feature, even with an empty feature set.
    release = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8")).get("profile", {}).get("release", {})
    for name in CONTROL_CRATES:
        override = release.get("package", {}).get(name, {})
        _require(
            not override.get("debug-assertions", release.get("debug-assertions", False)),
            f"IRIS-ARCH-008 Cargo.toml: {name} enables debug assertions in the release profile\n"
            "  Keep `debug-assertions = false` in `[profile.release]`.",
        )
    # Plugin dev-folder sideload is a runtime setting (DECISIONS 4.18), not a build
    # feature: iris-plugin-host must not grow a devtools feature again.
    if "iris-plugin-host" in pkgs:
        _require(
            "devtools" not in pkgs["iris-plugin-host"]["features"],
            "IRIS-ARCH-008 crates/iris-plugin-host/Cargo.toml: iris-plugin-host must not define a devtools feature; "
            "gate dev sideload on Settings::plugin_developer_mode in iris-app",
        )


def check_icons(root: Path, expected: dict[str, str]):
    """During M0 preserve all baseline icons, even before their controls return."""
    icons = root / "Resources/Icons"
    actual = {
        p.name: hashlib.sha256(p.read_bytes().replace(b"\r\n", b"\n")).hexdigest()
        for p in icons.glob("*.svg")
    }
    changed = sorted(k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
    _require(actual and not changed, f"SVG icon mismatch: {changed}")
    for path in (root / "apps/desktop/src").rglob("*.rs"):
        for name in re.findall(r'Icons/([^"/]+\.svg)"', strip_comments(path.read_text(encoding="utf-8"))):
            _require(name in actual, f"{path}: missing SVG icon {name}")


def _match_arm_names(body: str, result: str) -> list[str]:
    m = re.search(r"((?:\"[a-z0-9]+\"\s*\|?\s*)+)=>\s*\{?\s*" + re.escape(result) + r"\b", body)
    _require(m is not None, f"WebDAV media.rs must classify `{result}`")
    return re.findall(r'"([^"]+)"', m.group(1))


def check_webdav_media_extensions(extensions: dict[str, list[str]], webdav_media: str):
    """The WebDAV plugin keeps its own extension table (it cannot depend on iris-core);
    it matches streamable types, excluding formats that require local preview verification."""
    core = {
        "Kind::Video": extensions["VIDEO_EXT"],
        "Kind::Photo": extensions["PHOTO_EXT"],
        "Kind::Audio": extensions["AUDIO_EXT"],
    }
    for kind, expected in core.items():
        got = _match_arm_names(webdav_media, kind)
        _require(
            sorted(got) == sorted(expected),
            f"WebDAV `{kind}` extensions {sorted(got)} must match frozen extensions {sorted(expected)}",
        )
    core_subs = set(extensions["SUBTITLE_EXT"])
    m = re.search(r"fn is_subtitle\(.*?matches!\([^,]+,\s*((?:\"[a-z0-9]+\"\s*\|?\s*)+)\)", webdav_media, re.S)
    _require(m is not None, "WebDAV media.rs must define `is_subtitle` as a `matches!` list")
    webdav_subs = set(re.findall(r'"([^"]+)"', m.group(1)))
    _require(
        webdav_subs <= core_subs,
        f"WebDAV subtitle extensions {sorted(webdav_subs - core_subs)} were not loaded by the frozen player",
    )


def check_file_association_extensions(
    extensions: dict[str, list[str]],
    installer_iss: str,
    package_py: str,
):
    """Keep the frozen installer and bundle extension lists aligned until shell integration."""
    expected = (
        extensions["VIDEO_EXT"]
        + extensions["PHOTO_EXT"]
        + extensions["LOCAL_PREVIEW_EXT"]
        + extensions["AUDIO_EXT"]
    )
    iss_match = re.search(r'(?m)^#define Extensions "([^"]+)"', installer_iss)
    _require(iss_match is not None, "scripts/release/windows-installer.iss must define `Extensions`")
    raw_iss = iss_match.group(1)
    _require(
        raw_iss.endswith(" "),
        "scripts/release/windows-installer.iss `Extensions` must end with a trailing space for Inno Setup's loop",
    )
    iss_exts = raw_iss.split()
    _require(
        iss_exts == expected,
        f"windows-installer.iss extensions {iss_exts} must match frozen extensions {expected}",
    )

    pkg_tree = ast.parse(package_py, filename="scripts/release/package.py")
    pkg_exts = None
    for node in pkg_tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == "MEDIA_EXTENSIONS":
                    pkg_exts = list(ast.literal_eval(node.value))
    _require(pkg_exts is not None, "scripts/release/package.py must define `MEDIA_EXTENSIONS`")
    _require(
        pkg_exts == expected,
        f"package.py MEDIA_EXTENSIONS {pkg_exts} must match frozen extensions {expected}",
    )


def _bounded_json_validator(src: str, error_names: dict[str, str]) -> str:
    start = src.index("#[derive(PartialEq, Eq, PartialOrd, Ord)]")
    end = src.index("pub fn decode_exact") if "pub fn decode_exact" in src else src.index("#[cfg(test)]")
    body = strip_comments(src[start:end])
    for old, new in error_names.items():
        body = body.replace(old, new)
    return "\n".join(line.strip() for line in body.splitlines() if line.strip())


def check_bounded_json_in_sync(base_src: str, sdk_src: str, api_wire: str):
    base_depth = re.search(r"pub const JSON_DEPTH_LIMIT: usize = (\d+);", base_src)
    api_depth = re.search(r"pub const JSON_DEPTH_LIMIT: usize = (\d+);", api_wire)
    _require(
        base_depth and api_depth,
        "IRIS-ARCH-010 crates/iris-base/src/bounded_json.rs: JSON_DEPTH_LIMIT must be defined in iris-base and iris-api",
    )
    _require(
        base_depth.group(1) == api_depth.group(1),
        f"IRIS-ARCH-010 crates/iris-base/src/bounded_json.rs: iris-base JSON_DEPTH_LIMIT {base_depth.group(1)} != iris-api {api_depth.group(1)}\n"
        "  Synchronize JSON_DEPTH_LIMIT between iris-base and iris-api.",
    )
    base = _bounded_json_validator(
        base_src,
        {"BoundedJsonError::QuotaExceeded": "LIMIT", "BoundedJsonError::Invalid": "INVALID", "BoundedJsonError": "ERR"},
    )
    sdk = _bounded_json_validator(
        sdk_src,
        {"ErrorCode::QuotaExceeded": "LIMIT", "ErrorCode::InvalidArgument": "INVALID", "ErrorCode": "ERR"},
    )
    if base != sdk:
        diff = "\n".join(
            difflib.unified_diff(base.splitlines(), sdk.splitlines(), "iris-base", "iris-plugin-sdk", lineterm="", n=1)
        )
        _require(
            False,
            f"IRIS-ARCH-010 crates/iris-plugin-sdk/src/json.rs: bounded JSON validators drifted between iris-base and iris-plugin-sdk:\n{diff}\n"
            "  Keep crates/iris-base/src/bounded_json.rs and crates/iris-plugin-sdk/src/json.rs identical.",
        )


_UNICODE_CHAR_ITEM_RE = re.compile(
    r"'\\u\{([0-9A-Fa-f]+)\}'(?:\s*(\.\.=?)\s*'\\u\{([0-9A-Fa-f]+)\}')?"
)
_BIDI_FN_DEF_RE = re.compile(r"\bfn\s+(is_bidi_format|is_bidi_control)\s*\(")
_BIDI_UNICODE_CHAR_RE = re.compile(r"'\\u\{([0-9A-Fa-f]+)\}'")
_BIDI_INLINE_RANGE_RE = re.compile(
    r"__UNICODE_CHAR_(?:202[Aa]|2066)__\s*\.\.=?\s*__UNICODE_CHAR_(?:202[Ee]|2069)__"
)


def _prod_code_with_unicode_char_tokens(raw_src: str) -> str:
    """Strip comments, strings, and `#[cfg(test)]` items while keeping `\\u{HEX}` char literals tokenized."""
    no_comments = strip_comments(raw_src)
    tokenized = _BIDI_UNICODE_CHAR_RE.sub(lambda m: f"__UNICODE_CHAR_{m.group(1).upper()}__", no_comments)
    return strip_cfg_test_items(strip_comments_and_literals(tokenized))


def _extract_fn_body_with_literals(src: str, fn_name: str, label: str) -> str:
    clean = strip_comments(src)
    match = re.search(rf"\bfn\s+{re.escape(fn_name)}\s*\([^)]*\)\s*->\s*bool\s*\{{", clean)
    _require(match is not None, f"{label} must define `fn {fn_name}(...) -> bool`")
    open_idx = match.end() - 1
    depth = 0
    pos = open_idx
    n = len(clean)
    while pos < n:
        ch = clean[pos]
        if ch == "'":
            pos += 1
            if pos < n and clean[pos] == "\\":
                pos += 2
            while pos < n and clean[pos] != "'":
                pos += 1
            pos += 1
            continue
        if ch == '"':
            pos += 1
            while pos < n:
                if clean[pos] == "\\":
                    pos += 2
                    continue
                if clean[pos] == '"':
                    pos += 1
                    break
                pos += 1
            continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return clean[open_idx:pos + 1]
        pos += 1
    raise AssertionError(f"Unclosed `{{` in `{fn_name}` in {label}")


def _extract_bidi_codepoints(src: str, fn_name: str, label: str) -> frozenset[int]:
    body = _extract_fn_body_with_literals(src, fn_name, label)
    codepoints: set[int] = set()
    for start_hex, op, end_hex in _UNICODE_CHAR_ITEM_RE.findall(body):
        start = int(start_hex, 16)
        if op:
            end = int(end_hex, 16)
            stop = end + 1 if op == "..=" else end
            _require(start <= end, f"{label} `{fn_name}` has inverted Unicode range U+{start:04X}..U+{end:04X}")
            codepoints.update(range(start, stop))
        else:
            codepoints.add(start)
    _require(bool(codepoints), f"{label} `{fn_name}` must match explicit Unicode codepoints")
    return frozenset(codepoints)


def check_bidi_parity_sources(base_text_src: str, api_manifest_src: str):
    """Ensure `iris-base::text::is_bidi_format` and `iris-api::is_bidi_control` match identical codepoints."""
    base_cps = _extract_bidi_codepoints(base_text_src, "is_bidi_format", "crates/iris-base/src/text.rs")
    api_cps = _extract_bidi_codepoints(api_manifest_src, "is_bidi_control", "crates/iris-api/src/manifest.rs")
    if base_cps != api_cps:
        base_only = ", ".join(f"U+{cp:04X}" for cp in sorted(base_cps - api_cps)) or "none"
        api_only = ", ".join(f"U+{cp:04X}" for cp in sorted(api_cps - base_cps)) or "none"
        raise AssertionError(
            "IRIS-ARCH-010 crates/iris-base/src/text.rs: "
            "Bidi control-character sets drifted between `iris-base::text::is_bidi_format` "
            "and `iris-api::manifest::is_bidi_control`: "
            f"base-only=[{base_only}], api-only=[{api_only}]\n"
            "  Keep the Unicode Bidi control-character sets identical in iris-base and iris-api."
        )


def check_bidi_parity(root: Path, *, prod_code_reader=None, raw_code_reader=None):
    """Verify Bidi codepoint parity and single-source ownership across all Rust source roots."""
    base_text = root / "crates/iris-base/src/text.rs"
    _require(base_text.is_file(), "IRIS-ARCH-010 crates/iris-base/src/text.rs missing for Bidi parity check")
    api_manifest = root / "crates/iris-api/src/manifest.rs"
    _require(api_manifest.is_file(), "IRIS-ARCH-010 crates/iris-api/src/manifest.rs missing for Bidi parity check")
    read_raw = raw_code_reader or (lambda p: p.read_text(encoding="utf-8"))
    check_bidi_parity_sources(read_raw(base_text), read_raw(api_manifest))

    read_prod = prod_code_reader or (lambda p: prod_code_only(read_raw(p)))
    canonical = {"crates/iris-base/src/text.rs", "crates/iris-api/src/manifest.rs"}
    duplicates: list[str] = []
    for path in sorted(project_sources(root, "*.rs")):
        rel = path.relative_to(root)
        posix = rel.as_posix()
        if posix in canonical or "/src/" not in posix or is_standalone_test_file(path, rel):
            continue
        prod_src = read_prod(path)
        match = _BIDI_FN_DEF_RE.search(prod_src)
        if match is not None:
            line = _line_number(prod_src, match.start())
            duplicates.append(f"{posix}:{line} (`fn {match.group(1)}`)")
            continue
        raw_src = read_raw(path)
        if "\\u{" in raw_src:
            tok_src = _prod_code_with_unicode_char_tokens(raw_src)
            inline_match = _BIDI_INLINE_RANGE_RE.search(tok_src)
            if inline_match is not None:
                line = _line_number(tok_src, inline_match.start())
                duplicates.append(f"{posix}:{line} (inline Bidi range literal)")
    _require(
        not duplicates,
        "IRIS-ARCH-010 Duplicate Bidi filter definitions found outside canonical `iris-base`/`iris-api` sources: "
        + ", ".join(duplicates)
        + "\n  Reuse `iris_base::text::is_bidi_format` or `iris_api::manifest::is_bidi_control`.",
    )


def _dependency_version(spec) -> str | None:
    if isinstance(spec, str):
        return spec.strip()
    if isinstance(spec, dict) and isinstance(spec.get("version"), str):
        return spec["version"].strip()
    return None


def check_deny_targets(root: Path):
    """Ensure deny.toml [graph].targets covers every supported desktop Rust target."""
    deny_path = root / "deny.toml"
    manifest_path = root / "scripts/release/package_manifest.py"
    _require(deny_path.is_file(), "deny.toml missing for cargo-deny target policy check")
    _require(manifest_path.is_file(), "scripts/release/package_manifest.py missing for cargo-deny target policy check")
    deny = tomllib.loads(deny_path.read_text(encoding="utf-8"))
    manifest = runpy.run_path(str(manifest_path))
    expected = set(manifest["RUST_TARGETS"].values())
    raw_targets = deny.get("graph", {}).get("targets")
    _require(
        isinstance(raw_targets, list) and bool(raw_targets),
        "deny.toml must define non-empty [graph].targets",
    )
    configured: set[str] = set()
    for entry in raw_targets:
        if isinstance(entry, str):
            configured.add(entry)
        elif isinstance(entry, dict) and isinstance(entry.get("triple"), str):
            configured.add(entry["triple"])
    missing = sorted(expected - configured)
    _require(
        not missing,
        f"deny.toml [graph].targets missing supported Rust target(s): {', '.join(missing)}\n"
        "  Add every target from scripts/release/package_manifest.py RUST_TARGETS to deny.toml.",
    )


def check_vendored_d3d11_patch(root: Path):
    """Keep vendored `third_party/gpui_renderer_d3d11` synced with the pinned `gpui` version."""
    root_cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    gpui_spec = root_cargo.get("workspace", {}).get("dependencies", {}).get("gpui")
    gpui_ver_raw = _dependency_version(gpui_spec)
    _require(bool(gpui_ver_raw), "Root Cargo.toml must pin `workspace.dependencies.gpui` version")
    pinned_gpui = gpui_ver_raw.lstrip("=").strip()

    patch_entry = root_cargo.get("patch", {}).get("crates-io", {}).get("gpui_renderer_d3d11")
    default_manifest = root / "third_party/gpui_renderer_d3d11/Cargo.toml"
    if patch_entry is None and not default_manifest.is_file():
        return
    _require(
        isinstance(patch_entry, dict) and isinstance(patch_entry.get("path"), str),
        "Orphaned `third_party/gpui_renderer_d3d11` without `[patch.crates-io].gpui_renderer_d3d11` in root Cargo.toml",
    )
    patched_manifest = root / patch_entry["path"] / "Cargo.toml"
    _require(
        patched_manifest.is_file(),
        f"[patch.crates-io].gpui_renderer_d3d11 points to missing manifest: {patch_entry['path']}",
    )
    vendored = tomllib.loads(patched_manifest.read_text(encoding="utf-8"))
    pkg = vendored.get("package", {})
    _require(
        pkg.get("name") == "gpui_renderer_d3d11",
        f"{patched_manifest.relative_to(root)} must declare package `gpui_renderer_d3d11`",
    )
    vendored_ver = str(pkg.get("version", "")).strip()
    _require(
        vendored_ver == pinned_gpui,
        f"Vendored `gpui_renderer_d3d11` version ({vendored_ver}) != pinned `gpui` version ({pinned_gpui}) "
        "in root Cargo.toml; rebase `third_party/gpui_renderer_d3d11` when bumping GPUI",
    )
    dep_tables = [vendored.get("dependencies", {})]
    for target_cfg in vendored.get("target", {}).values():
        if isinstance(target_cfg, dict):
            dep_tables.append(target_cfg.get("dependencies", {}))
    for deps in dep_tables:
        if not isinstance(deps, dict):
            continue
        for dep_name in ("gpui", "gpui_util"):
            if dep_name in deps:
                dep_ver = _dependency_version(deps[dep_name])
                _require(
                    dep_ver is not None and dep_ver.lstrip("=").strip() == pinned_gpui,
                    f"Vendored `gpui_renderer_d3d11` dependency `{dep_name}` ({dep_ver!r}) "
                    f"must match pinned `gpui` version ({pinned_gpui})",
                )


def discover_python_unit_suites(root: Path) -> list[str]:
    """Only direct test_*.py files are unit suites. test-*.py scripts drive external tools or UI."""
    return sorted(
        path.relative_to(root).as_posix()
        for path in (root / "scripts").glob("test_*.py")
        if path.is_file() and not path.is_symlink()
    )


class _SuiteResult(unittest.TextTestResult):
    # testsRun counts skipped methods, while skipped can also count whole
    # classes and individual subtests. Subtracting the two is not meaningful.
    executed = False

    def addSuccess(self, test):
        self.executed = True
        super().addSuccess(test)

    def addSubTest(self, test, subtest, err):
        self.executed = True
        super().addSubTest(test, subtest, err)

    def stopTestRun(self):
        super().stopTestRun()
        if self.wasSuccessful() and not (self.executed or self.expectedFailures):
            raise RuntimeError(f"No unittest cases executed ({len(self.skipped)} skipped)")


def _run_selected_suite(unit_suite: str):
    # Match python -m unittest scripts/test_name.py, including relative imports.
    sys.path[0] = str(ROOT)
    try:
        module = import_module(f"scripts.{Path(unit_suite).stem}")
        if Path(module.__file__).resolve() != ROOT / unit_suite:
            raise ImportError(f"Expected {unit_suite}, imported {module.__file__}")
        suite = unittest.defaultTestLoader.loadTestsFromModule(module)
        # Python 3.11's unittest CLI exits successfully for an empty suite.
        if not suite.countTestCases():
            raise RuntimeError(f"No unittest cases found in {unit_suite}")
        result = unittest.TextTestRunner(resultclass=_SuiteResult).run(suite)
    except SystemExit as exc:
        raise RuntimeError(f"{unit_suite} exited before unittest finished") from exc
    if not result.wasSuccessful():
        raise SystemExit(1)


def _rerun_command(command: list[str]) -> str:
    return subprocess.list2cmdline(command) if sys.platform == "win32" else shlex.join(command)


def run_python_unit_suite(unit_suite: str, *, cwd: Path = ROOT):
    """Run one suite in isolation and keep each process's output together."""
    command = [sys.executable, "-B", "scripts/check-project.py", "--python-unit-suite", unit_suite]
    env = os.environ.copy()
    env.setdefault("PYTHONUTF8", "1")
    env.setdefault("PYTHONIOENCODING", "utf-8")
    completed = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="backslashreplace",
    )
    stream = sys.stderr if completed.returncode else sys.stdout
    status = f" failed (exit={completed.returncode})" if completed.returncode else ""
    with _STDERR_LOCK:
        print(f"=== {unit_suite}{status} ===", file=stream)
        print(f"Rerun: {_rerun_command(command)}", file=stream)
        if completed.stdout:
            stream.write(completed.stdout)
            if not completed.stdout.endswith("\n"):
                stream.write("\n")
        stream.flush()
    completed.check_returncode()


def _run_cargo_metadata(cwd: Path) -> dict:
    cmd = ["cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1"]
    completed = subprocess.run(
        cmd,
        cwd=cwd,
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if completed.returncode != 0:
        if completed.stderr:
            with _STDERR_LOCK:
                sys.stderr.write(f"=== cargo metadata failed (exit={completed.returncode}) ===\n")
                sys.stderr.write(completed.stderr)
                if not completed.stderr.endswith("\n"):
                    sys.stderr.write("\n")
                sys.stderr.flush()
        raise subprocess.CalledProcessError(
            completed.returncode, cmd, output=completed.stdout, stderr=completed.stderr
        )
    return json.loads(completed.stdout)


def _check_official_plugins_bundle(cwd: Path):
    subprocess.run(
        [
            sys.executable,
            "-B",
            str(cwd / "scripts/build-official-plugins.py"),
            "--check",
            "--output",
            str(cwd / "Resources/Plugins"),
        ],
        cwd=cwd,
        check=True,
        stdout=subprocess.PIPE,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--future-incompat-report", metavar="PATH", help="Only check the Cargo report")
    mode.add_argument("--python-unit-suite", metavar="FILE", help="Only run one scripts/test_*.py suite")
    mode.add_argument("--prepare", action="store_true", help="Fetch locked dependencies for offline checks only")
    mode.add_argument("--list-rules", action="store_true", help="Print machine-readable Iris architecture rule catalog as JSON")
    args = parser.parse_args()
    if args.list_rules:
        print(json.dumps({
            "rules": list(RULE_CATALOG),
            "required_static_rules": sorted(REQUIRED_STATIC_RULES),
        }, indent=2, sort_keys=True))
        return
    if args.prepare:
        adapters = ["-p", "iris-plugin-sdk"]
        for owner in ADAPTER_TREES:
            adapters.extend(["-p", owner])
        for target in (IRIS_APP_TREE_ARGS, IRIS_MEDIA_TREE_ARGS, [*adapters, *TREE_OPTIONS],
                       *(["--manifest-path", path] for path in SDK_STANDALONE_MANIFESTS)):
            subprocess.run(["cargo", "tree", "--locked", *target], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
        return
    os.environ["CARGO_NET_OFFLINE"] = "true"
    os.environ["RUSTUP_AUTO_INSTALL"] = "0"
    if args.future_incompat_report is not None:
        if not args.future_incompat_report.strip():
            parser.error("--future-incompat-report requires a path")
        check_future_incompatibilities(Path(args.future_incompat_report))
        return

    unit_suites = discover_python_unit_suites(ROOT)
    if args.python_unit_suite is not None:
        if args.python_unit_suite not in unit_suites:
            parser.error("--python-unit-suite requires an existing scripts/test_*.py file")
        _run_selected_suite(args.python_unit_suite)
        return

    print("Discovered Python unit suites: " + (", ".join(unit_suites) or "(none)"), flush=True)
    missing = sorted(REQUIRED_PYTHON_SUITES.difference(unit_suites))
    if missing:
        rerun = _rerun_command([sys.executable, "-B", "scripts/check-project.py"])
        raise SystemExit(f"Missing required Python unit suites: {', '.join(missing)}\nRerun: {rerun}")

    raw_cache: dict[Path, str] = {}
    comments_cache: dict[Path, str] = {}
    literals_cache: dict[Path, str] = {}
    prod_cache: dict[Path, str] = {}

    def read_raw(path: Path) -> str:
        text = raw_cache.get(path)
        if text is None:
            text = path.read_text(encoding="utf-8")
            raw_cache[path] = text
        return text

    def read_no_comments(path: Path) -> str:
        text = comments_cache.get(path)
        if text is None:
            text = strip_comments(read_raw(path))
            comments_cache[path] = text
        return text

    def read_no_literals(path: Path) -> str:
        text = literals_cache.get(path)
        if text is None:
            text = strip_comments_and_literals(read_raw(path))
            literals_cache[path] = text
        return text

    def read_prod(path: Path) -> str:
        text = prod_cache.get(path)
        if text is None:
            text = strip_cfg_test_items(read_no_literals(path))
            prod_cache[path] = text
        return text

    # Pre-warm rustup serially so concurrent `cargo metadata` and `cargo tree` never race on rust-toolchain.toml.
    subprocess.run(["cargo", "--version"], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)

    with ThreadPoolExecutor(max_workers=6) as pool:
        metadata_fut = pool.submit(_run_cargo_metadata, ROOT)
        tree_futs = {owner: pool.submit(run_cargo_tree, args) for owner, args in TREE_ARGS.items()}
        official_fut = pool.submit(_check_official_plugins_bundle, ROOT)
        suite_futs = [pool.submit(run_python_unit_suite, suite, cwd=ROOT) for suite in unit_suites]

        # 1. Python syntax across project source roots
        for script in project_sources(ROOT, "*.py"):
            ast.parse(script.read_text(encoding="utf-8"), filename=str(script))

        # 2. Clippy boundaries, UI platform isolation, lock poisoning & registered OS threads
        active_rules: set[str] = set()
        iris_src = ROOT / "apps/desktop/src"
        ui_dir = iris_src / "ui"

        check_clippy_disallowed_configs(ROOT)

        rust_paths = check_rust_sources(
            ROOT, read_raw=read_raw, read_no_literals=read_no_literals, read_prod=read_prod,
        )
        active_rules.update({"IRIS-ARCH-004", "IRIS-ARCH-005", "IRIS-ARCH-006", "IRIS-ARCH-007"})
        check_thread_role_registry(ROOT, raw_code_reader=read_raw)
        active_rules.add("IRIS-ARCH-009")

        # 3. Module cycles & guest policy sync
        check_module_cycle_ratchet(ROOT / "crates", prod_code_reader=read_prod)
        check_ui_submodule_cycles(ui_dir, prod_code_reader=read_prod)
        active_rules.add("IRIS-ARCH-003")
        check_deny_targets(ROOT)
        check_vendored_d3d11_patch(ROOT)

        resources = json.loads(read_raw(ROOT / "scripts/fixtures/iris-next-resources.json"))
        check_webdav_media_extensions(
            resources["extensions"],
            read_raw(ROOT / "crates/iris-plugin-webdav/src/media.rs"),
        )
        check_file_association_extensions(
            resources["extensions"],
            (ROOT / "scripts/release/windows-installer.iss").read_text(encoding="utf-8"),
            (ROOT / "scripts/release/package.py").read_text(encoding="utf-8"),
        )
        check_bounded_json_in_sync(
            read_raw(ROOT / "crates/iris-base/src/bounded_json.rs"),
            read_raw(ROOT / "crates/iris-plugin-sdk/src/json.rs"),
            read_raw(ROOT / "crates/iris-api/src/v2/mod.rs"),
        )
        check_bidi_parity(ROOT, prod_code_reader=read_prod, raw_code_reader=read_raw)
        active_rules.add("IRIS-ARCH-010")

        # 4. Frozen visual reference set & live asset names
        check_icons(ROOT, resources["icons"])

        # 5. Example & official plugin manifest schema, entry, and registry verification
        api_src = read_raw(ROOT / "crates/iris-api/src/lib.rs")
        api_match = re.search(r'pub const PLUGIN_API_VERSION: &str = "([^"]+)";', api_src)
        _require(api_match is not None, "crates/iris-api/src/lib.rs missing PLUGIN_API_VERSION")
        plugin_api_version = api_match.group(1)

        cli = runpy.run_path(str(ROOT / "scripts/iris-plugin.py"))
        _require(cli["PLUGIN_API_VERSION"] == plugin_api_version,
                 "scripts/iris-plugin.py PLUGIN_API_VERSION differs from iris-api")

        for manifest_path in sorted((ROOT / "examples/plugins").glob("*/plugin.json")):
            plugin_data = json.loads(manifest_path.read_text(encoding="utf-8"))
            pid = plugin_data.get("id", "")
            _require(bool(pid) and not pid.startswith("iris."), f"{manifest_path}: invalid or reserved id `{pid}`")
            _require(bool(plugin_data.get("name", "").strip()), f"{manifest_path}: missing plugin name")
            _require(plugin_data.get("protocol") == plugin_data.get("abi") == 2, f"{manifest_path}: protocol/abi must be 2")
            _require("presets" not in plugin_data, f"{manifest_path}: legacy 'presets' field is forbidden; use singular 'preset'")
            entry = plugin_data.get("entry")
            if entry is not None:
                _require(entry == "plugin.wasm", f"{manifest_path}: only Wasm entries are accepted")
                _require(
                    (manifest_path.parent / "src/lib.rs").is_file() and (manifest_path.parent / "Cargo.toml").is_file(),
                    f"{manifest_path}: missing SDK source",
                )
            else:
                _require(
                    bool(
                        plugin_data.get("theme")
                        or plugin_data.get("preset")
                        or plugin_data.get("workbench")
                        or plugin_data.get("component_slots")
                    ),
                    f"{manifest_path}: missing declarative theme, preset, workbench, or component_slots",
                )
                _require("chrome" not in plugin_data, f"{manifest_path}: retired 'chrome' field is forbidden")

        registry_path = ROOT / "examples/registry.json"
        registry_data = json.loads(registry_path.read_text(encoding="utf-8"))
        _require(
            registry_data.get("schema_version") == 2,
            f"{registry_path}: schema_version must be 2",
        )
        registry_entries = registry_data.get("entries")
        _require(isinstance(registry_entries, list), f"{registry_path}: entries must be a list")
        for reg_entry in registry_entries:
            reg_id = reg_entry.get("id", "")
            _require(bool(reg_id) and not reg_id.lower().startswith("iris."), f"{registry_path}: reserved id `{reg_id}`")
            _require(
                bool(reg_entry.get("api_version")),
                f"{registry_path}: entry `{reg_id}` missing api_version (compatibility tested by iris-plugin-host)",
            )
            raw_spec = str(reg_entry.get("github_spec", "")).strip()
            _require(bool(raw_spec), f"{registry_path}: entry `{reg_id}` missing github_spec")
            if raw_spec.lower().startswith(("https://", "http://")):
                _require(
                    raw_spec.lower().startswith("https://github.com/"),
                    f"{registry_path}: entry `{reg_id}` github_spec must target github.com: {raw_spec!r}",
                )
            homepage = str(reg_entry.get("homepage") or "")
            _require(
                "github.com/alpenl/" not in homepage.lower(),
                f"{registry_path}: entry `{reg_id}` homepage must not reference github.com/Alpenl/: {homepage!r}",
            )

        _require(
            "pub const PROTOCOL_VERSION: u32 = 2;" in api_src,
            "iris-api PROTOCOL_VERSION must be 2",
        )
        _require(not (ROOT / "crates/iris-core/src/plugin").exists(), "Legacy plugin runtime must not return")
        _require(not list((ROOT / "examples/plugins").rglob("*.py")), "Python plugin examples must not return")
        for path in rust_paths:
            code = read_no_comments(path)
            _require("BuiltinPlugin" not in code, f"{path}: native builtin plugin bypass")
            _require(not re.search(r"Module::deserialize|\.deserialize_file\(", code), f"{path}: forbidden machine-code cache")

        # 6. Cargo metadata: 3-tier version decoupling, devtools gates, layer boundaries & toolchain sync
        metadata = metadata_fut.result()
        pkgs = {p["name"]: p for p in metadata["packages"]}
        with (ROOT / "Cargo.toml").open("rb") as fh:
            root_cargo = tomllib.load(fh)
        ws_version = root_cargo["workspace"]["package"]["version"]
        plugin_crates = (
            "iris-api",
            "iris-plugin-sdk",
            "iris-plugin-guides",
            "iris-plugin-webdav",
            "iris-example-watch-stats",
            "iris-example-virtual-audio",
            "iris-example-amber-dial-marks",
            "iris-example-subtitle-translator",
            "iris-example-notes",
            "iris-example-text-preview",
            "iris-example-study",
            "iris-example-minutes",
            "iris-example-content-reader",
            "iris-example-video-discussion",
            "iris-example-culling",
            "iris-example-notebook",
        )
        _require(
            set(pkgs) == set(HOST_EDGES) | set(plugin_crates),
            f"Unexpected workspace crates: {set(pkgs) ^ (set(HOST_EDGES) | set(plugin_crates))}",
        )
        for name, package in pkgs.items():
            _require(re.fullmatch(r"0\.0\.[0-9]+", package["version"]),
                     f"{name} must remain below 0.1.0 unless explicitly authorized")
        for manifest in project_sources(ROOT, "plugin.json"):
            declared = json.loads(manifest.read_text(encoding="utf-8"))
            for key in ("version", "api_version"):
                _require(re.fullmatch(r"0\.0\.[0-9]+", declared[key]),
                         f"{manifest}: {key} must remain below 0.1.0 unless explicitly authorized")
            # The required CLI suite also checks actual feature use with the Rust validator.
            _require(cli["compatible_api"](declared["api_version"]),
                     f"{manifest}: unsupported minimum API {declared['api_version']}")
        for name in HOST_EDGES:
            _require(
                pkgs[name]["version"] == ws_version,
                f"Host crate {name} version ({pkgs[name]['version']}) != workspace.package.version ({ws_version})",
            )
        for name in plugin_crates:
            with Path(pkgs[name]["manifest_path"]).open("rb") as fh:
                pkg_ver_spec = tomllib.load(fh).get("package", {}).get("version")
            _require(
                isinstance(pkg_ver_spec, str),
                f"Plugin-side crate {name} must declare explicit version instead of version.workspace = true",
            )
        check_scaffold_pins(pkgs, cli["SCAFFOLD_PINS"])
        for name in (
            "iris-plugin-guides",
            "iris-plugin-webdav",
            "iris-example-watch-stats",
            "iris-example-virtual-audio",
            "iris-example-amber-dial-marks",
            "iris-example-subtitle-translator",
            "iris-example-notes",
            "iris-example-text-preview",
            "iris-example-study",
            "iris-example-minutes",
            "iris-example-content-reader",
            "iris-example-video-discussion",
            "iris-example-culling",
            "iris-example-notebook",
        ):
            manifest_path = Path(pkgs[name]["manifest_path"]).parent / "plugin.json"
            plugin_data = json.loads(manifest_path.read_text(encoding="utf-8"))
            _require(
                plugin_data.get("version") == pkgs[name]["version"],
                f"{manifest_path}: version ({plugin_data.get('version')}) != {name} Cargo.toml ({pkgs[name]['version']})",
            )
        check_devtools_gates(pkgs, ROOT)
        active_rules.add("IRIS-ARCH-008")

        for name, pkg in pkgs.items():
            manifest_text = Path(pkg["manifest_path"]).read_text(encoding="utf-8")
            _require(
                bool(re.search(r"(?m)^\[lints\]\s+workspace\s*=\s*true\b", manifest_text)),
                f"{name} must inherit `[lints] workspace = true`",
            )

        check_workspace_edges(pkgs)
        check_workspace_manifests(ROOT, pkgs)
        active_rules.add("IRIS-ARCH-001")

        # 7. Rust toolchain version sync across CI workflows & standalone fixtures
        tc_text = (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8")
        tc_match = re.search(r'(?m)^channel\s*=\s*"([^"]+)"', tc_text)
        _require(tc_match is not None, "rust-toolchain.toml missing channel")
        expected_channel = tc_match.group(1)
        allowed_msrv = (expected_channel, expected_channel.removesuffix(".0"))
        _require(
            all(p["rust_version"] in allowed_msrv for p in pkgs.values()),
            "Workspace package rust-version must match the pinned toolchain",
        )
        for path in SDK_STANDALONE_MANIFESTS:
            fixture_manifest = ROOT / path
            _require(fixture_manifest.is_file(), f"Missing standalone SDK manifest {path}")
            with fixture_manifest.open("rb") as fh:
                fixture_pkg = tomllib.load(fh).get("package", {})
            _require(
                fixture_pkg.get("rust-version") in allowed_msrv,
                f"{fixture_manifest.relative_to(ROOT)} rust-version must match {allowed_msrv}",
            )
        for wf in sorted((ROOT / ".github/workflows").glob("*.yml")):
            wf_text = wf.read_text(encoding="utf-8")
            for match in re.findall(r"rustup toolchain install ([0-9.]+)", wf_text):
                _require(
                    match == expected_channel,
                    f"{wf.relative_to(ROOT)} installs Rust {match}, expected {expected_channel}",
                )

        # 8. Collect background verification gates
        for owner, tree in tree_futs.items():
            check_no_transitive_gpui(tree.result(), owner)
        active_rules.add("IRIS-ARCH-002")
        verify_rule_registry(active_rules)
        official_fut.result()
        failed = []
        for suite, fut in zip(unit_suites, suite_futs):
            try:
                fut.result()
            except subprocess.CalledProcessError:
                failed.append(suite)
        if failed:
            raise SystemExit(f"Failed Python unit suites: {', '.join(failed)}")

    print(
        "All checks passed: Python syntax, libmpv/clippy boundary, devtools gate, "
        "layer dependencies, module cycles, lock poisoning, thread registry, "
        "SVG icons, plugin manifests, and toolchain sync: OK"
    )


if __name__ == "__main__":
    main()
