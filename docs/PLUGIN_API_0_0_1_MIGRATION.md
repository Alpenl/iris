# Iris 插件接口 `0.0.3` 契约与升级指南

> [!NOTE]
> 文件名沿用旧路径，避免已发布的链接失效。现行接口是 `PLUGIN_API_VERSION = "0.0.3"`，随 Iris v0.0.43 发布。`0.0.x` 阶段要求精确匹配，用 `0.0.1` 或 `0.0.2` 构建的插件在 v0.0.43 上不能安装或运行，需要作者发布新版。决策背景见 [DECISIONS.md](DECISIONS.md) §4.17、§4.19 和 §4.20。

| Iris 版本 | 插件接口 |
|---|---|
| v0.0.43 | `0.0.3` |
| v0.0.41–v0.0.42 | `0.0.2` |
| v0.0.27–v0.0.39 | `0.0.1` |
| v0.0.26 及更早 | 无 `api_version` |

---

## 1. 社区发现目录 `registry.json` 规范（API `0.0.3`）

无论宿主默认拉取的外部目录还是仓库内的 [`examples/registry.json`](../examples/registry.json)，均采用 `schema_version: 1` 且**每条记录必须显式声明与当前 `PLUGIN_API_VERSION` 一致的 `"api_version": "0.0.3"`**。自 [DECISIONS.md](DECISIONS.md) §4.16 起，发现目录亦不再限制单一 GitHub 组织（任意有效 `owner/repo` 均可收录），同时继续允许用户通过「手动安装 → GitHub 仓库…」或「本地安装包…」安装 `.irisplugin`。

示例条目结构（节选，完整清单见 [`examples/registry.json`](../examples/registry.json)）：

```json
{
  "schema_version": 1,
  "updated_at": "2026-12-17",
  "entries": [
    {
      "id": "community.bilibili",
      "name": "哔哩哔哩 (BiliSail)",
      "name_en": "Bilibili (BiliSail)",
      "summary": "B站 Wasm 沙箱插件：扫码/Cookie 登录，推荐/热门/动态/收藏/番剧/历史/直播浏览、DASH 选流、CC 字幕与实时弹幕。",
      "summary_en": "Bilibili Wasm plugin: QR/Cookie sign-in, feeds, favorites, bangumi, history, live streams, DASH, subtitles, and danmaku.",
      "kind": "source",
      "github_spec": "iris-plugins/iris-plugin-bilibili",
      "author": "Iris Community",
      "tags": ["bilibili", "video", "live", "danmaku"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-bilibili",
      "min_iris_version": "0.0.43",
      "api_version": "0.0.3",
      "permissions_hint": ["media_source", "url_resolver", "media_enhance", "net_http", "secrets", "ui_sidebar", "ui_overlay"]
    },
    {
      "id": "community.slate",
      "name": "Slate 极简主题",
      "name_en": "Slate Minimal Theme",
      "summary": "纯声明式深石板配色主题、极简悬浮播控预设与统一几何 SVG 图标包，不执行 Guest 代码。",
      "summary_en": "Declarative dark slate visual theme, minimal floating player preset, and crisp geometric static SVG icon pack, zero Guest code.",
      "kind": "theme",
      "github_spec": "iris-plugins/iris-plugin-slate",
      "author": "Iris Community",
      "tags": ["theme", "preset", "minimal", "declarative"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-slate",
      "min_iris_version": "0.0.43",
      "api_version": "0.0.3",
      "permissions_hint": ["ui_theme"]
    }
  ]
}
```

> 注：11 个 `example.*` 示例仅作为本地 SDK 参考示例保留在 [`examples/plugins/`](../examples/plugins/README.md)，不进入社区发现目录。

---

## 2. 社区插件升级指南

从 `0.0.2` 升级先做 2.1 和 2.2，再按 2.3 检查预设取值，其余新能力按需采用。从 `0.0.1` 升级时，还要按 2.4 修改字段。

### 2.1 清单必填 `"api_version": "0.0.3"` 与严格 Schema 校验

在 `plugin.json` 中必须显式声明 `"api_version": "0.0.3"`（纯声明式主题/预设包与 Wasm 插件均必填）：

```json
{
  "id": "vendor.demo",
  "name": "示例插件",
  "version": "0.1.0",
  "protocol": 2,
  "abi": 2,
  "api_version": "0.0.3",
  "entry": "plugin.wasm"
}
```

校验语义：
- 所有清单与控制面消息均采用严格 `decode_exact`（`deny_unknown_fields`），不再保留开放未知键白名单；未知字段、退役字段或缺失/不匹配的 `api_version` 均直接拒绝。
- 在清单校验、安装、审核、加载与后台自动更新阶段统一执行 `check_api_compatibility(PLUGIN_API_VERSION)`；后台静默自动更新若发现上游新版本要求更高宿主接口，将保留本地已正常工作版本而不覆盖。
- 运行期 `HostEvent::Init`（与 SDK `client::Init`）携带 `api_version: String`，不再携带 `features` 列表。

### 2.2 更新 `iris-plugin-sdk` / `iris-api` 依赖

`iris-api` 与 `iris-plugin-sdk` `0.0.3` 已发布到 crates.io，直接按版本依赖：

```toml
[package]
name = "my-iris-plugin"
version = "0.1.0"
edition = "2024"

[dependencies]
iris-plugin-sdk = "0.0.3"
```

更新依赖后重新生成 `Cargo.lock`，递增插件自身版本，重新构建并发布 `.irisplugin`。社区目录条目的 `api_version` 和 `min_iris_version` 也要同步更新。

### 2.3 `0.0.2 → 0.0.3` 变更

| 变更点 | 说明 |
|---|---|
| 自定义工作台 | 新增 `workbench`，用 JSON 描述窗口布局，可以不带 Wasm |
| 包内翻译 | 新增 `locales` |
| 组件槽位 | 新增 `component_slots`，供工作台的 `slot` 使用 |
| 自动化规则 | 新增 `auto_rules`，需要 Wasm 入口和 `control_playback` |
| 字幕翻译 | 新增 `subtitle_transfer` 与权限 `subtitle_translate`，不能与原始网络权限同时申请 |
| 章节读取 | 新增窄权限 `read_chapters`，只读章节 |
| 预设取值 | 超出范围的数值直接拒绝，不再截断到边界 |
| 启动方式 | Wasm 插件按需加载，空闲 30 秒后释放实例。需要保留的数据应写入状态存储 |

字段与上限见[插件开发指南](PLUGINS.md)。

### 2.4 `0.0.1 → 0.0.2` 破坏性变更对照表

| 变更点 | 旧契约（`0.0.1`） | `0.0.2` 起 |
|---|---|---|
| 接口版本 | `"api_version": "0.0.1"`（可选读取旧清单） | 必填，全链路严格校验 |
| 入口导出宏 | `export_plugin!` 与 `export_typed_plugin!` 并存 | 仅保留 `iris_plugin_sdk::export_typed_plugin!` |
| 状态徽章命令 | `HostCommand::SetStatus` + `HostCommand::SetStatuses` | 仅保留 `HostCommand::SetStatuses { badges }` |
| 初始化特性位 | `Init.features` / `Init::has_feature` | 已移除；版本通过 `Init.api_version` 判断（保留 `HostEvent::Unknown` 前向安全兜底） |
| JSON 开放键解码 | `decode_exact_with_open_keys`（放行 `theme`/`preset` 未知键） | 已移除；全链路严格 `decode_exact` |
| 主题视觉与壳层字段 | `UiThemeSpec.{density, preferred_chrome_style}`、`ChromeStyle`（含 `DualRow`/`Minimal`） | 已移除；纯视觉留 `UiThemeSpec`，声明壳层用 `UiThemeSpec.shell` |
| 预设壳层布局字段 | `preset.layout.chrome_style`（`"auto"`/`"standard"`/`"floating"`/`"dual_row"`/`"minimal"`） | 正交双字段 `preset.layout.window_frame`（`"standard"` \| `"frameless"`）与 `preset.layout.dock_style`（`"standard"` \| `"floating"`） |
| 单插件单预设 | `Manifest.preset` / `HostCommand::SetPreset` / `HostCommand::ActivatePreset { active }` / `HostEvent::{PresetActivated, PresetDeactivated}` | 延续奇异化契约，规范 ID 固定为 `plugin:<plugin_id>` |
| 表单与数据源扩展（`0.0.2` 新增） | 无条件显隐/副操作/纯文本源错误 | 新增 7 类 `Widget` 的 `visible_when: Option<FieldCondition>`、`PluginModal.{secondary_actions, status}` 与 `HostEvent::ModalSubmit.action`、结构化 `HostCommand::SourceError { request_id, message, kind: SourceErrorKind, focus_field }` 以及 `Manifest.source_provider`（`SourceProviderSpec.short_name`） |

#### 预设布局写法示例（正交壳层）

```json
{
  "api_version": "0.0.3",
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

---

## 3. 三层版本解耦与版本号递增策略

### 3.1 三层独立版本归属

| 层级 | 包含成员 | 版本策略 | 随宿主发版递增？ |
|---|---|---|---|
| **Tier 1 · 宿主应用层** | `iris`、`iris-app`、`iris-plugin-host`、`iris-core`、`iris-base`、`iris-updater`、`iris-mpv`（7 个 crate） | 跟随根 `Cargo.toml` 的 `[workspace.package].version` | **是** |
| **Tier 2 · 插件协议与 SDK** | `iris-api`、`iris-plugin-sdk`、`crates/iris-plugin-sdk/tests/fixtures/rust`、`PLUGIN_API_VERSION`（`iris-api` 与 `scripts/iris-plugin.py` 同步） | 显式独立 `version = "0.0.3"`（禁止使用 `version.workspace = true`） | **否** |
| **Tier 3 · 官方与示例插件** | `iris-plugin-guides`、`iris-plugin-webdav`（`iris.guides` / `iris.webdav`）及 `examples/plugins/*` | 各自独立的版本（`iris.webdav` `0.1.1`，其余 `0.1.0`）+ `"api_version": "0.0.3"`（禁止使用 `version.workspace = true`） | **否** |

`scripts/build-official-plugins.py` 的 `root_cargo_closure()` 在构造确定性构建输入哈希时仅收集官方插件实际继承的 `[workspace.package]` 字段并**排除 `version`**。因此，宿主仅更新应用版本号而未改动协议或官方插件源码时，不会触发 `Resources/Plugins/` 的 `source_sha256` 漂移与无谓重编。

### 3.2 `PLUGIN_API_VERSION` 兼容规则与递增指南

`crates/iris-api/src/version.rs` 实现 `ApiVersion`、`ApiCompatibility` 与 `check_api_compatibility(plugin_api, host_api)`，遵循 Cargo SemVer `^P` 语义：

- **初期打磨期（`0.0.x`，如 `0.0.2 → 0.0.3`）**：要求**精确相等（`H == P`）**。凡发生协议/Schema 调整（如增删字段、改动事件/命令线格式）直接递增 patch（`0.0.2 → 0.0.3`）并同步重建官方插件与示例清单，宿主机与插件严格匹配，不做旧协议内部垫片。
- **零主版本稳定期（`0.x.y`，`x >= 1`，如 `0.1.0 → 0.1.1 → 0.2.0`）**：
  - 仅追加向后兼容的新增可选字段或事件时，递增 patch（`0.1.0 → 0.1.1`）：`H.major == 0 && H.minor == P.minor && H >= P`。
  - 发生破坏性接口变更时，递增 minor（`0.1.x → 0.2.0`）。
- **正式稳定期（`>= 1.0.0`）**：遵循标准 SemVer，`H.major == P.major && H >= P` 兼容；仅破坏性变更才递增 `major`。
- **宿主日常发版（未改插件协议）**：只递增 `[workspace.package].version`，**保持 `PLUGIN_API_VERSION`、`iris-api`、`iris-plugin-sdk` 与官方插件版本完全不变**。
