# Iris 插件接口升级指南

## 已发布的宿主与兼容范围

| Iris 或宿主接口 | 可加载的清单 API |
|---|---|
| Iris v0.0.43 | `0.0.3` |
| Iris v0.0.44–v0.0.53（宿主 API `0.1.0`） | `0.0.3` 和 `0.1.0` |
| Iris v0.0.54–v0.0.59（宿主 API `0.1.1`） | `0.0.3`、`0.1.0` 和 `0.1.1` |
| Iris v0.0.60（宿主 API `0.1.2`） | `0.0.3`、`0.1.0`、`0.1.1` 和 `0.1.2` |
| 宿主 API `0.1.p` | `0.0.3` 和 `0.1.0` 至 `0.1.p` |
| 后续 `0.y.p`（y ≥ 2） | 同一 y 下不高于 p 的补丁版本 |
| 正式版 `x.y.p`（x ≥ 1） | 同一主版本下不高于宿主的版本 |

`0.0.3` 是冻结的首份契约。它与 `0.1.0` 使用同一份严格解码器、协议 2、ABI 2 和权限模型。没有将 `0.0.1`、`0.0.2` 或未发布的 `0.0.4` 映射为当前协议。新插件若声明 `0.1.0`，Iris v0.0.43 会拒绝。仍支持 v0.0.43 的项目使用已发布的 `iris-plugin-sdk = "=0.0.3"` 和清单 `"api_version": "0.0.3"`。

## Rust 包 `0.2.0` 与清单接口 `0.1.2`

`iris-api` 和 `iris-plugin-sdk` 同步使用 Cargo 版本 `0.2.0`。新增字段会影响 Rust 枚举构造和穷举匹配，因此已发布 SDK 的 `^0.1` 依赖不会选中该版本。已安装插件继续按清单声明的最低协议版本加载，无需重编或更改清单。

依赖多端点字幕选路 `SubtitleTranslateRequest.endpoint_index` 的插件将最低 `api_version` 设为 `0.1.2`。升级 SDK 时，为字幕翻译事件的 Rust 模式匹配补上 `endpoint_index` 或 `..`。详见[插件契约](PLUGINS.md)。

### 动态工具组件

[工作台组件](PLUGIN_COMPONENTS.md)需要清单最低接口 `0.1.2`、协议 2 和 ABI 2。已发布的静态槽无需改写。要加入动态控件，在本包清单明示 `component_use`、Wasm 入口及本包命令，需要 HUD 时另声明 `ui_overlay`。未订阅的旧包不会收到新事件。仅提升 Cargo 依赖不会启动动态使用。

升级到 Rust 包 `0.2.0` 时检查 `HostEvent::ComponentUse`、`HostEvent::ComponentCommand`、`HostCommand::ComponentResult` 和 `HostCommand::ComponentState` 的穷举匹配。使用视图校验 API 的工具改用 `WorkbenchRole` 按主视图、辅助窗和清单的 `component_role()` 校验。使用期、状态修订和宿主确认的区别见[作者指南](PLUGIN_COMPONENTS.md)。需要兼容旧宿主的独立工作台仍可保留原静态槽。新工具包必须如实声明最低版本。

## 工作台播放控制开发版

本分支的清单接口候选为 `0.1.3`，Rust 包候选为 `0.3.0`。这些版本尚未发布。整合 [#350](https://github.com/Alpenl/iris/issues/350) 时按实际发布顺序复核最低版本和内嵌包。

使用[新播放读数或控件](PLUGINS.md#工作台播放控制)的包需声明满足门槛的 `api_version`。主视图、辅助窗和组件都由宿主与 SDK 校验。只使用原播放、定位与组件能力的包保持原有最低版本。升级 Rust 依赖时，需要补齐 `ViewBinding`、`ViewAction` 的穷举匹配。清单协议和 ABI 保持 2。

[播放相关字段与示例](PLUGIN_PLAYBACK.md)也要求清单接口 `0.1.3`。升级到 Rust 包 `0.3.0` 时，使用 SDK 构造器或在结构体字面量中显式补齐以下可选字段。未使用的新选项设为 `None`，空版本列表使用 `Vec::new()`。更新 `ViewNode`、`HostCommand` 等枚举的穷举匹配。旧清单不能借由直接发送 JSON 使用新能力。

| 类型 | Rust 新字段 |
| --- | --- |
| `SourceEntry` 和 `SourcePage` | 条目的 `playback_id`、`details` 与页面的 `revision` |
| `PlaylistEntry` | `details`、`variants` |
| `ResolvedMedia` | `details`、`playlist_index`、`default_start` |
| `HostCommand::OpenSourceEntry` | `start`。也可使用 `ui::playback::open_with_start` |

已发布的 Iris v0.0.60 只支持到 `0.1.2`。请用候选宿主检查新的示例包。保留旧清单的包须继续验证其声明的最低宿主、候选宿主和原地升级。

## 升级已有项目

1. 保留插件 ID、仓库和数据键。更新 SDK 和锁文件，按[清单定义](../crates/iris-api/src/v2/manifest.rs)移除废弃字段，重新编译 Wasm。纯主题也要声明接口版本。
2. 递增插件自身版本。测试登录、撤权、升级失败回滚和播放，分别用最低支持宿主与候选宿主运行 `iris --check-plugin-archive FILE`。
3. 发布版本化归档与 `SHA256SUMS`，同步[线上目录](https://github.com/iris-plugins/.github/blob/main/registry.json)的 `api_version` 和 `min_iris_version`。不要通过卸载重装处理更新。
4. 用 `python3 scripts/release/community_plugins.py /path/to/iris APP_VERSION` 复验全部发布包。此检查不执行第三方代码，不能代替账号、网络和播放验收。

## 变更接口前

- 界面、性能、播放器版本变化不改变插件 API。兼容的 SDK/API 变更递增补丁版本。清单声明所需最低 API，不能把新必需能力伪装成可选能力。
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

#### 预设布局写法示例（以 `0.1.1` 正交壳层为例；兼容 v0.0.43 时将 `api_version` 设为 `"0.0.3"`）

```json
{
  "api_version": "0.1.1",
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
