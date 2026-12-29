"""Portable V2 author archive regression. No checkout, network or Cargo required.

python3 -B author_archive.py --cli /absolute/iris-cli [--validator /absolute/validate-manifest]

Use trusted prebuilt executables. The optional 0.0.10 and 0.0.9 validators
receive the exact files in each selected archive. --sdk-reference adds both
exported manifests with a synthetic Wasm header. No guest, signing or publish.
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


def require(condition, message):
    if not condition:
        raise ValueError(message)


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


def replay(root, cli, validator, legacy_validator=None, reference=None):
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
                reason = "schema" if version == "0.0.9" and "viewer" in manifest else error
                sdk = invoke("--dir", stage, binary=binary, status=int(bool(reason)))
                require(sdk["api_version"] == version, f"wrong validator for API {version}")
                if reason:
                    require(sdk["diagnostics"][0]["code"] == reason, "unexpected SDK rejection")
                else:
                    require(not sdk.get("diagnostics") and sdk["plugin"] == {
                        "id": manifest["id"], "version": manifest["version"],
                        "permissions": manifest.get("permissions", []), "entry": manifest["entry"],
                    }, "wrong SDK result")

    invoke("create", "--template", "config", "review")
    project = root / "review"
    (project / "assets").mkdir()
    (project / "assets/notes.txt").write_bytes(b"offline fixture\n")
    (project / "ignored.txt").write_bytes(b"never copied")
    manifest = json.loads((project / "plugin.json").read_bytes())
    require(manifest["api_version"] == "0.0.9", "starter raised the minimum API")
    files = {"plugin.json": canonical(manifest), "assets/notes.txt": b"offline fixture\n"}
    name = "demo.review-v0.0.1.irisplugin"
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
    test = invoke("test", "--expect-position", "5", "--sha256", digest, candidate)
    require(test["archive"]["sha256"] == digest and not test["runtime_executed"], "wrong scenario input")
    require(checked["api_version"] == "0.0.10" and checked["minimum_api"] == "0.0.9",
            "wrong CLI or package API")
    cross_check(data, files)

    if reference:
        invoke("check", "--sdk-reference", reference)
        for minimum, identity in (("0.0.9", "example.notebook"), ("0.0.10", "example.viewer")):
            source = (reference / minimum / "plugin.json").read_bytes()
            wire = json.loads(source)
            require(wire["id"] == identity and wire["version"] == "0.0.1"
                    and wire["api_version"] == minimum and wire["entry"] == "plugin.wasm",
                    "unexpected reference manifest")
            project.mkdir()
            (project / "plugin.json").write_bytes(source)
            header = b"\0asm\x01\0\0\0"
            (project / "plugin.wasm").write_bytes(header)
            invoke("check", project)
            built = invoke("pack", "--out", minimum, project)
            require((project / "plugin.json").read_bytes() == source, "reference input changed")
            shutil.rmtree(project)
            sample = root / minimum / f"{identity}-v0.0.1.irisplugin"
            archive = sample.read_bytes()
            selected = invoke("check", "--sha256", sha256(archive).hexdigest(), sample)
            require(selected["digest_matched"] and selected["sha256"] == built["sha256"], "wrong sample")
            for report in (built, selected):
                require(report["minimum_api"] == minimum and report["permissions"] == wire["permissions"]
                        and report.get("viewer") == wire.get("viewer") and report["wasm_check"] == "header_only"
                        and not report["runtime_executed"] and report["grants"] == []
                        and report["verification"] == "UNVERIFIED" and not report["publishable"]
                        and not report["signed"], "wrong sample scope")
            cross_check(archive, {"plugin.json": canonical(wire), "plugin.wasm": header})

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
    for command in (("check",), ("test", "--expect-position", "5")):
        refusal = invoke(*command, "--sha256", digest, target, status=1)
        require(refusal["diagnostics"][0]["field"] == "sha256", "wrong replacement diagnostic")
    require(target.read_bytes() == alternate, "replacement changed")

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

    for field, empty in (("dependencies", []), ("delivery_contracts", []), ("viewport_gestures", {})):
        rejected({"plugin.json": canonical(manifest | {field: empty})}, field, "unknown_key")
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
    return dict(ok=True, sha256=digest, sdk_checked=bool(validator), legacy_sdk_checked=bool(legacy_validator),
                reference_checked=bool(reference), runtime_executed=False, published=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--validator", type=Path)
    parser.add_argument("--legacy-validator", type=Path, help="trusted original 0.0.9 validate-manifest")
    parser.add_argument("--sdk-reference", type=Path, help="absolute path to the exported SDK reference")
    args = parser.parse_args()
    for binary in (args.cli, args.validator, args.legacy_validator):
        if binary and (not binary.is_absolute() or binary.is_symlink() or not binary.is_file()):
            parser.error("supply a trusted absolute executable path")
    if args.sdk_reference and not args.sdk_reference.is_absolute():
        parser.error("supply an absolute SDK reference path")
    with tempfile.TemporaryDirectory(prefix="iris-author-archive-") as tmp:
        print(json.dumps(replay(Path(tmp), args.cli, args.validator, args.legacy_validator,
                                args.sdk_reference), sort_keys=True))


if __name__ == "__main__":
    main()
