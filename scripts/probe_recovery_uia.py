"""Exercise startup recovery in an ordinary Iris build on an idle Windows desktop.

Only the new temporary Next profile and synthetic ten-second clip are used.
The two startup failures come from real preference parsing before a window
can be acknowledged. No startup counter is seeded or patched by this probe.
"""
import argparse
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_profile_restart as restart, probe_profile_uia as profile
else:
    import probe_profile_restart as restart
    import probe_profile_uia as profile


PROMPT = r"""
    if ($scenario -cin 'cancel', 'safe', 'retry') {
        $dialog = Get-IrisDialog
        Assert-IrisOwner $dialog
        # GPUI .id() anchors the dialog. Only .accessibility_id() supplies
        # an explicit AutomationId. Scope the named buttons to this peer.
        if ($dialog.Current.Name -cne '连续两次未能启动' -or
            ($dialog.Current.AutomationId -and $dialog.Current.AutomationId -cne 'startup-recovery') -or
            (Find-IrisNode 'launch-mode')) { throw 'unexpected recovery dialog' }
        $buttons = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
        if ($dialog.FindAll($scope, $buttons).Count -ne 3) { throw 'unexpected choices' }
        # A foreground prompt must already focus Safe. If Windows refused
        # activation, use the driver's single PID-checked UIA focus action.
        if ([IrisProbe.Window]::Active($handle, $player.Id)) { $script:foreground = $true }
        if ($script:foreground) { $button = Get-IrisFocus 'startup-safe' '进入安全模式' $false $dialog }
        else { $button = Get-IrisFocus 'startup-safe' '进入安全模式' $true $dialog }
        foreach ($id in 'startup-retry', 'startup-cancel') {
            $peer = Find-IrisNode $id $dialog
            $name = if ($id -ceq 'startup-retry') { '重试普通启动' } else { '退出' }
            if (!$peer -or $peer.Current.Name -cne $name -or $peer.Current.ControlType -ne $types::Button -or
                !$peer.Current.IsKeyboardFocusable -or $peer.Current.HasKeyboardFocus) { throw 'bad choice' }
            Write-IrisNode $peer ('focus=' + $peer.Current.HasKeyboardFocus)
        }
        if ($scenario -cne 'safe') { $button = Get-IrisTab 'startup-retry' '重试普通启动' }
        if ($scenario -ceq 'cancel') { $button = Get-IrisTab 'startup-cancel' '退出' }
        $chosen = 'startup-' + $scenario
        $peer = Find-IrisNode $chosen $dialog
        Assert-IrisOwner $button
        if (!$peer -or !$button.Current.HasKeyboardFocus -or $button.Current.AutomationId -cne $chosen -or
            !$peer.Equals($button)) { throw 'lost selection' }
        Invoke-IrisButton $button
        [Console]::WriteLine(('{0} invoked {1}' -f $player.Id, $chosen))
        if ($scenario -ceq 'cancel') {
            $pause = $button
        } else {
            # The prompt closes before the player opens. Never send an
            # input to the old handle or act on another foreground app.
            $previous = $handle
            $handle = Wait-Iris 'recovered-window' {
                $player.Refresh()
                $next = $player.MainWindowHandle
                if ($next -ne [IntPtr]::Zero -and $next -ne $previous) { $next }
            }
            $script:foreground = [IrisProbe.Window]::Active($handle, $player.Id)
            $window = $element::FromHandle($handle)
            Assert-IrisOwner $window
            Test-IrisRetired 'prompt' { $null = $dialog.GetCurrentPropertyValue($element::NameProperty) }
        }
    }
"""

MAIN = r"""
    # Called only after the original six-second focus wait fails. Never
    # invoke, refocus, or query outside this player's current HWND. Return
    # fixed categories only, not a title, label, AutomationId or handle.
    function Get-RecoveryFocusFailure($requested, $moved, $id) {
        $phase = if ($moved) { 'set' } else { $script:focusStep }
        $prefix = 'focus-' + $phase + '-' + $script:initialOwner
        try {
            $player.Refresh()
            if ($player.HasExited -or $player.MainWindowHandle -ne $handle -or
                $window.Current.ProcessId -ne $player.Id) { return ($prefix + '-owner') }
            if (![IrisProbe.Window]::Active($handle, $player.Id)) { return ($prefix + '-inactive') }
            $fresh = Find-IrisNode 'transport'
            $expected = Find-IrisNode $id
            if (!$fresh -or !$expected) { return ($prefix + '-absent') }
            $peer = if ($requested.Equals($expected)) { 'same' } else { 'new' }
            $label = if ($fresh.Current.Name -ceq '暂停') { 'pause' }
                     elseif ($fresh.Current.Name -ceq '播放') { 'play' } else { 'other' }
            $condition = [System.Windows.Automation.PropertyCondition]::new($element::HasKeyboardFocusProperty, $true)
            $peers = $window.FindAll($scope, $condition)
            $target = if ($peers.Count -gt 1) { 'multiple' }
                      elseif ($peers.Count -eq 1) {
                          Assert-IrisOwner $peers[0]
                          if ($peers[0].Equals($fresh)) { 'transport' }
                          elseif ($peers[0].Current.AutomationId -ceq 'position') { 'position' }
                          else { 'other' }
                      } elseif ($window.Current.HasKeyboardFocus) { 'root' } else { 'none' }
            Assert-IrisOwner $fresh
            return ($prefix + '-' + $peer + '-' + $label + '-' + $target)
        } catch { return ($prefix + '-unavailable') }
    }

    if ($scenario -cne 'cancel') {
        if ($env:IRIS_UIA_LIVE -and $handle.ToInt64() -ne [long]$env:IRIS_UIA_LIVE) {
            throw 'main window changed'
        }
        if ($scenario -cin 'safe', 'cli') {
            Test-IrisStatus 'launch-mode' '安全模式（播放与修复）'
        } elseif (Find-IrisNode 'launch-mode') { throw 'restricted retry' }
        foreach ($id in 'startup-safe', 'startup-retry', 'startup-cancel', 'startup-recovery') {
            if (Find-IrisNode $id) { throw 'retained prompt' }
        }
        $script:initialOwner = if ($script:foreground) { 'front' } else { 'back' }
        if (!$env:IRIS_UIA_LIVE) {
            $script:focusStep = 'invoke'
            $pause = Pause-IrisTrack
            Test-IrisRange 'position' 1.5 $true
            $script:focusStep = 'seek'
        } else {
            $script:focusStep = 'close'
            Test-IrisRange 'position' 1.5 $false
        }
        # UIA writes the focused slider. After the seek and again before
        # closing, observe that focus without moving it back to Play.
        $slider = Get-IrisFocus 'position' '播放进度' $false
        $pause = Find-IrisNode 'transport'
        if (!$pause -or $pause.Current.ControlType -ne $types::Button -or
            !$pause.Current.IsKeyboardFocusable -or $pause.Current.HasKeyboardFocus -or
            $pause.Current.Name -cne '播放') { throw 'unexpected transport after seek' }
        Write-IrisNode $pause ('focus=' + $pause.Current.HasKeyboardFocus)
        Assert-IrisOwner $slider
        if (!$slider.Current.HasKeyboardFocus) { throw 'position lost focus' }
        if (!$env:IRIS_UIA_LIVE) {
            [Console]::WriteLine(('{0} live {1}' -f $player.Id, $handle.ToInt64()))
            exit 0
        }
    }
"""


def helper(*, closing=False):
    """Reuse PID-bound UIA, focus, Tab, Invoke, and post-close node checks."""
    script = profile.helper()
    shutdown = "if (!$player.CloseMainWindow() -or !$player.WaitForExit(7000))"
    guard = "    Assert-IrisOwner $window\n    " + shutdown
    first = "if (!$script:foreground -and $id -ne 'transport')"
    focus = "$null = Wait-Iris ($id + '-focus') { $node.Current.HasKeyboardFocus }"
    if any(script.count(anchor) != 1 for anchor in (profile.PROFILE, guard, first, focus)):
        raise RuntimeError("unrecognized Windows UIA helper")
    script = script.replace(focus, "try { " + focus + r""" } catch {
            if (($id -cin 'transport','position') -and $_.Exception.Message -ceq 'timed out') {
                $script:stage = Get-RecoveryFocusFailure $node $move $id
            }
            throw
        }""")
    action = "    $scenario = $env:IRIS_UIA_STAGE\n"
    action += "    if ($scenario -cnotin 'safe','retry','cancel','reopen','cli') { throw 'unknown stage' }\n"
    if closing:
        action += ("    if (!$script:foreground -or !$env:IRIS_UIA_LIVE -or $scenario -ceq 'cancel')"
                   " { throw 'lost window' }\n")
    else:
        script = script.replace(first, "if (!$script:foreground -and $id -cnotin 'transport','startup-safe')")
        action += "    if ($env:IRIS_UIA_LIVE) { throw 'unexpected window' }\n" + PROMPT
        # Cancel must exit on its own. Sending WM_CLOSE would mask a no-op.
        script = script.replace(guard, "    if ($scenario -cne 'cancel') { throw 'missing result' }\n"
                                "    if (!$player.WaitForExit(7000))")
    return script.replace(profile.PROFILE, action + MAIN)


def repair_helper():
    # Use the normal, owner-checked panel driver in the safe playback window.
    before = profile.PROFILE.index("    function Get-ProfileDialog(")
    after = profile.PROFILE.index("    function Get-ProfileReturn(")
    action = "\n    $scenario = 'safe'\n    $privateMode = $false\n" + PROMPT
    action += profile.PROFILE[before:after] + r"""
    Test-IrisStatus 'launch-mode' '安全模式（播放与修复）'
    $pause = Pause-IrisTrack
    Test-IrisRange 'position' 1.5 $true
    $open = Get-IrisFocus 'open-palette' '命令面板' $true
    Invoke-IrisButton $open
    $commands = Get-ProfileDialog '命令面板'
    $repair = Get-ProfileResult $commands '修复启动' 'palette-repairs' '检查并修复启动问题'
    Invoke-IrisButton $repair
    $page = Get-ProfileDialog '检查并修复启动问题'
    $label = if ($env:IRIS_UIA_REPAIR -ceq 'suspend') { '停用 demo.viewer 0.0.1' }
             elseif ($env:IRIS_UIA_REPAIR -ceq 'layout') { '隔离损坏的 window-layout.json' }
             else { '隔离损坏的 settings.toml' }
    $id = if ($env:IRIS_UIA_REPAIR -ceq 'suspend') { 'repair-1' } else { 'repair-0' }
    $row = Get-ProfileResult $page $label $id $label
    Invoke-IrisButton $row
    $review = Get-ProfileDialog '核对修复'
    $doc = Wait-Iris 'review-document' {
        $node = Find-IrisNode 'palette-review' $review
        if ($node -and $node.Current.HasKeyboardFocus) { $node }
    }
    Assert-IrisOwner $doc
    $text = $doc.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current
    if (!$text.IsReadOnly -or ($text.Value -split '\r?\n')[0] -cne $label) { throw 'wrong repair' }
    $script:focused = $doc
    $null = Get-IrisTab 'palette-cancel' '取消'
    $apply = Get-IrisTab 'palette-apply' '确认修复'
    Invoke-IrisButton $apply
    Test-IrisStatus 'media-status' '已修复。请退出后正常启动。'
    Test-IrisStatus 'launch-mode' '安全模式（播放与修复）'
    $pause = Get-IrisFocus 'transport' '播放' $true
"""
    base = profile.helper()
    first = "if (!$script:foreground -and $id -ne 'transport')"
    if base.count(profile.PROFILE) != 1 or base.count(first) != 1:
        raise RuntimeError("unrecognized Windows UIA helper")
    script = base.replace(profile.PROFILE, action)
    return script.replace(first, "if (!$script:foreground -and $id -cnotin 'transport','startup-safe')")


REPAIR_TARGETS = {
    "suspend": ("repair-1", "停用 demo.viewer 0.0.1"),
    "settings": ("repair-0", "隔离损坏的 settings.toml"),
    "layout": ("repair-0", "隔离损坏的 window-layout.json"),
}


def validate_repair(pid, goal, output):
    if goal not in REPAIR_TARGETS:
        raise RuntimeError("invalid repair goal")
    row_id, label = REPAIR_TARGETS[goal]
    rows = [
        "dialog ControlType.Window 连续两次未能启动 background=hidden",
        "startup-safe ControlType.Button 进入安全模式 focus=True",
        "startup-retry ControlType.Button 重试普通启动 focus=False",
        "startup-cancel ControlType.Button 退出 focus=False",
        "invoked startup-safe",
        "retired prompt rejected",
        "launch-mode ControlType.StatusBar 安全模式（播放与修复） observed",
        "transport ControlType.Button 暂停 focus=True",
        "transport ControlType.Button 播放 focus=True",
        "position ControlType.Slider 播放进度 0/1.5/10",
        "open-palette ControlType.Button 命令面板 focus=True",
        "dialog ControlType.Window 命令面板 background=hidden",
        "palette-search ControlType.Edit 搜索命令和设置 focus=True",
        "text 修复启动",
        "palette-repairs ControlType.Button 检查并修复启动问题 focus=True",
        "dialog ControlType.Window 检查并修复启动问题 background=hidden",
        "palette-search ControlType.Edit 搜索命令和设置 focus=True",
        f"text {label}",
        f"{row_id} ControlType.Button {label} focus=True",
        "dialog ControlType.Window 核对修复 background=hidden",
        "palette-cancel ControlType.Button 取消 focus=True",
        "palette-apply ControlType.Button 确认修复 focus=True",
        "media-status ControlType.StatusBar 已修复。请退出后正常启动。 observed",
        "launch-mode ControlType.StatusBar 安全模式（播放与修复） observed",
        "transport ControlType.Button 播放 focus=True",
        "nodes removed",
    ]
    profile.base._compare(pid, output, rows)


def validate(pid, stage, output):
    if stage not in ("cancel", "safe", "retry", "reopen", "cli"):
        raise RuntimeError("invalid recovery stage")
    rows = []
    if stage in ("cancel", "safe", "retry"):
        rows += [
            "dialog ControlType.Window 连续两次未能启动 background=hidden",
            "startup-safe ControlType.Button 进入安全模式 focus=True",
            "startup-retry ControlType.Button 重试普通启动 focus=False",
            "startup-cancel ControlType.Button 退出 focus=False",
        ]
        if stage != "safe":
            rows.append("startup-retry ControlType.Button 重试普通启动 focus=True")
        if stage == "cancel":
            rows.append("startup-cancel ControlType.Button 退出 focus=True")
        rows.append("invoked startup-" + stage)
        if stage != "cancel":
            rows.append("retired prompt rejected")
    handle = None
    if stage == "cancel":
        rows.append("nodes removed")
    else:
        live = re.search(r"\blive ([1-9][0-9]{0,18})\s*\Z", output)
        if not live or int(live[1]) >= 2**63:
            raise RuntimeError("invalid live window")
        handle = int(live[1])
        rows += _playback(stage, opening=True) + [f"live {handle}"]
    profile.base._compare(pid, output, rows)
    return handle


def _playback(stage, *, opening):
    rows = []
    if stage in ("safe", "cli"):
        rows.append("launch-mode ControlType.StatusBar 安全模式（播放与修复） observed")
    if opening:
        rows += ["transport ControlType.Button 暂停 focus=True", "transport ControlType.Button 播放 focus=True"]
    return rows + [
        "position ControlType.Slider 播放进度 0/1.5/10",
        "position ControlType.Slider 播放进度 focus=True",
        "transport ControlType.Button 播放 focus=False",
    ]


def _regular(path, directory=False):
    info = path.lstat()
    valid = stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink == 1
    if not valid or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise RuntimeError("unexpected link or file in temporary profile")


class Recovery(restart.Player):
    """Only create a new selection below our private working directory."""

    @property
    def parent(self):
        return self.root / "Next 恢复资料"

    @property
    def selected(self):
        return self.parent / "iris-next"

    def record(self, count):
        _regular(self.parent, directory=True)
        _regular(self.selected, directory=True)
        path = self.selected / "startup-attempts"
        try:
            _regular(path)
        except FileNotFoundError:
            raise RuntimeError("missing startup record") from None
        with path.open("rb") as stream:
            restart.require(stream.read(33) == b"iris-next-start-v1\n%d\n" % count,
                            f"expected startup count {count}")

    def verify(self, *, busy=False):
        result = self.run("--profile-dir", self.parent, "--verify-profile", rejected=busy)
        expected = (b"iris-next-dev: selected profile already in use\n" if busy
                    else b"iris-next: profile verified\n")
        restart.require(result == expected, "unexpected verification or writer ownership")

    def fail_twice(self):
        self.parent.mkdir(mode=0o700)
        initialized = self.run("--profile-dir", self.parent, "--init-profile")
        restart.require(initialized == b"iris-next: profile initialized\n", "missing profile initialization")
        _regular(self.parent, directory=True)
        identity = restart.check_initialized(self.selected)
        # Use the same ordinary-build check as probe_profile_restart. A
        # devtools binary recognizes the option even for an invalid fixture.
        denial = self.run("--probe-profile", self.selected, "inspect", rejected=True)
        restart.require(b"usage: iris " in denial, "expected an ordinary build without devtools")
        self.verify()
        # The application acquires the real lease and records an attempt
        # before its worker parses preferences. Do not modify the database.
        settings = self.selected / "settings.toml"
        with settings.open("xb") as file:
            file.write(b"[broken")
        original = restart.snapshot(self.parent)[settings.relative_to(self.parent)]
        for count in (1, 2):
            failure = self.run("--profile-dir", self.parent, rejected=True)
            restart.require(failure == b"iris-next-dev: selected profile preferences or layout cannot be read\n",
                            "expected a pre-window preference failure")
            self.record(count)
            closed = restart.snapshot(self.parent)
            restart.require(closed.get(settings.relative_to(self.parent)) == original,
                            "startup changed the synthetic preferences")
        settings.rename(self.root / "invalid.toml")
        self.verify()
        self.record(2)
        return identity

    def _uia(self, player, stage, handle=None):
        restart.require(player.poll() is None, "player exited before UIA")
        env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_STAGE=stage, IRIS_UIA_M2="1")
        if handle is not None:
            env["IRIS_UIA_LIVE"] = str(handle)
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command",
                   helper(closing=handle is not None)]
        report = profile._command(command, self.root, env, 40)
        if handle is None:
            return validate(player.pid, stage, report)
        profile.base._compare(player.pid, report, _playback(stage, opening=False) + ["nodes removed"])

    def window(self, stage):
        restricted = stage in ("cli", "safe")
        preserved = restricted or stage == "cancel"
        before = restart.snapshot(self.parent) if preserved else None
        args = ["--safe-mode"] if stage == "cli" else ["--profile-dir", self.parent]
        player = subprocess.Popen([self.binary, *args, self.root / "clip.y4m"], cwd=self.root, env=self.env,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            handle = self._uia(player, stage)
            if handle is not None:
                # Check the writer *while paused*, before the second helper
                # revalidates this exact PID, HWND and timeline and closes it.
                self.record(2 if restricted else 0)
                self.verify(busy=not restricted)
                if restricted and before != restart.snapshot(self.parent):
                    raise RuntimeError("safe playback changed the selected profile")
                self._uia(player, stage, handle)
            restart.require(player.wait(timeout=3) == 0, "abnormal player exit")
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"{stage} player timed out") from None
        except RuntimeError as error:
            raise RuntimeError(f"{stage} recovery failed ({error})") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
        self.verify()
        self.record(2 if preserved else 0)
        if preserved and before != restart.snapshot(self.parent):
            raise RuntimeError(f"{stage} changed the selected profile")
        if any(self.root.glob("iris-next-dev-*")):
            raise RuntimeError("unreleased temporary profile")

    def repair(self):
        plugins = self.selected / "plugins"
        plugins.mkdir()
        selection = plugins / "demo.viewer.json"
        selection.write_text(json.dumps(dict(
            id="demo.viewer", current="0.0.1", pinned=False,
            source=dict(publisher="example", repository="example/demo", official=False),
            versions={"0.0.1": [5] * 32}
        )), encoding="ascii")
        original = self.root / "invalid.toml"
        damaged = original.read_bytes()
        settings = self.selected / "settings.toml"
        original.rename(settings)
        work = self.selected / "work.txt"
        work.write_bytes(b"keep")
        layout = self.selected / "window-layout.json"
        for goal in ("suspend", "settings", "layout"):
            if goal == "layout":
                with layout.open("xb") as stream:
                    stream.write(b"{")
                self.run("--profile-dir", self.parent, "--verify-profile", rejected=True)
            player = subprocess.Popen([self.binary, "--profile-dir", self.parent, self.root / "clip.y4m"],
                                      cwd=self.root, env=self.env, stdin=subprocess.DEVNULL,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_REPAIR=goal, IRIS_UIA_M2="1")
                shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
                command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", repair_helper()]
                report = profile._command(command, self.root, env, 45)
                restart.require(player.wait(timeout=3) == 0, "repair window failed to close")
                validate_repair(player.pid, goal, report)
            except subprocess.TimeoutExpired:
                raise RuntimeError(f"repair {goal} player timed out") from None
            except RuntimeError as error:
                raise RuntimeError(f"repair {goal} failed ({error})") from None
            finally:
                if player.poll() is None:
                    player.kill()
                    player.wait(timeout=5)
            if any(self.root.glob("iris-next-dev-*")):
                raise RuntimeError("unreleased temporary profile")
            self.record(2)
            restart.require(json.loads(selection.read_bytes())["suspended"] is True, "missing suspension")
            restart.require(work.read_bytes() == b"keep", "work changed")
            if goal == "suspend":
                restart.require(settings.read_bytes() == damaged, "suspension touched settings")
        saved, = self.selected.glob("recovery-*/settings.toml")
        restart.require(saved.read_bytes() == damaged and not settings.exists(), "settings not preserved")
        saved_layout, = self.selected.glob("recovery-*/window-layout.json")
        restart.require(saved_layout.read_bytes() == b"{" and not layout.exists(), "layout not preserved")
        self.verify()

    def exercise(self):
        identity = self.fail_twice()
        profile.base.write_clip(self.root / "clip.y4m")
        for stage in ("cancel", "safe", "cli", "retry", "reopen"):
            if stage == "retry":
                self.repair()
            self.window(stage)
            restart.snapshot(self.parent)
            restart.require((self.selected / "profile.id").read_bytes() == identity,
                            "recovery changed the selected identity")


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("recovery UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-recovery-uia-") as temp:
        root = Path(temp).resolve()
        env = profile.base.environment("windows", root, os.environ)
        Recovery(binary, root, env).exercise()
    print("Verified two failed starts, cancel, safe playback, CLI safe mode, suspension, preservation, normal retry and restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="ordinary Iris Next executable without devtools")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Recovery UIA launch or cleanup failed ({type(error).__name__})")
