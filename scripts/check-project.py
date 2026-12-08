#!/usr/bin/env python3
"""Fast, zero-network architectural & security invariant gates for Iris."""
import ast
import difflib
import json
import re
import subprocess
from pathlib import Path
import sys
import tomllib

sys.dont_write_bytecode = True
if not __debug__:
    raise RuntimeError("Optimization (-O / PYTHONOPTIMIZE) disables project invariant gates")

ROOT = Path(__file__).resolve().parents[1]


def _require(condition: bool, message: str):
    if not condition:
        raise AssertionError(message)


# Dependencies with no released fix, and the exact (code, message) warnings
# each one may report. A new package or a new warning still fails the gate.
KNOWN_FUTURE_INCOMPATIBILITIES = {
    # GPUI 0.2.2 pulls in stacksafe-macro 0.1.4. Its proc-macro-error2
    # dependency has no released fix for rust-lang/rust#127909.
    "proc-macro-error2@2.0.1": [
        ("E0365", "extern crate `proc_macro` is private and cannot be re-exported"),
    ],
    # macOS only: GPUI 0.2.2 pulls in block 0.1.6 directly and through cocoa,
    # core-video and metal. It is the crate's last release (superseded by
    # block2), and its `_NSConcreteStackBlock` static has an uninhabited type,
    # rust-lang/rust#74840.
    "block@0.1.6": [
        ("", "static of uninhabited type"),
    ],
}
FUTURE_INCOMPAT_WARNING_RE = re.compile(r"(?m)^> warning(?:\[([^]]+)\])?: ([^\r\n]+)")

# One-way ratchet for top-level module dependency cycles in non-guest crates under `crates/*/src`.
KNOWN_MODULE_CYCLE_EDGES: dict[str, frozenset[tuple[str, str]]] = {
    "iris-core": frozenset(),
    "iris-app": frozenset(),
    "iris-plugin-host": frozenset(),
}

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


def _strip_rust(rust_src: str, *, blank_literals: bool) -> str:
    """Strip Rust // and nested /* ... */ comments, optionally blanking string/char literals."""
    out: list[str] = []
    i = 0
    n = len(rust_src)
    while i < n:
        ch = rust_src[i]
        nxt = rust_src[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and rust_src[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if rust_src[i] == "/" and i + 1 < n and rust_src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif rust_src[i] == "*" and i + 1 < n and rust_src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if rust_src[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        if ch in ("r", "b", "c") and (i == 0 or not (rust_src[i - 1].isalnum() or rust_src[i - 1] == "_")):
            j = i + 1 if ch in ("b", "c") and i + 1 < n and rust_src[i + 1] == "r" else i
            if rust_src[j] == "r":
                k = j + 1
                while k < n and rust_src[k] == "#":
                    k += 1
                if k < n and rust_src[k] == '"':
                    end_marker = '"' + ("#" * (k - (j + 1)))
                    end = rust_src.find(end_marker, k + 1)
                    if end == -1:
                        out.append('""' if blank_literals else rust_src[i:])
                        break
                    span = rust_src[i : end + len(end_marker)]
                    out.append('""' + ("\n" * span.count("\n")) if blank_literals else span)
                    i = end + len(end_marker)
                    continue
        if ch == '"':
            start = i
            i += 1
            while i < n:
                if rust_src[i] == "\\":
                    i += 2
                elif rust_src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            span = rust_src[start:i]
            out.append('""' + ("\n" * span.count("\n")) if blank_literals else span)
            continue
        if ch == "'":
            if i + 3 < n and rust_src[i + 1] == "\\":
                end = rust_src.find("'", i + 3)
                if end != -1 and "\n" not in rust_src[i:end]:
                    out.append("'x'" if blank_literals else rust_src[i : end + 1])
                    i = end + 1
                    continue
            elif i + 2 < n and rust_src[i + 1] not in ("'", "\n") and rust_src[i + 2] == "'":
                out.append("'x'" if blank_literals else rust_src[i : i + 3])
                i += 3
                continue
        out.append(ch)
        i += 1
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
    for i in range(open_idx, n):
        ch = sanitized_src[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return i
    raise AssertionError("Unclosed `{` in `#[cfg(test)]` block")


CFG_TEST_ATTR_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
OUTER_ATTR_RE = re.compile(r"#\s*\[[^\]]*\]")
SEMI_TERMINATED_ITEM_RE = re.compile(
    r"(?:pub(?:\s*\([^)]*\))?\s+)?(?:use|type|const|static|extern\s+crate)\b"
)


def strip_cfg_test_items(sanitized_src: str) -> str:
    """Remove all `#[cfg(test)]`-annotated items/blocks from comment-and-literal-stripped Rust code."""
    src = sanitized_src
    while True:
        match = CFG_TEST_ATTR_RE.search(src)
        if match is None:
            return src
        start = match.start()
        pos = match.end()
        n = len(src)
        while pos < n:
            while pos < n and src[pos].isspace():
                pos += 1
            attr_match = OUTER_ATTR_RE.match(src, pos)
            if attr_match is None:
                break
            pos = attr_match.end()
        semi_only = SEMI_TERMINATED_ITEM_RE.match(src, pos) is not None
        depth = 0
        end = n
        i = pos
        while i < n:
            ch = src[i]
            if ch == "{":
                if not semi_only and depth == 0:
                    end = find_matching_brace(src, i) + 1
                    break
                depth += 1
            elif ch == "}":
                depth = max(0, depth - 1)
            elif ch == ";" and depth == 0:
                end = i + 1
                break
            i += 1
        src = src[:start] + src[end:]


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


def is_under(path: Path, parent: Path) -> bool:
    try:
        path.relative_to(parent)
        return True
    except ValueError:
        return False


TOP_MOD_DECL_RE = re.compile(r"(?m)^\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:;|\{)")
USE_STMT_RE = re.compile(r"(?<![A-Za-z0-9_])(?:pub(?:\s*\([^)]*\))?\s+)?use\s+(?!<)([^;]+);")
QUALIFIED_REL_PATH_RE = re.compile(r"(?<![A-Za-z0-9_:])((?:crate|super|self)(?:::[A-Za-z_][A-Za-z0-9_]*)+)")


def expand_use_tree(tree: str) -> list[str]:
    """Expand a Rust `use` tree (including nested braces and `as` aliases) into flat `::` paths."""

    def parse_group(text: str, idx: int) -> tuple[list[str], int]:
        items: list[str] = []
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
                for child in children:
                    if child == "self":
                        if compact_base:
                            items.append(compact_base)
                    else:
                        items.append(f"{compact_base}::{child}" if compact_base else child)
            elif raw_prefix:
                before_alias = re.split(r"\s+as\s+", raw_prefix, maxsplit=1)[0].strip()
                compact = re.sub(r"\s+", "", before_alias)
                if compact:
                    items.append(compact)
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


def extract_crate_module_edges(src_dir: Path) -> tuple[set[str], set[tuple[str, str]]]:
    """Extract top-level modules and directed inter-module edges for a crate's `src/` directory."""
    top_mods: set[str] = set()
    for root_file in ("lib.rs", "main.rs"):
        rp = src_dir / root_file
        if rp.is_file():
            root_prod = prod_code_only(rp.read_text(encoding="utf-8"))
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

        prod_code = prod_code_only(rs.read_text(encoding="utf-8"))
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
):
    """Enforce zero top-level module dependency cycles across `crates/*/src`."""
    seen_crates: set[str] = set()
    for crate_dir in sorted(p for p in crates_dir.iterdir() if p.is_dir()):
        if (crate_dir / "plugin.json").is_file():
            continue
        src_dir = crate_dir / "src"
        if not src_dir.is_dir():
            continue
        crate_name = crate_dir.name
        seen_crates.add(crate_name)
        nodes, edges = extract_crate_module_edges(src_dir)
        sccs = tarjan_sccs(nodes, edges)
        cycle_edges = frozenset(
            (u, v)
            for scc in sccs
            for scc_set in (set(scc),)
            for (u, v) in edges
            if u in scc_set and v in scc_set
        )
        expected = baseline.get(crate_name, frozenset())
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
                lines.append(
                    f"  Resolved cycle edges (remove from KNOWN_MODULE_CYCLE_EDGES): {_format_edges(resolved)}"
                )
            raise AssertionError("\n".join(lines))

    stale_crates = sorted(name for name, edges in baseline.items() if edges and name not in seen_crates)
    _require(
        not stale_crates,
        f"KNOWN_MODULE_CYCLE_EDGES references missing crates: {', '.join(stale_crates)}",
    )


POISON_UNWRAP_RE = re.compile(r"\.(?:lock|read|write)\(\)\s*\.(?:unwrap|expect)\(")
RAW_THREAD_SPAWN_RE = re.compile(
    r"\bthread::(?:spawn|Builder)\b"
    r"|\buse\s+std::thread::(?:\{[^}]*\b(?:spawn|Builder)\b|(?:spawn|Builder)\b|\*)"
)


def check_lock_poisoning(rel: Path, text: str):
    """Production code recovers a poisoned lock instead of cascading one panic into every later caller."""
    match = POISON_UNWRAP_RE.search(prod_code_only(text))
    _require(
        match is None,
        f"{rel} unwraps a lock result in production code; use `.unwrap_or_else(PoisonError::into_inner)`",
    )


def check_thread_spawns(rel: Path, text: str):
    """Production code must spawn OS threads only via `iris_base::rt::{spawn_thread, spawn_thread_named}`."""
    if rel.as_posix() == "crates/iris-base/src/rt/mod.rs":
        return
    match = RAW_THREAD_SPAWN_RE.search(prod_code_only(text))
    _require(
        match is None,
        f"{rel} spawns an unregistered OS thread via `{match.group(0) if match else ''}`; "
        "use `iris_base::rt::{spawn_thread, spawn_thread_named}`",
    )


def check_clippy_disallowed_configs(root: Path):
    """Validate workspace and per-crate `clippy.toml` libmpv/Session boundary rules."""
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


def check_disallowed_lint_suppressions(rel: Path, raw_text: str):
    """Reject `allow/expect(clippy::disallowed_*|clippy::style|clippy::all)` outside reviewed paths."""
    posix = rel.as_posix()
    if any(posix == prefix or posix.startswith(prefix) for prefix in DISALLOWED_LINT_EXEMPT_PREFIXES):
        return
    sanitized = strip_comments_and_literals(raw_text)
    if posix == "crates/iris-core/src/player/mod.rs":
        seen_fns: list[str] = []

        def _strip_allowed(match: re.Match) -> str:
            fn_name = match.group(1)
            seen_fns.append(fn_name)
            return f"pub fn {fn_name}("

        sanitized = CORE_PLAYER_EXEMPT_ALLOW_RE.sub(_strip_allowed, sanitized)
        _require(
            len(seen_fns) == len(set(seen_fns)),
            f"{rel} has duplicate `clippy::disallowed_methods` exemptions: {seen_fns}",
        )
    offending = DISALLOWED_LINT_SUPPRESSION_RE.search(sanitized)
    _require(
        offending is None,
        f"{rel} suppresses `clippy::disallowed_*` (or group style/all) without authorization: "
        f"`{offending.group(0) if offending else ''}`",
    )


def run_cargo_tree(extra_args: list[str], *, cwd: Path = ROOT) -> str:
    """Run `cargo tree --locked`, trying `--offline` first and falling back to online when uncached."""
    offline_cmd = ["cargo", "tree", "--offline", "--locked", *extra_args]
    offline = subprocess.run(offline_cmd, cwd=cwd, check=False, capture_output=True, text=True)
    if offline.returncode == 0:
        return offline.stdout
    online_cmd = ["cargo", "tree", "--locked", *extra_args]
    online = subprocess.run(online_cmd, cwd=cwd, check=False, capture_output=True, text=True)
    if online.returncode != 0:
        raise subprocess.CalledProcessError(
            online.returncode, online_cmd, output=online.stdout, stderr=online.stderr or offline.stderr
        )
    return online.stdout


def check_no_transitive_gpui(tree_output: str):
    """Reject any transitive `gpui` dependency in `cargo tree -p iris-app -e normal,build,dev --target all`."""
    hit = re.search(r"(?m)(?:^|\s)gpui\s+v[0-9]", tree_output)
    _require(
        hit is None,
        f"iris-app transitive dependency graph must never contain `gpui`:\n{tree_output}",
    )


def check_devtools_gates(pkgs: dict, root: Path):
    """Reject `devtools` default features and missing `feature = \"devtools\"` source gates."""
    for crate_name in ("iris", "iris-core", "iris-app"):
        default_feats = pkgs[crate_name]["features"].get("default", [])
        _require("devtools" not in default_feats, f"{crate_name} enables devtools by default: {default_feats}")
    gated_rels = [
        "crates/iris/src/debug.rs",
        "crates/iris-core/src/player/mod.rs",
        "crates/iris-app/src/model/debug.rs",
    ]
    if "iris-plugin-host" in pkgs:
        host_default_feats = pkgs["iris-plugin-host"]["features"].get("default", [])
        _require(
            "devtools" not in host_default_feats,
            f"iris-plugin-host enables devtools by default: {host_default_feats}",
        )
        app_devtools = pkgs["iris-app"]["features"].get("devtools", [])
        _require(
            "iris-plugin-host/devtools" in app_devtools,
            f"iris-app devtools feature must forward iris-plugin-host/devtools: {app_devtools}",
        )
        gated_rels.extend(
            (
                "crates/iris-plugin-host/src/installation/dev.rs",
                "crates/iris-plugin-host/src/hub/dev_ops.rs",
            )
        )
    for gated_rel in gated_rels:
        gated_file = root / gated_rel
        _require(
            gated_file.is_file() and 'feature = "devtools"' in gated_file.read_text(encoding="utf-8"),
            f"{Path(gated_rel)} missing devtools cfg gate",
        )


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
    it must classify media exactly like the host and only list subtitles the host loads."""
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


def run_python_unit_suite(unit_suite: str, *, cwd: Path = ROOT):
    """Run a Python unittest module, emitting captured output to stderr on failure."""
    completed = subprocess.run(
        [sys.executable, "-B", "-m", "unittest", unit_suite],
        cwd=cwd,
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    if completed.returncode != 0:
        if completed.stdout:
            sys.stderr.write(f"=== {unit_suite} failed (exit={completed.returncode}) ===\n")
            sys.stderr.write(completed.stdout)
            if not completed.stdout.endswith("\n"):
                sys.stderr.write("\n")
            sys.stderr.flush()
        raise subprocess.CalledProcessError(
            completed.returncode,
            completed.args,
            output=completed.stdout,
        )


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--future-incompat-report":
        check_future_incompatibilities(Path(sys.argv[2]))
        return

    # 1. Python syntax across scripts/ and examples/ + packaging unit tests
    for directory in ("scripts", "examples"):
        base = ROOT / directory
        if base.is_dir():
            for script in sorted(base.rglob("*.py")):
                ast.parse(script.read_text(encoding="utf-8"), filename=str(script))
    for unit_suite in (
        "scripts/test_package.py",
        "scripts/test_iris_plugin_cli.py",
        "scripts/test_plugin_ui_harness.py",
    ):
        run_python_unit_suite(unit_suite, cwd=ROOT)

    # 2. Boundary checks: clippy.toml libmpv rules, disallowed suppressions, UI target_os
    iris_src = ROOT / "crates/iris/src"
    ui_dir = iris_src / "ui"

    check_clippy_disallowed_configs(ROOT)

    for crate_dir in sorted(p for p in (ROOT / "crates").iterdir() if p.is_dir()):
        for subdir_name in ("src", "tests"):
            subdir = crate_dir / subdir_name
            if not subdir.is_dir():
                continue
            for path in sorted(subdir.rglob("*.rs")):
                rel = path.relative_to(ROOT)
                check_disallowed_lint_suppressions(rel, path.read_text(encoding="utf-8"))

    for path in sorted(ui_dir.rglob("*.rs")):
        rel = path.relative_to(ROOT)
        code = strip_comments(path.read_text(encoding="utf-8"))
        _require(not re.search(r"\btarget_os\b", code), f"{rel} scatters `target_os` cfg in UI layer")

    # 3. Cargo metadata: devtools security gates, layer dependency boundaries & workspace lints
    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    pkgs = {p["name"]: p for p in metadata["packages"]}
    version = pkgs["iris"]["version"]
    _require(all(p["version"] == version for p in pkgs.values()), "Workspace package versions differ")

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
        bool(re.search(guard + r'\s+if let Some\(p\) = std::env::var_os\("IRIS_TEST_VAULT"\)', vault.read_text(encoding="utf-8"))),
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
        "cocoa",
        "objc",
        "objc2",
        "raw-window-handle",
        "winit",
        "windows",
        "image",
        "iris-plugin-sdk",
    }
    base_deps = {d["name"] for d in pkgs["iris-base"]["dependencies"]}
    forbidden_base = forbidden_headless | {"iris-core", "iris-plugin-host", "iris-app", "iris", "iris-api", "iris-mpv"}
    _require(not (base_deps & forbidden_base), f"iris-base must stay domain-free, found {base_deps & forbidden_base}")

    core_deps = {d["name"] for d in pkgs["iris-core"]["dependencies"]}
    forbidden_core = forbidden_headless | {"iris-plugin-host", "iris-app", "iris", "iris-api", "wasmtime"}
    _require(not (core_deps & forbidden_core), f"iris-core must stay headless and plugin-free, found {core_deps & forbidden_core}")

    host_deps = {d["name"] for d in pkgs["iris-plugin-host"]["dependencies"]}
    forbidden_host = forbidden_headless | {"iris-app", "iris", "iris-mpv", "iris-updater"}
    _require(not (host_deps & forbidden_host), f"iris-plugin-host must stay headless and mpv-free, found {host_deps & forbidden_host}")

    updater_deps = {d["name"] for d in pkgs["iris-updater"]["dependencies"]}
    forbidden_updater = forbidden_headless | {"iris-core", "iris-plugin-host", "iris-app", "iris", "iris-api", "iris-mpv", "wasmtime"}
    _require(
        not (updater_deps & forbidden_updater),
        f"iris-updater must stay headless, core-free, and plugin-free, found {updater_deps & forbidden_updater}",
    )
    _require("iris-updater" not in core_deps, "iris-core must not depend on iris-updater")

    app_deps = {d["name"] for d in pkgs["iris-app"]["dependencies"]}
    forbidden_app = forbidden_headless | {"iris-mpv", "iris"}
    _require(not (app_deps & forbidden_app), f"iris-app must stay headless and mpv-free, found {app_deps & forbidden_app}")

    app_tree = run_cargo_tree(["-p", "iris-app", "-e", "normal,build,dev", "--target", "all"])
    check_no_transitive_gpui(app_tree)

    check_module_cycle_ratchet(ROOT / "crates")

    # 4. Lock poisoning, registered OS thread spawns & guest policy sync
    for path in sorted([*(ROOT / "crates").rglob("*.rs"), *(ROOT / "examples/plugins").rglob("*.rs")]):
        rel = path.relative_to(ROOT)
        if not is_standalone_test_file(path, rel):
            text = path.read_text(encoding="utf-8")
            check_lock_poisoning(rel, text)
            if is_under(path, ROOT / "crates"):
                check_thread_spawns(rel, text)

    core_library_text = (ROOT / "crates/iris-core/src/library.rs").read_text(encoding="utf-8")
    check_webdav_media_extensions(
        core_library_text,
        (ROOT / "crates/iris-plugin-webdav/src/media.rs").read_text(encoding="utf-8"),
    )
    check_file_association_extensions(
        core_library_text,
        (ROOT / "scripts/release/windows-installer.iss").read_text(encoding="utf-8"),
        (ROOT / "scripts/release/package.py").read_text(encoding="utf-8"),
        (ROOT / "crates/iris/src/platform/file_associations.rs").read_text(encoding="utf-8"),
    )
    check_bounded_json_in_sync(
        (ROOT / "crates/iris-base/src/bounded_json.rs").read_text(encoding="utf-8"),
        (ROOT / "crates/iris-plugin-sdk/src/json.rs").read_text(encoding="utf-8"),
        (ROOT / "crates/iris-api/src/v2/mod.rs").read_text(encoding="utf-8"),
    )
    crates_on_disk = {
        p.name for p in (ROOT / "crates").iterdir() if p.is_dir() and (p / "Cargo.toml").is_file()
    }
    workspace_non_example_crates = {
        Path(p["manifest_path"]).parent.name
        for p in pkgs.values()
        if is_under(Path(p["manifest_path"]), ROOT / "crates")
    }
    _require(
        crates_on_disk == workspace_non_example_crates,
        f"Unregistered crates/ directories: {crates_on_disk ^ workspace_non_example_crates}",
    )

    # 5. Bidirectional SVG icon registry & zero-reference check
    icons_on_disk = {p.name for p in (ROOT / "Resources/Icons").glob("*.svg")}
    assets_path = ROOT / "crates/iris/src/assets.rs"
    assets_text = assets_path.read_text(encoding="utf-8")
    icons_block = re.search(r"icons!\s*\{([^}]*)\}", assets_text)
    _require(icons_block is not None, "assets.rs missing `icons! { ... }` invocation")
    icon_entries = re.findall(r'([A-Za-z0-9_]+)\s*=>\s*"([A-Za-z0-9_.-]+)"', icons_block.group(1))
    icons_in_code = {f"{filename}.svg" for _, filename in icon_entries}
    _require(
        icons_on_disk == icons_in_code,
        f"SVG icon mismatch: disk-only={icons_on_disk - icons_in_code}, code-only={icons_in_code - icons_on_disk}",
    )
    iris_non_assets_code = "\n".join(
        strip_comments(p.read_text(encoding="utf-8"))
        for p in sorted(iris_src.rglob("*.rs"))
        if p != assets_path
    )
    unused_icons = sorted(
        f"Icon::{variant} ({filename}.svg)"
        for variant, filename in icon_entries
        if not re.search(rf"\bIcon::{variant}\b", iris_non_assets_code)
    )
    _require(not unused_icons, f"Unreferenced SVG icons in crates/iris/src: {', '.join(unused_icons)}")

    # 6. Example plugin manifest schema & entry verification
    for manifest_path in sorted((ROOT / "examples/plugins").glob("*/plugin.json")):
        plugin_data = json.loads(manifest_path.read_text(encoding="utf-8"))
        pid = plugin_data.get("id", "")
        _require(bool(pid) and not pid.startswith("iris."), f"{manifest_path}: invalid or reserved id `{pid}`")
        _require(bool(plugin_data.get("name", "").strip()), f"{manifest_path}: missing plugin name")
        _require(plugin_data.get("protocol") == plugin_data.get("abi") == 2, f"{manifest_path}: protocol/abi must be 2")
        entry = plugin_data.get("entry")
        if entry is not None:
            _require(entry == "plugin.wasm", f"{manifest_path}: only Wasm entries are accepted")
            _require(
                (manifest_path.parent / "src/lib.rs").is_file() and (manifest_path.parent / "Cargo.toml").is_file(),
                f"{manifest_path}: missing SDK source",
            )
        else:
            _require(
                bool(plugin_data.get("theme") or plugin_data.get("presets")),
                f"{manifest_path}: missing declarative theme or presets",
            )
            _require("chrome" not in plugin_data, f"{manifest_path}: retired 'chrome' field is forbidden")
    _require(
        "pub const PROTOCOL_VERSION: u32 = 2;" in (ROOT / "crates/iris-api/src/lib.rs").read_text(encoding="utf-8"),
        "iris-api PROTOCOL_VERSION must be 2",
    )
    _require(not (ROOT / "crates/iris-core/src/plugin").exists(), "Legacy plugin runtime must not return")
    _require(not list((ROOT / "examples/plugins").rglob("*.py")), "Python plugin examples must not return")
    for path in (ROOT / "crates").rglob("*.rs"):
        code = strip_comments(path.read_text(encoding="utf-8"))
        _require("BuiltinPlugin" not in code, f"{path}: native builtin plugin bypass")
        _require(not re.search(r"Module::deserialize|\.deserialize_file\(", code), f"{path}: forbidden machine-code cache")
    subprocess.run(
        [sys.executable, "-B", str(ROOT / "scripts/build-official-plugins.py"), "--check", "--output", str(ROOT / "Resources/Plugins")],
        cwd=ROOT,
        check=True,
        stdout=subprocess.PIPE,
    )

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
    fixture_manifest = ROOT / "crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.toml"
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

    print(
        "All checks passed: Python syntax, libmpv/clippy boundary, devtools gate, "
        "layer dependencies, module cycles, lock poisoning, thread registry, "
        "SVG icons, plugin manifests, and toolchain sync: OK"
    )


if __name__ == "__main__":
    main()
