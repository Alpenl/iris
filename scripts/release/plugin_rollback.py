"""Reproduce official recovery pins from the stable plugin contract's release tags."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import runpy
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[2]
INDEX = ROOT / "Resources/PluginRollback.json"
IDS = ("iris.guides", "iris.webdav")
# First Iris distribution shipping the frozen wire contract (API 0.0.3).
FIRST = 43
compatible_api = runpy.run_path(str(ROOT / "scripts/iris-plugin.py"))["compatible_api"]


def tagged_file(tag, name):
    return subprocess.check_output(
        ["git", "show", f"refs/tags/{tag}:Resources/Plugins/{name}"], cwd=ROOT
    )


def verify_archive(entry, data):
    if hashlib.sha256(data).hexdigest() != entry["sha256"]:
        raise ValueError("official archive digest mismatch")
    content = hashlib.sha256()
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        names = sorted(archive.namelist())
        if names != ["plugin.json", "plugin.wasm"]:
            raise ValueError("unexpected official archive entries")
        for name in names:
            for part in (name.encode("ascii"), archive.read(name)):
                content.update(len(part).to_bytes(8, "little"))
                content.update(part)
        manifest = json.loads(archive.read("plugin.json"))
    if content.hexdigest() != entry["content_sha256"]:
        raise ValueError("official content digest mismatch")
    if not compatible_api(manifest.get("api_version")):
        raise ValueError("incompatible official plugin API")
    if (manifest["id"] != entry["id"] or manifest["version"] != entry["version"]
            or manifest["protocol"] != 2 or manifest["abi"] != 2):
        raise ValueError("official manifest identity mismatch")


def historical_tags(version, changelog, published=None):
    """Never turn an absent local Git reference into a skipped release."""
    match = re.fullmatch(r"0\.0\.([1-9]\d*)", version)
    if not match or int(match[1]) <= FIRST:
        raise ValueError("expected the next Iris release version")
    limit = int(match[1])

    def prior(tags):
        selected = [tag for tag in tags if re.fullmatch(r"v0\.0\.[1-9]\d*", tag)
                    and FIRST <= int(tag[5:]) < limit]
        if f"v0.0.{FIRST}" not in selected or len(selected) != len(set(selected)):
            raise ValueError("missing first release or duplicate release history")
        return set(selected)

    tags = prior(re.findall(r"^## \[(v0\.0\.\d+)\](?:\s|$)", changelog, re.MULTILINE))
    if published is not None and tags != prior(published):
        raise ValueError("published history differs from the changelog")
    return sorted(tags, key=lambda tag: int(tag[5:]))


def build_index(version, read=tagged_file, current=ROOT / "Resources/Plugins", *, published=None):
    tags = historical_tags(version, (ROOT / "CHANGELOG.md").read_text(encoding="utf-8"), published)
    pins = {}
    def add_distribution(tag, load, *, historical):
        index = json.loads(load("index.json"))
        if index["schema"] != 1 or sorted(p["id"] for p in index["packages"]) != list(IDS):
            raise ValueError(f"invalid official index in {tag}")
        for item in index["packages"]:
            pid = item["id"]
            if set(item) != {"file", "version", "id", "sha256", "content_sha256"}:
                raise ValueError(f"unexpected official pin fields in {tag}")
            if item["file"] != f"{pid}.irisplugin":
                raise ValueError(f"invalid official filename in {tag}")
            verify_archive(item, load(item["file"]))
            key = pid, item["content_sha256"]
            if key in pins and pins[key] != item:
                raise ValueError(f"ambiguous recovery archive for {pid} in {tag}")
            if historical:
                pins[key] = item

    for tag in tags:
        add_distribution(tag, lambda name, tag=tag: read(tag, name), historical=True)
    # The candidate must not collide with an immutable installed object. Its
    # own bytes only become recovery pins after it has shipped.
    add_distribution(version, lambda name: (current / name).read_bytes(), historical=False)
    return (json.dumps({"schema": 1, "packages": [pins[k] for k in sorted(pins)]}, indent=2) + "\n").encode()


def check_index(expected, path=INDEX):
    if path.read_bytes() != expected:
        raise ValueError("official recovery index differs from tagged distributions, regenerate with --write")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True, help="Iris version being prepared, excluding its own tag")
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--published-tags", type=Path, help="One stable published release tag per line")
    args = parser.parse_args()
    published = args.published_tags.read_text(encoding="utf-8").splitlines() if args.published_tags else None
    expected = build_index(args.version, published=published)
    if args.write:
        INDEX.write_bytes(expected)
    check_index(expected)
