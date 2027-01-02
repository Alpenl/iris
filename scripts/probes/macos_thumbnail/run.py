"""Exercise a signed, sandboxed Quick Look extension under an isolated app and file type."""
import argparse
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "scripts/release"))
import package
import thumbnails

LSREGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def probe(sdk, work):
    key = "iris335" + uuid.uuid4().hex
    bundle = "io.github.alpenl." + key
    identifier, uti = bundle + ".thumbnails", bundle + ".video"
    prefix = sdk / "prefix"
    manifest = json.loads((sdk / "compliance/build-manifest.json").read_text())
    arch = platform.machine()
    version = "0.0.1"
    app = work / "Thumbnail Test.app"
    prepared = work / "unsigned"
    prepared.mkdir()
    # Run the actual Settings code against a unique identifier, never the real Iris election.
    # Only the legacy implementation has the Settings action. Use its immutable
    # Git object even when the probe is invoked from the new workspace.
    source = subprocess.check_output([
        "git", "--no-replace-objects", "show",
        "a0453e7320117f7a67bff1612b89a83cf6a1cd97:crates/iris/src/platform/thumbnails.rs",
    ], cwd=ROOT, encoding="utf-8")
    (work / "thumbnails.rs").write_text(source.replace(thumbnails.IDENTIFIER, identifier))
    (work / "main.rs").write_text('''
mod thumbnails;
use thumbnails::{Action, run};
fn main() {
    let action = match std::env::args().nth(1).as_deref() {
        Some("enable") => Action::Enable,
        Some("disable") => Action::Disable,
        _ => Action::Check,
    };
    println!("{:?}", run(action));
}
''')
    (work / "pdf_worker.rs").write_text("fn main() {}\n", encoding="utf-8")
    run("rustc", "--edition=2024", work / "main.rs", "-o", prepared / "iris",
        "-C", "link-arg=-Wl,-headerpad_max_install_names", "-C", f"link-arg={prefix}/lib/libmpv.dylib")
    run("rustc", "--edition=2024", work / "pdf_worker.rs", "-o", prepared / "iris-pdf-worker")
    run("swiftc", HERE / "check.swift", "-o", work / "check")
    thumbnails.macos(prefix, prepared, arch, version, os.environ, identifier=identifier, types=[uti])
    exe, frameworks = package.stage_payload(
        app, prepared / "iris", False, version, pdf_worker=prepared / "iris-pdf-worker"
    )
    thumbnails.stage(prepared, app, False)
    info_path = app / "Contents/Info.plist"
    info = plistlib.loads(info_path.read_bytes())
    del info["CFBundleDocumentTypes"], info["UTImportedTypeDeclarations"]
    info.update(CFBundleIdentifier=bundle, CFBundleName=key,
                UTExportedTypeDeclarations=[dict(UTTypeIdentifier=uti, UTTypeConformsTo=["public.data"],
                    UTTypeTagSpecification={"public.filename-extension": [key]})])
    info_path.write_bytes(plistlib.dumps(info))
    graph = package.mac_dependencies(exe, prefix, manifest, frameworks, arch)
    thumbnails.check_frameworks(app, graph)
    package.sign_payload(app, exe, frameworks, app / "Contents/Resources", graph,
                         manifest["target"], "local", version, False, work)
    run("codesign", "--verify", "--deep", "--strict", app)
    sample = work / "sample.mp4"
    run("ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
        "color=blue:s=640x360:d=2:r=8,drawbox=w=iw:h=ih/2:color=red:t=fill",
        "-c:v", "libx264", sample)

    def expect(action, result):
        actual = subprocess.check_output([exe, action], text=True).strip()
        if actual != result:
            raise RuntimeError(f"{action}: expected {result}, found {actual}")

    def listing():
        return subprocess.check_output(["pluginkit", "-m", "-v", "-A", "-D", "-i", identifier], text=True)

    def swap(next_version):
        cache = work / "cache"
        stage = cache / "stage"
        stage.mkdir(parents=True)
        new = stage / app.name
        shutil.copytree(app, new)
        extension = new / "Contents/Helpers" / thumbnails.EXTENSION
        for bundle_path in (extension, new):
            plist = bundle_path / "Contents/Info.plist"
            contents = plistlib.loads(plist.read_bytes())
            contents.update(CFBundleVersion=next_version, CFBundleShortVersionString=next_version)
            plist.write_bytes(plistlib.dumps(contents))
        run("codesign", "-fs", "-", "--entitlements", thumbnails.SOURCE / "IrisThumbnails.entitlements", extension)
        run("codesign", "-fs", "-", new)
        script = (ROOT / "crates/iris-updater/src/apply.rs").read_text()
        script = script.split('MACOS_SWAP_SCRIPT: &str = r#"', 1)[1].split('"#;', 1)[0]
        run("/bin/sh", "-c", script.replace(thumbnails.IDENTIFIER, identifier), "swap",
            "999999999", app, new, stage, "skip", "3")

    def frame():
        # Launch Services publishes new UTIs and providers asynchronously.
        deadline = time.monotonic() + 10
        while True:
            video = work / (uuid.uuid4().hex + "." + key)
            shutil.copyfile(sample, video)
            result = subprocess.run([work / "check", video, uti])
            if result.returncode == 0:
                return
            if result.returncode not in (1, 2) or time.monotonic() >= deadline:
                result.check_returncode()
            time.sleep(0.25)

    off, on = "Disabled { blocked: false }", "Enabled { partial: false }"
    try:
        run(LSREGISTER, "-f", app)
        expect("check", off)
        expect("enable", on)
        frame()
        swap("0.0.2")
        expect("check", on)
        if identifier + "(0.0.2)" not in listing():
            raise RuntimeError("Quick Look still points to the old version")
        frame()
        expect("disable", off)
        swap("0.0.3")
        expect("check", off)
        expect("enable", on)
        run("pluginkit", "-e", "ignore", "-i", identifier)
        expect("check", "Inactive")
        swap("0.0.4")
        if listing().startswith("+"):
            raise RuntimeError("Upgrade overrode the system election")
        expect("enable", on)
        # Remove only the generated temporary bundle, without asking PlugInKit to unregister.
        with tempfile.TemporaryDirectory(dir=work) as removed:
            app.rename(Path(removed) / app.name)
        deadline = time.monotonic() + 15
        while identifier in listing():
            if time.monotonic() >= deadline:
                raise RuntimeError("Quick Look kept the deleted extension registered")
            time.sleep(0.25)
        print("PASS Quick Look opt-in, thumbnail, bundle swap, opt-out, external disable and removal")
    finally:
        for command in (["pluginkit", "-e", "default", "-i", identifier],):
            try:
                subprocess.run(command, check=False)
            except OSError:
                pass
        if app.exists():
            try:
                registered = identifier in listing()
            except (OSError, subprocess.SubprocessError):
                registered = True
            if registered:
                try:
                    subprocess.run(["pluginkit", "-r", app / "Contents/Helpers" / thumbnails.EXTENSION], check=False)
                except OSError:
                    pass
            try:
                subprocess.run([LSREGISTER, "-u", app], check=False)
            except OSError:
                pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    with tempfile.TemporaryDirectory(prefix="iris-thumbnails-") as temp:
        probe(parser.parse_args().sdk.resolve(), Path(temp).resolve())
