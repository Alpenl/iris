"""Read the old bundled and community source history without fetching or publishing.

Run python3 -B tests/probes/community/replay.py to inspect local release tags.
Use --artifacts DIR to check the two bundled and six community originals,
then rehearse refusing a transfer using disposable copies. No guest code runs.
Missing local refs are evidence gaps, never withdrawals. Neither check grants
permission to migrate an installation.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
import legacy_snapshot
from release import community_plugins as community, plugin_rollback
from run_evidence import parse_evidence_json


def replay(snapshots):
    """Keep the first source even across delisting, a missing page or a rename."""
    sources = {}
    spellings = {}
    missing = set()
    reported = set()
    changes = []
    for release, raw in snapshots:
        if len(raw) > community.REGISTRY_LIMIT:
            raise ValueError("Oversized historical directory")
        old = parse_evidence_json(raw)
        # Historical public snapshots also used schema 1.
        entries = community.directory_entries(old, schemas=(1, 2))
        current = set()
        for entry in entries:
            claim, repo = community.source(entry)
            pid = spellings.setdefault(claim.lower(), claim)
            current.add(pid)
            if pid != claim and (pid, claim) not in reported:
                reported.add((pid, claim))
                changes.append({"release": release, "id": pid, "reason": "id_changed", "claimed": claim})
            first = sources.setdefault(pid, {"release": release, "repository": repo})
            if first["repository"].lower() != repo.lower() and (pid, repo.lower()) not in reported:
                reported.add((pid, repo.lower()))
                changes.append({"release": release, "id": pid, "reason": "source_changed", "repository": repo})
        absent = sources.keys() - current
        for pid in sorted(absent - missing):
            changes.append({"release": release, "id": pid, "reason": "not_listed"})
        missing = absent
    if not sources:
        raise ValueError("No directory history")
    return sources, changes


def local_report():
    baseline, pins = legacy_snapshot.inputs()
    player = pins["player"]
    frozen = player["commit"]

    def git(*args, **kwargs):
        return legacy_snapshot.git(ROOT, *args, **kwargs)

    def read(commit, path):
        return git("cat-file", "blob", f"{commit}:{path}")

    # Consult the frozen history, not a sequence of guessed patch numbers.
    log = read(frozen, "CHANGELOG.md").decode()
    tags = plugin_rollback.historical_tags(baseline["guide"]["player"], log)
    history, unavailable = [], []
    for tag in [*tags, player["tag"]]:
        ref = "refs/tags/" + tag
        commit = git("rev-parse", "--verify", ref + "^{commit}", optional=True)
        if not commit:
            unavailable.append(tag)
            continue
        commit = commit.decode().strip()
        if tag == player["tag"]:
            if commit != frozen or git("rev-parse", "--verify", ref).decode().strip() != player["tag_object"]:
                raise ValueError("Frozen release tag changed")
        else:
            history.append((tag, read(commit, "examples/registry.json")))

    # The pinned source remains inspectable even when its tag is missing.
    raw = read(frozen, "examples/registry.json")
    if sha256(raw).hexdigest() != pins["registry_sha256"]:
        raise ValueError("Frozen directory differs from the public snapshot")
    sources, changes = replay([*history, ("frozen_commit", raw)])
    community.committed_directory(community.BASELINE.read_bytes(), pins)
    bundled = parse_evidence_json(read(frozen, "Resources/Plugins/index.json"))["packages"]
    if sorted(row["id"] for row in bundled) != sorted(baseline["guide"]["bundled"]):
        raise ValueError("Bundled source inventory changed")
    for row in bundled:
        plugin_rollback.verify_archive(row, read(frozen, "Resources/Plugins/" + row["file"]))
    return {
        "scope": "local_source_history", "frozen_commit": frozen,
        "historical_directories": len(history), "missing_local_tags": unavailable,
        "first_observed": sources, "review_required": changes,
        "frozen_bundled_archives": [row["id"] for row in bundled],
        "not_verified": ["public_tags", "community_archives", "publisher_signatures",
                         "revocation_status", "handoff", "installed_state"],
    }


def refusal_trial(catalog, entry, pins, name, data):
    """Preserve a private copy of an old package and synthetic user choices.

    The proposal reuses the package, display name, byline and repository name.
    A changed owner still requires an independent handoff. No approval is created.
    """
    pid, repo = community.source(entry)
    replacement = dict(entry, github_spec="unconfirmed/" + repo.split("/")[1])
    proposal = dict(catalog, entries=[replacement if e["id"] == pid else e for e in catalog["entries"]])
    raw = json.dumps(proposal).encode()
    prior = pins["community"][pid]
    if (Path(name).name != name or name != f"{pid}-{prior['tag']}.irisplugin"
            or sha256(data).hexdigest() != prior["sha256"]):
        raise ValueError("previous package mismatch")
    with tempfile.TemporaryDirectory(prefix="iris-retained-") as tmp:
        root = Path(tmp)
        package = root / name
        package.write_bytes(data)
        choices = dict(id=pid, repository=repo, version=prior["tag"], sha256=prior["sha256"],
                       pinned=True, enabled=False, synthetic_author_response="declined")
        (root / "fixture.json").write_text(json.dumps(choices), encoding="utf-8")

        def snapshot():
            return {p.name: (p.stat().st_ino, p.stat().st_mtime_ns, sha256(p.read_bytes()).hexdigest())
                    for p in root.iterdir()}

        before = snapshot()
        # Refusing an already staged copy must leave the previous bytes alone.
        with community.staged_archive(root, name, data) as proposed:
            if package.samefile(proposed) or proposed.read_bytes() != data:
                raise ValueError("candidate staging is not isolated")
            try:
                community.committed_directory(raw, pins)
            except community.SourceChanged as error:
                if error.plugin_id != pid:
                    raise
            else:
                raise ValueError("unconfirmed owner change accepted")
        if snapshot() != before or package.read_bytes() != data:
            raise ValueError("refusal changed retained package or settings")
    return {"scenario": "author_declined", "changed_owner_rejected": True, "retained_copy_unchanged": True}


def archive_report(artifacts):
    """Audit the original bytes. The SDK validator and live registry stay offline."""
    helpers = str(ROOT / "tools/cli/tests")
    if helpers not in sys.path:
        sys.path.insert(0, helpers)
    import legacy_packages

    commit, pins, snapshot, entries = legacy_packages.inventory()
    baseline, _ = legacy_snapshot.inputs()
    options = legacy_packages.Options(artifacts=artifacts, host_version=baseline["guide"]["player"])
    catalog = community.committed_directory(community.BASELINE.read_bytes(), pins)
    rows = []
    for record in snapshot["bundled"]:
        row = legacy_packages.review(commit, "bundled", record, options)
        row.update(repository="Alpenl/iris", release_scope="bundled", source_commit=commit,
                   package_author=record["author"], tag=pins["player"]["tag"])
        rows.append(row)
    for entry in entries:
        pid, repo = community.source(entry)
        pin = pins["community"][pid]
        row = legacy_packages.review(commit, "community", entry, options, pin=pin)
        rows.append(row)
        independent = repo in baseline["guide"]["independent"]
        row.update(repository=repo, release_scope="independent_author" if independent else "legacy_organization",
                   source_commit=pin["commit"], tag=pin["tag"], published_at=pin["published_at"],
                   sums_sha256=pin["sums_sha256"], catalog_author=entry["author"],
                   catalog_homepage=entry.get("homepage"))
        if row["status"] != "checked":
            continue
        try:
            row["reason"] = "frozen_release_identity"
            sums = legacy_snapshot.read_pinned(artifacts / pid, "SHA256SUMS", pin["sums_sha256"], community.SUMS_LIMIT)
            expected = community.release_asset(pid, sums, frozen=pin)
            if expected != (pin["sha256"], f"{pid}-{pin['tag']}.irisplugin", row["version"]):
                raise ValueError("unexpected author asset")
            data = legacy_packages.community_archive(artifacts, entry, pin)
            manifest, _ = legacy_snapshot.archive_manifest(data)
            if not community.same_json(manifest.get("dependencies", []), entry.get("dependencies", [])):
                raise ValueError("contract type changed")
            author = manifest.get("author")
            row.update(package_author=author, bylines_differ=author != entry["author"])
            # The old lock pins SHA256SUMS, not an independent signing key.
            # Even a colocated signature cannot authorize its own publisher.
            row["reason"] = "signature_file"
            try:
                legacy_packages.regular(artifacts / pid / "SHA256SUMS.sig")
            except FileNotFoundError:
                row["detached_signature"] = "absent"
            else:
                row["detached_signature"] = "present_unverified"
            row["reason"] = "transfer_or_retention"
            row["synthetic_refusal"] = refusal_trial(catalog, entry, pins, expected[1], data)
        except legacy_packages.INVALID:
            row["status"] = "failed"
        else:
            row["reason"] = None
    for row in rows:
        repo = row["repository"]
        row.update(source_url=f"https://github.com/{repo}/tree/{row['source_commit']}",
                   feedback_candidate=f"https://github.com/{repo}/issues",
                   release_url=f"https://github.com/{repo}/releases/tag/{row['tag']}",
                   publisher_signature="not_verified", handoff_authorized=False)
    return {"scope": "offline_originals_and_synthetic_refusal", "source": commit,
            "registry_commit": pins["registry_commit"], "registry_sha256": pins["registry_sha256"],
            "packages": rows, "checked": sum(row["status"] == "checked" for row in rows),
            "not_verified": ["live_repository_identity", "public_tags", "feedback_availability", "publisher_signatures",
                             "revocation_status", "author_consent", "installed_state", "runtime"],
            "authorizations_granted": False, "migration_tested": False, "acceptance": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, help="audit the local M0 archive directory instead of Git tag history")
    args = parser.parse_args()
    try:
        if args.artifacts is None:
            result = local_report()
            incomplete = bool(result["missing_local_tags"] or result["review_required"])
        else:
            result = archive_report(args.artifacts)
            incomplete = result["checked"] != len(result["packages"])
    except (ValueError, KeyError, OSError) as error:
        sys.exit(f"Cannot replay local community history: {error}")
    print(json.dumps(result, indent=2, sort_keys=True))
    return 1 if incomplete else 0


if __name__ == "__main__":
    sys.exit(main())
