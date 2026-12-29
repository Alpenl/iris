"""Check the public directory and release archives with the staged Iris binary."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import legacy_snapshot
from run_evidence import parse_evidence_json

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


def same_json(left, right):
    # Preserve JSON types in nested contracts. Python compares True, 1 and 1.0 as equal.
    return json.dumps(left, sort_keys=True, allow_nan=False) == json.dumps(right, sort_keys=True, allow_nan=False)


def check_entry(entry, binary, host_version, directory, *, frozen=None):
    try:
        pid, repo = entry["id"], entry["github_spec"]
    except (KeyError, TypeError) as error:
        raise ValueError("Registry entry is missing required id/github_spec") from error
    if not re.fullmatch(r"[a-zA-Z0-9_.-]+", pid) or not re.fullmatch(r"[\w-]+/[\w.-]+", repo, re.ASCII):
        raise ValueError("Invalid plugin ID or GitHub repository")
    api_version = entry.get("api_version")
    if not isinstance(api_version, str):
        raise ValueError(f"{pid}: registry entry must declare api_version")
    version(api_version)
    min_iris_version = entry.get("min_iris_version")
    if min_iris_version is None:
        min_iris_version = "0.0.0"
    if not isinstance(min_iris_version, str):
        raise ValueError(f"{pid}: invalid min_iris_version")
    try:
        requires_newer_iris = version(min_iris_version) > version(host_version)
    except ValueError as error:
        raise ValueError(f"{pid}: invalid min_iris_version {min_iris_version!r}") from error
    if requires_newer_iris:
        raise ValueError(f"{pid} requires a newer Iris")
    base = f"https://github.com/{repo}/releases/latest/download"
    sums = fetch(f"{base}/SHA256SUMS", 65536).decode().splitlines()
    matches = [m.groups() for line in sums if (m := re.fullmatch(
        rf"([0-9a-f]{{64}})\s+\*?({re.escape(pid)}-v([0-9.]+)\.irisplugin)", line))]
    if len(matches) != 1:
        raise ValueError(f"{pid}: expected one versioned archive")
    digest, name, release = matches[0]
    version(release)
    if frozen is not None and frozen["tag"] == f"v{release}" and digest != frozen["sha256"]:
        raise ValueError(f"{pid}: checksum differs from the frozen release for v{release}")
    data = fetch(f"{base}/{name}", 64 << 20)
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"{pid}: SHA256SUMS mismatch")
    archive = directory / name
    archive.write_bytes(data)
    result = subprocess.run([str(binary), "--check-plugin-archive", str(archive)],
                            stdout=subprocess.PIPE, timeout=90)
    report = parse_evidence_json(result.stdout)
    if result.returncode or report["ok"] is not True or (report["plugin_id"], report["version"]) != (pid, release):
        raise ValueError(f"{pid}: host rejected release or identity mismatch: {report!r}")
    with zipfile.ZipFile(archive) as package:
        manifest = parse_evidence_json(package.read("plugin.json"))
    if manifest.get("api_version") != api_version:
        raise ValueError(f"{pid}: registry and archive API differ")
    if not same_json(manifest.get("dependencies", []), entry.get("dependencies", [])):
        raise ValueError(f"{pid}: registry and archive dependencies differ")
    print(f"{pid} {release} API {api_version} -> {report['api_version']} OK", flush=True)


def verified_entries(candidate, live):
    """Test the staged schema and every live package before changing Discover."""
    if (not isinstance(candidate, dict) or type(candidate.get("schema_version")) is not int
            or candidate["schema_version"] != 2):
        raise ValueError("Invalid candidate registry schema")
    entries = candidate.get("entries")
    if not isinstance(entries, list) or not entries:
        raise ValueError("Empty or invalid candidate registry")
    ids = set()
    for entry in entries:
        if not isinstance(entry, dict) or not isinstance(entry.get("id"), str):
            raise ValueError("Invalid registry entry or missing id")
        key = entry["id"].lower()
        if key in ids:
            raise ValueError(f"Duplicate registry entry: {key}")
        ids.add(key)
    if (not isinstance(live, dict) or type(live.get("schema_version")) is not int
            or not 0 < live["schema_version"] <= candidate["schema_version"]
            or not same_json(live.get("entries"), entries)):
        raise ValueError("Candidate entries must match the entire live community directory")
    return entries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    _, pins = legacy_snapshot.inputs()
    frozen = pins["community"]
    entries = verified_entries(parse_evidence_json(BASELINE.read_bytes()),
                               parse_evidence_json(fetch(REGISTRY, 512 << 10)))
    # The candidate and public directory can change together. Neither can retire a commitment.
    missing = frozen.keys() - {entry["id"] for entry in entries}
    if not frozen or missing:
        raise ValueError(f"Missing frozen community packages: {sorted(missing)}")
    with tempfile.TemporaryDirectory() as tmp:
        for entry in entries:
            check_entry(entry, args.binary.resolve(), args.version, Path(tmp), frozen=frozen.get(entry["id"]))


if __name__ == "__main__":
    main()
