# Iris 插件接口升级指南

> **旧接口兼容矩阵。** 保留已发代次和版本顺序，供首次切换核对。Iris Next 请查[旧包交接](PLUGINS.md#首次切换的旧包交接)。

## 宿主与兼容范围

| Iris 或宿主接口 | 可加载的清单 API |
|---|---|
| Iris v0.0.43 | `0.0.3` |
| Iris v0.0.44–v0.0.53（宿主 API `0.1.0`） | `0.0.3` 和 `0.1.0` |
| Iris v0.0.54–v0.0.59（宿主 API `0.1.1`） | `0.0.3`、`0.1.0` 和 `0.1.1` |
| Iris v0.0.60（宿主 API `0.1.2`） | `0.0.3`、`0.1.0`、`0.1.1` 和 `0.1.2` |
| Iris v0.0.61（宿主 API `0.1.4`） | `0.0.3` 和 `0.1.0` 至 `0.1.4` |
| Iris v0.0.62（宿主 API `0.1.8`） | `0.0.3` 和 `0.1.0` 至 `0.1.8` |
| Iris v0.0.63（宿主 API `0.0.9`） | `0.0.3` 、`0.1.0` 至 `0.1.8` 和 `0.0.9` |
| 宿主 API `0.1.p` | `0.0.3` 和 `0.1.0` 至 `0.1.p` |
| 后续 `0.y.p`（y ≥ 2） | 同一 y 下不高于 p 的补丁版本 |
| 正式版 `x.y.p`（x ≥ 1） | 同一主版本下不高于宿主的版本 |

`0.0.3` 是冻结的首份契约。它与 `0.1.0` 使用同一份严格解码器、协议 2、ABI 2 和权限模型。没有将 `0.0.1`、`0.0.2` 或未发布的 `0.0.4` 映射为当前协议。新插件若声明 `0.1.0`，Iris v0.0.43 会拒绝。仍支持 v0.0.43 的项目使用已发布的 `iris-plugin-sdk = "=0.0.3"` 和清单 `"api_version": "0.0.3"`。

新发布的项目版本限于 `0.0.x`。接口版本按已发布的契约判断，顺序为 `0.0.3`、`0.1.0` 至 `0.1.8`、`0.0.9` 及其后续补丁。依赖的最低包版本仍按标准 SemVer 排序。Iris v0.0.63 检查 GitHub 插件更新时，版本号更高或正式发布时间更晚即可升级。Rust 项目显式指定 `iris-plugin-sdk = "0.0.9"`，不要依赖注册表按最大版本选择。

## Iris v0.0.63 Rust 包 `0.0.9` 与清单接口 `0.0.9`

本体仍加载已冻结的 0.0.3 和 0.1.0 到 0.1.8 清单。使用分时弹幕的包必须声明 0.0.9 并获授 media_enhance。手写 SetTimelineMeta 时初始化 activity，未提供时传空数组。Iris 0.0.62 无法加载声明 0.0.9 的插件。

## Rust 包 `0.8.0` 与清单接口 `0.1.8`

影音纪要只需声明宿主目标 `iris.notes` 和 `notes.append` v1，最低接口 `0.1.8`，省略 `github_spec`。社区目录与安装包同步这条声明，通用笔记由 Iris 提供。SDK 的两个交付示例继续演示插件间的安装与授权。

[可选依赖与接收约定](PLUGIN_DEPENDENCIES.md) 使用宿主接口 `0.1.8` 和 Rust 包 `0.8.0`。声明下限为 0.1.7，实际文本交付、状态查询、工作台目录扩展和换季均要求 0.1.8。协议与 ABI 仍为 2。升级 Rust 依赖时一并更新两个 crate，补齐新增枚举分支。手写 SourcePage 须初始化 siblings，未提供其他季时传空列表。校验工作台时将本插件声明的来源 ID 放进 WorkbenchValidationContext.source_ids。正式发布前须复核社区包和双平台兼容矩阵。

## Rust 包 `0.6.0` 与清单接口 `0.1.6`

已有插件可继续使用原清单。使用[播放区手势](PLUGINS.md#播放区手势api-016)的 Wasm 来源插件需声明最低接口 `0.1.6`、`media_source` 和 `control_playback`，并将手势绑定到已声明的命令。升级 Rust 包后，直接构造 `Manifest` 时需填写 `viewport_gestures`，不使用手势时传入 `Default::default()`。

## Rust 包 `0.5.0` 与清单接口 `0.1.5`

协议与 ABI 保持 2。已安装的 `0.0.3` 至 `0.1.4` 旧包无需重编即可继续在宿主 `0.1.5` 上运行。需要隔离自定义字体或显式 RTL 布局能力的插件将清单最低接口设为 `0.1.5`，Rust 侧同步升级 `iris-api` 与 `iris-plugin-sdk` 至 `0.5.0`：

| 能力 | 最低清单接口 |
| --- | --- |
| 隔离自定义字体（`theme.fonts` / `workbench.fonts`，包内 `assets/*.ttf` / `.otf`，经 SFNT 校验与确定性 `name` 表重写为 `irf-{u|m}-{22hex}` 并严格按窗口隔离） | `0.1.5` |
| 显式结构化 RTL 双向布局镜像（`theme.direction`、`workbench.direction`、`ViewNode::Flow.{layout_direction, align, padding_start, padding_end}`，保留 `is_bidi_control` 严格拒收红线） | `0.1.5` |

升级到 Rust 包 `0.5.0` 时，检查直接构造 `UiThemeSpec`（新增 `fonts`、`direction`）、`WorkbenchSpec`（新增 `fonts`、`direction`）和 `ViewNode::Flow`（新增 `layout_direction`、`align`、`padding_start`、`padding_end`）的代码与单测。

同一接口版本还新增以下可选能力：

- `read_media_audio` 和操作 `ops::read_media_audio`：分段读取当前本地文件所选内置音轨的声音。
- `read_local_files`、清单字段 `local_files` 和操作 `ops::read_local_file`：只读清单里逐个写明的本机文件。
- 停靠面板可以在顶层放一个集合，长列表和富文本行不再只限侧栏。此时 `content` 订阅只需配合 `ui_dock_panel`。集合可用 `follow` 跟随一行，带动作的文字可用 `quiet` 去掉下划线。

用到这些能力的插件将清单最低接口设为 `0.1.5`，其他插件无需改动。

## Rust 包 `0.4.0` 与清单接口 `0.1.4`

协议与 ABI 保持 2。已安装的旧包按其声明的最低接口运行，不接收未订阅的新事件。需要本次能力的插件使用仓库内同版 `iris-api`、`iris-plugin-sdk`，发布前核实目标宿主确实提供该接口。已发布的 v0.0.60 不能加载要求 `0.1.3` 或 `0.1.4` 的包。清单只声明实际需要的最低接口版本：

| 能力 | 最低清单接口 |
| --- | --- |
| [工作台工具组件](PLUGIN_COMPONENTS.md)和字幕选路 | `0.1.2` |
| [工作台播放控件、同步文本与音频分析](PLUGIN_PLAYBACK.md) | `0.1.3` |
| [内容面板](PLUGIN_CONTENT.md)（富文本、集合、多行输入 `TextArea`、附件） | `0.1.3` |
| [停靠面板与文档](PLUGIN_PANELS.md)（`DockPanel`、`Document`）、[Markdown 和学习工具](PLUGIN_STUDY.md)、规则命令 `ApplyAutoRule` | `0.1.4` |

1. 将两个 Rust 包一起升到 `0.4.0`，检查 `Widget`、`ViewNode`、`HostEvent`、`HostCommand`、`Capability` 和任务枚举的穷举匹配。新增变体会影响源码兼容性，Cargo 的 `^0.2` 不会自动选中 `0.4.0`。直接构造 `Manifest` 的调用方填写 `dock_panels`，没有面板时传空向量。直接构造 `DockPanelSpec` 和 `Widget::Document` 时分别提供 `speech` 和 `markdown`，不用时填 `None`。JSON 可省略空面板列表。
2. 提供内容面板时，将清单 API 提至 `0.1.3`，声明 Wasm 入口、`subscribe_events: ["content"]` 和实际使用的 `ui_sidebar` 或 `ui_modal`。处理 `CollectionRead` 与 `ContentAction`。用户选取的附件另需 `upload_selection`、`net_http`、网络范围及显式确认。升级后新权限要重新审核。
3. 仅摆放 `content_panel` 的工作台也需要 `0.1.3`，可以是纯声明包。布局无法读取提供者的数据。原有 `component_use`、字幕翻译和媒体列表的版本与权限要求保持原样。
4. 使用 `Document` 和停靠面板时将清单 API 提至 `0.1.4`，按需申请权限并显式订阅事件。仅声明弹窗表单也要提升最低版本。停靠面板不接收 `TextArea` 和顶层富文本，这些内容放在侧栏、弹窗或内容面板。集合从 `0.1.5` 起可以放进停靠面板，富文本写在集合的行里。
5. 普通播放命令按插件仲裁，需要单独仲裁某条规则时才用 `ApplyAutoRule` 指明规则 ID。

## Rust 包 `0.2.0` 与清单接口 `0.1.2`

`iris-api` 和 `iris-plugin-sdk` 同步使用 Cargo 版本 `0.2.0`。新增字段会影响 Rust 枚举构造和穷举匹配，因此已发布 SDK 的 `^0.1` 依赖不会选中该版本。已安装插件继续按清单声明的最低协议版本加载，无需重编或更改清单。

依赖多端点字幕选路 `SubtitleTranslateRequest.endpoint_index` 的插件将最低 `api_version` 设为 `0.1.2`。升级 SDK 时，为字幕翻译事件的 Rust 模式匹配补上 `endpoint_index` 或 `..`。详见[插件契约](PLUGINS.md)。

### 动态工具组件

[工作台组件](PLUGIN_COMPONENTS.md)需要清单最低接口 `0.1.2`、协议 2 和 ABI 2。已发布的静态槽无需改写。要加入动态控件，在本包清单明示 `component_use`、Wasm 入口及本包命令，需要 HUD 时另声明 `ui_overlay`。未订阅的旧包不会收到新事件。仅提升 Cargo 依赖不会启动动态使用。

升级到 Rust 包 `0.2.0` 时检查 `HostEvent::ComponentUse`、`HostEvent::ComponentCommand`、`HostCommand::ComponentResult` 和 `HostCommand::ComponentState` 的穷举匹配。使用视图校验 API 的工具改用 `WorkbenchRole` 按主视图、辅助窗和清单的 `component_role()` 校验。使用期、状态修订和宿主确认的区别见[作者指南](PLUGIN_COMPONENTS.md)。需要兼容旧宿主的独立工作台仍可保留原静态槽。新工具包必须如实声明最低版本。

## 工作台播放控制

使用[新播放读数或控件](PLUGINS.md#工作台播放控制)的包需声明满足门槛的 `api_version`。主视图、辅助窗和组件都由宿主与 SDK 校验。只使用原播放、定位与组件能力的包保持原有最低版本。升级 Rust 依赖时，需要补齐 `ViewBinding`、`ViewAction` 的穷举匹配。清单协议和 ABI 保持 2。

[播放相关字段与示例](PLUGIN_PLAYBACK.md)也要求清单接口 `0.1.3`。升级到 Rust 包 `0.4.0` 时，使用 SDK 构造器或在结构体字面量中显式补齐以下可选字段。未使用的新选项设为 `None`，空版本列表使用 `Vec::new()`。更新 `ViewNode`、`HostCommand` 等枚举的穷举匹配。旧清单不能借由直接发送 JSON 使用新能力。

| 类型 | Rust 新字段 |
| --- | --- |
| `SourceEntry` 和 `SourcePage` | 条目的 `playback_id`、`details` 与页面的 `revision` |
| `PlaylistEntry` | `details`、`variants` |
| `ResolvedMedia` | `details`、`playlist_index`、`default_start` |
| `HostCommand::OpenSourceEntry` | `start`。也可使用 `ui::playback::open_with_start` |

已发布的 Iris v0.0.60 只支持到 `0.1.2`。请用 v0.0.62 或更高版本检查要求接口 `0.1.8` 的示例包。保留旧清单的包须继续验证其声明的最低宿主、候选宿主和原地升级。

## 升级已有项目

1. 保留插件 ID、仓库和数据键。更新 SDK 和锁文件，按[清单定义](../crates/iris-api/src/v2/manifest.rs)移除废弃字段，重新编译 Wasm。纯主题也要声明接口版本。
2. 递增插件自身版本。测试登录、撤权、升级失败回滚和播放，分别用最低支持宿主与候选宿主运行 `iris --check-plugin-archive FILE`。
3. 发布版本化归档与 `SHA256SUMS`，同步[线上目录](https://github.com/iris-plugins/.github/blob/main/registry.json)的 `api_version` 和 `min_iris_version`。不要通过卸载重装处理更新。
4. 用 `python3 scripts/release/community_plugins.py /path/to/iris APP_VERSION` 复验全部发布包。此检查不执行第三方代码，不能代替账号、网络和播放验收。

## 变更接口前

- 界面、性能、播放器版本变化不改变插件 API。Rust 源码兼容性和线协议兼容性独立判断，各自兼容的变更递增补丁版本。清单声明所需最低 API，不能把新必需能力伪装成可选能力。
- 可选操作通过 SDK `Init::supports(since, capability)` 同时检查宿主 API、协议、ABI 和实际授权。没有授权或版本不够时禁用该操作。新增推送事件须由 `subscribe_events` 显式订阅。新增权限仍须用户审核，禁止将可选功能当作静默增权的依据。
- 在旧宿主会拒绝的新清单键、权限枚举或命令上建立依赖时，必须提高该插件的最低版本。不要向未声明支持的客户端发送新枚举或改变已有字段语义。
- 删除、重命名或改变既有行为必须开启新的不兼容系列，并先准备 SDK、官方包、真实社区包、模板、目录和升级说明。验证上一版宿主仍能使用已安装包且拒绝不兼容更新，再允许发布。

## 从最早的协议升级

### 2.3 `0.0.1 → 0.0.2` 破坏性变更对照表

| 变更点 | 旧契约（`0.0.1`） | 当时契约（`0.0.2`） |
|---|---|---|
| 接口版本 | `"api_version": "0.0.1"`（可选读取旧清单） | `"api_version": "0.0.2"`（必填，全链路严格校验） |
| 入口导出宏 | `export_plugin!` 与 `export_typed_plugin!` 并存 | 仅保留 `iris_plugin_sdk::export_typed_plugin!` |
| 状态徽章命令 | `HostCommand::SetStatus` + `HostCommand::SetStatuses` | 仅保留 `HostCommand::SetStatuses { badges }` |
| 初始化特性位 | `Init.features` / `Init::has_feature` | 已移除；版本通过 `Init.api_version` 判断（保留 `HostEvent::Unknown` 前向安全兜底） |
| JSON 开放键解码 | `decode_exact_with_open_keys`（放行 `theme`/`preset` 未知键） | 已移除；全链路严格 `decode_exact` |
| 主题视觉与壳层字段 | `UiThemeSpec.{density, preferred_chrome_style}`、`ChromeStyle`（含 `DualRow`/`Minimal`） | 已移除；纯视觉留 `UiThemeSpec`，声明壳层用 `UiThemeSpec.shell` |
| 预设壳层布局字段 | `preset.layout.chrome_style`（`"auto"`/`"standard"`/`"floating"`/`"dual_row"`/`"minimal"`） | 正交双字段 `preset.layout.window_frame`（`"standard"` \| `"frameless"`）与 `preset.layout.dock_style`（`"standard"` \| `"floating"`） |
| 单插件单预设 | `Manifest.preset` / `HostCommand::SetPreset` / `HostCommand::ActivatePreset { active }` / `HostEvent::{PresetActivated, PresetDeactivated}` | 延续奇异化契约，规范 ID 固定为 `plugin:<plugin_id>` |
| 表单与数据源扩展（`0.0.2` 新增） | 无条件显隐/副操作/纯文本源错误 | 新增 7 类 `Widget` 的 `visible_when: Option<FieldCondition>`、`PluginModal.{secondary_actions, status}` 与 `HostEvent::ModalSubmit.action`、结构化 `HostCommand::SourceError { request_id, message, kind: SourceErrorKind, focus_field }` 以及 `Manifest.source_provider`（`SourceProviderSpec.short_name`） |

#### 预设布局写法示例（最低 `0.1.2` 正交壳层；兼容 v0.0.43 时将 `api_version` 设为 `"0.0.3"`）

```json
{
  "api_version": "0.1.2",
  "preset": {
    "name": "沉浸观影模式",
    "description": "无边框窗口搭配悬浮控制栏与右侧专属插件面板",
    "icon": "video",
    "open_source_id": "feed",
    "layout": {
      "theme": "self",
      "window_frame": "frameless",
      "dock_style": "floating",
      "fit_window_to_video": true,
      "directory_side": "right",
      "directory_width": 320.0,
      "directory_open": true,
      "sidebar_mode": "browse",
      "exclusive_sidebar": true,
      "osd_anchor": "top_center"
    },
    "playback": {
      "on_eof": "next",
      "single_click_pause": true,
      "seek_step": 5.0,
      "aspect": "original"
    }
  }
}
```
