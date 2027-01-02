"""M0-1a/b/c. Describe immutable Iris 0.0.67 inputs, never installing or running them.

Run with a local checkout that contains the frozen commit. With --artifacts DIR
also check DIR/player/{latest.json,latest.json.sig}, any matching installer
or delta files there, and DIR/<id>/{SHA256SUMS,<id>-<tag>.irisplugin}.
The controls section maps frozen action and setting names to their fixture
owners. Menus, gestures and behavior still require separate replay.
All Git reads and file checks are offline. Output is inventory, never sign-off.
"""
import argparse
from collections import Counter
from hashlib import file_digest, sha256
import io
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tomllib
import zipfile

if __package__:
    from .docs_baseline import BASELINE
    from .run_evidence import parse_evidence_json
else:
    from docs_baseline import BASELINE
    from run_evidence import parse_evidence_json

ROOT = Path(__file__).resolve().parents[1]
PINS = BASELINE.with_name("iris-legacy-release.json")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def require_frozen_checkout(
    root: Path,
    tool: str,
    *,
    required: tuple[str, ...] = ("crates/iris/Cargo.toml",),
    replacement: str | None = None,
) -> None:
    """Fail closed when a frozen 0.0.67 harness or test script runs on an Iris Next tree."""
    missing = [rel for rel in required if not (root / rel).is_file()]
    if missing:
        source = inputs()[0]["source"]
        hint = f" On Iris Next, use {replacement}." if replacement else ""
        raise ValueError(
            f"{tool} targets the frozen 0.0.67 checkout ({source}); "
            f"Iris Next removed IRIS_CONTROL/IRIS_SETTINGS/--version and {', '.join(missing)}.{hint}"
        )


def require_frozen_source(
    root: Path,
    source: str | None,
    tool: str,
    *,
    required: tuple[str, ...] = ("crates/iris/Cargo.toml",),
    replacement: str | None = None,
) -> None:
    """Allow a genuine frozen 0.0.x commit containing `required`, otherwise require a frozen checkout."""
    if source and (root / ".git").exists():
        if all(git(root, "cat-file", "-e", f"{source}:{rel}", optional=True) is not None for rel in required):
            return
    require_frozen_checkout(root, tool, required=required, replacement=replacement)


def inputs():
    baseline = parse_evidence_json(BASELINE.read_bytes())
    pins = parse_evidence_json(PINS.read_bytes())
    require(pins["schema"] == 1 and pins["player"]["commit"] == baseline["source"]
            and pins["player"]["tag"] == "v" + baseline["guide"]["player"], "unexpected release identity")
    return baseline, pins


def git(root, *args, optional=False):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    result = subprocess.run(["git", "--no-optional-locks", "--no-replace-objects", *args], cwd=root,
                            env=dict(env, GIT_NO_LAZY_FETCH="1"), capture_output=True)
    if result.returncode and optional:
        return None
    require(result.returncode == 0, f"unavailable Git object or history during {args[0]}")
    return result.stdout


def local_refs(root, source, tag):
    shallow = git(root, "rev-parse", "--is-shallow-repository").strip() == b"true"
    refs = {"shallow": shallow}
    for ref in ("HEAD", "refs/heads/main", "refs/remotes/origin/main", "refs/tags/" + tag):
        value = git(root, "rev-parse", "--verify", ref + "^{commit}", optional=True)
        if not value:
            refs[ref] = None
            continue
        commit = value.decode().strip()
        require(not ref.startswith("refs/tags/") or commit == source, "local release tag disagrees with public tag")
        refs[ref] = {"commit": commit}
        if not shallow and ref.endswith("/main"):
            left, right = git(root, "rev-list", "--left-right", "--count", f"{source}...{commit}").split()
            refs[ref].update(only_in_frozen=int(left), only_in_ref=int(right))
    return refs


def control_inventory(catalog, settings, baseline):
    """Read only the declaration forms in 0.0.67. Assign F numbers after extracting the names."""
    def block(text, declaration, end):
        values = re.findall("^" + re.escape(declaration) + r"\n(.*?)^" + re.escape(end) + "$",
                            text, re.MULTILINE | re.DOTALL)
        require(len(values) == 1, f"expected one frozen declaration: {declaration}")
        return values[0]

    rating_ids = block(catalog, "pub const PHOTO_RATING_ACTIONS: [&str; 6] = [", "];")
    ratings = re.findall(r'^    "(\w+)",$', rating_ids, re.MULTILINE)
    require(len(ratings) == 6, "expected six frozen rating actions")
    entries = block(catalog, "pub const ACTIONS: &[ActionEntry] = &[", "];")
    actions = []
    for name, index in re.findall(r'^    (?:act\(\s*"(\w+)",|rating\((\d+),)', entries, re.MULTILINE):
        if index:
            require(int(index) < len(ratings), "invalid slot in frozen rating actions")
            name = ratings[int(index)]
        actions.append(name)
    fields = re.findall(r"^    (\w+): [^\n]*=>", block(settings, "settings! {", "}"), re.MULTILINE)
    result = {}
    for kind, names, count in (("actions", actions, 100), ("settings", fields, 98)):
        owners = {}
        for feature, items in baseline[kind].items():
            for name in items:
                require(name not in owners, f"duplicate owner for {kind}: {name}")
                owners[name] = feature
        duplicates = sorted(name for name, n in Counter(names).items() if n > 1)
        require(not duplicates, f"duplicate frozen {kind}: {duplicates}")
        missing, extra = owners.keys() - set(names), set(names) - owners.keys()
        require(len(names) == count and not missing and not extra,
                f"frozen {kind}: {len(names)}/{count}, missing {sorted(missing)}, extra {sorted(extra)}")
        result[kind] = {name: owners[name] for name in names}
    return result


def read_pinned(directory, filename, expected, max_size):
    path = directory / filename
    require(path.name == filename and path.is_file() and not path.is_symlink() and not directory.is_symlink(),
            f"missing or redirected {filename}")
    require(path.stat().st_size <= max_size, f"{filename} exceeds size limit")
    with path.open("rb") as stream:
        data = stream.read(max_size + 1)
    require(len(data) <= max_size and sha256(data).hexdigest() == expected, f"{filename} digest or size mismatch")
    return data


def verify_release(artifacts, player, keys):
    folder = artifacts / "player"
    data = read_pinned(folder, "latest.json", player["manifest_sha256"], 1 << 20)
    signature = read_pinned(folder, "latest.json.sig", player["signature_sha256"], 1024)
    verifier = runpy.run_path(str(ROOT / "scripts/release/sign-latest-manifest.py"))
    require(verifier["verify_manifest_signature"](data, signature, verifier["parse_public_keys"](keys.decode())),
            "invalid update signature or unsupported OpenSSL")
    manifest = parse_evidence_json(data)
    files = manifest["assets"] + manifest["deltas"]
    require(manifest["schema"] == 1 and manifest["tag"] == "v" + manifest["version"] == player["tag"]
            and len(manifest["assets"]) == 6 and len(manifest["deltas"]) == 3
            and len(files) == len(player["downloads"])
            and {r["name"] for r in files} == player["downloads"].keys(), "release scope mismatch")
    verified = []
    for item in files:
        name = item["name"]
        require(Path(name).name == name and item["url"] ==
                f"https://github.com/Alpenl/iris/releases/download/{player['tag']}/{name}"
                and player["downloads"][name] == {"sha256": item["sha256"], "size": item["size"]},
                f"release metadata mismatch for {name}")
        path = folder / name
        require(not path.is_symlink(), f"redirected {name}")
        if path.exists():
            require(path.is_file() and path.stat().st_size == item["size"], f"wrong size for {name}")
            with path.open("rb") as stream:
                require(file_digest(stream, "sha256").hexdigest() == item["sha256"], f"wrong digest for {name}")
            verified.append(name)
    return verified


def archive_manifest(data):
    # No extraction. The outer digest is always checked before inspecting the ZIP.
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        names = archive.namelist()
        require(names.count("plugin.json") == 1 and archive.getinfo("plugin.json").file_size <= 512 << 10,
                "invalid package manifest")
        manifest = parse_evidence_json(archive.read("plugin.json"))
        web = any(name.lower().endswith((".html", ".htm", ".js", ".mjs")) for name in names)
        return manifest, web or "webview" in json.dumps(manifest).lower()


def verify_package(artifacts, entry, pin):
    pid = entry["id"]
    require(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]*", pid) and re.fullmatch(r"v\d+\.\d+\.\d+", pin["tag"]),
            "invalid release identity")
    name = f"{pid}-{pin['tag']}.irisplugin"
    directory = artifacts / pid
    sums = read_pinned(directory, "SHA256SUMS", pin["sums_sha256"], 65536).decode()
    hashes = [m[1] for line in sums.splitlines()
              if (m := re.fullmatch(r"([0-9a-f]{64})\s+\*?" + re.escape(name), line))]
    require(hashes == [pin["sha256"]], f"inconsistent SHA256SUMS for {pid}")
    data = read_pinned(directory, name, pin["sha256"], 64 << 20)
    require(len(data) == pin["size"], f"wrong size for {name}")
    manifest, indicators = archive_manifest(data)
    require(manifest["id"] == pid and "v" + manifest["version"] == pin["tag"]
            and manifest["api_version"] == entry["api_version"]
            and manifest.get("dependencies", []) == entry.get("dependencies", [])
            and sorted(manifest.get("permissions", [])) == sorted(entry.get("permissions_hint", [])),
            f"manifest mismatch for {pid}")
    return {"author": manifest.get("author"), "web_indicators": indicators}


def snapshot(root, artifacts):
    baseline, pins = inputs()
    source, guide, player = baseline["source"], baseline["guide"], pins["player"]
    require((root / ".git").exists() and git(root, "cat-file", "-t", source, optional=True) == b"commit\n",
            f"frozen commit {source} unavailable locally, use a checkout containing its Git objects")

    def read(path):
        return git(root, "cat-file", "blob", f"{source}:{path}")

    def files(path):
        return git(root, "ls-tree", "-r", "--name-only", source, "--", path).decode().splitlines()

    version = tomllib.loads(read("Cargo.toml").decode())["workspace"]["package"]["version"]
    require(version == guide["player"], "unexpected frozen version")
    for crate, expected in guide["crates"].items():
        require(tomllib.loads(read(f"crates/{crate}/Cargo.toml").decode())["package"]["version"] == expected,
                f"unexpected version for {crate}")

    paths = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "scripts/release/sources.lock.json",
             "scripts/release/build-media.py", "scripts/release/media-sdk-prebuilt.lock.json",
             "crates/iris-updater/update-signing.pub", "Resources/Plugins/index.json", "Resources/PluginRollback.json"]
    digests = {path: sha256(read(path)).hexdigest() for path in paths + files("third_party")}
    catalog, settings = (baseline[key].split("#", 1)[0] for key in ("actions_source", "settings_source"))
    controls = control_inventory(read(catalog).decode(), read(settings).decode(), baseline)
    sdk = parse_evidence_json(read("scripts/release/media-sdk-prebuilt.lock.json"))
    require(sdk["sources_lock_sha256"] == digests["scripts/release/sources.lock.json"]
            and sdk["build_media_sha256"] == digests["scripts/release/build-media.py"], "media recipe mismatch")

    bundled = []
    for package in parse_evidence_json(read("Resources/Plugins/index.json"))["packages"]:
        data = read("Resources/Plugins/" + package["file"])
        require(sha256(data).hexdigest() == package["sha256"], "wrong bundled digest")
        manifest, _ = archive_manifest(data)
        require((manifest["id"], manifest["version"]) == (package["id"], package["version"]),
                "wrong bundled identity")
        bundled.append(dict(package, api_version=manifest["api_version"], author=manifest.get("author"),
                            min_iris_version=manifest.get("min_iris_version")))
    require(sorted(r["id"] for r in bundled) == sorted(guide["bundled"]), "missing bundled plugin")

    examples = []
    trees = git(root, "ls-tree", "-d", source + ":examples/plugins").decode().splitlines()
    example_trees = {name: oid for _, _, oid, name in (line.split() for line in trees)}
    digests.update({path: sha256(read(path)).hexdigest() for path in files("examples/plugins/shared")})
    for directory, oid in example_trees.items():
        if directory == "shared":
            continue
        path = f"examples/plugins/{directory}/plugin.json"
        data = read(path)
        m = parse_evidence_json(data)
        kind = "wasm" if m.get("entry") else "workspace" if "workbench" in m else "theme" if "theme" in m else ""
        examples.append(dict(id=m["id"], version=m["version"], api_version=m["api_version"], author=m.get("author"),
                             min_iris_version=m.get("min_iris_version"), kind=kind, tree=oid,
                             path=path, manifest_sha256=sha256(data).hexdigest()))
    require(len({r["id"] for r in examples}) == 21
            and Counter(r["kind"] for r in examples) == {"wasm": 11, "theme": 5, "workspace": 5},
            "incomplete example inventory")

    registry = read("examples/registry.json")
    require(sha256(registry).hexdigest() == pins["registry_sha256"], "registry differs from pinned public revision")
    entries = parse_evidence_json(registry)["entries"]
    require(len(entries) == len(pins["community"]) == 6
            and {r["id"] for r in entries} == pins["community"].keys(), "incomplete community inventory")
    community = []
    for entry in entries:
        pin = pins["community"][entry["id"]]
        row = {k: entry[k] for k in ("id", "github_spec", "min_iris_version", "api_version")}
        row.update(pin, registry_author=entry.get("author"), verified=artifacts is not None)
        if artifacts is not None:
            row.update(verify_package(artifacts, entry, pin))
        community.append(row)
    verified = []
    if artifacts is not None:
        verified = verify_release(artifacts, player, read("crates/iris-updater/update-signing.pub"))
    return {
        "schema": 1,
        "source": {
            "commit": source, "version": version, "sha256": digests,
            "toolchain": tomllib.loads(read("rust-toolchain.toml").decode())["toolchain"]["channel"],
            "media_sdk": sdk["release_tag"], "media_targets": sdk["targets"],
        },
        "local_refs": local_refs(root, source, player["tag"]),
        "upstream": pins["upstream"], "observed_at": pins["observed_at"],
        "registry_commit": pins["registry_commit"], "registry_sha256": pins["registry_sha256"],
        "release": dict(player, signature_verified=True if artifacts is not None else None, verified_files=verified,
                        missing_files=sorted(player["downloads"].keys() - set(verified))),
        "controls": controls, "bundled": bundled, "community": community, "examples": examples,
        "not_verified": ["platform_signatures", "installation", "portable", "profile_isolation", "second_instance",
                         "offline_replay", "behavior_replay", "minimum_host", "enable_disable_pin", "webview_runtime",
                         "author_contact", "migration"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, help="Verify original package bytes and signed update manifest")
    args = parser.parse_args()
    try:
        print(json.dumps(snapshot(ROOT, args.artifacts), sort_keys=True, indent=2))
    except (ValueError, KeyError, zipfile.BadZipFile) as error:
        sys.exit(f"Legacy snapshot failed: {error}")
    except OSError as error:
        sys.exit(f"Legacy snapshot failed: {error.strerror}")


if __name__ == "__main__":
    main()
