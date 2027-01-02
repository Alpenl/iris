"""Portable V2 author archive regression. No checkout, network or Cargo required.

python3 -B author_archive.py --cli /absolute/iris-cli [--validator /absolute/validate-manifest]

Use trusted prebuilt executables. The optional 0.0.10 and 0.0.9 validators
receive the exact files in each selected archive. --sdk-reference adds both
exported manifests with a synthetic Wasm header. --viewer-project additionally
packages a locally built viewer starter. No guest, signing or publish.
"""
from hashlib import sha256
import argparse
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import zipfile


class ReplayError(ValueError):
    """An expected self-check failure with a portable diagnostic."""


def require(condition, message):
    if not condition:
        raise ReplayError(message)


def stored(files):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_STORED) as package:
        for name, data in sorted(files.items()):
            entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            package.writestr(entry, data)
    return buffer.getvalue()


def canonical(manifest):
    return (json.dumps(manifest, ensure_ascii=False, separators=(",", ":"), sort_keys=True) + "\n").encode()


def minimal_v2_wasm():
    """Minimal valid Core v1 Wasm binary exporting memory and the Iris V2 ABI."""
    def uleb(value):
        out = bytearray()
        while True:
            byte = value & 0x7F
            value >>= 7
            out.append(byte | (0x80 if value else 0))
            if not value:
                return bytes(out)

    def sec(sid, body):
        return bytes([sid]) + uleb(len(body)) + body

    def name(text):
        raw = text.encode("utf-8")
        return uleb(len(raw)) + raw

    types = (
        b"\x04"
        b"\x60\x00\x01\x7f"
        b"\x60\x01\x7f\x01\x7f"
        b"\x60\x02\x7f\x7f\x00"
        b"\x60\x02\x7f\x7f\x01\x7e"
    )
    exports = (
        b"\x05"
        + name("memory") + b"\x02\x00"
        + name("iris_abi_version") + b"\x00\x00"
        + name("iris_alloc") + b"\x00\x01"
        + name("iris_dealloc") + b"\x00\x02"
        + name("iris_on_event") + b"\x00\x03"
    )
    bodies = (
        b"\x04"
        b"\x04\x00\x41\x02\x0b"
        b"\x04\x00\x41\x00\x0b"
        b"\x02\x00\x0b"
        b"\x04\x00\x42\x00\x0b"
    )
    return (
        b"\0asm\x01\0\0\0"
        + sec(1, types)
        + sec(3, b"\x04\x00\x01\x02\x03")
        + sec(5, b"\x01\x00\x01")
        + sec(7, exports)
        + sec(10, bodies)
    )


def check_build_paths(module, project):
    # rustc can keep absolute dependency paths in panic messages even when
    # debug symbols are stripped. Never print the matched bytes.
    markers = [b"/Users/", b"/home/", b"/private/tmp/", b"/var/folders/", b"/.cargo/registry/src/"]
    for path in (project, os.environ.get("CARGO_HOME"), os.environ.get("RUSTUP_HOME")):
        if path and Path(path).is_absolute() and Path(path).parent != Path(path):
            absolute = Path(path).resolve().as_posix()
            if absolute not in ("/cargo", "/rustup", "/viewer"):
                markers.append(os.fsencode(absolute.rstrip("/") + "/"))
    normalized = module.replace(b"\\", b"/")
    require(not any(marker in normalized for marker in markers),
            "viewer module contains a local build path, rebuild with --remap-path-prefix")


def compare_build_output(project, module):
    """Compare the starter's local build when present, never a shared Cargo target."""
    output = project / "build"
    if not output.exists() and not output.is_symlink():
        return False
    for part in ("wasm32-unknown-unknown", "release", "iris_viewer_example.wasm"):
        require(output.is_dir() and not output.is_symlink(), "expected a private starter build directory")
        output = output / part
    require(not output.is_symlink() and output.is_file(), "missing viewer module in the local build directory")
    with output.open("rb") as file:
        require(file.read(len(module) + 1) == module, "plugin.wasm differs from this project's build output")
    return True


def check_viewer_project(root, project, invoke, cross_check):
    """Package the actual starter module. Keep edits and all failures in scratch."""
    invoke("lint", project)
    require((project / "plugin.wasm").is_file(), "build the viewer and copy its module to plugin.wasm")
    checked = invoke("check", project)
    require(checked.get("experimental") and checked["minimum_api"] == "0.0.10"
            and checked["permissions"] == ["read_selected_resource"], "unexpected viewer permissions or API")
    source = (project / "plugin.json").read_bytes()
    manifest = json.loads(source)
    module = (project / "plugin.wasm").read_bytes()
    require(len(module) > 8, "supply the built module, not an empty Wasm header")
    check_build_paths(module, project)
    matched = compare_build_output(project, module)
    built = invoke("pack", "--out", "viewer", project)
    archive, = (root / "viewer").glob("*.irisplugin")
    data = archive.read_bytes()
    digest = sha256(data).hexdigest()
    selected = invoke("check", "--sha256", digest, archive)
    require(selected["digest_matched"] and built["archive"] == archive.name, "wrong viewer archive")
    for report in (built, selected):
        require(report["sha256"] == digest and report["minimum_api"] == manifest["api_version"]
                and report["permissions"] == manifest["permissions"] and report["viewer"] == manifest["viewer"]
                and report["verification"] == "UNVERIFIED" and not report["publishable"]
                and not report["runtime_executed"] and not report["signed"] and report["grants"] == [],
                "wrong viewer scope")
    files = {"plugin.json": canonical(manifest), "plugin.wasm": module}
    cross_check(data, files)

    # Even independently assembled ZIPs with correct hashes must reject
    # incompatible minima, missing capabilities and undeclared contributions.
    target = root / "invalid-viewer.irisplugin"
    for field, variant in (
        ("api_version", manifest | {"api_version": "0.0.9"}),
        ("permissions", manifest | {"permissions": []}),
        ("permissions", {key: value for key, value in manifest.items() if key != "viewer"}),
        ("viewer", manifest | {"viewer": {"experiment": 1, "magic_hex": "not-hex"}}),
    ):
        raw = stored(files | {"plugin.json": canonical(variant)})
        target.write_bytes(raw)
        issue = invoke("check", "--sha256", sha256(raw).hexdigest(), target, status=1)
        require(issue["diagnostics"][0]["field"] == field, f"wrong viewer diagnostic for {field}")
    target.write_bytes(stored(files | {"plugin.wasm": module[:-1]}))
    issue = invoke("check", "--sha256", digest, target, status=1)
    require(issue["diagnostics"][0]["field"] == "sha256", "viewer replacement accepted")
    require(archive.read_bytes() == data and (project / "plugin.json").read_bytes() == source
            and (project / "plugin.wasm").read_bytes() == module, "viewer input changed")
    return dict(archive_sha256=digest, wasm_sha256=sha256(module).hexdigest(),
                build_output_matched=matched, wasm_check=selected["wasm_check"])


def replay(root, cli, validator, legacy_validator=None, reference=None, viewer_project=None):
    env = {name: str(root) for name in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]

    def invoke(*args, binary=cli, status=0):
        proc = subprocess.run([binary, *args], cwd=root, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=20, check=False)
        require(proc.returncode == status and not proc.stderr,
                f"unexpected {args[0]} exit {proc.returncode}, expected {status}")
        require(str(root).encode() not in proc.stdout, "local path in response")
        report = json.loads(proc.stdout)
        require(report["ok"] is (status == 0), "unexpected result")
        return report

    def cross_check(data, expected, error=None):
        # Only stage known fixture paths and bytes, never extract untrusted names.
        with tempfile.TemporaryDirectory(dir=root) as stage, zipfile.ZipFile(io.BytesIO(data)) as archive:
            require(archive.namelist() == sorted(expected), "unexpected SDK file set")
            for name, content in expected.items():
                actual = archive.read(name)
                require(actual == content, "wrong SDK input")
                path = Path(stage) / name
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(actual)
            manifest = json.loads(expected["plugin.json"])
            for version, binary in (("0.0.10", validator), ("0.0.9", legacy_validator)):
                if not binary:
                    continue
                if version == "0.0.9" and "viewer" in manifest:
                    reason = "schema"
                elif version == "0.0.9" and any(
                    manifest.get(k) == empty
                    for k, empty in (("dependencies", []), ("delivery_contracts", []), ("viewport_gestures", {}))
                ):
                    reason = "unknown_key"
                else:
                    reason = error
                sdk = invoke("--dir", stage, binary=binary, status=int(bool(reason)))
                require(sdk["api_version"] == version, f"wrong validator for API {version}")
                if reason:
                    require(sdk["diagnostics"][0]["code"] == reason, "unexpected SDK rejection")
                else:
                    require(not sdk.get("diagnostics") and sdk["plugin"] == {
                        "id": manifest["id"], "version": manifest["version"],
                        "permissions": manifest.get("permissions", []), "entry": manifest["entry"],
                    }, "wrong SDK result")

    invoke("create", "--template", "js", "mark.js")
    script = invoke("preview", "mark.js")
    require(script["validation"] == "script_declaration" and script["preview"]["focus"] == "demo.mark"
            and script["runtime_executed"] is True and script["grants"] == ["annotations"],
            "wrong script dev sandbox scope")
    script_packed = invoke("pack", "--out", "script", "mark.js")
    require(script_packed["entry"] == "plugin.js" and not script_packed["runtime_executed"]
            and script_packed["script_check"] == "compiled_ast_sandbox",
            "wrong script package output")
    script_archive = root / "script" / script_packed["archive"]
    script_digest = script_packed["sha256"]
    script_checked = invoke("check", "--sha256", script_digest, script_archive)
    require(script_checked["digest_matched"] and not script_checked["runtime_executed"],
            "wrong script archive check")
    script_tested = invoke("test", "--sha256", script_digest, script_archive)
    require(script_tested["runtime_executed"] and script_tested["checks"]["sandbox_isolation"]["passed"],
            "wrong script archive test")
    invoke("create", "--template", "config", "review")
    project = root / "review"
    (project / "assets").mkdir()
    (project / "assets/notes.txt").write_bytes(b"offline fixture\n")
    (project / "ignored.txt").write_bytes(b"never copied")
    manifest = json.loads((project / "plugin.json").read_bytes())
    require(manifest["api_version"] == "0.0.9", "starter raised the minimum API")
    files = {"plugin.json": canonical(manifest), "assets/notes.txt": b"offline fixture\n"}
    name = "demo.review-v0.0.1.irisplugin"
    source_preview = invoke("preview", "review")["preview"]
    result = invoke("pack", "--out", "candidate", "review")
    require(result["archive"] == name and result["verification"] == "UNVERIFIED"
            and not result["publishable"] and not result["signed"], "wrong release boundary")
    candidate = root / "candidate" / name
    data = candidate.read_bytes()
    digest = sha256(data).hexdigest()
    require(digest == result["sha256"], "CLI digest mismatch")
    require((candidate.parent / "SHA256SUMS").read_bytes() == f"{digest}  {name}\n".encode(), "wrong sums")
    shutil.rmtree(project)
    with zipfile.ZipFile(io.BytesIO(data)) as package:
        require(package.namelist() == sorted(files), "unexpected file set")
        for entry in package.infolist():
            require(entry.compress_type == zipfile.ZIP_STORED and entry.date_time == (1980, 1, 1, 0, 0, 0)
                    and stat.S_IMODE(entry.external_attr >> 16) == 0o644, "non-portable metadata")
            require(package.read(entry) == files[entry.filename], "unexpected bytes")
    checked = invoke("check", "--sha256", digest, candidate)
    require(checked["digest_matched"] and checked["verification"] == "UNVERIFIED", "unbound check")
    preview = invoke("preview", "--sha256", digest, candidate)
    require(preview["archive"] == checked and preview["preview"] == source_preview
            and preview["preview"]["sample_seek_target_seconds"] == 5
            and not preview["runtime_executed"] and preview["grants"] == [], "wrong archive preview")
    test = invoke("test", "--expect-position", "5", "--sha256", digest, candidate)
    require(test["archive"]["sha256"] == digest and not test["runtime_executed"], "wrong scenario input")
    require(checked["api_version"] == "0.0.10" and checked["minimum_api"] == "0.0.9",
            "wrong CLI or package API")
    cross_check(data, files)

    if reference:
        invoke("check", "--sdk-reference", reference)
        landed = invoke("dev", "--sha256", digest, "--sdk-reference", reference, candidate)
        require(landed["archive"] == checked and landed["preview"]["sample_window"] == 2
                and landed["preview"]["sample_seek_target_seconds"] == 124.75, "wrong SDK preview")
        for minimum, identity in (("0.0.9", "example.notebook"), ("0.0.10", "example.viewer")):
            source = (reference / minimum / "plugin.json").read_bytes()
            wire = json.loads(source)
            require(wire["id"] == identity and wire["version"] == "0.0.1"
                    and wire["api_version"] == minimum and wire["entry"] == "plugin.wasm",
                    "unexpected reference manifest")
            project.mkdir()
            (project / "plugin.json").write_bytes(source)
            module = minimal_v2_wasm()
            (project / "plugin.wasm").write_bytes(module)
            invoke("check", project)
            built = invoke("pack", "--out", minimum, project)
            require((project / "plugin.json").read_bytes() == source, "reference input changed")
            shutil.rmtree(project)
            sample = root / minimum / f"{identity}-v0.0.1.irisplugin"
            archive = sample.read_bytes()
            selected = invoke("check", "--sha256", sha256(archive).hexdigest(), sample)
            require(selected["digest_matched"] and selected["sha256"] == built["sha256"], "wrong sample")
            refused = invoke("preview", "--sha256", selected["sha256"], sample, status=1)
            require(refused["diagnostics"][0]["field"] == "entry" and refused["preview"] is None
                    and not refused["runtime_executed"] and refused["grants"] == [], "Wasm preview accepted")
            for report in (built, selected):
                require(report["minimum_api"] == minimum and report["permissions"] == wire["permissions"]
                        and report.get("viewer") == wire.get("viewer")
                        and report["wasm_check"] == "sections_imports_exports"
                        and not report["runtime_executed"] and report["grants"] == []
                        and report["verification"] == "UNVERIFIED" and not report["publishable"]
                        and not report["signed"], "wrong sample scope")
            cross_check(archive, {"plugin.json": canonical(wire), "plugin.wasm": module})

    # Independently produced ZIPs must validate without consulting sibling projects.
    target = root / "portable.irisplugin"
    target.write_bytes(stored(files))
    invoke("check", target)

    # The ID and version match. A fresh permission request invalidates the
    # reviewed digest even when the replacement is independently well formed.
    alternate = stored(files | {"plugin.json": canonical(manifest | {"permissions": ["read_state"]})})
    target.write_bytes(alternate)
    unpinned = invoke("check", target)
    require(unpinned["permissions"] == ["read_state"] and not unpinned["digest_matched"]
            and not unpinned["publishable"], "replacement was implicitly accepted")
    for command in (("check",), ("preview",), ("test", "--expect-position", "5")):
        refusal = invoke(*command, "--sha256", digest, target, status=1)
        require(refusal["diagnostics"][0]["field"] == "sha256", "wrong replacement diagnostic")
    require(target.read_bytes() == alternate, "replacement changed")
    restricted = stored(files | {"plugin.json": canonical(manifest | {"permissions": ["annotations"]})})
    target.write_bytes(restricted)
    reviewed = sha256(restricted).hexdigest()
    invoke("check", "--sha256", reviewed, target)
    refused = invoke("preview", "--sha256", reviewed, target, status=1)
    require(refused["diagnostics"][0]["field"] == "permissions" and refused["preview"] is None
            and refused["archive"] is None and refused["grants"] == [], "digest granted preview permissions")

    # A valid digest cannot make an SDK-rejected declaration or tree portable.
    def rejected(inputs, field, reason):
        raw = stored(inputs)
        cross_check(raw, inputs, reason)
        for name, content in inputs.items():
            path = project / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(content)
        invoke("lint", project)
        if reason == "unknown_key":
            failure = invoke("check", project, status=1)
            require(failure["diagnostics"][0]["field"] == field, f"missing {field} diagnostic")
        failure = invoke("pack", "--out", "denied", project, status=1)
        require(failure["diagnostics"][0]["field"] == field and not (root / "denied").exists(),
                f"unexpected {field} pack result")
        require(all((project / name).read_bytes() == content for name, content in inputs.items()),
                "rejected source changed")
        shutil.rmtree(project)
        target.write_bytes(raw)
        failure = invoke("check", "--sha256", sha256(raw).hexdigest(), target, status=1)
        require(failure["diagnostics"][0]["field"] == field and target.read_bytes() == raw,
                f"unexpected {field} archive result")

    # Explicit empty defaults for skip_serializing_if fields match host decode_exact.
    for field, empty in (("dependencies", []), ("delivery_contracts", []), ("viewport_gestures", {})):
        explicit = {"plugin.json": canonical(manifest | {field: empty})}
        for name, content in explicit.items():
            path = project / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(content)
        invoke("lint", project)
        invoke("check", project)
        packed = invoke("pack", "--out", f"explicit-{field}", project)
        archive_bytes = (root / f"explicit-{field}" / packed["archive"]).read_bytes()
        cross_check(archive_bytes, explicit)
        shutil.rmtree(project)
        target.write_bytes(stored(explicit))
        invoke("check", "--sha256", sha256(target.read_bytes()).hexdigest(), target)
    # Unknown top-level keys remain rejected in both CLI and SDK validators.
    unknown_extra = {"plugin.json": canonical(manifest | {"unknown_extra": 1})}
    target.write_bytes(stored(unknown_extra))
    invoke("check", target, status=1)
    cross_check(target.read_bytes(), unknown_extra, "schema")
    # assets/ is the first directory. Other empty defaults survive exact decoding.
    kept = {"plugin.json": canonical(manifest | {"commands": [], "permissions": [], "network": {}})}
    deepest = "assets/" + "d/" * 15
    # plugin.json + assets/ + 511 subdirectories with one file each = 1024.
    full = kept | {f"assets/d{index}/note": b"x" for index in range(511)}
    for valid in (kept | {deepest + "note": b"ok"}, full):
        target.write_bytes(stored(valid))
        invoke("check", target)
        cross_check(target.read_bytes(), valid)
    rejected(kept | {deepest + "d/note": b"too deep"}, "assets", "asset_depth")
    rejected(full | {"assets/d0/extra": b"x"}, "path", "entry_limit")

    for extra in ({"assets/../escape": b"x"}, {"assets/NOTES.TXT": b"x"}, {"plugin.wasm": b"undeclared"},
                  {"assets/name": b"file", "assets/name/child": b"x"}, {"assets/bin": b"\x7fELF..."},
                  {"plugin.json": b'{"id":"invalid","id":"ambiguous"}'}):
        target.write_bytes(stored(files | extra))
        before = target.read_bytes()
        invoke("check", target, status=1)
        require(target.read_bytes() == before and not (root / "escape").exists(), "modified input")
    changed = bytearray(stored(files))
    changed[30] ^= 1  # local name now disagrees with the central directory
    for invalid in (bytes(changed), data[:-1], data + b"unexpected", data.replace(b"offline", b"changed")):
        target.write_bytes(invalid)
        invoke("check", target, status=1)
    require(candidate.read_bytes() == data, "original candidate changed")
    report = dict(ok=True, sha256=digest, sdk_checked=bool(validator), legacy_sdk_checked=bool(legacy_validator),
                  reference_checked=bool(reference), runtime_executed=False, published=False)
    if viewer_project:
        if viewer_project / "reference" != reference:
            invoke("check", "--sdk-reference", viewer_project / "reference")
        report["viewer"] = check_viewer_project(root, viewer_project, invoke, cross_check)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--validator", type=Path)
    parser.add_argument("--legacy-validator", type=Path, help="trusted original 0.0.9 validate-manifest")
    parser.add_argument("--sdk-reference", type=Path, help="absolute path to the exported SDK reference")
    parser.add_argument("--viewer-project", type=Path, help="absolute path to the built viewer starter")
    args = parser.parse_args()
    for binary in (args.cli, args.validator, args.legacy_validator):
        if binary and (not binary.is_absolute() or binary.is_symlink() or not binary.is_file()):
            parser.error("supply a trusted absolute executable path")
    if args.sdk_reference and not args.sdk_reference.is_absolute():
        parser.error("supply an absolute SDK reference path")
    if args.viewer_project:
        if not args.viewer_project.is_absolute() or args.viewer_project.is_symlink() or not args.viewer_project.is_dir():
            parser.error("supply an absolute path to a regular viewer directory")
        if not args.sdk_reference:
            args.sdk_reference = args.viewer_project / "reference"
    try:
        with tempfile.TemporaryDirectory(prefix="iris-author-archive-") as tmp:
            print(json.dumps(replay(Path(tmp), args.cli, args.validator, args.legacy_validator,
                                    args.sdk_reference, args.viewer_project), sort_keys=True))
    except ReplayError as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
