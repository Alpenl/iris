"""Install the exact source candidate through the isolated player's own controls.

Only isolated tests and the explicit development exercise create third-party
packages. The UI accepts a test approval only in the generated --dev-profile.
"""
import argparse
import hashlib
import io
import json
from pathlib import Path
import secrets
import tempfile
import time
import tomllib
import zipfile

if __package__:
    from . import probe_batch3_plugins as b3
    from . import probe_profile_uia as profile
else:
    import probe_batch3_plugins as b3
    import probe_profile_uia as profile


def trial_archive(manifest, candidate):
    # The user namespace, author and archive change. Neither the release key
    # nor this self-approval can attest to the official package.
    manifest = dict(manifest, id="trial.directory", author="Fixture")
    with zipfile.ZipFile(io.BytesIO(candidate)) as package:
        script = package.read("plugin.js")
    archive = b3.stored_zip([
        ("plugin.json", json.dumps(manifest, ensure_ascii=False).encode("utf-8")),
        ("plugin.js", script),
    ])
    return manifest, archive


def _development_release(fixture, manifest, candidate):
    manifest, archive = trial_archive(manifest, candidate)
    staging = fixture / "staging"
    staging.mkdir()
    spec = b3.sign_release(
        staging, secrets.token_bytes(32), plugin_id=manifest["id"], version=manifest["version"],
        repository="offline/source-fixture", archive_bytes=archive,
    )
    (staging / spec["release_dir"]).rename(fixture / "release")
    trust = fixture / "trust"
    trust.mkdir()
    host = Path(__file__).resolve().parents[1] / "Cargo.toml"
    version = tomllib.loads(host.read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    now = int(time.time())
    approval = {
        "plugin_id": manifest["id"], "version": manifest["version"], "repository": spec["repository"],
        "public_key": list(bytes.fromhex(spec["public_key_hex"])), "sha256": list(bytes.fromhex(spec["sha256_hex"])),
        "host_version": version, "approved_at": now, "valid_until": now + 300,
    }
    with (trust / "approval.json").open("x", encoding="utf-8") as stream:
        json.dump(approval, stream)
    return manifest, archive


def launch(binary, root, env, clip, *, candidate, development, initialize):
    """Return player arguments and UIA-only metadata. The caller pins the archive."""
    manifest, original = candidate
    if development:
        expected_media = root / "media"
        expected_clip = expected_media / "clip.y4m"
        if clip != expected_clip:
            raise ValueError("development source fixture requires clip at <root>/media/clip.y4m")
        if expected_media.is_symlink() or not expected_media.is_dir():
            raise ValueError("development source fixture requires a regular <root>/media directory")
        entries = list(expected_media.iterdir())
        if entries != [expected_clip] or expected_clip.is_symlink() or not expected_clip.is_file():
            raise ValueError("development source fixture requires <root>/media to contain only clip.y4m")
        fixture = root / ("iris-next-restart-" + secrets.token_hex(16))
        initial = profile._inspect(binary, root, env, fixture, "init")
        if initial["library"] or initial["progress"]:
            raise RuntimeError("source fixture was not empty")
        manifest, archive = _development_release(fixture, manifest, original)
        arguments = [binary, "--dev-profile", fixture, clip]
        mode = "devtools-third-party"
    else:
        selected = root / "profile"
        selected.mkdir(mode=0o700)
        initialize(binary, selected, env=env, cwd=root)
        archive = original
        package = root / f"{manifest['id']}-v{manifest['version']}.irisplugin"
        with package.open("xb") as stream:
            stream.write(archive)
        arguments = [binary, "--profile-dir", selected, clip, package]
        mode = "ordinary"
    identity = f"{manifest['id']} {manifest['version']}"
    sha = hashlib.sha256(archive).hexdigest()
    metadata = {
        "IRIS_SOURCE_MODE": mode,
        "IRIS_SOURCE_ID": manifest["id"],
        "IRIS_SOURCE_IDENTITY": identity,
        "IRIS_SOURCE_HASH": " ".join(sha[i:i + 16] for i in range(0, len(sha), 16)),
        "IRIS_SOURCE_NAME": f"{manifest['source_provider']['label']} · {identity}",
        "IRIS_SOURCE_COMMAND": manifest["commands"][0]["title"],
    }
    return arguments, metadata, {
        "source_installation": mode, "source_identity": identity, "installed_sha256": sha,
        "candidate_sha256": hashlib.sha256(original).hexdigest(),
    }


# Both probes use probe_windows_uia's PID, foreground and handle checks.
INSTALL = r"""
    function Install-Source {
        function Button($id, $name) {
            $item = Wait-Iris $id {
                $node = Find-IrisNode $id
                if ($node -and $node.Current.Name -ceq $name) { $node }
            }
            Invoke-IrisButton $item
        }
        if ($env:IRIS_SOURCE_MODE -ceq 'devtools-third-party') {
            Invoke-IrisButton (Get-IrisFocus 'open-palette' '命令面板' $true)
            $page = Get-ProfileDialog '命令面板'
            Invoke-IrisButton (Get-ProfileResult $page '插件中心' 'palette-plugins' '插件中心')
            Button 'plugins-install-review' '核验本测试资料的离线包和独立公钥'
            $title = '审核离线测试包'
            $done = '已安装测试包，未启用或授权。'
        } elseif ($env:IRIS_SOURCE_MODE -ceq 'ordinary') {
            Button 'input-next' '下一项'
            Button 'input-play' '核验插件包'
            $title = '核对离线安装'
            $done = '已安装到本资料，未启用或授权。'
        } else { throw 'missing source scope' }
        $summary = Wait-Iris 'source-package-review' {
            $problem = Find-IrisNode 'plugins-message'
            if ($problem -and $problem.Current.Name.StartsWith('没有匹配的签名审批。')) {
                $script:stage = 'source-distribution-approval-missing'
                throw 'release approval unavailable'
            }
            Find-IrisNode 'plugins-install-summary'
        }
        if (!$summary.Current.Name.Contains((' · ' + $env:IRIS_SOURCE_IDENTITY + ' · ')) -or
            !$summary.Current.Name.Contains(('包 SHA-256 · ' + $env:IRIS_SOURCE_HASH))) {
            throw 'source release changed'
        }
        Button 'plugins-install-confirm' ($title + '，仅安装，不授权')
        $null = Wait-Iris 'source-installed-inactive' {
            $message = Find-IrisNode 'plugins-message'
            $row = Find-IrisNode ('plugins-row-' + $env:IRIS_SOURCE_ID)
            $message -and $message.Current.Name.StartsWith($done) -and $row -and
                $row.Current.Name -ceq ($env:IRIS_SOURCE_ID + '，未启用')
        }
        Button 'plugins-close' '关闭插件中心'
    }
"""


def prefix():
    base = profile.base.UIA
    return (
        base[:base.index("    function Test-IrisStatus(")]
        + base[base.index("    function Pause-IrisTrack("):base.index("    function Get-IrisReturn(")]
        + profile.PROFILE[profile.PROFILE.index("    function Get-ProfileDialog("):
                          profile.PROFILE.index("    function Get-ProfileReturn(")]
        + INSTALL
    )


def verify_test_installation(binary, package):
    if __package__:
        from . import probe_batch4_webdav_v02 as webdav
    else:
        import probe_batch4_webdav_v02 as webdav

    candidate = webdav.checked_webdav_candidate(package)
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-test-source-") as temp:
        root = Path(temp).resolve()
        manifest, archive = _development_release(root, *candidate)
        digest = hashlib.sha256(archive).hexdigest()
        env = webdav.isolated_env_with_mpv(
            root, extra={"IRIS_SOURCE_FIXTURE": str(root), "IRIS_SOURCE_SHA256": digest}
        )
        b3.run_exact_rust_test(
            binary,
            "ui::plugins::offline::installation::tests::signed_source_fixture_installs_disabled_and_requires_fresh_approval",
            env, root,
        )
    return {
        "source_installation": "devtools-third-party",
        "source_identity": manifest["id"] + " " + manifest["version"],
        "installed_sha256": digest,
        "candidate_sha256": hashlib.sha256(candidate[1]).hexdigest(),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--desktop-test", type=Path, required=True, help="devtools iris test executable")
    parser.add_argument("--webdav-package", type=Path, required=True)
    options = parser.parse_args()
    print(json.dumps(verify_test_installation(options.desktop_test, options.webdav_package), sort_keys=True))
