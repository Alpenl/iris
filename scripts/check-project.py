#!/usr/bin/env python3
"""Fast, zero-network architectural & security invariant gates for Iris."""
import argparse
import ast
from concurrent.futures import ThreadPoolExecutor
import difflib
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
    "scripts/test_package.py",
    "scripts/test_iris_plugin_cli.py",
    "scripts/test_plugin_ui_harness.py",
    "scripts/test_iris_governance.py",
    "scripts/test_iris_evidence.py",
    "scripts/test_user_docs.py",
}


def _require(condition: bool, message: str):
    if not condition:
        raise AssertionError(message)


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

# One-way ratchet for top-level module dependency cycles in all crates under `crates/*/src`.
KNOWN_MODULE_CYCLE_EDGES: dict[str, frozenset[tuple[str, str]]] = {
    "iris-core": frozenset(),
    "iris-app": frozenset(),
    "iris-plugin-host": frozenset(),
}

# Frozen 0.0.67 config builds the form and modal reads config.secret_key.
# Keep this exact legacy path under a shrinking cap until the source is replaced.
FROZEN_WEBDAV_CYCLE_EDGES = frozenset({("config", "modal"), ("modal", "config")})

# One-way ratchet for top-level submodule dependency cycles inside `crates/iris/src/ui/`.
# New cycle edges fail immediately; resolved edges fail with a prompt to shrink this baseline.
KNOWN_UI_CYCLE_EDGES: frozenset[tuple[str, str]] = frozenset({
    ("chrome", "controls"),
    ("chrome", "info"),
    ("context_menu", "controls"),
    ("context_menu", "nav"),
    ("context_menu", "window_manager"),
    ("controls", "chrome"),
    ("controls", "plugin_runtime"),
    ("controls", "plugin_ui"),
    ("info", "chrome"),
    ("info", "plugin_runtime"),
    ("native_photo", "photo_controls"),
    ("nav", "sidebar"),
    ("photo_controls", "native_photo"),
    ("plugin_runtime", "plugin_ui"),
    ("plugin_runtime", "window_manager"),
    ("plugin_ui", "chrome"),
    ("plugin_ui", "sidebar"),
    ("sidebar", "context_menu"),
    ("sidebar", "controls"),
    ("sidebar", "plugin_runtime"),
    ("sidebar", "plugin_ui"),
    ("sidebar", "window_manager"),
    ("window_manager", "workbench_view"),
    ("workbench_view", "chrome"),
    ("workbench_view", "plugin_runtime"),
    ("workbench_view", "plugin_ui"),
    ("workbench_view", "sidebar"),
    ("workbench_view", "window_manager"),
})

# Exact file/directory exemptions for `allow/expect(clippy::disallowed_*)` across `crates/*/{src,tests}`.
DISALLOWED_LINT_EXEMPT_PREFIXES = ("crates/iris/src/video/",)
DISALLOWED_LINT_SUPPRESSION_RE = re.compile(
    r"(?:#\s*!?\s*\[\s*)?(?:allow|expect)\s*\([^)]*\b(?:(?:clippy::)?disallowed_[A-Za-z0-9_]+|clippy::(?:style|all))\b[^)]*\)",
    re.S,
)
CORE_PLAYER_EXEMPT_ALLOW_RE = re.compile(
    r"#\s*\[\s*(?:allow|expect)\s*\(\s*clippy::disallowed_methods\s*\)\s*\]\s*"
    r"pub\s+fn\s+(render_handle|video_recovery)\s*\("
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
    r"(?:pub(?:\s*\([^)]*\))?\s+)?(?:use|type|const|static|extern\s+crate)\b"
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
    on_disk.discard(SDK_FIXTURE_MANIFEST)
    members = {Path(pkg["manifest_path"]).relative_to(root).as_posix() for pkg in packages.values()}
    _require(on_disk == members, f"Workspace manifest mismatch: {sorted(on_disk ^ members)}")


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
                f"Module cycle ratchet mismatch in `{crate_name}`:",
                f"  SCCs ({len(sccs)}): {scc_desc}",
                f"  Current cycle edges ({len(cycle_edges)}): {_format_edges(cycle_edges)}",
            ]
            if added:
                lines.append(f"  New cycle edges (forbidden): {_format_edges(added)}")
            if resolved:
                source = "FROZEN_WEBDAV_CYCLE_EDGES" if legacy else "KNOWN_MODULE_CYCLE_EDGES"
                lines.append(f"  Resolved cycle edges (remove from {source}): {_format_edges(resolved)}")
            raise AssertionError("\n".join(lines))

    stale_crates = sorted(name for name, edges in baseline.items() if edges and name not in seen_crates)
    _require(
        not stale_crates,
        f"KNOWN_MODULE_CYCLE_EDGES references missing crates: {', '.join(stale_crates)}",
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
    """Enforce a one-way cycle ratchet on top-level submodules inside `crates/iris/src/ui/`."""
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
            "UI submodule cycle ratchet mismatch in `crates/iris/src/ui/`:",
            f"  SCCs ({len(sccs)}): {scc_desc}",
            f"  Current cycle edges ({len(cycle_edges)}): {_format_edges(cycle_edges)}",
        ]
        if added:
            lines.append(f"  New UI cycle edges (forbidden): {_format_edges(added)}")
        if resolved:
            lines.append(
                f"  Resolved UI cycle edges (remove from KNOWN_UI_CYCLE_EDGES): {_format_edges(resolved)}"
            )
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


def _unwraps_lock_local(code: str) -> bool:
    """Track simple let bindings in lexical blocks only, without inferring types or following moves."""
    if not _LOCAL_UNWRAP.search(code):
        return False
    scopes = [set()]
    start = 0
    for end in _CFG_ITEM_DELIM_RE.finditer(code):
        statement = code[start:end.start()].strip()
        start = end.end()
        names = scopes[-1]
        if names:
            for call in _LOCAL_UNWRAP.finditer(statement):
                if call[1] in names and not statement[:call.start()].rstrip().endswith((".", "::")):
                    return True
        if end[0] == "{":
            scopes.append(names.copy())
        elif end[0] == "}":
            if len(scopes) > 1:
                scopes.pop()
        elif binding := _LET_LOCAL.match(statement):
            names.discard(binding[1])
            if _LOCK_RHS.fullmatch(statement, binding.end()):
                names.add(binding[1])
    return False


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
    _require(
        match is None and not _unwraps_lock_local(code),
        f"{rel} unwraps a lock result in production code; use `.unwrap_or_else(PoisonError::into_inner)`",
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
    _require(
        match is None,
        f"{rel} spawns an unregistered OS thread via `{match.group(0) if match else ''}`; "
        + ("use a single `std::thread::scope` in a reviewed tool entry (TOOL_THREAD_ENTRIES)"
           if tool else "use `iris_base::rt::{spawn_thread, spawn_thread_named}`"),
    )


def check_clippy_disallowed_configs(root: Path):
    """Keep the workspace lints and crate boundaries active."""
    root_cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    clippy_lints = root_cargo.get("workspace", {}).get("lints", {}).get("clippy", {})
    for lint in ("disallowed_methods", "disallowed_types"):
        _require(
            clippy_lints.get(lint) == "deny",
            f"Workspace Cargo.toml must deny `clippy::{lint}`",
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

    def configured_paths(rel_toml: str) -> set[str]:
        return configured_section_paths(rel_toml, "disallowed-types") | configured_section_paths(
            rel_toml, "disallowed-methods"
        )

    required_mpv_types = (
        "iris_mpv::Mpv",
        "iris_mpv::Error",
        "iris_mpv::Event",
        "iris_mpv::Format",
        "iris_mpv::Value",
        "iris_mpv::RenderHandle",
        "iris_mpv::render::RenderContext",
    )
    required_mpv_methods = (
        "iris_mpv::RenderHandle::new",
        "iris_core::player::Session::render_handle",
        "iris_core::player::Session::video_recovery",
    )
    for rel_toml in ("crates/iris/clippy.toml", "crates/iris-app/clippy.toml"):
        types = configured_section_paths(rel_toml, "disallowed-types")
        methods = configured_section_paths(rel_toml, "disallowed-methods")
        for required_type in required_mpv_types:
            _require(required_type in types, f"{rel_toml} must disallow type `{required_type}`")
        for required_method in required_mpv_methods:
            _require(required_method in methods, f"{rel_toml} must disallow method `{required_method}`")

    # Guard representative entry points. Clippy resolves the full per-crate
    # policy by DefId, including methods with the same name on UI cache types.
    ui = "crates/iris/clippy.toml"
    methods = configured_section_paths(ui, "disallowed-methods")
    for required in (
        "iris_core::settings::Settings::load_checked", "iris_core::settings::Settings::save_to",
        "iris_core::store::Store::load", "iris_core::store::Store::save",
        "iris_core::store::QueueStore::sync_from_queue", "iris_core::store::AnnotationTarget::transact",
        "iris_mpv::Mpv::get_property_string", "iris_mpv::Mpv::get_property_f64",
        "iris_core::player::Session::audio_devices", "iris_core::player::Session::media_stats",
        "iris_app::SessionPort::refresh_dynamic_stats", "iris_app::VideoAttachSlot::session",
    ):
        _require(required in methods, f"{ui} must disallow method `{required}`")

    core_paths = configured_paths("crates/iris-core/clippy.toml")
    _require(
        "iris_mpv::RenderHandle::new" in core_paths,
        "crates/iris-core/clippy.toml must disallow `iris_mpv::RenderHandle::new`",
    )

    host_types = configured_section_paths("crates/iris-plugin-host/clippy.toml", "disallowed-types")
    host_methods = configured_section_paths("crates/iris-plugin-host/clippy.toml", "disallowed-methods")
    _require(
        "iris_core::player::Session" in host_types,
        "crates/iris-plugin-host/clippy.toml must disallow type `iris_core::player::Session`",
    )
    _require(
        "iris_core::player::Session::render_handle" in host_methods,
        "crates/iris-plugin-host/clippy.toml must disallow `iris_core::player::Session::render_handle`",
    )


def check_disallowed_lint_suppressions(rel: Path, raw_text: str, *, sanitized: str | None = None):
    """Reject `allow/expect(clippy::disallowed_*|clippy::style|clippy::all)` outside reviewed paths."""
    posix = rel.as_posix()
    if any(posix == prefix or posix.startswith(prefix) for prefix in DISALLOWED_LINT_EXEMPT_PREFIXES):
        return
    sanitized_src = strip_comments_and_literals(raw_text) if sanitized is None else sanitized
    if posix == "crates/iris-core/src/player/mod.rs":
        seen_fns: list[str] = []

        def _strip_allowed(match: re.Match) -> str:
            fn_name = match.group(1)
            seen_fns.append(fn_name)
            return f"pub fn {fn_name}("

        sanitized_src = CORE_PLAYER_EXEMPT_ALLOW_RE.sub(_strip_allowed, sanitized_src)
        _require(
            len(seen_fns) == len(set(seen_fns)),
            f"{rel} has duplicate `clippy::disallowed_methods` exemptions: {seen_fns}",
        )
    offending = DISALLOWED_LINT_SUPPRESSION_RE.search(sanitized_src)
    _require(
        offending is None,
        f"{rel} suppresses `clippy::disallowed_*` (or group style/all) without authorization: "
        f"`{offending.group(0) if offending else ''}`",
    )


def check_rust_sources(root: Path, *, read_raw=None, read_no_literals=None, read_prod=None) -> list[Path]:
    paths = list(project_sources(root, "*.rs"))
    for path in paths:
        rel = path.relative_to(root)
        posix = rel.as_posix()
        raw = read_raw(path) if read_raw else path.read_text(encoding="utf-8")
        sanitized = read_no_literals(path) if read_no_literals else strip_comments_and_literals(raw)
        check_disallowed_lint_suppressions(rel, raw, sanitized=sanitized)
        if posix.startswith(("crates/iris/src/ui/", "apps/desktop/src/ui/")) and "target_os" in raw:
            _require(not re.search(r"\btarget_os\b", strip_comments(raw)), f"{rel} scatters target_os cfg in UI layer")
        if is_standalone_test_file(path, rel):
            continue
        if (posix.startswith(("crates/iris/src/", "apps/desktop/src/")) and posix not in CONTROL_ENTRIES
                and "IRIS_CONTROL" in raw):
            check_control_gate(posix, raw)
        prod = read_prod(path) if read_prod else strip_cfg_test_items(sanitized)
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


def run_cargo_tree(extra_args: list[str], *, cwd: Path = ROOT) -> str:
    """Only --prepare may fetch missing Cargo dependencies."""
    cmd = ["cargo", "tree", "--offline", "--locked", *extra_args]
    result = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if result.returncode:
        with _STDERR_LOCK:
            print(result.stderr, file=sys.stderr)
            print("If dependencies are missing, run scripts/check-project.py --prepare first.", file=sys.stderr)
        raise subprocess.CalledProcessError(result.returncode, cmd, output=result.stdout, stderr=result.stderr)
    return result.stdout


# Cargo's {p} prints the original package name even when a manifest renames the dependency.
IRIS_APP_TREE_ARGS = [
    "-p", "iris-app", "-e", "normal,build,dev", "--target", "all",
    "--color", "never", "--charset", "ascii", "--format", "{p}",
]


# Official GPUI workspace crates: `gpui`, `gpui-macros`, and `gpui_*` split crates.
FORBIDDEN_GPUI_TREE_RE = re.compile(r"(?:^|\s)(gpui(?:_[A-Za-z0-9_]+|-macros)?)\s+v[0-9]")


def is_forbidden_gpui_crate(name: str) -> bool:
    return name == "gpui" or name == "gpui-macros" or name.startswith("gpui_")


def check_no_transitive_gpui(tree_output: str):
    """Reject GPUI and its split crates, showing the offending branch including build/dev edges."""
    path: list[str] = []
    for line in tree_output.splitlines():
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
        match = FORBIDDEN_GPUI_TREE_RE.search(line)
        if match:
            matched_pkg = match.group(1)
            detail = " -> ".join(path) if package == matched_pkg else line.strip()
            raise AssertionError(
                f"iris-app transitive dependency graph must never contain `{matched_pkg}`: {detail}"
            )


CONTROL_CRATES = ("iris", "iris-core", "iris-app")


def check_default_devtools(pkgs: dict):
    """Follow default feature aliases and normal workspace dependencies, including renamed edges."""
    active = {name: {"default"} for name in CONTROL_CRATES}
    while True:
        previous = {name: features.copy() for name, features in active.items()}
        for name, enabled in previous.items():
            pkg = pkgs[name]
            edges = {item for feature in enabled for item in pkg["features"].get(feature, [])}
            active[name].update(item for item in edges if "/" not in item and not item.startswith("dep:"))
            for dep in pkg.get("dependencies", []):
                if dep.get("kind") is not None or dep["name"] not in pkgs:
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
    for name in CONTROL_CRATES:
        _require("devtools" not in active[name], f"{name} enables devtools by default")


# These are the actual edges of the private command channel. Keep the check
# local to them, not every debug helper, render method or feature annotation.
CONTROL_ENTRIES = {
    "crates/iris/src/debug.rs": r"\b(?:control_channel|ControlPipe)\b",
    "crates/iris/src/ui/mod.rs": r"\bmod\s+debug_cmd\b",
    "crates/iris/src/ui/window_manager.rs": r"\b(?:control_channel|handle_debug_control_line)\b",
    "crates/iris-core/src/player/mod.rs": r"\bfn\s+debug_(?:property|command)\b",
    "crates/iris-app/src/model/debug.rs": r"\bfn\s+debug_mpv_(?:property|command)\b",
}

# Only strip predicates known to be false in a normal release. An extra
# alternative in any(...) or an inverted predicate must not make the gate pass.
_NON_RELEASE = r'(?:debug_assertions|test|feature\s*=\s*"devtools")'
_DISABLED = rf"(?:{_NON_RELEASE}|any\s*\(\s*{_NON_RELEASE}(?:\s*,\s*{_NON_RELEASE})*\s*,?\s*\))"
_DISABLED_CFG = re.compile(
    rf"#\s*\[\s*cfg\s*\(\s*(?:{_DISABLED}|all\s*\(\s*{_DISABLED}\s*,[^\]]*\))\s*\)\s*\]"
)


def check_control_gate(rel: str, src: str):
    code = _strip_rust(src, blank_literals=True, keep=frozenset(("devtools", "IRIS_CONTROL")))
    # A file-level inner cfg applies to the entire module.
    if code.lstrip().startswith("#!") and _DISABLED_CFG.match(code.lstrip().replace("#!", "#", 1)):
        return
    release = _strip_cfg_items(code, _DISABLED_CFG)
    entry = CONTROL_ENTRIES.get(rel)
    _require('"IRIS_CONTROL"' not in release and (not entry or not re.search(entry, release)),
             f"{rel} missing devtools cfg gate on the release control path")


def check_devtools_gates(pkgs: dict, root: Path):
    check_default_devtools(pkgs)
    # Line tables are harmless. Release debug assertions would switch on the
    # same control code as the opt-in feature, even with an empty feature set.
    release = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8")).get("profile", {}).get("release", {})
    for name in CONTROL_CRATES:
        override = release.get("package", {}).get(name, {})
        _require(not override.get("debug-assertions", release.get("debug-assertions", False)),
                 f"{name} enables debug assertions in the release profile")
    # Plugin dev-folder sideload is a runtime setting (DECISIONS 4.18), not a build
    # feature: iris-plugin-host must not grow a devtools feature again.
    if "iris-plugin-host" in pkgs:
        _require(
            "devtools" not in pkgs["iris-plugin-host"]["features"],
            "iris-plugin-host must not define a devtools feature; gate dev sideload on "
            "Settings::plugin_developer_mode in iris-app",
        )
    for rel in CONTROL_ENTRIES:
        _require((root / rel).is_file(), f"{rel} missing devtools cfg gate")
        check_control_gate(rel, (root / rel).read_text(encoding="utf-8"))


def _rust_str_list(src: str, const_name: str) -> list[str]:
    m = re.search(rf"const {const_name}: &\[&str\] = &\[(.*?)\];", src, re.S)
    _require(m is not None, f"crates/iris-core/src/library.rs must define `{const_name}`")
    return re.findall(r'"([^"]+)"', m.group(1))


def _match_arm_names(body: str, result: str) -> list[str]:
    m = re.search(r"((?:\"[a-z0-9]+\"\s*\|?\s*)+)=>\s*\{?\s*" + re.escape(result) + r"\b", body)
    _require(m is not None, f"WebDAV media.rs must classify `{result}`")
    return re.findall(r'"([^"]+)"', m.group(1))


def check_webdav_media_extensions(core_library: str, webdav_media: str):
    """The WebDAV plugin keeps its own extension table (it cannot depend on iris-core);
    it matches streamable types, excluding formats that require local preview verification."""
    core = {
        "Kind::Video": _rust_str_list(core_library, "VIDEO_EXT"),
        "Kind::Photo": _rust_str_list(core_library, "PHOTO_EXT"),
        "Kind::Audio": _rust_str_list(core_library, "AUDIO_EXT"),
    }
    for kind, expected in core.items():
        got = _match_arm_names(webdav_media, kind)
        _require(
            sorted(got) == sorted(expected),
            f"WebDAV `{kind}` extensions {sorted(got)} must match iris-core {sorted(expected)}",
        )
    core_subs = set(_rust_str_list(core_library, "SUBTITLE_EXT"))
    m = re.search(r"fn is_subtitle\(.*?matches!\([^,]+,\s*((?:\"[a-z0-9]+\"\s*\|?\s*)+)\)", webdav_media, re.S)
    _require(m is not None, "WebDAV media.rs must define `is_subtitle` as a `matches!` list")
    webdav_subs = set(re.findall(r'"([^"]+)"', m.group(1)))
    _require(
        webdav_subs <= core_subs,
        f"WebDAV subtitle extensions {sorted(webdav_subs - core_subs)} are not loaded by iris-core",
    )


def check_file_association_extensions(
    core_library: str,
    installer_iss: str,
    package_py: str,
    file_assoc_rs: str,
):
    """Windows installer, macOS bundle Info.plist, and runtime file associations must stay synced with iris-core."""
    expected = (
        _rust_str_list(core_library, "VIDEO_EXT")
        + _rust_str_list(core_library, "PHOTO_EXT")
        + _rust_str_list(core_library, "LOCAL_PREVIEW_EXT")
        + _rust_str_list(core_library, "AUDIO_EXT")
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
        f"windows-installer.iss extensions {iss_exts} must match iris-core {expected}",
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
        f"package.py MEDIA_EXTENSIONS {pkg_exts} must match iris-core {expected}",
    )

    assoc_prod = prod_code_only(file_assoc_rs)
    _require(
        "media_extensions()" in assoc_prod,
        "crates/iris/src/platform/file_associations.rs must iterate `iris_core::library::media_extensions()`",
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
    _require(base_depth and api_depth, "JSON_DEPTH_LIMIT must be defined in iris-base and iris-api")
    _require(
        base_depth.group(1) == api_depth.group(1),
        f"iris-base JSON_DEPTH_LIMIT {base_depth.group(1)} != iris-api {api_depth.group(1)}",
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
        _require(False, f"bounded JSON validators drifted between iris-base and iris-plugin-sdk:\n{diff}")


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
            "Bidi control-character sets drifted between `iris-base::text::is_bidi_format` "
            "and `iris-api::manifest::is_bidi_control`: "
            f"base-only=[{base_only}], api-only=[{api_only}]"
        )


def check_bidi_parity(root: Path, *, prod_code_reader=None, raw_code_reader=None):
    """Verify Bidi codepoint parity and single-source ownership once `crates/iris-base/src/text.rs` exists."""
    base_text = root / "crates/iris-base/src/text.rs"
    if not base_text.is_file():
        return
    api_manifest = root / "crates/iris-api/src/manifest.rs"
    _require(api_manifest.is_file(), "crates/iris-api/src/manifest.rs missing for Bidi parity check")
    read_raw = raw_code_reader or (lambda p: p.read_text(encoding="utf-8"))
    check_bidi_parity_sources(read_raw(base_text), read_raw(api_manifest))

    read_prod = prod_code_reader or (lambda p: prod_code_only(read_raw(p)))
    canonical = {"crates/iris-base/src/text.rs", "crates/iris-api/src/manifest.rs"}
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return
    duplicates: list[str] = []
    for path in sorted(crates_dir.rglob("*.rs")):
        rel = path.relative_to(root)
        posix = rel.as_posix()
        if posix in canonical or "/src/" not in posix or is_standalone_test_file(path, rel):
            continue
        match = _BIDI_FN_DEF_RE.search(read_prod(path))
        if match is not None:
            duplicates.append(f"{posix} (`fn {match.group(1)}`)")
            continue
        raw_src = read_raw(path)
        if "\\u{" in raw_src and _BIDI_INLINE_RANGE_RE.search(_prod_code_with_unicode_char_tokens(raw_src)):
            duplicates.append(f"{posix} (inline Bidi range literal)")
    _require(
        not duplicates,
        "Duplicate Bidi filter definitions found outside canonical `iris-base`/`iris-api` sources: "
        + ", ".join(duplicates),
    )


def _dependency_version(spec) -> str | None:
    if isinstance(spec, str):
        return spec.strip()
    if isinstance(spec, dict) and isinstance(spec.get("version"), str):
        return spec["version"].strip()
    return None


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
    args = parser.parse_args()
    if args.prepare:
        for target in (IRIS_APP_TREE_ARGS, ["-p", "iris-plugin-sdk"], ["--manifest-path", SDK_FIXTURE_MANIFEST]):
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
        tree_fut = pool.submit(run_cargo_tree, IRIS_APP_TREE_ARGS)
        official_fut = pool.submit(_check_official_plugins_bundle, ROOT)
        suite_futs = [pool.submit(run_python_unit_suite, suite, cwd=ROOT) for suite in unit_suites]

        # 1. Python syntax across project source roots
        for script in project_sources(ROOT, "*.py"):
            ast.parse(script.read_text(encoding="utf-8"), filename=str(script))

        # 2. Clippy boundaries, UI platform isolation, lock poisoning & registered OS threads
        iris_src = ROOT / "crates/iris/src"
        ui_dir = iris_src / "ui"

        check_clippy_disallowed_configs(ROOT)

        rust_paths = check_rust_sources(
            ROOT, read_raw=read_raw, read_no_literals=read_no_literals, read_prod=read_prod,
        )

        # 3. Module cycles & guest policy sync
        check_module_cycle_ratchet(ROOT / "crates", prod_code_reader=read_prod)
        check_ui_submodule_cycles(ui_dir, prod_code_reader=read_prod)
        check_vendored_d3d11_patch(ROOT)

        core_library_text = read_raw(ROOT / "crates/iris-core/src/library.rs")
        check_webdav_media_extensions(
            core_library_text,
            read_raw(ROOT / "crates/iris-plugin-webdav/src/media.rs"),
        )
        check_file_association_extensions(
            core_library_text,
            (ROOT / "scripts/release/windows-installer.iss").read_text(encoding="utf-8"),
            (ROOT / "scripts/release/package.py").read_text(encoding="utf-8"),
            read_raw(ROOT / "crates/iris/src/platform/file_associations.rs"),
        )
        check_bounded_json_in_sync(
            read_raw(ROOT / "crates/iris-base/src/bounded_json.rs"),
            read_raw(ROOT / "crates/iris-plugin-sdk/src/json.rs"),
            read_raw(ROOT / "crates/iris-api/src/v2/mod.rs"),
        )
        check_bidi_parity(ROOT, prod_code_reader=read_prod, raw_code_reader=read_raw)

        # 4. Bidirectional SVG icon registry & zero-reference check
        icons_on_disk = {p.name for p in (ROOT / "Resources/Icons").glob("*.svg")}
        assets_path = ROOT / "crates/iris/src/assets.rs"
        assets_text = read_raw(assets_path)
        icons_block = re.search(r"icons!\s*\{([^}]*)\}", assets_text)
        _require(icons_block is not None, "assets.rs missing `icons! { ... }` invocation")
        icon_entries = re.findall(r'([A-Za-z0-9_]+)\s*=>\s*"([A-Za-z0-9_.-]+)"', icons_block.group(1))
        icons_in_code = {f"{filename}.svg" for _, filename in icon_entries}
        _require(
            icons_on_disk == icons_in_code,
            f"SVG icon mismatch: disk-only={icons_on_disk - icons_in_code}, code-only={icons_in_code - icons_on_disk}",
        )
        iris_non_assets_code = "\n".join(
            read_no_comments(p)
            for p in sorted(iris_src.rglob("*.rs"))
            if p != assets_path
        )
        unused_icons = sorted(
            f"Icon::{variant} ({filename}.svg)"
            for variant, filename in icon_entries
            if not re.search(rf"\bIcon::{variant}\b", iris_non_assets_code)
        )
        _require(not unused_icons, f"Unreferenced SVG icons in crates/iris/src: {', '.join(unused_icons)}")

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
        host_crates = (
            "iris",
            "iris-app",
            "iris-plugin-host",
            "iris-core",
            "iris-base",
            "iris-updater",
            "iris-mpv",
        )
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
            "iris-example-notebook",
        )
        _require(
            set(pkgs) == set(host_crates) | set(plugin_crates),
            f"Unexpected workspace crates: {set(pkgs) ^ (set(host_crates) | set(plugin_crates))}",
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
        for name in host_crates:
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
            "iris-example-notebook",
        ):
            manifest_path = Path(pkgs[name]["manifest_path"]).parent / "plugin.json"
            plugin_data = json.loads(manifest_path.read_text(encoding="utf-8"))
            _require(
                plugin_data.get("version") == pkgs[name]["version"],
                f"{manifest_path}: version ({plugin_data.get('version')}) != {name} Cargo.toml ({pkgs[name]['version']})",
            )
        check_devtools_gates(pkgs, ROOT)

        host_default_feats = pkgs["iris-plugin-host"]["features"].get("default", [])
        _require(
            "test-support" not in host_default_feats,
            f"iris-plugin-host enables test-support by default: {host_default_feats}",
        )
        for consumer in ("iris", "iris-app"):
            for dep in pkgs[consumer]["dependencies"]:
                if dep["name"] == "iris-plugin-host":
                    _require(
                        "test-support" not in dep.get("features", []),
                        f"{consumer} must not enable `iris-plugin-host/test-support`",
                    )
        host_manifest = tomllib.loads((ROOT / "crates/iris-plugin-host/Cargo.toml").read_text(encoding="utf-8"))
        for test_target in host_manifest.get("test", []):
            _require(
                "required-features" not in test_target,
                "crates/iris-plugin-host/Cargo.toml must not use `required-features` on test targets",
            )

        vault = ROOT / "crates/iris-core/src/vault.rs"
        guard = r'#\[cfg\(any\(debug_assertions, feature = "devtools"\)\)\]'
        _require(
            bool(re.search(guard + r'\s+if let Some\(p\) = std::env::var_os\("IRIS_TEST_VAULT"\)', read_raw(vault))),
            "IRIS_TEST_VAULT must be gated out of production builds",
        )

        for name, pkg in pkgs.items():
            manifest_text = Path(pkg["manifest_path"]).read_text(encoding="utf-8")
            _require(
                bool(re.search(r"(?m)^\[lints\]\s+workspace\s*=\s*true\b", manifest_text)),
                f"{name} must inherit `[lints] workspace = true`",
            )
            all_deps = {d["name"] for d in pkg["dependencies"]}
            _require("bindgen" not in all_deps, f"{name} must not depend on bindgen")
            _require("tokio" not in all_deps, f"{name} must not depend directly on tokio")

        mpv_normal = [d["name"] for d in pkgs["iris-mpv"]["dependencies"] if d["kind"] is None]
        _require(mpv_normal == [], f"iris-mpv must stay zero-dependency, got {mpv_normal}")

        api_normal = [d["name"] for d in pkgs["iris-api"]["dependencies"] if d["kind"] is None]
        _require(api_normal == ["serde"], f"iris-api normal deps must be ['serde'] only, got {api_normal}")

        forbidden_headless = {
            "gpui",
            "gpui-macros",
            "cocoa",
            "objc",
            "objc2",
            "raw-window-handle",
            "winit",
            "windows",
            "image",
            "iris-plugin-sdk",
        }

        def forbidden_in(deps: set[str], extra: set[str]) -> set[str]:
            return (deps & (forbidden_headless | extra)) | {d for d in deps if is_forbidden_gpui_crate(d)}

        base_deps = {d["name"] for d in pkgs["iris-base"]["dependencies"]}
        bad_base = forbidden_in(base_deps, {"iris-core", "iris-plugin-host", "iris-app", "iris", "iris-api", "iris-mpv"})
        _require(not bad_base, f"iris-base must stay domain-free, found {bad_base}")

        core_deps = {d["name"] for d in pkgs["iris-core"]["dependencies"]}
        bad_core = forbidden_in(core_deps, {"iris-plugin-host", "iris-app", "iris", "iris-api", "wasmtime"})
        _require(not bad_core, f"iris-core must stay headless and plugin-free, found {bad_core}")

        host_deps = {d["name"] for d in pkgs["iris-plugin-host"]["dependencies"]}
        bad_host = forbidden_in(host_deps, {"iris-app", "iris", "iris-mpv", "iris-updater"})
        _require(not bad_host, f"iris-plugin-host must stay headless and mpv-free, found {bad_host}")

        updater_deps = {d["name"] for d in pkgs["iris-updater"]["dependencies"]}
        bad_updater = forbidden_in(updater_deps, {"iris-core", "iris-plugin-host", "iris-app", "iris", "iris-api", "iris-mpv", "wasmtime"})
        _require(
            not bad_updater,
            f"iris-updater must stay headless, core-free, and plugin-free, found {bad_updater}",
        )
        _require("iris-updater" not in core_deps, "iris-core must not depend on iris-updater")

        app_deps = {d["name"] for d in pkgs["iris-app"]["dependencies"]}
        bad_app = forbidden_in(app_deps, {"iris-mpv", "iris"})
        _require(not bad_app, f"iris-app must stay headless and mpv-free, found {bad_app}")

        check_workspace_manifests(ROOT, pkgs)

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
        fixture_manifest = ROOT / SDK_FIXTURE_MANIFEST
        if fixture_manifest.is_file():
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
        check_no_transitive_gpui(tree_fut.result())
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
