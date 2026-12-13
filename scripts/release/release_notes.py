"""Print release notes shared by GitHub Releases and the signed update manifest."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re

if __package__:
    from .package_manifest import AD_HOC_SIGNING, CONTINUITY_SIGNING, MACOS_RUST_TARGETS
else:
    from package_manifest import AD_HOC_SIGNING, CONTINUITY_SIGNING, MACOS_RUST_TARGETS


def changes_for_version(changelog: str, version: str) -> str:
    heading = f"[v{version}]"
    matches = []
    for section in re.split(r"(?m)^##[ \t]+", changelog)[1:]:
        title, _, body = section.partition("\n")
        if title.strip() == heading or title.startswith(heading + " "):
            matches.append(re.sub(r"(?m)^---\s*\Z", "", body).strip())
    if len(matches) != 1 or not matches[0]:
        raise ValueError(f"Expected one nonempty {heading} section in CHANGELOG.md")
    return matches[0]


def macos_local_note(version: str, downloads: Path, expected_sha256: str) -> str:
    """Check both architectures against the release pin and the already verified SHA256SUMS."""
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Invalid macOS release version")
    if expected_sha256 and not re.fullmatch(r"[0-9a-fA-F]{64}", expected_sha256):
        raise ValueError("Invalid macOS signing certificate fingerprint")
    fingerprint = expected_sha256.lower() or None
    signing = CONTINUITY_SIGNING if fingerprint else AD_HOC_SIGNING
    for target, rust_target in MACOS_RUST_TARGETS.items():
        stem = f"Iris-{version}-{target}"
        folder = downloads / f"{stem}-local"
        sums = {}
        for line in (folder / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
            digest, name = line.split("  ", 1)
            if name in sums or not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise ValueError(f"Invalid SHA256SUMS for {target}")
            sums[name] = digest
        for ext in ("dmg", "zip"):
            binary = f"{stem}.{ext}"
            path = folder / f"{binary}.build-manifest.json"
            raw = path.read_bytes()
            if hashlib.sha256(raw).hexdigest() != sums.get(path.name):
                raise ValueError(f"macOS manifest digest mismatch for {binary}")
            info = json.loads(raw)
            if (info.get("target"), info.get("version"), info.get("mode")) != (rust_target, version, "local"):
                raise ValueError(f"Unexpected macOS build manifest for {binary}")
            if (binary not in sums or not (folder / binary).is_file()
                    or info.get("binary_sha256") != sums[binary]):
                raise ValueError(f"macOS binary digest mismatch for {binary}")
            if (info.get("signing") != signing or info.get("signing_certificate_sha256") != fingerprint
                    or info.get("notarization") != "not-requested"):
                raise ValueError(f"Unexpected macOS signing identity for {binary}")

    if fingerprint:
        note = ("本版 Iris.app 使用固定自签证书。首次升级后访问钥匙串时，确认请求来自可信的 Iris 后可选择“始终允许”。"
                "后续沿用同一证书的更新通常无需再次授权。")
    else:
        note = "本版 Iris.app 使用临时签名，更新后 macOS 可能再次询问钥匙串访问权限。"
    return (f"> {note}\n> 本版未使用 Apple Developer ID 签名或公证，首次打开请参阅"
            "[安装 Iris](https://iris-plugins.github.io/iris-website/guide/install/#首次打开)。")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", help="Workspace version without the v prefix")
    parser.add_argument("--macos-local-note", type=Path, metavar="DOWNLOADS",
                        help="Print the local macOS signing note instead of the changelog")
    args = parser.parse_args()
    if args.macos_local_note:
        print(macos_local_note(args.version, args.macos_local_note, os.environ.get("IRIS_MAC_CONTINUITY_SHA256", "")))
    else:
        changelog = Path(__file__).resolve().parents[2] / "CHANGELOG.md"
        print(changes_for_version(changelog.read_text(encoding="utf-8"), args.version))
