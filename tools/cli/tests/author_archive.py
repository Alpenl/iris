"""Portable V2 author archive regression. No checkout, network or Cargo required.

python3 -B author_archive.py --cli /absolute/iris-cli [--validator /absolute/validate-manifest]

Use only trusted prebuilt executables. The optional SDK validator receives the
exact files from the selected archive. This test neither signs nor publishes.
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


def replay(root, cli, validator):
    env = {name: str(root) for name in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]

    def invoke(*args, binary=cli, status=0):
        proc = subprocess.run([binary, *args], cwd=root, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=20, check=False)
        require(proc.returncode == status and not proc.stderr, f"unexpected {args[0]} exit")
        require(str(root).encode() not in proc.stdout, "local path in response")
        report = json.loads(proc.stdout)
        require(report["ok"] is (status == 0), "unexpected result")
        return report

    invoke("create", "--template", "config", "review")
    project = root / "review"
    (project / "assets").mkdir()
    (project / "assets/notes.txt").write_bytes(b"offline fixture\n")
    (project / "ignored.txt").write_bytes(b"never copied")
    manifest = json.loads((project / "plugin.json").read_bytes())
    files = {
        "plugin.json": (json.dumps(manifest, ensure_ascii=False, separators=(",", ":"), sort_keys=True) + "\n").encode(),
        "assets/notes.txt": b"offline fixture\n",
    }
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
    if validator:
        stage = root / "inspected"
        # Use the explicitly verified file set only, never extract unknown paths.
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            for path in files:
                (stage / path).parent.mkdir(exist_ok=True, parents=True)
                (stage / path).write_bytes(archive.read(path))
        sdk = invoke("--dir", stage, binary=validator)
        require(sdk["api_version"] == checked["api_version"] and not sdk.get("diagnostics")
                and sdk["plugin"] == {"id": manifest["id"], "version": manifest["version"],
                                      "permissions": [], "entry": None}, "wrong SDK result")

    # Independently produced ZIPs must validate without consulting sibling projects.
    target = root / "portable.irisplugin"
    target.write_bytes(stored(files))
    invoke("check", target)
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
    return dict(ok=True, sha256=digest, sdk_checked=bool(validator), runtime_executed=False, published=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--validator", type=Path)
    args = parser.parse_args()
    for binary in (args.cli, args.validator):
        if binary and (not binary.is_absolute() or binary.is_symlink() or not binary.is_file()):
            parser.error("supply a trusted absolute executable path")
    with tempfile.TemporaryDirectory(prefix="iris-author-archive-") as tmp:
        print(json.dumps(replay(Path(tmp), args.cli, args.validator), sort_keys=True))


if __name__ == "__main__":
    main()
