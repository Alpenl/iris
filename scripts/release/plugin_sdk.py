#!/usr/bin/env python3
"""Validate the plugin SDK consumer and immutable crates.io package identities."""
import argparse
import hashlib
from pathlib import Path
import re
import sys
import time
import tomllib
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from run_evidence import parse_evidence_json

CRATES = ("iris-api", "iris-plugin-sdk")


def release_versions(sdk, api):
    pair = {"iris-api": sdk if api is None else api, "iris-plugin-sdk": sdk}
    if any(not isinstance(value, str) or not re.fullmatch(r"0\.0\.(0|[1-9][0-9]*)", value)
           for value in pair.values()):
        raise ValueError("Expected API and SDK releases in the 0.0.x series")
    return pair


def package_version():
    versions = set()
    for name in CRATES:
        with (Path("crates") / name / "Cargo.toml").open("rb") as stream:
            package = tomllib.load(stream)["package"]
        if package["name"] != name or not re.fullmatch(r"0\.0\.(0|[1-9][0-9]*)", package["version"]):
            raise ValueError(f"Expected {name} in the 0.0.x series")
        versions.add(package["version"])
    if len(versions) != 1:
        raise ValueError("API and SDK versions must match")
    return versions.pop()


def verify_consumer(packages, version, published=None, *, api_version=None):
    def requires(row, name):
        dependencies = row.get("dependencies")
        return isinstance(dependencies, list) and dependencies.count(name) == 1

    for name, version in release_versions(version, api_version).items():
        rows = [p for p in packages if p["name"] == name]
        if len(rows) != 1 or rows[0]["version"] != version:
            raise ValueError(f"Expected only {name} {version} in the consumer lock")
        row = rows[0]
        if published is None:
            if "source" in row:
                raise ValueError(f"Consumer did not use the local {name} candidate")
        elif (row.get("source") != "registry+https://github.com/rust-lang/crates.io-index"
              or row.get("checksum") != published[name]):
            raise ValueError(f"Published {name} differs from the reviewed package")
        if name == "iris-plugin-sdk" and not requires(row, "iris-api"):
            raise ValueError("SDK did not resolve the candidate API")
    if not any(p["name"] not in CRATES and "source" not in p and requires(p, "iris-plugin-sdk") for p in packages):
        raise ValueError("No local consumer resolved the candidate SDK")


def read_index(name):
    # Both established crates must have a complete sparse-index record. An HTTP
    # error, including 404, is not evidence that an individual version is free.
    request = urllib.request.Request(
        f"https://index.crates.io/ir/is/{name}",
        headers={"User-Agent": "iris-plugin-sdk-publish (github actions)", "Cache-Control": "no-cache"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        raw = response.read((4 << 20) + 1)
        if len(raw) > 4 << 20:
            raise ValueError("Incomplete SDK index")
        return [parse_evidence_json(line) for line in raw.splitlines()]


def pending(version, digests, fetch=read_index, *, api_version=None):
    pair = release_versions(version, api_version)
    if set(digests) != pair.keys() or any(not re.fullmatch(r"[0-9a-f]{64}", digest)
                                         for digest in digests.values()):
        raise ValueError("Expected both independently reviewed package digests")
    missing = []
    for name, version in pair.items():
        entries = fetch(name)
        if (not entries or any(not isinstance(row, dict) or row.get("name") != name
                               or not isinstance(row.get("vers"), str) for row in entries)):
            raise ValueError(f"Invalid index for {name}")
        rows = [row for row in entries if row["vers"] == version]
        if not rows:
            missing.append(name)
        elif len(rows) != 1 or rows[0].get("yanked") is not False or rows[0].get("cksum") != digests[name]:
            raise ValueError(f"{name} {version} already exists with conflicting contents or status")
        elif name == "iris-plugin-sdk":
            # The checksum binds the archive. Cargo resolves dependencies using
            # the sparse index, so a correct archive alone is insufficient.
            deps = rows[0].get("deps")
            if not isinstance(deps, list) or any(not isinstance(dep, dict) for dep in deps):
                raise ValueError("SDK registry dependencies missing")
            api = [d for d in deps if "iris-api" in (d.get("name"), d.get("package"))]
            required = pair["iris-api"]
            if (len(api) != 1 or api[0].get("name") != "iris-api" or api[0].get("package") is not None
                    or api[0].get("req") not in (required, "^" + required, "=" + required)
                    or api[0].get("kind") != "normal" or api[0].get("optional") is not False
                    or api[0].get("registry") is not None or api[0].get("target") is not None):
                raise ValueError("Published SDK does not require the reviewed API")
    if missing == ["iris-api"]:
        raise ValueError("SDK exists without the matching API. Inspect the partial release")
    return missing


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("version", "candidate", "pending", "wait", "published"))
    parser.add_argument("--lock", type=Path)
    parser.add_argument("--packages", type=Path)
    args = parser.parse_args()
    version = package_version()
    if args.command == "version":
        print(version)
        return
    digests = None
    if args.command != "candidate":
        if not args.packages:
            parser.error("--packages required")
        digests = {name: hashlib.sha256((args.packages / f"{name}-{version}.crate").read_bytes()).hexdigest()
                   for name in CRATES}
    if args.command in ("candidate", "published"):
        if not args.lock:
            parser.error("--lock required")
        with args.lock.open("rb") as stream:
            verify_consumer(tomllib.load(stream)["package"], version, digests)
    elif args.command == "pending":
        print("pending=" + " ".join(pending(version, digests)))
    else:
        for _ in range(30):
            if not pending(version, digests):
                print(f"Both published crates match the reviewed {version} packages")
                return
            time.sleep(10)
        raise RuntimeError("Partial release or delayed index. Inspect both versions before a new dispatch")


if __name__ == "__main__":
    main()
