#!/usr/bin/env python3
"""Publish a complete, pinned Iris draft or audit a public release without credentials."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import hashlib
import http.client
from importlib import import_module
import io
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile

sys.dont_write_bytecode = True
prefix = f"{__package__}." if __package__ else ""
sign = import_module(prefix + "sign-latest-manifest")
gate = import_module(prefix + "check-release-gate")
PLATFORMS = ("macos-arm64", "macos-x86_64", "windows-x86_64")
PAIR = {"latest.json": 512 * 1024, "latest.json.sig": 1024}
SEMVER = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")
SHA256 = re.compile("[0-9a-f]{64}")


class ReleaseError(ValueError):
    """Only controlled diagnostics are printed. Transport errors can include credentials."""


def require(ok, message):
    if not ok:
        raise ReleaseError(message)


def version_key(version):
    require(SEMVER.fullmatch(version), "Invalid stable version")
    return tuple(map(int, version.split(".")))


def unique_pairs(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "Ambiguous JSON object")
    return result


class ReleaseRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        target = urllib.parse.urlsplit(newurl)
        require(not req.has_header("Authorization") and target.scheme == "https" and
                target.netloc in {"github.com", "release-assets.githubusercontent.com",
                                  "objects.githubusercontent.com"}, "Unexpected GitHub redirect")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def request(url, method="GET", private=False, data=None):
    req = urllib.request.Request(url, method=method, headers={"Cache-Control": "no-cache"})
    if private:
        token = os.environ.get("GH_TOKEN")
        require(token, "Publishing requires GH_TOKEN")
        req.add_unredirected_header("Authorization", "Bearer " + token)
    if isinstance(data, dict):
        req.data = json.dumps(data).encode()
        req.add_header("Content-Type", "application/json")
    elif data is not None:
        req.data = data
        req.add_header("Content-Length", str(os.fstat(data.fileno()).st_size))
        req.add_header("Content-Type", "application/octet-stream")
    for attempt in range(3):
        try:
            return urllib.request.build_opener(ReleaseRedirect).open(req, timeout=60)
        except urllib.error.HTTPError as exc:
            exc.close()
            # Public release/CDN propagation can lag. Never repeat a write blindly.
            if private or attempt == 2 or exc.code not in (404, 502, 503, 504):
                raise ReleaseError(f"GitHub {method} failed (HTTP {exc.code})") from None
            time.sleep(2 ** (attempt + 1))


def api(path, *, private=False, method="GET", data=None):
    host = "uploads.github.com" if hasattr(data, "read") else "api.github.com"
    with request(f"https://{host}/{path}", method, private, data) as response:
        raw = response.read(16 * 1024 * 1024 + 1)
        require(len(raw) <= 16 * 1024 * 1024, "GitHub API response exceeds limit")
        return json.loads(raw, object_pairs_hook=unique_pairs)


def download(url, expected, output=None):
    size, _ = expected
    count, hasher = 0, hashlib.sha256()
    deadline = time.monotonic() + 600
    with request(url) as response:
        while chunk := response.read(512 * 1024):
            count += len(chunk)
            require(count <= size and time.monotonic() <= deadline, "Download exceeds limit")
            hasher.update(chunk)
            if output is not None:
                output.write(chunk)
    require((count, hasher.hexdigest()) == expected, f"Download differs from release: {url}")


def source_names(version, platform):
    return {f"Iris-{version}-{platform}.{kind}corresponding-source.tar.gz"
            for kind in ("", "rust-", "iris-")}


def check_sources(archive, version, platform, records):
    # The signed ZIPs bind the source digests, even if a source asset is missing on GitHub.
    root = "Iris" if platform.startswith("windows") else "Iris.app/Contents/Resources"
    with zipfile.ZipFile(archive) as package:
        entries = [i for i in package.infolist() if i.filename == f"{root}/compliance/CORRESPONDING-SOURCE.txt"]
        require(len(entries) == 1 and entries[0].file_size <= 8192, "Missing or ambiguous source receipt")
        lines = package.read(entries[0]).decode().splitlines()
    hashes = sorted(line for line in lines if re.match("[0-9a-f]{64} ", line))
    require(hashes == sorted(f"{records[n][1]}  {n}" for n in source_names(version, platform)),
            f"Source digests differ from signed {platform} ZIP")


def fingerprint(size, sha):
    require(type(size) is int and 0 < size <= 2**31 and isinstance(sha, str) and SHA256.fullmatch(sha),
            "Invalid asset size or SHA-256")
    return size, sha


@dataclass
class Release:
    repo: str
    version: str
    sha: str
    openssl: str = "openssl"

    def __post_init__(self):
        require(re.fullmatch(r"[a-zA-Z0-9_-]+/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*", self.repo), "Invalid repo")
        require(re.fullmatch("[0-9a-f]{40}", self.sha), "Invalid commit SHA")
        self.key = version_key(self.version)
        self.tag = "v" + self.version
        self.path = f"repos/{self.repo}/releases"
        self.base = f"https://github.com/{self.repo}/releases"
        self.url = f"{self.base}/download/{self.tag}/"
        self.zips = {f"Iris-{self.version}-{p}.zip": p for p in PLATFORMS}
        self.sources = set().union(*(source_names(self.version, p) for p in PLATFORMS))

    def check_tag(self, private=False):
        passed, _ = gate.tag(self.repo, self.tag, self.sha, lambda path: api(path, private=private))
        require(passed, f"{self.tag} no longer points to {self.sha}")

    def check_manifest(self, pair, notes, records):
        raw, sig = pair["latest.json"], pair["latest.json.sig"]
        keys = sign.parse_public_keys(sign.DEFAULT_PUBLIC_KEYS.read_text(encoding="utf-8"))
        require(sign.verify_manifest_signature(raw, sig, keys, self.openssl), "Invalid manifest signature")
        doc = json.loads(raw, object_pairs_hook=unique_pairs)
        require(type(doc["schema"]) is int and doc["schema"] == 1 and doc["version"] == self.version and
                doc["tag"] == self.tag and doc["html_url"] == f"{self.base}/tag/{self.tag}" and
                notes and doc["notes"] == notes, "Manifest identity or notes mismatch")
        expected = set(self.zips)
        for p in PLATFORMS:
            suffix = "-setup.exe" if p.startswith("windows") else ".dmg"
            expected.add(f"Iris-{self.version}-{p}{suffix}")
        require(len(doc["assets"]) == len(expected) and {a["name"] for a in doc["assets"]} == expected,
                "Unexpected manifest packages")
        deltas = doc.get("deltas", [])
        require(len({a["platform"] for a in deltas}) == len(deltas), "Duplicate delta platform")
        for item in deltas:
            platform, old = item["platform"], item["from_version"]
            require(platform in PLATFORMS and version_key(old) < self.key and
                    item["name"] == f"Iris-{old}-to-{self.version}-{platform}.delta.zip" and
                    item["target_kind"] == ("windows_dir" if platform.startswith("windows") else "mac_app_zip") and
                    SHA256.fullmatch(item["target_tree_sha256"]), "Unexpected delta")
            expected.add(item["name"])
        require(records.keys() == expected | self.sources | PAIR.keys(), "Unexpected or missing assets")
        for item in doc["assets"] + deltas:
            name = item["name"]
            require(item["url"] == self.url + name and
                    records[name] == fingerprint(item["size"], item["sha256"]), f"Manifest mismatch: {name}")

    def stage(self, directory, notes, sums):
        records, pair = {}, {}
        for file in directory.iterdir():
            require(not file.is_symlink() and file.is_file(), "Invalid staged file")
            size = file.stat().st_size
            with file.open("rb") as stream:
                if file.name in PAIR:
                    require(size <= PAIR[file.name], "Oversized manifest or signature")
                    pair[file.name] = stream.read()
                    digest = hashlib.sha256(pair[file.name])
                else:
                    digest = hashlib.file_digest(stream, "sha256")
            records[file.name] = fingerprint(size, digest.hexdigest())
        require(pair.keys() == PAIR.keys(), "Missing staged manifest or signature")
        self.check_manifest(pair, notes, records)
        require(sorted(line.split() for line in sums.splitlines()) ==
                sorted([digest, name] for name, (_, digest) in records.items() if name not in PAIR),
                "Staged checksums differ from SHA256SUMS")
        for name, platform in self.zips.items():
            check_sources(directory / name, self.version, platform, records)
        return records

    def index(self, info, draft=False):
        require(type(info["id"]) is int and info["id"] > 0 and info["tag_name"] == self.tag and
                info["name"] == f"Iris {self.tag}" and info["prerelease"] is False and
                info["draft"] is draft and isinstance(info["assets"], list), "Invalid release metadata")
        # Historical public releases used GitHub's default target_commitish. Always peel the real tag.
        require(info["target_commitish"] == self.sha or (not draft and info["target_commitish"] == "main"),
                "Unexpected target commit")
        if not draft:
            require(info["html_url"] == f"{self.base}/tag/{self.tag}" and
                    isinstance(info["published_at"], str) and info["published_at"],
                    "Invalid public release URL or publication date")
        records = {}
        for asset in info["assets"]:
            name = asset["name"]
            require(name not in records and asset["state"] == "uploaded" and
                    (draft or asset["browser_download_url"] == self.url + name) and
                    isinstance(asset["digest"], str) and asset["digest"].startswith("sha256:"),
                    "Duplicate, incomplete or invalid release asset")
            records[name] = fingerprint(asset["size"], asset["digest"][7:])
        return records

    def read_pair(self, url, records):
        pair = {}
        for name, limit in PAIR.items():
            require(name in records and records[name][0] <= limit, "Missing or oversized public manifest or signature")
            stream = io.BytesIO()
            download(url + name, records[name], stream)
            pair[name] = stream.getvalue()
        return pair

    def audit(self, staged=None, release_id=None, *, partial=False, expect_latest=False):
        self.check_tag()
        info = api(f"{self.path}/tags/{self.tag}")
        records = self.index(info)
        require(release_id is None or info["id"] == release_id, "Public release ID changed")
        if staged is not None:
            require(records == staged or (partial and records.items() <= staged.items()),
                    "Public assets differ from staging")
        pair = self.read_pair(self.url, records)
        self.check_manifest(pair, info["body"].replace("\r\n", "\n").strip(), staged or records)

        def verify(name):
            if name in self.zips:
                with tempfile.TemporaryFile() as archive:
                    download(self.url + name, records[name], archive)
                    check_sources(archive, self.version, self.zips[name], staged or records)
            else:
                download(self.url + name, records[name])
            print(f"Verified {name} {records[name][0]} {records[name][1]}", flush=True)

        with ThreadPoolExecutor(max_workers=3) as pool:
            list(pool.map(verify, sorted(records.keys() - PAIR.keys())))
        confirmed = api(f"{self.path}/tags/{self.tag}")
        require(confirmed["id"] == info["id"] and self.index(confirmed) == records and
                confirmed["body"] == info["body"], "Release changed during readback")
        if not partial:
            latest = api(self.path + "/latest")
            require(latest["draft"] is False and latest["prerelease"] is False and
                    latest["tag_name"].startswith("v") and SEMVER.fullmatch(latest["tag_name"][1:]),
                    "Invalid latest release")
            if latest["tag_name"] == self.tag:
                require(latest["id"] == info["id"] and self.index(latest) == records and
                        latest["body"] == info["body"] and
                        self.read_pair(self.base + "/latest/download/", records) == pair,
                        "Latest metadata or update URLs differ from the public tag")
            else:
                require(not expect_latest, "Published release did not become latest")
        self.check_tag()
        if not partial:
            total = sum(size for size, _ in records.values())
            print(f"Verified {self.tag} at {self.sha}: {len(records)} assets, {total} bytes")
        return records

    def find(self):
        # The tag endpoint alone cannot distinguish an interrupted draft from an absent release.
        found, newest = None, True
        for page in range(1, 11):
            rows = api(f"{self.path}?per_page=100&page={page}", private=True)
            require(isinstance(rows, list) and len(rows) <= 100, "Invalid releases page")
            for row in rows:
                tag = row["tag_name"]
                require(isinstance(tag, str) and type(row["draft"]) is bool and type(row["prerelease"]) is bool,
                        "Invalid release in listing")
                if tag == self.tag:
                    require(found is None, "Ambiguous release for this tag")
                    found = row
                if row["draft"] is False and row["prerelease"] is False:
                    require(tag.startswith("v"), "Unknown stable tag")
                    newest &= version_key(tag[1:]) <= self.key
            if len(rows) < 100:
                return found, newest
        raise ReleaseError("Release list truncated")

    def publish(self, directory, notes, sums, verified_provenance):
        require(self.key[:2] == (0, 0), "Only 0.0.x releases are authorized")
        staged = self.stage(directory, notes, sums)
        # gh has verified this run's bundle against latest.json and the workflow identity.
        # Bind every upload, including source archives and the signature, to that statement.
        require(isinstance(verified_provenance, list) and len(verified_provenance) == 1,
                "Expected one verified provenance statement")
        subjects = verified_provenance[0]["verificationResult"]["statement"]["subject"]
        require(isinstance(subjects, list) and len(subjects) == len(staged) and
                {item["name"]: item["digest"]["sha256"] for item in subjects} ==
                {name: sha for name, (_, sha) in staged.items()}, "Provenance subjects differ from staging")
        # A draft can be interrupted even before the first upload. Bind it to the complete set.
        identity = hashlib.sha256(json.dumps(staged, sort_keys=True).encode()).hexdigest()
        draft_body = notes + f"\n\n<!-- iris-sha256:{identity} -->"
        info, newest = self.find()
        self.check_tag(private=True)
        if info is None:
            info = api(self.path, private=True, method="POST", data={
                "tag_name": self.tag, "target_commitish": self.sha, "name": f"Iris {self.tag}",
                "body": draft_body, "draft": True, "prerelease": False,
            })
            require(info["draft"] is True, "GitHub did not create a draft")
        draft = info["draft"]
        require(type(draft) is bool, "Invalid draft flag")
        release_id = info["id"]
        path = f"{self.path}/{release_id}"

        def checked(row):
            remote = self.index(row, draft)
            require(row["id"] == release_id and
                    row["body"].replace("\r\n", "\n").strip() == (draft_body if draft else notes) and
                    remote.items() <= staged.items(), "Existing release conflicts with staged files or notes")
            return remote

        remote = checked(info)
        missing = staged.keys() - remote.keys()
        if missing and not draft:
            require(self.audit(staged, release_id, partial=True) == remote, "Public asset list changed")
            current, _ = self.find()
            require(current and checked(current) == remote, "Release changed before repair")
            self.check_tag(private=True)
        for name in sorted(missing):
            with (directory / name).open("rb") as stream:
                # A published repair may follow a long public download. Recheck the actual upload handle.
                require(hashlib.file_digest(stream, "sha256").hexdigest() == staged[name][1],
                        f"Staged file changed before upload: {name}")
                stream.seek(0)
                uploaded = api(f"{path}/assets?name={name}", private=True, method="POST", data=stream)
            require(uploaded["name"] == name and uploaded["state"] == "uploaded" and
                    uploaded["size"] == staged[name][0] and uploaded["digest"] == "sha256:" + staged[name][1],
                    f"GitHub upload mismatch: {name}")
        if draft:
            current, newest = self.find()
            require(current and checked(current) == staged, "Incomplete draft")
            self.check_tag(private=True)
            published = api(path, private=True, method="PATCH", data={
                "draft": False, "body": notes, "make_latest": "true" if newest else "false",
            })
            require(published["id"] == release_id and published["draft"] is False and
                    published["tag_name"] == self.tag, "Unexpected publication result")
        self.audit(staged, release_id, expect_latest=draft and newest)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for name in ("audit", "subjects", "publish"):
        command = commands.add_parser(name)
        command.add_argument("--repo", required=True)
        command.add_argument("--version", required=True)
        command.add_argument("--sha", required=True)
        command.add_argument("--openssl", default="openssl")
        if name != "audit":
            command.add_argument("--assets-dir", type=Path, required=True)
            command.add_argument("--notes-file", type=Path, required=True)
            command.add_argument("--sums-file", type=Path, required=True)
        if name == "publish":
            command.add_argument("--verified-provenance", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        release = Release(args.repo, args.version, args.sha, args.openssl)
        if args.action == "audit":
            release.audit()
        else:
            notes = args.notes_file.read_text(encoding="utf-8").strip()
            sums = args.sums_file.read_text(encoding="utf-8")
            if args.action == "subjects":
                for name, (_, digest) in sorted(release.stage(args.assets_dir, notes, sums).items()):
                    print(f"{digest}  {name}")
            else:
                verified = json.loads(args.verified_provenance.read_text(encoding="utf-8"), object_pairs_hook=unique_pairs)
                release.publish(args.assets_dir, notes, sums, verified)
    except ReleaseError as exc:
        print(f"Release check failed: {exc}", file=sys.stderr)
        return 1
    except (OSError, ValueError, RuntimeError, http.client.HTTPException, KeyError, TypeError,
            AttributeError, zipfile.BadZipFile) as exc:
        print(f"Release check failed: {type(exc).__name__}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
