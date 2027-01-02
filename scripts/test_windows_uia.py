"""The Windows UIA probe must fail closed, even on hosts with no desktop."""
import json
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_feedback_uia as feedback
    from . import probe_windows_uia as probe
else:
    import probe_feedback_uia as feedback
    import probe_windows_uia as probe


OBSERVATIONS = """\
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 volume ControlType.Slider 音量 0/37/100
42 position ControlType.Slider 播放进度 0/1.5/10
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 dialog ControlType.Window 跳转到指定时间 background=hidden
42 seek-field ControlType.Edit 跳转时间 focus=True
42 text 时间
42 text 00:08
42 jump-accept ControlType.Button 跳转 focus=True
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 position ControlType.Slider 播放进度 0/8/10
42 dialog ControlType.Window 跳转到指定时间 background=hidden
42 seek-field ControlType.Edit 跳转时间 focus=True
42 retired cancel rejected
42 jump-cancel ControlType.Button 取消 focus=True
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 transport ControlType.Button 播放 focus=True
42 transport ControlType.Button 暂停 focus=True
42 clock advanced
42 nodes removed
"""


M2_ROWS = """\
42 transport ControlType.Button 播放 focus=True
42 input-status ControlType.StatusBar 1/2  已选媒体  Iris 红 蓝 #1.y4m observed
42 position ControlType.Slider 播放进度 0/1.5/10
42 transport ControlType.Button 播放 focus=True
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 position ControlType.Slider 播放进度 focus=True
42 mute ControlType.Button 静音 focus=True
42 volume ControlType.Slider 音量 focus=True
42 volume ControlType.Slider 音量 0/42/100
42 position ControlType.Slider 播放进度 0/1.5/10
42 subtitle-settings ControlType.Button 字幕与同步 focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 dialog ControlType.Window 音轨与音画同步 background=hidden
42 audio-boost ControlType.Button 开启音量增益（上限 200%） focus=True
42 audio-boost ControlType.Button 关闭音量增益（上限 100%） focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 volume ControlType.Slider 音量 0/42/200
42 volume ControlType.Slider 音量 0/137/200
42 volume ControlType.Slider 音量 focus=True
42 subtitle-settings ControlType.Button 字幕与同步 focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 dialog ControlType.Window 音轨与音画同步 background=hidden
42 audio-boost ControlType.Button 关闭音量增益（上限 100%） focus=True
42 retired audio-boost rejected
42 audio-boost ControlType.Button 开启音量增益（上限 200%） focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 volume ControlType.Slider 音量 0/100/100
42 volume ControlType.Slider 音量 0/42/100
42 volume ControlType.Slider 音量 focus=True
42 subtitle-settings ControlType.Button 字幕与同步 focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 speed-options ControlType.Button 播放速度设置 focus=True
42 more ControlType.Button 更多 focus=True
42 screen ControlType.Button 全屏 focus=True
42 open-palette ControlType.Button 命令面板 focus=True
42 settings ControlType.Button 设置 focus=True
42 tools ControlType.Button 展开右栏 focus=True
42 pin-window ControlType.Button 窗口置顶 focus=True
42 transport ControlType.Button 播放 focus=True
42 mute ControlType.Button 静音 focus=True
42 mute ControlType.Button 取消静音 focus=True
42 volume ControlType.Slider 音量 0/42/100
42 input-status ControlType.StatusBar 2/2  已选媒体  Iris 章节 #2.mka observed
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 retired transport rejected
42 retired volume rejected
42 retired mute rejected
42 volume ControlType.Slider 音量 0/42/100
42 mute ControlType.Button 取消静音 focus=True
42 mute ControlType.Button 静音 focus=True
42 position ControlType.Slider 播放进度 0/1.5/18
42 more ControlType.Button 更多 focus=True
42 dialog ControlType.Window 更多 background=hidden
42 chapter-position ControlType.StatusBar 第 1 章，共 3 章 observed
42 next-chapter ControlType.Button 下一章 focus=True
42 chapter-position ControlType.StatusBar 第 2 章，共 3 章 observed
42 chapter-position ControlType.StatusBar 第 3 章，共 3 章 observed
42 next-chapter ControlType.Button 下一章 disabled=True
42 prev-chapter ControlType.Button 上一章 focus=True
42 chapter-position ControlType.StatusBar 第 2 章，共 3 章 observed
42 more ControlType.Button 更多 focus=True
42 position ControlType.Slider 播放进度 0/6/18
42 retired chapter rejected
42 input-status ControlType.StatusBar 1/2  已选媒体  Iris 红 蓝 #1.y4m observed
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 volume ControlType.Slider 音量 0/42/100
42 input-status ControlType.StatusBar 2/2  已选媒体  Iris 章节 #2.mka observed
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 more ControlType.Button 更多 focus=True
42 dialog ControlType.Window 更多 background=hidden
42 chapter-position ControlType.StatusBar 第 1 章，共 3 章 observed
42 more ControlType.Button 更多 focus=True
"""
M2_OBSERVATIONS = OBSERVATIONS.replace("42 nodes removed", M2_ROWS + "42 nodes removed")


def local_observations(private):
    """Independent ordered examples from the public controls on a clean launch."""
    play = "transport ControlType.Button 播放 focus=True"
    launcher = "open-palette ControlType.Button 命令面板 focus=True"
    palette = "dialog ControlType.Window 命令面板 background=hidden"
    account_button = "palette-account ControlType.Button 账号与同步 focus=True"
    account = "dialog ControlType.Window 账号与同步 background=hidden"
    search = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
    opened = [palette, search, "text guest sync", account_button, account]
    pause = "palette-local-recording ControlType.Button 暂停本窗口的错误计数 focus=True"
    resume = "palette-local-recording ControlType.Button 恢复本窗口的错误计数 focus=True"
    back = [palette, account_button, launcher]
    rows = ["transport ControlType.Button 暂停 focus=True", play]
    if private:
        rows += ["launch-mode ControlType.StatusBar 隐私窗口（实验） observed",
                 launcher, *opened, "local private"]
    else:
        rows += [
            launcher, *opened, "local recording", search, "text 本机诊断", pause, resume, account,
            "local paused", *back, *opened, "local paused", search, "text 本机诊断", resume, pause, account,
            "local recording", "retired pause-recording rejected", *back, *opened, "local recording",
        ]
    rows += [
        search, "text 离线反馈", "palette-feedback ControlType.Button 离线反馈 focus=True",
        "dialog ControlType.Window 帮助与离线反馈 background=hidden",
        "feedback-field ControlType.Edit 反馈内容 focus=True", "local empty feedback",
        launcher, "retired account-feedback rejected",
    ]
    rows += [palette] if private else [*opened, "local recording"]
    rows += [
        search, "text 插件中心", "palette-plugins ControlType.Button 插件中心 focus=True",
        "dialog ControlType.Window 插件中心 background=hidden",
    ]
    close = "plugins-close ControlType.Button 关闭插件中心 focus=True"
    if private:
        rows += ["plugin-scope ControlType.StatusBar 隐私窗口只使用内置功能，不显示普通资料的插件和授权。", close]
    else:
        rows += [
            "plugin-scope ControlType.StatusBar 还没有插件。无需安装插件也能打开本地视频、音频和图片。",
            "plugins-browse ControlType.Button 选择本地插件目录 JSON 文件 focus=True",
            "plugins-examples ControlType.Button 隔离示例 focus=True",
        ]
    rows += ["plugins-refresh ControlType.Button 刷新插件状态 focus=True", close,
             "dialog ControlType.Window 插件中心 background=hidden"]
    if not private:
        inspect = "plugins-bundle-inspect ControlType.Button 核验随附包，查看来源和权限状态，不安装或运行插件 focus=True"
        rows += [
            "plugins-offline-open ControlType.Button 选择离线插件包，核验独立签名审批后再确认安装或更新 focus=True",
            inspect, "dialog ControlType.Window 随附包核验 background=hidden",
            "bundle iris.guides 0.0.7 ControlType.Group focus=True approval=missing install=denied grants=none running=no",
            "bundle iris.webdav 0.0.13 ControlType.Group focus=True approval=missing install=denied grants=none running=no",
            "plugins-refresh ControlType.Button 返回插件列表 focus=True",
            "dialog ControlType.Window 插件中心 background=hidden", inspect, "retired bundle-list rejected",
        ]
    rows += ["local private inventory" if private else "local offline inventory", launcher, play, "nodes removed"]
    return "".join(f"42 {row}\n" for row in rows)


class WindowsUIATests(unittest.TestCase):
    def test_shortcuts_use_only_the_existing_owned_keys_and_bounded_media_clicks(self):
        code = probe.shortcut_helper(importing=False)
        self.assertNotRegex(code, r"(?i)SendKeys|SendInput|keybd_event|RootElement|FocusedElement|"
                                  r"SetForegroundWindow|AttachThreadInput|GetDesktopWindow|CopyFromScreen|"
                                  r"mouse_event|SetCursorPos|GetCursorPos|EnumWindows|GetDC\(|#32770")
        self.assertEqual(code.count("PostMessageW(hwnd,"), 5)
        for expected in ["GetForegroundWindow() == hwnd", "GetWindowThreadProcessId(hwnd, out owner)",
                         "GetClientRect(hwnd, out current)", "owner == pid", "rect.bottom < 320",
                         "Send-IrisKey 37", "Test-IrisRetired 'conflict'",
                         "单击画面    播放或暂停 → 未设置", "双击画面    切换全屏 → 打开命令面板（替换原手势）",
                         "Test-IrisRetired 'gesture'", "Test-IrisRange 'position'", "Wait-Iris 'advancing'",
                         "Get-ProfileResult", "Stop-Clip", "Click-Stage 1", "Click-Stage 2"]:
            self.assertIn(expected, code)
        self.assertNotIn("ClickStage", probe.UIA)
        self.assertNotIn("导入快捷键", code)
        self.assertLess(len(subprocess.list2cmdline(["powershell", "-Command", code])), 32000)

    def test_shortcut_import_rejects_an_outdated_or_unpinned_system_picker(self):
        for api, picker in (("", ""), ("GetForegroundWindow", "Assert-Picker"), ("unsafe", "Add-Album")):
            with self.assertRaises(RuntimeError):
                probe._import_picker(api, picker)

    def test_shortcut_file_picker_checks_the_combo_item_during_discovery_and_again_before_use(self):
        if __package__:
            from . import probe_library_uia as library
        else:
            import probe_library_uia as library
        code = probe.shortcut_helper(importing=True)
        for proof in ('else if (FileNameEdit(child))', '!FileNameEdit(field)', 'Control(child, 1152, "Edit")',
                      '!Ours(child, pid) || !IsChild(popup, child)', '!Kind(child, "Edit")',
                      'IntPtr combo = GetParent(child)', '!Control(combo, 1148, "ComboBox")',
                      'GetComboBoxInfo(combo, ref data) && data.combo == combo && data.item == child',
                      'if (field != IntPtr.Zero) invalid = true;', 'ok != button || field != edit',
                      '$info.AutomationId -cne [string]$picker.EditId',
                      '[long]$info.NativeWindowHandle -ne $picker.Edit.ToInt64()',
                      'Compare($entry, $element::FromHandle($picker.Edit))'):
            self.assertIn(proof, code)
        self.assertIn('if (GetDlgCtrlID(child) == 1148)\nreturn Control(GetParent(combo), 1148, "ComboBoxEx32");', code)
        self.assertNotIn('Control(child, 1001, "Edit")', code)
        self.assertNotIn("GetComboBoxInfo", library.PICKER_API + probe.shortcut_helper(importing=False))
        for guard in ('Control(child, 1152, "Edit")', 'Control(field, 1152, "Edit")', 'GetDlgCtrlID(child) == id',
                      'if (field != IntPtr.Zero) invalid = true;', 'ok != button || field != edit'):
            with self.subTest(guard=guard), self.assertRaises(RuntimeError):
                probe._keymap_api(library.PICKER_API.replace(guard, "true"))
        for guard in ("$peers.Count -ne 1", "$entry = $peers[0]",
                      "$info.AutomationId -cne '1152'", "[long]$info.NativeWindowHandle -ne $picker.Edit.ToInt64()",
                      "Compare($entry, $element::FromHandle($picker.Edit))"):
            with self.subTest(guard=guard), self.assertRaises(RuntimeError):
                probe._import_picker(library.PICKER_API, library.PICKER.replace(guard, "$true"))

    def test_shortcut_scope_error_requires_the_unique_palette_status(self):
        code = probe.shortcut_helper(importing=True)
        for proof in ("AutomationIdProperty,'palette-status'", "$statuses.Count -gt 1",
                      "Assert-IrisOwner $statuses[0]", "$statuses[0].Current.ControlType -ne $types::StatusBar",
                      "方案或内容类别不匹配。请使用同一方案，在对应类别下导入或导出。"):
            self.assertIn(proof, code)

    def test_shortcut_import_accepts_exactly_the_three_focused_cmb13_pane_proxies(self):
        code = probe.shortcut_helper(importing=True)
        for proof in ('EditId != 1148 || !Focused() || !FileNameEdit(edit)',
                      'hwnd == edit ? 1 : hwnd == combo ? 2 : hwnd == GetParent(combo) ? 4 : 0',
                      'if ($picker.EditId -eq 1148)', 'if ($peers.Count -ne 3)', 'foreach ($peer in $peers)',
                      '$part = $picker.FocusPart($hw)', '!$part -or ($bits -band $part)',
                      '$v.ProcessId -ne $player.Id', "$v.ControlType -ne $types::Pane -or $v.AutomationId -cne '1148'",
                      '$v.IsKeyboardFocusable -or !$v.HasKeyboardFocus -or !$v.IsEnabled -or $v.IsOffscreen',
                      'Compare($peer, $element::FromHandle($hw))', '$bits = $bits -bor $part',
                      'if ($part -eq 1) { $entry = $peer }', '$bits -ne 7 -or !$entry -or !$picker.Focused()',
                      "if ($peers.Count -ne 1) { throw 'ambiguous focus' }"):
            self.assertIn(proof, code)
        self.assertLess(code.index('$bits -ne 7'), code.index('Compare($entry, $element::FromHandle($picker.Edit))'))
        self.assertNotIn('__IRIS_SINGLE_PEER__', code)

    def test_shortcut_picker_is_bound_to_one_exact_generated_map_and_review(self):
        if __package__:
            from . import probe_library_uia as library
        else:
            import probe_library_uia as library
        self.assertEqual(json.loads(probe.SHORTCUT_FILE), {
            "scheme": "iris_default", "scope": "video", "overrides": {"toggle_pause": "left"},
            "gestures": {"video": {"middle_click": "toggle_mute"}},
        })
        if not hasattr(library, "prepare_picker_home"):
            # Older trees have only the original folder dialog. Explicitly
            # require a failure before the first window rather than using it.
            with self.assertRaisesRegex(RuntimeError, "owner-pinned"):
                probe.shortcut_helper(importing=True)
            return
        code = probe.shortcut_helper(importing=True)
        self.assertLess(len(subprocess.list2cmdline(["powershell", "-Command", code])), 32000)
        self.assertNotRegex(code, r"(?i)SetForegroundWindow|SetCursorPos|SendKeys|SendInput|RootElement|"
                                  r"FocusedElement|ClickStage|gallery-add|将此文件夹的媒体加入资料库|Add-Album")
        for expected in ("Ours(main, pid)", "Active(popup, pid)", "GetWindow(popup, 4) == main",
                         "GetLastActivePopup(main) == popup", "GetLastActivePopup(main) == main",
                         "GetWindowThreadProcessId", "EqualsText(ok, prompt)", "Read-FolderField 'post'",
                         "$picker.Matches($fixture)", "$picker.Modified()", "$picker.Closed()",
                         "$picker.Same($prior.controls)", "$popup, '预览导入'", "FileAttributes]::ReparsePoint",
                         "DriveType.ToString() -cne 'Fixed'", "'keys','video.json'", probe.SHORTCUT_FILE,
                         "[IO.File]::Open($fixture, 'Open', 'Read', 'Read')", "导入将替换视频快捷键和手势。",
                         "系统或界面保留", "toggle_pause space", "中键 切换静音", "← → Space"):
            self.assertIn(expected, code)
        self.assertEqual(code.count("$picker.Accept($fixture)"), 1)
        self.assertEqual(code.count("$picker.Write($fixture)"), 1)
        self.assertLess(code.index("$picker.Write($fixture)"), code.index("$picker.Accept($fixture)"))
        self.assertLess(code.index("$picker.Accept($fixture)"), code.index("Read-KeyReview '预览导入'"))
        for token in ("Ours(main, pid)", "Active(popup, pid)", "GetLastActivePopup(main) == popup",
                      "EqualsText(ok, prompt)", "Modified() && Matches(path)"):
            with self.subTest(token=token), self.assertRaises(RuntimeError):
                probe._import_picker(library.PICKER_API.replace(token, "true"), library.PICKER)
        for token in ("$picker.Same($prior.controls)", "$picker.Write($album)", "$picker.Accept($album)",
                      "Read-FolderField 'pre'", "Read-FolderField 'post'", "$picker.Closed()"):
            with self.subTest(token=token), self.assertRaises(RuntimeError):
                probe._import_picker(library.PICKER_API, library.PICKER.replace(token, "$true"))

    def test_shortcut_observations_reject_an_old_window_reordered_controls_and_missing_proof(self):
        for importing in (True, False):
            expected = probe.shortcut_observations(importing=importing)
            rows = [f"73 {line}" for line in expected]
            self.assertEqual(expected[-1], "nodes removed")
            self.assertEqual(expected.count("shortcut advanced"), 1)
            self.assertEqual(expected.count("keymap picked 音频快捷键"), int(importing))
            self.assertEqual(expected.count("wrong category rejected"), int(importing))
            self.assertEqual(expected.count("keymap picked 视频快捷键"), int(importing))
            self.assertEqual(expected.count("retired gesture rejected"), int(not importing))
            self.assertEqual(expected.count("retired conflict rejected"), int(not importing))
            self.assertEqual(expected.count("text 中键 切换静音"), int(importing))
            self.assertEqual(expected.count("palette-apply ControlType.Button 确认应用 focus=True"), 2 if importing else 3)
            probe._compare(73, "\n".join(rows), expected)
            for i in range(len(rows)):
                for bad in (rows[:i] + rows[i + 1:], rows[:i] + rows[i:i + 1] + rows[i:],
                            rows[:i] + ["74 " + expected[i]] + rows[i + 1:]):
                    with self.subTest(importing=importing, row=i), self.assertRaises(RuntimeError):
                        probe._compare(73, "\n".join(bad), expected)
            rows[-3], rows[-2] = rows[-2], rows[-3]
            with self.assertRaises(RuntimeError):
                probe._compare(73, "\n".join(rows), expected)

    def test_shortcut_modes_are_mutually_exclusive_before_starting_a_player(self):
        with patch.object(probe.sys, "platform", "win32"), patch.object(probe, "_window") as launch:
            for mode in ({"m2": True}, {"local_accessibility": True}, {"shortcut_import": True}):
                with self.assertRaises(RuntimeError):
                    probe.run(self.binary, shortcuts=True, **mode)
            launch.assert_not_called()

    def test_local_tree_rejects_missing_reordered_or_cross_window_observations(self):
        for private in (False, True):
            output = local_observations(private)
            probe.validate_local(42, output, private=private)
            rows = output.splitlines()
            for i, row in enumerate(rows):
                for replacement in ([], [row, row], ["43" + row[2:]]):
                    with self.subTest(private=private, i=i), self.assertRaises(RuntimeError):
                        probe.validate_local(42, "\n".join(rows[:i] + replacement + rows[i + 1:]), private=private)
            for other in (local_observations(not private), OBSERVATIONS, M2_OBSERVATIONS,
                          output.replace("background=hidden", "background=visible"),
                          output.replace("focus=True", "focus=False"), output.replace("ControlType.Edit", "ControlType.Text"),
                          output.replace("local empty feedback", "unreviewed private contents")):
                with self.assertRaises(RuntimeError) as error:
                    probe.validate_local(42, other, private=private)
                self.assertNotIn("unreviewed private contents", str(error.exception))
        for before, after in (
            ("local paused", "local recording"),
            ("恢复本窗口的错误计数", "暂停本窗口的错误计数"),
            ("retired pause-recording rejected", "retired pause-recording accepted"),
            ("plugins-offline-open", "plugins-install-review"),
            ("plugins-bundle-inspect", "plugins-offline-open"),
            ("iris.guides 0.0.7", "iris.guides 0.0.8"),
            ("iris.webdav 0.0.13", "iris.guides 0.0.7"),
            ("ControlType.Group", "ControlType.Button"),
            ("approval=missing", "approval=valid"),
            ("install=denied", "install=available"),
            ("grants=none", "grants=all"),
            ("running=no", "running=yes"),
            ("retired bundle-list rejected", "retired bundle-list accepted"),
        ):
            with self.subTest(before=before), self.assertRaises(RuntimeError):
                probe.validate_local(42, local_observations(False).replace(before, after), private=False)

    def test_recording_remount_is_read_only_and_owner_bound(self):
        script = probe.local_helper(private=False)
        start = script.index("function Read-LocalRecording")
        read = script[start:script.index("function Invoke-LocalButton", start)]
        for part in ("Assert-IrisOwner $window", "$nodes.Count -gt 1", "$null -eq $owner",
                     "$owner -ne $player.Id", "ElementNotAvailableException", "Assert-IrisOwner $button",
                     "$info.AutomationId -cne $id", "$info.Name -cne $label", "$types::Button",
                     "!$info.IsKeyboardFocusable", "!$info.HasKeyboardFocus", "!$info.IsEnabled"):
            self.assertIn(part, read)
        self.assertIn("$script:focused = $button", read)
        self.assertNotRegex(read, r"\.Invoke\(|SetFocus|Send-IrisKey|Invoke-IrisButton")
        for button, label in (("old", "start"), ("resume", "stop")):
            self.assertEqual(script.count(f"Invoke-LocalButton ${button}"), 1)
            self.assertEqual(script.count(f"Read-LocalRecording ${label}"), 1)

    def test_local_helper_only_acts_on_the_owned_account_and_launcher(self):
        for private in (False, True):
            script = probe.local_helper(private=private)
            self.assertNotRegex(script, r"(?i)SendKeys|SendInput|RootElement|FocusedElement|SetForegroundWindow|"
                                        r"GetDesktopWindow|CopyFromScreen|Clipboard|Start-Process|Invoke-WebRequest")
            self.assertIn("GetForegroundWindow() == hwnd", script)
            self.assertIn("Assert-IrisOwner $button", script)
            self.assertIn("使用统计未启用。自动错误摘要未启用。", script)
            self.assertIn("本机诊断不记录。", script)
            self.assertIn("Get-IrisTab 'plugins-offline-open'", script)
            self.assertIn("Test-LocalButtons $inventory 'plugins-refresh plugins-close'", script)
            self.assertNotIn("Test-LocalButtons $window", script)
            self.assertIn("Test-IrisRetired 'pause-recording'", script)
            allowed = script.partition("function Invoke-LocalButton")[2].partition("function ")[0]
            self.assertIn("'palette-account'", allowed)
            self.assertIn("$privateMode", allowed)
            self.assertNotRegex(allowed, r"'plugins-|feedback-|palette-sources|palette-feed'")
            self.assertLess(len(script.encode("utf-16-le")) // 2, 32000)
        with patch.object(feedback.profile, "PROFILE", "    function Get-ProfileDialog"):
            with self.assertRaises(RuntimeError):
                probe.local_helper(private=False)

    def test_bundle_check_uses_only_two_read_only_actions_and_real_focus(self):
        script = probe.local_helper(private=False)
        allow = script.split("function Invoke-BundleButton", 1)[1].split("function Read-LocalBundle", 1)[0]
        self.assertIn("Assert-IrisOwner $button", allow)
        self.assertIn("$privateMode -or !$info.HasKeyboardFocus", allow)
        self.assertIn("$info.AutomationId -ceq 'plugins-bundle-inspect'", allow)
        self.assertIn("$info.AutomationId -ceq 'plugins-refresh' -and $info.Name -ceq '返回插件列表'", allow)
        self.assertNotRegex(allow, r"plugins-(offline|install|browse|examples|close)")
        read = script.split("function Read-LocalBundle", 1)[1].split("function Test-LocalBundles", 1)[0]
        for check in ("Assert-IrisOwner $list", "HasKeyboardFocusProperty", "Assert-IrisOwner $row",
                      "$types::Group", "IsKeyboardFocusable", "TryGetCurrentPattern($invoke",
                      "缺少匹配的官方签名审批，拒绝安装", "未安装此包，未授权，未运行", "-cne $expected"):
            self.assertIn(check, read)
        self.assertNotIn("Write-IrisNode", read)
        flow = script.split("function Test-LocalBundles", 1)[1].split("$valuePattern =", 1)[0]
        self.assertNotRegex(flow, r"SetFocus|Send-IrisKey (?!9\b)|Invoke-IrisButton|\.Invoke\(")
        order = [
            "Get-IrisTab 'plugins-bundle-inspect'", "Invoke-BundleButton $button",
            "Get-ProfileDialog '随附包核验'", "Test-LocalButtons $page 'plugins-refresh plugins-close'",
            "Read-LocalBundle $list 'iris.guides' '0.0.7'", "Send-IrisKey 9",
            "Read-LocalBundle $list 'iris.webdav' '0.0.13'", "Get-IrisTab 'plugins-refresh' '返回插件列表'",
            "Invoke-BundleButton $back", "Get-ProfileDialog '插件中心'",
            "Get-IrisFocus 'plugins-bundle-inspect' $bundleLabel $false", "Test-IrisRetired 'bundle-list'",
        ]
        offsets = [flow.index(item) for item in order]
        self.assertEqual(offsets, sorted(offsets))
        self.assertNotIn("bundle iris.", local_observations(True))
        self.assertNotRegex(script, r"Invoke-\w+ .*plugins-offline-open|Send-IrisKey 13\b")

    def test_bundle_expectations_cover_both_original_index_digests(self):
        package_index = Path(__file__).resolve().parents[1] / "Resources/Plugins/index.json"
        original = json.loads(package_index.read_bytes())["packages"]
        rows = re.findall(r"Read-LocalBundle \$list '([^']+)' '([^']+)' '[^']+' '([^']+)' '([^']+)'",
                          probe.local_helper(private=False))
        self.assertEqual(len(rows), 2)
        for record, (identity, version, archive, content) in zip(original, rows, strict=True):
            self.assertEqual((identity, version), (record["id"], record["version"]))
            for text, field in ((archive, "sha256"), (content, "content_sha256")):
                self.assertRegex(text, r"^[a-f0-9]{16}( [a-f0-9]{16}){3}$")
                self.assertEqual(text.replace(" ", ""), record[field])
        normal = local_observations(False).splitlines()
        first = next(i for i, line in enumerate(normal) if "bundle iris.guides" in line)
        normal[first], normal[first + 1] = normal[first + 1], normal[first]
        with self.assertRaises(RuntimeError):
            probe.validate_local(42, "\n".join(normal), private=False)
        private = local_observations(True).replace("42 local private inventory", normal[first])
        with self.assertRaises(RuntimeError):
            probe.validate_local(42, private, private=True)

    def test_local_windows_are_disposable_and_fail_before_starting_a_later_scenario(self):
        for fault in (None, "timeout", "foreground", "cross-window", "leaked", "restart"):
            with self.subTest(fault=fault):
                self._exercise_local(fault)

    def _exercise_local(self, fault):
        players, roots = [], []

        def start(command, **kwargs):
            private = bool(players)
            self.assertLess(len(players), 2)
            self.assertFalse(any(root.exists() for root in roots))
            root = kwargs["cwd"]
            self.assertNotIn(root, roots)
            roots.append(root)
            clip = root / "Iris 红 蓝 #1.y4m"
            self.assertTrue(clip.read_bytes().startswith(b"YUV4MPEG2 "))
            self.assertEqual(command, [self.binary, "--private-window", clip] if private else [self.binary, clip])
            for name in ("HOME", "USERPROFILE", "TMP", "TEMP", "APPDATA", "LOCALAPPDATA"):
                self.assertEqual(Path(kwargs["env"][name]), root)
            self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
            player = MagicMock(pid=42 + len(players))
            player.poll.return_value = None if fault in ("timeout", "foreground") else 0
            player.wait.return_value = 0
            players.append(player)
            return player

        def execute(command, **kwargs):
            private = len(players) == 2
            self.assertEqual(command[0], self.binary.parent / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(command[-1], probe.local_helper(private=private))
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], str(players[-1].pid))
            self.assertEqual(kwargs["env"]["IRIS_UIA_M2"], "1")
            self.assertEqual(kwargs["cwd"], roots[-1])
            if fault == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="", stderr="sensitive-sample")
            if fault == "leaked":
                (roots[-1] / "iris-next-dev-left").mkdir()
            output = local_observations(private)
            if private and fault != "cross-window":
                output = output.replace("42 ", "43 ")
            return subprocess.CompletedProcess(command, 0, stdout=output, stderr="")

        ambient = {"SYSTEMROOT": str(self.binary.parent), "IRIS_UIA_PID": "1", "IRIS_DATA_DIR": "sensitive-sample"}
        with patch.dict(probe.os.environ, ambient), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=start), patch.object(subprocess, "run", side_effect=execute), \
             patch.object(feedback, "run") as restart, patch("builtins.print") as printed:
            if fault == "restart":
                restart.side_effect = RuntimeError("failed draft recheck")
            if fault:
                with self.assertRaises(RuntimeError) as error:
                    probe.run(self.binary, local_accessibility=True)
                self.assertNotIn("sensitive-sample", str(error.exception))
                printed.assert_not_called()
            else:
                probe.run(self.binary, local_accessibility=True)
                printed.assert_called_once()
            if fault in (None, "restart"):
                restart.assert_called_once_with(self.binary)
            else:
                restart.assert_not_called()
        self.assertFalse(any(root.exists() for root in roots))
        self.assertEqual(len(players), 2 if fault in (None, "restart", "cross-window") else 1)
        for player in players:
            if fault in ("timeout", "foreground"):
                player.kill.assert_called_once_with()
            else:
                player.kill.assert_not_called()
            player.wait.assert_called()

    def test_requires_own_tree_in_order_and_fresh_control_results(self):
        probe.validate(42, OBSERVATIONS)
        rows = OBSERVATIONS.splitlines()
        for index, row in enumerate(rows):
            for replacement in ([], [row, row]):
                with self.subTest(row=row), self.assertRaises(RuntimeError):
                    probe.validate(42, "\n".join(rows[:index] + replacement + rows[index + 1:]))
        for before, after in (
            ("42 transport", "7 transport"), ("ControlType.Button", "ControlType.Text"),
            ("跳转时间", "other-user-data"), ("focus=True", "focus=False"),
            ("background=hidden", "background=visible"), ("0/37/100", "0/37/37"),
            ("0/8/10", "0/1.5/10"), ("text 时间", "text "), ("text 00:08", "text 时间"),
            ("retired cancel rejected", "cancel accepted"), ("nodes removed", "window closed"),
            ("clock advanced", "clock stalled"),
        ):
            with self.subTest(before=before), self.assertRaises(RuntimeError) as error:
                probe.validate(42, OBSERVATIONS.replace(before, after, 1))
            self.assertNotIn(after, str(error.exception))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "iris-probe: backend windows hardware\niris-probe: paused once\n")
        with self.assertRaises(RuntimeError):
            probe.validate(43, OBSERVATIONS)

    def test_m2_requires_the_complete_original_run_and_each_new_observation_in_order(self):
        probe.validate(42, M2_OBSERVATIONS, m2=True)
        rows = M2_OBSERVATIONS.splitlines()
        for index, row in enumerate(rows):
            with self.subTest(index=index), self.assertRaises(RuntimeError):
                probe.validate(42, "\n".join(rows[:index] + rows[index + 1:]), m2=True)
        for wrong in (OBSERVATIONS, M2_ROWS, M2_OBSERVATIONS + M2_ROWS):
            with self.assertRaises(RuntimeError):
                probe.validate(42, wrong, m2=True)
        with self.assertRaises(RuntimeError):
            probe.validate(42, M2_OBSERVATIONS)

        for before, after in (
            ("42 input-status", "7 input-status"), ("pin-window", "settings"),
            ("取消静音", "静音"), ("0/42/200", "0/42/100"), ("0/100/100", "0/137/100"),
            ("0/137/200", "0/100/200"), ("0/42/100", "0/37/100"),
            ("2/2  已选媒体", "2/2  待选媒体"), ("第 3 章", "第 2 章"),
            ("0/6/18", "0/12/18"), ("disabled=True", "disabled=False"),
            ("更多 background=hidden", "更多 background=visible"), ("StatusBar", "Text"),
            ("retired chapter rejected", "retired chapter accepted"),
        ):
            with self.subTest(before=before), self.assertRaises(RuntimeError):
                probe.validate(42, M2_OBSERVATIONS.replace(before, after, 1), m2=True)
        for left, right in (("mute", "volume"), ("subtitle-settings", "audio-settings"),
                            ("speed-options", "more"), ("next-chapter", "prev-chapter"),
                            ("open-palette", "settings"), ("settings", "tools"), ("tools", "pin-window")):
            first = next(i for i, row in enumerate(rows) if f" {left} " in row and "focus=True" in row)
            second = next(i for i, row in enumerate(rows) if f" {right} " in row and "focus=True" in row)
            shuffled = rows.copy()
            shuffled[first], shuffled[second] = shuffled[second], shuffled[first]
            with self.subTest(left=left), self.assertRaises(RuntimeError):
                probe.validate(42, "\n".join(shuffled), m2=True)

    def test_keys_are_confined_to_the_active_player_and_its_owned_tree(self):
        # The offline suite cannot run a UIA provider. Guard against wiring it
        # to a global keyboard API or an unscoped desktop lookup instead.
        script = probe.UIA
        self.assertNotRegex(script, r"(?i)SendKeys|SendInput|keybd_event|RootElement|FocusedElement|"
                                    r"SetForegroundWindow|AttachThreadInput|GetDesktopWindow|CopyFromScreen")
        self.assertIn("GetForegroundWindow() == hwnd", script)
        self.assertIn("GetWindowThreadProcessId(hwnd, out owner)", script)
        self.assertIn("owner == pid", script)
        self.assertEqual(script.count("PostMessageW(hwnd,"), 2)
        self.assertIn("::PostKey($handle, $player.Id, $key)", script)
        self.assertIn("$script:focused.Current.HasKeyboardFocus", script)
        self.assertIn("$env:IRIS_UIA_M2", script)
        self.assertIn("$oldVolume.SetValue(", script)
        self.assertIn("$oldChapter.Invoke()", script)
        self.assertIn("Send-IrisKey 34", script)
        self.assertIn("Send-IrisKey 33", script)

    def test_m2_pcm_fixture_has_three_chapters_and_no_nonzero_samples(self):
        path = self.binary.with_name("chapters.mka")
        probe.write_chapters(path)
        data = path.read_bytes()
        self.assertTrue(data.startswith(bytes.fromhex("1a45dfa3")))
        self.assertIn(b"matroska", data)
        self.assertIn(b"A_PCM/INT/LIT", data)
        self.assertIn(struct.pack(">d", 18000.0), data)
        self.assertIn(struct.pack(">d", 8000.0), data)
        for seconds in (0, 6, 12):
            self.assertEqual(data.count(b"\x91\x10\0\0\x08" + struct.pack(">Q", seconds * 10**9)), 1)
        blocks = data.split(b"\xa3\x10\0\x06\x44")
        self.assertEqual(len(blocks), 181)
        for index, payload in enumerate(blocks[1:]):
            self.assertEqual(payload, struct.pack(">BhB", 0x81, 100 * index, 0x80) + bytes(1600))
        with self.assertRaises(FileExistsError):
            probe.write_chapters(path)

    def test_host_is_checked_before_starting_any_process(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("does-not-exist"))
            spawn.assert_not_called()

    def setUp(self):
        self.binary = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve() / "iris.exe"
        self.binary.touch()

    def launch(self, *, timeout=False, leaked=False, code=0, output=OBSERVATIONS, helper_code=0, error="", m2=False,
               shortcuts=False, shortcut_import=False, devtools=False):
        player = MagicMock(pid=42)
        player.poll.return_value = None if (timeout or helper_code or error) else code
        player.wait.return_value = code
        self.player = player

        def automate(command, **kwargs):
            if command == [self.binary, "--probe-video"]:
                self.root = kwargs["cwd"]
                self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
                if devtools:
                    return subprocess.CompletedProcess(
                        command, 1, stdout=b"", stderr=b"iris-next-dev: the video probe requires its synthetic clip\n"
                    )
                return subprocess.CompletedProcess(command, 1, stdout=b"", stderr=b"usage: iris [options]\n")
            self.assertEqual(kwargs["cwd"], self.root)
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], "42")
            self.assertNotIn("IRIS_SETTINGS", kwargs["env"])
            self.assertEqual(kwargs["env"].get("IRIS_UIA_M2"), "1" if m2 or shortcuts or shortcut_import else None)
            if shortcuts:
                self.assertEqual(command[-1], probe.shortcut_helper(importing=False))
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            self.assertGreater(kwargs["timeout"], 0)
            self.assertEqual(command[0], self.binary.parent / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(kwargs["creationflags"], subprocess.CREATE_NO_WINDOW)
            self.assertIn("-NoProfile", command)
            self.assertIn("-NonInteractive", command)
            if timeout:
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if leaked:
                (self.root / "iris-next-dev-stale").mkdir()
            return subprocess.CompletedProcess(command, helper_code, stdout=output, stderr=error)

        def launch_player(command, **kwargs):
            self.root = root = kwargs["cwd"]
            extra = [root / "Iris 章节 #2.mka"] if m2 else []
            self.assertEqual(command, [self.binary, root / "Iris 红 蓝 #1.y4m", *extra])
            if m2:
                self.assertIn(b"A_PCM/INT/LIT", command[2].read_bytes())
            self.assertTrue(command[1].read_bytes().startswith(b"YUV4MPEG2 "))
            for key in ("HOME", "USERPROFILE", "TEMP", "APPDATA", "LOCALAPPDATA"):
                self.assertEqual(Path(kwargs["env"][key]), root)
            self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
            return player

        ambient = {"IRIS_UIA_M2": "1", "SYSTEMROOT": str(self.binary.parent), "IRIS_UIA_PID": "99", "IRIS_SETTINGS": "real"}
        with patch.dict(probe.os.environ, ambient), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=launch_player) as popen, \
             patch.object(subprocess, "run", side_effect=automate), \
             patch("builtins.print"):
            self.popen = popen
            if shortcut_import:
                probe.run(self.binary, shortcut_import=True)
            elif shortcuts:
                probe.run(self.binary, shortcuts=True)
            elif m2:
                probe.run(self.binary, m2=True)
            else:
                probe.run(self.binary)

    def test_ordinary_modes_reject_devtools_binary_before_starting_player(self):
        for mode in ({}, {"m2": True}, {"shortcuts": True}, {"shortcut_import": True}):
            with self.subTest(mode=mode), self.assertRaisesRegex(RuntimeError, "ordinary build without devtools"):
                self.launch(devtools=True, **mode)
            self.popen.assert_not_called()
            self.assertFalse(self.root.exists())

    def test_isolated_ordinary_launch_and_teardown(self):
        self.launch()
        self.player.wait.assert_called()
        self.player.kill.assert_not_called()
        self.assertFalse(self.root.exists())
        for bad in ({"code": 1}, {"leaked": True}, {"output": ""}):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                self.launch(**bad)
            self.assertFalse(self.root.exists())

    def test_shortcuts_input_and_focus_failures_stop_the_owned_player_and_clean_up(self):
        report = "\n".join(f"42 {line}" for line in probe.shortcut_observations(importing=False))
        self.launch(shortcuts=True, output=report)
        self.player.kill.assert_not_called()
        self.assertFalse(self.root.exists())
        for fault in ({"timeout": True}, {"error": "UIA gesture-single_click_pause line 123 RuntimeException"},
                      {"error": "private-window-details"}, {"helper_code": 1}):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as raised:
                self.launch(shortcuts=True, output=report, **fault)
            self.assertNotIn("private-window-details", str(raised.exception))
            self.player.kill.assert_called_once_with()
            self.assertFalse(self.root.exists())

    def test_m2_runs_in_one_window_and_aborts_on_foreground_loss_or_incomplete_output(self):
        self.launch(m2=True, output=M2_OBSERVATIONS)
        self.player.kill.assert_not_called()
        self.assertFalse(self.root.exists())
        for bad in ({"error": "UIA foreground line 42 RuntimeException"}, {"timeout": True},
                    {"output": OBSERVATIONS}, {"leaked": True, "output": M2_OBSERVATIONS}):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                self.launch(m2=True, **bad)
            if "timeout" in bad or "error" in bad:
                self.player.kill.assert_called_once_with()
            self.assertFalse(self.root.exists())

    def test_helper_failure_is_redacted_and_reaps_only_the_owned_player(self):
        for error, code in (("private path", 1), ("UIA shutdown line 31 RuntimeException", 1),
                            ("unexpected stderr", 0), ("", 1)):
            with self.subTest(error=error), self.assertRaises(RuntimeError) as failure:
                self.launch(helper_code=code, error=error)
            if error.startswith("UIA "):
                self.assertEqual(str(failure.exception), error)
            else:
                self.assertNotIn("private path", str(failure.exception))
                self.assertNotIn("unexpected stderr", str(failure.exception))
            self.player.kill.assert_called_once_with()
            self.player.wait.assert_called()
            self.assertFalse(self.root.exists())

    def test_stuck_uia_provider_cannot_leave_player_or_profile(self):
        with self.assertRaises(RuntimeError):
            self.launch(timeout=True)
        self.player.kill.assert_called_once_with()
        self.player.wait.assert_called()
        self.assertFalse(self.root.exists())

    def test_source_probe_helper_uses_exact_zoom_palette_ids_and_bounded_window_input(self):
        if __package__:
            from . import probe_sources_uia as sources
        else:
            import probe_sources_uia as sources
        code = sources.helper()
        self.assertNotRegex(code, r"(?i)SendKeys|SendInput|keybd_event|RootElement|FocusedElement|"
                                  r"SetForegroundWindow|AttachThreadInput|GetDesktopWindow|CopyFromScreen|"
                                  r"mouse_event|SetCursorPos|GetCursorPos|EnumWindows|GetDC\(")
        for expected in (
            "Get-ProfileResult $page 'zoom_in' 'palette-zoom_in' '放大画面'",
            "Get-ProfileResult $page 'zoom_out' 'palette-zoom_out' '缩小画面'",
            "Find-IrisNode 'video-geometry'",
            "$g.Current.Name -ceq '119%'",
            "(Find-IrisNode 'video-rotate') -and !(Find-IrisNode 'video-geometry')",
            "Find-IrisNode 'live-elapsed'",
            "^直播 +00:0[5-9]$",
            "Source-Button 'stop' '^停止点播并断开$'",
            "Wait-Iris 'photos-stopped'",
            "throw 'album retained'",
            "Start-Sleep -Milliseconds 1500",
            "$pause = Wait-Iris 'active-status'",
            "Write-IrisNode $pause 'observed'",
            "$pause = Get-IrisFocus 'more' '更多' $false",
        ):
            self.assertIn(expected, code)
        self.assertNotIn("palette-row-0", code)
        self.assertLess(len(subprocess.list2cmdline(["powershell", "-Command", code]).encode("utf-16-le")) // 2, 32000)

    def test_source_probe_validate_checks_every_observation_in_order(self):
        if __package__:
            from . import probe_sources_uia as sources
        else:
            import probe_sources_uia as sources
        addr = "http://127.0.0.1:43210/dav/"
        for stage, dev in (("pointer", False), ("photos", False), ("photos", True),
                           ("live", False), ("split", False), ("split", True)):
            expected = sources.expected_observations(stage, address=None if stage == "pointer" else addr, dev_source=dev)
            rows = [f"42 {line}" for line in expected]
            sources.validate(42, stage, "\n".join(rows), address=None if stage == "pointer" else addr, dev_source=dev)
            for idx in range(len(rows)):
                for bad in (rows[:idx] + rows[idx + 1:], rows[:idx] + [rows[idx], rows[idx]] + rows[idx + 1:],
                            rows[:idx] + ["43 " + expected[idx]] + rows[idx + 1:]):
                    with self.subTest(stage=stage, dev=dev, idx=idx), self.assertRaises(RuntimeError):
                        sources.validate(42, stage, "\n".join(bad),
                                         address=None if stage == "pointer" else addr, dev_source=dev)
            # Only matching the final two lines is rejected when earlier steps are omitted.
            with self.assertRaises(RuntimeError):
                sources.validate(42, stage, "\n".join(rows[-2:]),
                                 address=None if stage == "pointer" else addr, dev_source=dev)

    def test_source_probe_photos_records_write_disconnect_and_late_requests(self):
        import http.client
        from http.server import ThreadingHTTPServer
        from threading import Thread
        if __package__:
            from . import probe_sources_uia as sources
        else:
            import probe_sources_uia as sources

        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        directory = sources.Directory(root, "photos")
        (root / "approved").write_bytes(b"")
        target = directory.files["photo-00.png"]
        etag = '"' + sources.digest(target) + '"'

        # 1. Write disconnect in `photos` is recorded as an error rather than swallowed.
        handler_cls = sources.handler(directory)

        class BrokenWriter:
            def write(self, _data):
                raise BrokenPipeError("simulated client disconnect")

        fake_req = MagicMock()
        fake_req.path = "/dav/photo-00.png"
        fake_req.headers = {"If-Match": etag, "Range": f"bytes=0-{len(target) - 1}"}
        fake_req.wfile = BrokenWriter()
        handler_cls.do_GET(fake_req)
        self.assertEqual(directory.errors, ["unexpected disconnect"])
        with self.assertRaisesRegex(RuntimeError, "unexpected disconnect"):
            directory.verify()

        # 2. Late request arriving after `stopped` marker is denied (403) and fails verify().
        directory2 = sources.Directory(root, "photos")
        (root / "stopped").write_bytes(b"")
        with ThreadingHTTPServer(("127.0.0.1", 0), sources.handler(directory2)) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                conn = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=5)
                try:
                    conn.request("GET", "/dav/photo-00.png",
                                 headers={"If-Match": etag, "Range": f"bytes=0-{len(target) - 1}"})
                    resp = conn.getresponse()
                    resp.read()
                    self.assertEqual(resp.status, 403)
                finally:
                    conn.close()
            finally:
                server.shutdown()
                thread.join(timeout=3)
        self.assertEqual(directory2.errors, ["object"])
        with self.assertRaisesRegex(RuntimeError, "object"):
            directory2.verify()

    def test_source_probe_ordinary_enforces_devtools_verify_profile_and_cleans_up_on_popen_error(self):
        if __package__:
            from . import probe_sources_uia as sources
            from . import probe_batch4_webdav_v02 as webdav
            from .official_packages import legacy
        else:
            import probe_sources_uia as sources
            import probe_batch4_webdav_v02 as webdav
            from official_packages import legacy

        project = webdav.REPO_ROOT / "plugins/bundled/webdav"
        pkg = self.binary.with_name("iris.webdav-v0.0.14.irisplugin")
        pkg.write_bytes(legacy.packed({name: (project / name).read_bytes() for name in ("plugin.js", "plugin.json")}))

        ambient = {"SYSTEMROOT": str(self.binary.parent)}

        # 1. Ordinary mode rejects a devtools binary before spawning a player.
        devtools_res = subprocess.CompletedProcess(
            [self.binary, "--probe-video"], 1, stdout=b"",
            stderr=b"iris-next-dev: the video probe requires its synthetic clip\n",
        )
        with patch.dict(sources.os.environ, ambient), \
             patch.object(sources.base.subprocess, "run", return_value=devtools_res), \
             patch.object(sources.subprocess, "Popen") as popen:
            for stage, kw in (("pointer", {}), ("photos", {"webdav_package": pkg})):
                with self.subTest(stage=stage), self.assertRaisesRegex(RuntimeError, "ordinary build without devtools"):
                    sources.exercise(self.binary, stage, **kw)
            popen.assert_not_called()

        # 2. Popen raising OSError still runs server.shutdown() and joins the HTTP thread.
        shutdown_called = []
        orig_shutdown = sources.ThreadingHTTPServer.shutdown

        def spy_shutdown(srv):
            shutdown_called.append(True)
            return orig_shutdown(srv)

        ordinary_ok = subprocess.CompletedProcess(
            [self.binary, "--probe-video"], 1, stdout=b"", stderr=b"usage: iris [options]\n"
        )
        with patch.dict(sources.os.environ, ambient), \
             patch.object(sources.base.subprocess, "run", return_value=ordinary_ok), \
             patch.object(sources.ThreadingHTTPServer, "shutdown", spy_shutdown), \
             patch.object(sources.subprocess, "Popen", side_effect=OSError("spawn failed")):
            with self.assertRaisesRegex(OSError, "spawn failed"):
                sources.exercise(self.binary, "pointer")
        self.assertEqual(shutdown_called, [True])

        # 3. Ordinary source mode checks --verify-profile on root/profile and fails when verify fails;
        #    also verifies clip.y4m is the sole file in <root>/media and split samples live in <root>/samples.
        for verify_rc in (0, 1):
            seen = {"verify_cmds": [], "sample_dir": None, "media_entries": None}

            def fake_samples(dest):
                seen["sample_dir"] = dest.name
                dest.mkdir()
                (dest / "bare.mp4").write_bytes(b"mp4-data")
                (dest / "voice.m4a").write_bytes(b"m4a-data")

            def fake_run(cmd, **kwargs):
                if "--probe-video" in cmd:
                    return ordinary_ok
                if "--init-profile" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="iris-next: profile initialized\n", stderr="")
                if "--verify-profile" in cmd:
                    seen["verify_cmds"].append([str(c) for c in cmd])
                    return subprocess.CompletedProcess(
                        cmd, verify_rc,
                        stdout=b"iris-next: profile verified\n" if verify_rc == 0 else b"",
                        stderr=b"" if verify_rc == 0 else b"iris-next-dev: selected profile already in use\n",
                    )
                raise AssertionError(f"unexpected subprocess.run: {cmd}")

            player = MagicMock(pid=77)
            player.poll.return_value = 0
            player.wait.return_value = 0

            def fake_popen(cmd, **kwargs):
                root = kwargs["cwd"]
                seen["media_entries"] = [p.name for p in (root / "media").iterdir()]
                return player

            def fake_command(_cmd, _root, env, _timeout):
                return "\n".join(
                    f"77 {line}" for line in sources.expected_observations(
                        "split", address=env["IRIS_LOOPBACK"], dev_source=False
                    )
                )

            with self.subTest(verify_rc=verify_rc), \
                 patch.dict(sources.os.environ, ambient), \
                 patch.object(sources.samples, "generate", side_effect=fake_samples), \
                 patch.object(sources.Directory, "verify"), \
                 patch.object(sources.base.subprocess, "run", side_effect=fake_run), \
                 patch.object(sources.webdav.subprocess, "run", side_effect=fake_run), \
                 patch.object(sources.subprocess, "run", side_effect=fake_run), \
                 patch.object(sources.subprocess, "Popen", side_effect=fake_popen), \
                 patch.object(sources.profile, "_command", side_effect=fake_command), \
                 patch("builtins.print"):
                if verify_rc == 0:
                    sources.exercise(self.binary, "split", webdav_package=pkg)
                else:
                    with self.assertRaisesRegex(RuntimeError, "profile lease or integrity verification failed"):
                        sources.exercise(self.binary, "split", webdav_package=pkg)
            self.assertEqual(seen["sample_dir"], "samples")
            self.assertEqual(seen["media_entries"], ["clip.y4m"])
            self.assertEqual(len(seen["verify_cmds"]), 1)
            self.assertIn("--verify-profile", seen["verify_cmds"][0])
            self.assertEqual(Path(seen["verify_cmds"][0][2]).name, "profile")

    def test_source_install_development_enforces_sole_media_clip_fixture_layout(self):
        if __package__:
            from . import probe_source_install as source_install
            from . import probe_batch4_webdav_v02 as webdav
            from .official_packages import legacy
        else:
            import probe_source_install as source_install
            import probe_batch4_webdav_v02 as webdav
            from official_packages import legacy

        project = webdav.REPO_ROOT / "plugins/bundled/webdav"
        pkg = self.binary.with_name("iris.webdav-v0.0.14.irisplugin")
        pkg.write_bytes(legacy.packed({name: (project / name).read_bytes() for name in ("plugin.js", "plugin.json")}))
        candidate = webdav.checked_webdav_candidate(pkg)

        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        # 1. Root-level clip.y4m is rejected before calling iris.
        wrong_clip = root / "clip.y4m"
        probe.write_clip(wrong_clip)
        with patch.object(source_install.profile, "_inspect") as inspect_mock:
            with self.assertRaisesRegex(ValueError, "media/clip.y4m"):
                source_install.launch(self.binary, root, {}, wrong_clip, candidate=candidate,
                                      development=True, initialize=lambda *_: None)
            inspect_mock.assert_not_called()

        # 2. Extra file alongside clip.y4m in <root>/media is rejected.
        media = root / "media"
        media.mkdir()
        clip = media / "clip.y4m"
        probe.write_clip(clip)
        extra = media / "bare.mp4"
        extra.write_bytes(b"extra")
        with patch.object(source_install.profile, "_inspect") as inspect_mock:
            with self.assertRaisesRegex(ValueError, "contain only clip.y4m"):
                source_install.launch(self.binary, root, {}, clip, candidate=candidate,
                                      development=True, initialize=lambda *_: None)
            inspect_mock.assert_not_called()

        # 3. Sole regular clip.y4m in <root>/media succeeds and passes it to --dev-profile.
        extra.unlink()

        def fake_inspect(_exe, _parent, _env, fixture, _mode):
            fixture.mkdir()
            return {"library": 0, "progress": 0}

        with patch.object(source_install.profile, "_inspect", side_effect=fake_inspect):
            args, meta, report = source_install.launch(
                self.binary, root, {}, clip, candidate=candidate,
                development=True, initialize=lambda *_: self.fail("ordinary path"),
            )
        self.assertEqual(args[1], "--dev-profile")
        self.assertEqual(args[3], clip)
        self.assertEqual(report["source_installation"], "devtools-third-party")
        self.assertEqual(meta["IRIS_SOURCE_ID"], "trial.directory")


if __name__ == "__main__":
    unittest.main()
