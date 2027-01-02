"""Offline community directory. Nothing here fetches, installs, signs or schedules.

scan and stage read a capture directory. Its capture.json has first, stop
(half-open UTC creation seconds), observed_at (Unix seconds), and incremental
(bool). Save search responses in pages/FIRST-STOP-PAGE.json. A numeric
releases/REPOSITORY_ID/ contains release.json with plugin_id, min_iris_version
and release (the original release object), LICENSE, SHA256SUMS, SHA256SUMS.sig
(raw Ed25519) and package.irisplugin. A literal null release.json means a
confirmed absence of public releases. Missing responses interrupt collection.
For new script and Wasm entries, supply --cli and --cli-sha256 to both scan
and stage. The local checker runs only "check --sha256" on the signed bytes.

Use an independent policy file with source (owner/repo), directory_key (hex
Ed25519 public key), host_version, max_age_seconds, licenses (SHA-256 to SPDX),
keys (array of repository_id, repository, public_key hex) and revocations in
the host's publishers/repositories/versions shape. Keep the directory key
separate from author keys. scan prints the exact UTF-8 message for independent
review. Only stage accepts a raw signature for this message. It rechecks the
capture before switching the local static directory. No remote write exists.

refresh verifies that directory into a distinct cache. show reads the cache.
Both consult independent local denials. Review, install and grant decisions
remain separate. Use private, local directories and trusted OpenSSL 3+ on PATH.
"""
import argparse
from contextlib import contextmanager
from dataclasses import dataclass
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release import community_plugins as community, community_topics as topics
from run_evidence import parse_evidence_json

MAX_METADATA = 16 << 20
MAX_PAGES = 256
INVALID = (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError, OverflowError,
           topics.Incomplete, subprocess.TimeoutExpired)


def require(condition, reason):
    if not condition:
        raise topics.Incomplete(reason)


def read(path, limit):
    require(not path.parent.is_symlink() and not path.is_symlink() and path.is_file(), "unavailable_file")
    before = path.lstat()
    require(before.st_nlink == 1 and before.st_size <= limit, "invalid_file")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(path, flags), "rb") as file:
        require(os.path.samestat(before, os.fstat(file.fileno())), "file_changed")
        raw = file.read(limit + 1)
        after = os.fstat(file.fileno())
        require(os.path.samestat(after, path.lstat()) and before.st_mtime_ns == after.st_mtime_ns
                and before.st_size == len(raw) == after.st_size, "file_changed")
    return raw


def digest(raw):
    return sha256(raw).hexdigest()


def unhex(value, length=32):
    require(isinstance(value, str) and re.fullmatch(r"[0-9a-f]+", value) and len(value) == length * 2,
            "invalid_fingerprint")
    return bytes.fromhex(value)


def policy_file(path):
    policy = parse_evidence_json(read(path, MAX_METADATA))
    require(set(policy) == {"source", "directory_key", "host_version", "max_age_seconds",
                            "licenses", "keys", "revocations"}, "invalid_policy")
    community.repository(policy["source"])
    community.version(policy["host_version"])
    authority = unhex(policy["directory_key"])
    keys = {}
    for item in policy["keys"]:
        require(set(item) == {"repository_id", "repository", "public_key"}, "invalid_binding")
        rid = item["repository_id"]
        key = rid, community.repository(item["repository"]).lower()
        public = unhex(item["public_key"])
        require(type(rid) is int and rid > 0 and key not in keys and public != authority, "invalid_binding")
        keys[key] = public
    for checksum, license_id in policy["licenses"].items():
        unhex(checksum)
        require(isinstance(license_id, str) and license_id.strip(), "invalid_license")
    age = policy["max_age_seconds"]
    require(type(age) is int and age > 0, "invalid_expiry")
    return dict(policy, keys=keys, directory_key=authority, revocations=community.revocations(policy["revocations"]))


class Captures:
    """Read one bounded archive at a time, including in scans of thousands of repositories."""

    def __init__(self, root):
        require(not root.is_symlink() and not (root / "releases").is_symlink(), "invalid_capture")
        self.root = root

    def page(self, first, stop, number):
        return read(self.root / "pages" / f"{first}-{stop}-{number}.json", 2 << 20)

    def __getitem__(self, rid):
        folder = self.root / "releases" / str(rid)

        def asset(filename, limit):
            path = folder / filename
            if path.is_symlink() or folder.is_symlink():
                raise topics.Quarantine("invalid_capture_path")
            if path.is_file() and path.stat().st_size > limit:
                raise topics.Quarantine("release_limit")
            return read(path, limit)

        meta = parse_evidence_json(asset("release.json", 512 << 10))
        if meta is None:
            return None
        if set(meta) != {"release", "plugin_id", "min_iris_version"}:
            raise topics.Quarantine("invalid_release")
        return topics.Capture(**meta, license_text=asset("LICENSE", 128 << 10),
                              sums=asset("SHA256SUMS", community.SUMS_LIMIT),
                              signature=asset("SHA256SUMS.sig", 64),
                              archive=asset("package.irisplugin", community.author["PACKAGE_LIMIT"]))


def index_for(policy, first, stop, openssl, *, cli=None):
    return topics.TopicIndex(first, stop, host=policy["host_version"], keys=policy["keys"],
                             licenses=policy["licenses"], openssl=openssl, denials=policy["revocations"], cli=cli)


def statement(checksum):
    return f"Iris Topic directory 1\n{checksum}\n".encode()


@dataclass(frozen=True)
class Snapshot:
    header: dict
    preview: topics.Preview

    @property
    def digest(self):
        return digest(topics.encode(self.header))

    @property
    def statement(self):
        return statement(self.digest)


def object_bytes(root, key, limit):
    unhex(key)
    raw = read(root / key, limit)
    require(digest(raw) == key, "object_mismatch")
    return raw


def signed_header(root, pointer, policy, openssl):
    require(set(pointer) == {"index", "signature"}, "invalid_pointer")
    raw = object_bytes(root, pointer["index"], MAX_METADATA)
    header = parse_evidence_json(raw)
    require(set(header) == {"schema", "source", "complete", "observed_at", "valid_until", "first", "stop",
                            "revision", "pages", "checkpoint", "previous", "revocations"}
            and topics.encode(header) == raw and community.same_json(header["schema"], 1)
            and header["source"] == policy["source"] and header["complete"] is True, "invalid_snapshot")
    if header["previous"] is not None:
        unhex(header["previous"])
    first, stop = header["first"], header["stop"]
    at, expiry = header["observed_at"], header["valid_until"]
    require(all(type(t) is int for t in (first, stop, at, expiry)) and 0 <= first < stop <= at < expiry
            and expiry - at <= policy["max_age_seconds"], "invalid_time")
    message = statement(pointer["index"])
    require(topics.verified_signature(openssl, policy["directory_key"], message, unhex(pointer["signature"], 64)),
            "unapproved_snapshot")
    community.revocations(header["revocations"])
    return header


def snapshot_pages(root, header, policy, openssl):
    require(isinstance(header["pages"], list) and len(header["pages"]) <= MAX_PAGES, "invalid_pages")
    pages = tuple(object_bytes(root, key, community.REGISTRY_LIMIT) for key in header["pages"])
    index = index_for(policy, header["first"], header["stop"], openssl)
    index.restore(header["checkpoint"], pages, header["observed_at"], header["revision"])
    return Snapshot(header, index.preview)


def verify(root, pointer, policy, openssl):
    return snapshot_pages(root, signed_header(root, pointer, policy, openssl), policy, openssl)


def current(root, policy, openssl):
    require(not root.is_symlink(), "invalid_root")
    path = root / "current.json"
    if not path.is_symlink() and not path.exists():
        return None
    return verify(root, parse_evidence_json(read(path, 1024)), policy, openssl)


def collect(root, capture, policy, now, openssl, *, cli=None):
    previous = current(root, policy, openssl)
    files = Captures(capture)
    meta = parse_evidence_json(read(capture / "capture.json", 1024))
    require(set(meta) == {"first", "stop", "observed_at", "incremental"}, "invalid_capture")
    first, stop, at = meta["first"], meta["stop"], meta["observed_at"]
    incremental = meta["incremental"]
    require(type(incremental) is bool and all(type(t) is int for t in (first, stop, at))
            and 0 <= first < stop <= at <= now, "invalid_capture_time")
    expiry = at + policy["max_age_seconds"]
    index = index_for(policy, first, stop, openssl, cli=cli)
    if previous:
        old = previous.header
        if incremental:
            require(first <= old["stop"] and stop >= old["first"], "coverage_gap")
            first, stop = min(first, old["first"]), max(stop, old["stop"])
            expiry = min(expiry, old["valid_until"])
        else:
            require(first <= old["first"] and stop >= old["stop"], "shrinking_coverage")
        index.denials = community.revocations(old["revocations"], index.denials)
        index.restore(old["checkpoint"], previous.preview.pages, old["observed_at"], old["revision"])
    require(now < expiry, "expired_capture")
    preview = index.refresh(at, files.page, files, incremental=incremental)
    if not preview.complete:
        raise topics.Incomplete(preview.findings[0][1])
    header = dict(schema=1, source=policy["source"], complete=True, first=first, stop=stop,
                  observed_at=at, valid_until=expiry, revision=preview.revision,
                  previous=previous.digest if previous else None, pages=list(map(digest, preview.pages)),
                  checkpoint=index.checkpoint(), revocations=index.denials)
    require(len(preview.pages) <= MAX_PAGES and len(topics.encode(header)) <= MAX_METADATA, "snapshot_limit")
    return Snapshot(header, preview)


@contextmanager
def writer(root):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = root / "writer.lock"
    require(not root.is_symlink() and not lock.is_symlink(), "invalid_destination")
    # OS ownership releases the lock even if interrupted before the atomic switch.
    with lock.open("a+b") as handle:
        if os.name == "nt":
            import msvcrt
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def atomic(path, raw):
    require(not path.is_symlink(), "invalid_destination")
    fd, tmp = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as pending:
            pending.write(raw)
            pending.flush()
            os.fsync(pending.fileno())
        os.replace(tmp, path)
        # Windows cannot open directories with os.open. On Unix also persist
        # the directory entry before switching the pointer that references it.
        if os.name != "nt":
            directory = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
    finally:
        Path(tmp).unlink(missing_ok=True)


def switch(root, snapshot, signature, policy, openssl):
    """One writer, immutable content-addressed objects, then one atomic pointer."""
    require(topics.verified_signature(openssl, policy["directory_key"], snapshot.statement, signature),
            "unapproved_snapshot")
    pointer = dict(index=snapshot.digest, signature=signature.hex())
    for raw in (*snapshot.preview.pages, topics.encode(snapshot.header)):
        path = root / digest(raw)
        if not path.exists():
            atomic(path, raw)
    verify(root, pointer, policy, openssl)
    atomic(root / "current.json", topics.encode(pointer))


def stage(root, capture, policy, signature, now, openssl, *, cli=None):
    with writer(root):
        snapshot = collect(root, capture, policy, now, openssl, cli=cli)
        switch(root, snapshot, signature, policy, openssl)
        return snapshot


def save_denials(root, denied):
    raw = topics.encode(denied)
    require(len(raw) <= MAX_METADATA, "denials_limit")
    atomic(root / "denials.json", raw)


def cached_state(root, policy, openssl, *, writing):
    """Return None when a reader needs to retry with the cache writer lock."""
    require(not root.is_symlink(), "invalid_root")
    path = root / "denials.json"
    pointer = root / "current.json"
    # An established cache must never silently reinitialize a lost denial log.
    exists = path.exists() or path.is_symlink()
    require(exists or not (pointer.exists() or pointer.is_symlink()), "missing_denials")
    saved = parse_evidence_json(read(path, MAX_METADATA)) if exists else community.revocations()
    denied = community.revocations(saved, policy["revocations"])
    # Local denials are independent of both the last cached pointer and the
    # origin. Commit them before even trying to parse or authenticate either.
    if saved != denied or (writing and not exists):
        if not writing:
            return None
        save_denials(root, denied)
    cached = current(root, policy, openssl)
    if cached:
        combined = community.revocations(denied, cached.header["revocations"])
        if combined != denied:
            if not writing:
                return None
            save_denials(root, combined)
            denied = combined
    return cached, denied


def refresh(cache, origin, policy, now, openssl):
    require(cache.resolve() != origin.resolve(), "identical_destination")
    with writer(cache):
        prior, denied = cached_state(cache, policy, openssl, writing=True)
        pointer = parse_evidence_json(read(origin / "current.json", 1024))
        header = signed_header(origin, pointer, policy, openssl)
        require(header["observed_at"] <= now < header["valid_until"], "expired_snapshot")
        if prior:
            require(prior.digest == pointer["index"] or prior.preview.observed_at < header["observed_at"],
                    "stale_snapshot")
        # The signature covers the denial list directly. A missing display page
        # cannot undo a fresh, authenticated denial or replace the last good view.
        merged = community.revocations(denied, header["revocations"])
        if merged != denied:
            save_denials(cache, merged)
        incoming = snapshot_pages(origin, header, policy, openssl)
        for row in incoming.preview.audit:
            if not community.revoked(merged, row.plugin_id, row.version, row.repository, row.publisher_sha256):
                require(row.is_bound(policy["keys"], policy["licenses"]), "unverified_source")
        if not prior or prior.digest != incoming.digest:
            switch(cache, incoming, unhex(pointer["signature"], 64), policy, openssl)
        return incoming


def reviewed_archives(reviews):
    """Directory rows cannot supply these independently reviewed identities."""
    result, seen = {}, set()
    for review in reviews:
        require(set(review) == {"id", "repository", "version", "sha256", "publisher", "featured"}
                and type(review["featured"]) is bool, "invalid_review")
        community.validate_plugin_id(review["id"])
        community.version(review["version"])
        repository = community.repository(review["repository"])
        unhex(review["sha256"])
        unhex(review["publisher"])
        key = review["id"], repository.lower(), review["version"], review["sha256"], review["publisher"]
        require(key[:3] not in seen, "duplicate_review")
        seen.add(key[:3])
        result[key] = review["featured"]
    return result


def read_reviews(path):
    # Parse optional display labels only after recording independent denials.
    if path:
        rows = parse_evidence_json(read(path, MAX_METADATA))
        require(isinstance(rows, list), "invalid_reviews")
        yield from rows


def report(snapshot, policy, denied, now, *, reviews=(), failure=None):
    if snapshot is None:
        return dict(status="unavailable", complete=False, reason=failure or "empty_cache", entries=[])
    at, expiry = snapshot.preview.observed_at, snapshot.header["valid_until"]
    if not at <= now < expiry:
        failure = failure or "expired_snapshot"
    audit = {item.plugin_id: item for item in snapshot.preview.audit}
    entries, reviewed = [], reviewed_archives(reviews)
    for page in snapshot.preview.pages:
        for entry in parse_evidence_json(page)["entries"]:
            row = audit[entry["id"]]
            if community.revoked(denied, row.plugin_id, row.version, row.repository, row.publisher_sha256):
                continue
            key = row.plugin_id, row.repository.lower(), row.version, row.archive_sha256, row.publisher_sha256
            bound = row.is_bound(policy["keys"], policy["licenses"])
            if not bound:
                failure = failure or "unverified_source"
            entries.append(dict(entry=entry, version=row.version, sha256=row.archive_sha256,
                                publisher=row.publisher_sha256, repository_id=row.repository_id,
                                license_sha256=row.license_sha256, reviewed=bound and key in reviewed,
                                featured=bound and reviewed.get(key, False)))
    return dict(status="unverified" if failure else "verified", complete=failure is None, reason=failure,
                source=policy["source"], snapshot_sha256=snapshot.digest, observed_at=at, valid_until=expiry,
                findings=snapshot.preview.findings, new_findings=snapshot.preview.new_findings, entries=entries)


def view(cache, policy, now, openssl, *, reviews=(), failure=None):
    state = cached_state(cache, policy, openssl, writing=False)
    if state is None:
        with writer(cache):
            state = cached_state(cache, policy, openssl, writing=True)
    snapshot, denied = state
    return report(snapshot, policy, denied, now, reviews=reviews, failure=failure)


def main(argv=None, *, openssl="openssl"):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("scan", "stage", "refresh", "show"):
        command = commands.add_parser(name)
        command.add_argument("--policy", type=Path, required=True)
        if name != "show":
            command.add_argument("--directory", type=Path, required=True)
        if name in ("scan", "stage"):
            command.add_argument("--capture", type=Path, required=True)
            community.cli_arguments(command)
        else:
            command.add_argument("--cache", type=Path, required=True)
            command.add_argument("--reviews", type=Path, help="independent list of id, repository, version, sha256, "
                                 "publisher and featured for each reviewed archive")
        if name == "stage":
            command.add_argument("--signature", type=Path, required=True)
    args = parser.parse_args(argv)
    now = int(time.time())

    def reason(error):
        return str(error) if isinstance(error, topics.Incomplete) else "unverified_input"

    try:
        policy = policy_file(args.policy)
        if args.command in ("scan", "stage"):
            try:
                with community.static_cli(args) as cli:
                    if args.command == "scan":
                        snapshot = collect(args.directory, args.capture, policy, now, openssl, cli=cli)
                    else:
                        snapshot = stage(args.directory, args.capture, policy, read(args.signature, 64), now,
                                         openssl, cli=cli)
                result = report(snapshot, policy, snapshot.header["revocations"], now)
                if args.command == "scan":
                    result.update(status="candidate", statement=snapshot.statement.decode())
            except INVALID as error:
                retained = current(args.directory, policy, openssl)
                denied = (
                    policy["revocations"]
                    if retained is None
                    else community.revocations(policy["revocations"], retained.header["revocations"])
                )
                result = report(retained, policy, denied, now, failure=reason(error))
        else:
            failure = None
            if args.command == "refresh":
                try:
                    refresh(args.cache, args.directory, policy, now, openssl)
                except INVALID as error:
                    failure = reason(error)
            result = view(args.cache, policy, now, openssl, reviews=read_reviews(args.reviews), failure=failure)
    except INVALID as error:
        result = dict(status="unavailable", complete=False, entries=[], reason=reason(error))
    print(json.dumps(result, sort_keys=True, allow_nan=False))
    return int(not result["complete"])


if __name__ == "__main__":
    sys.exit(main())
