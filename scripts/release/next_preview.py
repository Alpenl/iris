#!/usr/bin/env python3
"""Produce and independently read back native, unsigned Iris Next development packages."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile
import tomllib

if __package__ and "." in __package__:
    from . import next_install as install
    from . import rebuild
    from ..run_evidence import source_state
elif __package__:
    from . import next_install as install
    from . import rebuild
    from run_evidence import source_state
else:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    import next_install as install
    import rebuild
    from run_evidence import source_state

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
RUNTIME_URL = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
RUNTIME_SHA256 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
HOSTS = {
    "macos-arm64": ("macos-15", "aarch64-apple-darwin"),
    "macos-x86_64": ("macos-15-intel", "x86_64-apple-darwin"),
    "windows-x86_64": ("windows-2025", "x86_64-pc-windows-msvc"),
    "linux-x86_64": ("ubuntu-24.04", "x86_64-unknown-linux-gnu"),
}
SUFFIXES = {"macos": (".zip", ".dmg"), "windows": ("-setup.exe", ".zip"),
            "linux": (".AppImage", ".AppDir.tar.gz")}


def matrix():
    install.require(HOSTS.keys() == install.FORMS.keys(), "every desktop needs its own native preview runner")
    return {"include": [{"target": target, "runner": HOSTS[target][0]} for target in install.FORMS]}


def prepare_cargo(target, scratch):
    env = os.environ.copy()
    if target.startswith("macos-"):
        # Match the offline source rebuild. The Apple shader generator needs
        # the gpui sibling, even on a runner with an empty registry cache.
        subprocess.run(["cargo", "vendor", "--locked", "--versioned-dirs", scratch / "rust-vendor"],
                       cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
        rebuild.configure_vendor(scratch, (ROOT / "Cargo.lock").read_bytes())
        env["CARGO_HOME"] = str(scratch / ".cargo")
    else:
        subprocess.run(["cargo", "fetch", "--locked", "--target", HOSTS[target][1]], cwd=ROOT, check=True)
    return env


def build(output, target, commit, number, version):
    def read(*command):
        return subprocess.check_output(command, cwd=ROOT, text=True).strip()

    install.require(source_state(ROOT) == (commit, False), "expected a clean checkout at the selected commit")
    install.require(not output.exists() and not output.is_symlink(), "use a fresh preview directory")
    host = HOSTS[target][1]
    install.require(f"host: {host}" in read("rustc", "-vV").splitlines(), "native Rust host required")
    media = runpy.run_path(str(HERE / "fetch-media-sdk.py"))
    with tempfile.TemporaryDirectory(dir=output.parent) as scratch:
        scratch = Path(scratch)
        args = [sys.executable, "-B", HERE / "package.py", "--next-dev", "--target", target,
                "--version", version, "--commit", commit, "--build", str(number), "--output", output]
        if target == "linux-x86_64":
            runtime = scratch / "runtime-x86_64"
            media["_download_verified"](RUNTIME_URL, RUNTIME_SHA256, runtime)
            args.extend(["--appimage-runtime", runtime, "--appimage-runtime-sha256", RUNTIME_SHA256])
        else:
            archive = scratch / "media-sdk.tar.gz"
            sdk = scratch / "media-sdk"
            install.require(media["fetch_prebuilt"](target, archive), "current media SDK pin required")
            media["consume_pinned"](archive, target, sdk)
            digest = media["file_sha256"](sdk / "compliance/build-manifest.json")
            args.extend(["--sdk", sdk, "--sdk-manifest-sha256", digest])
            if target == "windows-x86_64":
                args.append("--windows-setup")
        subprocess.run(args, cwd=ROOT, check=True, env=prepare_cargo(target, scratch))


def source_digest(commit=None):
    verifier = runpy.run_path(str(HERE / "verify_payload.py"))
    inventory = verifier["source_manifest"](ROOT, commit=commit)
    data = json.dumps(inventory, sort_keys=True, ensure_ascii=True, separators=(",", ":")).encode("ascii")
    return hashlib.sha256(data).hexdigest()


def verify(folder, target, commit, number, version, source_sha256, receipt_sha256):
    """Only read the selected receipt and artifacts. Never execute a downloaded file."""
    require = install.require
    raw = install._small(folder / "dev-build.json")
    require(hashlib.sha256(raw).hexdigest() == receipt_sha256, "development receipt digest mismatch")
    data = install.parse_evidence_json(raw)
    toolchain = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    expected = {"schema": 1, "stage": "offline-unsigned", "release_eligible": False, "channel": "dev",
                "target": target, "version": version, "build": number, "commit": commit,
                "rust_host": HOSTS[target][1], "source_tree_sha256": source_sha256, "toolchain": toolchain}
    require(isinstance(data, dict) and set(data) == set(expected) | {
                "unsigned", "sdk_manifest_sha256", "appimage_runtime_sha256", "assemblies", "artifacts"}
            and all(type(data[k]) is type(v) and data[k] == v for k, v in expected.items()),
            "unexpected development build identity")
    platform = target.split("-")[0]
    suffix = ".exe" if platform == "windows" else ""
    unsigned = data["unsigned"]
    require(isinstance(unsigned, dict) and set(unsigned) == {"iris" + suffix, "iris-pdf-worker" + suffix}
            and all(isinstance(d, str) and install.DIGEST.fullmatch(d) for d in unsigned.values()),
            "missing raw player or PDF worker digest")
    sdk = data.get("sdk_manifest_sha256")
    linux = target == "linux-x86_64"
    require((sdk is None if linux else isinstance(sdk, str) and install.DIGEST.fullmatch(sdk))
            and data.get("appimage_runtime_sha256") == (RUNTIME_SHA256 if linux else None),
            "missing or inconsistent platform inputs")
    assemblies = data.get("assemblies")
    require(isinstance(assemblies, dict) and set(assemblies) == set(install.FORMS[target]),
            "missing or unexpected assembly")
    for assembly in assemblies.values():
        require(isinstance(assembly, dict) and set(assembly) == {"build_sha256", "program_tree_sha256", "startup_checked"}
                and assembly["startup_checked"] is True and all(
            isinstance(assembly.get(field), str) and install.DIGEST.fullmatch(assembly[field])
            for field in ("build_sha256", "program_tree_sha256")), "missing native start or assembly digest")
    stem = install.artifact_stem({"version": version, "build": number,
                                  "identity": install.identity(target, install.FORMS[target][0], "dev")})
    names = {stem + suffix for suffix in SUFFIXES[platform]}
    directory = install._directory(folder / "artifacts")
    artifacts = data.get("artifacts")
    require(isinstance(artifacts, dict) and set(artifacts) == names == {p.name for p in directory.iterdir()},
            "unexpected or incomplete development package set")
    for name, record in sorted(artifacts.items()):
        require(isinstance(record, dict) and set(record) == {"size", "sha256", "executable"}
                and type(record["size"]) is int and 0 < record["size"] <= install.MAX_PACKAGE
                and record["executable"] is name.endswith(".AppImage") and isinstance(record["sha256"], str)
                and install.DIGEST.fullmatch(record["sha256"]), "invalid package record")
        with install._open(directory / name, record["size"]) as source:
            install._stream(source, record)
            source.seek(0)
            if name.endswith((".zip", ".AppDir.tar.gz")):
                form = {"macos": "macos-app", "linux": "linux-extracted", "windows": "windows-zip"}[platform]
                pins, files = install.inspect_program(source, target, "dev", version, number, commit)
                require(assemblies[form]["build_sha256"] == pins["input_sha256"]
                        and assemblies[form]["program_tree_sha256"] == pins["tree_sha256"],
                        "portable program tree differs from its checked assembly")
                # Only macOS relocates and ad-hoc signs both copied files after compilation.
                if platform != "macos":
                    item = install.identity(target, form, "dev")
                    for path in (item["executable"], install.pdf_paths(item)[0]):
                        require(files[path]["sha256"] == unsigned[Path(path).name], "unexpected program bytes")
            else:
                kind = {"macos": "dmg", "linux": "appimage", "windows": "installer"}[platform]
                install.inspect_container(source, target, kind)
    return artifacts


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    sub = cli.add_subparsers(dest="command", required=True)
    sub.add_parser("matrix")
    for action in ("build", "verify"):
        parser = sub.add_parser(action, allow_abbrev=False)
        parser.add_argument("--target", choices=install.FORMS, required=True)
        parser.add_argument("--commit", required=True)
        parser.add_argument("--build", type=int, required=True)
        parser.add_argument("--output", type=Path, required=True)
        if action == "verify":
            parser.add_argument("--dev-build-sha256", required=True,
                                help="Receipt SHA-256 retained separately from this run's artifacts")
            parser.add_argument("--source-tree-sha256",
                                help="Standalone offline verification outside Git: independent source tree SHA-256")
    args = cli.parse_args(argv)
    if args.command == "matrix":
        print(json.dumps(matrix(), separators=(",", ":")))
        return
    if not re.fullmatch(r"[0-9a-f]{40}", args.commit) or args.commit == "0" * 40 or not 1 <= args.build <= 65535:
        cli.error("expected a full commit and a positive 16-bit build number")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    inputs = args.output.absolute(), args.target, args.commit, args.build, version
    if args.command == "build":
        build(*inputs)
    else:
        if args.source_tree_sha256 is not None:
            if not install.DIGEST.fullmatch(args.source_tree_sha256):
                cli.error("expected a 64-character lowercase SHA-256 for --source-tree-sha256")
            source_sha256 = args.source_tree_sha256
        else:
            source_sha256 = source_digest(args.commit)
        for name, record in sorted(verify(*inputs, source_sha256, args.dev_build_sha256).items()):
            print(record["sha256"], " " + name)


if __name__ == "__main__":
    main()
