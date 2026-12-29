"""Read the old bundled and community source history without fetching or publishing.

Run python3 -B tests/probes/community/replay.py in a checkout containing the
frozen commit and release tags. Missing local refs are evidence gaps, never
withdrawals. A clean comparison cannot establish author identity, signatures,
runtime compatibility, or permission to migrate an installation.
"""
from hashlib import sha256
import json
from pathlib import Path
import sys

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


if __name__ == "__main__":
    try:
        result = local_report()
    except (ValueError, KeyError, OSError) as error:
        sys.exit(f"Cannot replay local community history: {error}")
    print(json.dumps(result, indent=2, sort_keys=True))
    sys.exit(1 if result["missing_local_tags"] or result["review_required"] else 0)
