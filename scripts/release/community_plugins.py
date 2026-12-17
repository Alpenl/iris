"""Check the public directory and release archives with the staged Iris binary."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile

REGISTRY = "https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json"
BASELINE = Path(__file__).resolve().parents[2] / "examples/registry.json"


def fetch(url, limit):
    return subprocess.run(
        ["curl", "-q", "-fsSL", "--proto", "=https", "--max-time", "60",
         "--retry", "2", "--max-filesize", str(limit), url],
        check=True, stdout=subprocess.PIPE, timeout=200,
    ).stdout


def version(value):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError(f"Invalid version {value!r}")
    return tuple(map(int, value.split(".")))


def check_entry(entry, binary, host_version, directory):
    pid, repo = entry["id"], entry["github_spec"]
    if not re.fullmatch(r"[a-zA-Z0-9_.-]+", pid) or not re.fullmatch(r"[\w-]+/[\w.-]+", repo, re.ASCII):
        raise ValueError("Invalid plugin ID or GitHub repository")
    if version(entry.get("min_iris_version", "0.0.0")) > version(host_version):
        raise ValueError(f"{pid} requires a newer Iris")
    base = f"https://github.com/{repo}/releases/latest/download"
    sums = fetch(f"{base}/SHA256SUMS", 65536).decode().splitlines()
    matches = [m.groups() for line in sums if (m := re.fullmatch(
        rf"([0-9a-f]{{64}})\s+\*?({re.escape(pid)}-v([0-9.]+)\.irisplugin)", line))]
    if len(matches) != 1:
        raise ValueError(f"{pid}: expected one versioned archive")
    digest, name, release = matches[0]
    version(release)
    data = fetch(f"{base}/{name}", 64 << 20)
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"{pid}: SHA256SUMS mismatch")
    archive = directory / name
    archive.write_bytes(data)
    result = subprocess.run([str(binary), "--check-plugin-archive", str(archive)],
                            stdout=subprocess.PIPE, timeout=90)
    report = json.loads(result.stdout)
    if result.returncode or report["ok"] is not True or (report["plugin_id"], report["version"]) != (pid, release):
        raise ValueError(f"{pid}: host rejected release or identity mismatch: {report!r}")
    with zipfile.ZipFile(archive) as package:
        manifest = json.loads(package.read("plugin.json"))
    if manifest["api_version"] != entry["api_version"]:
        raise ValueError(f"{pid}: registry and archive API differ")
    print(f"{pid} {release} API {entry['api_version']} -> {report['api_version']} OK", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    registry = json.loads(fetch(REGISTRY, 512 << 10))
    entries = registry["entries"]
    ids = {e["id"] for e in entries}
    required = {e["id"] for e in json.loads(BASELINE.read_text(encoding="utf-8"))["entries"]}
    if registry["schema_version"] != 1 or len(ids) != len(entries) or not required <= ids or not ids:
        raise ValueError(f"Invalid registry or missing community plugins: {required - ids}")
    with tempfile.TemporaryDirectory() as tmp:
        for entry in entries:
            check_entry(entry, args.binary.resolve(), args.version, Path(tmp))


if __name__ == "__main__":
    main()
