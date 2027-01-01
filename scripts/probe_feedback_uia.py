"""Probe local feedback in a temporary devtools profile on an idle Windows desktop.

Checks UIA values, focus, stale commands and draft ownership. No clipboard
commands, file pickers, report exports or real user content are involved.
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
    from . import probe_profile_uia as profile
else:
    import probe_profile_uia as profile


# Extend the existing private helper process. Only the original owned HWND
# and the second window created through its New Window action are eligible.
EDGES = r"""
public static bool FeedbackEdge(IntPtr hwnd, int pid, int key, bool down) {
    if (key != 13 && key != 117) return false; // Return, F6
    int scan = (int)MapVirtualKeyW((uint)key, 0);
    int flags = 1 | (scan << 16) | (down ? 0 : unchecked((int)0xc0000000));
    return scan != 0 && Active(hwnd, pid) && PostMessageW(hwnd, down ? 0x100u : 0x101u,
        (IntPtr)key, (IntPtr)flags);
}

public static bool OwnedTransition(int pid) {
    IntPtr active = GetForegroundWindow();
    int owner;
    return active == IntPtr.Zero || (GetWindowThreadProcessId(active, out owner) != 0 && owner == pid);
}
"""


COMMON = r"""
    function Invoke-Feedback($id, $label, $tab = $false) {
        if ($id -cnotin 'open-palette', 'palette-guide', 'palette-feedback', 'feedback-cancel', 'feedback-draft',
            'feedback-details', 'feedback-enter-email', 'feedback-attach-email', 'feedback-remove-email',
            'feedback-environment', 'feedback-remove-environment',
            'feedback-help', 'feedback-save', 'feedback-replace', 'feedback-preview', 'feedback-edit',
            'feedback-delete', 'feedback-restore', 'feedback-errors', 'feedback-privacy',
            'feedback-pause-errors', 'feedback-resume-errors', 'palette-new_window') { throw 'unsafe action' }
        if ($privateMode -and $id -cnotin 'open-palette', 'palette-guide', 'palette-feedback', 'feedback-errors',
            'feedback-preview') { throw 'private action' }
        if ($tab) { $button = Get-IrisTab $id $label }
        else { $button = Get-IrisFocus $id $label $true }
        Assert-IrisOwner $button
        if (!$button.Current.HasKeyboardFocus -or $button.Current.AutomationId -cne $id) { throw 'lost action' }
        Invoke-IrisButton $button
    }

    function Get-FeedbackStatus($label) {
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::StatusBar)
        $null = Wait-Iris 'feedback-status' {
            $page = Find-IrisNode 'feedback-dialog'
            if (!$page) { return }
            foreach ($node in $page.FindAll($scope, $condition)) {
                Assert-IrisOwner $node
                if ($node.Current.Name -ceq $label) {
                    [Console]::WriteLine(('{0} status {1}' -f $player.Id, $node.Current.Name))
                    return $true
                }
            }
        }
    }

    function Test-FeedbackNote($page, $id, $expected) {
        $note = Find-IrisNode $id $page
        if (!$note -or $note.Current.ControlType -ne $types::Text -or $note.Current.IsKeyboardFocusable -or
            ![string]::Equals($note.Current.Name, $expected, [StringComparison]::Ordinal)) {
            throw 'missing local guidance'
        }
        [Console]::WriteLine(('{0} note {1}' -f $player.Id, $id))
    }

    function Assert-FeedbackPrivate($body) {
        # A stale status or help text can expose a draft even without a button.
        # Inspect only descendants of our active HWND. Never emit their text.
        $script:stage = 'feedback-private'
        Assert-IrisOwner $window
        $nodes = $window.FindAll($scope, [System.Windows.Automation.Condition]::TrueCondition)
        if (!$nodes.Count) { throw 'empty tree' }
        foreach ($node in $nodes) {
            Assert-IrisOwner $node
            $value = $node.GetCurrentPropertyValue([System.Windows.Automation.ValuePattern]::ValueProperty, $true)
            foreach ($part in $node.Current.Name, $node.Current.HelpText, $value) {
                if ($part -is [string] -and ($part -match '合成反馈[甲乙丙]|未保存的临时文字|本机有已保存的文字草稿' -or
                    (!$body -and $part.Contains('合成私密反馈')))) { throw 'ordinary data exposed' }
            }
        }
        [Console]::WriteLine(('{0} ordinary text hidden' -f $player.Id))
    }

    function Get-FeedbackPage($title, $choices, $name, $body) {
        $page = Get-ProfileDialog $title
        if ($page.Current.AutomationId -cne 'feedback-dialog') { throw 'unexpected page' }
        $emailPage = $title -ceq '添加联系邮箱'
        $editing = $emailPage -or $title -ceq '帮助与离线反馈'
        $id = if ($emailPage) { 'feedback-email-field' } elseif ($editing) { 'feedback-field' } else { 'feedback-body' }
        $role = if ($editing) { $types::Edit } else { $types::Document }
        # The initial profile read temporarily exposes only a stop button.
        $item = Wait-Iris 'feedback-page' {
            if (Find-IrisNode 'feedback-stop' $page) { return }
            $node = Find-IrisNode $id $page
            if ($node -and $node.Current.HasKeyboardFocus) { $node }
        }
        if ($item.Current.ControlType -ne $role -or !$item.Current.IsKeyboardFocusable -or
            $item.Current.Name -cne $name) { throw 'wrong content control' }
        $value = $item.GetCurrentPattern($valuePattern).Current
        if ($value.IsReadOnly -eq $editing) { throw 'unexpected edit authority' }
        if ($null -eq $body) {
            # Public help targets must be readable without copying or visiting.
            foreach ($part in '源码与公开问题', '发行说明', '插件组织', '安全问题请私密报告',
                     '无需登录', '不自动补交', 'Shift+Tab', 'F6', 'Esc', '4,000', '2 MiB', '静态 PNG',
                     '使用统计和自动错误摘要各自默认关闭', '隐私窗口不记录', '移除错误摘要',
                     '先查看旧稿', 'iris-feedback.txt', 'iris-feedback.zip', '同名文件不会被覆盖') {
                if (!$value.Value.Contains($part)) { throw 'missing help channel' }
            }
            $lines = $value.Value -split '\r?\n'
            foreach ($url in 'https://github.com/Alpenl/iris', 'https://github.com/Alpenl/iris/issues',
                     'https://github.com/Alpenl/iris/releases', 'https://github.com/iris-plugins',
                     'https://github.com/Alpenl/iris/security/advisories/new') {
                if ($lines -cnotcontains $url) { throw 'incorrect help address' }
            }
        } elseif (![string]::Equals([string]$value.Value, $body, [StringComparison]::Ordinal)) {
            throw 'wrong content'
        }
        $script:focused = $item
        Write-IrisNode $item ('focus=' + $item.Current.HasKeyboardFocus)
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
        $ids = foreach ($button in $page.FindAll($scope, $condition)) {
            Assert-IrisOwner $button
            $info = $button.Current
            if (!$info.AutomationId.StartsWith('feedback-') -or !$info.Name -or !$info.IsEnabled -or
                !$info.IsKeyboardFocusable) { throw 'unexpected button' }
            $info.AutomationId.Substring(9)
        }
        if (($ids -join ' ') -cne $choices) { throw 'wrong feedback authority' }
        [Console]::WriteLine(('{0} choices {1}' -f $player.Id, ($ids -join ' ')))
        if ($title -ceq '帮助与离线反馈') {
            Test-FeedbackNote $page 'feedback-local' '无需登录。仅在本机处理，不发送、不自动补交。在编辑框按回车预览。'
            $hint = if ($privateMode) { '仅保留在本窗口。关闭后清除本次文字与截图。需要保留请先导出。' }
                    else { '预览后可手动保存文字草稿。关闭会丢弃未保存的内容。' }
            Test-FeedbackNote $page 'feedback-retention' $hint
        } elseif ($title -ceq '反馈预览') {
            Test-FeedbackNote $page 'feedback-output' '仅导出以上文字到 iris-feedback.txt。'
            if ($choices -ceq 'edit copy draft export') {
                Test-FeedbackNote $page 'feedback-revision' '已存在文字草稿。请先查看，返回预览后可选择替换。'
            } elseif (Find-IrisNode 'feedback-revision' $page) { throw 'retained old draft warning' }
            if ($choices -cin 'edit copy save export', 'edit copy replace export') {
                Test-FeedbackNote $page 'feedback-save-note' '草稿只保存正文。补充信息、截图和错误摘要不会写入草稿。'
            } elseif (Find-IrisNode 'feedback-save-note' $page) { throw 'unexpected save guidance' }
        } elseif ($title -ceq '本机文字草稿') {
            Test-FeedbackNote $page 'feedback-draft-note' '恢复会替换文字并移除补充信息、截图和错误摘要。删除只移除已保存的草稿。'
        } elseif ($title -ceq '本机诊断') {
            $record = if ($privateMode) { '本窗口不记录错误计数，也不会附加会话记录。' }
                      elseif ($choices -ceq 'back resume-errors privacy') { '本窗口的错误计数已暂停，关闭窗口后清除。' }
                      else { '本窗口正在记录错误计数，关闭窗口后清除。' }
            Test-FeedbackNote $page 'feedback-recording' $record
            Test-FeedbackNote $page 'feedback-services' '使用统计服务未启用。自动错误摘要服务未启用。'
            Test-FeedbackNote $page 'feedback-services-note' '只有下方的类别、代码和次数可由你手动附加。'
        } elseif ($null -eq $body) {
            Test-FeedbackNote $page 'feedback-link-note' '用方向键或翻页键阅读。网址按钮只复制，不打开网页或转交反馈。'
            [Console]::WriteLine(('{0} help offline channels' -f $player.Id))
        }
        if ($privateMode) { Assert-FeedbackPrivate $body }
        return $item
    }

    function Get-FeedbackEdit($body, $stored) {
        $buttons = if ($stored) { 'cancel help draft pick errors details preview' } else { 'cancel help pick errors details preview' }
        return Get-FeedbackPage '帮助与离线反馈' $buttons '反馈内容' $body
    }

    function Open-Feedback($stored) {
        Invoke-Feedback 'open-palette' '命令面板'
        $field = Get-ProfileSearch (Get-ProfileDialog '命令面板')
        Test-IrisText $field 'getting started'
        Invoke-Feedback 'palette-guide' '帮助与入门'
        $guide = Get-ProfileDialog '帮助与入门'
        $null = Get-ProfileSearch $guide
        # One readable tip on first entry, on an empty peer and after restart.
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Text)
        $tips = 0
        Assert-IrisOwner $guide
        foreach ($label in $guide.FindAll($scope, $condition)) {
            Assert-IrisOwner $label
            $name = [string]$label.Current.Name
            if (!$name.Contains('拖入文件或文件夹')) { continue }
            foreach ($part in '时间跳转', 'Tab', 'F6', 'Esc', '本机预览和导出') {
                if (!$name.Contains($part)) { throw 'missing guide action' }
            }
            $tips++
        }
        if ($tips -ne 1) { throw 'unexpected guide count' }
        [Console]::WriteLine(('{0} guide local navigation' -f $player.Id))
        Invoke-Feedback 'palette-feedback' '离线反馈' $true
        $field = Get-FeedbackEdit '' $stored
        if ($stored) { Get-FeedbackStatus '本机有已保存的文字草稿，可先查看再恢复。' }
        return $field
    }

    function Test-FeedbackReturn() {
        $null = Get-IrisFocus 'open-palette' '命令面板' $false
        foreach ($id in 'feedback-dialog', 'feedback-field', 'feedback-body', 'palette-search', 'palette-feedback') {
            if (Find-IrisNode $id) { throw 'feedback still open' }
        }
    }

    function Get-FeedbackDraft($text, $tab = $false) {
        Invoke-Feedback 'feedback-draft' '查看文字草稿' $tab
        $null = Get-FeedbackPage '本机文字草稿' 'back delete restore' '已保存的原文' $text
    }

    function Test-FeedbackReview($text, $actions) {
        Invoke-Feedback 'feedback-preview' '预览反馈'
        $null = Get-FeedbackPage '反馈预览' $actions '导出文字' $text
    }

    $valuePattern = [System.Windows.Automation.ValuePattern]::Pattern
    $pause = Pause-IrisTrack
    if ($privateMode) { Test-IrisStatus 'launch-mode' '隐私窗口（实验）' }
    elseif (Find-IrisNode 'launch-mode') { throw 'unexpected launch mode' }
"""


CHANGE = r"""
    function Send-FeedbackF6() {
        Assert-IrisOwner $script:focused
        if (!$script:focused.Current.HasKeyboardFocus -or
            $script:focused.Current.AutomationId -cnotin 'feedback-field', 'feedback-cancel' -or
            ![IrisProbe.Window]::FeedbackEdge($handle, $player.Id, 117, $true) -or
            ![IrisProbe.Window]::FeedbackEdge($handle, $player.Id, 117, $false)) { throw 'F6 lost' }
    }

    function Send-PreviewEdge($down) {
        Assert-IrisOwner $script:focused
        if (!$script:focused.Current.HasKeyboardFocus -or
            $script:focused.Current.AutomationId -cne 'feedback-preview' -or
            ![IrisProbe.Window]::FeedbackEdge($handle, $player.Id, 13, $down)) { throw 'preview lost' }
    }

    $field = Open-Feedback $false
    Send-FeedbackF6
    $null = Get-IrisFocus 'feedback-cancel' '关闭' $false
    Send-FeedbackF6
    $field = Get-FeedbackEdit '' $false
    Invoke-Feedback 'feedback-help' '关于与报告渠道'
    $null = Get-FeedbackPage '关于与报告渠道' 'back source releases plugin-source security' '项目与安全报告地址' $null
    $null = Get-IrisTab 'feedback-back' '返回'
    $null = Get-IrisTab 'feedback-source' '复制源码网址'
    $null = Get-IrisTab 'feedback-releases' '复制发行说明网址'
    $null = Get-IrisTab 'feedback-plugin-source' '复制插件组织网址'
    $null = Get-IrisTab 'feedback-security' '复制私密安全报告网址'
    Send-IrisKey 27
    $field = Get-FeedbackEdit '' $false
    Invoke-Feedback 'feedback-preview' '预览反馈'
    Get-FeedbackStatus '请先填写反馈内容。'
    $field = Get-FeedbackEdit '' $false
    Assert-IrisOwner $field
    $field.GetCurrentPattern($valuePattern).SetValue(('字' * 4001))
    Get-FeedbackStatus '请使用单行文字，最多 4,000 字'
    if ([string]$field.GetCurrentPattern($valuePattern).Current.Value -cne '') { throw 'truncated text' }
    [Console]::WriteLine(('{0} limit rejected' -f $player.Id))
    Test-IrisText $field '合成反馈甲'

    # Hold Return only on Preview, move away and back. The same public
    # button must not consume a release belonging to an earlier focus.
    $preview = Get-IrisFocus 'feedback-preview' '预览反馈' $true
    Send-PreviewEdge $true
    $null = Get-IrisFocus 'feedback-cancel' '关闭' $true
    $preview = Get-IrisFocus 'feedback-preview' '预览反馈' $true
    Send-PreviewEdge $false
    Send-IrisKey 9
    $field = Get-FeedbackEdit '合成反馈甲' $false
    [Console]::WriteLine(('{0} key released' -f $player.Id))
    $oldPreview = $preview.GetCurrentPattern($invoke)
    Test-FeedbackReview '合成反馈甲' 'edit copy save export'
    $oldSave = (Find-IrisNode 'feedback-save').GetCurrentPattern($invoke)
    Invoke-Feedback 'feedback-edit' '返回修改' $true
    $field = Get-FeedbackEdit '合成反馈甲' $false
    Test-IrisRetired 'preview' { $oldPreview.Invoke() }
    Test-IrisText $field '合成反馈乙'
    Test-FeedbackReview '合成反馈乙' 'edit copy save export'
    Test-IrisRetired 'save' { $oldSave.Invoke() }
    Invoke-Feedback 'feedback-save' '保存文字草稿'
    Get-FeedbackStatus '已保存正文。补充信息、截图和错误摘要不会随草稿保存。'
    $null = Get-FeedbackPage '反馈预览' 'edit copy replace export' '导出文字' '合成反馈乙'
    $oldReplace = (Find-IrisNode 'feedback-replace').GetCurrentPattern($invoke)
    Send-IrisKey 27
    $field = Get-FeedbackEdit '合成反馈乙' $true
    Test-IrisText $field '未保存的临时文字'
    $oldField = $field.GetCurrentPattern($valuePattern)
    $oldClose = (Find-IrisNode 'feedback-cancel').GetCurrentPattern($invoke)
    Invoke-Feedback 'feedback-cancel' '关闭' $true
    Test-FeedbackReturn

    # The new view must be launched from this PID's own button. No desktop
    # enumeration or activation. Refuse a foreign foreground during handoff.
    $firstHandle = $handle
    $firstWindow = $window
    Invoke-Feedback 'open-palette' '命令面板'
    $search = Get-ProfileSearch (Get-ProfileDialog '命令面板')
    Test-IrisText $search 'new_window'
    Invoke-Feedback 'palette-new_window' '新建窗口'
    $handle = Wait-Iris 'peer' {
        if (![IrisProbe.Window]::OwnedTransition($player.Id)) { throw 'foreign foreground' }
        $player.Refresh()
        $next = $player.MainWindowHandle
        if ($next -ne $firstHandle -and [IrisProbe.Window]::Active($next, $player.Id)) { $next }
    }
    $window = $element::FromHandle($handle)
    Assert-IrisOwner $window
    if ((Find-IrisNode 'transport') -or (Find-IrisNode 'launch-mode')) { throw 'not an empty peer' }
    [Console]::WriteLine(('{0} peer activated' -f $player.Id))
    $field = Open-Feedback $true
    Test-IrisRetired 'first-close' { $oldClose.Invoke() }
    Test-IrisRetired 'first-field' { $oldField.SetValue('过期文字') }
    $field = Get-FeedbackEdit '' $true
    # Discovery alone cannot authorize a replacement. Tab past Copy without
    # invoking it. Esc returns to the exact review, then the original editor.
    Test-IrisText $field '未保存的临时文字'
    Test-FeedbackReview '未保存的临时文字' 'edit copy draft export'
    $null = Get-IrisTab 'feedback-edit' '返回修改'
    $null = Get-IrisTab 'feedback-copy' '复制文字'
    Get-FeedbackDraft '合成反馈乙' $true
    $priorRestore = (Find-IrisNode 'feedback-restore').GetCurrentPattern($invoke)
    Send-IrisKey 27
    $null = Get-FeedbackPage '反馈预览' 'edit copy replace export' '导出文字' '未保存的临时文字'
    Send-IrisKey 27
    $field = Get-FeedbackEdit '未保存的临时文字' $true
    Get-FeedbackDraft '合成反馈乙'
    Test-IrisRetired 'prior-restore' { $priorRestore.Invoke() }
    Invoke-Feedback 'feedback-restore' '用草稿替换当前文字'
    $field = Get-FeedbackEdit '合成反馈乙' $true
    Test-IrisText $field '合成反馈丙'
    Test-FeedbackReview '合成反馈丙' 'edit copy replace export'
    Test-IrisRetired 'first-replace' { $oldReplace.Invoke() }
    Invoke-Feedback 'feedback-replace' '替换已存文字草稿'
    Get-FeedbackStatus '已保存正文。补充信息、截图和错误摘要不会随草稿保存。'
    $null = Get-FeedbackPage '反馈预览' 'edit copy replace export' '导出文字' '合成反馈丙'
    Send-IrisKey 27
    $null = Get-FeedbackEdit '合成反馈丙' $true
    Send-IrisKey 27
    Test-FeedbackReturn
    $peer = $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
    Assert-IrisOwner $window
    $peer.Close()
    $null = Wait-Iris 'peer-return' {
        if (![IrisProbe.Window]::OwnedTransition($player.Id)) { throw 'foreign foreground' }
        $player.Refresh()
        $player.MainWindowHandle -eq $firstHandle -and [IrisProbe.Window]::Active($firstHandle, $player.Id)
    }
    $handle = $firstHandle
    $window = $firstWindow
    Assert-IrisOwner $window
    [Console]::WriteLine(('{0} peer closed' -f $player.Id))
"""


PRIVATE = r"""
    Assert-FeedbackPrivate ''
    $field = Open-Feedback $false
    Invoke-Feedback 'feedback-errors' '本机诊断'
    $null = Get-FeedbackPage '本机诊断' 'back' '本机错误计数' '本窗口没有可附加的错误计数。'
    Send-IrisKey 27
    $field = Get-FeedbackEdit '' $false
    Test-IrisText $field '合成私密反馈'
    Test-FeedbackReview '合成私密反馈' 'edit copy export'
    Send-IrisKey 27
    $field = Get-FeedbackEdit '合成私密反馈' $false
    $oldField = $field.GetCurrentPattern($valuePattern)
    Send-IrisKey 27
    Test-FeedbackReturn
    $field = Open-Feedback $false
    Test-IrisRetired 'private-field' { $oldField.SetValue('过期文字') }
    $null = Get-FeedbackEdit '' $false
    Send-IrisKey 27
    Test-FeedbackReturn
    Assert-FeedbackPrivate ''
"""


DELETE = r"""
    $field = Open-Feedback $true
    Test-IrisText $field '合成临时反馈'
    Invoke-Feedback 'feedback-errors' '本机诊断'
    $empty = '本窗口没有可附加的错误计数。'
    $null = Get-FeedbackPage '本机诊断' 'back pause-errors privacy' '本机错误计数' $empty
    $oldPause = (Find-IrisNode 'feedback-pause-errors').GetCurrentPattern($invoke)
    Invoke-Feedback 'feedback-pause-errors' '暂停本窗口的错误计数'
    Get-FeedbackStatus '已暂停本窗口的错误计数。已有计数仍可查看和清空。'
    $null = Get-FeedbackPage '本机诊断' 'back resume-errors privacy' '本机错误计数' $empty
    Invoke-Feedback 'feedback-privacy' '自动上报与隐私'
    $page = Get-ProfileDialog '自动上报与隐私'
    if ($page.Current.AutomationId -cne 'feedback-dialog') { throw 'wrong settings' }
    $body = Wait-Iris 'privacy' {
        $doc = Find-IrisNode 'feedback-body' $page
        if ($doc -and $doc.Current.HasKeyboardFocus) { $doc }
    }
    $value = $body.GetCurrentPattern($valuePattern).Current
    if ($body.Current.ControlType -ne $types::Document -or !$body.Current.IsKeyboardFocusable -or
        $body.Current.Name -cne '接收方、留存与字段示例' -or !$value.IsReadOnly) { throw 'wrong document' }
    foreach ($part in '各自默认关闭', '没有接收方', '不发送、不积压', '服务端无留存', '字段示例',
             '平台', '功能计数', '性能区间', 'player open 1', '不会补报') {
        if (!$value.Value.Contains($part)) { throw 'missing privacy information' }
    }
    $script:focused = $body
    Write-IrisNode $body 'focus=True'
    # AccessKit exposes switches as buttons with TogglePattern on Windows.
    # Inspect the read-only state. Never invoke a service or change consent.
    $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
    if ($page.FindAll($scope, $condition).Count -ne 3) { throw 'extra actions' }
    $toggle = [System.Windows.Automation.TogglePattern]::Pattern
    foreach ($id in 'feedback-usage', 'feedback-automatic-errors') {
        $node = Find-IrisNode $id $page
        $label = if ($id -ceq 'feedback-usage') { '使用统计' } else { '自动错误摘要' }
        if (!$node -or $node.Current.ControlType -ne $types::Button -or $node.Current.Name -cne $label -or
            $node.Current.IsKeyboardFocusable -or $node.Current.IsEnabled -or
            $node.GetCurrentPattern($toggle).Current.ToggleState.ToString() -cne 'Off') { throw 'unexpected consent' }
        Write-IrisNode $node 'disabled=True toggle=Off' $true
    }
    # Tab must skip both disabled settings and return to the focused document.
    Send-IrisKey 9
    $script:focused = Wait-Iris 'privacy-back' {
        $back = Find-IrisNode 'feedback-back' $page
        if ($back -and $back.Current.HasKeyboardFocus) { $back }
    }
    if ($script:focused.Current.Name -cne '返回' -or !$script:focused.Current.IsEnabled -or
        $script:focused.Current.ControlType -ne $types::Button) { throw 'wrong tab stop' }
    Send-IrisKey 9
    $null = Wait-Iris 'privacy-return' { $body.Current.HasKeyboardFocus }
    $script:focused = $body
    [Console]::WriteLine(('{0} privacy tab return' -f $player.Id))
    Send-IrisKey 27
    $null = Get-FeedbackPage '本机诊断' 'back resume-errors privacy' '本机错误计数' $empty
    Invoke-Feedback 'feedback-resume-errors' '恢复本窗口的错误计数'
    Get-FeedbackStatus '已恢复本窗口的错误计数。暂停期间的错误不会补记。'
    $null = Get-FeedbackPage '本机诊断' 'back pause-errors privacy' '本机错误计数' $empty
    Test-IrisRetired 'previous-pause' { $oldPause.Invoke() }
    Send-IrisKey 27
    $field = Get-FeedbackEdit '合成临时反馈' $true
    Test-FeedbackReview '合成临时反馈' 'edit copy draft export'
    Send-IrisKey 27
    $field = Get-FeedbackEdit '合成临时反馈' $true
    Get-FeedbackDraft '合成反馈丙'
    $oldDelete = (Find-IrisNode 'feedback-delete').GetCurrentPattern($invoke)
    $null = Get-IrisTab 'feedback-back' '返回'
    Invoke-Feedback 'feedback-delete' '删除已存草稿' $true
    Get-FeedbackStatus '已删除本机文字草稿。'
    $null = Get-FeedbackEdit '合成临时反馈' $false
    Send-IrisKey 27
    Test-FeedbackReturn
    $field = Open-Feedback $false
    Test-IrisRetired 'delete' { $oldDelete.Invoke() }
    Test-IrisText $field '合成联系测试'
    $address = 'feedback@example.invalid'
    function Test-Details($mail, $state, $buttons) {
        $body = "联系邮箱`n$mail`n`n版本与平台 · $state`n$platform"
        $null = Get-FeedbackPage '补充信息' ("back " + $buttons) '联系邮箱与运行环境' $body
    }
    Invoke-Feedback 'feedback-details' '补充信息'
    Test-Details '未添加' '未添加' 'enter-email environment'
    Invoke-Feedback 'feedback-environment' '添加版本与平台'
    Test-Details '未添加' '已添加' 'enter-email remove-environment'
    Invoke-Feedback 'feedback-enter-email' '添加联系邮箱'
    $field = Get-FeedbackPage '添加联系邮箱' 'back attach-email' '联系邮箱' ''
    Assert-IrisOwner $field
    $oldMail = $field.GetCurrentPattern($valuePattern)
    $oldMail.SetValue($address)
    $null = Wait-Iris 'email-ready' { $oldMail.Current.Value -ceq $address }
    Invoke-Feedback 'feedback-attach-email' '确认添加邮箱'
    Test-Details $address '已添加' 'remove-email remove-environment'
    Test-IrisRetired 'email-field' { $oldMail.SetValue('stale@example.invalid') }
    Send-IrisKey 27
    $null = Get-FeedbackEdit '合成联系测试' $false
    Test-FeedbackReview "合成联系测试`n`n联系邮箱`n$address`n`n版本与平台`n$platform" 'edit copy save export'
    Send-IrisKey 27
    $null = Get-FeedbackEdit '合成联系测试' $false
    Invoke-Feedback 'feedback-details' '补充信息'
    Test-Details $address '已添加' 'remove-email remove-environment'
    Invoke-Feedback 'feedback-remove-email' '移除联系邮箱'
    Test-Details '未添加' '已添加' 'enter-email remove-environment'
    Invoke-Feedback 'feedback-remove-environment' '移除版本与平台'
    Test-Details '未添加' '未添加' 'enter-email environment'
    Send-IrisKey 27
    $null = Get-FeedbackEdit '合成联系测试' $false
    Test-FeedbackReview '合成联系测试' 'edit copy save export'
    Send-IrisKey 27
    $null = Get-FeedbackEdit '合成联系测试' $false
    Send-IrisKey 27
    Test-FeedbackReturn
"""


def helper(stage):
    cases = {"change": CHANGE, "private": PRIVATE, "delete": DELETE}
    if stage not in cases:
        raise RuntimeError("unknown feedback scenario")
    source = profile.helper()
    # Reuse the dialog and search functions without executing the profile
    # probe's unrelated plugin and playback operations.
    begin, end = "    function Get-ProfileDialog", "    function Get-ProfileResult"
    marker = "\n'@\n\n    function Wait-Iris"
    if (source.count(profile.PROFILE) != 1 or profile.PROFILE.count(begin) != 1
            or profile.PROFILE.count(end) != 1 or source.count(marker) != 1):
        raise RuntimeError("unrecognized UIA helper")
    functions = begin + profile.PROFILE.partition(begin)[2].partition(end)[0]
    if stage == "change":
        source = source.replace(marker, EDGES + marker)
    mode = "$privateMode = " + ("$true" if stage == "private" else "$false")
    if stage == "delete":
        with (Path(__file__).resolve().parents[1] / "Cargo.toml").open("rb") as stream:
            version = tomllib.load(stream)["workspace"]["package"]["version"]
        mode += "\n    $platform = 'Iris " + version.replace("'", "''") + " · windows'"
    finish = "\n    $pause = Get-IrisFocus 'transport' '播放' $true\n"
    return source.replace(profile.PROFILE, functions + mode + COMMON + cases[stage] + finish)


def expected(stage):
    """Check the transcript independently of each in-process UIA assertion."""
    def button(control, label):
        return f"{control} ControlType.Button {label} focus=True"

    def page(title, name, choices, role="body ControlType.Document"):
        rows = [f"dialog ControlType.Window {title} background=hidden",
                f"feedback-{role} {name} focus=True", f"choices {choices}"]
        if title == "帮助与离线反馈":
            rows.extend(["note feedback-local", "note feedback-retention"])
        elif title == "反馈预览":
            rows.append("note feedback-output")
            if choices == "edit copy draft export":
                rows.append("note feedback-revision")
            elif choices in ("edit copy save export", "edit copy replace export"):
                rows.append("note feedback-save-note")
        elif title == "本机文字草稿":
            rows.append("note feedback-draft-note")
        elif title == "本机诊断":
            rows.extend(["note feedback-recording", "note feedback-services", "note feedback-services-note"])
        elif title == "关于与报告渠道":
            rows.extend(["note feedback-link-note", "help offline channels"])
        if stage == "private":
            rows.append("ordinary text hidden")
        return rows

    def edit(stored=False):
        choices = "cancel help " + ("draft " if stored else "") + "pick errors details preview"
        return page("帮助与离线反馈", "反馈内容", choices, "field ControlType.Edit")

    def review(actions):
        return page("反馈预览", "导出文字", "edit copy " + actions + "export")

    help_button = button("open-palette", "命令面板")
    search = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
    open_page = [help_button, "dialog ControlType.Window 命令面板 background=hidden", search, "text getting started",
                 button("palette-guide", "帮助与入门"),
                 "dialog ControlType.Window 帮助与入门 background=hidden",
                 search, "guide local navigation", button("palette-feedback", "离线反馈")]
    open_saved = [*open_page, *edit(True), "status 本机有已保存的文字草稿，可先查看再恢复。"]
    draft = [button("feedback-draft", "查看文字草稿"), *page("本机文字草稿", "已保存的原文", "back delete restore")]
    pause = button("transport", "播放")
    rows = [button("transport", "暂停"), pause]
    if stage == "change":
        cancel = button("feedback-cancel", "关闭")
        preview = button("feedback-preview", "预览反馈")
        saved = "status 已保存正文。补充信息、截图和错误摘要不会随草稿保存。"
        rows += [
            *open_page, *edit(), cancel, *edit(), button("feedback-help", "关于与报告渠道"),
            *page("关于与报告渠道", "项目与安全报告地址", "back source releases plugin-source security"),
            button("feedback-back", "返回"), button("feedback-source", "复制源码网址"),
            button("feedback-releases", "复制发行说明网址"), button("feedback-plugin-source", "复制插件组织网址"),
            button("feedback-security", "复制私密安全报告网址"),
            *edit(), preview, "status 请先填写反馈内容。", *edit(), "status 请使用单行文字，最多 4,000 字",
            "limit rejected", "text 合成反馈甲", preview, cancel, preview, *edit(), "key released",
            preview, *review("save "), button("feedback-edit", "返回修改"), *edit(),
            "retired preview rejected", "text 合成反馈乙", preview, *review("save "),
            "retired save rejected", button("feedback-save", "保存文字草稿"), saved,
            *review("replace "), *edit(True), "text 未保存的临时文字", cancel, help_button,
            button("open-palette", "命令面板"), "dialog ControlType.Window 命令面板 background=hidden", search,
            "text new_window", button("palette-new_window", "新建窗口"), "peer activated", *open_saved,
            "retired first-close rejected", "retired first-field rejected", *edit(True),
            "text 未保存的临时文字", preview, *review("draft "),
            button("feedback-edit", "返回修改"), button("feedback-copy", "复制文字"), *draft,
            *review("replace "), *edit(True), *draft, "retired prior-restore rejected",
            button("feedback-restore", "用草稿替换当前文字"), *edit(True), "text 合成反馈丙",
            preview, *review("replace "), "retired first-replace rejected",
            button("feedback-replace", "替换已存文字草稿"), saved, *review("replace "),
            *edit(True), help_button, "peer closed",
        ]
    elif stage == "private":
        rows += [
            "launch-mode ControlType.StatusBar 隐私窗口（实验） observed", "ordinary text hidden", *open_page, *edit(),
            button("feedback-errors", "本机诊断"), *page("本机诊断", "本机错误计数", "back"),
            *edit(), "text 合成私密反馈", button("feedback-preview", "预览反馈"), *review(""),
            *edit(), help_button, *open_page, *edit(), "retired private-field rejected", *edit(), help_button,
            "ordinary text hidden",
        ]
    elif stage == "delete":
        def details(actions):
            return page("补充信息", "联系邮箱与运行环境", "back " + actions)

        without = details("enter-email environment")
        system = details("enter-email remove-environment")
        both = details("remove-email remove-environment")
        extras = button("feedback-details", "补充信息")
        preview = button("feedback-preview", "预览反馈")
        rows += [
            *open_saved, "text 合成临时反馈", button("feedback-errors", "本机诊断"),
            *page("本机诊断", "本机错误计数", "back pause-errors privacy"),
            button("feedback-pause-errors", "暂停本窗口的错误计数"),
            "status 已暂停本窗口的错误计数。已有计数仍可查看和清空。",
            *page("本机诊断", "本机错误计数", "back resume-errors privacy"),
            button("feedback-privacy", "自动上报与隐私"), "dialog ControlType.Window 自动上报与隐私 background=hidden",
            "feedback-body ControlType.Document 接收方、留存与字段示例 focus=True",
            "feedback-usage ControlType.Button 使用统计 disabled=True toggle=Off",
            "feedback-automatic-errors ControlType.Button 自动错误摘要 disabled=True toggle=Off",
            "privacy tab return",
            *page("本机诊断", "本机错误计数", "back resume-errors privacy"),
            button("feedback-resume-errors", "恢复本窗口的错误计数"),
            "status 已恢复本窗口的错误计数。暂停期间的错误不会补记。",
            *page("本机诊断", "本机错误计数", "back pause-errors privacy"),
            "retired previous-pause rejected", *edit(True), button("feedback-preview", "预览反馈"),
            *review("draft "), *edit(True), *draft,
            button("feedback-back", "返回"), button("feedback-delete", "删除已存草稿"),
            "status 已删除本机文字草稿。", *edit(), help_button, *open_page, *edit(),
            "retired delete rejected", "text 合成联系测试", extras, *without,
            button("feedback-environment", "添加版本与平台"), *system,
            button("feedback-enter-email", "添加联系邮箱"),
            *page("添加联系邮箱", "联系邮箱", "back attach-email", "email-field ControlType.Edit"),
            button("feedback-attach-email", "确认添加邮箱"), *both, "retired email-field rejected",
            *edit(), preview, *review("save "), *edit(), extras, *both,
            button("feedback-remove-email", "移除联系邮箱"), *system,
            button("feedback-remove-environment", "移除版本与平台"), *without,
            *edit(), preview, *review("save "), *edit(), help_button,
        ]
    else:
        raise RuntimeError("unknown feedback scenario")
    return [*rows, pause, "nodes removed"]


def validate(pid, stage, output):
    rows = output.splitlines()
    wanted = expected(stage)
    if len(rows) != len(wanted):
        raise RuntimeError("incomplete feedback UIA observations")
    for index, (row, value) in enumerate(zip(rows, wanted, strict=True), 1):
        if row != f"{pid} {value}":
            raise RuntimeError(f"unexpected feedback UIA observation {index}")


def window(binary, root, env, fixture, stage):
    script = helper(stage)
    args = ["--private-window"] if stage == "private" else ["--dev-profile", fixture]
    shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    player = subprocess.Popen([binary, *args, root / "media" / "clip.y4m"], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        output = profile._command(
            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script], root,
            dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1"), 60,
        )
        if player.wait(timeout=3):
            raise RuntimeError("Iris did not close normally")
        validate(player.pid, stage, output)
        if any(root.glob("iris-next-dev-*")):
            raise RuntimeError("unreleased temporary profile")
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{stage} player timed out") from None
    except RuntimeError as error:
        raise RuntimeError(f"{stage} feedback UIA failed ({error})") from None
    finally:
        if player.poll() is None:
            player.kill()
            player.wait(timeout=5)


def check_draft(fixture, generation, author):
    # The ordinary app has exited. Check the single synthetic draft, including
    # the tombstone left by explicit deletion. Never log the file or owner ID.
    def unique_fields(pairs):
        # A later author:null must not mask an earlier copy of the draft.
        record = dict(pairs)
        if len(record) != len(pairs):
            raise ValueError
        return record

    closed = profile._snapshot(fixture)
    name = Path("iris-next/feedback-draft.json")
    if name not in closed or closed[name][-1] is None:
        raise RuntimeError("missing feedback draft")
    with (fixture / name).open("rb") as stream:
        data = stream.read(24 * 1024 + 1)
    if len(data) > 24 * 1024:
        raise RuntimeError("oversized feedback draft")
    try:
        record = json.loads(data.decode("utf-8"), object_pairs_hook=unique_fields)
    except (ValueError, RecursionError):
        raise RuntimeError("invalid feedback draft") from None
    if (not isinstance(record, dict)
            or set(record) != {"version", "profile", "generation", "author"}
            or any(type(record[key]) is not int for key in ("version", "profile", "generation"))
            or record["version"] != 1 or not 0 < record["profile"] < 2**64 or record["generation"] != generation
            or record["author"] != author):
        raise RuntimeError("unexpected feedback draft contents")
    return record["profile"], closed


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("feedback UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-feedback-uia-") as temp:
        root = Path(temp).resolve()
        env = profile.base.environment("windows", root, os.environ)
        fixture = root / ("iris-next-restart-" + secrets.token_hex(16))
        profile._write_media(root)
        initial = profile._inspect(binary, root, env, fixture, "init")
        if initial["library"] or initial["progress"]:
            raise RuntimeError("expected a clean profile")
        window(binary, root, env, fixture, "change")
        owner, closed = check_draft(fixture, 2, "合成反馈丙")
        window(binary, root, env, fixture, "private")
        if closed != profile._snapshot(fixture):
            raise RuntimeError("private activity changed the ordinary profile")
        window(binary, root, env, fixture, "delete")
        if check_draft(fixture, 3, None)[0] != owner:
            raise RuntimeError("draft owner changed")
    print("Verified Windows UIA local feedback, peer drafts, private isolation and deletion after restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="Iris Next executable built with devtools")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Feedback UIA launch or cleanup failed ({type(error).__name__})")
