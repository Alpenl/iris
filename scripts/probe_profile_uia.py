"""Exercise an isolated devtools profile across three real Windows UIA sessions.

Requires an idle, visible Windows desktop. Only the generated 40-second clip
and temporary profile are used. This checks the UIA tree, not narrated speech.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import stat
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_windows_uia as base
else:
    import probe_windows_uia as base


# Reuse the ordinary probe's owned-HWND checks, UIA actions, watchdog error
# format and stale-node checks. Fail closed if its scenario boundaries change.
def helper():
    start = "\n    $pause = Get-IrisFocus 'transport' '暂停' $true\n"
    end = "\n    $stage = 'shutdown'\n"
    before, _, rest = base.UIA.partition(start)
    if base.UIA.count(start) != 1 or rest.count(end) != 1:
        raise RuntimeError("unrecognized Windows UIA probe")
    return before + "\n" + PROFILE + "\n" + end + rest.partition(end)[2]


PROFILE = r"""
    $scenario = $env:IRIS_UIA_STAGE
    $privateMode = $scenario -ceq 'private'
    if ($scenario -cnotin 'save', 'private', 'resume') { throw 'unknown profile run' }

    function Invoke-ProfileButton($button) {
        Assert-IrisOwner $button
        if (!$button.Current.HasKeyboardFocus -or $button.Current.AutomationId -cnotin
            'open-palette', 'palette-open_settings', 'palette-appearance', 'palette-back', 'palette-plugins',
            'plugins-refresh', 'plugins-close') { throw 'unexpected action' }
        Invoke-IrisButton $button
    }

    function Get-ProfileDialog($title) {
        # Page transitions can replace a dialog without first exposing a
        # frame where the old dialog is absent. Wait for the named page.
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Window)
        $null = Wait-Iris 'profile-dialog' {
            Assert-IrisOwner $window
            $pages = $window.FindAll($scope, $condition)
            if ($pages.Count -gt 1) { throw 'extra window' }
            if ($pages.Count -eq 1) {
                try {
                    # The old Window peer can disappear between FindAll and
                    # Current. It has no owner then and must never be used.
                    $page = $pages[0]
                    $owner = $page.Current.ProcessId
                    if ($null -eq $owner) { return }
                    if ($owner -ne $player.Id) { throw 'wrong owner' }
                    $page.Current.Name -ceq $title
                } catch [System.Windows.Automation.ElementNotAvailableException] {}
            }
        }
        $page = Get-IrisDialog
        Assert-IrisOwner $page
        if ($page.Current.Name -cne $title) { throw 'wrong dialog' }
        foreach ($id in 'open-palette', 'gallery', 'launch-mode') {
            if (Find-IrisNode $id) { throw 'background still visible' }
        }
        return $page
    }

    function Get-ProfileSearch($page) {
        $field = Wait-Iris 'palette-search' {
            $item = Find-IrisNode 'palette-search' $page
            if ($item -and $item.Current.HasKeyboardFocus) { $item }
        }
        if ($field.Current.ControlType -ne $types::Edit -or !$field.Current.IsKeyboardFocusable -or
            $field.Current.Name -cne '搜索命令和设置') { throw 'wrong editor' }
        $script:focused = $field
        Write-IrisNode $field ('focus=' + $field.Current.HasKeyboardFocus)
        return $field
    }

    function Get-ProfileResult($page, $query, $id, $label) {
        $field = Get-ProfileSearch $page
        if ($privateMode -and ((Find-IrisNode 'palette-sources' $page) -or
            (Find-IrisNode 'palette-feed' $page))) { throw 'private source access' }
        Test-IrisText $field $query
        # The editor and its filtered rows can arrive in consecutive frames.
        # Wait for a single match and the Back button before sending Tab.
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
        $null = Wait-Iris 'query-results' {
            Assert-IrisOwner $page
            $page.FindAll($scope, $condition).Count -eq 2 -and
                (Find-IrisNode 'palette-back' $page) -and (Find-IrisNode $id $page)
        }
        return Get-IrisTab $id $label
    }

    function Get-ProfileReturn() {
        $launcher = Get-IrisFocus 'open-palette' '命令面板' $false
        foreach ($id in 'palette-search', 'palette-back', 'plugins-close', 'plugins-refresh', 'plugins-browse',
                 'plugins-bundle-inspect', 'plugins-bundle-list') {
            if (Find-IrisNode $id) { throw 'retained dialog control' }
        }
        return $launcher
    }

    function Test-ProfileSettings($launcher) {
        Invoke-ProfileButton $launcher
        $page = Get-ProfileDialog '命令面板'
        $settings = Get-ProfileResult $page 'open_settings' 'palette-open_settings' '打开设置…'
        $value = [System.Windows.Automation.ValuePattern]::Pattern
        $oldQuery = (Find-IrisNode 'palette-search' $page).GetCurrentPattern($value)
        $oldSettings = $settings.GetCurrentPattern($invoke)
        Invoke-ProfileButton $settings
        $page = Get-ProfileDialog '设置'
        $appearance = Get-ProfileResult $page 'appearance' 'palette-appearance' '外观'
        $oldAppearance = $appearance.GetCurrentPattern($invoke)
        Invoke-ProfileButton $appearance
        $page = Get-ProfileDialog '外观'
        $null = Get-ProfileSearch $page
        # Check the controls in order without changing any preferences.
        $null = Get-IrisTab 'appearance-theme' '主题'
        $null = Get-IrisTab 'appearance-size' '界面大小'
        $null = Get-IrisTab 'appearance-language' '语言'
        Send-IrisKey 27
        $page = Get-ProfileDialog '设置'
        $null = Get-IrisFocus 'palette-appearance' '外观' $false $page
        Test-IrisRetired 'appearance' { $oldAppearance.Invoke() }
        $back = Get-IrisFocus 'palette-back' '返回' $true $page
        Invoke-ProfileButton $back

        $page = Get-ProfileDialog '命令面板'
        $null = Get-IrisFocus 'palette-open_settings' '打开设置…' $false $page
        Test-IrisRetired 'settings' { $oldSettings.Invoke() }
        Test-IrisRetired 'query' { $oldQuery.SetValue('插件中心') }
        $current = Find-IrisNode 'palette-search' $page
        if ($current.GetCurrentPattern($value).Current.Value -cne 'open_settings' -or
            (Find-IrisNode 'palette-plugins' $page)) { throw 'query not restored' }
        [Console]::WriteLine(('{0} query restored' -f $player.Id))
        Send-IrisKey 27
        return Get-ProfileReturn
    }

    function Test-ProfilePluginPage($old) {
        # In normal mode a local inventory scan replaces the page. Its
        # loading state has no refresh button. Never invoke the file picker.
        $refreshId = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, 'plugins-refresh')
        $ready = Wait-Iris 'plugin-inventory' {
            Assert-IrisOwner $window
            $items = $window.FindAll($scope, $refreshId)
            if ($items.Count -gt 1) { throw 'ambiguous refresh button' }
            if ($items.Count -eq 0) { return }
            try {
                # A replaced page can retire the button between FindAll and
                # Current. Never act on that peer or accept another owner.
                $item = $items[0]
                $owner = $item.Current.ProcessId
                if ($null -eq $owner) { return }
                if ($owner -ne $player.Id) { throw 'wrong owner' }
                $identity = $item.GetRuntimeId() -join '.'
                if ($identity -and $identity -cne $old) { $item }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        $null = Get-ProfileDialog '插件中心'
        Assert-IrisOwner $ready
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::StatusBar)
        $messages = $window.FindAll($scope, $condition)
        if ($messages.Count -ne 1) { throw 'ambiguous plugin inventory' }
        Assert-IrisOwner $messages[0]
        $info = $messages[0].Current
        [Console]::WriteLine(('{0} plugin-scope {1} {2}' -f $info.ProcessId, $info.ControlType.ProgrammaticName, $info.Name))
        foreach ($id in 'palette-search', 'palette-back', 'plugins-tag', 'plugins-status') {
            if (Find-IrisNode $id) { throw 'unexpected plugin control' }
        }
        if ($privateMode) {
            if ((Find-IrisNode 'plugins-browse') -or (Find-IrisNode 'plugins-examples') -or
                (Find-IrisNode 'plugins-offline-open') -or (Find-IrisNode 'plugins-bundle-inspect') -or
                (Find-IrisNode 'plugins-bundle-list')) {
                throw 'private directory access'
            }
            if ($old) { return Get-IrisFocus 'plugins-refresh' '刷新插件状态' $false }
            $null = Get-IrisFocus 'plugins-close' '关闭插件中心' $false
        } else {
            $null = Get-IrisFocus 'plugins-browse' '选择本地插件目录 JSON 文件' $false
            $null = Get-IrisTab 'plugins-examples' '隔离示例'
        }
        return Get-IrisTab 'plugins-refresh' '刷新插件状态'
    }

    function Test-ProfilePlugins($launcher) {
        Invoke-ProfileButton $launcher
        $page = Get-ProfileDialog '命令面板'
        $plugin = Get-ProfileResult $page '插件中心' 'palette-plugins' '插件中心'
        Invoke-ProfileButton $plugin
        $refresh = Test-ProfilePluginPage ''
        $before = $refresh.GetRuntimeId() -join '.'
        $oldClose = (Find-IrisNode 'plugins-close').GetCurrentPattern($invoke)
        Invoke-ProfileButton $refresh
        $null = Test-ProfilePluginPage $before
        Test-IrisRetired 'plugin-close' { $oldClose.Invoke() }
        $close = Get-IrisTab 'plugins-close' '关闭插件中心'
        Invoke-ProfileButton $close
        $null = Get-ProfileReturn
    }

    $playing = Get-IrisFocus 'transport' '暂停' $true
    if ($scenario -ceq 'resume') {
        # Read only. A premature Pause can cancel the pending automatic seek.
        $null = Wait-Iris 'resume' {
            $bar = Find-IrisNode 'position'
            $bar -and $bar.GetCurrentPattern($range).Current.Value -ge 14.95
        }
    }
    Invoke-IrisButton $playing
    $pause = Get-IrisFocus 'transport' '播放' $false
    $clock = Find-IrisNode 'position'
    $sample = $clock.GetCurrentPattern($range).Current
    if ($clock.Current.ControlType -ne $types::Slider -or $clock.Current.Name -cne '播放进度' -or
        $sample.Minimum -ne 0 -or $sample.Maximum -ne 40) { throw 'unexpected timeline' }
    $age = ([DateTime]::UtcNow - $player.StartTime.ToUniversalTime()).TotalSeconds
    [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
        '{0} clock {1:F3} {2} {3:F3}', $player.Id, $sample.Value, $sample.Maximum, $age)))
    if ($privateMode) {
        Test-IrisStatus 'launch-mode' '隐私窗口（实验）'
    } elseif (Find-IrisNode 'launch-mode') { throw 'mode mismatch' }

    if ($scenario -cne 'resume') {
        $target = if ($privateMode) { 25 } else { 15 }
        Test-IrisRange 'position' $target $true
        $null = Get-IrisFocus 'open-palette' '命令面板' $true
        $null = Get-IrisTab 'gallery' '图库侧栏'
        $null = Get-IrisTab 'settings' '设置'
        $launcher = Get-IrisFocus 'open-palette' '命令面板' $true
        if (!$privateMode) { $launcher = Test-ProfileSettings $launcher }
        Test-ProfilePlugins $launcher
        Test-IrisRange 'position' $target $false
        $pause = Find-IrisNode 'transport'
        if ($pause.Current.Name -cne '播放') { throw 'unexpected playback' }
    }
"""


def validate(pid, stage, output):
    """A restart must reach the saved point too soon to be ordinary playback."""
    if stage not in ("save", "private", "resume"):
        raise RuntimeError("invalid profile stage")
    rows = output.splitlines()
    clock = re.fullmatch(rf"{pid} clock ([0-9]{{1,2}}(?:\.[0-9]+)?) 40 ([0-9]{{1,3}}(?:\.[0-9]+)?)",
                         rows[2] if len(rows) >= 3 else "")
    if not clock:
        raise RuntimeError("missing profile playback clock")
    position, age = map(float, clock.groups())
    if stage == "resume":
        if not (14.95 <= position < 22 and position > age + 5):
            raise RuntimeError("missing automatic resume or ambiguous playback clock")
    elif position >= 10:
        raise RuntimeError("expected fresh playback")

    expected = [
        "transport ControlType.Button 暂停 focus=True",
        "transport ControlType.Button 播放 focus=True",
        f"clock {clock[1]} 40 {clock[2]}",
    ]
    if stage != "resume":
        private = stage == "private"
        if private:
            expected.append("launch-mode ControlType.StatusBar 隐私窗口（实验） observed")
        time = f"position ControlType.Slider 播放进度 0/{25 if private else 15}/40"
        launcher = "open-palette ControlType.Button 命令面板 focus=True"
        panel = "dialog ControlType.Window 命令面板 background=hidden"
        search = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
        settings = "palette-open_settings ControlType.Button 打开设置… focus=True"
        expected.extend([time, launcher, "gallery ControlType.Button 图库侧栏 focus=True",
                         "settings ControlType.Button 设置 focus=True", launcher])
        if not private:
            expected.extend([
                panel, search, "text open_settings", settings,
                "dialog ControlType.Window 设置 background=hidden", search, "text appearance",
                "palette-appearance ControlType.Button 外观 focus=True",
                "dialog ControlType.Window 外观 background=hidden", search,
                "appearance-theme ControlType.Button 主题 focus=True",
                "appearance-size ControlType.Button 界面大小 focus=True",
                "appearance-language ControlType.Button 语言 focus=True",
                "dialog ControlType.Window 设置 background=hidden",
                "palette-appearance ControlType.Button 外观 focus=True", "retired appearance rejected",
                "palette-back ControlType.Button 返回 focus=True", panel, settings,
                "retired settings rejected", "retired query rejected", "query restored", launcher,
            ])
        plugins = "dialog ControlType.Window 插件中心 background=hidden"
        expected.extend([panel, search, "text 插件中心", "palette-plugins ControlType.Button 插件中心 focus=True"])
        scope = "plugin-scope ControlType.StatusBar " + (
            "隐私窗口只使用内置功能，不显示普通资料的插件和授权。" if private else
            "还没有插件。无需安装插件也能打开本地视频、音频和图片。"
        )
        close = "plugins-close ControlType.Button 关闭插件中心 focus=True"
        browse = "plugins-browse ControlType.Button 选择本地插件目录 JSON 文件 focus=True"
        refresh = "plugins-refresh ControlType.Button 刷新插件状态 focus=True"
        examples = "plugins-examples ControlType.Button 隔离示例 focus=True"
        inventory = [browse, examples]
        expected.extend([plugins, scope, *([close] if private else inventory), refresh, plugins, scope])
        if not private:
            expected.extend(inventory)
        expected.extend([refresh, "retired plugin-close rejected", close, launcher, time])
    expected.append("nodes removed")
    if len(rows) != len(expected):
        raise RuntimeError(f"incomplete {stage} UIA observations")
    for index, (row, wanted) in enumerate(zip(rows, expected, strict=True), 1):
        if row != f"{pid} {wanted}":
            raise RuntimeError(f"unexpected {stage} UIA observation {index}")


def _command(command, root, env, timeout):
    try:
        report = subprocess.run(
            command, cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True,
            creationflags=subprocess.CREATE_NO_WINDOW, encoding="utf-8", errors="replace",
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        raise RuntimeError("profile probe timed out") from None
    if report.returncode or report.stderr:
        detail = report.stderr.strip()
        if re.fullmatch(r"UIA [a-z][a-z0-9_-]{0,63} line [0-9]+ [a-zA-Z]+", detail):
            raise RuntimeError(detail)
        raise RuntimeError(f"profile helper failed (exit {report.returncode})")
    return report.stdout


def _inspect(binary, root, env, profile, action):
    extra = [root / "media"] if action == "import" else []
    output = _command([binary, "--probe-profile", profile, action, *extra], root, env, 20)
    try:
        record = json.loads(output)
    except ValueError:
        raise RuntimeError("invalid profile report") from None
    fields = ("revision", "library", "progress")
    if (not isinstance(record, dict) or len(output.splitlines()) != 1
            or any(type(record.get(key)) is not int or record[key] < 0 for key in fields)
            or type(record.get("layout")) is not bool):
        raise RuntimeError("malformed profile counters")
    if record.get("resume") is not True:
        raise RuntimeError("expected automatic resume in the temporary profile")
    return {key: record[key] for key in (*fields, "layout")}


def _window(binary, root, env, profile, stage, script):
    clip = root / "media" / "clip.y4m"
    args = ["--private-window"] if stage == "private" else ["--dev-profile", profile]
    shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    player = subprocess.Popen([binary, *args, clip], cwd=root, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        helper_env = dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_STAGE=stage, IRIS_UIA_M2="1")
        output = _command([shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script],
                          root, helper_env, 45)
        if player.wait(timeout=3):
            raise RuntimeError("Iris did not close normally")
        validate(player.pid, stage, output)
        if any(root.glob("iris-next-dev-*")):
            raise RuntimeError("unreleased temporary profile")
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{stage} player timed out") from None
    except RuntimeError as error:
        raise RuntimeError(f"{stage} UIA failed ({error})") from None
    finally:
        if player.poll() is None:
            player.kill()
            player.wait(timeout=5)


def _snapshot(profile):
    # Compare the closed profile before inspecting again. Counters alone
    # would miss changes to layout files and other non-database state.
    result = {}
    pending = [profile]
    while pending:
        path = pending.pop()
        info = path.lstat()
        if getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise RuntimeError("unexpected profile link")
        if stat.S_ISDIR(info.st_mode):
            pending.extend(path.iterdir())
            content = None
        elif stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
            with path.open("rb") as stream:
                content = hashlib.file_digest(stream, "sha256").digest()
        else:
            raise RuntimeError("unexpected profile entry")
        result[path.relative_to(profile)] = (info.st_ino, info.st_mtime_ns, content)
    return result


def _write_media(root):
    directory = root / "media"
    directory.mkdir()
    clip = directory / "clip.y4m"
    base.write_clip(clip)
    # Keep the original frame rate and repeat the plates without the header.
    # Both chosen seeks are outside the first and last five seconds.
    with clip.open("r+b") as stream:
        stream.readline()
        frames = stream.read()
        for _ in range(3):
            stream.write(frames)


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("profile UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    script = helper()
    with tempfile.TemporaryDirectory(prefix="iris-profile-uia-") as temp:
        root = Path(temp).resolve()
        env = base.environment("windows", root, os.environ)
        profile = root / ("iris-next-restart-" + secrets.token_hex(16))
        _write_media(root)
        initial = _inspect(binary, root, env, profile, "init")
        if initial["library"] or initial["progress"]:
            raise RuntimeError("profile was not empty")
        imported = _inspect(binary, root, env, profile, "import")
        # The CLI verifies the one imported clip. Its raw SQLite row count
        # also includes library metadata, so compare it across launches.
        if not imported["library"] or imported["progress"] or imported["revision"] <= initial["revision"]:
            raise RuntimeError("synthetic clip was not imported")

        _window(binary, root, env, profile, "save", script)
        saved = _inspect(binary, root, env, profile, "inspect")
        if (saved["library"] != imported["library"] or saved["progress"] != 1
                or saved["revision"] <= imported["revision"]):
            raise RuntimeError("normal profile did not persist playback")

        closed = _snapshot(profile)
        _window(binary, root, env, profile, "private", script)
        if closed != _snapshot(profile) or saved != _inspect(binary, root, env, profile, "inspect"):
            raise RuntimeError("private playback modified the normal profile")

        _window(binary, root, env, profile, "resume", script)
        reopened = _inspect(binary, root, env, profile, "inspect")
        if (reopened["library"] != saved["library"] or reopened["progress"] != 1
                or reopened["revision"] < saved["revision"]):
            raise RuntimeError("unexpected history after restart")
    print("Verified Windows UIA command and plugin panels, private isolation and automatic resume")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris Next executable built with devtools")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Profile UIA launch or cleanup failed ({type(error).__name__})")
