"""Verify ordinary Windows photo marks, conflicts and detached note recovery.

Run on an idle, visible desktop. Only the existing library probe's guarded
folder picker may select the generated two-image album. All inputs, windows
and the ordinary profile are disposable. No devtools or direct database edits.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_library_uia as library, probe_profile_maintenance as maintenance
    from .probe_workspace_uia import section
else:
    import probe_library_uia as library
    import probe_profile_maintenance as maintenance
    from probe_workspace_uia import section

profile = library.profile
restart = library.restart


INDEX = r"""
    Add-Album
    $source = $script:focused.GetCurrentPattern($choice)
    Show-Library
    Read-Rows 'library-records' $all 0 @('A.png', 'B.png')
    Test-IrisRetired 'source' { $source.Select() }
    Test-Playback
"""


def helper(stage):
    if stage == "index":
        # Keep the live PID/owner, native modal, path and file checks together.
        source = library.helper("recover")
        # The shared picker strips indentation to fit the Windows command line.
        scenes = {library.RECOVER, "\n".join(line.lstrip(" ") for line in library.RECOVER.split("\n"))}
        if sum(source.count(scene) for scene in scenes) != 1:
            raise RuntimeError("unrecognized library setup")
        scene = next(scene for scene in scenes if scene in source)
        return source.replace(scene, INDEX)
    if stage not in ("edit", "reopen", "start", "peer", "conflict", "history", "restored"):
        raise RuntimeError("unknown photo marks scenario")
    base = profile.base.UIA
    if stage == "peer":
        owner = "if ($player.MainWindowHandle -ne [IntPtr]::Zero) { $player.MainWindowHandle }"
        if base.count(owner) != 1:
            raise RuntimeError("unrecognized owned-window wait")
        base = base.replace(owner, "if ($player.MainWindowHandle -ne [IntPtr]::Zero -and "
                            "$player.MainWindowHandle.ToInt64() -ne [long]$env:IRIS_UIA_PRIOR) "
                            "{ $player.MainWindowHandle }")
    if stage in ("edit", "reopen"):
        body = MARKS + "\n    $pause = $script:focused" + section(base, "\n    $stage = 'shutdown'")
    else:
        body = NOTES + section(base, "\n} catch {")
    return (section(base, end="\n    function Open-IrisChapters()")
            + section(base, "\n    function Get-IrisDialog()", "\n    function Get-IrisReturn()")
            + section(profile.PROFILE, "\n    function Get-ProfileDialog(", "\n    function Get-ProfileReturn()")
            + "\n    $scenario = '" + stage + "'\n" + COMMON + body)


COMMON = r"""
    $stage = 'ordinary-window'
    $privateMode = $false
    $prior = [long]$env:IRIS_UIA_PRIOR
    if ($player.SessionId -eq 0 -or (Find-IrisNode 'launch-mode')) { throw 'not ordinary' }
    if ($scenario -ceq 'peer') {
        if ($prior -le 0 -or $handle.ToInt64() -eq $prior) { throw 'wrong peer' }
    } elseif ($scenario -ceq 'conflict') {
        if ($prior -le 0 -or $handle.ToInt64() -ne $prior -or !$script:foreground) { throw 'wrong original' }
    } elseif ($prior -ne 0) { throw 'unexpected window' }
    if ($scenario -notin 'edit', 'reopen') {
        [Console]::WriteLine(('{0} live {1}' -f $player.Id, $handle.ToInt64()))
    }

    # A pending read replaces its controls. Poll names and roles only under
    # the owned root. Missing peers grant no authority to invoke anything.
    function Read-Ready($id, $name, $role, $step) {
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
        return Wait-Iris $step {
            Assert-IrisOwner $window
            $items = $window.FindAll($scope, $condition)
            if ($items.Count -gt 1) { throw 'ambiguous control' }
            if ($items.Count -ne 1) { return }
            $item = $items[0]
            try {
                $owner = $item.Current.ProcessId
                if ($null -eq $owner) { return }
                if ($owner -ne $player.Id) { throw 'wrong owner' }
                if ($item.Current.Name -cne $name) { return }
                if ($item.Current.ControlType -ne $role) { throw 'wrong role' }
            } catch [System.Windows.Automation.ElementNotAvailableException] { return }
            Assert-IrisOwner $item
            return $item
        }
    }

    function Press-Reviewed($id) {
        $script:stage = $id + '-invoke'
        $button = $script:focused
        Assert-IrisOwner $button
        if ($id -cnotin 'open-palette', 'palette-photo-marks', 'palette-notes', 'marks-close',
            'marks-rate-5', 'marks-rate-2', 'marks-color-blue', 'marks-color-green',
            'marks-unrate', 'marks-reject', 'marks-undo', 'marks-redo', 'notes-new',
            'notes-append', 'notes-save', 'notes-save-copy', 'notes-next', 'notes-close',
            'notes-originals', 'notes-back', 'notes-restore-original' -or
            ($id -ceq 'notes-restore-original' -and $scenario -cne 'history') -or
            $button.Current.AutomationId -cne $id -or !$button.Current.HasKeyboardFocus -or
            !$button.Equals((Find-IrisNode $id))) { throw 'unsafe control' }
        Invoke-IrisButton $button
    }

    function Open-Page($id, $title, $dialogId) {
        $null = Get-IrisFocus 'open-palette' '命令面板' $true
        Press-Reviewed 'open-palette'
        $palette = Get-ProfileDialog '命令面板'
        $null = Get-ProfileResult $palette $title $id $title
        Press-Reviewed $id
        $page = Get-ProfileDialog $title
        if ($page.Current.AutomationId -cne $dialogId) { throw 'incorrect dialog' }
    }

    function Close-Page($id, $dialogId) {
        $null = Get-IrisFocus $id '关闭' $true
        Press-Reviewed $id
        $null = Read-Ready 'open-palette' '命令面板' $types::Button 'returned'
        if ((Find-IrisNode $dialogId) -or (Find-IrisNode $id)) { throw 'modal still present' }
    }
    if ($scenario -cne 'conflict') {
        $pause = Pause-IrisTrack
    }
"""


MARKS = r"""
    $blank = '未评分 · 无色标 · 保留'
    $blue = '未评分 · 蓝色 · 保留'
    $green = '评分 2 / 5 · 绿色 · 保留'
    $saved = '照片标记已保存。'
    $reject = '未评分 · 蓝色 · 已淘汰'
    $undo = '已撤销本次标记。'

    function Read-Mark($summary, $notice, $id, $label) {
        $status = Read-Ready 'marks-status' ($summary + ' · ' + $notice) $types::StatusBar ($id + '-status')
        Write-IrisNode $status 'observed'
        $doc = Read-Ready 'marks-summary' $summary $types::Document ($id + '-summary')
        Write-IrisNode $doc 'observed'
        $null = Get-IrisFocus $id $label $false
    }

    function Change-Mark($id, $label, $summary, $notice) {
        $button = Get-IrisFocus $id $label $true
        $old = $button.GetCurrentPattern($invoke)
        Press-Reviewed $id
        if ($id -ceq 'marks-reject') { Read-Mark $summary $notice 'marks-restore' '取消淘汰' }
        else { Read-Mark $summary $notice $id $label }
        Test-IrisRetired $id { $old.Invoke() }
    }

    function Open-Photo($key, $file, $summary, $oldImage = $null, $oldZoom = $null) {
        Send-IrisKey $key
        $status = Read-Ready 'input-status' $file $types::StatusBar 'photo-selection'
        Write-IrisNode $status 'observed'
        $image = Read-Ready 'photo-image' '图片，480 × 2400 像素' $types::Image 'photo-loaded'
        if ($image.Current.IsOffscreen -or (Find-IrisNode 'photo-animation') -or
            (Find-IrisNode 'position') -or (Find-IrisNode 'transport') -or
            (Find-IrisNode 'input-play')) { throw 'expected a loaded still' }
        Write-IrisNode $image 'observed'
        # Check against a visible successor, before the next modal hides it.
        if ($null -ne $oldImage) {
            Test-IrisRetired 'a-image' { $null = $oldImage.GetCurrentPropertyValue($element::NameProperty) }
            Test-IrisRetired 'a-zoom' { $oldZoom.Invoke() }
        }
        Open-Page 'palette-photo-marks' '当前照片评分与色标' 'marks-dialog'
        Read-Mark $summary '标记只保存在本机资料中。' 'marks-read' '重新读取'
    }

    function Leave-Marks {
        Close-Page 'marks-close' 'marks-dialog'
        if ((Find-IrisNode 'marks-summary') -or (Find-IrisNode 'marks-rate-5')) { throw 'leaked controls' }
        $null = Get-IrisFocus 'photo-in' '放大' $true
    }

    $first = '2/3  已选媒体  A.png'
    $second = '3/3  已选媒体  B.png'
    $edit = $scenario -ceq 'edit'
    $initial = if ($edit) { $blank } else { $blue }
    $other = if ($edit) { $blank } else { $green }
    Open-Photo 34 $first $initial
    if ($edit) {
        Change-Mark 'marks-rate-5' '5 星' '评分 5 / 5 · 无色标 · 保留' $saved
        Change-Mark 'marks-color-blue' '蓝色标记' '评分 5 / 5 · 蓝色 · 保留' $saved
        Change-Mark 'marks-unrate' '清除评分' $blue '已清除评分，色标不变。'
        Change-Mark 'marks-reject' '标记淘汰' $reject '已标记淘汰。原图仍保留。'
        Change-Mark 'marks-undo' '撤销' $blue $undo
        Change-Mark 'marks-redo' '重做' $reject '已重做本次标记。'
        Change-Mark 'marks-undo' '撤销' $blue $undo
    }
    $rateA = (Find-IrisNode 'marks-rate-5').GetCurrentPattern($invoke)
    Leave-Marks
    $imageA = Read-Ready 'photo-image' '图片，480 × 2400 像素' $types::Image 'photo-a-returned'
    $zoomA = $script:focused.GetCurrentPattern($invoke)
    Open-Photo 34 $second $other $imageA $zoomA
    Test-IrisRetired 'a-button' { $rateA.Invoke() }
    if ($edit) {
        Change-Mark 'marks-rate-2' '2 星' '评分 2 / 5 · 无色标 · 保留' $saved
        Change-Mark 'marks-color-green' '绿色标记' $green $saved
        $rateB = (Find-IrisNode 'marks-rate-2').GetCurrentPattern($invoke)
    }
    Leave-Marks
    if ($edit) {
        Open-Photo 33 $first $blue
        Test-IrisRetired 'b-button' { $rateB.Invoke() }
        Leave-Marks
    }
"""


NOTES = r"""
    $seed = '共同原文'
    $draft = '首窗追加'
    $write = '次窗追加'
    $saved = '已保存。选择历史可查看全部笔记。'
    $history = '已保存笔记按最新修订排列，草稿在最后。'
    $value = [System.Windows.Automation.ValuePattern]::Pattern

    function Test-Notice($message, $point) {
        $notice = Read-Ready 'notes-status' $message $types::StatusBar $point
        Write-IrisNode $notice 'observed'
    }

    function Test-Document($category, $position, $text, $tag) {
        $prefix = $category + '  ' + $position + ' · 修订 '
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, 'notes-document')
        $revision = Wait-Iris ('document-' + $tag) {
            Assert-IrisOwner $window
            $docs = $window.FindAll($scope, $condition)
            if ($docs.Count -gt 1) { throw 'repeated note' }
            if (!$docs.Count) { return }
            $doc = $docs[0]
            try {
                $owner = $doc.Current.ProcessId
                if ($null -eq $owner) { return }
                if ($owner -ne $player.Id) { throw 'wrong owner' }
                $name = $doc.Current.Name
                if (!$name.StartsWith($prefix)) {
                    $script:stage = 'document-' + $tag + '-label'
                    return
                }
                if (!$doc.Current.HasKeyboardFocus) {
                    $script:stage = 'document-' + $tag + '-focus'
                    return
                }
                $rev = $name.Substring($prefix.Length)
                $body = $doc.GetCurrentPattern($value).Current
                if ($doc.Current.ControlType -ne $types::Document -or !$body.IsReadOnly -or
                    $rev -cnotmatch '^[1-9][0-9]{0,18}$' -or
                    ![string]::Equals($body.Value, $text, [StringComparison]::Ordinal)) { throw 'wrong version' }
                Assert-IrisOwner $doc
                return $rev
            } catch [System.Windows.Automation.ElementNotAvailableException] { return }
        }
        [Console]::WriteLine(('{0} document {1} {2} {3}' -f $player.Id, $tag, $position, $revision))
    }

    function Choose-Note($id, $label) {
        $null = Get-IrisFocus $id $label $true
        Press-Reviewed $id
    }

    function Test-Original($recorded) {
        Choose-Note 'notes-originals' '找回原文…'
        $dialog = Get-ProfileDialog '检查未收录的原文和旧修订'
        if ($dialog.Current.AutomationId -cne 'notes-dialog') { throw 'wrong preview' }
        if ($recorded) {
            Test-Notice '已有找回记录，请核对历史与草稿。' 'already-recovered'
        } else {
            Test-Notice '请核对原文。确认后仅将文字另存为通用草稿，原件保留。' 'preview'
        }
        $doc = Read-Ready 'notes-original' '原文  1 / 1' $types::Document 'original'
        $null = Wait-Iris 'original-focus' { Assert-IrisOwner $doc; $doc.Current.HasKeyboardFocus }
        $body = $doc.GetCurrentPattern($value).Current
        if (!$body.IsReadOnly -or ![string]::Equals($body.Value, $seed, [StringComparison]::Ordinal) -or
            (Find-IrisNode 'notes-document') -or (Find-IrisNode 'notes-stop')) { throw 'wrong original' }
        Write-IrisNode $doc ('seed readonly focus=' + $doc.Current.HasKeyboardFocus)
        if ($recorded) {
            if (Find-IrisNode 'notes-restore-original') { throw 'duplicate recovery offered' }
            [Console]::WriteLine(('{0} repeat recovery unavailable' -f $player.Id))
        }
    }

    function Read-Draft($expected, $populate) {
        $field = Read-Ready 'notes-edit-field' '笔记文字' $types::Edit 'notes-field'
        $null = Wait-Iris 'notes-caret' { $field.Current.HasKeyboardFocus }
        $pattern = $field.GetCurrentPattern($value)
        if ($pattern.Current.IsReadOnly) { throw 'not editable' }
        if ($populate) {
            if ($pattern.Current.Value -cne '') { throw 'unexpected prior text' }
            Test-IrisText $field $expected
        } else {
            if ($pattern.Current.Value -cne $expected) { throw 'draft lost' }
            [Console]::WriteLine(('{0} draft retained' -f $player.Id))
        }
    }

    $original = $seed + [char]10 + [char]10 + $write
    $copy = $seed + [char]10 + [char]10 + $draft
    if ($scenario -ne 'conflict') {
        Open-Page 'palette-notes' '本机笔记与导出' 'notes-dialog'
    }
    if ($scenario -ceq 'start') {
        Test-Notice '没有找到笔记。' 'empty'
        Choose-Note 'notes-new' '新建通用笔记'
        Read-Draft $seed $true
        Choose-Note 'notes-save' '保存作品'
        Test-Notice $saved 'created'
        Test-Document '通用笔记' '1 / 1' $seed 'seed'
        Choose-Note 'notes-append' '追加一段'
        Read-Draft $draft $true
        if (Find-IrisNode 'notes-save-copy') { throw 'premature conflict' }
    } elseif ($scenario -ceq 'peer') {
        Test-Notice $history 'peer-history'
        Test-Document '通用笔记' '1 / 1' $seed 'seed'
        Choose-Note 'notes-append' '追加一段'
        Read-Draft $write $true
        Choose-Note 'notes-save' '保存作品'
        Test-Notice $saved 'peer-commit'
        Test-Document '通用笔记' '1 / 1' $original 'original'
    } elseif ($scenario -ceq 'conflict') {
        Read-Draft $draft $false
        if (Find-IrisNode 'notes-save-copy') { throw 'premature conflict' }
        Choose-Note 'notes-save' '保存作品'
        Test-Notice '作品已有更新或草稿。可将打开时的修订和本次编辑另存为副本，原作和已有草稿都会保留。' 'conflict'
        Read-Draft $draft $false
        Choose-Note 'notes-save-copy' '另存冲突副本'
        Test-Notice '已保存为冲突副本，保留原作。' 'copied'
        Test-Document '冲突副本' '1 / 2' $copy 'copy'
        Choose-Note 'notes-next' '下一份'
        Test-Document '通用笔记' '2 / 2' $original 'original'
    } elseif ($scenario -ceq 'history') {
        Test-Notice $history 'history'
        Test-Document '冲突副本' '1 / 2' $copy 'copy'
        Choose-Note 'notes-next' '下一份'
        Test-Document '通用笔记' '2 / 2' $original 'original'
        # The peer's append detached the first immutable revision. Cancel
        # before confirming it so a preview-only write cannot pass unnoticed.
        Test-Original $false
        $old = Read-Ready 'notes-restore-original' '确认另存为新草稿' $types::Button 'review'
        Choose-Note 'notes-back' '返回'
        Test-Document '通用笔记' '2 / 2' $original 'original'
        Test-IrisRetired 'preview-confirm' { $null = $old.GetCurrentPropertyValue($element::NameProperty) }
        Test-Original $false
        Choose-Note 'notes-restore-original' '确认另存为新草稿'
        Test-Notice '已找回到新草稿，原件保留。' 'recovered'
        Test-Document '草稿' '3 / 3' $seed 'recovered'
    } elseif ($scenario -ceq 'restored') {
        Test-Notice $history 'history'
        Test-Document '冲突副本' '1 / 3' $copy 'copy'
        Choose-Note 'notes-next' '下一份'
        Test-Document '通用笔记' '2 / 3' $original 'original'
        Choose-Note 'notes-next' '下一份'
        Test-Document '草稿' '3 / 3' $seed 'recovered'
        $save = Read-Ready 'notes-recover' '保存此草稿为作品' $types::Button 'restored-draft'
        Write-IrisNode $save 'available'
        Test-Original $true
        Choose-Note 'notes-back' '返回'
        Test-Document '草稿' '3 / 3' $seed 'recovered'
    }
    if ($scenario -cne 'start') { Close-Page 'notes-close' 'notes-dialog' }
"""


def button(node, label):
    return f"{node} ControlType.Button {label} focus=True"


def page(node, title):
    return [button("open-palette", "命令面板"), "dialog ControlType.Window 命令面板 background=hidden",
            "palette-search ControlType.Edit 搜索命令和设置 focus=True", f"text {title}",
            button(node, title), f"dialog ControlType.Window {title} background=hidden"]


def validate_index(pid, report):
    if type(pid) is not int or pid <= 0:
        raise RuntimeError("invalid album owner")
    pattern = re.compile(rf"{pid} rows library-records 本地资料库 · 全部 focus=0 "
                         r"ids=(library-item-[1-9][0-9]{0,19})\|(library-item-[1-9][0-9]{0,19}) "
                         r"names=A\.png\|B\.png")
    records = [m.groups() for line in report.splitlines() if (m := pattern.fullmatch(line))]
    if len(records) != 1 or records[0][0] == records[0][1]:
        raise RuntimeError("two distinct library entries required")
    rows = library.expected("create", records[0])
    stop = rows.index("retired source rejected") + 1
    profile.base._compare(pid, report, [*rows[:stop], "same paused clip", "nodes removed"])


def expected_marks(stage):
    if stage not in ("edit", "reopen"):
        raise RuntimeError("invalid photo session")
    edit = stage == "edit"
    rows = [button("transport", "暂停"), button("transport", "播放")]
    empty = "未评分 · 无色标 · 保留"
    blue = "未评分 · 蓝色 · 保留"
    green = "评分 2 / 5 · 绿色 · 保留"
    rejected = "未评分 · 蓝色 · 已淘汰"

    def state(summary, message, node, label):
        rows.extend([f"marks-status ControlType.StatusBar {summary} · {message} observed",
                     f"marks-summary ControlType.Document {summary} observed", button(node, label)])

    def show(number, name, summary):
        rows.extend([f"input-status ControlType.StatusBar {number}/3  已选媒体  {name}.png observed",
                     "photo-image ControlType.Image 图片，480 × 2400 像素 observed"])
        if name == "B":
            rows.extend(["retired a-image rejected", "retired a-zoom rejected"])
        rows.extend(page("palette-photo-marks", "当前照片评分与色标"))
        state(summary, "标记只保存在本机资料中。", "marks-read", "重新读取")

    def change(node, label, summary, notice="照片标记已保存。"):
        rows.append(button(node, label))
        if node == "marks-reject":
            state(summary, notice, "marks-restore", "取消淘汰")
        else:
            state(summary, notice, node, label)
        rows.append(f"retired {node} rejected")

    leave = [button("marks-close", "关闭"), button("photo-in", "放大")]
    show(2, "A", empty if edit else blue)
    if edit:
        change("marks-rate-5", "5 星", "评分 5 / 5 · 无色标 · 保留")
        change("marks-color-blue", "蓝色标记", "评分 5 / 5 · 蓝色 · 保留")
        change("marks-unrate", "清除评分", blue, "已清除评分，色标不变。")
        change("marks-reject", "标记淘汰", rejected, "已标记淘汰。原图仍保留。")
        change("marks-undo", "撤销", blue, "已撤销本次标记。")
        change("marks-redo", "重做", rejected, "已重做本次标记。")
        change("marks-undo", "撤销", blue, "已撤销本次标记。")
    rows.extend(leave)
    show(3, "B", empty if edit else green)
    rows.append("retired a-button rejected")
    if edit:
        change("marks-rate-2", "2 星", "评分 2 / 5 · 无色标 · 保留")
        change("marks-color-green", "绿色标记", green)
    rows.extend(leave)
    if edit:
        show(2, "A", blue)
        rows.extend(["retired b-button rejected", *leave])
    rows.append("nodes removed")
    return rows


def validate_marks(pid, stage, output):
    if type(pid) is not int or pid <= 0:
        raise RuntimeError("invalid photo owner")
    profile.base._compare(pid, output, expected_marks(stage))


def validate_notes(pid, stage, output, previous):
    """Verify the revision chains, a single new checkpoint and the live owner."""
    rows = output.splitlines()
    phases = {"start": (), "peer": ("live", "seed"), "conflict": ("live", "seed", "peer", "original"),
              "history": ("live", "seed", "peer", "original", "copy"),
              "restored": ("live", "seed", "peer", "original", "copy", "recovered")}
    if (type(pid) is not int or pid <= 0 or stage not in phases or not rows
            or set(previous) != set(phases[stage])):
        raise RuntimeError("invalid note stage")
    live = re.fullmatch(rf"{pid} live ([1-9][0-9]{{0,18}})", rows[0])
    if not live:
        raise RuntimeError("missing owned note window")
    hwnd = int(live[1])
    state = dict(previous)
    wanted = [f"live {hwnd}"]

    def notice(text):
        wanted.append(f"notes-status ControlType.StatusBar {text} observed")

    def document(name, position):
        prefix = f"document {name} {position} "
        row = rows[len(wanted)] if len(wanted) < len(rows) else ""
        value = re.fullmatch(rf"{pid} {prefix}([1-9][0-9]{{0,18}})", row)
        if not value:
            raise RuntimeError("missing note revision")
        revision = int(value[1])
        if state.setdefault(name, revision) != revision:
            raise RuntimeError("unexpected note revision")
        wanted.append(f"{prefix}{revision}")

    def preview(recorded):
        wanted.append(button("notes-originals", "找回原文…"))
        wanted.append("dialog ControlType.Window 检查未收录的原文和旧修订 background=hidden")
        notice("已有找回记录，请核对历史与草稿。" if recorded else "请核对原文。确认后仅将文字另存为通用草稿，原件保留。")
        wanted.append("notes-original ControlType.Document 原文  1 / 1 seed readonly focus=True")

    saved = "已保存。选择历史可查看全部笔记。"
    history = "已保存笔记按最新修订排列，草稿在最后。"
    if stage != "conflict":
        wanted.extend([button("transport", "暂停"), button("transport", "播放"),
                       *page("palette-notes", "本机笔记与导出")])
    if stage == "start":
        state["live"] = hwnd
        notice("没有找到笔记。")
        wanted.extend([button("notes-new", "新建通用笔记"), "text 共同原文", button("notes-save", "保存作品")])
        notice(saved)
        document("seed", "1 / 1")
        wanted.extend([button("notes-append", "追加一段"), "text 首窗追加"])
    elif stage == "peer":
        if hwnd == state["live"]:
            raise RuntimeError("second edit did not use a peer")
        state["peer"] = hwnd
        notice(history)
        document("seed", "1 / 1")
        wanted.extend([button("notes-append", "追加一段"), "text 次窗追加", button("notes-save", "保存作品")])
        notice(saved)
        document("original", "1 / 1")
        if state["original"] <= state["seed"]:
            raise RuntimeError("unchanged original note revision")
    elif stage == "conflict":
        if hwnd != state["live"]:
            raise RuntimeError("original window replaced")
        wanted.extend(["draft retained", button("notes-save", "保存作品")])
        notice("作品已有更新或草稿。可将打开时的修订和本次编辑另存为副本，原作和已有草稿都会保留。")
        wanted.extend(["draft retained", button("notes-save-copy", "另存冲突副本")])
        notice("已保存为冲突副本，保留原作。")
        document("copy", "1 / 2")
        wanted.append(button("notes-next", "下一份"))
        document("original", "2 / 2")
        if state["copy"] <= state["original"]:
            raise RuntimeError("missing independent conflict copy")
    elif stage == "history":
        notice(history)
        document("copy", "1 / 2")
        wanted.append(button("notes-next", "下一份"))
        document("original", "2 / 2")
        preview(False)
        wanted.append(button("notes-back", "返回"))
        document("original", "2 / 2")
        wanted.append("retired preview-confirm rejected")
        preview(False)
        wanted.append(button("notes-restore-original", "确认另存为新草稿"))
        notice("已找回到新草稿，原件保留。")
        document("recovered", "3 / 3")
        if state["recovered"] <= state["copy"]:
            raise RuntimeError("recovery did not create a fresh checkpoint")
    else:
        notice(history)
        document("copy", "1 / 3")
        wanted.append(button("notes-next", "下一份"))
        document("original", "2 / 3")
        wanted.append(button("notes-next", "下一份"))
        document("recovered", "3 / 3")
        wanted.append("notes-recover ControlType.Button 保存此草稿为作品 available")
        preview(True)
        wanted.extend(["repeat recovery unavailable", button("notes-back", "返回")])
        document("recovered", "3 / 3")
    if stage != "start":
        wanted.append(button("notes-close", "关闭"))
    profile.base._compare(pid, output, wanted)
    return state, hwnd


class Trial(library.forward.Trial):
    def read(self, player, stage, prior=0):
        if player.poll() is not None:
            raise RuntimeError("ordinary process exited before observation")
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", helper(stage)]
        if len(subprocess.list2cmdline(command).encode("utf-16-le")) >= 65534:
            raise RuntimeError("UIA command exceeds the Windows limit")
        env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1", IRIS_UIA_PRIOR=str(prior))
        try:
            report = profile._command(command, self.root, env, 60)
        except RuntimeError as error:
            raise RuntimeError(f"{stage} UIA failed ({error})") from None
        if stage not in ("index", "edit", "reopen") and player.poll() is not None:
            raise RuntimeError("window owner exited during observation")
        return report

    def import_marks(self, parent, album):
        # The UI has registered both images, so the ordinary offline commands
        # must now return positive receipts, not just reject unknown files.
        trial = maintenance.Maintenance(self.binary, self.root, self.env)
        source = trial.old
        # This probe selects media stores only. Building the unrelated
        # note attachment tree adds two 64-character keys to the UIA path
        # and can exceed MAX_PATH on a standard Windows account.
        source.mkdir(mode=0o700)
        for lock in (".iris-instance.lock", ".iris-profile-restore.lock"):
            maintenance.create(source / lock)
        cases = {
            "annotations": (2, {
                (album / "A.png").as_uri(): dict(rating=0, color="blue", rejected=False, markers={}),
                (album / "B.png").as_uri(): dict(rating=2, color="green", rejected=False, markers={}),
            }),
            "folder-skips": (1, dict(version=1, folders={
                str(album): dict(intro_seconds=10, outro_seconds=45)
            })),
        }
        for name, (count, document) in cases.items():
            data = json.dumps(document).encode()
            maintenance.create(source / (name + ".json"), data)
            maintenance.create(source / (name + ".lock"))
            before = restart.snapshot(source)
            action = "import-" + name
            args = trial.args(action, parent=parent)
            fields = dict(items=count, source_bytes=len(data), offline=0, duplicates=0, unmatched=0)
            for status, outcome in (("ready", "imported"), ("already-matches", "already-matches")):
                maintenance.review(trial, args, action, dict(fields, status=status),
                                   completed=dict(outcome=outcome), watch=(parent,))
                restart.require(before == restart.snapshot(source), "import changed a legacy original")

    def exercise(self, *, defaults=False, legacy=False):
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        anchor = library.make_inputs(self.root)
        album = anchor.parent / "album"
        before = restart.snapshot(anchor.parent)
        parent = self.root / ("Iris Next Dev" if defaults else "普通资料")
        verify = ("--profile-dir", parent)
        selector = () if defaults else verify
        if defaults:
            if Path(self.env["APPDATA"]) != self.root or parent.exists():
                raise RuntimeError("expected a fresh isolated default")
        else:
            parent.mkdir()
            if self.run(*selector, "--init-profile") != b"iris-next: profile initialized\n":
                raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"

        def check_release():
            if self.run(*verify, "--verify-profile") != b"iris-next: profile verified\n":
                raise RuntimeError("profile lease was not released")
            files = restart.snapshot(selected)
            if (restart.snapshot(anchor.parent) != before or files.get(Path("profile.id")) != marker
                    or any(self.root.glob("iris-next-dev-*"))):
                raise RuntimeError("unexpected change to original media, profile identity or ownership")
            return {p: info for p, info in files.items() if p.parent == Path("works") and p.suffix == ".md"}

        with self.window(*selector, "--", anchor) as player:
            validate_index(player.pid, self.read(player, "index"))
        marker = restart.snapshot(selected)[Path("profile.id")]
        check_release()

        if legacy:
            self.import_marks(parent, album)
            check_release()
        for stage in (("reopen",) if legacy else ("edit", "reopen")):
            with self.window(*selector, "--", anchor, album / "A.png", album / "B.png") as player:
                validate_marks(player.pid, stage, self.read(player, stage))
            check_release()

        if legacy:
            return
        with self.window(*selector, "--", anchor) as player:
            state, original = validate_notes(player.pid, "start", self.read(player, "start"), {})
            if self.run(*selector, "--", anchor):
                raise RuntimeError("unexpected second open response")
            state, peer = validate_notes(player.pid, "peer", self.read(player, "peer", original), state)
            self.close(player, {0: (original,), 1: (peer,)}, 1)
            state, _ = validate_notes(player.pid, "conflict", self.read(player, "conflict", original), state)
            self.close(player, {0: (original,)}, 0)
        # Compare immutable work files only while the player has released
        # the temporary profile. Recovery should add just a draft checkpoint.
        works = check_release()
        texts = ("共同原文", "共同原文\n\n首窗追加", "共同原文\n\n次窗追加")
        if len(works) != len(texts) or {info[-1] for info in works.values()} != {
            hashlib.sha256(text.encode()).digest() for text in texts
        }:
            raise RuntimeError("expected the detached original and both saved revisions")
        for stage in ("history", "restored"):
            with self.window(*selector, "--", anchor) as player:
                state, final = validate_notes(player.pid, stage, self.read(player, stage), state)
                self.close(player, {0: (final,)}, 0)
            if check_release() != works:
                raise RuntimeError("draft recovery changed immutable works")


def run(binary, *, defaults=False, legacy=False):
    if sys.platform != "win32":
        raise RuntimeError("photo marks UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    with tempfile.TemporaryDirectory(prefix="iris-library-uia-") as temp:
        root = Path(temp).resolve(strict=True)
        env = restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT") or not re.fullmatch("[a-zA-Z]:", root.drive):
            raise RuntimeError("a local Windows temporary folder and system directory are required")
        Trial(binary, root, env).exercise(defaults=defaults, legacy=legacy)
    if legacy:
        print("Verified indexed annotations and folder skips, idempotent receipts and visible imported colors")
        return
    print("Verified ordinary photo marks, conflict copy and one recovered draft across restarts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ordinary-bin", required=True, type=Path, help="Iris Next built without devtools")
    parser.add_argument("--defaults", action="store_true", help="no profile options, use a new isolated APPDATA")
    parser.add_argument("--legacy", action="store_true", help="confirm metadata imports and read the marks back via UIA")
    args = parser.parse_args()
    try:
        run(args.ordinary_bin, defaults=args.defaults, legacy=args.legacy)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Photo and note launch or cleanup failed ({type(error).__name__})")
