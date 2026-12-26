# 内容面板与播放控件集成验证（#353、#350）

2026-12-24 在 macOS 27.3 arm64、Rust 1.100.0 和本地 libmpv 下运行。#353 从 `212ea425` 加上当时未提交的源码和样例，#350 使用 [PR #356](https://github.com/Alpenl/iris/pull/356) 的 `aed0ce8c`。两者共同基点是 `34c3cd58`。验证使用独立临时克隆、独立构建目录和一次性配置，没有生成合并提交。本文命令以 macOS 为例。

**T10 实窗通过，正式合并仍需下文两处修改。** 主布局只包含一个 `content_panel`，由用户选择独立的内容提供者。播放按钮、进度读数、音量滑块与内容面板在同一页。工作台没有读取正文、草稿或代发动作的权限。

| 实际操作 | 观察结果 |
| --- | --- |
| 加载 30 秒无音轨 H.264，工作台播放再暂停，拖动音量条到一半 | 停在 5.541667 秒，宿主显示音量 50%，定位计数 0 |
| 在时间笔记保存 `abcde`，搜索 `x` 再改为 `b` | 列表依次为 1、0、1 条。确认保存后编辑框清空 |
| 输入第二份两行草稿，移动到 15 秒，从时间点拖选至正文并复制 | 复制回调收到 9 个字素，位置仍为 15 秒，定位计数 0 |
| 单击之前保存的时间点 | 实际位置回到 5.541667 秒，定位计数变为 1 |
| 切到空白页，点击原时间点坐标并按 Enter，返回上一页，再卸下并重新选择时间笔记 | 隐藏时没有提供者、列表或按钮。返回后列表 1 条，含换行的草稿仍为 4 个字符，位置与定位计数不变 |
| 换成去掉 `control_playback` 的视频讨论，点击实际显示的 5 秒标签 | 显示 2 行讨论。点击后位置仍为 5.541667 秒，累计定位计数仍为 1 |
| 把面板放入组件、辅助窗或在主布局声明两次 | `content_panel_is_single_and_only_in_the_main_layout` 拒绝全部三种布局。页面可见性与返回历史也有单测 |

实窗通过 GPUI 的真实点击、拖动和按键路径执行。临时测试在一次性配置中使用 `content-state` 的几何信息、草稿长度、`workbench-dial` 的派发计数及 `get time-pos`。选区复制复用 `rich_text.rs` 的 `preview_copy`，只记录字素数，不读取或写入系统剪贴板。测试探针未进入产品源码。`content` 过滤命中 16 项，`workbench` 过滤命中 131 项，均无失败，两组包含重叠用例。宿主播放授权和版本门禁 4 项、两个示例包的单元测试 5 项也全部通过。

## 合并时需要处理的地方

本次两阶段分别遇到 8 个和 4 个冲突文件。分支继续推进后文件集合可能变化。

| 步骤 | 冲突文件 | 临时树处理 |
| --- | --- | --- |
| 合并 #350 | `Resources/Plugins/index.json`、`iris.guides.irisplugin`、`iris.webdav.irisplugin` | 沿用 #350 的三个文件供本地编译。正式交付时依据定稿 API 和 SDK 重新构建及校验 |
| 合并 #350 | `crates/iris-api/README.md`、`docs/PLUGINS.md`、`docs/PLUGIN_V2_ARCHITECTURE.md`、`examples/plugins/README.md` | 本次暂取 #350。正式合并时保留双方说明并统一版本 |
| 合并 #350 | `crates/iris-api/src/workbench_view/tests.rs` | 保留两侧测试，各自保留独立 `#[test]` 和完整函数体 |
| 应用 #353 快照 | `crates/iris-plugin-host/src/lib.rs` | 同时导出 `ContentReceipt` 和 `TimedTextFrame` |
| 应用 #353 快照 | `crates/iris-plugin-host/tests/plugin_v2_examples.rs` | 用 #353 动态枚举样例，保留 #350 的三种内容包检查。循环变量为 `&str`，直接比较 `name` |
| 应用 #353 快照 | `crates/iris/src/ui/workbench_view/layout/flow.rs` | 复用 #350 递归的 `needs_viewport_space`，把 `TimedText`、`PlaybackList` 加入 `ContentPanel` 所在的匹配分支 |
| 应用 #353 快照 | `crates/iris/src/ui/workbench_view/mod.rs` | 同时保留 `content_provider` 和 `media`，保持各自的清理逻辑 |

另有两处即使 Git 自动合并也要检查。

1. `PluginUiState` 新增私有封面缓存。外层通过 `..Default::default()` 构造会触发 E0451。先在类型内完成默认初始化，再设置可见性，保留封面缓存的私有边界。
2. 保留 #350 的可见性、内容所有者、行修订、动作授权与媒体代次检查。通过后，复用 #353 已对 `crate::ui` 可见的 `workbench_seekable` 和 `commit_workbench_seek`，检查媒体加载、直播、定位能力、有效时长及目标范围。原来直接调用 `playback_mut().seek_absolute` 会绕过 `AppModel::seek_absolute` 成功后的 `notify_seek_advanced`。只经同一个入口提交一次，避免重复推进定位代次。

下面的 diff 在解决上表冲突后应用。它属于两条分支的集成步骤。

```diff
diff --git a/crates/iris/src/ui/mod.rs b/crates/iris/src/ui/mod.rs
index ac8b7de9..d4d81ec0 100644
--- a/crates/iris/src/ui/mod.rs
+++ b/crates/iris/src/ui/mod.rs
@@ -880,9 +880,10 @@ impl WindowShell {
                 has_saved_size,
                 initial_shell,
             ),
-            plugin_ui: plugin_runtime::PluginUiState {
-                window_hidden: !window.is_visible(),
-                ..Default::default()
+            plugin_ui: {
+                let mut state = plugin_runtime::PluginUiState::default();
+                state.window_hidden = !window.is_visible();
+                state
             },
             workbench_assets: None,
             trusted_modals: workbench_view::TrustedModalStack::default(),
diff --git a/crates/iris/src/ui/plugin_ui/content.rs b/crates/iris/src/ui/plugin_ui/content.rs
index a255f597..192b12ca 100644
--- a/crates/iris/src/ui/plugin_ui/content.rs
+++ b/crates/iris/src/ui/plugin_ui/content.rs
@@ -157,12 +157,9 @@ impl Origin {
         match action {
             TextAction::Seek { seconds } if shell.plugins().generation().media == self.media => {
                 let duration = shell.playback_view().state().duration;
-                if !duration.is_finite() || duration <= 0.0 || !(0.0..=duration).contains(&seconds)
-                {
-                    return;
+                if shell.workbench_seekable() && (0.0..=duration).contains(&seconds) {
+                    shell.commit_workbench_seek(seconds, cx);
                 }
-                let out = shell.app.playback_mut().seek_absolute(seconds);
-                shell.apply_playback_action(out, cx);
             }
             TextAction::Seek { .. } => (),
             TextAction::Link { url } => {
```

## 复跑

### 准备临时树

在 #353 工作目录执行下列命令。需要本地可读取 `aed0ce8c`。若两边已合并，在 `git clone` 后切到 `$tmp/tree`，从下一节开始。`git merge` 和 `git apply` 遇到冲突时会返回非零，分别按上表处理，再用 `git add` 登记冲突文件。使用同一时刻的 #353 源码，避免在队列等改名进行到一半时取快照。

```sh
src=$(pwd)
tmp=$(mktemp -d /tmp/iris-t10.XXXXXX)
git clone --local --no-hardlinks "$src" "$tmp/tree"
git -C "$src" diff --binary --full-index HEAD -- . ':!Resources/Plugins' ':!scripts' > "$tmp/353.patch"
git -C "$src" ls-files -z --others --exclude-standard -- crates examples > "$tmp/new-files"
cd "$tmp/tree"
git -c rerere.enabled=false -c core.hooksPath=/dev/null merge --no-commit --no-ff aed0ce8c
```

解决第一组冲突后在临时树继续。若 #353 已提交，跳过空的差异文件。

```sh
git add -u
test ! -s "$tmp/353.patch" || git -c rerere.enabled=false apply --index --3way "$tmp/353.patch"
python3 - "$src" "$tmp/new-files" <<'PY'
from pathlib import Path
import shutil
import sys

for name in Path(sys.argv[2]).read_bytes().split(b"\0"):
    if name:
        dest = Path(name.decode())
        assert not dest.exists(), dest
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(sys.argv[1]) / dest, dest)
PY
```

解决第二组冲突，应用上文两处代码改动，执行 `git add -u` 和 `git ls-files -u`，后者应无输出。`workbench_seekable` 和 `commit_workbench_seek` 需为 `pub(in crate::ui)`。测试时没有复用开发树的 `target` 或日常配置。

### 构建和定向测试

需有 `wasm32-unknown-unknown` 目标及可供当前平台链接、加载的 libmpv。macOS 非默认安装可把 `MPV_LIB_DIR` 和 `DYLD_LIBRARY_PATH` 设为独立副本所在目录。

```sh
export CARGO_TARGET_DIR="$tmp/target"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3
cargo build --locked -p iris --features devtools
cargo test --locked -p iris-api -p iris-app -p iris-plugin-host -p iris --features iris/devtools content
cargo test --locked -p iris-api -p iris-app -p iris-plugin-host -p iris --features iris/devtools workbench
cargo test --locked -p iris-plugin-host --lib validation::playback_tests
cargo test --locked -p iris-example-notebook -p iris-example-video-discussion --lib
CARGO_PROFILE_RELEASE_STRIP=debuginfo cargo build --locked --release --target wasm32-unknown-unknown \
    -p iris-example-notebook -p iris-example-video-discussion
ffmpeg -nostdin -v error -f lavfi -i 'testsrc2=size=640x360:rate=24:duration=30' \
    -an -c:v libx264 -threads 1 -preset ultrafast -pix_fmt yuv420p "$tmp/silent.mp4"
```

### 制作仅用于验收的三个包

在临时树将下面的代码保存为 `../packages.py`，执行 `python3 -B ../packages.py`。布局沿用阅读样例的视口与播放按钮。无授权的反例和原样例同名，必须使用一次性配置，避免替换常用安装。

```python
import json
import os
import runpy
from pathlib import Path

pack = runpy.run_path("scripts/build-example-plugins.py")
target = Path(os.environ["CARGO_TARGET_DIR"])
out = target.parent / "packages"
out.mkdir(exist_ok=True)

def encode(doc):
    return (json.dumps(doc, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode()

for name in ["notebook", "reading-layout", "video-discussion"]:
    source = Path("examples/plugins") / name
    manifest = json.loads((source / "plugin.json").read_bytes())
    parts = pack["collect_assets"](source)
    if name == "reading-layout":
        reader = json.loads(parts["assets/main.json"])
        controls = reader["children"][0]["children"][1]["children"]
        controls[1:] = [
            dict(kind="text", bind="playback.position", format="time", foreground="white", font_size=13),
            dict(kind="range", id="volume", bind="playback.volume", action="set_volume", step=5,
                 shape=dict(kind="bar", width=110, height=6), hit_width=24, track="dim", fill="accent",
                 label=dict(value="Volume")),
            dict(kind="button", id="leave", action="navigate_to", target="blank", label=dict(value="Next")),
        ]
        back = dict(kind="button", id="return", action="navigate_back", label=dict(value="Back"))
        blank = dict(kind="flow", id="blank", direction="column", children=[back])
        parts["assets/main.json"] = encode(dict(kind="pages", id="root", start="reader", children=[reader, blank]))
    else:
        wasm = "iris_example_" + name.replace("-", "_") + ".wasm"
        parts["plugin.wasm"] = (target / "wasm32-unknown-unknown/release" / wasm).read_bytes()
    if name == "video-discussion":
        manifest["permissions"].remove("control_playback")
    parts["plugin.json"] = encode(manifest)
    pack["write_archive"](out / (manifest["id"] + ".irisplugin"), parts)
```

### 操作实窗

在临时树执行下面的命令。它复用 `scripts/bench_content.py` 的会话，逐个经过真实安装授权，再从终端进入交互模式。操作结束输入 `exit()` 关闭会话。

```sh
cat > ../desktop.py <<'PY'
import code
import os
import runpy
import tempfile
from pathlib import Path

bench = runpy.run_path("scripts/bench_content.py")
ui = bench["UI"]
target = Path(os.environ["CARGO_TARGET_DIR"])
profile = tempfile.TemporaryDirectory(prefix="iris-t10-")
with profile:
    (Path(profile.name) / "settings.conf").write_text("auto_update = off\n")
    with ui["IrisHarnessSession"](target / "debug/iris", profile=profile) as s:
        ui["show_test_window"](s)
        for package in sorted((target.parent / "packages").glob("*.irisplugin")):
            s.install_dev_plugin(package, expected_plugin_id=package.stem)
        def cmd(text):
            return bench["reply"](s, text)
        cmd("workbench open example.reading-layout")
        bench["wait"](lambda: cmd("workbench"), lambda x: x == "- true 1", "consent")
        ui["key"](s, "enter")
        bench["wait"](lambda: cmd("workbench"), lambda x: x == "example.reading-layout false 1", "layout")
        s.open_and_wait(target.parent / "silent.mp4")
        s.resize(1180, 720)
        s.start_plugin("example.notebook")
        s.start_plugin("example.video-discussion")
        code.interact(local=locals())
PY
python3 -B ../desktop.py
```

1. 选择时间笔记，播放数秒后用工作台暂停，读取 `cmd("state")` 中的 `pos`、`paused` 和 `vol`。按首表操作，多行编辑框用 ⌘Enter 提交，查询框用 Enter 提交。
2. 保存后在交互终端使用 `cmd("mpv seek 15 absolute+exact")` 拉开距离。逐阶段读 `cmd("workbench-dial").split()[0]` 和 `s.get_prop("time-pos")`，分别检查派发次数和实际落点。`bench["state"](s)` 可检查当前提供者与列表行数。音量读宿主的 `vol`，mpv 底层数值使用不同的增益曲线。
3. 按 Next 隐藏面板，确认旧坐标与回车均未再次定位。按 Back 检查列表、草稿和时间，切换提供者重复检查。最终选中视频讨论，检查 5 秒链接未获权限时被拒绝。手动复跑时草稿可直接目视检查，普通构建复制会写系统剪贴板。需要避免改动剪贴板时，沿用控件预览的 `preview_copy` 计数回调。

### 范围和待复核项

- 直接用开发命令在暂停时执行 `mpv seek 5 absolute+exact`，宿主位置为 5 秒，随后激活的笔记样例在首次保存时仍记录了 0.041667 秒。复跑以工作台播放和暂停作为初始状态确认。#350 的 `shared/playback.rs` 取状态快照和 `Tick`，两个时间样例均未订阅 `seeked`。正式合并后应复查暂停定位后立即记录笔记的行为，包括提供者在定位后才启动的情况。
- 本次覆盖 macOS 实窗和本地定向测试，未验收 Windows、系统剪贴板内容、#351 停靠与拆窗。临时树未整合 #353 正在修改的脚本和官方包，正式合并后仍需按仓库要求做完整构建、官方包与社区包校验。

### 2026-12-25 Windows 实窗复测与暂停定位快照修复

在 Windows 11 Build 26300（`3840×2160 @ 175% DPI`，基线 `aafeb4e3` 已合入 #350/#351/#353）上完成对上述待复核项的根因修复与实窗验证：

- **修复内容**：为 `iris-plugin-host` `WindowSession` 新增 `update_snapshot`，并在 `HostEvent::Seeked` / `HostEvent::Tick`、`iris-app` `broadcast_seeked` 与 `AppModel::activate_plugin` 同步刷新窗口快照；`examples/plugins/shared/playback.rs` 处理 `HostEvent::Seeked`，`example.notebook` 与 `example.video-discussion` 在 `plugin.json` 订阅 `"seeked"`。补充 `paused_seek_updates_window_snapshot_for_newly_activated_plugin` 与 `seeked_event_updates_saved_note_timestamp_while_paused` 两项单测。
- **Windows 实窗结果**：在隔离配置中复现原流程——① 暂停态定位至 `5.0s` 后首次激活 `example.notebook` 并保存笔记，记录并回跳至 `5.000000s`；② 笔记面板已打开时暂停态定位至 `12.0s` 并保存笔记，记录并回跳至 `12.000000s`；③ 移除 `control_playback` 的 `example.video-discussion` 点击时间点被拒且播放位置不变。同机另通过 `test-study-window.py` 与 `test-panel-windows.py`（覆盖 #351 拆窗/停靠）。
### 2026-12-26 macOS Apple 芯片复测

在隔离配置中用 `example.reading-layout` 播放 30 秒无声合成视频。暂停定位至 5 秒后才激活 `example.notebook`，保存第一条。保持面板打开，定位至 12 秒再保存第二条。从 20 秒依次点击两条笔记的时间链接，播放器分别回到 5.0 秒、12.0 秒，定位计数依次为 1、2。换成移除 `control_playback` 权限的 `example.video-discussion` 测试包，点击 5 秒链接后位置仍为 12.0 秒，计数仍为 2。未操作系统剪贴板、输入法候选窗或读屏软件。
