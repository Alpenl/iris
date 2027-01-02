"""Reproduce the two shipped guests with the original, unmodified builder.

A 0.0.10 host can still consume packages requiring API 0.0.9. A new build
of those packages must reproduce their reviewed bytes before any export.
The replay workspace has one lock for both Cargo and source_hash(). No Git,
mutable overlay, network fetch or checkout write is needed for --check.
"""
from contextlib import contextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import runpy
import subprocess
import sys
import tempfile
import tomllib

if __package__:
    from .release.next_install import _directory, _local, _small, require
else:
    from release.next_install import _directory, _local, _small, require


ROOT = Path(__file__).resolve().parents[1]
SNAPSHOT = Path("Resources/OfficialSource/0.0.9")
PLUGINS = Path("Resources/Plugins")
BUILDER = "scripts/build-official-plugins.py"
# Do not read this trust anchor from the inventory or the candidate index.
INVENTORY = "3bafefd6bc2ea017d38643ab59f9b7f4aa4f0cca13fceab1072df2c7fa6c8b57"


def _pinned(path, expected):
    data = _small(path)
    require(sha256(data).hexdigest() == expected, f"Changed official input: {path.name}")
    return data


def _inventory(root):
    return json.loads(_pinned(root / SNAPSHOT / "inputs.json", INVENTORY))


def required_paths(root=ROOT):
    """Paths needed by a cold offline source archive, independently of Git."""
    spec = _inventory(root)
    guests = tuple(f"crates/iris-plugin-{name.split('.')[1]}/"
                   for name in spec["artifacts"] if name.endswith(".irisplugin"))
    return {"Cargo.toml", "Cargo.lock", (SNAPSHOT / "inputs.json").as_posix(),
            *((SNAPSHOT / p).as_posix() if p in spec["overlay"] else p for p in spec["files"]),
            # Keep the active guest crate trees present alongside any frozen overlays.
            *(p for p in spec["files"] if p.startswith(guests)),
            *spec["targets"], *((PLUGINS / p).as_posix() for p in spec["artifacts"])}


def _exact(root, names):
    """Bound traversal by the trusted paths, including otherwise empty directories."""
    children = {}
    for name in names:
        current = root
        for part in Path(name).parts:
            children.setdefault(current, set()).add(part)
            current /= part
    for folder, expected in children.items():
        missing = expected.copy()
        for child in _directory(folder).iterdir():
            require(child.name in missing, "Unexpected file in official inputs")
            missing.remove(child.name)
        require(not missing, "Missing official input")


def _artifacts(directory, spec, *, embedded=False):
    names = set(spec["artifacts"])
    if embedded and os.path.lexists(directory / "README.md"):
        _small(directory / "README.md")
        names.add("README.md")
    _exact(directory, names)
    return {name: _pinned(directory / name, expected) for name, expected in spec["artifacts"].items()}


def _inputs(root, spec):
    _exact(root / SNAPSHOT, [*spec["overlay"], "inputs.json"])
    # Both shipping crates are live inputs. In particular a new module or a
    # third crate with plugin.json must not disappear behind a frozen allowlist.
    guests = {"iris-plugin-" + name.split(".")[1] for name in spec["artifacts"] if name.endswith(".irisplugin")}
    for directory in _directory(root / "crates").iterdir():
        if directory.name.startswith("iris-plugin-") and directory.name not in guests:
            require(not os.path.lexists(_directory(directory) / "plugin.json"), "Unexpected official guest")
    for guest in guests:
        base = f"crates/{guest}/"
        _exact(root / base, [p[len(base):] for p in spec["files"] if p.startswith(base)])
        # The frozen tests include their manifest by relative path. Pin
        # both copies so a change in either checkout is still rejected.
        manifest = base + "plugin.json"
        _pinned(root / manifest, spec["files"][manifest])
        # The active SDK tests can evolve. Their paths must still be regular
        # files in the source archive, even though the replay uses old tests.
        _small(root / base / "src/tests.rs")
    files = {}
    for name, expected in spec["files"].items():
        source = root / SNAPSHOT if name in spec["overlay"] else root
        files[name] = _pinned(source / name, expected)
    # Cargo discovers unselected workspace targets by path. Their source
    # contents may change independently, but never substitute a build script,
    # member manifest, guest file or any other compiled input.
    for name in spec["targets"]:
        files[name] = _small(root / name)
    for name, data in _artifacts(root / PLUGINS, spec, embedded=True).items():
        files[(PLUGINS / name).as_posix()] = data
    return files


def _write(root, files):
    for name, data in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as target:
            target.write(data)


def _unchanged(folder, files):
    _exact(folder, files)
    for name, original in files.items():
        require(_small(folder / name) == original, "Isolated official input changed")


def _settings(root, folder, files):
    # Use the same reviewed selectors as the digest in the shipping index.
    # Load only the already pinned script in the private, exact workspace.
    builder = runpy.run_path(str(folder / BUILDER))
    crates = builder["OFFICIAL_SOURCE_CRATES"]
    manifests = [files[f"crates/{name}/Cargo.toml"].decode() for name in crates]
    closure = builder["root_cargo_closure"]

    def compiled(manifest):
        settings = json.loads(closure(manifest.decode(), manifests))
        # The snapshot keeps the terms it was published under. No guest reads
        # the license field, so relicensing the host cannot change its bytes.
        settings["workspace"]["package"].pop("license")
        return settings

    require(compiled(_small(root / "Cargo.toml")) == compiled(files["Cargo.toml"]),
            "Current official build settings changed")
    packages = json.loads(builder["lock_closure"](files["Cargo.lock"].decode(), crates))["package"]
    require({pkg["name"] for pkg in packages if "source" not in pkg} == set(crates),
            "Unreviewed local guest dependency")
    # The shipping and current SDK version may differ. The source archive's
    # active lock must still cover every original external guest dependency.
    active = tomllib.loads(_small(root / "Cargo.lock").decode()).get("package")
    require(isinstance(active, list) and all(isinstance(p, dict) for p in active), "Malformed current vendor lock")

    def registry(rows):
        return {(p.get("name"), p.get("version"), p["source"], p.get("checksum")) for p in rows if "source" in p}

    require(registry(packages) <= registry(active), "Guest package absent from the current vendor lock")
    require(builder["source_hash"]() == json.loads(files["Resources/Plugins/index.json"])["source_sha256"],
            "Original source digest mismatch")


def _vendored(root):
    # restore_sources adds this redirect *after* authenticating both archives.
    # The 0.0.9 digest included any workspace Cargo configuration verbatim.
    cargo = root / ".cargo"
    if not os.path.lexists(cargo):
        return False
    _directory(cargo)
    require(not os.path.lexists(cargo / "config"), "Unreviewed Cargo configuration")
    path = cargo / "config.toml"
    if not os.path.lexists(path):
        return False
    expected = {"source": {"crates-io": {"replace-with": "vendored-sources"},
                           "vendored-sources": {"directory": "rust-vendor"}}}
    require(tomllib.loads(_small(path).decode()) == expected, "Unreviewed Cargo configuration")
    _directory(root / "rust-vendor")
    return True


@contextmanager
def workspace(root=ROOT):
    """Yield a fresh 0.0.9 workspace. Keep build outputs outside this directory."""
    root = _directory(root)
    vendor = _vendored(root)
    spec = _inventory(root)
    files = _inputs(root, spec)
    with tempfile.TemporaryDirectory(prefix="iris-official-") as tmp:
        folder = Path(tmp).resolve() / "source"
        _write(folder, files)
        _unchanged(folder, files)
        _settings(root, folder, files)
        yield folder
        _unchanged(folder, files)
        _settings(root, folder, files)
        require(_vendored(root) == vendor, "Cargo configuration changed")
        require(_inputs(root, _inventory(root)) == files, "Checkout changed during official verification")


def _separate(path, others):
    _local(path)
    ancestor = next(item for item in (path, *path.parents) if os.path.lexists(item))
    _directory(ancestor)
    for other in others:
        # samefile also catches case aliases on insensitive filesystems.
        require(not path.is_relative_to(other) and not other.is_relative_to(path)
                and not (other.exists() and any(p.samefile(other) for p in (ancestor, *ancestor.parents)))
                and not (path.exists() and other.exists() and any(p.samefile(path) for p in (other, *other.parents))),
                "Use independent directories for the checked-in, verified and fresh packages")


def _mkdir(path):
    for parent in (*reversed(path.parents), path):
        if not os.path.lexists(parent):
            parent.mkdir()
        _directory(parent)


def _export(path, archives):
    # No overwrite. Repeated builds may reuse a byte-identical output only.
    _mkdir(path)
    if any(path.iterdir()):
        _unchanged(path, archives)
    else:
        _write(path, archives)
        _unchanged(path, archives)


def run(args, root=ROOT):
    """Use the official CLI's parsed options. Return the verified index on success."""
    root = _directory(root)
    spec = _inventory(root)
    output = Path(args.output).absolute()
    source = root / PLUGINS
    env = os.environ.copy()
    inherited = env.pop("IRIS_VERIFIED_OFFICIAL_PLUGINS", "").strip()
    options = []
    approved = None
    verified = None
    skip_native = False
    if args.check:
        require(not args.verify_embedded and not args.no_build, "Conflicting verification modes")
        _directory(output)
        approved = _artifacts(output, spec, embedded=output == source)
        options.append("--check")
    else:
        require(not (args.container and args.native_host), "Conflicting build backends")
        backend = "container" if args.container else "native" if args.native_host else args.backend
        require(backend in {"auto", "container", "native", "wsl"}, "Invalid official build backend")
        protected = [root / p for p in ("Resources", "crates", "scripts", "third_party")]
        _separate(output, protected)
        verified = args.verified_dir or inherited
        if verified:
            verified = _directory(Path(verified))
            _separate(verified, protected)
            _separate(output, [verified])
            approved = _artifacts(verified, spec)
            options.extend(("--verified-dir", str(verified)))
        linux = sys.platform == "linux" and platform.machine().lower() in {"x86_64", "amd64"}
        # A stale target directory can never serve as an independent Linux build.
        skip_native = bool(args.no_build)
        if skip_native:
            require(verified and args.verify_embedded and backend == "auto" and not linux,
                    "--no-build requires independent Linux output on a non-Linux verifier")
            options.append("--no-build")
        else:
            require(not _vendored(root), "Cold source supports --check only. Use a verified offline Linux builder.")
        options.extend(("--verify-embedded", "--backend", backend))
        target = Path(env.get("CARGO_TARGET_DIR", "").strip() or "target")
        target = root / target
        _separate(target, protected)
        env["CARGO_TARGET_DIR"] = str(target)
    with workspace(root) as stage:
        env["RUSTUP_AUTO_INSTALL"] = "0"
        env["RUSTUP_TOOLCHAIN"] = tomllib.loads(_small(stage / "rust-toolchain.toml").decode())["toolchain"]["channel"]
        fresh = stage.parent / "fresh"
        directory = output if args.check else fresh
        command = [sys.executable, "-I", "-B", str(stage / BUILDER), "--output", str(directory), *options]
        result = subprocess.run(command, cwd=stage, env=env, check=True, stdout=subprocess.PIPE)
        original = _artifacts(stage / PLUGINS, spec)
        index = json.loads(original["index.json"])
        require(json.loads(result.stdout) == index, "Unrecognized official build report")
        if args.check:
            require(_artifacts(output, spec, embedded=output == source) == approved, "Checked package changed")
        elif verified:
            require(_artifacts(verified, spec) == approved, "Independent build changed")
        if not args.check and not skip_native:
            # On macOS/Windows the original builder may also make a native
            # hygiene build. Only the independently verified Linux bytes ship.
            if verified and backend == "auto" and not linux:
                archives = approved
            else:
                archives = _artifacts(fresh, spec)
    if not args.check and not skip_native:
        _export(output, archives)
    return index
