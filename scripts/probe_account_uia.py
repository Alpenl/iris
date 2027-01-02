"""Check offline account switching in a fresh Windows devtools fixture.

Requires an idle visible desktop. Only the owned foreground window receives
keys. The probe never opens a provider, a file picker or a credential store.
"""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_profile_restart as restart, probe_profile_uia as profile
    from .probe_workspace_uia import section
else:
    import probe_profile_restart as restart
    import probe_profile_uia as profile
    from probe_workspace_uia import section


LABELS = {
    "google": "模拟登录 A · Google",
    "github": "模拟登录 B · GitHub",
    "create": "创建模拟空间并保管恢复码",
    "samples": "在本机添加四类合成记录",
    "favorites": "切换收藏",
    "all": "选择全部四类",
    "preview": "预览选中类别的合并结果",
    "confirm": "确认合并并发送所选修改",
    "recover": "使用模拟恢复码解锁并换码",
    "logout": "退出模拟账号",
    "cancel": "取消一次 A 登录，保留回执",
    "login-reply": "送回旧登录回执",
    "edit-reply": "送回同步回执",
    "link": "尝试绑定同邮箱的另一账号",
    "unlink": "尝试移除最后一种登录方式",
    "repository": "授权模拟私库",
    "source": "授权模拟来源",
    "revoke-repository": "撤回私库授权",
    "revoke-source": "撤回来源授权",
}
GUEST = "访客"
A = "A · Google · 待确认 "
B = "B · GitHub · 待确认 "
NONE = "私库未授权 · 来源未授权"
REPO = "私库已授权 · 来源未授权"
BOTH = "私库已授权 · 来源已授权"
SOURCE = "私库未授权 · 来源已授权"
ACCESS = "模拟授权仅限本次演练。"
PENDING = "修改待确认。可先退出再送回回执。"
OUT = "已退出，未确认的修改留在原账号。"
STALE = "已拒收失效的回执或操作。"
REVOKED = "已撤回所选模拟授权。"
DEVICE = "设备 1"
LOCKED = DEVICE + " · 未解锁"
OPEN = DEVICE + " · 已解锁 · "
EMPTY = OPEN + "尚未选择"
FAVORITES = OPEN + "收藏"
ALL = OPEN + "收藏 / 书签 / 命名列表 / 进度"
SELECTED = "范围已更新，请重新预览。"
REVIEWED = "已读取模拟服务，未上传。"
DISCLOSURE = "模拟服务可见账号、设备、编号、修订和用量。"


# The helper receives only control IDs and search terms. Check the returned
# state, count and status separately, including consecutive rejected replies.
STEPS = (
    ("google", A + "0", 1, NONE, LOCKED, ACCESS),
    ("create", A + "0", 2, NONE, EMPTY, "已保管模拟恢复码。请选择同步范围。"),
    ("samples", A + "0", 2, NONE, EMPTY, "已修改本机样本，未上传。"),
    ("favorites", A + "0", 2, NONE, FAVORITES, SELECTED),
    ("preview", A + "0", 3, NONE, FAVORITES + f" 本机 4 · 远端 0 · 未选 3 · 冲突 0 {DISCLOSURE}", REVIEWED),
    ("confirm", A + "1", 4, NONE, FAVORITES, PENDING),
    ("logout", GUEST, 5, NONE, DEVICE, OUT),
    ("cancel", GUEST, 6, NONE, DEVICE, "登录已取消。可切换账号再送回旧回执。"),
    ("github", B + "0", 7, NONE, LOCKED, ACCESS),
    ("login-reply", B + "0", 7, NONE, LOCKED, STALE),
    ("edit-reply", B + "0", 7, NONE, LOCKED, STALE),
    ("link", B + "0", 8, NONE, LOCKED, "登录方式属于另一账号，未合并。"),
    ("unlink", B + "0", 8, NONE, LOCKED, "须保留一种登录方式。"),
    ("repository", B + "0", 9, REPO, LOCKED, ACCESS),
    ("source", B + "0", 10, BOTH, LOCKED, ACCESS),
    ("revoke-repository", B + "0", 11, SOURCE, LOCKED, REVOKED),
    ("repository", B + "0", 12, BOTH, LOCKED, ACCESS),
    ("revoke-source", B + "0", 13, REPO, LOCKED, REVOKED),
    ("logout", GUEST, 14, REPO, DEVICE, OUT),
    ("google", A + "1", 15, REPO, LOCKED, ACCESS),
    ("recover", A + "1", 16, REPO, EMPTY, "已解锁，原模拟恢复码失效。"),
    ("favorites", A + "1", 16, REPO, FAVORITES, SELECTED),
    ("preview", A + "1", 17, REPO, FAVORITES + f" 本机 4 · 远端 1 · 未选 3 · 冲突 0 {DISCLOSURE}", REVIEWED),
    ("confirm", A + "0", 17, REPO, FAVORITES, "已合并，无需上传。"),
    ("all", A + "0", 17, REPO, ALL, SELECTED),
    ("preview", A + "0", 18, REPO, ALL + f" 本机 4 · 远端 1 · 未选 0 · 冲突 0 {DISCLOSURE}", REVIEWED),
    ("confirm", A + "3", 19, REPO, ALL, PENDING),
    ("edit-reply", A + "0", 19, REPO, ALL, "已核对模拟回执并保存修订。"),
)

TRIAL = r"""
    function Read-Trial($step) {
        # The title repeats. As in Get-ProfileDialog, the outgoing peer can
        # vanish between FindAll and Current. Retry only the observation.
        $selector = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, 'palette-search')
        $mount = 'mounted-' + $step
        $null = Wait-Iris $mount {
            $script:stage = $mount + '-root'
            Assert-IrisOwner $window
            $items = $window.FindAll($scope, $selector)
            if ($items.Count -gt 1) { throw 'ambiguous node' }
            if (!$items.Count) { $script:stage = $mount + '-missing'; return }
            $script:stage = $mount + '-owner'
            try {
                $field = $items[0]
                $owner = $field.Current.ProcessId
                if ($null -eq $owner) { $script:stage = $mount + '-stale'; return }
                if ($owner -ne $player.Id) { throw 'wrong owner' }
                $script:stage = $mount + '-focus'
                if (!$field.Current.HasKeyboardFocus) { return }
                $script:stage = $mount + '-value'
                if ($field.GetCurrentPattern($valuePattern).Current.Value -cne '') { return }
            } catch [System.Windows.Automation.ElementNotAvailableException] {
                $script:stage = $mount + '-stale'
                return
            }
            $script:stage = $mount + '-bound'
            Assert-IrisOwner $field
            $field.Current.ControlType -eq $types::Edit -and $field.Current.IsKeyboardFocusable -and
                $field.Current.Name -ceq '搜索命令和设置' -and $field.Current.HasKeyboardFocus
        }
        $script:trial = Get-ProfileDialog '离线账号演练'
        $script:stage = 'state-' + $step
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Text)
        $count = 0
        Assert-IrisOwner $trial
        foreach ($node in $trial.FindAll($scope, $condition)) {
            Assert-IrisOwner $node
            $lines = $node.Current.Name -split '\r?\n'
            if ($lines[0] -cne '仅在本机模拟，离开演练即清空。') { continue }
            if ($lines.Count -notin 4,6 -or $node.Current.IsKeyboardFocusable -or
                $lines[1] -cnotmatch '^(访客|[AB] · (Google|GitHub) · 待确认 [0-4]) · 模拟请求 [0-9]{1,2}$' -or
                $lines[2] -cnotmatch '^私库[未已]授权 · 来源[未已]授权$') { throw 'bad summary' }
            $count++
            [Console]::WriteLine(('{0} trial {1} {2} {3}' -f $player.Id, $lines[1], $lines[2], ($lines[3..($lines.Count-1)] -join ' ')))
        }
        if ($count -ne 1) { throw 'missing or ambiguous summary' }
        $note = Find-IrisNode 'palette-status' $trial
        if ($step -cin 'guest', 'reentry') {
            if ($note) { throw 'old status' }
            foreach ($id in 'trial-logout','trial-login-reply','trial-confirm','trial-edit-reply','trial-create','trial-recover','trial-preview',
                'trial-revoke-repository','trial-revoke-source','trial-link','trial-unlink') {
                if (Find-IrisNode $id $trial) { throw 'old authority' }
            }
        } else {
            if (!$note) { $script:stage += '-missing'; throw 'missing status' }
            if ($note.Current.ControlType -ne $types::StatusBar) { $script:stage += '-role'; throw 'wrong status' }
            if ($note.Current.IsKeyboardFocusable) { $script:stage += '-focus'; throw 'focusable status' }
            Write-IrisNode $note 'observed'
        }
    }

    function Invoke-Trial($step, $label) {
        $button = Get-ProfileResult $trial $label ('trial-' + $step) $label
        Assert-IrisOwner $button
        if (!$button.Current.HasKeyboardFocus) { throw 'lost focus' }
        $old = $button.GetCurrentPattern($invoke)
        Invoke-IrisButton $button
        Read-Trial $step
        if ($step -ceq 'google') { Test-IrisRetired $step { $old.Invoke() } }
    }

    function Back-Trial {
        $null = Get-ProfileSearch $trial
        Send-IrisKey 27
        $page = Get-ProfileDialog '账号与同步'
        return Get-IrisFocus 'palette-account-trial' '离线账号演练' $false $page
    }

    Test-LocalNotice $page 'recording'
    $entry = Get-ProfileResult $page '离线账号演练' 'palette-account-trial' '离线账号演练'
    Invoke-IrisButton $entry
    Read-Trial 'guest'
"""

PRIVATE = r"""
    Test-LocalNotice $page 'private'
    if (Find-IrisNode 'palette-account-trial' $page) { throw 'trial in private mode' }
    [Console]::WriteLine(('{0} trial unavailable' -f $player.Id))
    $null = Get-ProfileSearch $page
"""


def helper(stage):
    private = stage == "private"
    base = profile.base
    source = base.local_helper(private=private)
    if source.count(base.LOCAL) != 1:
        raise RuntimeError("unrecognized local account scenario")
    checks = section(base.LOCAL, start="\n    function Invoke-LocalButton",
                     end="\n    if ($privateMode) {\n        Test-LocalNotice $page 'private'")
    if private:
        checks += PRIVATE
    elif stage in ("exercise", "reopen"):
        checks += TRIAL
        if stage == "exercise":
            for name, *_ in STEPS:
                checks += f"    Invoke-Trial '{name}' '{LABELS[name]}'\n"
            checks += "    $entry = Back-Trial\n    Invoke-IrisButton $entry\n    Read-Trial 'reentry'\n"
        checks += "    $null = Back-Trial\n"
    else:
        raise RuntimeError("unknown account scenario")
    checks += "    $null = Close-LocalAccount\n    $pause = Get-IrisFocus 'transport' '播放' $true\n"
    return source.replace(base.LOCAL, checks)


def expected(stage):
    def button(name, label):
        return f"{name} ControlType.Button {label} focus=True"

    def dialog(name):
        return f"dialog ControlType.Window {name} background=hidden"

    play = button("transport", "播放")
    rows = [button("transport", "暂停"), play]
    launcher = button("open-palette", "命令面板")
    menu = dialog("命令面板")
    search = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
    account = button("palette-account", "账号与同步")
    page = dialog("账号与同步")
    if stage == "private":
        rows.append("launch-mode ControlType.StatusBar 隐私窗口（实验） observed")
    rows += [launcher, menu, search, "text guest sync", account, page]
    if stage == "private":
        rows += ["local private", "trial unavailable", search]
    elif stage in ("exercise", "reopen"):
        entry = button("palette-account-trial", "离线账号演练")
        trial = dialog("离线账号演练")
        fresh = [trial, f"trial 访客 · 模拟请求 0 {NONE} {DEVICE}"]
        back = [search, page, entry]
        rows += ["local recording", search, "text 离线账号演练", entry, *fresh]
        if stage == "exercise":
            for name, owner, count, rights, review, note in STEPS:
                label = LABELS[name]
                rows += [search, f"text {label}", button(f"trial-{name}", label), trial,
                         f"trial {owner} · 模拟请求 {count} {rights} {review}",
                         f"palette-status ControlType.StatusBar {note} observed"]
                if name == "google":
                    rows.append("retired google rejected")
            rows += [*back, *fresh]
        rows += back
    else:
        raise RuntimeError("unknown account scenario")
    return [*rows, menu, account, launcher, play, "nodes removed"]


def window(binary, root, env, fixture, stage):
    code = helper(stage)
    shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    args = ["--private-window"] if stage == "private" else ["--dev-profile", fixture]
    player = subprocess.Popen([binary, *args, root / "media" / "clip.y4m"], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        output = profile._command(
            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", code],
            root, dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1"), 105,
        )
        if player.wait(timeout=3):
            raise RuntimeError("account window failed to exit")
        profile.base._compare(player.pid, output, expected(stage))
        if any(root.glob("iris-next-dev-*")):
            raise RuntimeError("temporary profile not released")
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{stage} account window timed out") from None
    except RuntimeError as error:
        raise RuntimeError(f"{stage} account UIA failed ({error})") from None
    finally:
        if player.poll() is None:
            player.kill()
            player.wait(timeout=5)


def run(binary):
    if sys.platform != "win32":
        raise RuntimeError("account UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an Iris devtools executable")
    with tempfile.TemporaryDirectory(prefix="iris-account-uia-") as temp:
        root = Path(temp).resolve()
        env = restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        profile._write_media(root)
        fixture = restart.new_path(root)
        initial = profile._inspect(binary, root, env, fixture, "init")
        if initial["library"] or initial["progress"]:
            raise RuntimeError("expected an empty fixture")
        window(binary, root, env, fixture, "exercise")
        after_exercise = profile._inspect(binary, root, env, fixture, "inspect")
        if after_exercise["library"] != initial["library"]:
            raise RuntimeError("account trial modified library")
        closed = profile._snapshot(fixture)
        window(binary, root, env, fixture, "private")
        if (profile._snapshot(fixture) != closed
                or profile._inspect(binary, root, env, fixture, "inspect") != after_exercise):
            raise RuntimeError("private window changed the devtools fixture")
        window(binary, root, env, fixture, "reopen")
        reopened = profile._inspect(binary, root, env, fixture, "inspect")
        if (reopened["library"] != initial["library"]
                or reopened["revision"] < after_exercise["revision"]):
            raise RuntimeError("unexpected profile state after reopen")
    print("Verified guest mode, account switching, stale replies, independent grants and reopening")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris Next devtools executable")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        raise SystemExit(str(error)) from None
    except (OSError, subprocess.SubprocessError):
        raise SystemExit("account UIA could not complete") from None
