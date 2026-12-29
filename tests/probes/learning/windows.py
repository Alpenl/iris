"""Windows UIA for local SubRip excerpts in a disposable devtools profile.

An idle, visible desktop is required. With no package this exercises denial
and an empty restart. The optional notebook run uses replay's exact offline
fixture test, never a user profile, external trust store or clipboard.
"""
import argparse
import base64
from contextlib import contextmanager
from hashlib import sha256
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import tempfile

import replay
import probe_library_uia as library
import probe_profile_uia as profile
from probe_workspace_uia import section

base = profile.base
SRT = (b"1\n00:00:01,000 --> 00:00:04,000\nCurrent line\n\n"
       b"2\n00:00:12,000 --> 00:00:15,000\nSelected line\n")
ARCHIVE = "studio.notebook-v0.0.1.irisplugin"


COMMON = r"""
    if ($player.SessionId -eq 0 -or (Find-IrisNode 'launch-mode')) { throw 'wrong desktop' }
    $privateMode = $false

    function Press-Study($id, $label) {
        $button = Get-IrisFocus $id $label $true
        Assert-IrisOwner $button
        if (!$button.Current.HasKeyboardFocus -or $button.Current.AutomationId -cne $id -or
            $button.Current.Name -cne $label -or !$button.Equals((Find-IrisNode $id))) { throw 'stale button' }
        if ($id -ceq 'plugins-run-option-0') {
            Send-IrisKey 13
        } else {
            Invoke-IrisButton $button
        }
    }

    function Absent-Study($ids) {
        foreach ($id in $ids.Split(' ')) {
            if (Find-IrisNode $id) { throw 'unexpected action' }
        }
    }

    function Read-Study($id, $label, $kind) {
        $null = Wait-Iris $id {
            try {
                $node = Find-IrisNode $id
                if (!$node -or $node.Current.Name -cne $label) { return }
                Assert-IrisOwner $node
                if (!$node.Current.IsEnabled -or $node.Current.ControlType -ne $kind) { throw 'wrong role' }
                return $true
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
    }

    function Check-Document($id, $title, $text) {
        $null = Wait-Iris $id {
            try {
                $node = Find-IrisNode $id
                if (!$node -or $node.Current.Name -cnotmatch $title) { return }
                Assert-IrisOwner $node
                $body = $node.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current
                if ($node.Current.ControlType -ne $types::Document -or !$body.IsReadOnly) { throw 'wrong document' }
                return [string]::Equals($body.Value, $text, [StringComparison]::Ordinal)
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
    }

    function Expected-Quote {
        if ($env:IRIS_UIA_CLIP -cnotmatch '^[0-9a-f]{64}$') { throw 'missing media digest' }
        return '[00:00:12.000](#t=12000&media=' + $env:IRIS_UIA_CLIP + ')' + [char]10 + '> Selected line'
    }
"""


START = r"""
    $pause = Pause-IrisTrack
    Test-IrisRange 'position' 2 $true
    $null = Get-IrisFocus 'open-palette' '命令面板' $true
    Invoke-IrisButton $script:focused
    $palette = Get-ProfileDialog '命令面板'
    $entry = Get-ProfileResult $palette '__TITLE__' '__ENTRY__' '__TITLE__'
    Assert-IrisOwner $entry
    if (!$entry.Current.HasKeyboardFocus -or $entry.Current.AutomationId -cne '__ENTRY__') { throw 'wrong entry' }
    Invoke-IrisButton $entry
    $null = Get-ProfileDialog '__TITLE__'
"""


REVIEW = r"""
    function Wait-Message($step, $text) {
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::StatusBar)
        $null = Wait-Iris $step {
            try {
                Assert-IrisOwner $window
                $matchesFound = 0
                foreach ($item in $window.FindAll($scope, $condition)) {
                    if ($item.Current.Name -ceq $text) {
                        Assert-IrisOwner $item
                        $matchesFound++
                    }
                }
                if ($matchesFound -gt 1) { throw 'ambiguous message' }
                return $matchesFound -eq 1 -and (Find-IrisNode 'plugins-refresh')
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
    }
    Wait-Message 'empty' '还没有插件。无需安装插件也能打开本地视频、音频和图片。'
    Absent-Study 'plugins-review-run plugins-install-confirm plugins-run-approve study-srt-choose'
    Press-Study 'plugins-install-review' '核验本测试资料的离线包和独立公钥'
"""


DENY = r"""
    Wait-Message 'no-fixture' '无法访问测试资料，请检查独立审批和离线测试包。'
    Absent-Study 'plugins-review-run plugins-install-confirm plugins-run-approve study-srt-choose'
    [Console]::WriteLine(('{0} missing fixture denied' -f $player.Id))
    Press-Study 'plugins-close' '关闭插件中心'
"""


INSTALL = r"""
    function Review-Group($step, $lines) {
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Group)
        $null = Wait-Iris $step {
            Assert-IrisOwner $window
            $found = 0
            foreach ($item in $window.FindAll($scope, $condition)) {
                Assert-IrisOwner $item
                $rows = $item.Current.Name -split '\r?\n'
                $ok = $true
                foreach ($line in $lines) { if ($line -cnotin $rows) { $ok = $false } }
                if ($ok) { $found++ }
            }
            if ($found -gt 1) { throw 'ambiguous review' }
            return $found -eq 1
        }
    }
    $null = Get-ProfileDialog '审核离线测试包'
    Review-Group 'fixture-summary' @(
        ('安装离线测试包 · studio.notebook 0.0.1 · ' + $env:IRIS_UIA_BYTES + ' 字节'),
        '来源 · offline/learning-fixture · 仅限当前开发资料',
        ('包 SHA-256 · ' + $env:IRIS_UIA_ARCHIVE),
        '1 条命令 · 无依赖 · 媒体笔记可请求打开面板和读取播放状态。摘录字幕和插入视频帧需另外授权。',
        '安装不会授权或执行。退出程序后测试信任失效。')
    Press-Study 'plugins-install-confirm' '审核离线测试包，仅安装，不授权'
    Wait-Message 'installed' '已安装测试包，未启用或授权。命令请查看“功能…”，查看器请从所选文件进入。'
    Absent-Study 'plugins-run-approve study-srt-choose'
    Press-Study 'plugins-review-run' '查看 studio.notebook 的可用功能和授权'
    $null = Get-ProfileDialog '本窗功能和权限'
    $required = @('1/1 · 媒体笔记 · Media notes','studio.notebook','声明标识 · study','必要权限 · 显示停靠面板、读取播放状态')
    Review-Group 'permissions' $required
    Read-Study 'plugins-run-option-1' '+ 插入视频帧' $types::Button
    Press-Study 'plugins-run-option-0' '+ 读取字幕片段'
    Read-Study 'plugins-run-option-0' '✓ 读取字幕片段' $types::Button
    Read-Study 'plugins-run-option-1' '+ 插入视频帧' $types::Button
    Review-Group 'permission-confirmation' $required
    Absent-Study 'plugins-run-option-2 plugins-run-next'
    Press-Study 'plugins-run-approve' '同意并打开'
    $panel = Get-ProfileDialog '学习笔记'
    if ($panel.Current.AutomationId -cne 'study-dialog') { throw 'wrong study panel' }
    Read-Study 'study-status' '没有可选笔记，请先新建。' $types::StatusBar
    Read-Study 'study-srt-choose' '选择本地转写 SRT' $types::Button
    Absent-Study 'study-srt-line study-srt-quote study-srt-jump study-target study-frame'
    Assert-IrisOwner $window
    [Console]::WriteLine(('{0} ready {1}' -f $player.Id, $handle.ToInt64()))
"""


PICK = r"""
    # This helper resumes one existing foreground window. It may not focus
    # another HWND, even when a second window belongs to this process.
    if (!$script:foreground -or $handle.ToInt64() -ne [long]$env:IRIS_UIA_PRIOR) { throw 'window changed' }
    $panel = Get-ProfileDialog '学习笔记'
    if ($panel.Current.AutomationId -cne 'study-dialog') { throw 'wrong editor' }
    $fixture = [IO.Path]::Combine($env:TEMP,'input','chapter.srt')
    Assert-Keymap
    $lock = [IO.File]::Open($fixture, 'Open', 'Read', 'Read')
    try {
        Assert-Keymap
        Press-Study 'study-srt-choose' '选择本地转写 SRT'
        Pick-Keymap
        Assert-Keymap
        Read-Study 'study-status' '正在跟随本地 SRT。选中一句后可定位，选择媒体笔记后可摘录。' $types::StatusBar
    } finally {
        $lock.Dispose()
    }

    function Current-Cue {
        Check-Document 'study-srt-line' '^本地 SRT · 跟随播放 · 1 / 2 · 00:00:01\.000 – 00:00:04\.000$' 'Current line'
        Absent-Study 'study-srt-jump study-srt-quote'
    }
    function Next-Cue {
        Press-Study 'study-srt-later' '下一句'
        Check-Document 'study-srt-line' '^本地 SRT · 已选中 · 2 / 2 · 00:00:12\.000 – 00:00:15\.000$' 'Selected line'
    }
    Current-Cue
    Next-Cue
    Absent-Study 'study-srt-quote'
    $stale = (Find-IrisNode 'study-srt-jump').GetCurrentPattern($invoke)
    Press-Study 'study-srt-follow' '恢复跟随'
    Current-Cue
    Test-IrisRetired 'jump' { $stale.Invoke() }
    [Console]::WriteLine(('{0} follow restored' -f $player.Id))

    Press-Study 'study-new' '新建媒体草稿'
    Check-Document 'study-target' '^媒体草稿，第 1 份，共 1 份，修订 [1-9][0-9]*$' '空白笔记'
    Current-Cue
    Next-Cue
    Absent-Study 'study-frame'
    $quote = Expected-Quote
    Press-Study 'study-srt-quote' '摘录所选句'
    Check-Document 'study-target' '^媒体草稿，第 1 份，共 1 份，修订 [1-9][0-9]*$' $quote
    Press-Study 'study-save' '保存作品'
    Check-Document 'study-target' '^媒体笔记，第 1 份，共 1 份，修订 [1-9][0-9]*$' $quote
    Absent-Study 'study-save'
    [Console]::WriteLine(('{0} one selected excerpt saved' -f $player.Id))
    Press-Study 'study-srt-jump' '定位到所选句首'
    Read-Study 'study-status' '播放器已接受定位。可恢复跟随。' $types::StatusBar
    Press-Study 'study-srt-follow' '恢复跟随'
    Check-Document 'study-srt-line' '^本地 SRT · 跟随播放 · 2 / 2 · 00:00:12\.000 – 00:00:15\.000$' 'Selected line'
    Press-Study 'study-srt-remove' '移除转写'
    Read-Study 'study-srt-choose' '选择本地转写 SRT' $types::Button
    Absent-Study 'study-srt-line study-srt-quote study-srt-jump'
    Press-Study 'study-close' '关闭'
"""


EMPTY = r"""
    Read-Study 'notes-status' '没有找到笔记。' $types::StatusBar
    Absent-Study 'notes-document notes-links study-srt-line study-srt-choose'
    [Console]::WriteLine(('{0} history empty' -f $player.Id))
"""


REOPEN = r"""
    Read-Study 'notes-status' '已保存笔记按最新修订排列，草稿在最后。' $types::StatusBar
    Check-Document 'notes-document' '^当前媒体笔记  1 / 1 · 修订 [1-9][0-9]*$' (Expected-Quote)
    Absent-Study 'notes-next study-srt-line study-srt-choose'
    [Console]::WriteLine(('{0} verified saved media excerpt after restart' -f $player.Id))
"""


END = r"""
    $pause = Get-IrisFocus 'transport' '播放' $true
    Test-IrisRange 'position' __TIME__ $false
"""


def replace_once(text, old, new):
    if not old or text.count(old) != 1:
        raise RuntimeError("unrecognized study UIA helper")
    return text.replace(old, new)


def picker():
    # Reuse the shortcut probe's entire owned file-picker protocol. Adapt
    # only the path, prompt, and independently compiled expected bytes.
    code = base._import_picker(base._keymap_api(library.PICKER_API), library.PICKER)
    encoded = base64.b64encode(SRT).decode("ascii")
    expected = f"[Text.Encoding]::ASCII.GetString([Convert]::FromBase64String('{encoded}'))"
    for old, new in (
        ("'keys','video.json'", "'input','chapter.srt'"),
        ("预览导入", "选择本地转写 SRT"),
        (f"'{base.SHORTCUT_FILE}'", expected),
    ):
        code = replace_once(code, old, new)
    return code


def helper(stage):
    source = base.UIA
    common = (section(source, end="    function Test-IrisStatus(")
              + section(source, "    function Test-IrisRange(", "    function Open-IrisDialog(")
              + section(source, "    function Get-IrisDialog()", "    function Test-IrisText("))
    if stage == "pick":
        marker = "\n'@\n\n    function Wait-Iris"
        common = replace_once(common, marker, base._keymap_api(library.PICKER_API) + marker)
        common += section(profile.PROFILE, "    function Get-ProfileDialog(", "    function Get-ProfileSearch(")
        body = picker() + PICK
    elif stage in ("deny", "install", "empty", "reopen"):
        common += (section(source, "    function Pause-IrisTrack()", "    function Open-IrisChapters()")
                   + section(source, "    function Test-IrisText(", "    function Get-IrisReturn()")
                   + section(profile.PROFILE, "    function Get-ProfileDialog(", "    function Get-ProfileReturn()"))
        if stage in ("deny", "install"):
            body = (START.replace("__ENTRY__", "palette-plugins").replace("__TITLE__", "插件中心")
                    + REVIEW + (DENY if stage == "deny" else INSTALL))
        else:
            body = (START.replace("__ENTRY__", "palette-notes").replace("__TITLE__", "本机笔记与导出")
                    + (EMPTY if stage == "empty" else REOPEN) + "\n    Press-Study 'notes-close' '关闭'\n")
    else:
        raise RuntimeError("unknown study UIA stage")
    if stage == "install":
        # Keep this window alive while switching to the native picker driver.
        body += section(source, "\n} catch {")
    else:
        body += END.replace("__TIME__", "12" if stage == "pick" else "2")
        body += section(source, "\n    $stage = 'shutdown'\n")
    code = common + COMMON + body
    # A re-render can retire the old UIA peer between FindAll and Current.
    # Never use it or act on a peer with a nonzero foreign process ID.
    code = replace_once(code, "            Assert-IrisOwner $nodes[0]", """            if ($nodes[0].Current.ProcessId -eq 0) { return }
            Assert-IrisOwner $nodes[0]""")
    code = replace_once(code, "\n            throw 'wrong owner'", """
            $script:stage = 'owner-' + $script:stage
            if ($player.HasExited) { $script:stage += '-exited' }
            elseif ($player.MainWindowHandle -ne $handle) { $script:stage += '-window' }
            elseif ($window.Current.ProcessId -ne $player.Id) { $script:stage += '-root' }
            elseif ($node.Current.ProcessId -eq 0) { $script:stage += '-retired' }
            elseif ($node.Current.ProcessId -ne $player.Id) { $script:stage += '-foreign' }
            else { $script:stage += '-changed' }
            throw 'wrong owner'""")
    compact = "\n".join(line.lstrip(" ") for line in code.splitlines() if not line.lstrip().startswith("# "))
    if len(subprocess.list2cmdline([compact]).encode("utf-16-le")) // 2 >= 32000:
        raise RuntimeError("study UIA command too long")
    return compact


def expected(stage):
    """An independent ordered transcript. Never accept a child success string."""
    def button(key, name):
        return f"{key} ControlType.Button {name} focus=True"

    def dialog(title):
        return f"dialog ControlType.Window {title} background=hidden"

    def clock(at):
        return f"position ControlType.Slider 播放进度 0/{at}/40"

    paused = button("transport", "播放")
    if stage == "pick":
        later = button("study-srt-later", "下一句")
        follow = button("study-srt-follow", "恢复跟随")
        return [
            dialog("学习笔记"), button("study-srt-choose", "选择本地转写 SRT"),
            later, follow, "retired jump rejected", "follow restored",
            button("study-new", "新建媒体草稿"), later, button("study-srt-quote", "摘录所选句"),
            button("study-save", "保存作品"), "one selected excerpt saved",
            button("study-srt-jump", "定位到所选句首"), follow,
            button("study-srt-remove", "移除转写"), button("study-close", "关闭"),
            paused, clock(12), "nodes removed",
        ]
    rows = [
        button("transport", "暂停"), paused, clock(2), button("open-palette", "命令面板"),
        dialog("命令面板"), "palette-search ControlType.Edit 搜索命令和设置 focus=True",
    ]
    if stage in ("deny", "install"):
        rows += [
            "text 插件中心", button("palette-plugins", "插件中心"), dialog("插件中心"),
            button("plugins-install-review", "核验本测试资料的离线包和独立公钥"),
        ]
        if stage == "install":
            return rows + [
                dialog("审核离线测试包"), button("plugins-install-confirm", "审核离线测试包，仅安装，不授权"),
                button("plugins-review-run", "查看 studio.notebook 的可用功能和授权"), dialog("本窗功能和权限"),
                button("plugins-run-option-0", "+ 读取字幕片段"), button("plugins-run-approve", "同意并打开"),
                dialog("学习笔记"),
            ]
        rows += ["missing fixture denied", button("plugins-close", "关闭插件中心")]
    elif stage in ("empty", "reopen"):
        rows += [
            "text 本机笔记与导出", button("palette-notes", "本机笔记与导出"), dialog("本机笔记与导出"),
            "history empty" if stage == "empty" else "verified saved media excerpt after restart",
            button("notes-close", "关闭"),
        ]
    else:
        raise RuntimeError("unknown study UIA stage")
    return rows + [paused, clock(2), "nodes removed"]


def validate(pid, stage, output):
    rows = output.splitlines()
    handle = None
    if stage == "install":
        live = re.fullmatch(rf"{pid} ready ([1-9][0-9]{{0,18}})", rows.pop() if rows else "")
        if not live:
            raise RuntimeError("missing owned study window")
        handle = live[1]
    wanted = [f"{pid} {line}" for line in expected(stage)]
    if type(pid) is not int or pid <= 0 or rows != wanted:
        raise RuntimeError(f"unexpected {stage} study observations")
    return handle


def stage_package(root, env, fixture, host, candidate):
    # The existing ignored host test checks the complete SDK declaration and
    # both independent SHA-256 values. Its ephemeral fixture stays under TEMP.
    staging = root / "fixture"
    staging.mkdir(mode=0o700)
    replay.exact(host, replay.HOST, root, dict(
        env, IRIS_LEARNING_FIXTURE_DIR=str(staging), IRIS_LEARNING_ID=candidate.plugin,
        IRIS_LEARNING_PACKAGE=str(candidate.package), IRIS_LEARNING_SHA256=candidate.digest,
        IRIS_LEARNING_WASM_SHA256=candidate.wasm_digest,
    ))
    candidate.original(staging / "release" / ARCHIVE)
    candidate.original(candidate.package)
    for leaf in ("release", "trust"):
        source = staging / leaf
        if not source.is_dir() or source.resolve(strict=True) != source or (fixture / leaf).exists():
            raise RuntimeError("unexpected test material")
        source.rename(fixture / leaf)
    candidate.original(fixture / "release" / ARCHIVE)


def window(binary, root, env, fixture, stage, probe):
    clip = root / "media/clip.y4m"
    shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    player = subprocess.Popen([binary, "--dev-profile", fixture, clip], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        prior = None
        for part in (("install", "pick") if stage == "install" else (stage,)):
            command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", helper(part)]
            if len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2 >= 32767:
                raise RuntimeError("study UIA command too long")
            if part == "pick" and (not prior or player.poll() is not None):
                raise RuntimeError("study window unavailable")
            child = dict(probe, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1", IRIS_UIA_PRIOR=prior or "0")
            output = profile._command(command, root, child, 90)
            prior = validate(player.pid, part, output)
        code = player.wait(timeout=3)
        if code:
            raise RuntimeError(f"unexpected exit 0x{code & 0xffffffff:08X}")
        if any(root.glob("iris-next-dev-*")):
            raise RuntimeError("unreleased temporary profile")
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{stage} study player timed out") from None
    except RuntimeError as error:
        raise RuntimeError(f"{stage} study UIA failed ({error})") from None
    finally:
        if player.poll() is None:
            player.kill()
            player.wait(timeout=5)


def _extended_path(path):
    raw = str(path)
    if raw.startswith("\\\\?\\"):
        return raw
    if re.match(r"^[A-Za-z]:\\", raw):
        return "\\\\?\\" + raw
    if raw.startswith("\\\\"):
        return "\\\\?\\UNC\\" + raw[2:]
    return raw


def _remove_tree(root: Path):
    target = _extended_path(root)

    def handle_error(func, path, exc):
        if isinstance(exc, PermissionError):
            try:
                if path != target:
                    parent = os.path.dirname(path)
                    if parent:
                        os.chmod(parent, 0o700)
                os.chmod(path, 0o700)
                func(path)
                return
            except OSError:
                pass
        raise exc

    if sys.version_info >= (3, 12):
        shutil.rmtree(target, onexc=handle_error)
    else:
        shutil.rmtree(target, onerror=lambda f, p, info: handle_error(f, p, info[1]))


@contextmanager
def _temp_root(prefix="iris-uia-"):
    # Keep a normal C:\... path for child environments and the native picker,
    # then clean up via \\?\ so 260+ char profile paths avoid Windows MAX_PATH.
    root = Path(tempfile.mkdtemp(prefix=prefix)).resolve()
    failed = False
    try:
        yield root
    except BaseException:
        failed = True
        raise
    finally:
        try:
            _remove_tree(root)
        except OSError:
            if not failed:
                raise


def run(binary, host=None, candidate=None):
    if sys.platform != "win32":
        raise RuntimeError("study UIA requires an idle, visible Windows desktop")
    if (host is None) != (candidate is None):
        raise RuntimeError("incomplete notebook test inputs")
    binary = binary.resolve(strict=True)
    if candidate is not None:
        host = host.resolve(strict=True)
        if not host.is_file() or host.samefile(binary) or candidate.plugin != "studio.notebook":
            raise RuntimeError("expected a separate notebook fixture test binary")
        candidate.preflight()
    with _temp_root(prefix="iris-uia-") as root:
        library.prepare_picker_home(root)
        env = base.environment("windows", root, os.environ)
        fixture = root / ("iris-next-restart-" + secrets.token_hex(16))
        profile._write_media(root)
        clip = root / "media/clip.y4m"
        digest = sha256(clip.read_bytes()).hexdigest()
        initial = profile._inspect(binary, root, env, fixture, "init")
        if initial["library"] or initial["progress"]:
            raise RuntimeError("expected a clean profile")
        imported = profile._inspect(binary, root, env, fixture, "import")
        if not imported["library"] or imported["progress"] or imported["revision"] <= initial["revision"]:
            raise RuntimeError("expected a registered video")
        probe = dict(env, IRIS_UIA_CLIP=digest)
        # Always prove denial before introducing any test-only material.
        for stage in ("deny", "empty"):
            window(binary, root, env, fixture, stage, probe)
        if candidate is not None:
            stage_package(root, env, fixture, host, candidate)
            srt = root / "input/chapter.srt"
            srt.parent.mkdir()
            with srt.open("xb") as stream:
                stream.write(SRT)
            staged = fixture / "release" / ARCHIVE
            grouped = " ".join(candidate.digest[i:i + 16] for i in range(0, 64, 16))
            window(binary, root, env, fixture, "install",
                   dict(probe, IRIS_UIA_ARCHIVE=grouped, IRIS_UIA_BYTES=str(staged.stat().st_size)))
            candidate.original(staged)
            candidate.original(candidate.package)
            if srt.read_bytes() != SRT:
                raise RuntimeError("selected transcript changed")
            # No live guest or source file can supply the restarted note.
            srt.rename(root / "retired.srt")
            window(binary, root, env, fixture, "reopen", probe)
        if sha256(clip.read_bytes()).hexdigest() != digest:
            raise RuntimeError("synthetic media changed")
    print("Verified Windows devtools denial and empty restart")
    if candidate is not None:
        print("Verified test notebook SubRip selection, explicit seek, excerpt and restart")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", type=Path, required=True, help="devtools Iris executable")
    parser.add_argument("--host-test", type=Path, help="wasm_fixture test executable")
    parser.add_argument("--notebook-package", type=Path)
    parser.add_argument("--notebook-sha256")
    parser.add_argument("--notebook-wasm-sha256")
    args = parser.parse_args(argv)
    candidate = None
    sample = (args.host_test, args.notebook_package, args.notebook_sha256, args.notebook_wasm_sha256)
    if any(v is not None for v in sample):
        if not all(sample):
            parser.error("supply all four reviewed notebook test inputs or omit them all")
        candidate = replay.Candidate("studio.notebook", args.notebook_package.absolute(),
                                     args.notebook_sha256.lower(), args.notebook_wasm_sha256.lower())
    try:
        run(args.bin, args.host_test, candidate)
    except RuntimeError as error:
        parser.exit(1, f"{error}\n")
    except OSError as error:
        code = getattr(error, "winerror", None) or error.errno
        detail = code if code is not None else type(error).__name__
        parser.exit(1, f"study UIA operating system error {detail}\n")
    except (ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"study UIA input, launch or cleanup failed ({type(error).__name__})\n")


if __name__ == "__main__":
    main()
