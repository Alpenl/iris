"""Replay a partial SDK delivery and a pinned plugin rollback in a temporary directory.

Run with python3 -B tests/probes/community/recovery.py in a checkout containing
the historical release tags. The SDK manifests, consumer locks and plugin ZIPs
are original Git objects. Index responses, registry checksums (derived from
source manifests), installation, approval and denials are isolated fixtures.
No public registry, user store, network, credential or signing key is consulted.
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
import legacy_snapshot
from release import community_recovery as recovery, plugin_rollback, plugin_sdk
from run_evidence import parse_evidence_json


def read(tag, name):
    return legacy_snapshot.git(ROOT, "cat-file", "blob", f"refs/tags/{tag}:{name}")


def rejects(call, reason=None):
    try:
        call()
    except ValueError as e:
        if reason is not None and (not isinstance(e, recovery.Blocked) or str(e) != reason):
            raise
        return
    raise ValueError("unsafe recovery passed")


def sdk_trial():
    api, sdk = plugin_sdk.CRATES
    index = {api: [], sdk: []}
    for version in ("0.0.2", "0.0.9"):
        tag = f"plugin-sdk-v{version}"
        records = {}
        for name in plugin_sdk.CRATES:
            raw = read(tag, f"crates/{name}/Cargo.toml")
            manifest = tomllib.loads(raw.decode())
            package = manifest["package"]
            if (package["name"], package["version"]) != (name, version):
                raise ValueError("historical crate identity changed")
            records[name] = dict(name=name, vers=version, cksum=sha256(raw).hexdigest(), yanked=False, deps=[])
            if name == sdk:
                required = manifest["dependencies"][api]["version"]
                records[name]["deps"].append(dict(name=api, req="^" + required, optional=False, kind="normal"))
        lock = read(tag, "crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.lock")
        consumer = tomllib.loads(lock.decode())["package"]
        plugin_sdk.verify_consumer(consumer, version)
        if not any(sdk in row.get("dependencies", []) for row in consumer if row["name"] not in index):
            raise ValueError("missing real guest dependency")
        sums = {name: record["cksum"] for name, record in records.items()}

        def missing():
            return plugin_sdk.pending(version, sums, index.__getitem__)

        index[api].append(records[api])
        if index[sdk] and missing() != [sdk]:
            raise ValueError("did not pause after partial upload")
        index[sdk].append(records[sdk])
        if missing():
            raise ValueError("matching pair not found after readback")

    # The local source graph alone cannot establish what a consumer resolved
    # from the simulated registry. Check the second lock and each fresh read.
    resolved = [dict(p, source="registry+https://github.com/rust-lang/crates.io-index",
                     checksum=sums[p["name"]]) if p["name"] in sums else p for p in consumer]
    plugin_sdk.verify_consumer(resolved, version, sums)
    for change in (dict(cksum="0" * 64), dict(yanked=True), dict(deps=[])):
        altered = {**index, sdk: [*index[sdk][:-1], {**records[sdk], **change}]}
        rejects(lambda: plugin_sdk.pending(version, sums, altered.__getitem__))
    return dict(historical_sdk_versions=[r["vers"] for r in index[sdk]], consumer_version=version,
                simulated_index=True, missing_after_interruption=[sdk], overwrite_allowed=False)


def plugin_trial(root):
    baseline, pins = legacy_snapshot.inputs()
    tags = plugin_rollback.historical_tags(baseline["guide"]["player"],
                                           read(pins["player"]["tag"], "CHANGELOG.md").decode())
    # Remove a real historical release from the simulated registry, leaving
    # the checkout and the actual refs untouched.
    rejects(lambda: plugin_rollback.historical_tags(baseline["guide"]["player"],
            read(pins["player"]["tag"], "CHANGELOG.md").decode(), [tag for tag in tags if tag != "v0.0.65"]))
    history = {}
    pid = "iris.webdav"
    for tag in ("v0.0.65", "v0.0.66"):
        if tag not in tags:
            raise ValueError("incomplete tagged package history")
        entries = parse_evidence_json(read(tag, "Resources/Plugins/index.json"))["packages"]
        pin, = [entry for entry in entries if entry["id"] == pid]
        data = read(tag, f"Resources/Plugins/{pid}.irisplugin")
        plugin_rollback.verify_archive(pin, data)
        (root / pin["sha256"]).write_bytes(data)
        history[tag] = pin
    previous, current = history.values()
    if previous["version"] == current["version"]:
        raise ValueError("no previous version")
    source = dict(id=pid, repository="Alpenl/iris", publisher=sha256(b"fixture").hexdigest(),
                  host_version=baseline["guide"]["player"], data_format="fixture-1")
    manifest, _ = legacy_snapshot.archive_manifest(data)
    installation = dict(source, version=current["version"], sha256=current["sha256"], pinned=True,
                        enabled=False, grants=manifest["permissions"])
    rollback = dict(source, version=previous["version"], sha256=previous["sha256"], approved_at=10,
                    valid_until=50, min_iris_version="0.0.65", dependencies=[])
    plan = dict(schema=1, installation=installation, rollback=rollback)
    denials = dict(publishers=[], repositories=[], versions={})
    target = (root / previous["sha256"]).read_bytes()
    (root / "notes").write_bytes(b"synthetic work after installation")
    (root / "selection").write_text(json.dumps(installation), encoding="utf-8")

    def snapshot():
        return {p.name: (p.stat().st_ino, p.stat().st_mtime_ns, sha256(p.read_bytes()).hexdigest())
                for p in root.iterdir()}

    before = snapshot()
    rejects(lambda: recovery.review_restore(plan, target, denials, 20), "pinned")
    # Simulate an independent user decision in memory. No package, grant,
    # denials or user choices on disk can be changed by this dry run.
    unpinned = dict(plan, installation=dict(installation, pinned=False))
    verified = recovery.review_restore(unpinned, target, denials, 20)
    rejects(lambda: recovery.review_restore(unpinned, target + b".", denials, 20), "untrusted_archive")
    rejects(lambda: recovery.review_restore(unpinned, target, denials, 50), "unverified_time")
    revoked = dict(denials, versions={pid: [previous["version"]]})
    rejects(lambda: recovery.review_restore(unpinned, target, revoked, 20), "revoked")
    if before != snapshot():
        raise ValueError("interrupted recovery changed the isolated selection")
    return dict(real_tags=list(history), missing_history_blocked=True, rollback=verified,
                pinned_replacement_blocked=True, revoked_restore_blocked=True, original_files_preserved=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="iris-partial-release-") as work:
        print(json.dumps(dict(scope="local_history_rehearsal", sdk=sdk_trial(), plugin=plugin_trial(Path(work)),
                              not_verified=["public_registry", "author_contact", "runtime", "user_data_migration"],
                              publication_authorized=False), sort_keys=True, indent=2))
