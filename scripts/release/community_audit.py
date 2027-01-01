"""Read-only ownership, release, dependency and licence audit of the supported directory.

With no arguments, list the current source commitments and their evidence gaps.
--candidate is a captured manual registry, never an open discovery result.
--previous is a prior audit report pinned independently by --previous-sha256.
Its retained support remains in scope when a newer registry omits an entry.

For static verification, give --policy and --capture in community_catalog.py's
format. For each author save the GitHub repository response as repository.json
beside release.json. Manual entries do not require a Topic or any stars.
Use --cli and --cli-sha256 for new script and Wasm packages.
--team-trial is a separate registry of proposed on-demand candidate sources.
--responses contains local {plugin_id: declined|unreachable|responded} notes.
--reviews follows community_catalog.py show. These inputs cannot approve a
handoff, edit a source, publish or change a device. Missing material stays open.
"""
import argparse
import json
from pathlib import Path
import sys
import time
import zipfile
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import legacy_snapshot
import official_packages
from release import community_catalog as catalog, community_plugins as community, community_topics as topics
from run_evidence import parse_evidence_json


def entries(raw):
    catalog.require(len(raw) <= community.REGISTRY_LIMIT, "registry_limit")
    rows = community.directory_entries(parse_evidence_json(raw), schemas=(1, 2))
    return {community.source(row)[0].lower(): row for row in rows}


def links(repository, commit=None, tag=None):
    base = f"https://github.com/{community.repository(repository)}"
    return dict(repository=repository, source=f"{base}/tree/{commit}" if commit else base,
                feedback=f"{base}/issues", history=f"{base}/releases",
                release=f"{base}/releases/tag/{tag}" if tag else None)


def retained_sources(previous):
    """Pin the first accepted sources, never an arbitrary new observation."""
    guide, pins = legacy_snapshot.inputs()
    manual = community.committed_directory(community.BASELINE.read_bytes(), pins)
    sources = {}
    for entry in manual["entries"]:
        pid, repository = community.source(entry)
        pin = pins["community"].get(pid, {})
        role = ("independent_author" if not pin or repository in guide["guide"]["independent"]
                else "existing_organization")
        sources[pid] = dict(**links(repository, pin.get("commit"), pin.get("tag")), responsibility=role,
                            author=entry.get("author"), sha256=pin.get("sha256"), version=pin.get("tag", "")[1:] or None)
    for pid, row in previous.get("supported", {}).items():
        community.validate_plugin_id(pid)
        repo = community.repository(row["repository"])
        if pid in sources:
            catalog.require(sources[pid]["repository"].lower() == repo.lower(), "conflicting_retained_source")
        else:
            # A reviewed addition can disappear from both current copies.
            # A discovery result cannot add to this set.
            sources[pid] = dict(**links(repo), responsibility=row["responsibility"], author=row["author"],
                                sha256=row["sha256"], version=row["version"])
    catalog.require(len(sources) == len({key.lower() for key in sources}), "ambiguous_retained_identity")
    return sources, pins


def products(trials, pins):
    rows = []
    for item in official_packages.inventory("inventory")["products"]:
        if item["distribution"] == "bundled":
            release = pins["player"]
            row = dict(product=item["product"], id=item["id"], version=item["version"],
                       sha256=item.get("sha256"), responsibility="player_repository",
                       **links("Alpenl/iris", release["commit"], release["tag"]))
        else:
            candidate = item["candidate_id"]
            trial = trials.get(candidate.lower())
            if trial:
                catalog.require(trial["id"] == candidate, "wrong_team_trial")
            row = dict(product=item["product"], id=None, candidate_id=candidate,
                       candidate_source=item["candidate_source"], responsibility="on_demand_team",
                       proposed=links(trial["github_spec"]) if trial else None)
        rows.append(dict(row, signature="not_verified", blockers=item["blockers"]))
    catalog.require(set(trials) <= {candidate.lower() for _, candidate, _ in official_packages.ON_DEMAND},
                    "unknown_team_candidate")
    return rows


def inspect(entry, policy, files, pin, openssl, expected, cli):
    pid, repository = community.source(entry)
    bindings = [(rid, key) for (rid, name), key in policy["keys"].items() if name == repository.lower()]
    if len(bindings) != 1:
        raise topics.Quarantine("unbound_source")
    (rid, key), = bindings
    raw = catalog.read(files.root / "releases" / str(rid) / "repository.json", 512 << 10)
    repo = parse_evidence_json(raw)
    if (not community.same_json(repo["id"], rid) or repo["full_name"].lower() != repository.lower()
            or repo["private"] is not False or repo["archived"] is not False or repo["fork"] is not False):
        raise topics.Quarantine("source_changed")
    sample = files[rid]
    if sample is None:
        raise topics.Quarantine("no_public_release")
    if sample.plugin_id != pid:
        raise topics.Quarantine("wrong_release")
    row = topics.inspect_release(rid, repo, sample, key, policy["licenses"], policy["host_version"], openssl,
                                 frozen=pin, cli=cli)
    if expected:
        manifest, _ = legacy_snapshot.archive_manifest(sample.archive)
        if not community.same_json(manifest, expected):
            raise topics.Quarantine("candidate_manifest_mismatch")
    if community.revoked(policy["revocations"], pid, row.version, repository, row.publisher):
        raise topics.Quarantine("revoked")
    return row


def audit(raw, *, previous=None, trials=None, responses=None, policy=None, capture=None, reviews=(),
          openssl="openssl", now=None, cli=None):
    previous, trials, responses = previous or {}, trials or {}, responses or {}
    supported, pins = retained_sources(previous)
    official = products(trials, pins)
    current = entries(raw)
    notices, observations = {}, {}
    before = previous.get("last_observed", {})
    history = before.copy()
    reviewed = catalog.reviewed_archives(reviews)
    files = catalog.Captures(capture) if capture else None
    denials = community.revocations(previous.get("revocations", community.revocations()))
    at = previous.get("observed_at")
    if files:
        denials = community.revocations(denials, policy["revocations"])
        policy = dict(policy, revocations=denials)
        stamp = parse_evidence_json(catalog.read(capture / "capture.json", 1024))["observed_at"]
        now = int(time.time()) if now is None else now
        if (type(stamp) is not int or not 0 <= stamp <= now < stamp + policy["max_age_seconds"]
                or at is not None and stamp < at):
            files = None
        else:
            at = stamp

    def note(pid, kind, reason, evidence=None):
        fingerprint = catalog.digest(topics.encode([pid, kind, reason, evidence]))
        notices[fingerprint] = dict(id=pid, category=kind, reason=reason)

    # Preserve the prior spelling and source even after a refusal, rename or
    # disappearance. A byline or same-looking product name cannot redirect it.
    ids = {pid.lower(): pid for pid in supported}
    for pid, retained in supported.items():
        entry = current.get(pid.lower())
        if entry is None:
            note(pid, "unverified", "not_listed")
        elif entry["id"] != pid or entry["github_spec"].lower() != retained["repository"].lower():
            note(pid, "changed", "handoff_required", [entry["id"], entry["github_spec"]])
        elif entry.get("author") != retained["author"]:
            note(pid, "changed", "author_changed", entry.get("author"))
        if pid in responses:
            answer = responses[pid]
            catalog.require(answer in ("declined", "unreachable", "responded"), "invalid_response")
            if answer != "responded":
                note(pid, "unverified", "author_" + answer)
    catalog.require(set(responses) <= set(supported), "unknown_author_response")
    for key in current.keys() - ids.keys():
        note(current[key]["id"], "new", "uncommitted_source", current[key]["github_spec"])
    conflicts = current.keys() & trials.keys()
    for key in conflicts:
        note(current[key]["id"], "changed", "team_identity_conflict", current[key]["github_spec"])

    for pid in before:
        catalog.require(ids.setdefault(pid.lower(), pid) == pid, "ambiguous_retained_identity")
    declarations = [*current.values(), *trials.values()]
    inspected, providers = [], {}
    for entry in declarations:
        pid, repo = community.source(entry)
        if pid.lower() in conflicts:
            continue
        if files is None:
            note(pid, "unverified", "stale_capture" if capture else "release_not_inspected")
            continue
        expected = None
        if pid.lower() in trials:
            row, = [item for item in official if item.get("candidate_id") == pid]
            manifest = legacy_snapshot.ROOT / row["candidate_source"] / "plugin.json"
            expected = parse_evidence_json(catalog.read(manifest, 64 << 10))
        try:
            row = inspect(entry, policy, files, pins["community"].get(pid), openssl, expected, cli)
        except topics.Incomplete as issue:
            note(pid, "unverified", str(issue))
            continue
        except topics.Quarantine as issue:
            code = str(issue)
            kind = {"revoked": "revoked", "source_changed": "changed", "replaced_version": "changed"}.get(
                code, "unverified")
            note(pid, kind, code)
            continue
        except (*catalog.INVALID, zipfile.BadZipFile, zlib.error):
            note(pid, "unverified", "incomplete_evidence")
            continue
        identity = row.archive()._asdict()
        observations[pid] = identity
        inspected.append(row.entry)
        canonical = ids.get(pid.lower(), pid)
        prior = before.get(canonical)
        same_source = pid == canonical and (pid not in supported or supported[pid]["repository"].lower() == repo.lower())
        if prior:
            same_source = (same_source and prior["repository"].lower() == repo.lower()
                           and prior["repository_id"] == row.repository_id and prior["publisher_sha256"] == row.publisher)
            for field, reason in (("publisher_sha256", "publisher_changed"), ("repository_id", "repository_changed"),
                                  ("license_sha256", "license_changed"), ("permissions_sha256", "permissions_changed"),
                                  ("dependencies_sha256", "dependencies_changed")):
                if prior[field] != identity[field]:
                    note(pid, "changed", reason, identity[field])
        old = prior or supported.get(pid)
        if old and old["version"] and old["version"] != row.version:
            note(pid, "changed", "version_changed", [row.version, row.digest])
        if not same_source:
            note(pid, "changed", "handoff_required", [pid, repo])
        elif prior and prior["version"] == row.version and prior["archive_sha256"] != row.digest:
            note(pid, "changed", "replaced_version", row.digest)
        elif old and old["version"] and community.version(old["version"]) > community.version(row.version):
            note(pid, "changed", "older_release_replayed", row.version)
        else:
            history[pid] = identity
            if pid.lower() not in trials:
                providers[pid] = row
        if any(key[:3] == (pid, repo.lower(), row.version) and key[3:] != (row.digest, row.publisher)
               for key in reviewed):
            note(pid, "changed", "reviewed_identity_changed", [row.digest, row.publisher])
        for field in ("api_version", "min_iris_version", "dependencies", "permissions_hint"):
            if not community.same_json(entry.get(field, []), row.entry[field]):
                note(pid, "changed", "declaration_mismatch", field)

    # An outdated directory can omit a dependency added by an actual release.
    # Check both declarations and never use a repack or handoff as evidence.
    for entry in declarations + inspected:
        pid = entry["id"]
        for dep in entry.get("dependencies", []):
            provider = providers.get(dep["id"])
            if not provider or not provider.satisfies_dependency(dep):
                note(pid, "unverified", "dependency_license_unverified", dep)
            elif dep["id"] in before and before[dep["id"]]["license_sha256"] != provider.license_digest:
                note(pid, "changed", "dependency_license_changed", [dep["id"], provider.license_digest])
    seen = set(previous.get("seen_notices", []))
    return dict(schema=1, supported=supported, official=official, observed_at=at, revocations=denials,
                observations=observations, last_observed=history, notices=notices,
                new_notices=sorted(notices.keys() - seen), seen_notices=sorted(seen | notices.keys()),
                catalog_sha256=catalog.digest(raw), handoff_authorized=False, publication_authorized=False,
                not_verified=["live_repository_identity", "feedback_delivery", "runtime", "installed_state"])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--candidate", type=Path, default=community.BASELINE)
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--previous-sha256")
    community.cli_arguments(parser)
    for option in ("policy", "capture", "team-trial", "responses", "reviews"):
        parser.add_argument("--" + option, type=Path)
    args = parser.parse_args(argv)
    if bool(args.previous) != bool(args.previous_sha256) or bool(args.capture) != bool(args.policy):
        parser.error("use --previous with --previous-sha256, and --capture with --policy")

    def read_json(path):
        return parse_evidence_json(catalog.read(path, catalog.MAX_METADATA))

    try:
        previous = None
        if args.previous:
            old = catalog.read(args.previous, catalog.MAX_METADATA)
            catalog.require(catalog.digest(old) == args.previous_sha256, "wrong_previous_report")
            previous = parse_evidence_json(old)
            catalog.require(community.same_json(previous["schema"], 1) and previous["supported"], "empty_previous")
        with community.static_cli(args) as cli:
            trials = entries(catalog.read(args.team_trial, community.REGISTRY_LIMIT)) if args.team_trial else {}
            result = audit(catalog.read(args.candidate, community.REGISTRY_LIMIT), previous=previous, trials=trials,
                           responses=read_json(args.responses) if args.responses else {},
                           reviews=catalog.read_reviews(args.reviews),
                           policy=catalog.policy_file(args.policy) if args.policy else None, capture=args.capture, cli=cli)
    except catalog.INVALID:
        print(json.dumps(dict(status="unverified", reason="invalid_audit_input")))
        return 2
    print(json.dumps(result, ensure_ascii=False, sort_keys=True, indent=2))
    return int(bool(result["notices"] or any(row["blockers"] for row in result["official"])))


if __name__ == "__main__":
    sys.exit(main())
