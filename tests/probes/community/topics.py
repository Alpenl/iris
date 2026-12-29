"""Offline Topic discovery exercise. See scripts/test_community_topics.py for a replay.

The caller supplies captured GitHub search responses and release bytes, and
independent test bindings for repository IDs, names, keys and licence texts.
No transport, persistent trust, installation, publication or workflow here.
Only the preview pages use the existing registry schema. Findings and archive
identities stay outside the directory and confer no review or permissions.
"""
from dataclasses import dataclass, replace
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from typing import NamedTuple
import zipfile
import zlib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
import legacy_snapshot
from release import community_plugins as community
from run_evidence import parse_evidence_json

author = runpy.run_path(str(ROOT / "scripts/iris-plugin.py"))


class Incomplete(Exception):
    """The old preview is still the last complete observation."""


class Quarantine(Exception):
    """One candidate is ineligible. Only fixed reason codes enter the report."""


def encode(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def repositories(first, stop, read_page):
    """Read captured pages for half-open UTC creation intervals, in seconds."""
    budget = 256

    def page(low, high, number):
        nonlocal budget
        if not budget:
            raise Incomplete("page_budget")
        budget -= 1
        body = read_page(low, high, number)
        if not isinstance(body, bytes) or len(body) > 2 << 20:
            raise Incomplete("missing_page")
        data = parse_evidence_json(body)
        if (not isinstance(data, dict) or data.get("incomplete_results") is not False
                or type(data.get("total_count")) is not int or data["total_count"] < 0
                or not isinstance(data.get("items"), list) or len(data["items"]) > 100):
            raise Incomplete("incomplete_search")
        return data["total_count"], data["items"]

    def collect(low, high):
        count, items = page(low, high, 1)
        found = {}
        if count <= 1000:
            for number in range(1, 11):
                if number > 1:
                    total, items = page(low, high, number)
                    if total != count:
                        raise Incomplete("search_changed")
                for item in items:
                    rid = item["id"]
                    created = datetime.strptime(item["created_at"], "%Y-%m-%dT%H:%M:%SZ")
                    if (type(rid) is not int or rid <= 0
                            or not low <= created.replace(tzinfo=timezone.utc).timestamp() < high):
                        raise Incomplete("wrong_shard")
                    # Stars and other mutable, unrelated metadata are irrelevant.
                    repo = {key: item[key] for key in
                            ("full_name", "created_at", "topics", "fork", "archived", "private", "license")}
                    if not community.same_json(found.setdefault(rid, repo), repo):
                        raise Incomplete("conflicting_repository")
                if len(found) == count:
                    return found
                if not items or len(found) > count:
                    raise Incomplete("missing_page")
        # Split also when pagination overlap exhausted the first thousand hits.
        if high - low <= 1:
            raise Incomplete("search_ceiling")
        mid = (low + high) // 2
        left, right = collect(low, mid), collect(mid, high)
        if left.keys() & right.keys() or len(left) + len(right) != count:
            raise Incomplete("search_changed")
        return left | right

    if not 0 <= first < stop < 2**63:
        raise ValueError("Invalid search interval")
    return collect(first, stop)


@dataclass(frozen=True)
class Capture:
    release: dict
    plugin_id: str
    min_iris_version: str
    license_text: bytes
    sums: bytes
    signature: bytes
    archive: bytes


@dataclass(frozen=True)
class Listing:
    repository_id: int
    publisher: str
    version: str
    digest: str
    license_digest: str
    entry: dict

    def identity(self):
        return self.repository_id, self.entry["github_spec"].lower(), self.publisher, self.entry["id"]


def inspect_release(rid, repo, sample, key, licenses, host, openssl):
    """Static preview only. Verify the host's detached signature over raw SHA256SUMS."""
    pid, name = community.source({"id": sample.plugin_id, "github_spec": repo["full_name"]})
    if len(sample.license_text) > 128 << 10:
        raise Quarantine("unverified_license")
    license_digest = sha256(sample.license_text).hexdigest()
    if (not sample.license_text.strip()
            or not isinstance(repo["license"], dict) or license_digest not in licenses
            or repo["license"].get("spdx_id") in (None, "", "NOASSERTION", "NONE")
            or licenses[license_digest] != repo["license"].get("spdx_id")):
        raise Quarantine("unverified_license")
    if key is None or len(key) != 32:
        raise Quarantine("unbound_source")
    if not 0 < len(sample.sums) <= community.SUMS_LIMIT or len(sample.signature) != 64:
        raise Quarantine("signature")
    if len(sample.archive) > author["PACKAGE_LIMIT"]:
        raise Quarantine("archive_limit")
    digest, filename, version = community.release_asset(pid, sample.sums)
    if sha256(sample.archive).hexdigest() != digest:
        raise Quarantine("archive_digest")
    release = sample.release
    if (release.get("draft") is not False or release.get("prerelease") is not False
            or release.get("html_url") != f"https://github.com/{name}/releases/tag/v{version}"
            or release.get("tag_name") != f"v{version}"
            or not community.same_json([a["size"] for a in release["assets"] if a["name"] == filename],
                                       [len(sample.archive)])):
        raise Quarantine("release_identity")
    if community.version(sample.min_iris_version) > community.version(host):
        raise Quarantine("minimum_host")
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        # Raw Ed25519 public key in SubjectPublicKeyInfo form, independent of
        # the updater's keys and context. No tool or argument comes from a repo.
        (work / "public.der").write_bytes(bytes.fromhex("302a300506032b6570032100") + key)
        (work / "sums").write_bytes(sample.sums)
        (work / "signature").write_bytes(sample.signature)
        verified = subprocess.run([openssl, "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                                   "-inkey", "public.der", "-in", "sums", "-sigfile", "signature"],
                                  cwd=work, capture_output=True, timeout=10)
        if verified.returncode:
            raise Quarantine("signature")
        package = work / "sample.irisplugin"
        package.write_bytes(sample.archive)
        parts = author["extract_archive_safely"](package, work / "contents")
    manifest = parse_evidence_json(parts["plugin.json"])
    author["validate_manifest"](manifest)
    if bool(manifest.get("entry")) != ("plugin.wasm" in parts):
        raise Quarantine("entry_point")
    if pid != manifest["id"] or version != manifest["version"]:
        raise Quarantine("release_identity")
    notes = release.get("body")
    if not isinstance(notes, str) or not notes.strip() or len(notes.encode()) > 64 << 10:
        raise Quarantine("release_notes")
    summary = manifest.get("description") or notes.strip().splitlines()[0]
    for text, limit in ((manifest["name"], 80), (summary, 280)):
        if (not isinstance(text, str) or not text.strip() or len(text.encode()) > limit
                or author["_has_disallowed_single_line_char"](text)):
            raise Quarantine("display_text")
    kind = "theme" if manifest.get("theme") else "source" if manifest.get("source_provider") else "tool"
    entry = dict(id=pid, name=manifest["name"], summary=summary, kind=kind, github_spec=name,
                 min_iris_version=sample.min_iris_version, api_version=manifest["api_version"],
                 permissions_hint=manifest.get("permissions", []), dependencies=manifest.get("dependencies", []))
    return Listing(rid, sha256(key).hexdigest(), version, digest, license_digest, entry)


def directories(listings, at):
    """Split the complete candidate without truncating a schema-2 directory."""
    date = datetime.fromtimestamp(at, timezone.utc).date().isoformat()
    pages, entries = [], []

    def flush():
        directory = dict(schema_version=2, updated_at=date, entries=entries)
        community.directory_entries(directory, schemas=(2,))
        raw = encode(directory)
        if len(raw) > community.REGISTRY_LIMIT:
            raise Incomplete("entry_limit")
        pages.append(raw)

    size = len(encode(dict(schema_version=2, updated_at=date, entries=[])))
    used = size
    for pid in sorted(listings):
        entry = listings[pid].entry
        length = len(encode(entry))
        if entries and (len(entries) == 256 or used + length + 1 > community.REGISTRY_LIMIT):
            flush()
            entries, used = [], size
        used += length + bool(entries)
        entries.append(entry)
    if entries:
        flush()
    return tuple(pages)


class ArchiveIdentity(NamedTuple):
    repository_id: int
    repository: str
    plugin_id: str
    version: str
    archive_sha256: str
    publisher_sha256: str
    license_sha256: str


@dataclass(frozen=True)
class Preview:
    observed_at: int | None
    complete: bool
    pages: tuple[bytes, ...]
    audit: tuple[ArchiveIdentity, ...]
    findings: tuple[tuple[int, str], ...]
    new_findings: tuple[tuple[int, str], ...]

    @property
    def revision(self):
        return sha256(encode([self.audit, [sha256(page).hexdigest() for page in self.pages]])).hexdigest()


class TopicReplay:
    """One isolated replay of complete captures. No way to install or publish."""

    def __init__(self, first, stop, *, host, keys, licenses, openssl):
        self.first, self.stop = first, stop
        self.host, self.openssl = host, openssl
        self.keys, self.licenses = dict(keys), dict(licenses)
        # The manual inventory is inspected only to reserve its IDs. Never
        # modify it, fold it into search results or infer withdrawal from it.
        _, pins = legacy_snapshot.inputs()
        manual = community.committed_directory(community.BASELINE.read_bytes(), pins)
        self.manual = {e["id"].lower(): e["github_spec"].lower() for e in manual["entries"]}
        self._known, self._versions, self._active = {}, {}, {}
        self._removed = set()
        self._latest = -1
        self.preview = Preview(None, False, (), (), (), ())

    def _snapshot(self, rows, at, complete, findings):
        ordered = [rows[key] for key in sorted(rows)]
        pages = directories(rows, at) if rows else ()
        # Read back the whole set before a single page, digest or observation
        # becomes current. A syntactically valid older page is still wrong.
        restored = []
        for raw in pages:
            if len(raw) > community.REGISTRY_LIMIT:
                raise Incomplete("entry_limit")
            directory = parse_evidence_json(raw)
            restored.extend(community.directory_entries(directory, schemas=(2,)))
            if directory.get("updated_at") != datetime.fromtimestamp(at, timezone.utc).date().isoformat():
                raise Incomplete("stale_page")
        if not community.same_json(restored, [row.entry for row in ordered]):
            raise Incomplete("snapshot_mismatch")
        audit = tuple(ArchiveIdentity(row.repository_id, row.entry["github_spec"], row.entry["id"], row.version,
                                      row.digest, row.publisher, row.license_digest) for row in ordered)
        alerts = tuple(sorted(set(findings)))
        fresh = tuple(sorted(set(alerts) - set(self.preview.findings)))
        return Preview(at, complete, pages, audit, alerts, fresh)

    def withdraw(self, pid, version=None):
        """Apply a confirmed removal to discovery only, independently of the cache."""
        community.validate_plugin_id(pid)
        key = pid.lower()
        if version is not None:
            community.version(version)
        self._removed.add((key, version))
        current = self._active.get(key)
        if current and version in (None, current.version):
            del self._active[key]
            issue = ((current.repository_id, "withdrawn"),)
            try:
                self.preview = self._snapshot(self._active, self.preview.observed_at, self.preview.complete, issue)
            except (Incomplete, OSError, ValueError, TypeError, KeyError):
                # The old pages are no longer safe to display. Keep unrelated
                # history for the next refresh, even if the rebuild failed.
                self.preview = Preview(self.preview.observed_at, False, (), (), issue, issue)
        else:
            self.preview = replace(self.preview, new_findings=())
        return self.preview

    def _candidate(self, rid, repo, captures):
        if (repo["private"] is not False or repo["archived"] is not False or repo["fork"] is not False
                or not isinstance(repo["topics"], list) or "iris-plugin" not in repo["topics"]):
            raise Quarantine("ineligible_repository")
        if rid not in captures:
            raise Incomplete("unavailable_release")
        sample = captures[rid]
        if sample is None:
            raise Quarantine("no_public_release")
        pid, name = community.source({"id": sample.plugin_id, "github_spec": repo["full_name"]})
        key = pid.lower()
        if key in self.manual:
            raise Quarantine("manual_source" if self.manual[key] == name.lower() else "source_changed")
        if (key, None) in self._removed:
            raise Quarantine("withdrawn")
        public = self.keys.get((rid, name.lower()))
        row = inspect_release(rid, repo, sample, public, self.licenses, self.host, self.openssl)
        if (key, row.version) in self._removed:
            raise Quarantine("withdrawn")
        old = self._known.get(key)
        if old and old.identity() != row.identity():
            raise Quarantine("source_changed")
        issued = self._versions.get((key, row.version))
        if issued and issued != row.digest:
            raise Quarantine("replaced_version")
        if issued and old.version != row.version:
            raise Quarantine("older_release_replayed")
        return row

    def refresh(self, at, read_page, captures):
        """Replace the in-memory preview only after a complete, consistent scan."""
        findings = []
        try:
            if type(at) is not int or at <= self._latest:
                raise Incomplete("stale_capture")
            datetime.fromtimestamp(at, timezone.utc)
            self._latest = at
            found = repositories(self.first, self.stop, read_page)
            groups = {}
            for rid, repo in sorted(found.items()):
                try:
                    row = self._candidate(rid, repo, captures)
                except Quarantine as reason:
                    findings.append((rid, str(reason)))
                except (ValueError, KeyError, TypeError, AttributeError, RecursionError, zipfile.BadZipFile, zlib.error):
                    findings.append((rid, "invalid_package"))
                else:
                    groups.setdefault(row.entry["id"].lower(), []).append(row)

            rows = {}
            for key, group in groups.items():
                if len(group) > 1:
                    findings.extend((row.repository_id, "duplicate_id") for row in group)
                    continue
                row, = group
                old = self._known.get(key)
                if not old:
                    findings.append((row.repository_id, "new"))
                else:
                    if old.digest != row.digest:
                        findings.append((row.repository_id, "release_changed"))
                    if old.license_digest != row.license_digest:
                        findings.append((row.repository_id, "license_changed"))
                    for field in ("permissions_hint", "dependencies"):
                        if not community.same_json(old.entry[field], row.entry[field]):
                            findings.append((row.repository_id, field + "_changed"))
                rows[key] = row
            for key in self._active.keys() - rows.keys():
                findings.append((self._active[key].repository_id, "not_listed"))
            next_preview = self._snapshot(rows, at, True, findings)
        except (Incomplete, OSError, ValueError, TypeError, KeyError, RecursionError, OverflowError,
                subprocess.TimeoutExpired) as error:
            reason = str(error) if isinstance(error, Incomplete) else "unverified_capture"
            old = self.preview
            issue = ((0, reason),)
            self.preview = Preview(old.observed_at, False, old.pages, old.audit, issue,
                                   () if issue == old.findings else issue)
            return self.preview
        self._active = rows
        self._known.update(rows)
        self._versions.update({(key, row.version): row.digest for key, row in rows.items()})
        self.preview = next_preview
        return next_preview
