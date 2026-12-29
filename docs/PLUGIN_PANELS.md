# 开发可停靠面板和多行文本

> **旧版作者指南。** 文中的工作树版本仅指编写时的检出。Iris Next 请查[控件与焦点](UI-CONTROLS.md#键盘输入法与跨视图焦点)。

可用版本为当前工作树的 `iris-plugin-sdk` 和 `iris-api` `0.4.0`，清单最低接口 `0.1.4`，协议 2，ABI 2。使用源码路径依赖。参见[升级说明](PLUGIN_API_0_0_1_MIGRATION.md)、[SDK 构建器](../crates/iris-plugin-sdk/src/ui/panels.rs)和[协议类型](../crates/iris-api/src/panel.rs)。

`DockPanel` 是一个可移动的内容容器。可以单独放列表、按钮、滑块或自己的控件组合。`Document` 也能单独放在原有插件侧栏或弹窗里。插件负责内容、业务和存储，用户选择位置，宿主负责窗口、输入和布局。

[学习笔记示例](PLUGIN_STUDY.md)使用接口 `0.1.8`，在同一面板提供 Markdown 预览、时间链接、视频截图、字幕摘录和语音转写。

## 先运行两个例子

在仓库根目录准备好开发环境和 `wasm32-unknown-unknown` 目标，运行以下命令。

```sh
python3 -B scripts/build-example-plugins.py
cargo build --locked -p iris --features devtools
python3 -B scripts/test-panel-windows.py
```

最后一步需要图形桌面和带 libx264 的 ffmpeg。脚本启动临时配置的真实播放器，生成测试片段，用开发控制通道操作两个窗口。也可以启动刚构建的 Iris，从「设置 → 插件 → 发现 → 本地安装包」安装 `target/plugin-v2/examples/` 下的包，在原生播放器用 ⌘P 或 Ctrl+P 搜索面板。

| 包 | 验证方式 |
|---|---|
| [example.notes.irisplugin](../examples/plugins/notes/src/lib.rs) | 打开「随手记」，输入两行，插入分隔线，提交后关闭并重开。「使用说明」含一个独立的多行表单 |
| [example.text-preview.irisplugin](../examples/plugins/text-preview/src/lib.rs) | 打开「输出预览」，依次点击「追加」「修订末段」「重置」。原有侧栏还显示另一个只读文本框 |

「随手记」在本机保存一份共享便笺，示例限制 24 KiB，给状态存储的 JSON 转义留出空间。另一个播放器窗口已保存新版本时，旧编辑器拒绝覆盖。先复制旧草稿，再重新打开并合并。输出示例使用模拟文本，没有读取音视频、联网或调用 AI。

## 声明面板

```json
{
  "id": "example.journal",
  "name": "记录",
  "version": "0.1.0",
  "api_version": "0.1.4",
  "protocol": 2,
  "abi": 2,
  "entry": "plugin.wasm",
  "permissions": ["ui_dock_panel"],
  "subscribe_events": ["dock_panel", "text_area"],
  "dock_panels": [
    {"id": "journal", "title": "记录", "default_edge": "right"}
  ]
}
```

- 每包最多声明四个面板。`id` 在包内唯一，`title` 为非空单行，最多 128 个 UTF-8 字节。`default_edge` 可用 `left`、`right`、`top`、`bottom`，省略时取右侧。一个播放器窗口最多同时挂载 16 个面板。
- 面板要求 Wasm 入口、`ui_dock_panel` 和 `dock_panel` 订阅。只放普通控件可去掉 `text_area`。仅在侧栏使用文档时申请 `ui_sidebar` 并订阅 `text_area`，省略面板声明和相关权限。仅在弹窗使用表单时申请 `ui_modal` 即可。
- 面板内容较长时，在顶层放一个 `ui::collection`，按需分页交付各行。清单 API 至少为 `0.1.5`，并订阅 `content`。集合上下的控件固定不动。读取和行内动作见[内容面板开发指南](PLUGIN_CONTENT.md#集合的读取与更新)。
- 用户可从命令面板打开。插件也能在用户操作回合返回 `DockPanel::open("journal")`。再次打开会激活已有面板。`DockPanel::close(mount_id)` 发起关闭请求，仍受草稿保护。
- 按 `HostEvent::Window` 的 `window` 隔离状态。收到 `DockPanelOpened` 后，用其中的 `mount_id` 构造控件树。每次替换整棵树都要递增树修订号，已关闭挂载的旧命令不能驱动新面板。

```rust
use iris_plugin_sdk::{
    api::v2::{HostCommand, Id, WireU64},
    ui::{DockPanel, Document},
};

fn render_journal(mount_id: Id) -> HostCommand {
    DockPanel::new(mount_id, WireU64(1))
        .widget(Document::editor("body", "draft")
            .label("笔记")
            .placeholder("输入多行文字")
            .fill()
            .build())
        .build_command()
}
```

在该回合返回 `render_journal(mount_id)`。新编辑器要等下一步载入完成才能输入。`DockPanelAction` 携带挂载、树修订号和控件动作，`DockPanelClosed` 后清理挂载状态。完整事件处理见[随手记](../examples/plugins/notes/src/lib.rs)。

## 选择文本模式

| 构建器 | 支持的容器 | 数据交付 |
|---|---|---|
| `Document::editor("body", "draft")` | 面板、侧栏 | 宿主持有可编辑草稿，提交整个 UTF-8 快照 |
| `Document::read_only("log", "run")` | 面板、侧栏 | 插件可整篇替换、追加、按范围修订。用户可选择和复制 |
| `Document::form("memo", "初值")` | 弹窗 | 与其他表单值一起交付给 `ModalSubmit`，支持 `visible_when`，最多 4096 字节 |

第一个参数是控件 ID。文档模式第二个参数是业务文档 ID，同名文档在不同窗口或容器各有独立会话，插件自行决定如何合并。`.media(id)` 可绑定当前媒体，需要 `read_state`。保留相同的控件 ID、文档配置和所在容器可在树更新时保留草稿。切换文档或媒体后按新会话处理，始终以宿主发出的 `session_id` 区分。

`.rows(n)` 支持 2 至 30 行，默认 6 行。面板顶层最多一个 `.fill()`，用于占满工具栏等控件之外的空间。不要把 `fill` 放入嵌套容器。标题可用 `.label(...)`，空白提示可用 `.placeholder(...)`。小窗口下横排控件会按可用宽度转为纵排，正文换行并独立滚动。避免用空格或固定像素模拟表格。

## 载入、提交和回执

1. 收到 `TextAreaReady`，用 `field_id`、`document_id`、`surface` 选择数据源。读盘成功后返回 `ui::initialize_text(host, session_id, request_id, &text)?`。新文档也要显式初始化空串。读取失败时保留未载入状态，用户可以重试。不要把读取错误当成空文档保存。
2. `TextAreaWriteResult` 报告请求 ID、结果与当前文档修订号。首次 `Replace` 的基线为 0。每个会话串行写入，只在 `Applied` 后推进本地副本。文档修订号与面板树修订号独立。
3. 用户按 Enter 换行，点击「提交」或按 ⌘Enter / Ctrl+Enter 提交。默认 `.on_submit()`。可选 `.on_change()` 要求额外授权 `ui_text_changes`，可见时停顿 500 毫秒或持续编辑约 3 秒交付一次。输入法组合中不发送。弹窗表单走弹窗的提交动作。
4. 收到 `TextAreaSubmit`，用 `ui::take_text(host, text_blob)?` 取走一次性正文。`cause` 区分手动提交、变更和关闭前保存。保存成功后返回 `ui::resolve_text(session_id, delivery_id, revision, TextSubmitOutcome::Accepted)`，失败时回 `Rejected`。异步存储应等 `Completed` 成功。每个会话只允许一份待确认提交，用户可继续编辑，旧回执只能确认对应修订。10 秒未收到回执会提示结果未知，避免盲目重试。
5. 收到 `TextAreaClosed` 后释放该会话。未提交的编辑在关闭面板时可以保存、复制、放弃或继续编辑。关闭播放器或退出时先处理草稿，再重试关闭。插件停用、换绑或删除了有草稿的控件时，用户仍可复制或放弃。草稿只存在内存中，插件负责持久化。

## 输出增量文本与编辑器插入

`ui::write_text` 将正文放入 Blob，避免将长文本塞进控件树。为请求分配非零 ID，`base_revision` 使用最近一次成功回执中的文档修订号。

```rust
let command = ui::write_text(host, session_id, request_id, base_revision,
    "下一段\n", |text_blob| ui::TextEdit::Append { text_blob })?;
```

只读文档还支持 `Replace` 和 `Splice { start, end, text_blob }`。范围是原文的 UTF-8 字节半开区间，两端都要落在字素簇边界。`.follow_tail(true)` 使位于末尾的读者跟随更新，向上滚动后可用「回到底部」。按请求 ID 处理失败，`StaleHandle` 或 `RangeInvalid` 时先校对会话和基线，超限时分段或缩短内容。

可编辑文档初始化后禁止直接覆盖。面板工具按钮可在 `DockPanelAction` 带有 `editor` 时使用其 `session_id` 和 `revision`，在同一次动作回合返回 `InsertAtSelection`。选区变化、修订过期、输入法组合中都不会插入。示例的「插入分隔线」展示了这个过程。

文档限 256 KiB，每次增量写入限 32 KiB，同一插件在一个播放器窗口最多 32 个文档会话，正文合计 1 MiB。按 UTF-8 字节计算，换行用 LF，允许制表符。单文档限额和插件状态存储限额分别计算。超限操作整体失败。只读预览不向插件回传用户选区内容。

## 宿主如何复用容器

[通用组件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/dock_panel.rs)接收调用方的键和 GPUI 元素。`PanelDeck<K>` 维护排序和布局，`dock_panel` 组合标题、内容和拖动手柄。`DetachedPanel<P, K>` 使用弱引用观察原模型，通过回调绘制内容和处理回停靠。[原生面板](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/panels/native.rs)用目录和播放列表各自的键接入，同一个播放器内可以和插件面板混排。插件的挂载、授权与事件分发留在[插件接入层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/panels.rs)。

- 拖动标题或标签到四边可吸附，拖到中间可浮动。「布局」也可以选择位置或拆出独立窗口。独立窗口可以移动和缩放，系统关窗或点击「停靠」会回到原窗口。面板内的 × 关闭挂载。拆出和停靠共享同一播放器、插件和文本会话。
- 同边多个面板使用标签切换，标签代替标题，顺序固定，并共用一个尺寸。异边可以同时显示。可沿分隔线调节大小，也能折叠。空间紧张时先缩小面板，仍放不下就临时合并为一组标签，停靠面板不会盖住画面。浮动面板限制在可视区域。拉宽后恢复偏好。全屏与自定义工作台隐藏主窗内的面板。
- 插件面板按安装身份与面板 ID 保存停靠边、偏好宽高。重开会停靠，浮动坐标、临时折叠状态与系统窗口位置不写入偏好。布局文件异常时保留原件。卸载并删除数据时会一起清理。
- 面板受限时，从当前可见边缘拖动。有效位移松手时，所在边的标签共同记住可见尺寸。例如偏好 342 被挤到 258，拖小到 257 后松手，再放大仍为 257。Esc、失焦、回到起点、窗口尺寸或缩放改变时不会提交旧手势。仅切换同边标签不改变空间分配顺序。
- 共享标签保存或重置前会检查整组文件。无法读取或解析其中一份时整组不写。原记录的扩展列随尺寸写回，重置若会删掉扩展列则拒绝。每份文件单独提交，途中发生写入失败会提示部分布局可能已保存。此时可检查对应文件后重试。

## 文件目录与播放列表

首次打开时，文件目录和播放列表在默认侧边共用一组标签。可以把文件目录拖到左边、播放列表拖到底部，再让笔记浮在画面上。每个面板的「布局」可以单独选择四边、浮动或独立窗口。关闭单个面板后，在命令面板搜索「打开文件目录面板」或「打开播放列表面板」即可恢复。

标题栏的侧栏按钮和 Tab 控制主窗内的目录与播放列表。隐藏主窗里的面板时，已拆出的独立窗口仍能操作同一个播放器。在独立文件目录中选择视频并按 Enter，原播放器会切换到该视频。点击「停靠」或系统关窗按钮让面板回到主窗。点击面板内的 × 只关闭这一项。

独立目录中的来源表单归该窗口所有。隐藏主窗侧栏不会取消其草稿，返回独立窗可继续输入。真正关闭面板会释放其字段和按键捕获。文档面板询问是否关闭未保存内容时，Esc 取消关闭并回到编辑器。

- 两个列表按所在面板的实际宽高布局。小窗会收窄停靠区。主窗宽度不足 764 个逻辑像素时，左右两侧与浮动的面板临时合为一侧标签。不足 532 时，停靠面板都移到底部。两种情况都留出视频区域。拉宽后，各面板恢复自己的位置，已拆出的独立窗口不受影响。边缘悬停和全屏临时抽屉不改写停靠偏好。
- 把文件拖到播放列表面板或它的标签会加入队列，拖到其他面板与拖到画面相同，直接打开。
- 首次使用跟随设置中的默认侧边和宽度。手动停靠或调整尺寸后，偏好分别保存在数据目录下的 `panel-layout/files.tsv` 和 `panel-layout/playlist.tsv`。双击分隔线可恢复默认布局。重启后以保存的边和尺寸停靠，不会自动创建额外的系统窗口。
- 宿主根据实际占用空间计算视频、控制栏和弹出层的位置。浮动或拆出的面板不挤占视频区域。插件只接收自己的挂载事件，无法通过面板键读取目录或队列。
