"""Read-only Topic discovery over captured, bounded search pages and release files.

The operator supplies independent repository/key bindings and license digests.
No guest, installer, publishing action or network runs here. Use community_catalog.py
to inspect a capture, or to verify a separately approved snapshot and its cache.
"""
from dataclasses import dataclass, replace
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from typing import NamedTuple
import zipfile
import zlib

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import legacy_snapshot
from release import community_plugins as community
from run_evidence import parse_evidence_json

author = community.author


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

    def satisfies_dependency(self, dependency):
        return (self.entry["id"] == dependency["id"]
                and self.entry["github_spec"].lower() == dependency.get("github_spec", "").lower()
                and community.version(self.version) >= community.version(dependency["min_version"]))

    def archive(self):
        return ArchiveIdentity(self.repository_id, self.entry["github_spec"], self.entry["id"], self.version,
                               self.digest, self.publisher, self.license_digest,
                               sha256(encode(self.entry["permissions_hint"])).hexdigest(),
                               sha256(encode(self.entry["dependencies"])).hexdigest())


def verified_signature(openssl, key, message, signature):
    if len(key) != 32 or len(signature) != 64:
        return False
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        # Raw Ed25519 public key in SubjectPublicKeyInfo form, independent of
        # the updater's keys and context. No tool or argument comes from a repo.
        (work / "public.der").write_bytes(bytes.fromhex("302a300506032b6570032100") + key)
        (work / "sums").write_bytes(message)
        (work / "signature").write_bytes(signature)
        verified = subprocess.run([openssl, "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                                   "-inkey", "public.der", "-in", "sums", "-sigfile", "signature"],
                                  cwd=work, capture_output=True, timeout=10)
        return verified.returncode == 0


def inspect_release(rid, repo, sample, key, licenses, host, openssl, *, frozen=None, cli=None):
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
    if frozen and frozen["tag"] == f"v{version}":
        if (digest != frozen["sha256"] or sha256(sample.sums).hexdigest() != frozen["sums_sha256"]
                or len(sample.archive) != frozen["size"]):
            raise Quarantine("replaced_version")
    elif community.version(version)[:2] != (0, 0):
        raise Quarantine("unsupported_release_series")
    if not verified_signature(openssl, key, sample.sums, sample.signature):
        raise Quarantine("signature")
    try:
        manifest = community.checked_manifest(sample.archive, frozen=frozen, cli=cli)
    except community.CheckerUnavailable as error:
        raise Incomplete(str(error)) from error
    except community.InvalidEntry as error:
        raise Quarantine("entry_point") from error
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
    permissions_sha256: str
    dependencies_sha256: str

    def identity(self):
        return self.repository_id, self.repository.lower(), self.publisher_sha256, self.plugin_id

    def is_bound(self, keys, licenses):
        public = keys.get((self.repository_id, self.repository.lower()))
        return (public is not None and sha256(public).hexdigest() == self.publisher_sha256
                and self.license_sha256 in licenses)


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


class TopicIndex:
    """A full or incremental observation. Only complete snapshots can be retained."""

    def __init__(self, first, stop, *, host, keys, licenses, openssl, denials=None, cli=None):
        self.first, self.stop = first, stop
        self.host, self.openssl = host, openssl
        self.cli = cli
        self.keys, self.licenses = dict(keys), dict(licenses)
        # The manual inventory is inspected only to reserve its IDs. Never
        # modify it, fold it into search results or infer withdrawal from it.
        _, pins = legacy_snapshot.inputs()
        manual = community.committed_directory(community.BASELINE.read_bytes(), pins)
        self.manual = {e["id"].lower(): e["github_spec"].lower() for e in manual["entries"]}
        self._known, self._active = {}, {}
        self.denials = community.revocations() if denials is None else community.revocations(denials)
        self._removed = set()
        self._last_alerts = set()
        self._latest = -1
        self.preview = Preview(None, False, (), (), (), ())

    def checkpoint(self):
        """Retain identity after delisting, without retaining removed display text."""
        if not self.preview.complete:
            raise Incomplete("incomplete_snapshot")
        return self._checkpoint(self._known, self._removed, self.preview.findings)

    @staticmethod
    def _checkpoint(known, removed, findings):
        return dict(archives=[known[k]._asdict() for k in sorted(known)],
                    withdrawn=sorted(removed, key=lambda key: (key[0], key[1] or "")), findings=findings)

    def restore(self, state, pages, at, revision):
        """Reconstruct from an authenticated checkpoint and the complete set of referenced pages."""
        known, rows = {}, {}
        for item in state["archives"]:
            row = ArchiveIdentity(**item)
            community.validate_plugin_id(row.plugin_id)
            community.repository(row.repository)
            key = row.plugin_id.lower()
            if (key in known or type(row.repository_id) is not int or row.repository_id <= 0
                    or community.version(row.version)[:2] != (0, 0)
                    or any(not re.fullmatch(r"[0-9a-f]{64}", digest) for digest in row[4:])):
                raise Incomplete("invalid_history")
            known[key] = row
        removed = set()
        for key, version in state["withdrawn"]:
            community.validate_plugin_id(key)
            if version is not None:
                community.version(version)
            removed.add((key.lower(), version))
        for raw in pages:
            for entry in community.directory_entries(parse_evidence_json(raw), schemas=(2,)):
                pid, _ = community.source(entry)
                key = pid.lower()
                record = known[key]
                row = Listing(record.repository_id, record.publisher_sha256, record.version,
                              record.archive_sha256, record.license_sha256, entry)
                if (key in rows or row.archive() != record or (key, None) in removed
                        or (key, row.version) in removed):
                    raise Incomplete("invalid_snapshot_entry")
                rows[key] = row
        findings = []
        for rid, reason in state["findings"]:
            if type(rid) is not int or rid < 0 or not re.fullmatch(r"[a-z_]{1,64}", reason):
                raise Incomplete("invalid_findings")
            findings.append((rid, reason))
        restored = self._snapshot(rows, at, True, findings)
        if restored.revision != revision or restored.pages != tuple(pages):
            raise Incomplete("snapshot_mismatch")
        if not community.same_json(self._checkpoint(known, removed, restored.findings), state):
            raise Incomplete("ambiguous_checkpoint")
        self._latest, self._known, self._active, self._removed = at, known, rows, removed
        self._last_alerts = set(restored.findings)
        self.preview = replace(restored, new_findings=())

    def _snapshot(self, rows, at, complete, findings, changes=()):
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
        audit = tuple(row.archive() for row in ordered)
        alerts = tuple(sorted(set(findings).union(changes)))
        # A second consecutive upgrade still needs review. Only ongoing issues
        # with the same reason are deduplicated; transitions are computed against
        # the last accepted archive and cannot repeat for an unchanged sample.
        fresh = tuple(sorted((set(findings) - self._last_alerts).union(changes)))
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
        if not isinstance(repo["license"], dict) or repo["license"].get("spdx_id") in (None, "", "NOASSERTION", "NONE"):
            raise Quarantine("unverified_license")
        try:
            sample = captures[rid]
        except KeyError as error:
            raise Incomplete("unavailable_release") from error
        if sample is None:
            raise Quarantine("no_public_release")
        pid, name = community.source({"id": sample.plugin_id, "github_spec": repo["full_name"]})
        key = pid.lower()
        if key in self.manual:
            raise Quarantine("manual_source" if self.manual[key] == name.lower() else "source_changed")
        if (key, None) in self._removed:
            raise Quarantine("withdrawn")
        public = self.keys.get((rid, name.lower()))
        row = inspect_release(rid, repo, sample, public, self.licenses, self.host, self.openssl, cli=self.cli)
        if (key, row.version) in self._removed:
            raise Quarantine("withdrawn")
        old = self._known.get(key)
        if community.revoked(self.denials, pid, row.version, name, row.publisher):
            raise Quarantine("revoked")
        if old:
            if old.identity() != row.archive().identity():
                raise Quarantine("source_changed")
            if old.version == row.version and old.archive_sha256 != row.digest:
                raise Quarantine("replaced_version")
            if community.version(row.version) < community.version(old.version):
                raise Quarantine("older_release_replayed")
        return row

    def refresh(self, at, read_page, captures, *, incremental=False):
        """Replace the in-memory preview only after a complete, consistent scan."""
        findings, changes = [], []
        try:
            if type(at) is not int or at <= self._latest:
                raise Incomplete("stale_capture")
            datetime.fromtimestamp(at, timezone.utc)
            self._latest = at
            if incremental and self.preview.observed_at is None:
                raise Incomplete("missing_baseline")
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
            if incremental:
                for key, row in self._active.items():
                    # A changed record can add or replace a qualified release.
                    # Only a full reconciliation or an explicit denial can
                    # remove a listing; a broken update cannot erase its pin.
                    repo = row.entry["github_spec"]
                    if community.revoked(self.denials, row.entry["id"], row.version, repo, row.publisher):
                        findings.append((row.repository_id, "revoked"))
                    elif not row.archive().is_bound(self.keys, self.licenses) or key in self.manual:
                        raise Incomplete("full_refresh_required")
                    else:
                        rows[key] = row
            for key, group in groups.items():
                if len(group) > 1:
                    findings.extend((row.repository_id, "duplicate_id") for row in group)
                    continue
                row, = group
                old = self._known.get(key)
                if not old:
                    findings.append((row.repository_id, "new"))
                else:
                    if old.archive_sha256 != row.digest:
                        changes.append((row.repository_id, "release_changed"))
                    if old.license_sha256 != row.license_digest:
                        changes.append((row.repository_id, "license_changed"))
                    identity = row.archive()
                    if old.permissions_sha256 != identity.permissions_sha256:
                        changes.append((row.repository_id, "permissions_hint_changed"))
                    if old.dependencies_sha256 != identity.dependencies_sha256:
                        changes.append((row.repository_id, "dependencies_changed"))
                rows[key] = row
            for row in rows.values():
                for dep in row.entry["dependencies"]:
                    key = dep["id"].lower()
                    provider = rows.get(key)
                    if provider is None or not provider.satisfies_dependency(dep):
                        findings.append((row.repository_id, "dependency_license_unverified"))
                    elif key in self._known and provider.license_digest != self._known[key].license_sha256:
                        changes.append((row.repository_id, "dependency_license_changed"))
            for key in self._active.keys() - rows.keys():
                findings.append((self._active[key].repository_id, "not_listed"))
            next_preview = self._snapshot(rows, at, True, findings, changes)
        except (Incomplete, OSError, ValueError, TypeError, KeyError, RecursionError, OverflowError,
                subprocess.TimeoutExpired) as error:
            reason = str(error) if isinstance(error, Incomplete) else "unverified_capture"
            old = self.preview
            issue = ((0, reason),)
            self.preview = Preview(old.observed_at, False, old.pages, old.audit, issue,
                                   () if issue == old.findings else issue)
            return self.preview
        self._active = rows
        self._known.update({key: row.archive() for key, row in rows.items()})
        self._last_alerts = set(next_preview.findings)
        self.preview = next_preview
        return next_preview
