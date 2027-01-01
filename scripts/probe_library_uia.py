"""Exercise favorites, missing folders and duplicate playlist entries on Windows.

Use an idle, visible Windows desktop and the ordinary Iris binary. A freshly
initialized profile owns three sessions. The only system picker target is the
generated album, selected with UIA under the current player's modal window.
No global input, developer profile, database edits or desktop enumeration.
"""
import argparse
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_forward_uia as forward
    from . import probe_gallery_uia as gallery
else:
    import probe_forward_uia as forward
    import probe_gallery_uia as gallery

restart = forward.restart
profile = gallery.profile


def prepare_picker_home(root):
    # An empty redirected Windows profile otherwise opens a "Desktop is
    # unavailable" system warning on top of the real folder dialog.
    for leaf in ("Desktop", "Documents"):
        (root / leaf).mkdir()


def make_inputs(root):
    prepare_picker_home(root)
    media = root / "media"
    media.mkdir()
    album = media / "album"
    album.mkdir()
    for i, name in enumerate(("A.png", "B.png")):
        gallery.photo.make_strip(album / name, bool(i))
    # Same basename in a sibling, never selected, and a distinct paused video.
    other = media / "other"
    other.mkdir()
    gallery.photo.make_strip(other / "A.png", True)
    anchor = media / "anchor.y4m"
    restart.write_clip(anchor)
    return anchor


# GPUI passes the Iris HWND to IFileOpenDialog::Show and sets
# the affirmative button label to this particular operation's prompt.
# The Windows common dialog may expose its exact edt1 HWND as a blank
# Pane without ValuePattern. Pin that focused proxy before and after the
# edit. The native GETTEXT and GETTEXTLENGTH checks still apply at submit.
PICKER_API = r"""
[DllImport("user32.dll")] static extern IntPtr GetLastActivePopup(IntPtr hwnd);
[DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr hwnd, uint cmd);
[DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr hwnd);
[DllImport("user32.dll")] static extern bool IsWindow(IntPtr hwnd);
[DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
[DllImport("user32.dll")] static extern bool IsChild(IntPtr parent, IntPtr child);
[DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr hwnd);
[DllImport("user32.dll", ExactSpelling=true)] static extern int GetWindowLongW(IntPtr hwnd, int index);
[DllImport("user32.dll", CharSet=CharSet.Unicode)]
static extern int GetClassName(IntPtr hwnd, System.Text.StringBuilder name, int size);
delegate bool Visit(IntPtr child, IntPtr data);
[DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr root, Visit visit, IntPtr data);
[StructLayout(LayoutKind.Sequential)]
struct Gui {
    public int size, flags;
    public IntPtr active, focus, capture, menu, moving, caret;
    public int left, top, right, bottom;
}
[DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint thread, ref Gui data);
[DllImport("user32.dll", ExactSpelling=true, CharSet=CharSet.Unicode)]
static extern IntPtr SendMessageTimeoutW(IntPtr hwnd, uint msg, IntPtr w, System.Text.StringBuilder text,
    uint flags, uint ms, out IntPtr result);
[DllImport("user32.dll", ExactSpelling=true, CharSet=CharSet.Unicode)]
static extern IntPtr SendMessageTimeoutW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l,
    uint flags, uint ms, out IntPtr result);

static bool Ours(IntPtr hwnd, int pid) {
    int owner;
    return hwnd != IntPtr.Zero && GetWindowThreadProcessId(hwnd, out owner) != 0 && owner == pid;
}

static bool Kind(IntPtr hwnd, string expected) {
    var name = new System.Text.StringBuilder(32);
    return GetClassName(hwnd, name, name.Capacity) > 0 && name.ToString() == expected;
}

public static IntPtr Picker(IntPtr main, int pid) {
    IntPtr popup = GetForegroundWindow();
    return Ours(main, pid) && popup != main && Active(popup, pid)
        && GetWindow(popup, 4) == main && GetLastActivePopup(main) == popup
        && !IsWindowEnabled(main) && IsWindowEnabled(popup) && IsWindowVisible(popup)
        && Kind(popup, "#32770") ? popup : IntPtr.Zero;
}

public sealed class Folder {
    readonly IntPtr main, popup;
    readonly int pid;
    readonly string prompt;
    IntPtr button, edit;
    public Folder(IntPtr main, int pid, IntPtr popup, string prompt) {
        this.main = main; this.pid = pid; this.popup = popup; this.prompt = prompt;
    }

    bool Live() {
        return popup != IntPtr.Zero && Picker(main, pid) == popup;
    }

    bool Control(IntPtr child, int id, string kind) {
        return Ours(child, pid) && IsChild(popup, child) && GetDlgCtrlID(child) == id
            && IsWindowVisible(child) && IsWindowEnabled(child) && Kind(child, kind);
    }

    bool EqualsText(IntPtr child, string expected) {
        IntPtr result;
        var buffer = new System.Text.StringBuilder(expected.Length + 2);
        return Live() && Ours(child, pid) && IsChild(popup, child)
            && SendMessageTimeoutW(child, 0x000D, (IntPtr)buffer.Capacity, buffer, 3, 1200, out result) != IntPtr.Zero
            && result.ToInt64() == expected.Length && buffer.ToString() == expected;
    }

    public string Check() {
        if (!Live()) return "modal";
        IntPtr ok = IntPtr.Zero, field = IntPtr.Zero;
        bool invalid = false;
        int count = 0;
        EnumChildWindows(popup, delegate(IntPtr child, IntPtr data) {
            if (++count > 192) invalid = true;
            if (Control(child, 1, "Button")) {
                if (ok != IntPtr.Zero) invalid = true;
                ok = child;
            } else if (Control(child, 1152, "Edit")) {
                if (field != IntPtr.Zero) invalid = true;
                field = child;
            }
            return !invalid;
        }, IntPtr.Zero);
        if (invalid) return "ambiguous";
        if (ok == IntPtr.Zero) return "button";
        if (field == IntPtr.Zero) return "field";
        if ((GetWindowLongW(field, -16) & 0x800) != 0) return "readonly";
        if (button != IntPtr.Zero && (ok != button || field != edit)) return "replaced";
        if (!EqualsText(ok, prompt)) return "label";
        if (!Live() || !Control(ok, 1, "Button") || !Control(field, 1152, "Edit")) return "changed";
        button = ok; edit = field;
        return "ok";
    }

    public bool Same(Folder other) {
        return other != null && popup == other.popup && edit == other.edit && button == other.button;
    }

    public bool Focused() {
        int owner;
        uint thread = GetWindowThreadProcessId(popup, out owner);
        var data = new Gui();
        data.size = Marshal.SizeOf(data);
        return thread != 0 && owner == pid && GetGUIThreadInfo(thread, ref data)
            && data.active == popup && data.focus == edit && Live();
    }

    public bool Focus() {
        IntPtr ignored;
        return Check() == "ok" && (Focused() ||
            SendMessageTimeoutW(popup, 0x0028, edit, (IntPtr)1, 3, 1500, out ignored) != IntPtr.Zero);
    }

    public IntPtr Edit { get { return edit; } }

    public bool Write(string path) {
        IntPtr result;
        return Check() == "ok" && Focused()
            && SendMessageTimeoutW(edit, 0x00B1, IntPtr.Zero, (IntPtr)(-1), 3, 1200, out result) != IntPtr.Zero
            && Check() == "ok" && Focused()
            && SendMessageTimeoutW(edit, 0x00C2, IntPtr.Zero, new System.Text.StringBuilder(path), 3, 1500, out result)
                != IntPtr.Zero;
    }

    public bool Modified() {
        IntPtr flag;
        return Check() == "ok" && Focused()
            && SendMessageTimeoutW(edit, 0x00B8, IntPtr.Zero, IntPtr.Zero, 3, 1200, out flag) != IntPtr.Zero
            && flag != IntPtr.Zero;
    }

    public bool Closed() {
        return Active(main, pid) && IsWindowEnabled(main) && !IsWindow(popup)
            && GetLastActivePopup(main) == main;
    }

    public bool Matches(string path) {
        IntPtr size;
        return Check() == "ok" && Focused() && EqualsText(edit, path)
            && SendMessageTimeoutW(edit, 0x000E, IntPtr.Zero, IntPtr.Zero, 3, 1200, out size) != IntPtr.Zero
            && size.ToInt64() == path.Length && Focused();
    }

    public bool Accept(string path) {
        IntPtr ignored;
        return Modified() && Matches(path) && Check() == "ok" && Focused()
            && SendMessageTimeoutW(button, 0x00F5, IntPtr.Zero, IntPtr.Zero, 3, 3000, out ignored) != IntPtr.Zero;
    }
}

public static Folder Bind(IntPtr main, int pid, IntPtr popup, string prompt) {
    return new Folder(main, pid, popup, prompt);
}
"""


PICKER = r"""
    function Assert-Album {
        if ([Environment]::CurrentDirectory -ine $env:TEMP -or $env:TEMP -ine $env:USERPROFILE -or
            [IO.Path]::GetFileName($env:TEMP) -cnotmatch '^iris-library-uia-[a-z0-9_]+$' -or
            $album -cnotmatch '^[A-Za-z]:\\' -or $album.Contains('%') -or
            [IO.DriveInfo]::new([IO.Path]::GetPathRoot($album)).DriveType.ToString() -cne 'Fixed') {
            throw 'unexpected fixture root'
        }
        for ($dir = [IO.DirectoryInfo]::new($album); $dir; $dir = $dir.Parent) {
            if (!$dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw 'unsafe folder'
            }
        }
        if ([IO.Directory]::GetFileSystemEntries($album).Length -ne 2) { throw 'wrong album size' }
        foreach ($leaf in 'A.png', 'B.png') {
            $file = [IO.FileInfo]::new([IO.Path]::Combine($album, $leaf))
            if (!$file.Exists -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw 'unsafe album entry'
            }
        }
    }

    function Assert-Picker($part) {
        $script:stage = 'folder-' + $part + '-owner'
        if ($player.HasExited -or $dialog.Current.ClassName -cne '#32770' -or
            $dialog.Current.ProcessId -ne $player.Id -or $dialog.Current.NativeWindowHandle -ne $popup.ToInt64()) {
            throw 'picker changed'
        }
        $issue = $picker.Check()
        $script:stage = 'folder-' + $part + '-' + $issue
        if ($issue -cne 'ok') { throw 'picker control changed' }
    }

    function Read-FolderField($phase) {
        $script:stage = "folder-$phase-native"
        if (!$picker.Focused()) { return }
        $script:stage = "folder-$phase-missing"
        $focus = [System.Windows.Automation.PropertyCondition]::new($element::HasKeyboardFocusProperty, $true)
        $peers = $dialog.FindAll($scope, $focus)
        if (!$peers.Count) { return }
        $script:stage = "folder-$phase-ambiguous"
        if ($peers.Count -ne 1) { throw 'ambiguous focus' }
        $entry = $peers[0]
        $info = $entry.Current
        $script:stage = "folder-$phase-owner"
        if ($info.ProcessId -ne $player.Id) { throw 'foreign focus' }
        $script:stage = "folder-$phase-list"
        if ($info.ControlType -in $types::List,$types::ListItem,$types::Tree,$types::TreeItem) { return }
        $script:stage = "folder-$phase-address"
        if ($info.Name -match '地址|搜索|Address|Search' -or $info.AutomationId -ceq '41477') { return }
        $script:stage = "folder-$phase-role"
        if ($info.ControlType -eq $types::Pane) {
            $script:stage = "folder-$phase-pane"
            if ([long]$info.NativeWindowHandle -ne $picker.Edit.ToInt64() -or $info.AutomationId -cne '1152' -or
                $info.IsKeyboardFocusable -or ($info.Name -and ($phase -cne 'post' -or
                ![string]::Equals($info.Name,$album))) -or
                ![System.Windows.Automation.Automation]::Compare($entry, $element::FromHandle($picker.Edit))) {
                throw 'wrong proxy'
            }
        } else {
            if ($info.ControlType -ne $types::Edit -or !$info.IsKeyboardFocusable) { return }
            $script:stage = "folder-$phase-handle"
            if ($info.NativeWindowHandle -notin 0,$picker.Edit.ToInt64()) { throw 'wrong field' }
        }
        $script:stage = "folder-$phase-focus"
        if ($info.HasKeyboardFocus -and $info.IsEnabled -and !$info.IsOffscreen -and $picker.Focused()) { return $entry }
    }

    function Add-Album {
        Assert-Album
        Invoke-IrisButton (Get-IrisFocus 'gallery-more' '列表选项' $true)
        $add = Get-IrisFocus 'gallery-add' '添加目录到资料库' $true
        $oldAdd = $add.GetCurrentPattern($invoke)
        Invoke-IrisButton $add
        $script:seen = $null
        $pinned = Wait-Iris 'folder-picker' {
            $prior = $script:seen
            $script:seen = $null
            $script:stage = 'folder-picker-modal'
            $popup = [IrisProbe.Window]::Picker($handle, $player.Id)
            if ($popup -eq [IntPtr]::Zero) { return }
            try {
                $dialog = $element::FromHandle($popup)
                if ($dialog.Current.ClassName -cne '#32770' -or $dialog.Current.ProcessId -ne $player.Id -or
                    $dialog.Current.NativeWindowHandle -ne $popup.ToInt64() -or
                    !$dialog.Current.IsEnabled -or $dialog.Current.IsOffscreen) { return }
                $picker = [IrisProbe.Window]::Bind($handle, $player.Id, $popup, '将此文件夹的媒体加入资料库')
                $issue = $picker.Check()
                $script:stage = 'folder-picker-' + $issue
                if ($issue -ceq 'ambiguous') { throw 'ambiguous picker controls' }
                if ($issue -cne 'ok') { return }
                $sample = @{hwnd=$popup; frame=$dialog; controls=$picker}
                if ($prior -and $picker.Same($prior.controls) -and
                    [System.Windows.Automation.Automation]::Compare($prior.frame, $dialog)) { return $sample }
                $script:seen = $sample
            } catch [System.Windows.Automation.ElementNotAvailableException] {
                $script:stage = 'folder-picker-retired'
            }
        }
        $popup = $pinned.hwnd
        $dialog = $pinned.frame
        $picker = $pinned.controls
        Assert-Picker 'focus'
        $script:stage = 'folder-focus-set'
        if (!$picker.Focus()) { throw 'focus failed' }
        $field = Wait-Iris 'folder-focus' {
            Assert-Picker 'focus'
            Read-FolderField 'pre'
        }
        $fieldType = $field.Current.ControlType
        Assert-Album
        Assert-Picker 'write'
        $script:stage = 'folder-value-set'
        if (!$picker.Write($album)) { throw 'write failed' }
        $null = Wait-Iris 'folder-readback' {
            Assert-Picker 'readback'
            $script:stage = 'folder-readback-value'
            if (!$picker.Matches($album)) { return }
            $script:stage = 'folder-modified'
            if (!$picker.Modified()) { return }
            $entry = Read-FolderField 'post'
            if (!$entry) { return }
            $script:stage = 'folder-edit-replaced'
            if ($entry.Current.ControlType -ne $fieldType -or
                ![System.Windows.Automation.Automation]::Compare($field, $entry)) { throw 'changed field' }
            $script:stage = 'folder-edit-value'
            $value = $null
            if ($entry.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$value)) {
                return $value.Current.Value -ceq $album
            }
            return $entry.Current.ControlType -eq $types::Pane -and $picker.Matches($album)
        }
        Assert-Album
        Assert-Picker 'invoke'
        $script:stage = 'folder-invoke-button'
        if (!$picker.Accept($album)) { throw 'confirmation failed' }
        $null = Wait-Iris 'folder-closed' { $picker.Closed() }
        Assert-IrisOwner $window
        [Console]::WriteLine(('{0} folder owned verified' -f $player.Id))
        Read-Album 0
        Test-IrisRetired 'add' { $oldAdd.Invoke() }
    }
"""


# Compare roles, accessible names, selection membership and actual focus at
# every projection. Directory names are checked locally and never reported.
OBSERVE = r"""
    $choice = [System.Windows.Automation.SelectionItemPattern]::Pattern
    $selection = [System.Windows.Automation.SelectionPattern]::Pattern
    $itemType = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::ListItem)
    $album = [IO.Path]::Combine($env:TEMP, 'media', 'album')
    $path = '\\?\' + $album
    $all = '本地资料库 · 全部'
    $stars = '本地资料库 · 收藏'
    $lost = '本地资料库 · 失联'
    $one = '收藏 · A.png'
    $missing = @('失联 · 收藏 · A.png', '失联 · B.png')
    $songs = @('1. A.png', '2. B.png', '3. A.png')
    $script:sources = $null

    $script:visit = 0
    $same = [System.Windows.Automation.Automation]

    # A pending collection or playlist only exposes Back. Require two
    # complete reads of the same live page, actual action and focused peer.
    # This helper only observes. Never replay a click or move focus here.
    function Wait-Rows($reader) {
        $script:visit += 1
        $script:prior = $null
        $script:expired = $false
        $script:retired = 0
        $readingRows = $true
        $book = $id -ceq 'library-records'
        $gallery = $id -ceq 'gallery-list'
        $button = if ($book) { 'library-refresh' } elseif ($title -ceq '列表项目') { 'playlist-play' }
            elseif ($labels.Count) { 'playlist-open' } else { 'playlist-new' }
        try {
            return Wait-Iris ('rows-' + $script:visit) {
                $prev = $script:prior
                $script:prior = $null
                try {
                    $result = & $reader
                    if (!$result) { return }
                    if ($gallery) { return $result }
                    $script:miss = 13
                    $ready = Find-IrisNode $button
                    $page = Find-IrisNode $id
                    if (!$ready -or !$page) { return }
                    if ($ready.Current.ControlType -ne $types::Button -or !$ready.Current.IsEnabled) { throw 'invalid action' }
                    $script:miss = 14
                    if ($prev -and $same::Compare($prev.page,$page) -and $same::Compare($prev.action,$ready) -and
                        $same::Compare($prev.row,$script:focused)) { return $result }
                    $script:prior = @{page=$page; action=$ready; row=$script:focused}
                } catch [System.Windows.Automation.ElementNotAvailableException] {
                    $script:miss = 0
                    $script:retired += 1
                    Assert-IrisOwner $window
                }
            }
        } catch {
            if ($script:expired) { $script:stage = 'rows-{0}-{1}-{2}' -f $script:visit,$script:miss,$script:retired }
            throw
        }
    }

    function Read-Rows($id, $title, $at, [string[]]$labels) {
        $result = Wait-Rows {
            $list = Find-IrisNode $id
            if (!$list) { $script:miss = 1; return }
            if ($list.Current.Name -cne $title) { $script:miss = 2; return }
            if ($list.Current.ControlType -ne $types::List -or !$list.Current.IsKeyboardFocusable -or
                !$list.Current.IsEnabled -or $list.Current.Orientation.ToString() -cne 'Vertical') {
                throw 'wrong list'
            }
            $rows = $list.FindAll($scope, $itemType)
            if ($rows.Count -ne $labels.Count) { $script:miss = 3; return }
            $picks = @($list.GetCurrentPattern($selection).Current.GetSelection())
            if ($at -eq -1) {
                if ($rows.Count -or $picks.Count -or !$list.Current.HasKeyboardFocus) { $script:miss = 10; return }
                $script:focused = $list
            } else {
                if ($at -ge $rows.Count -or $picks.Count -ne 1) { $script:miss = 4; return }
                Assert-IrisOwner $picks[0]
                if (!$same::Compare($picks[0], $rows[$at])) { $script:miss = 5; return }
                $script:focused = $rows[$at]
            }
            $names = @()
            $ids = @()
            for ($i = 0; $i -lt $rows.Count; ++$i) {
                $row = $rows[$i]
                Assert-IrisOwner $row
                $info = $row.Current
                $selected = $row.GetCurrentPattern($choice).Current
                if ($selected.IsSelected -ne ($at -eq $i) -or $info.HasKeyboardFocus -ne ($at -eq $i)) {
                    $script:miss = 6 + $i; return
                }
                if (!$info.IsEnabled -or !$selected.SelectionContainer -or
                    !$same::Compare($selected.SelectionContainer, $list)) {
                    throw 'foreign selection'
                }
                $name = $info.Name
                $identity = $info.AutomationId
                if ($book) {
                    if ($name -ceq ($labels[$i] + ' · ' + $path)) {
                        $name = $name.Substring(0, $name.Length - $path.Length - 3)
                    } else { $script:miss = 11 + $i; return }
                    if ($identity -cnotmatch '^library-item-[1-9][0-9]{0,19}$') { throw 'wrong record' }
                } elseif ($id -ceq 'playlist-rows') {
                    if ($identity -cne ('playlist-item-' + $i)) { throw 'wrong list index' }
                } elseif ($gallery -and $identity -cmatch '^gallery-source-([1-9][0-9]*)-([1-9][0-9]*)$') {
                    if (!$i) { $source = $Matches[1] }
                    if ($source -cne $Matches[1]) { throw 'mixed grants' }
                } elseif (!$gallery -or $identity -cne 'gallery-option-1') {
                    throw 'wrong gallery origin'
                }
                if ($name -cne $labels[$i]) { $script:miss = 8 + $i; return }
                if ($identity -cin $ids) { throw 'duplicate visible node' }
                $ids += $identity
                $names += $name
            }
            if ($gallery -and $rows.Count -eq 2) {
                if ($ids[0] -cnotlike 'gallery-source-*' -or $ids[1] -cnotlike 'gallery-source-*') {
                    throw 'not a library source'
                }
                if ($script:sources -and $script:sources -cne ($ids -join '|')) { throw 'source changed' }
                $script:sources = $ids -join '|'
                $ids = @('source-a', 'source-b')
            }
            return ('{0} rows {1} {2} focus={3} ids={4} names={5}' -f $player.Id, $id, $list.Current.Name,
                $at, ($ids -join '|'), ($names -join '|'))
        }
        Assert-IrisOwner $script:focused
        if (!$script:focused.Current.HasKeyboardFocus) { throw 'lost projection focus' }
        [Console]::WriteLine($result)
    }

    function Read-Album($at) {
        Read-Rows 'gallery-list' '图库项目' $at @('图片，A.png，缩略图已就绪', '图片，B.png，缩略图已就绪')
    }

    function Read-Anchor {
        Read-Rows 'gallery-list' '图库项目' 0 @('当前目标，影音，anchor.y4m')
    }

    function Test-Playback {
        $button = Find-IrisNode 'transport'
        $bar = Find-IrisNode 'position'
        if (!$button -or !$bar -or (Find-IrisNode 'launch-mode') -or (Find-IrisNode 'photo-image') -or
            $button.Current.Name -cne '播放' -or $bar.Current.ControlType -ne $types::Slider -or
            !$same::Compare($button, $pause) -or
            !$same::Compare($bar, $clock)) { throw 'changed queue' }
        $now = $bar.GetCurrentPattern($range).Current
        if ($now.Maximum -ne 10 -or $now.Minimum -ne 0 -or $now.Value -ne $position) {
            throw 'playback moved'
        }
        [Console]::WriteLine(('{0} same paused clip' -f $player.Id))
    }

    function Notice($label, $tag) {
        # These Status peers have names but no public AutomationId.
        $noticeName = [System.Windows.Automation.PropertyCondition]::new($element::NameProperty, $label)
        $statusType = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::StatusBar)
        $cond = [System.Windows.Automation.AndCondition]::new($noticeName, $statusType)
        $null = Wait-Iris $tag {
            Assert-IrisOwner $window
            $hits = $window.FindAll($scope, $cond)
            if ($hits.Count -gt 1) { throw 'ambiguous notice' }
            if ($hits.Count -eq 1) {
                Assert-IrisOwner $hits[0]
                $hits[0].Current.ControlType -eq $types::StatusBar -and $hits[0].Current.Name -ceq $label
            }
        }
        [Console]::WriteLine(('{0} status {1}' -f $player.Id, $tag))
    }

    function Click-Control($id, $label) {
        $control = Get-IrisFocus $id $label $true
        if (!$control.Current.HasKeyboardFocus -or $control.Current.AutomationId -cne $id -or
            $control.Current.Name -cne $label) { throw 'button changed' }
        Invoke-IrisButton $control
    }

    function Show-Library {
        Click-Control 'gallery-more' '列表选项'
        Click-Control 'gallery-library' '资料库'
    }

    function Read-All {
        Read-Rows 'library-records' $all 0 @($one, 'B.png')
    }

    function Read-Favorites {
        Click-Control 'library-filter' '切换资料库筛选 · 收藏'
        Read-Rows 'library-records' $stars 0 @($one)
    }

    function Review-Offline {
        Click-Control 'library-offline' '查看标记此目录失联的影响'
        $script:cancel = Get-IrisFocus 'library-cancel' '取消并返回资料库' $false
        $review = '将以下目录标记为失联' + [char]10 + $path + [char]10 + '2 个可用项目将标为失联。原文件、收藏和播放记录会保留。'
        Notice $review 'two-reviewed'
        if ((Find-IrisNode 'library-records') -or (Find-IrisNode 'library-open')) { throw 'background active' }
    }

    function Show-Playlists {
        Click-Control 'gallery-playlists' '播放列表'
    }

    function Open-Playlist($count) {
        Read-Rows 'playlist-rows' '播放列表' 0 @(('双图 · ' + $count + ' 项'))
        Click-Control 'playlist-open' '查看所选列表'
    }

    function Back-FromPlaylist($count) {
        Click-Control 'playlist-back' '返回上一层'
        Read-Rows 'playlist-rows' '播放列表' 0 @(('双图 · ' + $count + ' 项'))
        Click-Control 'gallery-files' '文件'
    }

    $pause = Pause-IrisTrack
    $clock = Wait-Iris 'position' { Find-IrisNode 'position' }
    Test-IrisRange 'position' 1.5 $true
    $position = $clock.GetCurrentPattern($range).Current.Value
    $trigger = Get-IrisFocus 'tools' '展开右栏' $true
    $expand = $trigger.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
    if ($expand.Current.ExpandCollapseState.ToString() -cne 'Collapsed') { throw 'unexpected panel' }
    Assert-IrisOwner $trigger
    $expand.Expand()
    Read-Anchor
    Test-Playback
"""


CREATE = r"""
    Add-Album
    $source = $script:focused.GetCurrentPattern($choice)
    Show-Library
    Read-Rows 'library-records' $all 0 @('A.png', 'B.png')
    Test-IrisRetired 'source' { $source.Select() }
    $star = Get-IrisFocus 'library-favorite' '加入收藏' $true
    $oldStar = $star.GetCurrentPattern($invoke)
    Invoke-IrisButton $star
    Read-All
    Notice '已加入收藏' 'favorite'
    Test-IrisRetired 'favorite' { $oldStar.Invoke() }
    $oldRow = $script:focused.GetCurrentPattern($choice)
    Read-Favorites
    Test-IrisRetired 'record' { $oldRow.Select() }
    Click-Control 'library-filter' '切换资料库筛选 · 失联'
    Read-Rows 'library-records' $lost -1 @()
    if ((Find-IrisNode 'library-open') -or (Find-IrisNode 'library-offline')) { throw 'empty actions' }
    Click-Control 'library-filter' '切换资料库筛选 · 全部'
    Read-All
    Review-Offline
    $oldConfirm = (Find-IrisNode 'library-confirm-offline').GetCurrentPattern($invoke)
    Send-IrisKey 27
    Read-All
    Notice '已取消，请刷新核对当前状态' 'cancelled'
    Test-IrisRetired 'confirm' { $oldConfirm.Invoke() }
    Click-Control 'library-refresh' '刷新资料记录，不扫描目录'
    Read-All
    Click-Control 'library-back' '返回图库'
    Read-Album 0
    Test-Playback

    Show-Playlists
    $null = Wait-Iris 'new-list' { Find-IrisNode 'playlist-new' }
    Read-Rows 'playlist-rows' '播放列表' -1 @()
    Click-Control 'playlist-new' '用图库所选项目新建列表'
    $field = Wait-Iris 'playlist-name' {
        $entry = Find-IrisNode 'playlist-name'
        if ($entry -and $entry.Current.HasKeyboardFocus) { $entry }
    }
    if ($field.Current.ControlType -ne $types::Edit -or $field.Current.Name -cne '播放列表名称' -or
        !$field.Current.IsKeyboardFocusable) { throw 'wrong list editor' }
    Write-IrisNode $field ('focus=' + $field.Current.HasKeyboardFocus)
    Test-IrisText $field '双图'
    Click-Control 'playlist-create' '创建播放列表'
    Read-Rows 'playlist-rows' '列表项目' 0 @('1. A.png')
    Click-Control 'playlist-append' '追加图库所选项目'
    Read-Rows 'playlist-rows' '列表项目' 1 @('1. A.png', '2. A.png')
    Back-FromPlaylist 2
    Read-Album 0
    Assert-IrisOwner $script:focused
    if (!$script:focused.Current.HasKeyboardFocus -or $script:focused.Current.ControlType -ne $types::ListItem -or
        ![IrisProbe.Window]::ListKey($handle, $player.Id, 40)) { throw 'gallery lost focus' }
    Read-Album 1
    Show-Playlists
    Open-Playlist 2
    Read-Rows 'playlist-rows' '列表项目' 0 @('1. A.png', '2. A.png')
    Click-Control 'playlist-append' '追加图库所选项目'
    Read-Rows 'playlist-rows' '列表项目' 2 @('1. A.png', '2. A.png', '3. B.png')
    $oldSlot = $script:focused.GetCurrentPattern($choice)
    $move = Get-IrisFocus 'playlist-up' '将所选项目上移' $true
    $oldMove = $move.GetCurrentPattern($invoke)
    Invoke-IrisButton $move
    Read-Rows 'playlist-rows' '列表项目' 1 $songs
    Test-IrisRetired 'slot' { $oldSlot.Select() }
    Test-IrisRetired 'move' { $oldMove.Invoke() }
    Back-FromPlaylist 3
    Read-Album 1
    Test-Playback
"""


REOPEN = r"""
    Show-Playlists
    Open-Playlist 3
    if ((Find-IrisNode 'playlist-new') -or (Find-IrisNode 'playlist-append')) { throw 'implicit grant' }
    Read-Rows 'playlist-rows' '列表项目' 0 @('失联或未授权 · 1. A.png', '失联或未授权 · 2. B.png', '失联或未授权 · 3. A.png')
    Click-Control 'playlist-play' '播放所选项目'
    Notice '请返回图库添加原目录，再打开列表' 'playlist-denied'
    Back-FromPlaylist 3
    Read-Anchor
    Test-Playback

    Show-Library
    Read-All
    Read-Favorites
    Click-Control 'library-open' '播放当前已授权项目'
    Notice '请在图库添加此项目所在目录再播放' 'library-denied'
    Test-Playback
    Review-Offline
    $oldCancel = $script:cancel.GetCurrentPattern($invoke)
    $yes = Get-IrisFocus 'library-confirm-offline' '确认将目录标记为失联' $true
    $oldConfirm = $yes.GetCurrentPattern($invoke)
    Invoke-IrisButton $yes
    Read-Rows 'library-records' $lost 0 $missing
    Notice '已标记目录失联，原文件保持不变' 'offline'
    Test-IrisRetired 'cancel' { $oldCancel.Invoke() }
    Test-IrisRetired 'confirm' { $oldConfirm.Invoke() }
    if ((Find-IrisNode 'library-open') -or (Find-IrisNode 'library-offline')) { throw 'offline play' }
    $null = Get-IrisFocus 'library-folder' '在所选目录仅核对此项的同名文件' $true
    $null = Get-IrisFocus 'library-file' '为失联项目选择新文件' $true
    Test-Playback
"""


RECOVER = r"""
    Show-Library
    Read-Rows 'library-records' $all 0 $missing
    Click-Control 'library-filter' '切换资料库筛选 · 收藏'
    Read-Rows 'library-records' $stars 0 @('失联 · 收藏 · A.png')
    Click-Control 'library-filter' '切换资料库筛选 · 失联'
    Read-Rows 'library-records' $lost 0 $missing
    Click-Control 'library-back' '返回图库'
    Read-Anchor
    Add-Album
    Show-Library
    Read-All
    Read-Favorites
    Click-Control 'library-filter' '切换资料库筛选 · 失联'
    Read-Rows 'library-records' $lost -1 @()
    Click-Control 'library-back' '返回图库'
    Read-Album 0
    Show-Playlists
    Open-Playlist 3
    Read-Rows 'playlist-rows' '列表项目' 0 $songs
    Back-FromPlaylist 3
    Read-Album 0
    Test-Playback
    Show-Library
    Read-All
    Read-Favorites
    Click-Control 'library-open' '播放当前已授权项目'
    Test-IrisStatus 'input-status' '2/3  已选媒体  A.png'
    $pause = Wait-Iris 'photo-image' {
        $photo = Find-IrisNode 'photo-image'
        if ($photo -and $photo.Current.Name -ceq '图片，480 × 2400 像素') { $photo }
    }
    if ($pause.Current.ControlType -ne $types::Image -or (Find-IrisNode 'transport') -or
        (Find-IrisNode 'library-records') -or (Find-IrisNode 'input-play')) { throw 'wrong favorite target' }
    Write-IrisNode $pause 'loaded'
"""


# The diagnostic performs the same one-shot native focus request. It stops
# before editing. Only compare elements beneath the locked modal or obtained
# from its exact native edt1 handle. No names or text values leave the probe.
INSPECT = r"""
        function Describe-Peer($peer) {
            $v = $peer.Current
            if ($v.ProcessId -ne $player.Id) { throw 'foreign proxy' }
            $role = [int]$v.ControlType.Id - 50000
            if ($role -lt 0 -or $role -gt 40) { $role = 99 }
            $hw = if (!$v.NativeWindowHandle) { 0 } elseif ($v.NativeWindowHandle -eq $picker.Edit.ToInt64()) { 1 }
                elseif ($v.NativeWindowHandle -eq $popup.ToInt64()) { 2 } else { 3 }
            $key = if (!$v.AutomationId) { 0 } elseif ($v.AutomationId -ceq '1152') { 1 }
                elseif ($v.AutomationId -ceq '41477') { 2 } elseif ($v.AutomationId -ceq 'FileNameControlHost') { 3 }
                else { 4 }
            $kind = if (!$v.Name) { 0 } elseif ($v.Name -match '地址|搜索|Address|Search') { 2 }
                elseif ($v.Name -match '文件[夹名]|Folder|File name') { 1 } else { 3 }
            $value = $null
            $edit = if (!$peer.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$value)) { 0 }
                elseif ($value.Current.IsReadOnly) { 1 } else { 2 }
            $text = $null
            $document = $peer.TryGetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern, [ref]$text)
            return ('{0:D2}/{1}{2}{3}/{4}{5}{6}{7}/{8}{9}' -f $role, $hw, $key, $kind,
                [int](!$v.IsOffscreen), [int]$v.IsEnabled, [int]$v.IsKeyboardFocusable, [int]$v.HasKeyboardFocus,
                $edit, [int]$document)
        }

        $script:sample = $null
        $report = Wait-Iris 'folder-inspect' {
            Assert-Picker 'inspect'
            $prior = $script:sample
            $script:sample = $null
            $script:stage = 'folder-inspect-focus'
            if (!$picker.Focused()) { return }
            $focused = [System.Windows.Automation.PropertyCondition]::new($element::HasKeyboardFocusProperty, $true)
            $hits = $dialog.FindAll($scope, $focused)
            if (!$hits.Count) { return }
            if ($hits.Count -ne 1) { throw 'ambiguous focus' }
            $f = $hits[0]
            $script:stage = 'folder-inspect-peer'
            $a = Describe-Peer $f
            $direct = $element::FromHandle($picker.Edit)
            $b = Describe-Peer $direct
            $same = [System.Windows.Automation.Automation]
            $editType = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Edit)
            $children = $f.FindAll($scope, $editType)
            $items = $dialog.FindAll($scope, $editType)
            if ($items.Count -gt 64 -or $children.Count -gt 64) { throw 'unexpected tree' }
            $rows = @()
            foreach ($node in $items) {
                if ($node.Current.ProcessId -ne $player.Id) { throw 'foreign edit' }
                if (!$node.Current.IsKeyboardFocusable) { continue }
                $under = $false
                foreach ($child in $children) {
                    if ($child.Current.ProcessId -ne $player.Id) { throw 'foreign child' }
                    if ($same::Compare($child,$node)) { $under = $true }
                }
                $rows += ('{0}{1}{2}-{3}' -f [int]$under, [int]($same::Compare($f,$node)),
                    [int]($same::Compare($direct,$node)), (Describe-Peer $node))
            }
            if ($rows.Count -gt 8) { throw 'too many fields' }
            $line = ('map {0} {1} {2} {3} {4}' -f $a,$b,[int]($same::Compare($f,$direct)),$items.Count,$children.Count)
            if ($rows.Count) { $line += ' ' + ($rows -join ' ') }
            Assert-Picker 'inspect'
            if (!$picker.Focused()) { throw 'lost focus' }
            if ($prior -and $prior.line -ceq $line -and $same::Compare($prior.f, $f) -and
                $same::Compare($prior.direct, $direct)) { return $line }
            $script:sample = @{line=$line; f=$f; direct=$direct}
        }
        [Console]::WriteLine($report)
    }
"""


def inspect_source():
    # Exclude all native text-writing and confirmation methods from the
    # diagnostic command. Keep the ordinary ownership and identity checks.
    first, add, wait = "    public bool Write(", "    function Add-Album {", "        $field = Wait-Iris 'folder-focus'"
    bind = "\npublic static Folder Bind("
    if (PICKER_API.count(first) != 1 or PICKER_API.count(bind) != 1
            or PICKER.count(add) != 1 or PICKER.count(wait) != 1):
        raise RuntimeError("unexpected picker boundary")
    api = PICKER_API.partition(first)[0] + "}\n" + bind + PICKER_API.partition(bind)[2]
    picker = PICKER.partition("    function Read-FolderField($phase) {")[0] + add + PICKER.partition(add)[2].partition(wait)[0]
    return api, picker + INSPECT


# Preserve the shared owner check, including foreground loss, and distinguish
# an expired peer from a different process before any subsequent data read.
OWNER = r"""
    function Assert-IrisOwner($node, $caller=0) {
        $player.Refresh()
        $bad = if ($player.HasExited) { 1 }
            elseif ($player.MainWindowHandle -ne $handle) { 2 }
            elseif ($window.Current.ProcessId -ne $player.Id) { 3 }
            elseif (!$node) { 4 }
            elseif ($readingRows) {
                # A PowerShell property getter can turn a retired UIA peer into
                # null. This method propagates ElementNotAvailableException.
                $who = $node.GetCurrentPropertyValue($element::ProcessIdProperty, $true)
                if ($who -isnot [int]) { 5 } elseif ($who -le 0) { 6 } elseif ($who -ne $player.Id) { 7 }
            }
            elseif ($node.Current.ProcessId -ne $player.Id) { 7 }
        if ($bad) {
            $script:stage = 'owner-{0}-{1}-{2}-{3}' -f [int]$script:visit,$caller,$MyInvocation.ScriptLineNumber,$bad
            throw 'wrong owner'
        }
"""


def helper(stage):
    actions = {"create": CREATE, "reopen": REOPEN, "recover": RECOVER, "inspect": "\n    Add-Album\n    exit 0\n"}[stage]
    source = profile.helper()
    insertion = "\n'@\n\n    function Wait-Iris"
    start = "    function Open-IrisChapters()"
    seek = "    function Test-IrisRange("
    dialog = "    function Open-IrisDialog("
    field = "    function Test-IrisText("
    end = "    function Get-IrisReturn()"
    if any(source.count(boundary) != 1 for boundary in (insertion, start, seek, dialog, field, end, profile.PROFILE)):
        raise RuntimeError("unrecognized Windows UIA helper")
    before = source.partition(start)[0] + seek + source.partition(seek)[2].partition(dialog)[0]
    owner = "    function Assert-IrisOwner($node) {"
    active = "        if ($script:foreground -and ![IrisProbe.Window]::Active($handle, $player.Id)) {"
    hit = "Assert-IrisOwner $nodes[0]"
    if before.count(owner) != 1 or before.count(active) != 1 or before.count(hit) != 1:
        raise RuntimeError("unrecognized UIA ownership guard")
    before = before.partition(owner)[0] + OWNER + active + before.partition(active)[2]
    before = before.replace(hit, hit + " $MyInvocation.ScriptLineNumber")
    timeout = "throw 'timed out'"
    if before.count(timeout) != 1:
        raise RuntimeError("unrecognized UIA wait")
    before = before.replace(timeout, "$script:expired = $true; " + timeout)
    # Exclude unrelated key-navigation and demo-video helpers to keep the
    # guarded native picker under the Windows process command-line limit.
    unused_helpers = [("Get-IrisTab", "Invoke-IrisButton"), ("Test-IrisVideo", "Pause-IrisTrack")]
    if stage == "create":
        unused_helpers.append(("Test-IrisStatus", "Pause-IrisTrack"))
    for unused, following in unused_helpers:
        left, right = (f"    function {name}(" for name in (unused, following))
        if before.count(left) != 1 or before.count(right) != 1 or before.index(right) < before.index(left):
            raise RuntimeError("unexpected Windows helper ordering")
        before = before.partition(left)[0] + right + before.partition(right)[2]
    if stage == "create":
        before += field + source.partition(field)[2].partition(end)[0]
    if stage != "reopen":
        keys = gallery.LIST_KEYS if stage == "create" else ""
        api, picker = inspect_source() if stage == "inspect" else (PICKER_API, PICKER)
        before = before.replace(insertion, keys + api + insertion) + picker
    tail = source.partition(profile.PROFILE)[2]
    if stage == "inspect":
        _, handler, body = tail.rpartition("\n} catch {")
        if not handler:
            raise RuntimeError("unknown UIA error boundary")
        tail = handler + body
    # Preserve the scene verbatim for other ordinary probes that reuse this
    # picker with their own generated media. Keep the Windows argument small.
    shared = "\n".join(line.lstrip(" ") for line in (before + OBSERVE).split("\n")
                       if not line.lstrip(" ").startswith("# "))
    if stage == "create":
        actions = "\n".join(line.lstrip(" ") for line in actions.split("\n"))
    return shared + actions + tail


def expected(stage, records):
    """Independent observation order. Only the two content IDs vary by profile."""
    def button(node, name):
        return f"{node} ControlType.Button {name} focus=True"

    def rows(node, name, selected, ids, labels):
        return f"rows {node} {name} focus={selected} ids={'|'.join(ids)} names={'|'.join(labels)}"

    def library(view, *items):
        return rows("library-records", "本地资料库 · " + view, 0 if items else -1, records[:len(items)], items)

    def album(index):
        return rows("gallery-list", "图库项目", index, ("source-a", "source-b"),
                    ("图片，A.png，缩略图已就绪", "图片，B.png，缩略图已就绪"))

    def playlists(count):
        if not count:
            return rows("playlist-rows", "播放列表", -1, (), ())
        return rows("playlist-rows", "播放列表", 0, ("playlist-item-0",), (f"双图 · {count} 项",))

    def tracks(index, *names):
        return rows("playlist-rows", "列表项目", index, [f"playlist-item-{n}" for n in range(len(names))], names)

    anchor = rows("gallery-list", "图库项目", 0, ("gallery-option-1",), ("当前目标，影音，anchor.y4m",))
    paused = "same paused clip"
    begin = [button("transport", "暂停"), button("transport", "播放"),
             "position ControlType.Slider 播放进度 0/1.5/10", button("tools", "展开右栏"), anchor, paused]
    more = button("gallery-more", "列表选项")
    add = [more, button("gallery-add", "添加目录到资料库"), "folder owned verified", album(0), "retired add rejected"]
    show = [more, button("gallery-library", "资料库")]
    back = button("library-back", "返回图库")
    star = library("全部", "收藏 · A.png", "B.png")
    favorites = button("library-filter", "切换资料库筛选 · 收藏")
    chosen = [favorites, library("收藏", "收藏 · A.png")]
    missing = button("library-filter", "切换资料库筛选 · 失联")
    empty = [missing, library("失联")]
    offline = ("失联 · 收藏 · A.png", "失联 · B.png")
    review = [button("library-offline", "查看标记此目录失联的影响"),
              button("library-cancel", "取消并返回资料库"), "status two-reviewed"]
    lists = button("gallery-playlists", "播放列表")
    enter = button("playlist-open", "查看所选列表")
    leave = button("playlist-back", "返回上一层")
    files = button("gallery-files", "文件")
    append = button("playlist-append", "追加图库所选项目")
    ordered = ("1. A.png", "2. B.png", "3. A.png")
    if stage == "create":
        body = [
            *add, *show, library("全部", "A.png", "B.png"), "retired source rejected",
            button("library-favorite", "加入收藏"), star, "status favorite", "retired favorite rejected",
            *chosen, "retired record rejected", *empty, button("library-filter", "切换资料库筛选 · 全部"), star,
            *review, star, "status cancelled", "retired confirm rejected",
            button("library-refresh", "刷新资料记录，不扫描目录"), star, back, album(0), paused,
            lists, playlists(0), button("playlist-new", "用图库所选项目新建列表"),
            "playlist-name ControlType.Edit 播放列表名称 focus=True", "text 双图",
            button("playlist-create", "创建播放列表"), tracks(0, "1. A.png"), append,
            tracks(1, "1. A.png", "2. A.png"), leave, playlists(2), files, album(0), album(1),
            lists, playlists(2), enter, tracks(0, "1. A.png", "2. A.png"), append,
            tracks(2, "1. A.png", "2. A.png", "3. B.png"), button("playlist-up", "将所选项目上移"),
            tracks(1, *ordered), "retired slot rejected", "retired move rejected",
            leave, playlists(3), files, album(1), paused,
        ]
    elif stage == "reopen":
        body = [
            lists, playlists(3), enter, tracks(0, *["失联或未授权 · " + name for name in ordered]),
            button("playlist-play", "播放所选项目"), "status playlist-denied",
            leave, playlists(3), files, anchor, paused, *show, star, *chosen,
            button("library-open", "播放当前已授权项目"), "status library-denied", paused, *review,
            button("library-confirm-offline", "确认将目录标记为失联"), library("失联", *offline),
            "status offline", "retired cancel rejected", "retired confirm rejected",
            button("library-folder", "在所选目录仅核对此项的同名文件"),
            button("library-file", "为失联项目选择新文件"), paused,
        ]
    elif stage == "recover":
        body = [
            *show, library("全部", *offline), favorites, library("收藏", offline[0]), missing,
            library("失联", *offline), back, anchor, *add, *show, star, *chosen, *empty, back, album(0),
            lists, playlists(3), enter, tracks(0, *ordered), leave, playlists(3), files, album(0), paused,
            *show, star, *chosen, button("library-open", "播放当前已授权项目"),
            "input-status ControlType.StatusBar 2/3  已选媒体  A.png observed",
            "photo-image ControlType.Image 图片，480 × 2400 像素 loaded",
        ]
    else:
        raise RuntimeError("unknown library run")
    return [*begin, *body, "nodes removed"]


def validate(pid, stage, output, records=None):
    if type(pid) is not int or pid <= 0 or stage not in ("create", "reopen", "recover"):
        raise RuntimeError("unknown library observation target")
    lines = output.splitlines()
    if stage == "create":
        first = re.compile(rf"{pid} rows library-records 本地资料库 · 全部 focus=0 "
                           r"ids=(library-item-[1-9][0-9]{0,19})\|(library-item-[1-9][0-9]{0,19}) "
                           r"names=A\.png\|B\.png")
        matches = [match.groups() for line in lines if (match := first.fullmatch(line))]
        if records is not None or len(matches) != 1 or matches[0][0] == matches[0][1]:
            raise RuntimeError("expected two distinct library identities")
        records = matches[0]
    elif (not isinstance(records, tuple) or len(records) != 2 or records[0] == records[1]
          or any(not isinstance(node, str) or not re.fullmatch(r"library-item-[1-9][0-9]{0,19}", node)
                 for node in records)):
        raise RuntimeError("no initial library identity")
    wanted = expected(stage, records)
    if len(lines) != len(wanted):
        raise RuntimeError(f"incomplete {stage} library observations")
    for i, (actual, value) in enumerate(zip(lines, wanted, strict=True), 1):
        if actual != f"{pid} {value}":
            raise RuntimeError(f"unexpected {stage} library observation {i}")
    return records


def picker_summary(pid, output):
    lines = output.splitlines()
    begin = expected("create", ("unused", "unused"))[:7]
    if (type(pid) is not int or pid <= 0 or len(lines) != 8
            or lines[:7] != [f"{pid} {row}" for row in begin]):
        raise RuntimeError("unexpected folder inspection prefix")
    peer = r"(?:[0-3][0-9]|40|99)/[0-3][0-4][0-3]/[01]{4}/[0-2][01]"
    count = r"(?:[0-9]|[1-5][0-9]|6[0-4])"
    if not re.fullmatch(rf"map {peer} {peer} [01] {count} {count}(?: [01]{{3}}-{peer}){{0,8}}", lines[-1]):
        raise RuntimeError("invalid picker attributes")
    _, focus, direct, same, total, children, *edits = lines[-1].split()
    if len(edits) > int(total) or int(children) > int(total):
        raise RuntimeError("inconsistent picker focus")
    return (f"Focus={focus} native={direct} same={same} edits={total} children={children} "
            f"focusable={len(edits)} " + " ".join(edits)).rstrip()


class _Inspected(Exception):
    """Leave the modal untouched and reap only the disposable test process."""


class Trial(forward.Trial):
    def exercise(self, *, inspect_picker=False):
        # A devtools binary recognizes this diagnostic and reports a missing
        # input, while an ordinary binary rejects the option before starting.
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        anchor = make_inputs(self.root)
        before = restart.snapshot(anchor.parent)
        parent = self.root / "普通资料"
        parent.mkdir()
        selector = ("--profile-dir", parent)
        if self.run(*selector, "--init-profile") != b"iris-next: profile initialized\n":
            raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"
        restart.check_initialized(selected)
        marker = restart.snapshot(selected)[Path("profile.id")]
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        records = None
        stages = ("inspect",) if inspect_picker else ("create", "reopen", "recover")
        for stage in stages:
            command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", helper(stage)]
            if len(subprocess.list2cmdline(command).encode("utf-16-le")) >= 65534:
                raise RuntimeError("library helper exceeds the Windows command line limit")
            with self.window(*selector, "--", anchor) as player:
                if player.poll() is not None:
                    raise RuntimeError(f"{stage} window owner exited before UIA")
                env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1")
                try:
                    report = profile._command(command, self.root, env, 90)
                except RuntimeError as error:
                    raise RuntimeError(f"{stage} UIA failed ({error})") from None
                if inspect_picker:
                    raise _Inspected(picker_summary(player.pid, report))
                records = validate(player.pid, stage, report, records)
            if self.run(*selector, "--verify-profile") != b"iris-next: profile verified\n":
                raise RuntimeError("profile lease was not released")
            if (restart.snapshot(selected).get(Path("profile.id")) != marker
                    or restart.snapshot(anchor.parent) != before or any(self.root.glob("iris-next-dev-*"))):
                raise RuntimeError("unexpected change to fixture, profile identity or ownership")


def run(binary, *, inspect_picker=False):
    if sys.platform != "win32":
        raise RuntimeError("library UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    with tempfile.TemporaryDirectory(prefix="iris-library-uia-") as temp:
        root = Path(temp).resolve(strict=True)
        env = restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT") or not re.fullmatch("[a-zA-Z]:", root.drive):
            raise RuntimeError("a local Windows temporary folder and system directory are required")
        try:
            Trial(binary, root, env).exercise(inspect_picker=inspect_picker)
        except _Inspected as result:
            print(result)
            return
    print("Verified Windows library favorites, missing folder review, reauthorization and duplicate playlist order")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ordinary-bin", type=Path, required=True, help="Iris Next built without devtools")
    parser.add_argument("--inspect-picker", action="store_true",
                        help="focus only the guarded folder-name field and report sanitized UIA roles without submitting")
    args = parser.parse_args()
    try:
        run(args.ordinary_bin, inspect_picker=args.inspect_picker)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Library launch or cleanup failed ({type(error).__name__})")
