#!/usr/bin/env python3
"""Build Iris against the verified media SDK, or package a local Next Dev test build.

--next-dev --commit SHA --build N --target TARGET builds offline without release
credentials. Windows and macOS require --sdk and --sdk-manifest-sha256. Windows
always produces a ZIP and optionally an Inno installer (--windows-setup).
Linux uses system libmpv and exports a manual AppDir archive. Only a separately
pinned Type 2 runtime enables AppImage creation. These files cannot be released.

Use --mode local for distributions without Developer ID or Authenticode.
Only macOS --resume --package-only may use a local Keychain continuity identity.
For a signed release, run
--prepare-only before provisioning signing credentials (optionally reusing
Rust source artifacts from --prepare-rust-only via --reuse-rust, and deferring
media runtime verification on cross-architecture compile hosts via
--defer-media-verify). Run --resume --verify-media-only on the native target
host before provisioning credentials when media verification was deferred, then
run --resume --package-only with the same inputs after provisioning credentials.
Windows requires MSVC, the Windows SDK, and Inno Setup 6 (ISCC in PATH).
Signing prefers PowerShell 7 and falls back to inbox Windows PowerShell.
macOS bundles resolve relocated SDK dylibs through the verified manifest.
Rust compliance requires cargo-deny 0.22.0 and the workspace Cargo.lock.
Use --prepare-iris-only --commit <full SHA> to export just the verified
application source from a clean checkout, without Cargo or an SDK.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
import gzip
import hashlib
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import plistlib
import posixpath
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
os.environ.setdefault("NoDefaultCurrentDirectoryInExePath", "1")
sys.path[:0] = [str(Path(__file__).resolve().parent), str(ROOT / "scripts")]
import macos_identity
import next_install as install
import thumbnails
from next_install_layout import windows_imports, windows_system_library
from package_manifest import (
    AD_HOC_SIGNING,
    CONTINUITY_SIGNING,
    LINUX_RUST_TARGETS,
    MACOS_RUST_TARGETS,
    RUST_TARGETS,
)
from plugin_runtime import verify_runtime_receipt
from rebuild import (
    VENDOR_CONFIG, WASMTIME_LICENSE_SHA256, cargo_metadata, checked_sdk, remap_dev_paths, source_tree_sha256,
    verify_notices, verify_vendor_archive,
)
from run_evidence import COMMIT, source_state
from importlib.util import spec_from_file_location, module_from_spec
_spec = spec_from_file_location("media_recipe", Path(__file__).with_name("build-media.py"))
_media = module_from_spec(_spec)
_spec.loader.exec_module(_media)
run = _media.run

SIGNING_ENV = ("IRIS_WINDOWS_PFX", "IRIS_WINDOWS_PFX_PASSWORD", "IRIS_TIMESTAMP_URL",
               "IRIS_MAC_SIGN_IDENTITY", "IRIS_NOTARY_PROFILE", "IRIS_NOTARY_KEYCHAIN",
               *macos_identity.ENV_NAMES)
DMG_CREATE_RETRY_DELAYS = (2.0, 5.0, 10.0)


def _build_macos_dmg(app: Path, dmg_path: Path, work: Path, run_cmd):
    """Copy the app into the drag-to-install template (see dmg_layout.py) and compress it."""
    writable, mount = work / "writable.dmg", work / "mount"
    mount.mkdir()
    run_cmd(["hdiutil", "convert", ROOT / "Resources/dmg/template.dmg", "-format", "UDRW", "-o", writable])
    run_cmd(["hdiutil", "attach", "-nobrowse", "-noautoopen", "-mountpoint", mount, writable])
    try:
        run_cmd(["ditto", app, mount / "Iris.app"])
    finally:
        run_cmd(["hdiutil", "detach", mount])
    run_cmd(["hdiutil", "convert", writable, "-format", "UDZO", "-o", dmg_path])


def create_macos_dmg(app: Path, dmg_path: Path, *, runner=None, sleeper=None):
    """Create the installer .dmg, retrying transient macOS Spotlight/diskimages 'Resource busy' errors."""
    exec_run = run if runner is None else runner
    sleep_fn = time.sleep if sleeper is None else sleeper
    attempts = len(DMG_CREATE_RETRY_DELAYS) + 1
    for attempt in range(1, attempts + 1):
        work = Path(tempfile.mkdtemp(prefix="iris-dmg-"))
        mount = work / "mount"
        try:
            _build_macos_dmg(app, dmg_path, work, exec_run)
            return
        except subprocess.CalledProcessError as err:
            output = f"{err.output or ''}\n{err.stderr or ''}".lower()
            is_busy = "resource busy" in output or "temporarily unavailable" in output
            if not is_busy or attempt >= attempts:
                raise
            dmg_path.unlink(missing_ok=True)
            delay = DMG_CREATE_RETRY_DELAYS[attempt - 1]
            print(
                f"hdiutil hit transient busy error (attempt {attempt}/{attempts}); retrying in {delay:.0f}s",
                file=sys.stderr,
                flush=True,
            )
            sleep_fn(delay)
        finally:
            if mount.is_mount():
                subprocess.run(["hdiutil", "detach", "-force", mount], check=False)
            # Never delete through a volume that refused to detach.
            if not mount.is_mount():
                shutil.rmtree(work)

# Crates verified to ship an SPDX declaration in Cargo.toml without a standalone
# notice file. Match by crate name and resolve locked versions from Cargo.lock
# rather than hardcoding brittle crate versions.
METADATA_LICENSE_CRATES = frozenset("""
accesskit accesskit_atspi_common accesskit_consumer accesskit_macos
accesskit_unix accesskit_windows block block2
cranelift-assembler-x64 cranelift-assembler-x64-meta cranelift-bitset
cranelift-isle cranelift-srcgen dispatch2 dwrote gl_generator harfrust
jni-sys-macros khronos_api lyon_geom lyon_path mac-notification-sys
malloc_buf ndk-sys objc-sys objc2 objc2-app-kit objc2-core-data
objc2-core-foundation objc2-core-graphics objc2-core-image objc2-core-text
objc2-core-video objc2-encode objc2-foundation objc2-io-surface objc2-metal objc2-quartz-core
objc2-security objc2-uniform-type-identifiers objc2-user-notifications
pathfinder_geometry pathfinder_simd profiling profiling-procmacros
pulley-interpreter pulley-macros r-efi seahash simd_helpers spirv svg_fmt taffy
wasmtime-internal-component-util wasmtime-internal-core
wasmtime-internal-jit-debug wasmtime-internal-jit-icache-coherence
wasmtime-internal-versioned-export-macros winapi-i686-pc-windows-gnu
winapi-x86_64-pc-windows-gnu zed-xim-ctext zed-xim-parser zune-inflate
""".split())

# alloc-stdlib 0.2.4 omits the workspace license from its published subdirectory.
# Its locked sibling ships this exact file from the repository root:
# https://github.com/dropbox/rust-alloc-no-stdlib/blob/ae42d22078b98549e987d2f03d12df7b984fde47/LICENSE
ALLOC_STDLIB_LICENSE_SHA256 = "c0c56f26d9c051cac4d200c34c84e7ae9aaa853e01a982a1df08b09931e518ae"

# rsqlite-vfs 0.2.0 inherits its workspace MIT license but omits the file.
# sqlite-wasm-rs 0.6.3 lists crates/rsqlite-vfs in Cargo.toml.orig and
# pins this exact published member in Cargo.lock. Its root LICENSE is:
# https://github.com/Spxg/sqlite-wasm-rs/blob/8511f047f18a7dd2543a644cd710268396e7e0bb/LICENSE
RSQLITE_VFS_LICENSE_SHA256 = "e1c1975c3474cce31722836f101a40ffaf1cc784e4d2f38ce3e77b9712934e78"

# These exact members and wasmtime 51.0.2 were published from commit
# 64d947f7a7e9d4f7e57514242653738f63d19dce. The sibling's Cargo.lock
# pins all twelve package checksums. Keep their SPDX declarations and
# include the same revision's complete Apache license with LLVM exception.
WASMTIME_LICENSE_MEMBERS = {
    **dict.fromkeys(("cranelift-assembler-x64", "cranelift-assembler-x64-meta", "cranelift-bitset",
                     "cranelift-isle", "cranelift-srcgen"), "0.138.2"),
    **dict.fromkeys(("pulley-interpreter", "pulley-macros", "wasmtime-internal-component-util",
                     "wasmtime-internal-core", "wasmtime-internal-jit-debug",
                     "wasmtime-internal-jit-icache-coherence", "wasmtime-internal-versioned-export-macros"),
                    "51.0.2"),
}


def requires_wasmtime_license(package):
    return WASMTIME_LICENSE_MEMBERS.get(package["name"]) == package["version"]


def _shared_workspace_license(package, packages):
    identity = (package["name"], package["version"], package["license"])
    if requires_wasmtime_license(package):
        repository = "https://github.com/bytecodealliance/wasmtime"
        expected = {
            "cranelift-assembler-x64": None, "cranelift-assembler-x64-meta": None,
            "wasmtime-internal-core": None,
            "cranelift-isle": repository + "/tree/main/cranelift/isle",
            "pulley-interpreter": repository + "/tree/main/pulley",
            "pulley-macros": repository + "/tree/main/pulley/macros",
        }.get(package["name"], repository)
        if (package["license"] != "Apache-2.0 WITH LLVM-exception"
                or package["source"] != "registry+https://github.com/rust-lang/crates.io-index"
                or package.get("repository") != expected
                or not any(p["name"] == "wasmtime" and p["version"] == "51.0.2"
                           and p.get("repository") == repository
                           and all(p.get(k) == package[k] for k in ("license", "source"))
                           for p in packages)):
            raise RuntimeError("Wasmtime workspace license requires the matching locked upstream release")
        return "wasmtime-51.0.2", WASMTIME_LICENSE_SHA256
    if identity == ("alloc-stdlib", "0.2.4", "BSD-3-Clause"):
        return "alloc-no-stdlib-2.0.4", ALLOC_STDLIB_LICENSE_SHA256
    if (identity == ("rsqlite-vfs", "0.2.0", "MIT")
            and package["source"] == "registry+https://github.com/rust-lang/crates.io-index"
            and package.get("repository") == "https://github.com/Spxg/sqlite-wasm-rs"
            and any(p["name"] == "sqlite-wasm-rs" and p["version"] == "0.6.3"
                    and all(p.get(k) == package[k] for k in ("license", "source", "repository"))
                    for p in packages)):
        return "sqlite-wasm-rs-0.6.3", RSQLITE_VFS_LICENSE_SHA256
    return None


def resolve_metadata_licenses(lock_path=None):
    lock = ROOT / "Cargo.lock" if lock_path is None else Path(lock_path)
    with lock.open("rb") as file:
        packages = tomllib.load(file).get("package", [])
    return frozenset(
        f"{pkg['name']}@{pkg['version']}"
        for pkg in packages
        if pkg.get("name") in METADATA_LICENSE_CRATES and pkg.get("version")
    )


def sha(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def _hash_workers(count):
    return min(8, count, max(1, os.cpu_count() or 4))


def _hash_files(paths):
    if len(paths) < 16:
        return {p: sha(p) for p in paths}
    with ThreadPoolExecutor(max_workers=_hash_workers(len(paths))) as pool:
        return dict(zip(paths, pool.map(sha, paths)))


def source_archive(source, destination, epoch):
    """Create a deterministic gzipped tarball of `source` (faster level-6 deflate, identical tar metadata)."""
    def normalize(info):
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = epoch
        return info
    with destination.open("wb") as raw, gzip.GzipFile(
        filename="", mode="wb", fileobj=raw, compresslevel=6, mtime=epoch
    ) as gz:
        with tarfile.open(fileobj=gz, mode="w") as tar:
            for item in sorted(source.rglob("*")):
                if item.is_file() or item.is_symlink():
                    tar.add(item, arcname=str(item.relative_to(source)), recursive=False, filter=normalize)


def _workspace_member_dirs():
    manifest = ROOT / "Cargo.toml"
    if not manifest.is_file():
        return []
    with manifest.open("rb") as file:
        workspace = tomllib.load(file).get("workspace", {})
    root_resolved = ROOT.resolve()
    dirs = []
    for member in workspace.get("members", []):
        if not isinstance(member, str) or not member:
            continue
        if any(ch in member for ch in "*?["):
            candidates = sorted(p for p in ROOT.glob(member) if p.is_dir() and (p / "Cargo.toml").is_file())
        else:
            candidate = ROOT / member
            if not candidate.is_dir():
                raise RuntimeError(f"Workspace member directory missing: {member}")
            candidates = [candidate]
        for candidate in candidates:
            resolved = candidate.resolve()
            if not candidate.is_relative_to(ROOT) or not resolved.is_relative_to(root_resolved):
                raise RuntimeError(f"Workspace member escapes repository root: {member}")
            rel = candidate.relative_to(ROOT).as_posix()
            if root_resolved / rel != resolved:
                raise RuntimeError(f"Workspace member redirects source collection: {member}")
            if rel != "." and rel not in dirs:
                dirs.append(rel)
    return dirs


_SKIP_APP_DIRS = frozenset({"__pycache__", "IconConcepts", "target", ".git", "node_modules"})


def _source_files(base):
    for dirpath, dirnames, filenames in os.walk(base, followlinks=False):
        dirnames[:] = [
            d for d in dirnames
            if d not in _SKIP_APP_DIRS and not os.path.islink(os.path.join(dirpath, d))
        ]
        for fname in filenames:
            if fname in (".DS_Store", ".git") or fname.endswith(".pyc"):
                continue
            p = Path(dirpath) / fname
            if not p.is_symlink() and p.is_file():
                yield p


def _application_input_paths():
    files = {
        ROOT / name
        for name in (
            "Cargo.toml",
            "Cargo.lock",
            "deny.toml",
            "rust-toolchain.toml",
            "LICENSE-MIT",
            "CHANGELOG.md",
            "examples/registry.json",
            # Host discovery and the example packer read manifests and
            # assets at runtime. Cargo members are included below.
            *(f"examples/plugins/{name}/plugin.json" for name in (
                "amber-dial", "cinema-ui", "daylight-studio", "deep-cinema", "nordic-glass",
                "playback-desk", "pot-studio", "reading-layout", "skyline", "slate-minimal",
            )),
            *(f"examples/plugins/{name}/assets/{asset}"
              for name in ("amber-dial", "deep-cinema", "playback-desk")
              for asset in ("locales/en.json", "locales/zh-Hans.json", "play.svg")),
            *(f"examples/plugins/amber-dial/assets/{asset}"
              for asset in ("disc-grooves.svg", "locales/ja.json", "lyrics.json", "player.json")),
            "examples/plugins/deep-cinema/assets/cinema.json",
            "examples/plugins/playback-desk/assets/desk.json",
            "examples/plugins/playback-desk/assets/notes.json",
            "examples/plugins/reading-layout/assets/main.json",
            "examples/plugins/skyline/assets/skyline.json",
            "tests/fixtures/preview/README.md",
            "tests/fixtures/preview/generate.py",
            "tests/fixtures/preview/plain.jxl",
            "tests/fixtures/preview/alpha.jxl",
            "tests/fixtures/preview/right.dng",
            *(f"tests/fixtures/learning/{guest}/{name}"
              for guest in ("document-viewer", "highlights", "culling", "notebook")
              for name in ("Cargo.toml", "Cargo.lock", "plugin.json", "src/lib.rs")),
            *(f"tests/fixtures/learning/{guest}/src/tests.rs"
              for guest in ("document-viewer", "highlights", "culling")),
            "tests/fixtures/sdk/replay.rs",
            "tests/fixtures/sdk/reviewed.sha256",
            "tests/fixtures/sdk/0.0.3/plugin.json",
            "tests/fixtures/sdk/0.0.9/plugin.json",
            "tests/fixtures/sdk/0.0.9/commands.json",
            "tests/fixtures/sdk/0.0.9/settled.json",
            "tests/fixtures/sdk/0.0.9/optional.json",
            "tests/fixtures/sdk/0.0.9/bindings.rs",
            "tests/fixtures/sdk/0.0.9/bindings.d.ts",
            "tests/fixtures/sdk/0.0.10/plugin.json",
            "tests/fixtures/sdk/0.0.10/viewer_input.json",
            "tests/fixtures/sdk/0.0.10/viewer_read.json",
            "tests/fixtures/sdk/0.0.10/viewer_display.json",
            "tests/fixtures/sdk/0.0.10/bindings.rs",
            "tests/fixtures/sdk/0.0.10/bindings.d.ts",
            "tests/probes/photo_tiles/panorama.rs",
            "tests/probes/sync_group/camera-a.mkv", "tests/probes/sync_group/camera-b.mkv",
            "tests/probes/sync_group/arm.c3d", "tests/probes/sync_group/generate.py",
            "tests/probes/feed/player.rs", "tests/probes/webdav_viewer/source.rs",
            "tests/probes/pdf_component/fixture.rs",
            "tests/probes/media/timeline.mkv",
            "tests/probes/media/generate.py",
            "tests/probes/plugin_ui/command.js",
            "tests/probes/plugin_ui/panel.jsx",
            "tests/probes/plugin_ui/plugin.json",
            "scripts/build-official-plugins.py",
            "scripts/build-example-plugins.py",
            "scripts/official_packages.py",
            "scripts/official_source.py",
            "scripts/check-windows-installer.py",
            "scripts/test_next_install.py",
            "scripts/iris-plugin.py",
            "scripts/legacy_snapshot.py",
            "scripts/docs_baseline.py",
            "scripts/run_evidence.py",
            "scripts/iris_tasks.py",
            "scripts/fixtures/iris-next-baseline.json",
            "scripts/fixtures/iris-legacy-release.json",
        )
        if (ROOT / name).is_file() and (ROOT / name).resolve() == ROOT.resolve() / name
    }
    # cargo vendor omits path dependencies. Keep their original paths so
    # [patch.crates-io] still resolves in the extracted application archive.
    directories = [
        "crates", "Resources", "scripts/release", "third_party", "examples/plugins/shared",
        "apps", "build", "contracts", "sdk", "tools", "plugins/bundled",
    ]
    members = _workspace_member_dirs()
    if "crates/iris-plugin-host" in members:
        # Some targets in the frozen official workspace may cease to be
        # members of the application workspace. Keep their pinned inputs.
        from official_source import required_paths
        files.update(ROOT / name for name in required_paths()
                     if (ROOT / name).is_file() and (ROOT / name).resolve() == ROOT.resolve() / name)
    for member_dir in members:
        if not any(member_dir == existing or member_dir.startswith(existing + "/") for existing in directories):
            directories.append(member_dir)
    for directory in directories:
        # Check each component on disk, including on case-insensitive volumes.
        base = ROOT
        for part in Path(directory).parts:
            if any(p.name.casefold() == part.casefold() and p.name != part for p in base.iterdir()):
                raise RuntimeError(f"Use the canonical {directory}/ source directory")
            base /= part
            if base.is_symlink() or not base.is_dir():
                break
        else:
            files.update(_source_files(base))
    return sorted(files)


def application_inputs():
    paths = _application_input_paths()
    digests = _hash_files(paths)
    return {p.relative_to(ROOT).as_posix(): digests[p] for p in paths}


def save_checkpoint(path, state):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8", newline="\n")
    temporary.replace(path)


def imports_pe(path):
    """Read PE32+ imports using only ranges backed by file data."""
    with path.open("rb") as source:
        return windows_imports(source, path)


def windows_dependencies(executable, prefix, manifest, destination, *, debug_executable=False, standalone_executables=()):
    available = {p.name.lower(): p for p in prefix.rglob("*.dll")}
    queue = [executable]
    seen = set()
    graph = {}
    while queue:
        binary = queue.pop()
        if binary.name.lower() in seen:
            continue
        seen.add(binary.name.lower())
        deps = imports_pe(binary)
        graph[binary.name] = deps
        for dep in deps:
            key = dep.lower()
            if key in available:
                source = available[key]
                relative = source.relative_to(prefix).as_posix()
                if manifest["files"].get(relative) != sha(source):
                    raise RuntimeError("Unverified media DLL: " + str(source))
                target = destination / source.name
                if not target.exists():
                    shutil.copy2(source, target)
                queue.append(target)
            elif debug_executable and binary == executable and key == "vcruntime140.dll":
                # Only the CI debug host links the dynamic CRT. Packages use +crt-static.
                continue
            elif not windows_system_library(key):
                raise RuntimeError(f"Unapproved external DLL {dep} imported by {binary}; refusing host fallback")
    for standalone in standalone_executables:
        standalone = Path(standalone)
        if standalone.name.lower() in seen:
            continue
        seen.add(standalone.name.lower())
        deps = imports_pe(standalone)
        graph[standalone.name] = deps
        for dep in deps:
            key = dep.lower()
            if key in available:
                raise RuntimeError(
                    f"Standalone helper {standalone} must not import media SDK DLL {dep}"
                )
            if debug_executable and key == "vcruntime140.dll":
                continue
            if not windows_system_library(key):
                raise RuntimeError(
                    f"Unapproved external DLL {dep} imported by {standalone}; refusing host fallback"
                )
    return graph


def _mac_sdk_dylibs(prefix, files, arch):
    """Index pinned paths and install IDs without consulting import paths on disk."""
    paths, identities = {}, {}
    origins = set()
    by_id, by_name = {}, {}
    for name, digest in files.items():
        relative = PurePosixPath(name)
        if relative.suffix != ".dylib":
            continue
        if relative.is_absolute() or ".." in relative.parts:
            raise RuntimeError(f"Invalid SDK dylib path: {name}")
        source = (prefix / name).resolve(strict=True)
        if not source.is_relative_to(prefix) or files.get(source.relative_to(prefix).as_posix()) != digest:
            raise RuntimeError(f"Unverified media dylib: {prefix / name}")
        if source not in identities:
            if not source.is_file() or sha(source) != digest:
                raise RuntimeError(f"Unverified media dylib: {source}")
            output = run(["otool", "-arch", arch, "-D", source]).splitlines()[1:]
            if len(output) != 1 or not output[0].strip():
                raise RuntimeError(f"Missing dylib install ID: {source}")
            identity = output[0].strip()
            identities[source] = identity
            by_id.setdefault(identity, set()).add(source)
        paths[relative] = source
        by_name.setdefault(relative.name, set()).add(source)
        identity_path = PurePosixPath(identities[source])
        # An ID ending in a known path in this SDK identifies its original prefix.
        # This also lets other absolute imports name pinned aliases under that prefix.
        if identity_path.is_absolute() and identity_path.parts[-len(relative.parts):] == relative.parts:
            origin = identity_path.parents[len(relative.parts) - 1]
            if origin != PurePosixPath("/"):
                origins.add(origin)
    return paths, by_id, by_name, origins, identities


def mac_dependencies(executable, prefix, manifest, frameworks, arch, root_source=None, standalone_executables=()):
    paths, by_id, by_name, origins, identities = _mac_sdk_dylibs(prefix, manifest["files"], arch)
    current = PurePosixPath(prefix.as_posix())

    def resolve(dep, path, loader):
        candidates = set(by_id.get(dep, ()))
        if path.is_absolute():
            if path.is_relative_to(current):
                candidates.add(paths.get(path.relative_to(current)))
            else:
                for origin in origins:
                    if path.is_relative_to(origin):
                        candidates.add(paths.get(path.relative_to(origin)))
        else:
            marker, _, tail = dep.partition("/")
            if marker == "@loader_path":
                directory = loader.relative_to(prefix).parent.as_posix() if loader else "lib"
                candidates.add(paths.get(PurePosixPath(posixpath.normpath(posixpath.join(directory, tail)))))
            elif marker == "@rpath" or dep == path.name:
                relative = PurePosixPath(tail if marker == "@rpath" else dep)
                candidates.add(paths.get(PurePosixPath("lib") / relative))
                candidates.add(paths.get(relative))
                candidates.discard(None)
                if not candidates and len(relative.parts) == 1:
                    candidates.update(by_name.get(relative.name, ()))
        candidates.discard(None)
        if not candidates or path.suffix != ".dylib":
            raise RuntimeError("External dylib outside pinned SDK: " + dep)
        if len(candidates) != 1:
            raise RuntimeError("Ambiguous pinned SDK dylib: " + dep)
        return next(iter(candidates))

    bundled = {executable: root_source} if root_source is not None else {}
    queue = [(executable, root_source)]
    graph = {}
    while queue:
        binary, source = queue.pop()
        archs = run(["lipo", "-archs", binary]).strip().split()
        if arch not in archs:
            raise RuntimeError(f"Wrong architecture: {binary}: {archs}")
        deps = [line.strip().rsplit(" (compatibility version ", 1)[0]
                for line in run(["otool", "-arch", arch, "-L", binary]).splitlines()[1:]]
        graph[binary.name] = deps
        identity = identities.get(source)
        if identity:
            run(["install_name_tool", "-id", "@rpath/" + binary.name, binary])
        for dep in dict.fromkeys(deps):
            if dep == identity:
                continue
            path = PurePosixPath(posixpath.normpath(dep))
            # A newer Swift runtime can satisfy dyld on the builder but fail
            # before main on supported macOS versions (Iris #291).
            if source is not None and path.name.startswith("libswift") and path.suffix == ".dylib":
                raise RuntimeError(f"Unexpected Swift runtime dependency in media SDK: {binary.name} -> {dep}")
            if dep.startswith(("/opt/homebrew/", "/usr/local/", "/opt/local/")) or path.as_posix().startswith(
                    ("/opt/homebrew/", "/usr/local/", "/opt/local/")):
                raise RuntimeError("Homebrew/MacPorts media forbidden: " + dep)
            if path.as_posix().startswith(("/System/Library/", "/usr/lib/")):
                continue
            dependency = resolve(dep, path, source)
            target = frameworks / path.name
            if target not in bundled:
                shutil.copy2(dependency, target)
                bundled[target] = dependency
                queue.append((target, dependency))
            elif bundled[target] != dependency:
                raise RuntimeError(f"Conflicting dylibs for bundle path: {target.name}")
            run(["install_name_tool", "-change", dep, "@rpath/" + target.name, binary])
        # Remove every build-machine rpath, including implicit Cargo/build.rs paths.
        loads = run(["otool", "-arch", arch, "-l", binary])
        for rpath in re.findall(r"cmd LC_RPATH\s+cmdsize \d+\s+path (.*?) \(offset", loads):
            run(["install_name_tool", "-delete_rpath", rpath, binary])
        rpath_target = "@executable_path/../Frameworks" if root_source is None and binary == executable else "@loader_path"
        run(["install_name_tool", "-add_rpath", rpath_target, binary])
    if root_source is None:
        # Drop the build-machine debug map from the staged app before signing.
        # Keep local function names for Iris's panic backtraces and leave both
        # the unsigned build checkpoint and the pinned media dylibs untouched.
        run(["strip", "-S", executable])
    for standalone in standalone_executables:
        standalone = Path(standalone)
        archs = run(["lipo", "-archs", standalone]).strip().split()
        if arch not in archs:
            raise RuntimeError(f"Wrong architecture: {standalone}: {archs}")
        deps = [line.strip().rsplit(" (compatibility version ", 1)[0]
                for line in run(["otool", "-arch", arch, "-L", standalone]).splitlines()[1:]]
        graph[standalone.name] = deps
        for dep in dict.fromkeys(deps):
            path = PurePosixPath(posixpath.normpath(dep))
            if not path.as_posix().startswith(("/System/Library/", "/usr/lib/")):
                raise RuntimeError(f"Standalone helper {standalone} must link only macOS system libraries: {dep}")
        loads = run(["otool", "-arch", arch, "-l", standalone])
        for rpath in re.findall(r"cmd LC_RPATH\s+cmdsize \d+\s+path (.*?) \(offset", loads):
            run(["install_name_tool", "-delete_rpath", rpath, standalone])
        run(["strip", "-S", standalone])
    return graph


def _verified_vendor_files(directory):
    if not directory.is_dir():
        raise RuntimeError("Vendored crate missing: " + str(directory))
    checksum_path = directory / ".cargo-checksum.json"
    if not checksum_path.is_file():
        raise RuntimeError("Vendored crate checksum manifest missing: " + str(directory))
    checksums = json.loads(checksum_path.read_text(encoding="utf-8"))["files"]
    paths = []
    for relative in checksums:
        file = directory / relative
        if (PureWindowsPath(relative).anchor or ".." in PureWindowsPath(relative).parts
                or "\\" in relative or not file.is_file()):
            raise RuntimeError("Vendored crate file checksum mismatch: " + str(file))
        paths.append(file)
    digests = _hash_files(paths)
    for relative, digest in checksums.items():
        if digests[directory / relative] != digest:
            raise RuntimeError("Vendored crate file checksum mismatch: " + str(directory / relative))
    return checksums.keys()


def license_files(names):
    # copying.rs implements NSCopying in objc2-foundation and GC in Wasmtime.
    # A crate's explicit license-file is handled separately from filename discovery.
    return {name for name in names if not name.lower().endswith(".rs") and re.fullmatch(
        r"(?i)(licen[sc]e|copying|copyright|notice)([.\-_].*)?", Path(name).name)}


def rust_notices(destination, env, checkpoint, state):
    if state.get("rust_notices"):
        if not (destination / "rust-license-manifest.json").is_file():
            raise RuntimeError("Completed Rust notices artifact missing")
        return
    vendor = destination / "rust-vendor"
    if not state.get("vendor"):
        vendored = subprocess.run(["cargo", "vendor", "--locked", "--versioned-dirs", str(vendor)],
                                  cwd=ROOT, env=env, check=True, stdout=subprocess.PIPE,
                                  text=True, encoding="utf-8", errors="replace")
        config = tomllib.loads(vendored.stdout)
        expected = tomllib.loads(VENDOR_CONFIG)
        directory = config.get("source", {}).get("vendored-sources", {}).get("directory")
        expected["source"]["vendored-sources"]["directory"] = directory
        if config != expected or not isinstance(directory, str) or ROOT / directory != vendor:
            raise RuntimeError("Unexpected Cargo vendor source configuration")
        (destination / "cargo-vendor-config.toml").write_text(VENDOR_CONFIG, encoding="utf-8", newline="\n")
        state["vendor"] = True
        save_checkpoint(checkpoint, state)
    if not vendor.is_dir() or not (destination / "cargo-vendor-config.toml").is_file():
        raise RuntimeError("Completed vendor checkpoint artifacts are missing")
    # Cargo diagnostics belong on stderr; only stdout is a JSON document.
    metadata_result = subprocess.run(["cargo", "metadata", "--locked", "--all-features", "--format-version", "1"],
                                     cwd=ROOT, env=env, check=True, stdout=subprocess.PIPE,
                                     text=True, encoding="utf-8", errors="replace")
    metadata = json.loads(metadata_result.stdout)
    notices = destination / "rust-licenses"
    notices.mkdir(exist_ok=True)
    allowed_metadata_licenses = resolve_metadata_licenses()
    entries = []
    for package in metadata["packages"]:
        crate_dir = package["name"] + "-" + package["version"]
        if package["source"] is None:
            if package["id"] in metadata["workspace_members"]:
                continue
            # A local third-party crate is part of iris-source, not rust-vendor.
            # Use the same file selection as the application source archive.
            directory = Path(package["manifest_path"]).parent
            if (not directory.is_relative_to(ROOT / "third_party")
                    or directory.resolve() != directory):
                raise RuntimeError(f"Local dependency outside packaged third_party source: {directory}")
            crate_files = {p.relative_to(directory).as_posix() for p in _source_files(directory)}
        else:
            directory = vendor / crate_dir
            crate_files = _verified_vendor_files(directory)
        files = []
        for relative in license_files(crate_files):
            target = notices / crate_dir / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(directory / relative, target)
            files.append(relative)
        if package["license_file"]:
            custom = Path(package["license_file"])
            if custom.is_absolute() or ".." in custom.parts:
                raise RuntimeError(f"Declared license must be within the vendored crate: {directory}: {custom}")
            original = directory / custom
            custom_posix = custom.as_posix()
            if custom_posix not in crate_files or not original.is_file():
                raise RuntimeError(f"Declared license missing from verified vendor files: {original}")
            if custom_posix not in files:
                target = notices / crate_dir / custom
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(original, target)
                files.append(custom_posix)
        crate = f"{package['name']}@{package['version']}"
        if package["source"] is None and not any(
            (name == package["license_file"] or re.match(r"(?i)(licen[sc]e|copying)([.\-_].*)?$", Path(name).name))
            and (directory / name).read_bytes().strip()
            for name in files
        ):
            raise RuntimeError(f"No license file for local dependency: {crate}")
        wasm_member = requires_wasmtime_license(package)
        if (not files or wasm_member) and (source := _shared_workspace_license(package, metadata["packages"])):
            sibling, expected_digest = source
            shared = vendor / sibling / "LICENSE"
            if shared.parent.is_symlink() or shared.is_symlink() or not shared.is_file():
                raise RuntimeError(f"Missing shared upstream license for {crate}")
            notice = shared.read_bytes()
            if hashlib.sha256(notice).hexdigest() != expected_digest or "LICENSE" in files:
                raise RuntimeError(f"Shared upstream license checksum mismatch for {crate}")
            target = notices / directory.name / "LICENSE"
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(notice)
            files.append(target.name)
        upstream_notice = bool(files)
        if not files or wasm_member:
            if (
                crate not in allowed_metadata_licenses
                or not package["license"]
                or "Cargo.toml" not in crate_files
                or not (directory / "Cargo.toml").is_file()
            ):
                raise RuntimeError(f"No upstream license notice in vendored crate: {crate}")
            with (directory / "Cargo.toml").open("rb") as manifest:
                published = tomllib.load(manifest).get("package", {})
            if any(published.get(key) != package[key] for key in ("name", "version", "license")):
                raise RuntimeError(f"Published crate manifest mismatch: {crate}")
            # Keep the published declaration even when a verified sibling supplies the license text.
            target = notices / directory.name / "Cargo.toml"
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(directory / "Cargo.toml", target)
            files.append("Cargo.toml")
        entries.append({"name": package["name"], "version": package["version"], "license": package["license"],
                        "license_file": package["license_file"], "notices": sorted(files),
                        "notice_basis": "upstream-files" if upstream_notice else "published-SPDX-declaration"})
    (destination / "rust-license-manifest.json").write_text(
        json.dumps(entries, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    shutil.copy2(ROOT / "LICENSE-MIT", destination / "LICENSE-MIT")
    state["rust_notices"] = True
    save_checkpoint(checkpoint, state)


def application_source(destination):
    # Include selected non-member fixtures referenced at compile time, never the whole examples or tests tree.
    app = destination / "iris-source"
    app.mkdir(parents=True, exist_ok=True)
    created_dirs = {app}
    for file in _application_input_paths():
        target = app / file.relative_to(ROOT)
        parent = target.parent
        if parent not in created_dirs:
            parent.mkdir(parents=True, exist_ok=True)
            created_dirs.add(parent)
        shutil.copy2(file, target)
    shutil.copy2(ROOT / "LICENSE-MIT", destination / "LICENSE-MIT")


def tree_hashes(folder):
    files = [p for p in sorted(folder.rglob("*")) if p.is_file()]
    digests = _hash_files(files)
    return {p.relative_to(folder).as_posix(): digests[p] for p in files}


def verify_rust_materials(archive, notices, application):
    lock = (ROOT / "Cargo.lock").read_bytes()
    if hashlib.sha256(lock).hexdigest() != application.get("Cargo.lock"):
        raise RuntimeError("Rust source lock changed during preparation")
    path = notices / "LICENSE-MIT"
    if path.is_symlink() or not path.is_file() or sha(path) != application.get("LICENSE-MIT"):
        raise RuntimeError("Iris license differs from the application source: LICENSE-MIT")
    vendor = verify_vendor_archive(archive, lock)
    if tomllib.loads((notices / "cargo-vendor-config.toml").read_text(encoding="utf-8")) != tomllib.loads(VENDOR_CONFIG):
        raise RuntimeError("Invalid Cargo vendor source configuration")
    verify_notices((notices / "rust-license-manifest.json").read_bytes(), lock, vendor, application,
                   tree_hashes(notices / "rust-licenses"))


def completed_file(state, file):
    digest = state.get("distributions", {}).get(file.name)
    if digest and (not file.is_file() or sha(file) != digest):
        raise RuntimeError(f"Completed distribution changed or disappeared: {file}")
    return bool(digest)


def record_file(state, checkpoint, file):
    state.setdefault("distributions", {})[file.name] = sha(file)
    save_checkpoint(checkpoint, state)


def _rust_reuse_inputs(application):
    return {
        name: digest
        for name, digest in application.items()
        if name.endswith("Cargo.toml")
        or name.startswith("third_party/")
        or name in (
            "Cargo.lock",
            "deny.toml",
            "scripts/release/package.py",
            "scripts/release/rebuild.py",
            "rust-toolchain.toml",
            "scripts/release/sources.lock.json",
            "LICENSE-MIT",
        )
    }


def reuse_rust(prior, state, notices, archive_dir, *, source_date_epoch=None):
    previous = json.loads((prior / "package-checkpoint.json").read_text(encoding="utf-8"))
    prev_identity = previous.get("identity")
    prev_app = prev_identity.get("application") if isinstance(prev_identity, dict) else None
    if not isinstance(prev_app, dict) or _rust_reuse_inputs(prev_app) != _rust_reuse_inputs(state["identity"]["application"]):
        raise RuntimeError("Rust dependency or policy inputs changed; cannot reuse Rust artifacts")
    if source_date_epoch is not None and (
        prev_identity.get("target") == "rust-source" or "source_date_epoch" in prev_identity
    ):
        prev_epoch = prev_identity.get("source_date_epoch")
        if type(prev_epoch) is not int or prev_epoch != source_date_epoch:
            raise RuntimeError("Rust source timestamp epoch missing or changed; cannot reuse Rust artifacts")
    if not previous.get("license_gate"):
        raise RuntimeError("Prior Rust artifacts lack a completed license gate")
    if not previous.get("rust_notices"):
        raise RuntimeError("Prior Rust artifacts lack completed Rust notices")
    unsigned = prior / "unsigned"
    if not previous.get("prepared") or not unsigned.is_dir() or tree_hashes(unsigned) != previous["prepared"]:
        raise RuntimeError("Prior Rust artifacts lack a valid preparation checkpoint")
    archive = unsigned / "source/rust-corresponding-source.tar.gz"
    if not archive.is_file() or previous.get("rust_source") != sha(archive):
        raise RuntimeError("Prior Rust corresponding source archive changed or disappeared")
    old_notices = unsigned / "compliance"
    verify_rust_materials(archive, old_notices, state["identity"]["application"])
    shutil.copy2(archive, archive_dir / archive.name)
    for name in ("rust-license-manifest.json", "cargo-vendor-config.toml", "LICENSE-MIT"):
        shutil.copy2(old_notices / name, notices / name)
    shutil.copytree(old_notices / "rust-licenses", notices / "rust-licenses", dirs_exist_ok=True)
    state.update(license_gate=True, rust_notices=True, rust_source=sha(archive))


def _require_clean_checkout(commit=None, *, required=False, message=None):
    """Enforce a clean Git checkout when running from a repo checkout (or when explicitly required).

    Outside a Git checkout (e.g., an extracted corresponding-source tree), returns None
    unless a Git commit check is explicitly required.
    """
    if not required and commit is None and not os.path.lexists(ROOT / ".git"):
        return None
    head, dirty = source_state(ROOT)
    if head is None or dirty is not False or (commit is not None and head != commit):
        if message is not None:
            raise RuntimeError(message)
        if commit is not None:
            raise RuntimeError("Expected a clean checkout at the requested commit")
        raise RuntimeError("Expected a clean Git checkout without uncommitted or untracked changes")
    return head


def _verified_application_inputs(checkout_commit):
    inputs = application_inputs()
    if checkout_commit is not None:
        from verify_payload import require_same, source_manifest

        expected = source_manifest(ROOT, commit=checkout_commit)
        require_same("Iris source inputs", expected, inputs)
    return inputs


def prepare_iris_only(output, commit):
    from verify_payload import require_same, source_manifest, verify_app_source

    if output.is_symlink() or output.exists():
        raise ValueError("Use a fresh application source output directory")
    if any(os.environ.get(key) for key in SIGNING_ENV):
        raise RuntimeError("Source preparation must not receive signing credentials")
    _require_clean_checkout(commit, required=True)
    expected = source_manifest(ROOT, commit=commit)
    require_same("Iris source inputs", expected, application_inputs())
    lock = json.loads((ROOT / "scripts/release/sources.lock.json").read_bytes())
    _media.validate_lock(lock)
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        application_source(work)
        archive = work / "iris-corresponding-source.tar.gz"
        source_archive(work / "iris-source", archive, lock["source_date_epoch"])
        verify_app_source(archive, expected)
        _require_clean_checkout(
            commit,
            required=True,
            message="Checkout must remain clean at the requested commit during preparation",
        )
        output.mkdir(parents=True)
        destination = output / archive.name
        with archive.open("rb") as src, destination.open("xb") as dst:
            shutil.copyfileobj(src, dst)
        digest = sha(destination)
        if digest != sha(archive):
            raise RuntimeError("Application source changed during transfer")
        print(f"Source commit {commit}")
        print(f"{digest}  {archive.name}")


def prepare_rust_only(output, version, mode, resume, parser, commit=None):
    checkout_commit = _require_clean_checkout(commit, required=commit is not None)
    lock = json.loads(_media.LOCK.read_text(encoding="utf-8"))
    _media.validate_lock(lock)
    epoch = lock["source_date_epoch"]
    if type(epoch) is not int:
        raise RuntimeError("Invalid source_date_epoch in sources.lock.json")
    if output.exists() and not resume:
        parser.error("Use a fresh output directory or --resume")
    checkpoint = output / "package-checkpoint.json"
    identity = {
        "application": _verified_application_inputs(checkout_commit),
        "version": version,
        "target": "rust-source",
        "source_date_epoch": epoch,
    }
    if checkout_commit is not None:
        identity["commit"] = checkout_commit
    if mode is not None:
        identity["mode"] = mode
    state = {"identity": identity}
    if checkpoint.exists():
        state = json.loads(checkpoint.read_text(encoding="utf-8"))
        if state.get("identity") != identity:
            parser.error("Application, mode or version changed; refusing stale Rust preparation resume")
    elif resume:
        parser.error("No package checkpoint exists")
    output.mkdir(parents=True, exist_ok=resume)
    if not resume:
        save_checkpoint(checkpoint, state)
    env = {key: value for key, value in os.environ.items() if key not in SIGNING_ENV}
    prepared = output / "unsigned"
    notices = prepared / "compliance"
    archive_dir = prepared / "source"
    if not state.get("prepared"):
        notices.mkdir(parents=True, exist_ok=True)
        archive_dir.mkdir(parents=True, exist_ok=True)
        if not state.get("license_gate"):
            run(["cargo", "deny", "--locked", "check", "advisories", "licenses", "bans", "sources"], ROOT, env)
            state["license_gate"] = True
            save_checkpoint(checkpoint, state)
        rust_notices(notices, env, checkpoint, state)
        target_archive = archive_dir / "rust-corresponding-source.tar.gz"
        vendor_dir = notices / "rust-vendor"
        if not state.get("rust_source"):
            if not vendor_dir.is_dir():
                raise RuntimeError("Vendored Rust source directory missing")
            source_archive(vendor_dir, target_archive, epoch)
            verify_rust_materials(target_archive, notices, identity["application"])
            state["rust_source"] = sha(target_archive)
            save_checkpoint(checkpoint, state)
        elif not target_archive.is_file() or sha(target_archive) != state["rust_source"]:
            raise RuntimeError("Completed corresponding source archive changed: rust-corresponding-source.tar.gz")
        if vendor_dir.exists():
            shutil.rmtree(vendor_dir)
        if checkout_commit is not None:
            _require_clean_checkout(
                checkout_commit,
                required=True,
                message="Checkout changed during Rust source preparation",
            )
            if _verified_application_inputs(checkout_commit) != identity["application"]:
                raise RuntimeError("Checkout source inputs changed during Rust source preparation")
        state["prepared"] = tree_hashes(prepared)
        save_checkpoint(checkpoint, state)
    elif tree_hashes(prepared) != state["prepared"]:
        raise RuntimeError("Completed unsigned Rust inputs changed or disappeared")


MEDIA_EXTENSIONS = (
    "mp4", "m4v", "mkv", "mov", "webm", "avi", "ts", "m2ts", "flv", "wmv", "mpg", "mpeg",
    "jpg", "jpeg", "png", "apng", "webp", "gif", "heic", "heif", "avif", "tif", "tiff", "bmp", "dng", "cr2", "nef", "arw", "jxl",
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "alac", "aiff", "wma",
)


def stage_payload(payload, built, windows, version, updater=None, pdf_worker=None):
    if pdf_worker is None or not Path(pdf_worker).is_file():
        raise RuntimeError(f"PDF worker binary missing: {pdf_worker}")
    if windows:
        if updater is None or not Path(updater).is_file():
            raise RuntimeError(f"Windows swap helper binary missing: {updater}")
        payload.mkdir(parents=True)
        executable = payload / "iris.exe"
        frameworks = payload
        shutil.copy2(updater, payload / "iris-updater.exe")
        worker_dst = payload / "iris-pdf-worker.exe"
        shutil.copy2(pdf_worker, worker_dst)
        (payload / "iris-pdf-worker.sha256").write_text(f"{sha(worker_dst)}\n", encoding="utf-8", newline="\n")
    else:
        icon = ROOT / "Resources/AppIcon.icns"
        if not icon.is_file():
            raise RuntimeError(f"macOS application icon missing: {icon}")
        contents = payload / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        resources = contents / "Resources"
        resources.mkdir()
        shutil.copy2(icon, resources / "AppIcon.icns")
        frameworks = contents / "Frameworks"
        frameworks.mkdir()
        executable = contents / "MacOS/iris"
        worker_dst = contents / "MacOS/iris-pdf-worker"
        shutil.copy2(pdf_worker, worker_dst)
        # Apple codesign rejects non-Mach-O data files inside Contents/MacOS/,
        # so the pinned worker digest lives in Contents/Resources/ and is sealed
        # into _CodeSignature/CodeResources when signing Iris.app.
        (resources / "iris-pdf-worker.sha256").write_text(f"{sha(worker_dst)}\n", encoding="utf-8", newline="\n")
        with (contents / "Info.plist").open("wb") as file:
            plistlib.dump({"CFBundleExecutable": "iris", "CFBundleIconFile": "AppIcon",
                           "CFBundleIdentifier": "io.github.alpenl.iris",
                           "CFBundleName": "Iris", "CFBundlePackageType": "APPL", "CFBundleShortVersionString": version,
                           "CFBundleVersion": version, "LSMinimumSystemVersion": "11.0", "NSHighResolutionCapable": True,
                           "LSApplicationCategoryType": "public.app-category.video",
                           "UTImportedTypeDeclarations": [
                               {"UTTypeIdentifier": uti, "UTTypeConformsTo": ["public.movie"],
                                "UTTypeTagSpecification": {"public.filename-extension": [ext]}}
                               for ext, uti in thumbnails.IMPORTED_TYPES.items()
                           ],
                           "CFBundleDocumentTypes": [
                               {"CFBundleTypeName": "Media", "CFBundleTypeRole": "Viewer",
                                "LSHandlerRank": "Alternate",
                                "LSItemContentTypes": ["public.movie", "public.audio", "public.image"]},
                               {"CFBundleTypeName": "Media Files", "CFBundleTypeRole": "Viewer",
                                "LSHandlerRank": "Alternate",
                                "CFBundleTypeExtensions": list(MEDIA_EXTENSIONS)},
                           ]}, file)
    shutil.copy2(built, executable)
    return executable, frameworks


def _run_capture(args):
    command = list(map(str, args))
    print("+", subprocess.list2cmdline(command), flush=True)
    return subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True, encoding="utf-8", errors="replace")


def notarize(submission, target, evidence):
    profile = ["--keychain-profile", os.environ["IRIS_NOTARY_PROFILE"]]
    if os.environ.get("IRIS_NOTARY_KEYCHAIN"):
        profile += ["--keychain", os.environ["IRIS_NOTARY_KEYCHAIN"]]
    completed = _run_capture(["xcrun", "notarytool", "submit", submission, *profile, "--wait", "--output-format", "json"])
    try:
        parsed = json.loads(completed.stdout) if completed.stdout.strip() else {}
        result = parsed if isinstance(parsed, dict) else {"raw": parsed}
    except json.JSONDecodeError as error:
        result = {"status": "InvalidJSON", "parse_error": str(error), "stdout": completed.stdout}
    if completed.stderr.strip():
        result["stderr"] = completed.stderr.strip()
    if completed.returncode != 0:
        result["returncode"] = completed.returncode
    accepted = completed.returncode == 0 and result.get("status") == "Accepted"
    submission_id = result.get("id")
    if not accepted and isinstance(submission_id, str) and submission_id:
        log_result = _run_capture(["xcrun", "notarytool", "log", submission_id, *profile])
        if log_result.stdout.strip():
            try:
                result["notary_log"] = json.loads(log_result.stdout)
            except json.JSONDecodeError:
                result["notary_log"] = log_result.stdout
        if log_result.stderr.strip():
            result["notary_log_stderr"] = log_result.stderr.strip()
    evidence.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8", newline="\n")
    if not accepted:
        raise RuntimeError(f"Apple notarization did not accept {target} (status={result.get('status')!r})")
    run(["xcrun", "stapler", "staple", target])
    run(["xcrun", "stapler", "validate", target])


def _which_trusted(name):
    old_no_cwd = os.environ.get("NoDefaultCurrentDirectoryInExePath")
    old_path = os.environ.get("PATH")
    os.environ["NoDefaultCurrentDirectoryInExePath"] = "1"
    if old_path is not None:
        os.environ["PATH"] = os.pathsep.join(
            entry for entry in old_path.split(os.pathsep) if entry and Path(entry).is_absolute()
        )
    try:
        found = shutil.which(name)
    finally:
        if old_no_cwd is None:
            os.environ.pop("NoDefaultCurrentDirectoryInExePath", None)
        else:
            os.environ["NoDefaultCurrentDirectoryInExePath"] = old_no_cwd
        if old_path is not None:
            os.environ["PATH"] = old_path
    if not found:
        return None
    candidate = Path(found)
    if not candidate.is_absolute():
        return None
    return candidate.resolve()


def _sdk_version_key(path):
    return tuple(int(part) if part.isdigit() else -1 for part in path.name.split("."))


def _windows_signtool():
    override = os.environ.get("IRIS_SIGNTOOL", "").strip()
    if override:
        candidate = Path(override)
        if not candidate.is_absolute() or not candidate.is_file():
            raise RuntimeError(f"IRIS_SIGNTOOL must be an absolute path to signtool.exe: {override!r}")
        return candidate.resolve()

    archs = ("x64", "arm64", "x86")
    ver_bin = os.environ.get("WindowsSdkVerBinPath", "").strip()
    if ver_bin:
        base = Path(ver_bin)
        if base.is_absolute():
            for arch in archs:
                candidate = base / arch / "signtool.exe"
                if candidate.is_file():
                    return candidate.resolve()

    sdk_roots = []
    sdk_dir = os.environ.get("WindowsSdkDir", "").strip()
    if sdk_dir and Path(sdk_dir).is_absolute():
        sdk_roots.append(Path(sdk_dir))
    for env_key in ("ProgramFiles(x86)", "ProgramFiles"):
        root = os.environ.get(env_key, "").strip()
        if root and Path(root).is_absolute():
            sdk_roots.append(Path(root) / "Windows Kits/10")

    sdk_ver = os.environ.get("WindowsSDKVersion", "").strip().rstrip("\\/")
    for sdk_root in sdk_roots:
        bin_root = sdk_root / "bin"
        if not bin_root.is_dir():
            continue
        if sdk_ver:
            for arch in archs:
                candidate = bin_root / sdk_ver / arch / "signtool.exe"
                if candidate.is_file():
                    return candidate.resolve()
        version_dirs = sorted(
            (entry for entry in bin_root.iterdir() if entry.is_dir() and entry.name[0].isdigit()),
            key=_sdk_version_key,
            reverse=True,
        )
        for ver_dir in version_dirs:
            for arch in archs:
                candidate = ver_dir / arch / "signtool.exe"
                if candidate.is_file():
                    return candidate.resolve()
        for arch in archs:
            candidate = bin_root / arch / "signtool.exe"
            if candidate.is_file():
                return candidate.resolve()

    for env_key in ("ProgramFiles(x86)", "ProgramFiles"):
        root = os.environ.get(env_key, "").strip()
        if root and Path(root).is_absolute():
            for arch in ("x64", "x86"):
                candidate = Path(root) / "Windows Kits/8.1/bin" / arch / "signtool.exe"
                if candidate.is_file():
                    return candidate.resolve()

    trusted = _which_trusted("signtool.exe") or _which_trusted("signtool")
    if trusted:
        return trusted
    raise RuntimeError("Windows signing verification requires signtool.exe from the Windows SDK or IRIS_SIGNTOOL")


def _windows_signer():
    host = _which_trusted("pwsh.exe")
    if not host:
        system_root = os.environ.get("SystemRoot")
        host = Path(system_root) / "System32/WindowsPowerShell/v1.0/powershell.exe" if system_root else None
        if host is None or not host.is_file():
            raise RuntimeError("Windows signing requires pwsh.exe or inbox Windows PowerShell")
        host = host.resolve()
    signtool = _windows_signtool()
    script = Path(__file__).resolve().with_name("sign-windows.ps1")
    return [host, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script, "-SignTool", signtool, "-File"]


def verify_official_plugins(env, output=None, *, no_build=False):
    verify_dir = (
        (ROOT / "target/plugin-v2/official")
        if output is None
        else (Path(output) / "official-plugin-verify")
    )
    cmd = [
        sys.executable,
        "-B",
        ROOT / "scripts/build-official-plugins.py",
        "--verify-embedded",
        "--output",
        str(verify_dir),
    ]
    if no_build:
        cmd.append("--no-build")
    run(cmd, ROOT, env)


def check_plugin_runtime(payload, windows, output):
    executable = payload / ("iris.exe" if windows else "Contents/MacOS/iris")
    record = output / "plugin-runtime-check.json"
    record.unlink(missing_ok=True)
    env = {key: value for key, value in os.environ.items() if key not in SIGNING_ENV}
    with tempfile.TemporaryDirectory() as run_dir:
        # Exercise the signed host entry point before the deeper Wasm probe.
        # This catches missing loader dependencies and malformed app staging
        # even when the plugin-runtime subcommand itself would be skipped.
        launch = subprocess.run(
            [str(executable), "--version"], cwd=run_dir, env=env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", errors="replace", timeout=30, check=True,
        )
        if not launch.stdout.strip():
            raise RuntimeError("staged Iris host returned an empty --version response")
        smoke = subprocess.run([str(executable), "--check-plugin-runtime"], cwd=run_dir, env=env,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               text=True, encoding="utf-8", errors="replace", timeout=180, check=True)
    receipt = json.loads(smoke.stdout)
    verify_runtime_receipt(receipt)
    record.write_text(
        json.dumps(receipt, indent=2) + "\n", encoding="utf-8", newline="\n"
    )


def verify_macos_signature(payload, continuity):
    if continuity is not None:
        macos_identity.verify_identity(payload, continuity.sha256)
    else:
        run(["codesign", "--verify", "--deep", "--strict", payload])


def sign_payload(payload, executable, frameworks, notices, graph, target, mode, version, windows, output,
                 continuity=None):
    if continuity is not None and (windows or mode != "local"):
        raise RuntimeError("Keychain continuity signing requires a local macOS package")
    release = mode == "release"
    record = {"mode": mode, "signing": "unsigned-local", "notarization": "not-requested",
              "target": target, "version": version, "native_dependencies": graph}
    if windows and release:
        signer = _windows_signer()
        exe_key = executable.resolve()
        extra_exes = [p for p in sorted(frameworks.glob("*.exe")) if p.resolve() != exe_key]
        for file in [executable, *extra_exes, *sorted(frameworks.glob("*.dll"))]:
            run([*signer, file])
        pdf_worker = frameworks / "iris-pdf-worker.exe"
        if pdf_worker.is_file():
            (frameworks / "iris-pdf-worker.sha256").write_text(
                f"{sha(pdf_worker)}\n", encoding="utf-8", newline="\n"
            )
        record["signing"] = "authenticode-verified"
    if not windows:
        if release:
            # The sealed resource records the release requirement. The external manifest records the outcome.
            record["signing"] = "developer-id-hardened-runtime"
            record["notarization"] = "required; see accompanying build manifest for result"
        elif continuity is not None:
            record.update(signing=CONTINUITY_SIGNING, signing_certificate_sha256=continuity.sha256)
        else:
            record["signing"] = AD_HOC_SIGNING
    (notices / "package-manifest.json").write_text(
        json.dumps(record, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    if not windows:
        # Pulley64 executes Wasm bytecode in read-only memory without JIT executable pages.
        # Resources/Iris.entitlements stays an empty <dict/>; reject any unapproved entitlement.
        entitlements = ROOT / "Resources/Iris.entitlements"
        with (continuity.signer() if continuity is not None else nullcontext()) as signer:
            if continuity is not None:
                sha1, keychain = signer
                signing = ["--keychain", keychain, "--timestamp=none", "-s", sha1]
            elif release:
                signing = ["--sign", os.environ["IRIS_MAC_SIGN_IDENTITY"], "--timestamp", "--options", "runtime"]
            else:
                signing = ["--sign", "-"]
            for file in sorted(frameworks.glob("*.dylib")):
                run(["codesign", "--force", *signing, file])
                run(["codesign", "--verify", "--strict", file])
            pdf_worker = payload / "Contents/MacOS/iris-pdf-worker"
            if pdf_worker.is_file():
                run(["codesign", "--force", *signing, "--entitlements", entitlements, pdf_worker])
                run(["codesign", "--verify", "--strict", pdf_worker])
                (payload / "Contents/Resources/iris-pdf-worker.sha256").write_text(
                    f"{sha(pdf_worker)}\n", encoding="utf-8", newline="\n"
                )
            extension = payload / "Contents/Helpers" / thumbnails.EXTENSION
            run(["codesign", "--force", *signing, "--entitlements",
                 thumbnails.SOURCE / "IrisThumbnails.entitlements", extension])
            run(["codesign", "--verify", "--strict", extension])
            run(["codesign", "--force", *signing, "--entitlements", entitlements, payload])
        verify_macos_signature(payload, continuity)
        signed = run(["codesign", "--display", "--entitlements", ":-", payload])
        begin, end = signed.find("<?xml"), signed.rfind("</plist>")
        if begin < 0 or end < begin or plistlib.loads(signed[begin:end + len("</plist>")].encode()) != plistlib.loads(entitlements.read_bytes()):
            raise RuntimeError("Signed bundle entitlements differ from the reviewed policy")
        if release:
            details = run(["codesign", "--display", "--verbose=4", payload])
            if "Authority=Developer ID Application:" not in details or "runtime" not in details:
                raise RuntimeError("Developer ID hardened runtime verification failed")
    return record


def notarize_payload(payload, record, windows, release, output):
    if not windows and release:
        submission = output / "notary-submission.zip"
        submission.unlink(missing_ok=True)
        run(["ditto", "-c", "-k", "--keepParent", payload, submission])
        notarize(submission, payload, output / "notary-result.json")
        run(["spctl", "--assess", "--type", "execute", "--verbose=2", payload])
        submission.unlink()
        record["notarization"] = "accepted-and-stapled"


def _inno_compiler():
    iscc = _which_trusted("ISCC")
    if not iscc:
        installed = Path(os.environ["LOCALAPPDATA"]) / "Programs/Inno Setup 6/ISCC.exe"
        if not installed.is_file():
            raise RuntimeError("Inno Setup compiler required; run scripts/release/install-inno.ps1")
        iscc = installed
    return iscc


def build_installer(payload, output, artifact, version, release):
    iscc = _inno_compiler()
    app_icon = ROOT / "apps/desktop/app.ico"
    if not app_icon.is_file():
        raise RuntimeError(f"Windows application icon missing: {app_icon}")
    args = [iscc, "/DAppVersion=" + version, "/DPayload=" + str(payload), "/DArtifact=" + artifact,
            "/DOutput=" + str(output), "/DLicenseFile=" + str(ROOT / "LICENSE-MIT"),
            "/DAppIcon=" + str(app_icon)]
    if release:
        # Use a clean cache so ISCC cannot reuse an uninstaller signed by some previous release.
        cache = output / "signed-uninstaller"
        if cache.exists():
            shutil.rmtree(cache)
        cache.mkdir()
        # Use Inno's quote and dollar macros after Windows argument quoting.
        signer = subprocess.list2cmdline(_windows_signer()).replace("$", "$$").replace('"', "$q")
        args += ["/DSignedRelease", "/DSignedUninstallerDir=" + str(cache),
                 f"/Siris={signer} $f"]
    run([*args, Path(__file__).with_name("windows-installer.iss")])
    if release:
        run([_windows_signtool(), "verify", "/pa", "/all", output / (artifact + "-setup.exe")])


def verify_sdk_files(prefix, files):
    resolved_prefix = prefix.resolve()
    to_verify = []
    for relative, digest in files.items():
        posix = PurePosixPath(relative)
        # Windows drive syntax (`C:/x`, `C:x`) is relative on POSIX hosts; parse it
        # explicitly so the same lock is rejected on every packaging platform.
        windows = PureWindowsPath(relative)
        path = Path(relative)
        if (
            not relative
            or "\\" in relative
            or posix.is_absolute()
            or windows.is_absolute()
            or path.is_absolute()
            or windows.drive
            or windows.anchor
            or path.drive
            or path.anchor
            or ".." in posix.parts
            or ".." in windows.parts
            or ".." in path.parts
        ):
            raise RuntimeError("SDK path outside pinned prefix: " + relative)
        file = resolved_prefix / path
        resolved = file.resolve()
        if not resolved.is_relative_to(resolved_prefix):
            raise RuntimeError("SDK path outside pinned prefix: " + relative)
        if not resolved.is_file():
            raise RuntimeError("SDK checksum mismatch: " + relative)
        to_verify.append((relative, resolved, digest))
    unique_paths = list(dict.fromkeys(resolved for _, resolved, _ in to_verify))
    digests = _hash_files(unique_paths)
    for relative, resolved, digest in to_verify:
        if digests[resolved] != digest:
            raise RuntimeError("SDK checksum mismatch: " + relative)


def media_source(compliance, manifest, *, lock_path=None):
    lock = json.loads((lock_path or _media.LOCK).read_text(encoding="utf-8"))
    _media.validate_lock(lock)
    sdk_lock = json.loads((compliance / _media.LOCK.name).read_text(encoding="utf-8"))
    if sdk_lock != lock or any(lock["sources"].get(name) != pin for name, pin in manifest["sources"].items()):
        raise RuntimeError("Media SDK sources differ from the current verified source lock")
    if not {"ffmpeg", "mpv"} <= manifest["sources"].keys():
        raise RuntimeError("Media SDK manifest omits runtime source pins")
    return compliance / "corresponding-source.tar.gz"


def verify_sdk_inputs(prefix, manifest):
    verify_sdk_files(prefix, manifest["files"])
    if manifest["ffmpeg"] != {"gpl": False, "version3": False, "nonfree": False, "chromaprint": False, "shared": True}:
        raise RuntimeError("Media manifest license gate rejected")
    for key, value in (("gpl", False), ("libmpv", True), ("cplayer", False)):
        if manifest["mpv"].get(key) != value:
            raise RuntimeError("mpv manifest license gate rejected")


def release_build_command(target, prefix, env, *, native=False, next_dev=None):
    """Use identical compiler and linker settings for preparation and offline comparison."""
    if prefix is not None:
        env["MPV_LIB_DIR"] = str(prefix / "lib")
        env["PKG_CONFIG_PATH"] = str(prefix / "lib/pkgconfig")
    else:
        env.pop("MPV_LIB_DIR", None)
        env.pop("PKG_CONFIG_PATH", None)
    env.pop("IRIS_NEXT_DEV_PACKAGE", None)
    if next_dev is not None:
        # The preview runners disable ThinLTO and line tables. Cold builds
        # start without CI environment variables and must use the same profile.
        env.update(IRIS_NEXT_DEV_PACKAGE=next_dev, CARGO_PROFILE_RELEASE_LTO="off", CARGO_PROFILE_RELEASE_DEBUG="0")
    cmd = ["cargo", "build", "--locked", "--release"]
    if not native:
        cmd += ["--target", target]
    cmd += ["-p", "iris", "-p", "iris-pdf-worker"]
    if target == RUST_TARGETS["windows-x86_64"]:
        if prefix is None:
            raise ValueError("Windows release builds require a verified media SDK prefix")
        # Avoid shipping an untracked VCRUNTIME DLL and strip the host PDB path.
        env["RUSTFLAGS"] = "-C target-feature=+crt-static -C link-arg=/PDBALTPATH:%_PDB%"
        if next_dev is None:
            cmd += ["-p", "iris-updater", "--bins"]
    elif target in MACOS_RUST_TARGETS.values():
        if prefix is None:
            raise ValueError("macOS release builds require a verified media SDK prefix")
        # Header padding is required for install_name_tool to rewrite load commands.
        env["RUSTFLAGS"] = "-C link-arg=-Wl,-headerpad_max_install_names"
        if next_dev is not None:
            # Dev omits debug info. Apple ld derives LC_UUID before rustc's
            # strip step, so exclude native objects' absolute OSO paths at link time.
            env["RUSTFLAGS"] += " -C link-arg=-Wl,-S"
    elif target in LINUX_RUST_TARGETS.values():
        # Linux GNU ld / lld does not accept macOS ld64's -headerpad_max_install_names.
        env.pop("RUSTFLAGS", None)
    else:
        raise ValueError(f"Unsupported release build target: {target}")
    return cmd


def _next_sources(commit=None):
    from verify_payload import require_same, source_manifest

    expected = source_manifest(ROOT, commit=commit)
    require_same("Next Dev source inputs", expected, application_inputs())
    return source_tree_sha256(expected)


def _next_dev(args, parser):
    """No hand-off to the original app, signing, updater or publication paths."""
    if not (args.target and args.build and 1 <= args.build <= 65535
            and re.fullmatch("[0-9a-f]{40}", args.commit or "") and args.commit != "0" * 40):
        parser.error("--next-dev requires --target, --build 1..65535 and the full --commit")
    if (args.mode or args.resume or args.reuse_rust or args.defer_media_verify or args.defer_rust_source
            or args.defer_official_plugins or args.warm_cache_only):
        parser.error("--next-dev cannot use original release options or credentials")
    windows = args.target == "windows-x86_64"
    linux = args.target in LINUX_RUST_TARGETS
    if sys.platform != ("win32" if windows else "linux" if linux else "darwin"):
        parser.error("Package on the target operating system")
    if args.windows_setup and not windows:
        parser.error("--windows-setup requires the Windows target")
    if len(set(args.open_with)) != len(args.open_with) or (windows and args.open_with and not args.windows_setup):
        parser.error("Open With requires distinct extensions and an installable target")
    if linux:
        if args.sdk is not None or args.sdk_manifest_sha256 is not None:
            parser.error("Next Dev Linux test builds require system libmpv")
    elif not args.sdk or not install.DIGEST.fullmatch(args.sdk_manifest_sha256 or ""):
        parser.error("Next Dev requires --sdk and --sdk-manifest-sha256 for this target")
    runtime = args.appimage_runtime
    if runtime is not None or args.appimage_runtime_sha256 is not None:
        if not (linux and runtime and install.DIGEST.fullmatch(args.appimage_runtime_sha256 or "")):
            parser.error("Linux AppImage requires both --appimage-runtime and --appimage-runtime-sha256")
    if any(os.environ.get(key) for key in SIGNING_ENV):
        raise RuntimeError("Next Dev must not receive signing credentials")
    if source_state(ROOT) != (args.commit, False):
        raise RuntimeError("Expected a clean checkout at the requested commit")
    sdk = install._directory(args.sdk) if args.sdk else None
    output = install._fresh(args.output, ROOT)
    if sdk is not None:
        install._fresh(output, sdk)
    manifest = checked_sdk(ROOT, args.target, sdk, args.sdk_manifest_sha256) if sdk else None
    if runtime:
        _check_appimage_runtime(runtime, args.appimage_runtime_sha256)
    sources = _next_sources(args.commit)
    env = os.environ.copy()
    for key in ("CARGO_BUILD_TARGET", "CARGO_ENCODED_RUSTFLAGS", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"):
        env.pop(key, None)
    cargo_dir = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    toolchain = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    env.update(CARGO_TARGET_DIR=str(cargo_dir), CARGO_INCREMENTAL="0", CARGO_NET_OFFLINE="true",
               RUSTUP_TOOLCHAIN=toolchain, RUSTUP_AUTO_INSTALL="0")
    rustc = dict(line.split(": ", 1) for line in run(["rustc", "-vV"], ROOT, env).splitlines() if ": " in line)
    if rustc.get("release") != toolchain or run(["cargo", "--version"], ROOT, env).split()[:2] != ["cargo", toolchain]:
        raise RuntimeError("Next Dev requires the pinned Cargo and Rust toolchain")
    triple = RUST_TARGETS[args.target]
    native = rustc.get("host") == triple
    if not native and not (triple in MACOS_RUST_TARGETS.values() and rustc.get("host") in MACOS_RUST_TARGETS.values()):
        raise RuntimeError("Unexpected host toolchain architecture")
    command = release_build_command(triple, sdk / "prefix" if sdk else None, env,
                                    native=native, next_dev=f"{args.build}:{args.commit}")
    graph = cargo_metadata(ROOT, env, "--filter-platform", triple)
    remap_dev_paths(ROOT, graph["packages"], env)
    run([*command, "--offline"], ROOT, env)
    binaries = (cargo_dir if native else cargo_dir / triple) / "release"
    if source_state(ROOT) != (args.commit, False):
        raise RuntimeError("Checkout changed while compiling Next Dev")
    if windows:
        forms = ["windows-zip", "windows-setup"] if args.windows_setup else ["windows-zip"]
    elif linux:
        forms = ["linux-extracted", "linux-appimage"] if runtime else ["linux-extracted"]
    else:
        forms = ["macos-app"]
    receipt = dict(schema=1, stage="offline-unsigned", release_eligible=False, channel="dev",
                   version=args.version, commit=args.commit, build=args.build, target=args.target,
                   toolchain=toolchain, rust_host=rustc["host"], source_tree_sha256=sources,
                   sdk_manifest_sha256=args.sdk_manifest_sha256,
                   appimage_runtime_sha256=args.appimage_runtime_sha256, assemblies={}, artifacts={})
    with install._prepare(output, "dev-build.json") as work:
        artifacts = work / "artifacts"
        artifacts.mkdir()
        with tempfile.TemporaryDirectory(prefix="", dir=work) as tmp:
            inputs = Path(tmp)
            base = install.identity(args.target, forms[0], "dev")
            receipt["unsigned"] = _next_inputs(inputs, base, binaries, sdk, manifest)
            for form in forms:
                offers = args.open_with if form != "windows-zip" else ()
                item = install.identity(args.target, form, "dev", open_with=offers)
                if form == "linux-appimage":
                    license_data = install._small(ROOT / "Resources/NextInstall/type2-runtime.LICENSE")
                    install._write(inputs / item["compliance"] / "type2-runtime.LICENSE", license_data)
                records = {}
                worker, _ = install.pdf_paths(item)
                for path in sorted(inputs.rglob("*")):
                    if path.is_file():
                        name = path.relative_to(inputs).as_posix()
                        executable = name in (item["executable"], worker) or name.endswith(".dylib")
                        records[name] = _next_record(path, executable)
                inventory = install.encode(dict(schema=1, identity=item, build=args.build, commit=args.commit,
                                                version=args.version, files=records))
                pin = hashlib.sha256(inventory).hexdigest()
                build_file = work / "inventory.json"
                install._write(build_file, inventory)
                staging = work / form
                index = install.stage(inputs, build_file, pin, staging)
                build_file.unlink()
                receipt["assemblies"][form] = dict(build_sha256=pin, program_tree_sha256=index["program_tree_sha256"],
                                                    startup_checked=native)
                receipt["artifacts"].update(_next_export(staging, index, args, artifacts, native))
                if install.verify(staging, pin) != index:
                    raise RuntimeError("Next Dev assembly changed during packaging")
        if source_state(ROOT) != (args.commit, False) or _next_sources(args.commit) != sources:
            raise RuntimeError("Checkout changed during Next Dev packaging")
        install._inventory(artifacts, receipt["artifacts"])
        install._write(work / "dev-build.json", install.encode(receipt))
    print(install.encode(receipt).decode(), end="")


def _next_record(path, executable=False):
    with install._open(path, install.MAX_PACKAGE) as stream:
        size = os.fstat(stream.fileno()).st_size
        if not size:
            raise RuntimeError("Empty Next Dev package file")
        return dict(size=size, sha256=hashlib.file_digest(stream, "sha256").hexdigest(), executable=executable)


def _next_inputs(inputs, item, binaries, sdk, manifest):
    """Only the two ordinary Cargo products and their verified runtime closure enter staging."""
    executable = inputs / item["executable"]
    worker, digest = (inputs / name for name in install.pdf_paths(item))
    executable.parent.mkdir(parents=True, exist_ok=True)
    unsigned = {}
    for destination in (executable, worker):
        binary = binaries / destination.name
        if binary.is_symlink() or not binary.is_file():
            raise RuntimeError("Missing ordinary Next Dev build product")
        # Cargo may hard-link its own build cache. Only modify a private copy.
        unsigned[binary.name] = sha(binary)
        shutil.copyfile(binary, destination)
        if sha(destination) != unsigned[binary.name]:
            raise RuntimeError("Build product changed during Next Dev packaging")
        destination.chmod(0o755)
    if item["platform"] == "windows":
        windows_dependencies(executable, sdk / "prefix", manifest, inputs, standalone_executables=[worker])
    elif item["platform"] == "macos":
        frameworks = inputs / "Contents/Frameworks"
        frameworks.mkdir()
        mac_dependencies(executable, sdk / "prefix", manifest, frameworks, item["arch"], standalone_executables=[worker])
        if not list(frameworks.glob("libmpv*.dylib")):
            raise RuntimeError("No packaged media runtime in Next Dev application")
        # install_name_tool and strip invalidate the linker-generated code
        # directories required by Apple Silicon. No keychain or identity is used.
        for binary in [*sorted(frameworks.iterdir()), worker, executable]:
            run(["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", binary])
            run(["/usr/bin/codesign", "--verify", "--strict", binary])
    install._write(digest, (sha(worker) + "\n").encode())
    compliance = inputs / item["compliance"]
    install._write(compliance / "LICENSE-MIT", install._small(ROOT / "LICENSE-MIT"))
    for font in ("IBMPlexMono", "SpaceGrotesk"):
        name = font + "-OFL.txt"
        install._write(compliance / "font-licenses" / name, install._small(ROOT / "Resources/Fonts" / name))
    if sdk:
        materials = sdk / "compliance"
        for name in ("NOTICES.txt", "sources.lock.json"):
            install._write(compliance / name, install._small(materials / name))
        # Preserve all notice bytes and their relative names. Flatten each
        # source into a document to stay within Win32 installation path limits.
        for name in sorted(manifest["sources"]):
            base = install._directory(materials / "licenses" / name)
            notices = []
            for path in sorted(base.rglob("*")):
                if path.is_symlink():
                    raise RuntimeError("Unexpected link in SDK licenses")
                if path.is_file():
                    notices.extend([path.relative_to(base).as_posix().encode(), install._small(path)])
            if not notices:
                raise RuntimeError("Missing media SDK license")
            install._write(compliance / "licenses" / (name + ".txt"), b"\n".join(notices))
        archive = _next_record(materials / "corresponding-source.tar.gz")
        target = item["platform"] + "-" + item["arch"]
        lock = json.loads((ROOT / "scripts/release/media-sdk-prebuilt.lock.json").read_bytes())
        source = dict(archive=lock["targets"][target], member="media-sdk/compliance/corresponding-source.tar.gz",
                      sha256=archive["sha256"], size=archive["size"])
        install._write(compliance / "media-source.json", install.encode(source))
    return unsigned


def _check_appimage_runtime(path, digest):
    with install._open(path, 16 << 20) as source:
        header = source.read(64)
        source.seek(0)
        if hashlib.file_digest(source, "sha256").hexdigest() != digest:
            raise ValueError("AppImage runtime digest mismatch")
        install._native(header, {"platform": "linux"})
        offset, width, count = struct.unpack_from("<Q10xHH", header, 40)
        if (header[8:11] != b"AI\x02" or width != 64 or not count
                or offset + width * count != os.fstat(source.fileno()).st_size):
            raise ValueError("Expected a standalone x86_64 Type 2 AppImage runtime")


def _next_appimage(appdir, path, args, scratch):
    """Append the filesystem at the exact ELF boundary, then read it back without executing the runtime."""
    fs = scratch / "filesystem"
    epoch = str(json.loads(_media.LOCK.read_bytes())["source_date_epoch"])
    # squashfs-tools rejects -mkfs-time/-all-time if SOURCE_DATE_EPOCH is also set.
    env = {k: v for k, v in os.environ.items() if k != "SOURCE_DATE_EPOCH"}
    run(["mksquashfs", appdir, fs, "-noappend", "-all-root", "-no-xattrs", "-no-progress",
         "-mkfs-time", epoch, "-all-time", epoch], env=env)
    with path.open("xb") as target:
        with install._open(args.appimage_runtime, 16 << 20) as runtime:
            offset = os.fstat(runtime.fileno()).st_size
            install._stream(runtime, dict(size=offset, sha256=args.appimage_runtime_sha256), target)
        with install._open(fs, install.MAX_PACKAGE) as source:
            if source.read(4) != b"hsqs":
                raise ValueError("Missing AppImage SquashFS filesystem")
            source.seek(0)
            shutil.copyfileobj(source, target)
    path.chmod(0o755)
    root = scratch / "squashfs-root"
    run(["unsquashfs", "-no-progress", "-offset", str(offset), "-d", root, path])
    return root


def _next_startup(root, index, scratch):
    """Run the fresh, locally built copy only. Never launch an externally supplied archive."""
    item = index["identity"]
    executable = root / ("AppRun" if item["platform"] == "linux" else item["executable"])
    private = scratch / "home"
    private.mkdir(mode=0o700)
    env = {k: str(private) for k in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                                    "XDG_DATA_HOME", "XDG_CACHE_HOME", "TMPDIR", "TEMP", "TMP")}
    if item["install_type"] == "windows-setup":
        env["LOCALAPPDATA"] = str(scratch / "local")
    env.update({k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "WINDIR", "SYSTEMDRIVE")})
    if os.name == "nt":
        env["PATH"] = str(Path(env["SYSTEMROOT"]) / "System32")
    else:
        env["PATH"] = "/usr/bin:/bin"

    def query(*options):
        return subprocess.run([executable, *options], cwd=private, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=60, text=True, encoding="utf-8", errors="replace")

    startup = query("--check-startup")
    status = query("--update-status")
    # Extracted AppImages report manual installation, even with a packaged image policy.
    form = "linux-extracted" if item["platform"] == "linux" else item["install_type"]
    required = {"channel=dev", f"install-type={form}", f"version={index['version']}", f"build={index['build']}",
                "scope=local-policy-only", "signature=unsigned", "package-policy=disabled", "install=blocked"}
    if (startup.returncode or startup.stdout.strip() != "iris-next-dev: startup ok, idle, closed"
            or status.returncode or not required.issubset(status.stdout.split())):
        raise RuntimeError("Next Dev startup or offline policy check failed")
    # These are fresh disposable program copies. The portable parent must
    # survive independently of the program and may never consume old files.
    data = root.parent / item["portable_profile"].removeprefix("BESIDE/")
    if query("--portable", "--verify-profile").returncode != 1 or os.path.lexists(data):
        raise RuntimeError("Portable verification created or adopted an unexpected profile")
    install._write(data, b"occupied")
    if query("--portable", "--init-profile").returncode != 1 or install._small(data) != b"occupied":
        raise RuntimeError("Portable initialization replaced an occupied location")
    data.unlink()
    initialized = query("--portable", "--init-profile")
    profile = data / "iris-next-portable"
    if initialized.returncode or initialized.stdout.strip() != "iris-next: profile initialized":
        raise RuntimeError("Next Dev portable profile initialization failed")
    marker = install._small(profile / "profile.id")
    library = _next_record(profile / "library.sqlite3")
    verified = query("--portable", "--verify-profile")
    if (verified.returncode or verified.stdout.strip() != "iris-next: profile verified"
            or not re.fullmatch(rb"iris-next-v1\n[1-9][0-9]{0,18}\n", marker)
            or install._small(profile / "profile.id") != marker or _next_record(profile / "library.sqlite3") != library
            or any(private.rglob("profile.id"))):
        raise RuntimeError("Next Dev portable profile moved or changed during verification")
    # Losing the policy must stop even a startup-only launch. This also detects
    # accidental reuse of an ordinary cargo binary without the compiled pin.
    (root / item["compliance"] / "next-install.json").rename(scratch / "removed-policy")
    if query("--check-startup").returncode != 1:
        raise RuntimeError("Next Dev missing-policy launch was not blocked")


def _next_export(staging, index, args, artifacts, native):
    item = index["identity"]
    form = item["install_type"]
    stem = install.artifact_stem(index)
    appdir = install._payload(staging, index)
    records = {}
    prefix = "payload/" + item["root"] + "/"
    files = {key.removeprefix(prefix): row for key, row in index["files"].items() if key.startswith(prefix)}
    with tempfile.TemporaryDirectory(prefix="", dir=artifacts.parent) as temp:
        scratch = Path(temp)
        if form == "linux-appimage":
            path = artifacts / (stem + ".AppImage")
            check = _next_appimage(appdir, path, args, scratch)
            records[path.name] = _next_record(path, True)
        else:
            parent = scratch / "local/Programs" if form == "windows-setup" else scratch
            check = parent / item["root"]
            install._materialize(staging, index, check, files)
        install._inventory(check, files)
        if native:
            _next_startup(check, index, scratch)
        if form == "windows-setup":
            path = artifacts / (stem + "-setup.exe")
            run([_inno_compiler(), "/O" + str(artifacts), staging / "windows.iss"])
            with install._open(path, install.MAX_PACKAGE) as stream:
                if stream.read(2) != b"MZ":
                    raise ValueError("Expected a Next Dev Inno installer")
            records[path.name] = _next_record(path)
        if form == "macos-app":
            path = artifacts / (stem + ".dmg")
            run(["/usr/bin/hdiutil", "create", "-format", "UDZO", "-fs", "HFS+", "-volname", item["name"],
                 "-srcfolder", appdir.parent, path])
            run(["/usr/bin/hdiutil", "verify", path])
            path.chmod(0o644)
            records[path.name] = _next_record(path)
        if form in install.ZIP_FORMS or form == "linux-extracted":
            name = stem + (".AppDir.tar.gz" if form == "linux-extracted" else ".zip")
            records[name] = index["files"][name]
            install._copy_files(staging, artifacts, {name: records[name]})
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--sdk", type=Path, help="Path to verified media SDK (required for distribution phases)")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--version", required=True, help="Must match the authorized 0.0.x workspace version")
    parser.add_argument("--mode", choices=["local", "release"], help="Distribution signing mode (required for distribution phases)")
    parser.add_argument("--commit", help="Full trusted commit SHA (required for --prepare-iris-only/--next-dev, optional pin for distribution phases)")
    parser.add_argument("--target", choices=RUST_TARGETS, help="Next Dev build target")
    parser.add_argument("--build", type=int, help="Next Dev build number, 1 through 65535")
    parser.add_argument("--sdk-manifest-sha256", help="Independent pin of the Next Dev media SDK manifest")
    parser.add_argument("--windows-setup", action="store_true", help="Also compile the Next Dev Inno installer")
    parser.add_argument("--appimage-runtime", type=Path, help="Offline Linux x86_64 Type 2 runtime file")
    parser.add_argument("--appimage-runtime-sha256", help="Independent SHA-256 of the Type 2 runtime")
    parser.add_argument("--open-with", action="append", default=[], choices=sorted(install.OPEN_WITH),
                        help="Offer one media type in the Next Dev package. Repeat for additional types.")
    parser.add_argument("--resume", action="store_true", help="Resume only when application and SDK inputs are unchanged")
    phases = parser.add_mutually_exclusive_group()
    phases.add_argument("--next-dev", action="store_true", help="Build only isolated, unsigned Next Dev test files")
    phases.add_argument("--prepare-iris-only", action="store_true", help="Verify and archive the clean application source only")
    phases.add_argument("--prepare-rust-only", action="store_true", help="Run cargo-deny and collect deterministic Rust notices/source archive without an SDK")
    phases.add_argument("--prepare-only", action="store_true", help="Compile and collect unsigned release inputs without signing credentials")
    phases.add_argument("--verify-media-only", action="store_true", help="Execute deferred media SDK runtime verification on the native target host without signing credentials; requires --resume")
    phases.add_argument("--finalize-unsigned", action="store_true", help="Merge deferred Rust source/license gate and execute deferred media runtime verification without signing credentials; requires --resume")
    phases.add_argument("--package-only", action="store_true", help="Package completed preparation without invoking Cargo; requires --resume")
    parser.add_argument("--reuse-rust", type=Path, help="Reuse verified Rust source/license artifacts from a prior package output")
    parser.add_argument("--defer-media-verify", action="store_true", help="Defer media SDK runtime verification until --verify-media-only or --finalize-unsigned with --resume (only allowed with --prepare-only)")
    parser.add_argument("--defer-rust-source", action="store_true", help="Defer Rust license gate, notices, and vendor archive reuse until --finalize-unsigned --resume --reuse-rust (only allowed with --prepare-only)")
    parser.add_argument("--defer-official-plugins", action="store_true", help="Defer canonical official Wasm plugin verification until --finalize-unsigned --resume with IRIS_VERIFIED_OFFICIAL_PLUGINS (only allowed with --prepare-only)")
    parser.add_argument("--warm-cache-only", action="store_true", help="Verify SDK and compile release binary to warm Cargo cache without writing checkpoints or source archives (only allowed with --prepare-only --defer-rust-source --defer-official-plugins)")
    args = parser.parse_args()
    # Remove all continuity inputs before even a verification subprocess can inherit them.
    continuity = macos_identity.take_identity(
        allowed=sys.platform == "darwin" and args.mode == "local" and args.resume and args.package_only
    )
    with (ROOT / "Cargo.toml").open("rb") as file:
        workspace_version = tomllib.load(file)["workspace"]["package"]["version"]
    if not re.fullmatch(r"0\.0\.(0|[1-9][0-9]*)", args.version) or args.version != workspace_version:
        parser.error(f"only the current 0.0.x workspace version ({workspace_version}) is authorized")
    if args.next_dev:
        _next_dev(args, parser)
        return
    if (args.target is not None or args.build is not None or args.sdk_manifest_sha256 is not None
            or args.windows_setup or args.appimage_runtime is not None or args.appimage_runtime_sha256 is not None
            or args.open_with):
        parser.error("Next Dev build options require --next-dev")
    if args.defer_media_verify and not args.prepare_only:
        parser.error("--defer-media-verify is only allowed with --prepare-only")
    if args.defer_rust_source and not args.prepare_only:
        parser.error("--defer-rust-source is only allowed with --prepare-only")
    if args.defer_official_plugins and not args.prepare_only:
        parser.error("--defer-official-plugins is only allowed with --prepare-only")
    if args.warm_cache_only:
        if not (args.prepare_only and args.defer_rust_source and args.defer_official_plugins):
            parser.error("--warm-cache-only requires --prepare-only --defer-rust-source --defer-official-plugins")
        if args.resume:
            parser.error("--warm-cache-only cannot be combined with --resume")
    if args.defer_rust_source and args.reuse_rust is not None:
        parser.error("--defer-rust-source cannot be combined with --reuse-rust")
    if args.prepare_iris_only:
        if (not COMMIT.fullmatch(args.commit or "") or args.mode == "release" or args.sdk is not None
                or args.resume or args.reuse_rust is not None):
            parser.error("--prepare-iris-only requires --commit and cannot sign, use an SDK or resume")
    else:
        if args.commit is not None and not COMMIT.fullmatch(args.commit):
            parser.error("expected a full commit SHA for --commit")
        if args.prepare_rust_only:
            if args.reuse_rust is not None:
                parser.error("--reuse-rust cannot be combined with --prepare-rust-only")
        else:
            if args.sdk is None:
                parser.error("--sdk is required for distribution phases")
            if args.mode is None:
                parser.error("--mode is required for distribution phases")
    if args.verify_media_only:
        if not args.resume:
            parser.error("--verify-media-only requires --resume")
        if args.reuse_rust is not None:
            parser.error("--reuse-rust cannot be combined with --verify-media-only")
    if args.finalize_unsigned and not args.resume:
        parser.error("--finalize-unsigned requires --resume")
    if args.mode == "release" and not (
        args.prepare_only or args.package_only or args.prepare_rust_only
        or args.verify_media_only or args.finalize_unsigned
    ):
        parser.error("Release requires --prepare-only followed by --resume --package-only")
    if args.prepare_iris_only:
        prepare_iris_only(args.output, args.commit)
        return
    output = args.output.resolve()
    if args.prepare_rust_only:
        prepare_rust_only(output, args.version, args.mode, args.resume, parser, commit=args.commit)
        return
    if args.verify_media_only or args.finalize_unsigned:
        present_signing = [name for name in SIGNING_ENV if os.environ.get(name)]
        if present_signing:
            raise RuntimeError(
                "Refusing to run media runtime verification with signing credentials present: "
                + ", ".join(present_signing)
            )
    sdk = args.sdk.resolve()
    compliance = sdk / "compliance"
    manifest = json.loads((compliance / "build-manifest.json").read_text(encoding="utf-8"))
    media_archive = media_source(compliance, manifest)
    media_digest = sha(media_archive)
    prefix = sdk / "prefix"
    windows = manifest["target"] == "windows-x86_64"
    if (windows and os.name != "nt") or (not windows and sys.platform != "darwin"):
        parser.error("Package on the target OS (Windows MSVC or native macOS)")
    if output.exists() and not args.resume:
        parser.error("Use a fresh output directory or --resume")
    checkout_commit = _require_clean_checkout(args.commit, required=args.commit is not None)
    if args.warm_cache_only:
        verify_sdk_inputs(prefix, manifest)
        env = {key: value for key, value in os.environ.items() if key not in SIGNING_ENV}
        target = RUST_TARGETS[manifest["target"]]
        cargo_target = Path(env.get("CARGO_TARGET_DIR", str(output / "cargo-target"))).resolve()
        env["CARGO_TARGET_DIR"] = str(cargo_target)
        build_cmd = release_build_command(target, prefix, env)
        run(build_cmd, ROOT, env)
        if checkout_commit is not None:
            _require_clean_checkout(checkout_commit, required=True, message="Checkout changed during cache warm build")
        return
    checkpoint = output / "package-checkpoint.json"
    identity = {"application": _verified_application_inputs(checkout_commit),
                "sdk_manifest": sha(compliance / "build-manifest.json"),
                "mode": args.mode, "version": args.version, "target": manifest["target"],
                "media_source": media_digest}
    if checkout_commit is not None:
        identity["commit"] = checkout_commit
    state = {"identity": identity}
    if checkpoint.exists():
        state = json.loads(checkpoint.read_text(encoding="utf-8"))
        if state.get("identity") != identity:
            parser.error("Application, SDK, mode or version changed; refusing stale package resume")
    elif args.resume:
        parser.error("No package checkpoint exists")
    if args.verify_media_only and not (
        state.get("prepared") and state.get("build") and state.get("license_gate")
        and not state.get("rust_source_deferred")
        and not state.get("official_plugins_deferred")
    ):
        parser.error("--verify-media-only requires --resume and completed preparation")
    if args.finalize_unsigned:
        if not (state.get("prepared") and state.get("build")):
            parser.error("--finalize-unsigned requires --resume and completed preparation")
        needs_rust = (
            bool(state.get("rust_source_deferred"))
            or not (state.get("license_gate") and state.get("rust_notices") and state.get("rust_source"))
        )
        if needs_rust and args.reuse_rust is None:
            raise RuntimeError("Deferred Rust source is missing; pass --reuse-rust with --finalize-unsigned --resume")
        if state.get("official_plugins_deferred") and not os.environ.get("IRIS_VERIFIED_OFFICIAL_PLUGINS", "").strip():
            raise RuntimeError("Deferred official plugin verification requires IRIS_VERIFIED_OFFICIAL_PLUGINS")
    if args.package_only:
        if not (
            state.get("prepared") and state.get("build") and state.get("license_gate")
            and state.get("rust_notices") and state.get("rust_source")
            and not state.get("rust_source_deferred")
            and not state.get("official_plugins_deferred")
        ):
            parser.error("--package-only requires --resume and completed preparation")
        if not state.get("runtime_verification"):
            raise RuntimeError(
                "Completed media runtime verification is missing; run --verify-media-only or --finalize-unsigned with --resume before packaging"
            )
    # Verify the entire SDK before compiling, including import libraries and headers.
    verify_sdk_inputs(prefix, manifest)
    built = output / "unsigned" / ("iris.exe" if windows else "iris")
    built_updater = (output / "unsigned" / "iris-updater.exe") if windows else None
    built_pdf_worker = output / "unsigned" / ("iris-pdf-worker.exe" if windows else "iris-pdf-worker")
    prepared = output / "unsigned"
    if args.verify_media_only or args.finalize_unsigned:
        if not built.is_file() or sha(built) != state["build"]:
            raise RuntimeError("Completed unsigned application changed or disappeared")
        if built_updater is not None and (not built_updater.is_file() or sha(built_updater) != state.get("updater_build")):
            raise RuntimeError("Completed unsigned updater helper changed or disappeared")
        if not built_pdf_worker.is_file() or sha(built_pdf_worker) != state.get("pdf_worker_build"):
            raise RuntimeError("Completed unsigned PDF worker changed or disappeared")
        if tree_hashes(prepared) != state["prepared"]:
            raise RuntimeError("Completed unsigned package inputs changed or disappeared")
    output.mkdir(parents=True, exist_ok=args.resume)
    if not args.resume:
        save_checkpoint(checkpoint, state)
    runtime_evidence = output / "media-runtime-verification.json"
    if args.defer_media_verify:
        if state.get("runtime_verification"):
            if not runtime_evidence.is_file() or sha(runtime_evidence) != state["runtime_verification"]:
                raise RuntimeError("Completed media runtime verification changed or disappeared")
        elif runtime_evidence.exists():
            raise RuntimeError("Unexpected unrecorded media runtime verification file when --defer-media-verify is set")
    elif not state.get("runtime_verification") and not args.package_only:
        verification_env = {key: value for key, value in os.environ.items() if key not in SIGNING_ENV}
        if not windows:
            verification_env["DYLD_LIBRARY_PATH"] = str(prefix / "lib")
        # libuavs3d prints its build identity to stdout when a decoder is created.
        # Keep native diagnostics out of the machine-readable release evidence.
        with tempfile.TemporaryDirectory(prefix="iris-runtime-") as tmp:
            report = Path(tmp) / "report.json"
            run([sys.executable, Path(__file__).with_name("verify-media.py"), "--sdk", sdk,
                 "--report", report], env=verification_env)
            verification = json.loads(report.read_text(encoding="utf-8"))
        if verification["target"] != manifest["target"] or not verification["avs3"]:
            raise RuntimeError("Missing or mismatched media runtime evidence")
        runtime_evidence.write_text(json.dumps(verification, indent=2) + "\n", encoding="utf-8", newline="\n")
        state["runtime_verification"] = sha(runtime_evidence)
        save_checkpoint(checkpoint, state)
    elif not state.get("runtime_verification") or not runtime_evidence.is_file() or sha(runtime_evidence) != state["runtime_verification"]:
        raise RuntimeError("Completed media runtime verification changed or disappeared")
    if args.verify_media_only:
        return
    if args.finalize_unsigned:
        if state.get("official_plugins_deferred"):
            verify_env = {key: value for key, value in os.environ.items() if key not in SIGNING_ENV}
            verify_official_plugins(verify_env, output, no_build=True)
            state.pop("official_plugins_deferred", None)
            save_checkpoint(checkpoint, state)
        notices = prepared / "compliance"
        archive_dir = prepared / "source"
        needs_rust = (
            bool(state.get("rust_source_deferred"))
            or not (state.get("license_gate") and state.get("rust_notices") and state.get("rust_source"))
        )
        if needs_rust:
            if args.reuse_rust is None:
                raise RuntimeError("Deferred Rust source is missing; pass --reuse-rust with --finalize-unsigned --resume")
            notices.mkdir(exist_ok=True)
            archive_dir.mkdir(exist_ok=True)
            reuse_rust(
                args.reuse_rust.resolve(),
                state,
                notices,
                archive_dir,
                source_date_epoch=manifest["source_date_epoch"],
            )
            state.pop("rust_source_deferred", None)
            state["prepared"] = tree_hashes(prepared)
            save_checkpoint(checkpoint, state)
        else:
            rust_archive = archive_dir / "rust-corresponding-source.tar.gz"
            if not rust_archive.is_file() or sha(rust_archive) != state.get("rust_source"):
                raise RuntimeError("Completed corresponding source archive changed: rust-corresponding-source.tar.gz")
        return
    env = {key: value for key, value in os.environ.items() if key not in SIGNING_ENV}
    target = RUST_TARGETS[manifest["target"]]
    build_cmd = release_build_command(target, prefix, env)
    cargo_target = Path(env.get("CARGO_TARGET_DIR", str(output / "cargo-target"))).resolve()
    env["CARGO_TARGET_DIR"] = str(cargo_target)
    if not state.get("build"):
        if args.defer_official_plugins:
            state["official_plugins_deferred"] = True
            save_checkpoint(checkpoint, state)
        else:
            verify_official_plugins(env, output)
            state.pop("official_plugins_deferred", None)
        run(build_cmd, ROOT, env)
        built.parent.mkdir(exist_ok=True)
        if windows:
            thumbnails.windows(prefix, prepared, env)
        else:
            thumbnails.macos(prefix, prepared, manifest["target"].removeprefix("macos-"), args.version, env)
        shutil.copy2(cargo_target / target / "release" / built.name, built)
        state["build"] = sha(built)
        if built_updater is not None:
            shutil.copy2(cargo_target / target / "release" / built_updater.name, built_updater)
            state["updater_build"] = sha(built_updater)
        shutil.copy2(cargo_target / target / "release" / built_pdf_worker.name, built_pdf_worker)
        state["pdf_worker_build"] = sha(built_pdf_worker)
        save_checkpoint(checkpoint, state)
    elif not built.is_file() or sha(built) != state["build"]:
        raise RuntimeError("Completed unsigned application changed or disappeared")
    elif built_updater is not None and (not built_updater.is_file() or sha(built_updater) != state.get("updater_build")):
        raise RuntimeError("Completed unsigned updater helper changed or disappeared")
    elif not built_pdf_worker.is_file() or sha(built_pdf_worker) != state.get("pdf_worker_build"):
        raise RuntimeError("Completed unsigned PDF worker changed or disappeared")
    notices = prepared / "compliance"
    archive_dir = prepared / "source"
    if not state.get("prepared"):
        notices.mkdir(exist_ok=True)
        archive_dir.mkdir(exist_ok=True)
        shutil.copytree(compliance, notices, dirs_exist_ok=True,
                        ignore=shutil.ignore_patterns(".DS_Store", "corresponding-source.tar.gz"))
        font_licenses = notices / "font-licenses"
        font_licenses.mkdir(exist_ok=True)
        for ofl in sorted((ROOT / "Resources/Fonts").glob("*-OFL.txt")):
            shutil.copy2(ofl, font_licenses / ofl.name)
        if args.defer_rust_source:
            state["rust_source_deferred"] = True
            save_checkpoint(checkpoint, state)
            if not state.get("iris_source"):
                application_source(notices)
            archive_specs = (("iris-source", "iris-corresponding-source.tar.gz", "iris_source"),)
        else:
            if args.reuse_rust and not state.get("rust_notices"):
                reuse_rust(
                    args.reuse_rust.resolve(),
                    state,
                    notices,
                    archive_dir,
                    source_date_epoch=manifest["source_date_epoch"],
                )
                save_checkpoint(checkpoint, state)
            if not state.get("license_gate"):
                run(["cargo", "deny", "--locked", "check", "advisories", "licenses", "bans", "sources"], ROOT, env)
                state["license_gate"] = True
                save_checkpoint(checkpoint, state)
            rust_notices(notices, env, checkpoint, state)
            if not state.get("iris_source"):
                application_source(notices)
            archive_specs = (
                ("rust-vendor", "rust-corresponding-source.tar.gz", "rust_source"),
                ("iris-source", "iris-corresponding-source.tar.gz", "iris_source"),
            )
        for directory, archive, flag in archive_specs:
            target_archive = archive_dir / archive
            if not state.get(flag):
                source_archive(notices / directory, target_archive, manifest["source_date_epoch"])
                if flag == "rust_source":
                    verify_rust_materials(target_archive, notices, identity["application"])
                state[flag] = sha(target_archive)
                save_checkpoint(checkpoint, state)
            elif not target_archive.is_file() or sha(target_archive) != state[flag]:
                raise RuntimeError("Completed corresponding source archive changed: " + archive)
            if (notices / directory).exists():
                shutil.rmtree(notices / directory)
        if checkout_commit is not None:
            _require_clean_checkout(
                checkout_commit,
                required=True,
                message="Checkout changed during package preparation",
            )
            if _verified_application_inputs(checkout_commit) != identity["application"]:
                raise RuntimeError("Checkout source inputs changed during package preparation")
        state["prepared"] = tree_hashes(prepared)
        save_checkpoint(checkpoint, state)
    elif tree_hashes(prepared) != state["prepared"]:
        raise RuntimeError("Completed unsigned package inputs changed or disappeared")
    if args.prepare_only:
        return

    release = args.mode == "release"
    if release:
        required = SIGNING_ENV[:3] if windows else SIGNING_ENV[3:5]
        for name in required:
            if not os.environ.get(name):
                raise RuntimeError("Signed release requires " + name)
    artifact = f"Iris-{args.version}-{manifest['target']}"
    stage = output / "stage"
    payload = stage / ("Iris" if windows else "Iris.app")
    packaged_notices = payload / ("compliance" if windows else "Contents/Resources/compliance")
    sources = {file.name: file for file in sorted(archive_dir.glob("*.tar.gz"))}
    sources[media_archive.name] = media_archive
    source_names = {name: f"{artifact}.{name}" for name in sources}
    if not windows and not release and state.get("distributions") and not state.get("payload"):
        raise RuntimeError("Completed distributions require a signed payload checkpoint")
    if state.get("payload"):
        if tree_hashes(stage) != state["payload"]:
            raise RuntimeError("Completed signed package payload changed or disappeared")
        package = state["manifest"]
        if not windows:
            if not release:
                signing = CONTINUITY_SIGNING if continuity is not None else AD_HOC_SIGNING
                expected = continuity.sha256 if continuity is not None else None
                if (package.get("signing") != signing or package.get("signing_certificate_sha256") != expected
                        or package.get("mode") != args.mode or package.get("notarization") != "not-requested"):
                    raise RuntimeError("macOS signing identity changed since the payload checkpoint")
                sealed = json.loads((packaged_notices / "package-manifest.json").read_text(encoding="utf-8"))
                if sealed != package:
                    raise RuntimeError("Signed package manifest differs from its checkpoint")
            verify_macos_signature(payload, continuity)
            if release:
                run(["xcrun", "stapler", "validate", payload])
        # The checkpoint covers the payload tree, not an earlier smoke receipt.
        check_plugin_runtime(payload, windows, output)
    else:
        if stage.exists():
            shutil.rmtree(stage)
        executable, frameworks = stage_payload(
            payload, built, windows, args.version, updater=built_updater, pdf_worker=built_pdf_worker
        )
        thumbnails.stage(prepared, payload, windows)
        shutil.copytree(notices, packaged_notices)
        (packaged_notices / "CORRESPONDING-SOURCE.txt").write_text(
            "Full third-party license notices, pinned upstream revisions (sources.lock.json), and\n"
            "build configuration are embedded in this compliance/ directory.\n"
            "Download these exact corresponding source archives from the same GitHub Release as\n"
            "this Iris distribution:\n"
            + "".join(f"{sha(sources[name])}  {filename}\n" for name, filename in sorted(source_names.items())),
            encoding="utf-8",
            newline="\n",
        )
        graph = windows_dependencies(
            executable, prefix, manifest, frameworks,
            standalone_executables=(
                payload / "iris-updater.exe",
                payload / "iris-pdf-worker.exe",
                payload / thumbnails.SERVER,
                payload / thumbnails.CONTROL,
            ),
        ) if windows else mac_dependencies(
            executable, prefix, manifest, frameworks, manifest["target"].removeprefix("macos-"),
            standalone_executables=(payload / "Contents/MacOS/iris-pdf-worker",),
        )
        if windows:
            thumbnails.check_windows_media(prefix, payload)
        else:
            thumbnails.check_frameworks(payload, graph)
        package = sign_payload(payload, executable, frameworks, packaged_notices, graph,
                               target, args.mode, args.version, windows, output, continuity=continuity)
        # Execute the actual staged/signed host before notarizing or checkpointing.
        # A codesign verification alone cannot prove that the pulley64 plugin runtime boots cleanly.
        check_plugin_runtime(payload, windows, output)
        notarize_payload(payload, package, windows, release, output)
        state.update(payload=tree_hashes(stage), manifest=package)
        save_checkpoint(checkpoint, state)
    zip_path = output / (artifact + ".zip")
    if not completed_file(state, zip_path):
        zip_path.unlink(missing_ok=True)
        if windows:
            with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED, strict_timestamps=False) as archive:
                for file in sorted(payload.rglob("*")):
                    if file.is_file():
                        archive.write(file, file.relative_to(stage))
        else:
            run(["ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", payload, zip_path])
        record_file(state, checkpoint, zip_path)

    setup = output / (artifact + ("-setup.exe" if windows else ".dmg"))
    if not completed_file(state, setup):
        setup.unlink(missing_ok=True)
        if windows:
            build_installer(payload, output, artifact, args.version, release)
        else:
            create_macos_dmg(payload, setup)
            if release:
                run(["codesign", "--sign", os.environ["IRIS_MAC_SIGN_IDENTITY"], "--timestamp", setup])
                run(["codesign", "--verify", "--strict", setup])
                notarize(setup, setup, output / "notary-dmg-result.json")
        record_file(state, checkpoint, setup)
    elif release:
        if windows:
            run([_windows_signtool(), "verify", "/pa", "/all", setup])
        else:
            run(["codesign", "--verify", "--strict", setup])
            run(["xcrun", "stapler", "validate", setup])

    for name, file in sources.items():
        shutil.copy2(file, output / source_names[name])
    for binary in (zip_path, setup):
        bundle = {**package, "binary_sha256": state["distributions"][binary.name], "media_build": manifest,
                  "corresponding_source": source_names}
        if release and not windows and binary == setup:
            bundle["disk_image_notarization"] = "accepted-and-stapled"
        (output / (binary.name + ".build-manifest.json")).write_text(
            json.dumps(bundle, indent=2) + "\n", encoding="utf-8", newline="\n"
        )
    if checkout_commit is not None:
        _require_clean_checkout(
            checkout_commit,
            required=True,
            message="Checkout changed during packaging",
        )
        if _verified_application_inputs(checkout_commit) != identity["application"]:
            raise RuntimeError("Checkout source inputs changed during packaging")
    distributed = write_distribution_checksums(
        output,
        artifact,
        [
            zip_path,
            setup,
            *(output / name for name in source_names.values()),
            *(output / (binary.name + ".build-manifest.json") for binary in (zip_path, setup)),
        ],
    )
    print("Packaged:", output, "signing:", package["signing"], "notarization:", package["notarization"])
    return distributed


def write_distribution_checksums(output: Path, artifact: str, expected: list[Path]) -> list[Path]:
    """Hash only the explicitly produced distribution files and fail closed on stray same-prefix entries."""
    resolved_output = output.resolve()
    distributed: list[Path] = []
    seen_names: set[str] = set()
    for path in expected:
        if path.parent.resolve() != resolved_output:
            raise RuntimeError(f"Expected distribution file outside output directory: {path}")
        if path.is_symlink() or not path.is_file():
            raise RuntimeError(f"Expected distribution file missing or not a regular file: {path}")
        if path.name in seen_names:
            raise RuntimeError(f"Duplicate expected distribution file: {path.name}")
        seen_names.add(path.name)
        distributed.append(path)
    stray = sorted(
        entry.name
        for entry in output.iterdir()
        if entry.name.startswith(artifact) and entry.name not in seen_names
    )
    if stray:
        raise RuntimeError(
            f"Unexpected same-prefix files in output directory for {artifact}: {', '.join(stray)}"
        )
    distributed.sort(key=lambda p: p.name)
    distributed_digests = _hash_files(distributed)
    (output / "SHA256SUMS").write_text(
        "".join(f"{distributed_digests[p]}  {p.name}\n" for p in distributed),
        encoding="utf-8",
        newline="\n",
    )
    return distributed


if __name__ == "__main__":
    main()
