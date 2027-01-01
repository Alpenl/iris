"""Local Next staging identities. Never resolve the modelled OS roots on the build host."""
from hashlib import sha256
import json
from pathlib import Path, PurePosixPath
import plistlib
import struct
from string import Template

CHANNELS = {"stable": "Iris Next", "preview": "Iris Next Preview", "dev": "Iris Next Dev"}
FORMS = {
    "windows-x86_64": ("windows-setup", "windows-zip"),
    "macos-arm64": ("macos-app",),
    "macos-x86_64": ("macos-app",),
    "linux-x86_64": ("linux-appimage", "linux-extracted"),
}
RESOURCES = Path(__file__).resolve().parents[2] / "Resources"

# Shared with package.windows_dependencies. External runtimes must come from
# the checked inventory, never the working directory or the builder's PATH.
WINDOWS_SYSTEM = frozenset("""
    advapi32 avrt bcrypt cabinet cfgmgr32 comctl32 comdlg32 crypt32 cryptbase cryptnet d2d1 d3d11 d3d12
    d3dcompiler_47 dcomp dbghelp dnsapi dwrite dwmapi dxgi dxva2 gdi32 hid imm32 iphlpapi kernel32 kernelbase
    mf mfplat mfreadwrite mfuuid mmdevapi mpr msimg32 msvcrt ncrypt netapi32 normaliz ntdll ole32 oleacc
    oleaut32 opengl32 powrprof propsys psapi rpcrt4 secur32 setupapi shell32 shcore shlwapi synchronization
    ucrtbase user32 userenv usp10 uxtheme version windowscodecs winhttp wininet winmm winscard winspool
    wintrust ws2_32 wtsapi32 bcryptprimitives combase icuuc mscms uiautomationcore ktmw32
""".split())


def windows_system_library(key):
    return key.removesuffix(".dll") in WINDOWS_SYSTEM or key.startswith(("api-ms-win-", "ext-ms-win-"))


def windows_imports(source, label):
    """Read PE32+ direct and delay imports from file-backed ranges on one open handle."""
    size = source.seek(0, 2)

    def malformed():
        raise RuntimeError(f"Malformed Windows x64 PE: {label}")

    def fields(offset, fmt):
        length = struct.calcsize(fmt)
        if offset + length > size:
            malformed()
        source.seek(offset)
        data = source.read(length)
        if len(data) != length:
            malformed()
        return struct.unpack(fmt, data)

    magic, pe = fields(0, "<2s58xI")
    ident, machine, count, optional_size = fields(pe, "<4sHH12xH")
    optional = pe + 24
    table = optional + optional_size
    if (magic != b"MZ" or ident != b"PE\0\0" or machine != 0x8664 or optional_size < 112
            or table + count * 40 > size):
        malformed()
    kind, directories = fields(optional, "<H106xI")
    if kind != 0x20b or directories > (optional_size - 112) // 8:
        malformed()
    sections = [fields(table + i * 40 + 8, "<IIII") for i in range(count)]

    def file_span(rva, length):
        for virtual_size, address, raw_size, offset in sections:
            delta = rva - address
            if 0 <= delta < max(virtual_size, raw_size):
                limit = min(offset + raw_size, size)
                start = offset + delta
                if not offset or start + length > limit:
                    malformed()
                return start, limit
        malformed()

    names = []
    for index, width in ((1, 20), (13, 32)):
        if index >= directories:
            continue
        rva, length = fields(optional + 112 + index * 8, "<II")
        if not rva and not length:
            continue
        if not rva or length < width:
            malformed()
        start, _ = file_span(rva, length)
        for pos in range(start, start + length - width + 1, width):
            values = fields(pos, "<" + "I" * (width // 4))
            if not any(values):
                break
            if index == 13 and not values[0] & 1:
                raise RuntimeError("Unsupported VA-based delay import")
            name_start, end = file_span(values[3] if index == 1 else values[1], 1)
            source.seek(name_start)
            name, nul, _ = source.read(min(256, end - name_start)).partition(b"\0")
            if not name or not nul or not name.isascii():
                malformed()
            names.append(name.decode("ascii"))
        else:
            malformed()
    return names


# Suggestions only. Do not claim a whole media class, a plugin package, or
# a URL scheme. Each type has to work with the normal desktop open handler.
OPEN_WITH = {
    "mp4": ("video/mp4", "public.mpeg-4"),
    "m4v": ("video/x-m4v", "com.apple.m4v-video"),
    "mov": ("video/quicktime", "com.apple.quicktime-movie"),
    "mkv": ("video/x-matroska", "org.matroska.mkv"),
    "webm": ("video/webm", "org.webmproject.webm"),
    "mp3": ("audio/mpeg", "public.mp3"),
    "wav": ("audio/x-wav", "com.microsoft.waveform-audio"),
    "jpg": ("image/jpeg", "public.jpeg"),
    "jpeg": ("image/jpeg", "public.jpeg"),
    "png": ("image/png", "public.png"),
    "gif": ("image/gif", "com.compuserve.gif"),
}


def encode(data):
    return (json.dumps(data, ensure_ascii=False, sort_keys=True, indent=2, allow_nan=False) + "\n").encode()


def identity(target, install_type, channel, *, open_with=()):
    """Candidate identifiers only. No host, public key or install authority is implied."""
    if not all(isinstance(v, str) for v in (target, install_type, channel)):
        raise ValueError("expected string identity names")
    if channel not in CHANNELS or install_type not in FORMS.get(target, ()):
        raise ValueError("unsupported channel or target and installation type")
    if (not isinstance(open_with, (list, tuple))
            or not all(isinstance(ext, str) and ext in OPEN_WITH for ext in open_with)
            or len(open_with) != len(set(open_with)) or (open_with and install_type == "windows-zip")):
        raise ValueError("unsupported or repeated Open With type for this installation")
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
        **({"open_with": sorted(open_with)} if open_with else {}),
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


def pdf_paths(item):
    """Match apps/desktop/src/platform/pdf/host.rs, including the macOS resource seal."""
    directory = PurePosixPath(item["executable"]).parent
    suffix = ".exe" if item["platform"] == "windows" else ""
    resources = PurePosixPath("Contents/Resources") if item["platform"] == "macos" else directory
    return (directory / ("iris-pdf-worker" + suffix)).as_posix(), (resources / "iris-pdf-worker.sha256").as_posix()


def desktop_entry(item, read_resource, folder=None, *, expected=None):
    """The AppDir entry is packaging metadata. A desktop copy needs an absolute command."""
    command, icon = "AppRun", item["app_id"]
    types = sorted({OPEN_WITH[ext][0] for ext in item.get("open_with", [])})
    mime = "MimeType=" + ";".join(types) + ";\n" if types else ""
    template = Template(read_resource(RESOURCES / "NextInstall/desktop.in").decode().replace("\r\n", "\n"))
    packaged = template.substitute(name=item["name"], command=command, icon=icon, mime=mime).encode()
    if folder is None:
        return packaged
    if expected is not None and record(packaged) != expected:
        raise ValueError("desktop template changed after assembly")
    path = folder.as_posix()
    if not path.startswith("/") or "=" in path or any(ord(c) < 32 or ord(c) == 127 for c in path):
        raise ValueError("expected an absolute local Linux application directory")
    # Desktop Entry unescapes strings before interpreting Exec quotes and
    # field codes. Only the final %F denotes files, never part of a path.
    quoted = "".join("\\" + c if c in '\\"$`' else c for c in path)
    command = '"' + quoted.replace("\\", "\\\\").replace("%", "%%") + '/AppRun"'
    icon = path.replace("\\", "\\\\") + "/" + icon + ".svg"
    return template.substitute(name=item["name"], command=command, icon=icon, mime=mime).encode()


def _installer(build, digest, files, read_resource):
    item = build["identity"]
    name, prog_id = item["name"], item["registration"]
    raw = read_resource(RESOURCES / "NextInstall/windows.iss.in").decode().replace("\r\n", "\n")
    setup, _, optional = raw.partition("; Optional Open With\n")
    if not optional:
        raise ValueError("missing installer registration and cleanup template")
    lines, hashes = [], []
    # Keep file enumeration and uninstall checks on the same pinned inventory.
    for path, entry in sorted(files.items()):
        parent = PurePosixPath(path).parent
        subdir = "" if str(parent) == "." else "\\" + str(parent).replace("/", "\\")
        relative = path.replace("/", "\\")
        lines.append(f'Source: "payload\\{name}\\{relative}"; DestDir: "{{app}}{subdir}"')
        hashes.append(f"  if not InstalledFileMatches('{relative}', '{entry['sha256']}') then Exit;")
    changes = registration = code = conflicts = ""
    if types := item.get("open_with"):
        changes = "ChangesAssociations=yes"
        tasks = [f'Name: "openwith{ext}"; Description: "Offer {name} in Open With for .{ext}"; Flags: unchecked'
                 for ext in types]
        entries = []

        def value(key, label, data, task):
            escaped = data.replace('"', '""')
            entries.append(f'Root: HKCU; Subkey: "Software\\Classes\\{key}"; ValueType: string; '
                           f'ValueName: "{label}"; ValueData: "{escaped}"; Flags: createvalueifdoesntexist; Tasks: {task}')

        selected = " or ".join("openwith" + ext for ext in types)
        value(prog_id, "", name + " media", selected)
        value(prog_id, "Owner", digest, selected)
        value(prog_id + r"\shell\open\command", "", r'"{app}\iris.exe" -- "%1"', selected)
        for ext in types:
            value(prog_id, "." + ext, digest, "openwith" + ext)
            value(f".{ext}\\OpenWithProgids", prog_id, "", "openwith" + ext)
        registration = "\n".join(["[Tasks]", *tasks, "", "[Registry]", *entries])
        code = Template(optional).substitute(name=name, prog_id=prog_id, digest=digest,
                                             remove_types="\n".join(f"  RemoveOffer('.{ext}');" for ext in types))
        # The single ProgID would activate stale references even for an
        # unchecked extension. Also reject a leftover identical owner token
        # before a new uninstaller could mistake it for this installation.
        chosen = " or ".join(f"WizardIsTaskSelected('openwith{ext}')" for ext in types)
        stale = " or ".join(f"OfferConflict('{ext}')" for ext in sorted(OPEN_WITH))
        conflicts = (f"  if Matches(MediaKey, 'Owner', Owner) or (({chosen}) and\n"
                     f"     (RegKeyExists(HKCR, MediaId) or {stale})) then\n"
                     "    Result := 'Open With registration already exists.';")
    text = Template(setup).substitute(
        name=name, app_id=item["app_id"], stem=artifact_stem(build), version=build["version"],
        files="\n".join(lines), hashes="\n".join(hashes), changes=changes, registration=registration,
        open_with_code=code, conflicts=conflicts)
    return text.replace("\n", "\r\n").encode("utf-8-sig")


def generated(build, digest, read_resource):
    """Produce both the embedded policy and platform inputs, prior to native signing."""
    item = build["identity"]
    platform, name, app_id = item["platform"], item["name"], item["app_id"]
    binding = {k: v for k, v in build.items() if k != "files"}
    binding.update(input_sha256=digest, stage="offline-unsigned", release_eligible=False)
    files = {item["compliance"] + "/next-install.json": (encode(binding), False)}
    extras = {}

    if platform == "macos":
        files["Contents/Resources/AppIcon.icns"] = (read_resource(RESOURCES / "AppIcon.icns"), False)
        info = {
            "CFBundleExecutable": "iris", "CFBundleIdentifier": app_id,
            "CFBundleName": name, "CFBundleDisplayName": name, "CFBundlePackageType": "APPL",
            "CFBundleIconFile": "AppIcon", "NSHighResolutionCapable": True,
            "CFBundleShortVersionString": build["version"], "CFBundleVersion": str(build["build"]),
        }
        if types := item.get("open_with"):
            info["CFBundleDocumentTypes"] = [{
                "CFBundleTypeName": name + " media", "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate",
                "LSItemContentTypes": sorted({OPEN_WITH[ext][1] for ext in types}),
            }]
            imports = [{"UTTypeIdentifier": OPEN_WITH[ext][1], "UTTypeConformsTo": ["public.movie"],
                        "UTTypeTagSpecification": {"public.filename-extension": [ext]}}
                       for ext in types if ext in ("mkv", "webm")]
            if imports:
                info["UTImportedTypeDeclarations"] = imports
        files["Contents/Info.plist"] = (plistlib.dumps(info), False)
    elif platform == "linux":
        icon = read_resource(RESOURCES / "AppIcon.svg")
        files[app_id + ".svg"] = (icon, False)
        files[".DirIcon"] = (icon, False)
        files["AppRun"] = (read_resource(RESOURCES / "NextInstall/AppRun.in").replace(b"\r\n", b"\n"), True)
        files[item["registration"]] = (desktop_entry(item, read_resource), False)
    elif item["install_type"] == "windows-setup":
        records = build["files"] | {path: record(*part) for path, part in files.items()}
        extras["windows.iss"] = _installer(build, digest, records, read_resource)
    return files, extras


def record(data, executable=False):
    return {"size": len(data), "sha256": sha256(data).hexdigest(), "executable": executable}
