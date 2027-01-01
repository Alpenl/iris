"""Exercise only synthetic diagnostics on an idle Windows devtools desktop.

The window, profile and clip belong to this run. No real profile, reports,
clipboard, external receiver or desktop-wide input is used.
"""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import tomllib

if __package__:
    from . import probe_feedback_uia as feedback
else:
    import probe_feedback_uia as feedback

profile = feedback.profile


def packets():
    """Independent allowlist for the UIA document. Never print the document."""
    with (Path(__file__).resolve().parents[1] / "Cargo.toml").open("rb") as stream:
        version = tomllib.load(stream)["workspace"]["package"]["version"]
    counts = {"open": 1, "play_pause": 1, "seek": 1, "switch_audio": 1,
              "under_1s": 2, "1s_to_3s": 2, "at_least_3s": 2}
    usage = dict(version=version, platform="windows", counts=dict(sorted(counts.items())))
    errors = {"errors": [dict(category=category, code=code, count=count) for category, code, count in (
        ("player", "open", 1), ("image", "image_limit", 1), ("player", "decoder", 1),
        ("player", "audio", 1), ("video", "render", 1), ("video", "surface", 2), ("player", "worker", 1),
    )]}
    # serde_json can either sort object keys or preserve insertion order.
    return {name: json.dumps(obj, separators=(",", ":"), sort_keys=sort) for name, obj, sort in (
        ("IRIS_UIA_USAGE", usage, False), ("IRIS_UIA_SORTED", usage, True), ("IRIS_UIA_ERRORS", errors, False)
    )}


ENTER = r"""
    $empty = '本窗口没有可附加的错误计数。'
    $null = Open-Feedback $false
    Invoke-Feedback 'feedback-errors' '本机诊断'
    $null = Get-FeedbackPage '本机诊断' 'back pause-errors privacy' '本机错误计数' $empty
    Invoke-Feedback 'feedback-privacy' '自动上报与隐私'
"""

RETURN = r"""
    $null = Get-FeedbackPage '本机诊断' 'back pause-errors privacy' '本机错误计数' $empty
    Send-IrisKey 27
    $null = Get-FeedbackEdit '' $false
    Send-IrisKey 27
    Test-FeedbackReturn
"""


EXERCISE = r"""
    $toggle = [System.Windows.Automation.TogglePattern]::Pattern
    function Step-Diagnostics($action) {
        if ($privateMode -or $action -cnotin 'usage', 'errors', 'sample', 'deliver', 'back', 'close') {
            throw 'wrong rehearsal action'
        }
        $page = Get-ProfileDialog '自动上报演练（仅内存）'
        if ($page.Current.AutomationId -cne 'feedback-dialog') { throw 'wrong rehearsal' }
        $doc = Wait-Iris 'memory' {
            try {
                $item = Find-IrisNode 'feedback-body' $page
                if ($item -and $item.Current.HasKeyboardFocus) { $item }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        $script:focused = $doc
        $value = $doc.GetCurrentPattern($valuePattern).Current
        if (!$value.IsReadOnly -or $doc.Current.ControlType -ne $types::Document -or
            !$doc.Current.IsKeyboardFocusable -or $doc.Current.Name -cne '本机模拟接收方') { throw 'wrong document' }
        $lines = $value.Value -split '\r?\n'
        if ($lines.Count -ne 6 -or $lines[0] -cne '开发演练。只用合成数据，不联网，不写入资料。两项各自默认关闭。' -or
            $lines[1] -cne '关闭即清除该项待发内容，再开启不会补报。返回或关闭页面即清除本次演练。') { throw 'missing notice' }
        $bits = ''
        $prefixes = '待发使用统计：', '待发自动错误摘要：', '本次接收使用统计：', '本次接收自动错误摘要：'
        for ($i = 0; $i -lt 4; $i++) {
            $line = $lines[2 + $i]
            $prefix = $prefixes[$i]
            if ($line.Equals($prefix + '无')) { $bits += '0'; continue }
            if ($i % 2) {
                if (!$line.Equals($prefix + $env:IRIS_UIA_ERRORS)) { throw 'wrong errors' }
            } elseif (!$line.Equals($prefix + $env:IRIS_UIA_USAGE) -and
                      !$line.Equals($prefix + $env:IRIS_UIA_SORTED)) { throw 'wrong usage' }
            $bits += '1'
        }
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
        $next = if ($bits.StartsWith('00')) { 'sample' } else { 'deliver' }
        $ids = foreach ($item in $page.FindAll($scope, $condition)) {
            Assert-IrisOwner $item
            if (!$item.Current.IsEnabled -or !$item.Current.IsKeyboardFocusable) { throw 'disabled control' }
            $item.Current.AutomationId
        }
        if (($ids -join ' ') -cne "feedback-back feedback-usage feedback-automatic-errors feedback-$next") {
            throw 'wrong actions'
        }
        $states = ''
        foreach ($id in 'feedback-usage', 'feedback-automatic-errors') {
            $node = Find-IrisNode $id $page
            $label = if ($id -ceq 'feedback-usage') { '使用统计' } else { '自动错误摘要' }
            if ($node.Current.Name -cne $label) { throw 'wrong switch' }
            $state = $node.GetCurrentPattern($toggle).Current.ToggleState.ToString()
            if ($state -ceq 'On') { $states += '1' }
            elseif ($state -ceq 'Off') { $states += '0' } else { throw 'unknown switch' }
        }
        [Console]::WriteLine(('{0} rehearsal {1} {2}' -f $player.Id, $states, $bits))
        if ($action -ceq 'close') { return }
        $null = Get-IrisTab 'feedback-back' '返回'
        if ($action -ceq 'back') {
            # Keep live, unused actions across page disposal. Both IDs will
            # exist again with fresh pending contents on the next visit.
            $script:oldToggle = (Find-IrisNode 'feedback-usage' $page).GetCurrentPattern($toggle)
            $script:oldDelivery = (Find-IrisNode 'feedback-deliver' $page).GetCurrentPattern($invoke)
            Send-IrisKey 27
            return
        }
        $node = Get-IrisTab 'feedback-usage' '使用统计'
        if ($action -cne 'usage') { $node = Get-IrisTab 'feedback-automatic-errors' '自动错误摘要' }
        if ($action -cin 'usage', 'errors') {
            $pattern = $node.GetCurrentPattern($toggle)
            Assert-IrisOwner $node
            if (!$node.Current.HasKeyboardFocus -or !$node.Current.IsEnabled -or
                $node.Current.AutomationId -cnotin 'feedback-usage', 'feedback-automatic-errors') { throw 'lost switch' }
            $pattern.Toggle()
            return
        }
        if ($action -cne $next) { throw 'wrong batch state' }
        $label = if ($next -ceq 'sample') { '生成合成样本' } else { '交给本机模拟接收方' }
        $button = Get-IrisTab "feedback-$next" $label
        Assert-IrisOwner $button
        if (!$button.Current.HasKeyboardFocus -or $button.Current.AutomationId -cne "feedback-$next") { throw 'lost button' }
        if ($next -ceq 'sample' -and $states -ceq '11') { Send-IrisKey 13 }
        else { Invoke-IrisButton $button }
    }
"""


MATRIX = r"""
    foreach ($action in ('sample usage sample deliver errors sample usage usage deliver sample errors errors ' +
                         'deliver usage sample deliver usage sample deliver sample back').Split(' ')) {
        Step-Diagnostics $action
    }
    $null = Get-FeedbackPage '本机诊断' 'back pause-errors privacy' '本机错误计数' $empty
    Invoke-Feedback 'feedback-privacy' '自动上报与隐私'
    Step-Diagnostics 'usage'
    Step-Diagnostics 'errors'
    Step-Diagnostics 'sample'
    Step-Diagnostics 'close'
    Test-IrisRetired 'toggle' { $oldToggle.Toggle() }
    Test-IrisRetired 'delivery' { $oldDelivery.Invoke() }
    $pause = $script:focused
"""


PEER = r"""
    Step-Diagnostics 'usage'
    Step-Diagnostics 'sample'
    Step-Diagnostics 'back'
""" + RETURN + r"""
    $firstHandle = $handle
    $firstWindow = $window
    $launcher = Get-IrisFocus 'open-palette' '命令面板' $true
    Assert-IrisOwner $launcher
    if (!$launcher.Current.HasKeyboardFocus -or $launcher.Current.AutomationId -cne 'open-palette') {
        throw 'lost palette'
    }
    Invoke-IrisButton $launcher
    $palette = Get-ProfileDialog '命令面板'
    $open = Get-ProfileResult $palette '新建隐私窗口' 'palette-toggle_privacy_mode' '新建隐私窗口'
    Assert-IrisOwner $open
    if (!$open.Current.HasKeyboardFocus -or $open.Current.AutomationId -cne 'palette-toggle_privacy_mode') {
        throw 'wrong destination'
    }
    Invoke-IrisButton $open
    $handle = Wait-Iris 'private-peer' {
        if (![IrisProbe.Window]::OwnedTransition($player.Id)) { throw 'foreign foreground' }
        $player.Refresh()
        $next = $player.MainWindowHandle
        if ($next -ne $firstHandle -and [IrisProbe.Window]::Active($next, $player.Id)) { $next }
    }
    $window = $element::FromHandle($handle)
    Assert-IrisOwner $window
    $privateMode = $true
    Test-IrisStatus 'launch-mode' '隐私窗口（实验）'
    $null = Open-Feedback $false
    Invoke-Feedback 'feedback-errors' '本机诊断'
    $null = Get-FeedbackPage '本机诊断' 'back' '本机错误计数' $empty
    foreach ($id in 'feedback-privacy', 'feedback-usage', 'feedback-automatic-errors', 'feedback-sample', 'feedback-deliver') {
        if (Find-IrisNode $id) { throw 'private consent exposed' }
    }
    foreach ($node in $window.FindAll($scope, [System.Windows.Automation.Condition]::TrueCondition)) {
        Assert-IrisOwner $node
        $value = $node.GetCurrentPropertyValue([System.Windows.Automation.ValuePattern]::ValueProperty, $true)
        foreach ($part in $node.Current.Name, $node.Current.HelpText, $value) {
            if ($part -is [string] -and $part -match '合成样本|模拟接收方|待发使用统计|待发自动错误摘要|play_pause|image_limit') {
                throw 'private content exposed'
            }
        }
    }
    [Console]::WriteLine(('{0} private peer isolated' -f $player.Id))
    Send-IrisKey 27
    $null = Get-FeedbackEdit '' $false
    Send-IrisKey 27
    Test-FeedbackReturn
"""


def section(code, start, end):
    if code.count(start) != 1 or code.count(end) != 1 or code.index(start) >= code.index(end):
        raise RuntimeError("unrecognized UIA helper")
    return code[code.index(start):code.index(end)]


def helper(stage):
    source = feedback.helper("delete")
    if source.count(feedback.DELETE) != 1:
        raise RuntimeError("unexpected feedback script")
    # Keep the existing HWND and focus checks. Exclude all unrelated
    # clipboard, draft, playback and range scenarios from execution.
    for start, end in [
        ("    function Open-IrisChapters", "    function Get-IrisDialog"),
        ("    function Get-FeedbackDraft", "    $valuePattern = [System.Windows.Automation.ValuePattern]::Pattern"),
        ("    function Get-IrisReturn" if stage == "peer" else "    function Test-IrisText",
         "    function Get-ProfileDialog"),
    ]:
        source = source.replace(section(source, start, end), "")
    if stage == "off":
        disabled = section(feedback.DELETE, "    $page = Get-ProfileDialog '自动上报与隐私'",
                           "    $null = Get-FeedbackPage '本机诊断' 'back resume-errors privacy' '本机错误计数' $empty\n"
                           "    Invoke-Feedback 'feedback-resume-errors'")
        scenario = ENTER + disabled + RETURN
    elif stage == "exercise":
        finish = "\n    $pause = Get-IrisFocus 'transport' '播放' $true\n"
        if source.count(finish) != 1:
            raise RuntimeError("unexpected end of feedback probe")
        # Close with actual pending contents. The next process must begin empty.
        source = source.replace(finish, "\n")
        scenario = ENTER + EXERCISE + MATRIX
    elif stage == "peer":
        marker = "\n'@\n\n    function Wait-Iris"
        if source.count(marker) != 1 or feedback.CHANGE.count("    $peer = $window.GetCurrentPattern") != 1:
            raise RuntimeError("unexpected peer controls")
        source = source.replace(marker, feedback.EDGES + marker)
        results = section(profile.PROFILE, "    function Get-ProfileResult", "    function Get-ProfileReturn")
        close = feedback.CHANGE[feedback.CHANGE.index("    $peer = $window.GetCurrentPattern"):]
        scenario = ENTER + EXERCISE + results + PEER + close
    else:
        raise RuntimeError("unknown diagnostics scenario")
    return source.replace(feedback.DELETE, scenario)


def expected(stage):
    """Expected focus path and observations. Bits are usage, then errors."""
    def focus(name, label):
        return f"{name} ControlType.Button {label} focus=True"

    def dialog(title):
        return f"dialog ControlType.Window {title} background=hidden"

    def step(switches, queued, received, action):
        observed = [dialog("自动上报演练（仅内存）"), f"rehearsal {switches} {queued}{received}"]
        if action == "close":
            return observed
        observed.append(focus("feedback-back", "返回"))
        if action == "back":
            return observed
        observed.append(focus("feedback-usage", "使用统计"))
        if action != "usage":
            observed.append(focus("feedback-automatic-errors", "自动错误摘要"))
        if action == "sample":
            observed.append(focus("feedback-sample", "生成合成样本"))
        if action == "deliver":
            observed.append(focus("feedback-deliver", "交给本机模拟接收方"))
        return observed

    play = focus("transport", "播放")
    help_button = focus("open-palette", "命令面板")
    guide = [help_button, dialog("命令面板"), "palette-search ControlType.Edit 搜索命令和设置 focus=True",
             "text getting started", focus("palette-guide", "帮助与入门"), dialog("帮助与入门"), "palette-search ControlType.Edit 搜索命令和设置 focus=True",
             "guide local navigation", focus("palette-feedback", "离线反馈")]
    edit = [dialog("帮助与离线反馈"), "feedback-field ControlType.Edit 反馈内容 focus=True",
            "choices cancel help pick errors details preview", "note feedback-local", "note feedback-retention"]
    diagnostic = focus("feedback-errors", "本机诊断")
    privacy = focus("feedback-privacy", "自动上报与隐私")
    counts = [dialog("本机诊断"), "feedback-body ControlType.Document 本机错误计数 focus=True"]
    notices = ["note feedback-recording", "note feedback-services", "note feedback-services-note"]
    normal = [*counts, "choices back pause-errors privacy", *notices]
    rows = [focus("transport", "暂停"), play, *guide, *edit, diagnostic, *normal, privacy]
    if stage == "exercise":
        for observation in (
            ("00", "00", "00", "sample"), ("00", "00", "00", "usage"),
            ("10", "00", "00", "sample"), ("10", "10", "00", "deliver"),
            ("10", "00", "10", "errors"), ("11", "00", "00", "sample"),
            ("11", "11", "00", "usage"), ("01", "01", "00", "usage"),
            ("11", "01", "00", "deliver"), ("11", "00", "01", "sample"),
            ("11", "11", "00", "errors"), ("10", "10", "00", "errors"),
            ("11", "10", "00", "deliver"), ("11", "00", "10", "usage"),
            ("01", "00", "00", "sample"), ("01", "01", "00", "deliver"),
            ("01", "00", "01", "usage"), ("11", "00", "00", "sample"),
            ("11", "11", "00", "deliver"), ("11", "00", "11", "sample"),
            ("11", "11", "00", "back"),
        ):
            rows += step(*observation)
        rows += [*normal, privacy, *step("00", "00", "00", "usage"), *step("10", "00", "00", "errors"),
                 *step("11", "00", "00", "sample"), *step("11", "11", "00", "close"),
                 "retired toggle rejected", "retired delivery rejected"]
    elif stage == "peer":
        hidden = "ordinary text hidden"
        rows += [
            *step("00", "00", "00", "usage"), *step("10", "00", "00", "sample"),
            *step("10", "10", "00", "back"), *normal, *edit, help_button,
            focus("open-palette", "命令面板"), dialog("命令面板"),
            "palette-search ControlType.Edit 搜索命令和设置 focus=True", "text 新建隐私窗口",
            focus("palette-toggle_privacy_mode", "新建隐私窗口"),
            "launch-mode ControlType.StatusBar 隐私窗口（实验） observed",
            *guide, *edit, hidden, diagnostic, *counts, "choices back", *notices, hidden,
            "private peer isolated", *edit, hidden, help_button, "peer closed", play,
        ]
    elif stage == "off":
        rows += [
            dialog("自动上报与隐私"), "feedback-body ControlType.Document 接收方、留存与字段示例 focus=True",
            "feedback-usage ControlType.Button 使用统计 disabled=True toggle=Off",
            "feedback-automatic-errors ControlType.Button 自动错误摘要 disabled=True toggle=Off",
            "privacy tab return", *normal, *edit, help_button, play,
        ]
    else:
        raise RuntimeError("unknown diagnostics scenario")
    return [*rows, "nodes removed"]


def validate(pid, stage, output, *, exit_code=0, temporary_profile_left=False):
    matches = output.splitlines() == [f"{pid} {row}" for row in expected(stage)]
    if exit_code:
        # UIA nodes can disappear even when the process crashes during teardown.
        # Report only the Windows process status and two closed observations.
        raise RuntimeError(
            f"Iris did not close normally exit=0x{exit_code & 0xffffffff:08X} "
            f"observations_match={matches} temporary_profile_left={temporary_profile_left}"
        )
    if not matches:
        raise RuntimeError("unexpected diagnostics UIA observations")
    if temporary_profile_left:
        raise RuntimeError("unreleased temporary profile")


def window(binary, root, env, fixture, stage):
    script = helper(stage)
    child = dict(env, IRIS_DEV_DIAGNOSTICS="memory") if stage != "off" else env
    shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script]
    if len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2 >= 32767:
        raise RuntimeError("diagnostics UIA command too long")
    player = subprocess.Popen([binary, "--dev-profile", fixture, root / "media/clip.y4m"], cwd=root, env=child,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        probe = dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1", **packets())
        output = profile._command(command, root, probe, 90)
        exit_code = player.wait(timeout=3)
        validate(player.pid, stage, output, exit_code=exit_code,
                 temporary_profile_left=any(root.glob("iris-next-dev-*")))
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{stage} diagnostics player timed out") from None
    except RuntimeError as error:
        raise RuntimeError(f"{stage} diagnostics UIA failed ({error})") from None
    finally:
        if player.poll() is None:
            player.kill()
            player.wait(timeout=5)


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("diagnostics UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-diagnostics-uia-") as temp:
        root = Path(temp).resolve()
        env = profile.base.environment("windows", root, os.environ)
        fixture = root / ("iris-next-restart-" + secrets.token_hex(16))
        profile._write_media(root)
        initial = profile._inspect(binary, root, env, fixture, "init")
        if initial["library"] or initial["progress"]:
            raise RuntimeError("expected a clean profile")
        for stage in ("exercise", "peer", "off"):
            window(binary, root, env, fixture, stage)
            if Path("iris-next/feedback-draft.json") in profile._snapshot(fixture):
                raise RuntimeError("unexpected manual feedback draft")
    print("Verified memory-only diagnostics, independent revocation, restart, private peer and disabled defaults")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="Iris Next executable built with devtools")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Diagnostics UIA launch or cleanup failed ({type(error).__name__})")
