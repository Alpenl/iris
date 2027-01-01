#!/usr/bin/env python3
"""Verify and restore a trusted Iris source pair in an empty directory, without Git."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from typing import BinaryIO

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[1])]
from package_manifest import LINUX_RUST_TARGETS, MACOS_RUST_TARGETS, RUST_TARGETS
from run_evidence import parse_evidence_json

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
# Exact upstream bytes in the Cargo.lock-pinned .crate archives below. All
# thirteen Wasmtime license files match the LLVM-exception file in wasm-tools.
WASMTIME_LICENSE_SHA256 = "268872b9816f90fd8e85db5a28d33f8150ebb8dd016653fb39ef1f94f2686bc5"
WASM_NOTICE_DIGESTS = {
    "LICENSE": WASMTIME_LICENSE_SHA256,
    "LICENSE-Apache-2.0_WITH_LLVM-exception": WASMTIME_LICENSE_SHA256,
    "LICENSE-APACHE": "a60eea817514531668d7e00765731449fe14d059d3249e0bc93b36de45f759f2",
    "LICENSE-MIT": "23f18e03dc49df91622fe2a76176497404e46ced8a715d9d2b67a7446571cca3",
}
# The pinned runtime and code generator read these outside Cargo's Rust target
# declarations. Retain all three upstream notices of the wasm-tools release.
WASM_VENDOR_INPUTS = {
    "wasmtime-51.0.2": {"src/runtime/vm/helpers.c", "LICENSE"},
    "wasmtime-internal-fiber-51.0.2": {"src/windows.c", "LICENSE"},
    "wasmtime-internal-jit-debug-51.0.2": {"gdbjit.c"},
    **dict.fromkeys((f"wasmtime-{name}-51.0.2" for name in (
        "environ", "internal-cranelift", "internal-unwinder")), frozenset({"LICENSE"})),
    **dict.fromkeys((f"cranelift-{name}-0.138.2" for name in (
        "bforest", "codegen-meta", "codegen-shared", "control", "entity", "frontend", "native")),
        frozenset({"LICENSE"})),
    # build.rs reads all four directories even when building only the library.
    "cranelift-isle-0.138.2": {
        f"isle_examples/{group}/{example}.isle"
        for group, examples in {
            "pass": ("bound_var", "construct_and_extract", "conversions", "conversions_extern", "let", "nodebug",
                     "prio_trie_bug", "recursion", "struct", "test2", "test3", "test4", "tutorial", "veri_spec"),
            "fail": ("bad_converters", "bound_var_type_mismatch", "converter_extractor_constructor", "error1",
                     "extra_parens", "impure_expression", "impure_rhs", "multi_internal_etor", "multi_prio",
                     "recursion_cycle", "recursion_direct"),
            "link": ("borrows", "convert_partial_borrows", "iflets", "multi_constructor", "multi_extractor", "test"),
            "run": ("iconst", "let_shadowing", "struct_test", "tuple_variants"),
        }.items() for example in examples
    },
    "cranelift-codegen-0.138.2": {
        "LICENSE", "src/prelude.isle", "src/prelude_lower.isle", "src/prelude_opt.isle",
        "src/isa/aarch64/inst_neon.isle", "src/isa/aarch64/lower_dynamic_neon.isle",
        *(f"src/opts/{name}.isle" for name in ("arithmetic", "bitops", "cprop", "extends", "icmp", "remat",
                                             "selects", "shifts", "skeleton", "spaceship", "spectre", "vector")),
        *(f"src/isa/{arch}/{name}.isle" for arch in ("x64", "aarch64", "pulley_shared")
          for name in ("inst", "lower")),
    },
    **dict.fromkeys(("wat-1.263.0", "wast-263.0.0", "wasm-encoder-0.263.0", "wasmparser-0.263.0",
                     "wasmprinter-0.263.0"),
                    frozenset({"LICENSE-APACHE", "LICENSE-Apache-2.0_WITH_LLVM-exception", "LICENSE-MIT"})),
}
VENDOR_CONFIG = """[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "rust-vendor"
"""


@contextmanager
def _checked_file(path: Path, digest: str):
    """Consume the same open file whose bytes and identity we verified."""
    if path.is_symlink() or not path.is_file() or not re.fullmatch("[a-f0-9]{64}", digest):
        raise ValueError("Expected a regular file and a trusted SHA-256")
    with path.open("rb") as stream:
        before = os.fstat(stream.fileno())
        if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
            raise ValueError(f"Input digest mismatch: {path.name}")
        stream.seek(0)
        yield stream
        after = os.fstat(stream.fileno())
        if (not os.path.samestat(before, path.lstat()) or before.st_size != after.st_size
                or before.st_mtime_ns != after.st_mtime_ns or before.st_ctime_ns != after.st_ctime_ns):
            raise ValueError(f"Input changed during verification: {path.name}")


def archive_files(path: Path | BinaryIO, destination: Path | None = None):
    """The release writer emits regular files only. Never extract links or overwrite files."""
    seen = set()
    reader = tarfile.open(fileobj=path, mode="r|gz") if hasattr(path, "read") else tarfile.open(path, "r|gz")
    with reader as archive:
        for item in archive:
            name = item.name
            parts = name.split("/")
            if (not item.isfile() or name.casefold() in seen or "\\" in name or ":" in name
                    or any(not p or p.endswith((" ", ".")) or
                           re.fullmatch(r"(?i)(aux|con|prn|nul|com[1-9]|lpt[1-9])(\..*)?", p) for p in parts)):
                raise RuntimeError(f"Unsafe or duplicate source entry: {name!r}")
            seen.add(name.casefold())
            with archive.extractfile(item) as stream:
                if destination is None:
                    yield name, stream
                    continue
                output = destination / name
                output.parent.mkdir(parents=True, exist_ok=True)
                with output.open("xb") as file:
                    shutil.copyfileobj(stream, file)
                if item.mode & 0o111:
                    output.chmod(0o755)
                with output.open("rb") as file:
                    yield name, file


def locked_crates(lock: bytes) -> dict:
    locked = {}
    for row in tomllib.loads(lock.decode("utf-8"))["package"]:
        if "source" not in row:
            continue  # Workspace and patched local crates belong to the Iris source archive.
        name = f"{row['name']}-{row['version']}"
        if (row["source"] != REGISTRY or name in locked
                or not re.fullmatch("[0-9a-f]{64}", row.get("checksum", ""))):
            raise RuntimeError(f"Unexpected registry source or checksum in Cargo.lock: {name}")
        locked[name] = row
    if not locked:
        raise RuntimeError("No locked registry dependencies in Cargo.lock")
    return locked


def _vendor_layout(lock: bytes) -> dict[str, str]:
    """Map verified archive names to their unique Cargo directory names."""
    crates = locked_crates(lock)
    names = {slug: slug for slug in crates}
    # gpui_platform_apple 0.3 generates its Metal header from ../gpui.
    # Without that sibling it invokes cargo metadata on its own Cargo.lock,
    # which requires packages and versions outside the application lock.
    if any(row["name"] == "gpui_platform_apple" for row in crates.values()):
        matches = [slug for slug, row in crates.items() if row["name"] == "gpui"]
        if len(matches) != 1 or not re.fullmatch(r"gpui-[a-zA-Z0-9.+-]+", matches[0]):
            raise ValueError("Expected exactly one locked gpui for the Apple build")
        names[matches[0]] = "gpui"
    return names


def configure_vendor(root: Path, lock: bytes) -> None:
    """Prepare a fresh private tree after Cargo vendoring or archive verification."""
    vendor = root / "rust-vendor"
    for slug, directory in _vendor_layout(lock).items():
        if slug == directory:
            continue
        source = vendor / slug
        target = vendor / directory
        if not (source / "src/gpui.rs").is_file() or os.path.lexists(target):
            raise ValueError("Missing or ambiguous vendored gpui source")
        source.rename(target)
    (root / ".cargo").mkdir()
    (root / ".cargo/config.toml").write_text(VENDOR_CONFIG, encoding="utf-8", newline="\n")


def verify_vendor_archive(path: Path | BinaryIO, lock: bytes, *, destination: Path | None = None) -> dict:
    """Bind complete versioned vendor directories to the independently verified application lock."""
    locked = locked_crates(lock)
    actual, expected, packages, manifests = {}, {}, {}, {}
    declared = {}
    for name, stream in archive_files(path, destination):
        base, _, relative = name.partition("/")
        if base not in locked or not relative:
            raise RuntimeError(f"Unexpected dependency outside Cargo.lock: {name}")
        if relative == ".cargo-checksum.json":
            record = parse_evidence_json(stream.read())
            if not isinstance(record, dict) or record.get("package") != locked[base]["checksum"]:
                raise RuntimeError(f"Archived vendored source checksum mismatch against Cargo.lock: {base}")
            files = record.get("files")
            if not isinstance(files, dict) or "Cargo.toml" not in files:
                raise RuntimeError(f"Missing Cargo.toml checksum: {base}")
            packages[base] = files
            expected.update({base + "/" + member: digest for member, digest in files.items()})
        elif relative == "Cargo.toml":
            contents = stream.read()
            cargo = tomllib.loads(contents.decode("utf-8"))
            manifest = cargo.get("package", {})
            if any(manifest.get(k) != locked[base][k] for k in ("name", "version")):
                raise RuntimeError(f"Vendored Cargo.toml differs from Cargo.lock: {base}")
            declared[base] = {name for name in (manifest.get("build"), cargo.get("lib", {}).get("path"))
                              if isinstance(name, str)}
            manifests[base] = dict(manifest, source=REGISTRY)
            actual[name] = hashlib.sha256(contents).hexdigest()
        else:
            actual[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    if missing := locked.keys() - packages.keys():
        raise RuntimeError(f"Missing Cargo.lock dependencies or checksums: {sorted(missing)[:5]}")
    if actual != expected:
        raise RuntimeError("Archived vendored source checksum mismatch")
    # The selected rusqlite bundled feature needs the amalgamation and generated
    # bindings even if a truncated vendor tree arrives with a rewritten files map.
    for base, files in packages.items():
        wasm_inputs = WASM_VENDOR_INPUTS.get(base, set())
        if missing := (declared[base] | wasm_inputs) - files.keys():
            raise RuntimeError(f"Missing vendored inputs for {base}: {sorted(missing)}")
        for name in wasm_inputs & WASM_NOTICE_DIGESTS.keys():
            if files[name] != WASM_NOTICE_DIGESTS[name]:
                raise RuntimeError(f"Unexpected upstream Wasm license digest: {base}/{name}")
        if locked[base]["name"] in ("libsqlite3-sys", "sqlite-wasm-rs"):
            needed = {"build.rs", "src/lib.rs", "sqlite3/sqlite3.c", "sqlite3/sqlite3.h"}
            if locked[base]["name"] == "libsqlite3-sys":
                needed.add("sqlite3/bindgen_bundled_version.rs")
            if missing := needed - files.keys():
                raise RuntimeError(f"Missing bundled SQLite inputs for {base}: {sorted(missing)}")
    return {base: (manifests[base], files) for base, files in packages.items()}


def verify_notices(raw, lock, vendor, application, notices):
    """Bind the ZIP's license inventory and actual bytes to the two source archives."""
    import package

    rows = parse_evidence_json(raw)
    if not isinstance(rows, list):
        raise ValueError("Invalid Rust license manifest")
    local = {}
    for item in tomllib.loads(lock.decode())["package"]:
        prefix = f"third_party/{item['name']}/"
        if "source" not in item and prefix + "Cargo.toml" in application:
            raw_manifest = (package.ROOT / prefix / "Cargo.toml").read_bytes()
            manifest = tomllib.loads(raw_manifest.decode("utf-8"))["package"]
            if (hashlib.sha256(raw_manifest).hexdigest() != application[prefix + "Cargo.toml"]
                    or any(manifest.get(k) != item[k] for k in ("name", "version"))):
                raise ValueError("Local dependency does not match the verified Iris source or Cargo.lock")
            local[f"{item['name']}-{item['version']}"] = manifest, {
                key.removeprefix(prefix): digest for key, digest in application.items() if key.startswith(prefix)}
    expected, seen = {}, set()
    fields = {"name", "version", "license", "license_file", "notice_basis", "notices"}
    for row in rows:
        if not isinstance(row, dict) or row.keys() != fields:
            raise ValueError("Invalid Rust license record")
        base = f"{row['name']}-{row['version']}"
        if base in seen or base not in vendor and base not in local:
            raise ValueError(f"Unexpected or duplicate Rust license entry: {base}")
        seen.add(base)
        manifest, files = vendor[base] if base in vendor else local[base]
        if (any(row[key] != manifest.get(key) for key in ("name", "version", "license"))
                or row["license_file"] != manifest.get("license-file")):
            raise ValueError(f"Rust license declaration mismatch: {base}")
        names = package.license_files(files)
        if row["license_file"]:
            names.add(Path(row["license_file"]).as_posix())
        basis = "upstream-files"
        wasm_member = package.requires_wasmtime_license(manifest)
        if base in vendor and (not names or wasm_member):
            shared = package._shared_workspace_license(manifest, (m for m, _ in vendor.values()))
            if shared:
                sibling, digest = shared
                if "LICENSE" in names or sibling not in vendor or vendor[sibling][1].get("LICENSE") != digest:
                    raise ValueError(f"Missing shared upstream license for {base}")
                names.add("LICENSE")
                files = {**files, "LICENSE": digest}
                if wasm_member:
                    names.add("Cargo.toml")
            elif row["name"] in package.METADATA_LICENSE_CRATES and row["license"]:
                names.add("Cargo.toml")
                basis = "published-SPDX-declaration"
        if not names or not names <= files.keys() or row["notice_basis"] != basis or row["notices"] != sorted(names):
            raise ValueError(f"Incorrect Rust license file list: {base}")
        for name in names:
            expected[f"{base}/{name}"] = files[name]
    if seen != vendor.keys() | local.keys() or notices != expected:
        raise ValueError("Rust license inventory differs from the source archives")


def source_tree_sha256(files):
    """Bind package-relative file names to bytes independently of tar order, mtimes and owner IDs."""
    data = json.dumps(files, sort_keys=True, ensure_ascii=True, separators=(",", ":")).encode("ascii")
    return hashlib.sha256(data).hexdigest()


def restore_sources(app, app_digest, rust, rust_digest, output, *, dev=None):
    """Only publish a restored tree once both archives pass. No Git or Cargo required."""
    from verify_payload import SOURCE_DIRECTORIES, required_inputs

    if output.is_symlink() or output.exists():
        raise ValueError("Use a fresh output directory")
    with tempfile.TemporaryDirectory(dir=output.parent) as directory:
        source = Path(directory) / "source"
        with _checked_file(app, app_digest) as iris_stream, _checked_file(rust, rust_digest) as rust_stream:
            names = {name: hashlib.file_digest(stream, "sha256").hexdigest() for name, stream in archive_files(iris_stream, source)}
            manifest = tomllib.loads((source / "Cargo.toml").read_text(encoding="utf-8"))
            required = required_inputs(manifest)
            roots = SOURCE_DIRECTORIES | set(manifest["workspace"]["members"])
            prefixes = tuple(root + "/" for root in roots)
            excluded = {".cargo", ".git", "rust-vendor", "target", "__pycache__", "node_modules", "iconconcepts"}
            for name in names:
                base = name.split("/")[0].casefold()
                if (base in ("out", "docs") or excluded.intersection(name.casefold().split("/"))
                        or name.endswith((".pyc", "/.DS_Store"))
                        or (name not in required and (base == "tests" or not name.startswith(prefixes)))):
                    raise ValueError(f"Unexpected build state or non-release file in Iris source: {name}")
            if missing := required - names.keys():
                raise ValueError(f"Missing required rebuild inputs: {sorted(missing)}")
            if dev is not None:
                toolchain = tomllib.loads((source / "rust-toolchain.toml").read_text(encoding="utf-8"))
                if (source_tree_sha256(names) != dev["source_tree_sha256"]
                        or manifest["workspace"]["package"]["version"] != dev["version"]
                        or toolchain["toolchain"]["channel"] != dev["toolchain"]):
                    raise ValueError("Next Dev source tree, workspace version or toolchain mismatch")
            lock = (source / "Cargo.lock").read_bytes()
            vendor = verify_vendor_archive(rust_stream, lock, destination=source / "rust-vendor")
        configure_vendor(source, lock)
        output.mkdir()
        source.rename(output / "source")
    print(f"Restored {len(names)} application files and {len(vendor)} locked registry packages")
    return lock


def _build_environment(output):
    if any((p / ".cargo" / filename).exists() for p in output.parents for filename in ("config.toml", "config")):
        raise ValueError("Refusing inherited Cargo configuration; use a clean parent directory")
    toolchain = tomllib.loads((output / "source/rust-toolchain.toml").read_text(encoding="utf-8"))
    version = toolchain["toolchain"]["channel"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Expected a pinned Rust toolchain")
    keep = {"PATH", "HOME", "USERPROFILE", "RUSTUP_HOME", "SYSTEMROOT", "WINDIR", "PATHEXT",
            "TMP", "TEMP", "TMPDIR", "DEVELOPER_DIR", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET",
            "LIB", "LIBPATH", "INCLUDE", "VCINSTALLDIR", "VCTOOLSINSTALLDIR", "WINDOWSSDKDIR",
            "PROGRAMFILES", "PROGRAMFILES(X86)", "COMSPEC", "SYSTEMDRIVE", "UNIVERSALCRTSDKDIR",
            "WINDOWSSDKVERSION", "VSINSTALLDIR", "VSCMD_ARG_TGT_ARCH", "VSCMD_ARG_HOST_ARCH"}
    env = {k: v for k, v in os.environ.items() if k.upper() in keep}
    (output / "cargo-home").mkdir()
    (output / "target").mkdir()
    env.update(CARGO_HOME=str(output / "cargo-home"), CARGO_TARGET_DIR=str(output / "target"),
               RUSTUP_AUTO_INSTALL="0", RUSTUP_TOOLCHAIN=version, CARGO_NET_OFFLINE="true",
               CARGO_INCREMENTAL="0", NoDefaultCurrentDirectoryInExePath="1")
    return env


def cargo_metadata(source, env, *options):
    # A successful Cargo invocation can still report lock waits and warnings
    # on stderr. Only stdout belongs to the resolution document.
    command = ["cargo", "metadata", "--offline", "--locked", "--format-version", "1", *options]
    data = subprocess.run(command, check=True, cwd=source, env=env, stdout=subprocess.PIPE)
    return parse_evidence_json(data.stdout)


def verify_metadata(source, lock, env):
    for tool in ("cargo", "rustc"):
        version = subprocess.run([tool, "--version"], check=True, cwd=source, env=env,
                                 stdout=subprocess.PIPE, text=True, encoding="utf-8").stdout
        if version.split()[:2] != [tool, env["RUSTUP_TOOLCHAIN"]]:
            raise ValueError(f"Installed {tool} does not match rust-toolchain.toml")
    graph = cargo_metadata(source, env, "--all-features")
    if not graph.get("resolve") or Path(graph["workspace_root"]).resolve() != source:
        raise ValueError("Expected a complete Cargo resolution in the restored workspace")
    root = tomllib.loads((source / "Cargo.toml").read_text(encoding="utf-8"))
    expected = {source / m / "Cargo.toml" for m in root["workspace"]["members"]}
    patches = {source / spec["path"] / "Cargo.toml" for group in root.get("patch", {}).values()
               for spec in group.values() if isinstance(spec, dict) and "path" in spec}
    local = {(row["name"], row["version"]) for row in tomllib.loads(lock.decode())["package"]
             if "source" not in row}
    ids = {p["id"] for p in graph["packages"]}
    nodes = graph["resolve"]["nodes"]
    if (len(ids) != len(graph["packages"]) or len(nodes) != len(ids) or {n["id"] for n in nodes} != ids
            or not set(graph["workspace_members"]) <= ids):
        raise ValueError("Incomplete or duplicate Cargo resolution nodes")
    layout = _vendor_layout(lock)
    members, registry, resolved, local_paths = set(), set(), set(), set()
    for crate in graph["packages"]:
        manifest = Path(crate["manifest_path"]).resolve(strict=True)
        if crate["source"] is None:
            resolved.add((crate["name"], crate["version"]))
            if crate["id"] in graph["workspace_members"]:
                members.add(manifest)
            elif not manifest.is_relative_to(source / "third_party"):
                raise ValueError("Unexpected local package outside restored third_party")
            else:
                local_paths.add(manifest)
        else:
            slug = f"{crate['name']}-{crate['version']}"
            if (crate["source"] != REGISTRY or slug in registry or slug not in layout
                    or manifest != source / "rust-vendor" / layout[slug] / "Cargo.toml"):
                raise ValueError(f"Unexpected package outside restored vendor directory: {slug}")
            registry.add(slug)
    if (registry != layout.keys() or members != expected or local_paths != patches
            or len(graph["workspace_members"]) != len(expected) or resolved != local
            or (source / "Cargo.lock").read_bytes() != lock):
        raise ValueError("Resolved Cargo metadata differs from the restored workspace or lock")
    print(f"Resolved {len(members)} workspace members and {len(registry)} local registry packages offline")
    return graph["packages"]


def remap_dev_paths(source, packages, env):
    """Keep file!() and generated source locations identical across Dev builds."""
    paths = {source: "/iris", Path(env["CARGO_TARGET_DIR"]): "/iris/target"}
    for crate in packages:
        if crate["source"] is None:
            continue
        folder = Path(crate["manifest_path"]).parent
        paths[folder.parent] = "/cargo/deps"
        # A vendored directory may have a different name from its registry
        # source, e.g. the gpui sibling required by the Apple shader builder.
        slug = f"{crate['name']}-{crate['version']}"
        if folder.name != slug:
            paths[folder] = f"/cargo/deps/{slug}"
    # rustc takes the last matching prefix. Keep the target linker options
    # as separate arguments even when build directories contain spaces.
    flags = env.pop("RUSTFLAGS", "").split()
    for path in sorted(paths, key=lambda p: (len(p.parts), str(p))):
        for prefix in dict.fromkeys((str(path), path.as_posix())):
            if "\x1f" in prefix:
                raise ValueError("Invalid separator in build path")
            flags.append(f"--remap-path-prefix={prefix}={paths[path]}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)


def _verify_linux_sdk_inputs(sdk: Path, target: str, manifest: dict) -> None:
    import package

    if not isinstance(manifest, dict) or manifest.get("schema") != 1 or manifest.get("target") != target:
        raise RuntimeError(f"Wrong build-manifest schema or target for {target}")
    prefix = sdk / "prefix"
    package.verify_sdk_inputs(prefix, manifest)
    actual_files = {}
    for entry in prefix.rglob("*"):
        if entry.is_symlink() and not entry.is_file():
            raise RuntimeError(f"Invalid archive link: {entry.name}")
        if entry.is_file():
            actual_files[entry.relative_to(prefix).as_posix()] = package.sha(entry)
    if actual_files != manifest.get("files") or "include/mpv/client.h" not in actual_files:
        raise RuntimeError(f"Candidate SDK files differ from the build-manifest or are incomplete for {target}")
    libraries = sorted(
        p for p in prefix.glob("lib/libmpv.so*")
        if p.is_file() and not p.is_symlink()
    )
    if len(libraries) != 1:
        raise RuntimeError(f"Expected one libmpv shared library for {target}")
    # Inspect the ELF64 little-endian x86_64 header without loading candidate code.
    with libraries[0].open("rb") as library:
        header = library.read(20)
    if len(header) < 20 or header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\x3e\x00":
        raise RuntimeError(f"Wrong libmpv architecture for {target}")


def checked_sdk(source, target, sdk, digest):
    """Verify the complete build SDK before either native packaging or a cold rebuild."""
    import package

    compliance = sdk / "compliance"
    path = compliance / "build-manifest.json"
    media = source / "scripts/release/sources.lock.json"
    if (compliance.is_symlink() or (compliance / media.name).is_symlink()
            or (compliance / media.name).read_bytes() != media.read_bytes()):
        raise ValueError("SDK source lock mismatch")
    prefix = sdk / "prefix"
    if prefix.is_symlink() or any(p.is_symlink() and not p.resolve().is_relative_to(prefix)
                                  for p in prefix.rglob("*")):
        raise ValueError("SDK link escapes its prefix")
    with _checked_file(path, digest) as stream:
        manifest = parse_evidence_json(stream.read())
        package.media_source(compliance, manifest, lock_path=media)
        if target in LINUX_RUST_TARGETS:
            _verify_linux_sdk_inputs(sdk, target, manifest)
        else:
            # The SDK consumer verifies the exact target sources, licenses, files and native architecture.
            recipe = runpy.run_path(str(Path(__file__).with_name("fetch-media-sdk.py")))
            recipe["_verify_build_inputs"](sdk, target)
        return manifest


def build_unsigned(source, lock, env, target, sdk=None, digest=None, *, dev=None, packages=()):
    import package

    if target not in RUST_TARGETS:
        raise ValueError(f"Unsupported rebuild target: {target}")
    windows = target == "windows-x86_64"
    linux = target in LINUX_RUST_TARGETS
    expected_platform = "win32" if windows else ("linux" if linux else "darwin")
    if sys.platform != expected_platform:
        raise ValueError("Rebuild on the target operating system")
    if (sdk is None) != (digest is None):
        raise ValueError("--sdk and --sdk-manifest-sha256 must be supplied together")
    if not linux and sdk is None:
        raise ValueError("--build requires --sdk and --sdk-manifest-sha256 for this target")
    prefix = None
    if sdk is not None:
        checked_sdk(source, target, sdk, digest)
        prefix = sdk / "prefix"
    triple = RUST_TARGETS[target]
    native, binding = False, None
    if dev is not None:
        rustc = subprocess.run(["rustc", "-vV"], cwd=source, env=env, check=True,
                               stdout=subprocess.PIPE, text=True, encoding="utf-8").stdout
        if f"host: {dev['rust_host']}" not in rustc.splitlines():
            raise ValueError("Use the original Next Dev host architecture")
        native = dev["rust_host"] == triple
        binding = f"{dev['build']}:{dev['commit']}"
    command = package.release_build_command(triple, prefix, env, native=native, next_dev=binding)
    if dev is not None:
        remap_dev_paths(source, packages, env)
    subprocess.run([*command, "--offline"], check=True, cwd=source, env=env)
    if (source / "Cargo.lock").read_bytes() != lock:
        raise ValueError("Cargo.lock changed during rebuild")
    output = Path(env["CARGO_TARGET_DIR"])
    folder = (output if native else output / triple) / "release"
    names = ["iris.exe", "iris-pdf-worker.exe"] if windows else ["iris", "iris-pdf-worker"]
    if windows and dev is None:
        names.append("iris-updater.exe")
    actual = {}
    for name in names:
        path = folder / name
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            raise ValueError(f"Missing unsigned build output: {name}")
        actual[name] = package.sha(path)
        print(f"{actual[name]}  {name}")
    if dev is not None and dev["unsigned"] != actual:
        raise ValueError("Next Dev unsigned binary mismatch; investigate the two build environments")


def _dev_receipt(args):
    """Only compare a separately pinned local test build. This grants no release authority."""
    with _checked_file(args.dev_build, args.dev_build_sha256) as stream:
        raw = stream.read((1 << 20) + 1)
        if len(raw) > 1 << 20:
            raise ValueError("Oversized Next Dev build record")
        row = parse_evidence_json(raw)
    names = {"iris.exe", "iris-pdf-worker.exe"} if args.target == "windows-x86_64" else {"iris", "iris-pdf-worker"}
    hosts = set(MACOS_RUST_TARGETS.values()) if args.target in MACOS_RUST_TARGETS else {RUST_TARGETS[args.target]}

    def hex_string(value, width):
        return isinstance(value, str) and re.fullmatch(f"[0-9a-f]{{{width}}}", value)

    if (not isinstance(row, dict) or type(row.get("schema")) is not int or row["schema"] != 1
            or row.get("stage") != "offline-unsigned" or row.get("release_eligible") is not False
            or row.get("channel") != "dev" or row.get("target") != args.target
            or not isinstance(row.get("rust_host"), str) or row["rust_host"] not in hosts
            or not isinstance(row.get("toolchain"), str) or not isinstance(row.get("version"), str)
            or not re.fullmatch(r"0\.0\.(0|[1-9][0-9]{0,4})", row["version"]) or int(row["version"][4:]) > 65535
            or not hex_string(row.get("commit"), 40) or row["commit"] == "0" * 40
            or type(row.get("build")) is not int or not 1 <= row["build"] <= 65535
            or "sdk_manifest_sha256" not in row or row["sdk_manifest_sha256"] != args.sdk_manifest_sha256
            or not hex_string(row.get("source_tree_sha256"), 64)
            or not isinstance(row.get("unsigned"), dict) or row["unsigned"].keys() != names
            or not all(hex_string(value, 64) for value in row["unsigned"].values())):
        raise ValueError("Invalid or mismatched Next Dev build record")
    return row


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for kind in ("iris", "rust"):
        parser.add_argument(f"--{kind}-source", type=Path, required=True)
        parser.add_argument(f"--{kind}-sha256", required=True)
    parser.add_argument("--output", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--metadata", action="store_true", help="Also resolve all locked packages offline")
    mode.add_argument("--build", action="store_true", help="Resolve and compile unsigned desktop binaries offline")
    parser.add_argument("--sdk", type=Path)
    parser.add_argument("--sdk-manifest-sha256")
    parser.add_argument("--dev-build", type=Path, help="Compare the offline build with a Next dev-build.json receipt")
    parser.add_argument("--dev-build-sha256", help="Independent SHA-256 of dev-build.json")
    parser.add_argument("--target", choices=RUST_TARGETS)
    args = parser.parse_args(argv)
    if not args.build:
        if any(v is not None for v in (args.target, args.sdk, args.sdk_manifest_sha256)):
            parser.error("--target, --sdk and --sdk-manifest-sha256 require --build")
    elif args.target is None:
        parser.error("--build requires --target")
    elif args.target in LINUX_RUST_TARGETS:
        if (args.sdk is None) != (args.sdk_manifest_sha256 is None):
            parser.error("--sdk and --sdk-manifest-sha256 must be supplied together")
    elif args.sdk is None or args.sdk_manifest_sha256 is None:
        parser.error("--build requires --sdk, --sdk-manifest-sha256 and --target together")
    dev = None
    if args.dev_build is not None or args.dev_build_sha256 is not None:
        if not args.build or not args.dev_build or not args.dev_build_sha256:
            parser.error("--dev-build and --dev-build-sha256 require --build and each other")
        dev = _dev_receipt(args)
    output = args.output.parent.resolve() / args.output.name
    lock = restore_sources(args.iris_source, args.iris_sha256, args.rust_source, args.rust_sha256, output, dev=dev)
    if args.metadata or args.build:
        env = _build_environment(output)
        packages = verify_metadata(output / "source", lock, env)
        if args.build:
            sdk = args.sdk.resolve() if args.sdk is not None else None
            build_unsigned(output / "source", lock, env, args.target, sdk, args.sdk_manifest_sha256,
                           dev=dev, packages=packages)


if __name__ == "__main__":
    main()
