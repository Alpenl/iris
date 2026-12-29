r"""Rebuild only the eleven M3-2d Wasm fixtures from frozen Git objects.

  python3 -B tools/cli/tests/legacy_build.py --plan
  python3 -B tools/cli/tests/legacy_build.py --toolchain-bin /absolute/rust/bin \
      --output /absolute/new-directory
  python3 -B tools/cli/tests/legacy_packages.py --artifacts out/legacy-0.0.67 \
      --wasm-examples /absolute/new-directory --wasm-lock-sha256 REVIEWED_SHA256 \
      --validator /absolute/path/to/validate-manifest

--plan checks the pinned workspace, examples and SDK without running Cargo.
Building requires an installed 1.100.0 toolchain (real bin directory, no
rustup proxies), wasm32-unknown-unknown std and a trusted populated Cargo
cache. No target install, dependency preparation or network fallback. Cargo
runs the frozen release recipe with --locked and CARGO_NET_OFFLINE=true.
Use an isolated build environment without credentials as for any offline
source build. The temporary workspace and target are discarded.

Review the JSON and SHA256SUMS independently. Repeat in another new directory
with the same toolchain and compare the two lock digests. This is local test
material. No install, guest execution, approval or release evidence.
"""
from __future__ import annotations

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

if __package__:
    from . import legacy_packages as check
else:
    import legacy_packages as check


def materialize(root: Path, recipe: dict):
    """Export a minimal workspace without checkout hooks, filters, links or user edits."""
    source = recipe["source"]
    entries = check.legacy.git(check.ROOT, "ls-tree", "-rz", source, "--",
                               "Cargo.lock", "Cargo.toml", "rust-toolchain.toml", check.BUILDER,
                               "crates", "third_party", "examples/plugins")
    for line in entries.split(b"\0"):
        if not line:
            continue
        meta, name = line.decode().split("\t", 1)
        # Cargo still needs real manifests and target entry points for unselected members.
        if (name.startswith("crates/") and not name.startswith(("crates/iris-api/", "crates/iris-plugin-sdk/"))
                and not re.fullmatch(r"crates/[^/]+/(Cargo\.toml|build\.rs|src/(main|lib|bin/[^/]+)\.rs)", name)):
            continue
        if not meta.startswith("100644 blob ") or any(
                part in ("", ".", "..") or not re.fullmatch(r"[\w.-]+", part) for part in name.split("/")):
            raise ValueError("unsafe build input")
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as stream:
            stream.write(check.frozen(source, name))
    if (check.file_sha256(root / "Cargo.lock") != recipe["cargo_lock_sha256"]
            or check.file_sha256(root / check.BUILDER) != recipe["builder_sha256"]):
        raise ValueError("changed build inputs")


def plan(root: Path, recipe: dict, records: list[dict]) -> list[dict]:
    """Match Cargo members, lock, public package identities and declared API floors."""
    def manifest(path):
        return tomllib.loads((root / path).read_text(encoding="utf-8"))

    workspace = manifest("Cargo.toml")["workspace"]
    packages = manifest("Cargo.lock")["package"]
    if (workspace["package"]["version"] != recipe["frozen_host"]
            or manifest("rust-toolchain.toml")["toolchain"]["channel"] != recipe["toolchain"]):
        raise ValueError("changed workspace or toolchain")

    def package(path, name, version):
        crate = manifest(path / "Cargo.toml")
        locked = [p for p in packages if p["name"] == name]
        if (crate["package"]["name"] != name or crate["package"]["version"] != version
                or path.as_posix() not in workspace["members"] or len(locked) != 1
                or "source" in locked[0] or locked[0]["version"] != version):
            raise ValueError("unlocked workspace member")
        return crate, locked[0]

    for name, item in recipe["crates"].items():
        package(Path("crates") / name, name, item["version"])
    expected = [record for record in records if record["kind"] == "wasm"]
    paths = {Path(record["path"]).parent for record in expected}
    actual = {path.parent.relative_to(root) for path in (root / "examples/plugins").glob("*/Cargo.toml")}
    if len(paths) != 11 or len(expected) != 11 or paths != actual or paths != {
            Path(member) for member in workspace["members"] if member.startswith("examples/plugins/")}:
        raise ValueError("incomplete example members")
    result = []
    for record in sorted(expected, key=lambda r: r["path"]):
        path = Path(record["path"]).parent
        name = "iris-example-" + path.name
        crate, locked = package(path, name, record["version"])
        raw = (root / record["path"]).read_bytes()
        plugin = check.parse_evidence_json(raw)
        check.plugin.validate_manifest(plugin)
        if (sha256(raw).hexdigest() != record["manifest_sha256"] or record["tree"] != recipe["examples"][record["id"]]
                or plugin["id"] != "example." + path.name or plugin["entry"] != "plugin.wasm"
                or any(plugin[key] != record[key] for key in ("id", "api_version", "version"))
                or not check.plugin.compatible_api(plugin["api_version"], recipe["crates"]["iris-api"]["version"])
                or "cdylib" not in crate["lib"]["crate-type"] or locked["dependencies"] != ["iris-plugin-sdk"]
                or crate["dependencies"]["iris-plugin-sdk"] != {"path": "../../../crates/iris-plugin-sdk"}):
            raise ValueError("example source, SDK, or contract changed")
        result.append(dict(crate=name, id=plugin["id"], version=plugin["version"], api_version=plugin["api_version"],
                           manifest_sha256=record["manifest_sha256"], **check.declarations(plugin)))
    return result


def build(root: Path, toolchain: Path, cargo_home: Path, recipe: dict):
    """Run the original locked builder against fresh targets. No inherited wrappers or flags."""
    for folder in (toolchain, cargo_home):
        if not folder.is_absolute() or os.pathsep in str(folder):
            raise ValueError("absolute toolchain and cache paths required")
        check.regular(folder, folder=True)
    target_std = toolchain.parent / "lib/rustlib" / check.TARGET / "lib"
    if not any(target_std.glob("libstd-*.rlib")):
        raise ValueError("preinstalled wasm32 target required")
    env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "LIB", "LIBPATH", "INCLUDE", "SDKROOT")
           if k in os.environ}
    env.update(PATH=os.pathsep.join((str(toolchain), os.environ.get("PATH", os.defpath))),
               HOME=str(root), USERPROFILE=str(root), CARGO_HOME=str(cargo_home),
               CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0", CARGO_INCREMENTAL="0",
               CARGO_TARGET_DIR=str(root / "target"), CARGO_BUILD_BUILD_DIR=str(root / "target"),
               TMPDIR=str(root), TMP=str(root), TEMP=str(root))
    for name in ("rustc", "cargo"):
        executable = toolchain / (name + (".exe" if os.name == "nt" else ""))
        check.regular(executable)
        result = subprocess.run([executable, "--version"], cwd=root, env=env, check=True,
                                capture_output=True, stdin=subprocess.DEVNULL, timeout=15)
        if result.stdout.decode().split()[:2] != [name, recipe["toolchain"]]:
            raise ValueError("wrong compiler or Cargo version")
        if name == "rustc":
            env["RUSTC"] = str(executable)
    subprocess.run([sys.executable, "-I", "-B", str(root / check.BUILDER), "--output", str(root / "packed")],
                   cwd=root, env=env, check=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL)
    if check.file_sha256(root / "Cargo.lock") != recipe["cargo_lock_sha256"]:
        raise ValueError("build changed the dependency lock")


def collect(root: Path, destination: Path, recipe: dict, rows: list[dict], snapshot: dict) -> str:
    """Never sign or reuse an existing cache. Verify builder output against the actual target."""
    destination.mkdir(mode=0o700)
    (destination / check.BUILD).write_bytes((json.dumps(recipe, sort_keys=True, indent=2) + "\n").encode())
    records = {record["id"]: record for record in snapshot["examples"] if record["kind"] == "wasm"}
    if len(rows) != 11 or {row["id"] for row in rows} != records.keys():
        raise ValueError("incomplete output")
    modules = set()
    for row in rows:
        name = row["id"] + ".irisplugin"
        path = root / "packed" / name
        target = root / "target" / check.TARGET / "release" / (row["crate"].replace("-", "_") + ".wasm")
        for file, limit in ((path, check.plugin.PACKAGE_LIMIT), (target, check.plugin.WASM_LIMIT)):
            check.regular(file)
            if file.stat().st_size > limit:
                raise ValueError("excessive output")
        data = path.read_bytes()
        expected = check.example_parts(recipe["source"], records[row["id"]])
        wasm = target.read_bytes()
        check.wasm_exports(wasm)
        digest = sha256(wasm).hexdigest()
        if digest in modules or check.packed(expected | {"plugin.wasm": wasm}) != data:
            raise ValueError("duplicate module or mismatched archive")
        modules.add(digest)
        row.update(sha256=sha256(data).hexdigest(), wasm_sha256=digest, size=len(data))
        (destination / name).write_bytes(data)
    sums = "".join(f"{check.file_sha256(path)}  {path.name}\n" for path in sorted(destination.iterdir()))
    (destination / "SHA256SUMS").write_bytes(sums.encode("ascii"))
    digest = sha256(sums.encode("ascii")).hexdigest()
    options = check.Options(wasm_examples=destination, wasm_lock_sha256=digest)
    locks = check.locked_examples(options, {key + ".irisplugin" for key in records}, recipe["source"], snapshot)
    for row in rows:
        item = check.review(recipe["source"], "example", records[row["id"]], options, locks=locks)
        if item["status"] != "checked" or item.get("sha256") != row["sha256"]:
            raise ValueError("failed archive readback")
    return digest


def run(output: Path | None, toolchain: Path | None, cargo_home: Path | None) -> dict:
    report = dict(ok=False, scope="offline_example_rebuild", built=0, runtime_tested=False,
                  shipped_binary=False, acceptance=False, reason="output")
    try:
        if output is not None:
            check.local(output)
            if not output.is_absolute() or os.path.lexists(output):
                raise ValueError("expected a new absolute output path")
            check.regular(output.parent, folder=True)
        report["reason"] = "frozen_inventory"
        source, _, snapshot, _ = check.inventory()
        recipe = check.candidate_recipe(source, snapshot)
        report.update(recipe=recipe, reason="frozen_workspace")
        with tempfile.TemporaryDirectory(prefix="iris-example-", dir=output.parent if output else None) as tmp:
            root = Path(tmp)
            materialize(root, recipe)
            rows = plan(root, recipe, snapshot["examples"])
            report.update(packages=rows, planned=len(rows))
            if output is not None:
                report["reason"] = "offline_toolchain_or_build"
                build(root, toolchain, cargo_home, recipe)
                report["reason"] = "candidate_readback"
                dest = root / "candidates"
                digest = collect(root, dest, recipe, rows, snapshot)
                if os.path.lexists(output):
                    raise ValueError("output already exists")
                dest.rename(output)
                report.update(built=len(rows), wasm_lock_sha256=digest)
    except subprocess.CalledProcessError as failure:
        # Categorize only our known child, never relay its argv or compiler output.
        if report["reason"] == "offline_toolchain_or_build" and failure.cmd[0] == sys.executable:
            report["reason"] = "offline_build_failed"
        return report
    except check.INVALID:
        return report  # Never emit local paths, compiler diagnostics or dependency metadata.
    report.update(ok=True, reason=None)
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--plan", action="store_true", help="check frozen inputs without Cargo")
    action.add_argument("--output", type=Path, help="new absolute directory for local candidates")
    parser.add_argument("--toolchain-bin", type=Path, help="absolute preinstalled Rust toolchain bin directory")
    parser.add_argument("--cargo-home", type=Path, help="trusted prepopulated Cargo cache (default CARGO_HOME)")
    args = parser.parse_args()
    if args.output and not args.toolchain_bin:
        parser.error("--output requires --toolchain-bin")
    if args.plan and (args.toolchain_bin or args.cargo_home):
        parser.error("--plan does not use a toolchain or cache")
    if args.output and args.cargo_home is None:
        args.cargo_home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    result = run(args.output, args.toolchain_bin, args.cargo_home)
    print(json.dumps(result, sort_keys=True, allow_nan=False))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
