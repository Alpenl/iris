"""Local Next staging identities. Never resolve the modelled OS roots on the build host."""
from hashlib import sha256
import json
from pathlib import Path, PurePosixPath
import plistlib
from string import Template

CHANNELS = {"stable": "Iris Next", "preview": "Iris Next Preview", "dev": "Iris Next Dev"}
FORMS = {
    "windows-x86_64": ("windows-setup", "windows-zip"),
    "macos-arm64": ("macos-app",),
    "macos-x86_64": ("macos-app",),
    "linux-x86_64": ("linux-appimage", "linux-extracted"),
}
RESOURCES = Path(__file__).resolve().parents[2] / "Resources"


def encode(data):
    return (json.dumps(data, ensure_ascii=False, sort_keys=True, indent=2, allow_nan=False) + "\n").encode()


def identity(target, install_type, channel):
    """Candidate identifiers only. No host, public key or install authority is implied."""
    if not all(isinstance(v, str) for v in (target, install_type, channel)):
        raise ValueError("expected string identity names")
    if channel not in CHANNELS or install_type not in FORMS.get(target, ()):
        raise ValueError("unsupported channel or target and installation type")
    name = CHANNELS[channel]
    platform, arch = target.split("-")
    app_id = f"io.github.alpenl.iris-next.{channel}"
    if platform == "windows":
        root = name
        executable = "iris.exe"
        compliance = "compliance"
        base = "LOCALAPPDATA/Programs/" if install_type == "windows-setup" else "EXTRACT/"
        install = base + root
        profile = "APPDATA/" + name
        registration = f"Iris.Next.{channel}.Media"
    elif platform == "macos":
        root = name + ".app"
        executable = "Contents/MacOS/iris"
        compliance = "Contents/Resources/compliance"
        install = "Applications/" + root
        profile = "HOME/Library/Application Support/" + name
        registration = app_id
    else:
        root = name + ".AppDir"
        executable = "usr/bin/iris"
        compliance = "usr/share/iris/compliance"
        install = ("APPIMAGE_DIR/" + name + ".AppImage" if install_type == "linux-appimage"
                   else "EXTRACT/" + root)
        profile = "XDG_CONFIG_HOME/" + app_id
        registration = app_id + ".desktop"
    return {
        "app_id": app_id, "channel": channel, "platform": platform, "arch": arch,
        "install_type": install_type, "name": name, "root": root,
        "executable": executable, "compliance": compliance, "install": install,
        "profile": profile, "portable_profile": f"BESIDE/iris-next-{channel}-data",
        "portable_default": False, "portable_unwritable": "stop",
        "credential_prefix": app_id + ".vault:", "instance_lock": f".iris-next-{channel}.lock",
        "ipc": app_id + ".player", "plugin_activation": f"PROFILE/{app_id}/activations",
        "registration": registration, "update_namespace": app_id + ".updates",
        "system_integration": {"associations": False, "thumbnails": False, "login": False},
        "update_owner": "manual" if install_type == "linux-extracted" else "unbound",
        "auto_update": False, "manifest_url": None, "trusted_origin": None, "signing_identity": None,
        "legacy_notice": False, "replace_legacy": False,
        "migration": "explicit-separate-copy",
        "inherit_credentials": False, "inherit_permissions": False,
        "uninstall": "owned-program-files-only",
    }


def locations(item, portable):
    """Relative rehearsal paths only. The OS prefixes are literal directories."""
    storage = item["portable_profile" if portable else "profile"]
    installation = f"{storage}/installations/{item['install_type']}"
    return {
        "programs": installation + "/programs",
        "staging": installation + "/staging",
        "control": installation + "/control",
        "profiles": storage + "/profiles",
        "revocations": storage + "/security/revocations",
        "activations": item["plugin_activation"].replace("PROFILE/", storage + "/"),
    }


def artifact_stem(build):
    item = build["identity"]
    return (f"Iris-Next-{item['channel']}-{build['version']}-b{build['build']}-"
            f"{item['platform']}-{item['arch']}")


def generated(build, digest, read_resource):
    """Produce both the embedded policy and platform inputs, prior to native signing."""
    item = build["identity"]
    platform, name, app_id = item["platform"], item["name"], item["app_id"]
    binding = {k: v for k, v in build.items() if k != "files"}
    binding.update(input_sha256=digest, stage="offline-unsigned", release_eligible=False)
    files = {item["compliance"] + "/next-install.json": (encode(binding), False)}
    extras = {}

    def template(name):
        data = read_resource(RESOURCES / "NextInstall" / name)
        return Template(data.decode().replace("\r\n", "\n"))

    if platform == "macos":
        files["Contents/Resources/AppIcon.icns"] = (read_resource(RESOURCES / "AppIcon.icns"), False)
        info = {
            "CFBundleExecutable": "iris", "CFBundleIdentifier": app_id,
            "CFBundleName": name, "CFBundleDisplayName": name, "CFBundlePackageType": "APPL",
            "CFBundleIconFile": "AppIcon", "NSHighResolutionCapable": True,
            "CFBundleShortVersionString": build["version"], "CFBundleVersion": str(build["build"]),
        }
        files["Contents/Info.plist"] = (plistlib.dumps(info), False)
    elif platform == "linux":
        icon = read_resource(RESOURCES / "AppIcon.svg")
        files[app_id + ".svg"] = (icon, False)
        files[".DirIcon"] = (icon, False)
        files["AppRun"] = (read_resource(RESOURCES / "NextInstall/AppRun.in").replace(b"\r\n", b"\n"), True)
        desktop = template("desktop.in").substitute(name=name, app_id=app_id)
        files[item["registration"]] = (desktop.encode(), False)
    elif item["install_type"] == "windows-setup":
        # No wildcard can silently package an unverified file added later.
        lines = []
        for path in sorted(build["files"].keys() | files.keys()):
            parent = PurePosixPath(path).parent
            subdir = "" if str(parent) == "." else "\\" + str(parent).replace("/", "\\")
            source = ("payload/" + name + "/" + path).replace("/", "\\")
            lines.append(f'Source: "{source}"; DestDir: "{{app}}{subdir}"')
        iss = template("windows.iss.in").substitute(
            name=name, app_id=app_id, stem=artifact_stem(build), version=build["version"],
            files="\n".join(lines))
        extras["windows.iss"] = b"\xef\xbb\xbf" + iss.replace("\n", "\r\n").encode()
    return files, extras


def record(data, executable=False):
    return {"size": len(data), "sha256": sha256(data).hexdigest(), "executable": executable}
