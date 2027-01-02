"""Exercise the ordinary WebDAV UI and default pointer actions on Windows.

The photos, live and split stages require --webdav-package and release approval.
--dev-source is a separate third-party exercise with a devtools binary.
A generated silent H.264/AAC stream, 96 PNGs and a loopback WebDAV server
are in scope. Only the temporary player's foreground HWND receives input.
No system pointer moves, global keys, real profile, clipboard or remote URLs.
"""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
from threading import Thread
import zlib

if __package__:
    from . import probe_batch4_webdav_v02 as webdav
    from . import probe_source_install as install
    from . import probe_gallery_uia as gallery
    from . import probe_source_samples as samples
else:
    import probe_batch4_webdav_v02 as webdav
    import probe_source_install as install
    import probe_gallery_uia as gallery
    import probe_source_samples as samples

profile = gallery.profile
base = profile.base


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Directory:
    def __init__(self, root, stage):
        self.root = root
        self.stage = stage
        self.files = {}
        self.events = []
        self.errors = []
        self.chunks = []
        sample = root / "samples"
        if stage == "split":
            for name in ("bare.mp4", "voice.m4a"):
                data = (sample / name).read_bytes()
                self.files[digest(data) + Path(name).suffix] = data
        elif stage == "live":
            for n in range(8):
                data = (sample / f"clip-{n}.ts").read_bytes()
                self.chunks.append(digest(data) + ".ts")
                self.files[self.chunks[-1]] = data
        elif stage == "photos":
            for n in range(96):
                chunk = gallery.photo._chunk
                header = chunk(b"IHDR", struct.pack(">2I5B", 32, 24, 8, 2, 0, 0, 0))
                image = zlib.compress((b"\0" + bytes((n, n + 64, n + 128)) * 32) * 24)
                self.files[f"photo-{n:02d}.png"] = (
                    b"\x89PNG\r\n\x1a\n" + header + chunk(b"IDAT", image) + chunk(b"IEND", b"")
                )

    def listing(self):
        refresh = self.events.count("list")
        self.events.append("list")
        if self.stage == "live":
            first = min(refresh, 6)
            self.files["live.m3u8"] = (
                f"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
                + "".join(f"#EXTINF:2,\n{leaf}\n" for leaf in self.chunks[first:first + 2])
            ).encode()
        names = list(self.files)
        if self.stage == "live" and refresh % 2 == 0:
            names.reverse()
        rows = "".join(
            f"<response><href>/dav/{name}</href><propstat><prop>"
            f"<getcontentlength>{len(self.files[name])}</getcontentlength>"
            f'<getetag>"{digest(self.files[name])}"</getetag>'
            "</prop><status>HTTP/1.1 200 OK</status></propstat></response>"
            for name in names
        )
        return f'<multistatus xmlns="DAV:">{rows}</multistatus>'.encode()

    def verify(self):
        if self.errors:
            raise RuntimeError(f"unexpected WebDAV behavior in {self.stage} ({self.errors[0]})")
        if self.stage == "photos":
            photos = [x for x in self.events if x != "list"]
            if (self.events.count("list") != 1 or photos.count("photo-00.png") < 2
                    or "photo-95.png" not in photos or len(set(photos)) >= len(self.files)
                    or "photo-48.png" in photos):
                raise RuntimeError("visible gallery range or full image read mismatch")
        if self.stage == "live":
            chunks = [x for x in self.events if x.endswith(".ts")]
            refresh = self.events.count("list")
            if (refresh < 3 or self.events.count("live.m3u8") != refresh or len(chunks) < 4
                    or chunks != self.chunks[:len(chunks)]):
                raise RuntimeError("incomplete, duplicate or out-of-order segments")
        if self.stage == "split" and self.events != ["list", *self.files]:
            raise RuntimeError("did not open exactly the two approved tracks")


def handler(folder):
    class Server(BaseHTTPRequestHandler):
        def log_message(self, *unused):
            pass

        def deny(self, message):
            folder.errors.append(message)
            self.send_error(403)

        def common(self):
            return not (self.headers.get("Authorization") or self.headers.get("Cookie")
                        or (folder.root / "stopped").exists())

        def do_PROPFIND(self):
            if self.path != "/dav/" or self.headers.get("Depth") != "1" or not self.common():
                return self.deny("listing")
            size = int(self.headers.get("Content-Length", "-1"))
            if size < 0 or size > 4096:
                return self.deny("size")
            self.rfile.read(size)
            data = folder.listing()
            self.send_response(207)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            name = self.path.removeprefix("/dav/")
            if name not in folder.files or not self.common():
                return self.deny("object")
            if name != "live.m3u8" and not (folder.root / "approved").is_file():
                return self.deny("read before approval")
            if name == "photo-95.png" and not (folder.root / "scroll").is_file():
                return self.deny("read before scroll")
            data = folder.files[name]
            tag = '"' + digest(data) + '"'
            if self.headers.get("If-Match") != tag or self.headers.get("Range") != f"bytes=0-{len(data) - 1}":
                return self.deny("validator or range")
            folder.events.append(name)
            self.send_response(206)
            self.send_header("ETag", tag)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Content-Range", f"bytes 0-{len(data) - 1}/{len(data)}")
            self.end_headers()
            try:
                self.wfile.write(data)
            except (ConnectionError, OSError):
                folder.errors.append("unexpected disconnect")

    return Server


POINTER_API = r"""
[StructLayout(LayoutKind.Sequential)]
struct XY { public int x, y; }
[DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr hwnd, ref XY point);
public static bool Wheel(IntPtr hwnd, int pid) {
    Client rect;
    if (!Active(hwnd,pid) || !GetClientRect(hwnd, out rect) || rect.right < 480 || rect.bottom < 320) return false;
    XY pt = new XY {x = rect.right / 2, y = rect.bottom / 2};
    if (!ClientToScreen(hwnd,ref pt) || !SameClient(hwnd,pid,rect)) return false;
    int xy = ((pt.y & 65535) << 16) | (pt.x & 65535);
    return PostMessageW(hwnd,0x020a,(IntPtr)(120 << 16),(IntPtr)xy);
}
"""


STEPS = r"""
    $case = $env:IRIS_UIA_STAGE
    $privateMode = $false
    if (!$m2 -or $player.SessionId -eq 0) { throw 'not interactive' }
    function Mark($name) {
        Assert-IrisOwner $window
        if ($name -cnotin 'scroll','stopped','approved' -or $env:TEMP -cne $env:USERPROFILE -or
            [Environment]::CurrentDirectory -ine $env:TEMP -or
            [IO.Path]::GetFileName($env:TEMP) -cnotmatch '^iris-src-[a-z0-9_]+$') { throw 'scope' }
        $stream = [IO.File]::Open([IO.Path]::Combine($env:TEMP,$name),'CreateNew','Write')
        $stream.Dispose()
    }
    function Open-Sources {
        $button = Get-IrisFocus 'open-palette' '命令面板' $true
        Invoke-IrisButton $button
        $page = Get-ProfileDialog '命令面板'
        $row = Get-ProfileResult $page 'webdav' 'palette-sources' '浏览来源'
        Invoke-IrisButton $row
    }
    function Source-Button($step, $pattern) {
        $button = Wait-Iris $step {
            Assert-IrisOwner $window
            $query = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty,$types::Button)
            try {
                $rows = $window.FindAll($scope,$query)
                foreach ($row in $rows) {
                    if ($row.Current.AutomationId -cmatch '^source-action-[0-9]+$' -and $row.Current.Name -cmatch $pattern) {
                        Assert-IrisOwner $row
                        return $row
                    }
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        if ($step -ceq 'allow-live') { Mark 'approved' }
        Invoke-IrisButton $button
    }
    function Photo-Ready($number) {
        return Wait-Iris ('photo-' + $number) {
            $list = Find-IrisNode 'gallery-list'
            if (!$list) { return }
            $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty,$types::ListItem)
            foreach ($item in $list.FindAll($scope,$condition)) {
                if ($item.Current.Name.EndsWith(('photo-' + $number + '.png，缩略图已就绪')) -and
                    $item.Current.HasKeyboardFocus) {
                    Assert-IrisOwner $item
                    return $item
                }
            }
        }
    }

    $pause = Get-IrisFocus 'transport' '暂停' $true
    if ($case -ceq 'pointer') {
        Test-IrisRange 'volume' 30 $true
        $script:stage = 'single'
        if (![IrisProbe.Window]::ClickStage($handle,$player.Id,1)) { throw 'single' }
        $null = Wait-Iris 'single-pause' { (Find-IrisNode 'transport').Current.Name -ceq '播放' }
        if (![IrisProbe.Window]::Wheel($handle,$player.Id)) { throw 'wheel' }
        $null = Wait-Iris 'wheel-increase' {
            $volume = (Find-IrisNode 'volume').GetCurrentPattern($range).Current.Value
            $volume -gt 30 -and $volume -le 40
        }
        if (![IrisProbe.Window]::ClickStage($handle,$player.Id,2)) { throw 'double' }
        $null = Wait-Iris 'double-fullscreen' { (Find-IrisNode 'screen').Current.Name -ceq '退出全屏' }
        Start-Sleep -Milliseconds 1100
        Assert-IrisOwner $window
        if ((Find-IrisNode 'transport').Current.Name -cne '播放') { throw 'extra single click' }
        $exit = Get-IrisFocus 'screen' '退出全屏' $true
        Invoke-IrisButton $exit
        $null = Wait-Iris 'return' { (Find-IrisNode 'screen').Current.Name -ceq '全屏' }
        $button = Get-IrisFocus 'open-palette' '命令面板' $true
        Invoke-IrisButton $button
        $page = Get-ProfileDialog '命令面板'
        $row = Get-ProfileResult $page 'zoom_in' 'palette-zoom_in' '放大画面'
        Invoke-IrisButton $row
        # The adjusted picture is described in the playback menu.
        Invoke-IrisButton (Get-IrisFocus 'more' '更多' $true)
        $null = Wait-Iris 'zoom-in' {
            $g = Find-IrisNode 'video-geometry'
            $g -and $g.Current.Name -ceq '119%'
        }
        Send-IrisKey 27
        $null = Get-IrisFocus 'more' '更多' $false
        $button = Get-IrisFocus 'open-palette' '命令面板' $true
        Invoke-IrisButton $button
        $page = Get-ProfileDialog '命令面板'
        $row = Get-ProfileResult $page 'zoom_out' 'palette-zoom_out' '缩小画面'
        Invoke-IrisButton $row
        Invoke-IrisButton (Get-IrisFocus 'more' '更多' $true)
        $null = Wait-Iris 'zoom-out' { (Find-IrisNode 'video-rotate') -and !(Find-IrisNode 'video-geometry') }
        Send-IrisKey 27
        $pause = Get-IrisFocus 'more' '更多' $false
    } else {
        Invoke-IrisButton $pause
        $null = Get-IrisFocus 'transport' '播放' $false
        Install-Source
        Open-Sources
        Source-Button 'enable-source' ('^启用 ' + [regex]::Escape($env:IRIS_SOURCE_NAME) + '$')
        $editor = Wait-Iris 'address' {
            $field = Find-IrisNode 'source-address'
            if ($field -and $field.Current.HasKeyboardFocus) { return $field }
        }
        Test-IrisText $editor $env:IRIS_LOOPBACK
        Source-Button 'review-folder' ('^检查地址 · ' + [regex]::Escape($env:IRIS_SOURCE_COMMAND) + '$')
        Source-Button 'browse' '^同意只读浏览$'
        if ($case -ceq 'photos') {
            Mark 'approved'
            Source-Button 'allow-photos' '^允许图库按需读取'
            $script:focused = Photo-Ready '00'
            Send-IrisKey 13
            $null = Wait-Iris 'full-photo' { Find-IrisNode 'photo-image' }
            $script:focused = Photo-Ready '00'
            Mark 'scroll'
            if (![IrisProbe.Window]::ListKey($handle,$player.Id,35)) { throw 'end' }
            $null = Photo-Ready '95'
            Open-Sources
            Source-Button 'stop' '^停止点播并断开$'
            $null = Wait-Iris 'photos-stopped' {
                (Find-IrisNode 'media-status').Current.Name -ceq '已停止点播并断开来源。' -and
                    !(Find-IrisNode 'photo-image')
            }
            Mark 'stopped'
            $list = Find-IrisNode 'gallery-list'
            $cond = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty,$types::ListItem)
            if ($list -and $list.FindAll($scope,$cond).Count -ne 0) { throw 'album retained' }
            # With nothing open the column always stays, so it has no switch.
            if (Find-IrisNode 'tools') { throw 'column can be hidden' }
            Start-Sleep -Milliseconds 1500
            Assert-IrisOwner $window
            if (Find-IrisNode 'photo-image') { throw 'photos resumed' }
        } elseif ($case -ceq 'split') {
            Source-Button 'video' '\.mp4'
            Source-Button 'choose-audio' '^选择独立音轨'
            Source-Button 'audio' '\.m4a'
            Mark 'approved'
            Source-Button 'allow-pair' '^允许读取两轨并播放$'
            $null = Wait-Iris 'split-advancing' {
                $item = Find-IrisNode 'position'
                if ($item) {
                    $clock = $item.GetCurrentPattern($range).Current
                    $clock.Maximum -eq 12 -and $clock.Value -ge 0.4 -and (Find-IrisNode 'transport').Current.Name -ceq '暂停'
                }
            }
            $null = Pause-IrisTrack
            Test-IrisRange 'position' 8 $true
        } elseif ($case -ceq 'live') {
            Source-Button 'live' 'live\.m3u8'
            Source-Button 'read-manifest' '^仅读取 HLS 清单$'
            Source-Button 'allow-live' '^允许定期刷新并播放直播$'
            $null = Wait-Iris 'live-open' { Find-IrisNode 'live-elapsed' }
            $null = Wait-Iris 'live-extended' {
                $label = Find-IrisNode 'live-elapsed'
                if ((Find-IrisNode 'position') -or (Find-IrisNode 'jump-time')) { throw 'seekable' }
                $label -and $label.Current.Name -match '^直播 +00:0[5-9]$'
            } 10000
        } else { throw 'case' }
        if ($case -cne 'photos') {
            Open-Sources
            Source-Button 'stop' '^停止点播并断开$'
            $null = Wait-Iris 'stopped' {
                (Find-IrisNode 'media-status').Current.Name -ceq '已停止点播并断开来源。' -and
                    !(Find-IrisNode 'live-elapsed') -and !(Find-IrisNode 'position')
            }
            Mark 'stopped'
            if ($case -ceq 'live') { Start-Sleep -Milliseconds 2300 }
        }
        $pause = Wait-Iris 'active-status' {
            $status = Find-IrisNode 'media-status'
            if ($status -and $status.Current.ControlType -eq $types::StatusBar -and
                $status.Current.Name -ceq '已停止点播并断开来源。') { $status }
        }
        Write-IrisNode $pause 'observed'
    }
    Assert-IrisOwner $window
    [Console]::WriteLine(('{0} verified {1}' -f $player.Id,$case))
"""


def expected_observations(stage, *, address=None, dev_source=False):
    def focus(control, label):
        return f"{control} ControlType.Button {label} focus=True"

    def palette_pick(query, control, label):
        return [
            focus("open-palette", "命令面板"),
            "dialog ControlType.Window 命令面板 background=hidden",
            "palette-search ControlType.Edit 搜索命令和设置 focus=True",
            f"text {query}",
            focus(control, label),
        ]

    if stage == "pointer":
        rows = [
            focus("transport", "暂停"),
            "volume ControlType.Slider 音量 0/30/100",
            focus("screen", "退出全屏"),
            *palette_pick("zoom_in", "palette-zoom_in", "放大画面"),
            focus("more", "更多"),
            focus("more", "更多"),
            *palette_pick("zoom_out", "palette-zoom_out", "缩小画面"),
            focus("more", "更多"),
            focus("more", "更多"),
        ]
    elif stage in {"photos", "split", "live"}:
        if not address:
            raise ValueError("source stage validation requires loopback address")
        rows = [
            focus("transport", "暂停"),
            focus("transport", "播放"),
        ]
        if dev_source:
            rows.extend(palette_pick("插件中心", "palette-plugins", "插件中心"))
        rows.extend([
            *palette_pick("webdav", "palette-sources", "浏览来源"),
            f"text {address}",
        ])
        if stage == "split":
            rows.extend([
                focus("transport", "暂停"),
                focus("transport", "播放"),
                "position ControlType.Slider 播放进度 0/8/12",
            ])
        rows.extend([
            *palette_pick("webdav", "palette-sources", "浏览来源"),
            "media-status ControlType.StatusBar 已停止点播并断开来源。 observed",
        ])
    else:
        raise ValueError(f"unknown stage {stage!r}")
    rows.extend([f"verified {stage}", "nodes removed"])
    return rows


def validate(pid, stage, output, *, address=None, dev_source=False):
    base._compare(pid, output, expected_observations(stage, address=address, dev_source=dev_source))


def helper():
    prefix = install.prefix()
    marker = "\n'@\n\n    function Wait-Iris"
    if prefix.count(marker) != 1:
        raise RuntimeError("unrecognized UIA helper")
    code = (prefix.replace(marker, gallery.LIST_KEYS + base.CLICK_API + POINTER_API + marker)
            + STEPS + base.UIA[base.UIA.index("\n    $stage = 'shutdown'\n"):])
    if len(subprocess.list2cmdline(["powershell", "-Command", code]).encode("utf-16-le")) // 2 > 32000:
        raise RuntimeError("UIA helper exceeds Windows command line limit")
    return code


def exercise(binary, stage, *, webdav_package=None, dev_source=False):
    if stage == "pointer":
        if webdav_package is not None or dev_source:
            raise ValueError("pointer does not install a source")
        candidate = None
    else:
        if webdav_package is None:
            raise ValueError(f"{stage} requires --webdav-package")
        candidate = webdav.checked_webdav_candidate(webdav_package)
    with tempfile.TemporaryDirectory(prefix="iris-src-") as temp:
        root = Path(temp).resolve()
        env = base.environment("windows", root, os.environ)
        if not dev_source:
            base.require_ordinary(binary, root, env)
        if stage in {"split", "live"}:
            samples.generate(root / "samples")
        directory = Directory(root, stage)
        media = root / "media"
        media.mkdir()
        clip = media / "clip.y4m"
        base.write_clip(clip)
        args, metadata, report = [binary, clip], {}, {}
        if candidate:
            args, metadata, report = install.launch(
                binary, root, env, clip, candidate=candidate, development=dev_source,
                initialize=webdav.initialize_isolated_profile,
            )
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        with ThreadingHTTPServer(("127.0.0.1", 0), handler(directory)) as server:
            address = f"http://127.0.0.1:{server.server_port}/dav/"
            thread = Thread(target=server.serve_forever, daemon=True)
            player = None
            thread.start()
            try:
                player = subprocess.Popen(args, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                settings = dict(env, **metadata, IRIS_UIA_PID=str(player.pid), IRIS_UIA_STAGE=stage,
                                IRIS_UIA_M2="1", IRIS_LOOPBACK=address)
                output = profile._command(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", helper()],
                    root, settings, 45,
                )
                if player.wait(timeout=4):
                    raise RuntimeError("incomplete UIA run")
                validate(player.pid, stage, output, address=address, dev_source=dev_source)
            except RuntimeError as error:
                events = directory.events
                raise RuntimeError(
                    f"{stage} {error}, listings={events.count('list')}, "
                    f"GETs={len(events) - events.count('list')}, violations={len(directory.errors)}"
                ) from None
            finally:
                if player is not None and player.poll() is None:
                    player.kill()
                    player.wait(timeout=5)
                server.shutdown()
                thread.join(timeout=3)
        directory.verify()
        if candidate and not dev_source:
            verified = subprocess.run(
                [binary, "--profile-dir", root / "profile", "--verify-profile"],
                cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=15,
            )
            if (verified.returncode != 0 or verified.stdout != b"iris-next: profile verified\n"
                    or b"iris-next-dev:" in verified.stderr):
                raise RuntimeError("profile lease or integrity verification failed")
        if any(root.glob("iris-next-dev-*")):
            raise RuntimeError("source session not cleaned up")
        mode = report.get("source_installation", "ordinary")
        print(f"Verified {stage} in a {mode} Windows window, {len(directory.events)} requests", flush=True)
        if report:
            print(f"Installed {report['source_identity']} SHA-256 {report['installed_sha256']}, "
                  f"input candidate SHA-256 {report['candidate_sha256']}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--webdav-package", type=Path)
    parser.add_argument("--dev-source", action="store_true", help="use a devtools --bin and an isolated third-party copy")
    parser.add_argument("stage", choices=("pointer", "photos", "live", "split"))
    options = parser.parse_args()
    if sys.platform != "win32":
        sys.exit("Use an interactive Windows desktop")
    try:
        exercise(options.bin.resolve(strict=True), options.stage, webdav_package=options.webdav_package,
                 dev_source=options.dev_source)
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Source UIA launch or cleanup failed ({type(error).__name__})")
    except (RuntimeError, ValueError) as error:
        sys.exit(str(error))
