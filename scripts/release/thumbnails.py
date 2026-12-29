"""Build the two native Shell entry points from the same FFmpeg decoder."""
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile

SOURCE = Path(__file__).resolve().parents[2] / "apps/desktop/native/thumbnails"
SERVER = "IrisThumbnail.dll"
CONTROL = "iris-thumbnails.exe"
EXTENSION = "IrisThumbnails.appex"
IDENTIFIER = "io.github.alpenl.iris.thumbnails"
CLASS_ID = "02d89688-26d9-45c3-8668-01a46bab6234"
FORMATS = ("mp4", "m4v", "mov", "mkv", "webm")
IMPORTED_TYPES = {"mkv": "org.matroska.mkv", "webm": "org.webmproject.webm"}
CONTENT_TYPES = ("public.mpeg-4", "com.apple.m4v-video", "com.apple.quicktime-movie",
                 *IMPORTED_TYPES.values(), "org.matroska.video")


def windows(prefix, dest, env, *, clsid=CLASS_ID, formats=FORMATS, check_source=None):
    vswhere = Path(env["PROGRAMFILES(X86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    vs = subprocess.check_output([vswhere, "-latest", "-products", "*", "-requires",
                                  "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                                  "-property", "installationPath", "-utf8"], encoding="utf-8", env=env).strip()
    if not vs:
        raise RuntimeError("MSVC x64 tools not found")
    with tempfile.TemporaryDirectory(dir=dest) as tmp:
        work = Path(tmp)
        install_key = "Iris" if clsid == CLASS_ID else f"IrisTest-{clsid}"
        exts = ", ".join(f'L".{ext}"' for ext in formats)
        (work / "thumbnail_config.hpp").write_text(
            f'#define IRIS_THUMBNAIL_CLSID "{clsid}"\n'
            f'inline constexpr wchar_t installKey[] = L"Software\\\\{install_key}";\n'
            f'inline constexpr const wchar_t* extensions[] = {{{exts}}};\n', encoding="ascii")
        (work / "thumbnail.def").write_text(
            "EXPORTS\n DllGetClassObject PRIVATE\n DllCanUnloadNow PRIVATE\n", encoding="ascii")
        opts = "cl /nologo /O2 /W4 /WX /EHsc /std:c++17 /MT /DUNICODE /D_UNICODE /I. /guard:cf"
        commands = [
            'call "%VSROOT%\\VC\\Auxiliary\\Build\\vcvars64.bat" >nul',
            f'{opts} /LD /external:I"%INC%" /external:W0 "%SRC%\\windows.cpp" /Fe:{SERVER} '
            '/link /guard:cf /DEF:thumbnail.def /WX gdi32.lib advapi32.lib ole32.lib runtimeobject.lib uuid.lib',
            f'{opts} "%SRC%\\control.cpp" /Fe:{CONTROL} /link /guard:cf /WX '
            'advapi32.lib ktmw32.lib shell32.lib ole32.lib uuid.lib',
        ]
        binaries = [SERVER, CONTROL]
        if check_source:
            commands.append(f'{opts} "%TEST%" /link gdi32.lib ole32.lib shlwapi.lib shell32.lib uuid.lib')
            binaries.append("check.exe")
        (work / "build.cmd").write_text("@echo off\n" + "".join(s + " || exit /b 1\n" for s in commands),
                                         encoding="ascii")
        # Release builds disable implicit current-directory lookup via
        # NoDefaultCurrentDirectoryInExePath. Run only the batch file we just wrote.
        subprocess.run(["cmd.exe", "/d", "/c", r".\build.cmd"], cwd=work, check=True,
                       env=dict(env, VSROOT=vs, SRC=str(SOURCE), INC=str(prefix / "include"), TEST=str(check_source)))
        for name in binaries:
            shutil.copy2(work / name, dest / name)


def macos(prefix, dest, arch, version, env, *, identifier=IDENTIFIER, types=CONTENT_TYPES):
    contents = dest / EXTENSION / "Contents"
    binary = contents / "MacOS/IrisThumbnails"
    binary.parent.mkdir(parents=True, exist_ok=True)
    info = dict(CFBundleName="Iris Thumbnails", CFBundleDisplayName="Iris Thumbnails",
                CFBundleExecutable=binary.name, CFBundleIdentifier=identifier, CFBundlePackageType="XPC!",
                CFBundleVersion=version, CFBundleShortVersionString=version, LSMinimumSystemVersion="11.0",
                CFBundleSupportedPlatforms=["MacOSX"],
                NSExtension=dict(NSExtensionPointIdentifier="com.apple.quicklook.thumbnail",
                                 NSExtensionPrincipalClass="IrisThumbnailProvider",
                                 NSExtensionAttributes=dict(QLSupportedContentTypes=list(types),
                                                            QLThumbnailMinimumDimension=0)))
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    subprocess.run(["xcrun", "clang++", "-arch", arch, "-std=c++17", "-O2", "-fobjc-arc",
                    "-fapplication-extension", "-Wall", "-Wextra", "-Werror", "-mmacosx-version-min=11.0",
                    "-isystem", prefix / "include", "-framework", "Foundation", "-framework", "CoreGraphics",
                    "-framework", "QuickLookThumbnailing", "-e", "_NSExtensionMain", "-lextension",
                    SOURCE / "macos.mm", "-o", binary, "-Wl,-rpath,@executable_path/../../../../Frameworks",
                    *(prefix / f"lib/lib{name}.dylib" for name in ("avformat", "avcodec", "avutil", "swscale"))],
                   env=env, check=True)


def stage(prepared, payload, windows):
    if windows:
        for name in (SERVER, CONTROL):
            shutil.copy2(prepared / name, payload / name)
    else:
        # A PlugIns entry is automatically discovered on first install. The signed
        # helper stays inside Iris.app but is registered only on explicit election.
        shutil.copytree(prepared / EXTENSION, payload / "Contents/Helpers" / EXTENSION)


def check_windows_media(prefix, payload):
    # The COM provider resolves these APIs at run time. The PE import walk
    # cannot see them and must have already staged them through libmpv.
    for name in ("avformat", "avcodec", "avutil", "swscale"):
        library, = (prefix / "bin").glob(f"{name}-*.dll")
        if not (payload / library.name).is_file():
            raise RuntimeError(f"Missing thumbnail dependency: {library.name}")


def check_frameworks(payload, graph):
    binary = payload / "Contents/Helpers" / EXTENSION / "Contents/MacOS/IrisThumbnails"
    libs = [line.strip().split(" (compatibility version ")[0]
            for line in subprocess.check_output(["otool", "-L", binary], text=True).splitlines()[1:]]
    for dep in libs:
        if dep.startswith(("/System/Library/", "/usr/lib/")):
            continue
        name = Path(dep).name
        if dep != "@rpath/" + name or not (payload / "Contents/Frameworks" / name).is_file():
            raise RuntimeError("Unresolved Quick Look dependency: " + dep)
    graph[binary.name] = libs
