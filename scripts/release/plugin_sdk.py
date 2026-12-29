#!/usr/bin/env python3
"""Validate the plugin SDK consumer and immutable crates.io package identities."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import time
import tomllib
import urllib.request

CRATES = ("iris-api", "iris-plugin-sdk")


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


def verify_consumer(packages, version, published=None):
    for name in CRATES:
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
        if name == "iris-plugin-sdk" and "iris-api" not in row["dependencies"]:
            raise ValueError("SDK did not resolve the candidate API")


def read_index(name):
    # Both established crates must have a complete sparse-index record. An HTTP
    # error, including 404, is not evidence that an individual version is free.
    request = urllib.request.Request(
        f"https://index.crates.io/ir/is/{name}",
        headers={"User-Agent": "iris-plugin-sdk-publish (github actions)", "Cache-Control": "no-cache"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return [json.loads(line) for line in response]


def pending(version, digests, fetch=read_index):
    missing = []
    for name in CRATES:
        entries = fetch(name)
        if not entries or any(row["name"] != name for row in entries):
            raise ValueError(f"Invalid index for {name}")
        rows = [row for row in entries if row["vers"] == version]
        if not rows:
            missing.append(name)
        elif len(rows) != 1 or rows[0]["yanked"] is not False or rows[0]["cksum"] != digests[name]:
            raise ValueError(f"{name} {version} already exists with conflicting contents or status")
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
