# Iris 插件接口 `0.0.1`、单插件单预设与 `iris-plugins` 组织迁移指南

本文档记录 Iris 插件接口（`PLUGIN_API_VERSION = "0.0.1"`）、三层版本解耦、单插件单预设（奇异化 Schema）及 `iris-plugins` 组织目录收口的完整迁移与发布规范。

---

## 1. Ready-to-Commit `iris-plugins/.github/main/registry.json`

以下 JSON 可直接提交至 `iris-plugins/.github` 仓库根目录的 `registry.json`（由新版本宿主默认地址 `https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json` 拉取）。各条目的 `kind`、`permissions_hint`、`github_spec`、`homepage` 与描述已按各插件真实 `plugin.json` 校对，且已补齐 `"api_version": "0.0.1"`：

> [!IMPORTANT]
> **向后兼容规则**：`iris-plugins/.github/main/registry.json` 可安全携带 `"api_version": "0.0.1"`（仅支持该字段的新版 Iris 会拉取此地址）；仓库内的 [`examples/registry.json`](../examples/registry.json) 则必须继续保持 `schema_version: 1` 且**不添加 `"api_version"`**，因为已发布的 Iris `<= v0.0.26` 在 `RegistryEntry` 上启用了 `#[serde(deny_unknown_fields)]`。

```json
{
  "schema_version": 1,
  "updated_at": "2026-12-10",
  "entries": [
    {
      "id": "community.bilibili",
      "name": "哔哩哔哩 (BiliSail)",
      "name_en": "Bilibili (BiliSail)",
      "summary": "面向 Iris 的哔哩哔哩 Wasm 插件：一体化三页侧栏（在看 / 发现 / 我的）、扫码/Cookie 登录、WBI 签名、DASH 分轨选流、CC/AI 字幕、章节与实时弹幕。",
      "summary_en": "Bilibili Wasm plugin: 3-tab sidebar, QR/Cookie sign-in, WBI signing, DASH streams, CC/AI subtitles, chapters, and live danmaku.",
      "kind": "source",
      "github_spec": "iris-plugins/iris-plugin-bilibili",
      "author": "Iris Community",
      "tags": ["bilibili", "video", "live", "danmaku"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-bilibili",
      "min_iris_version": "0.0.27",
      "api_version": "0.0.1",
      "permissions_hint": [
        "read_state",
        "media_source",
        "url_resolver",
        "media_enhance",
        "secrets",
        "notifications",
        "ui_sidebar",
        "ui_status",
        "ui_toolbar",
        "ui_overlay",
        "ui_modal",
        "net_http"
      ]
    },
    {
      "id": "hongguo.drama",
      "name": "红果短剧",
      "name_en": "Hongguo Drama",
      "summary": "红果短剧追剧插件：三页一体化侧栏（在看 / 发现 / 我的）一键选剧选集、扫码同步收藏与记录、竖屏/横屏切换、加密 MP4 边下边解与顶部定时弹幕。",
      "summary_en": "Hongguo short-drama Wasm plugin: 3-tab sidebar, QR sync, portrait/landscape layout, encrypted MP4 streaming, and top timed danmaku.",
      "kind": "source",
      "github_spec": "iris-plugins/iris-plugin-hongguo",
      "author": "Community",
      "tags": ["drama", "video", "danmaku", "streaming"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-hongguo",
      "min_iris_version": "0.0.27",
      "api_version": "0.0.1",
      "permissions_hint": [
        "net_http",
        "media_source",
        "read_state",
        "control_playback",
        "ui_theme",
        "ui_sidebar",
        "ui_modal",
        "ui_status",
        "ui_toolbar",
        "ui_overlay",
        "notifications"
      ]
    },
    {
      "id": "community.youtube",
      "name": "YouTube",
      "name_en": "YouTube",
      "summary": "YouTube Wasm 沙箱插件：InnerTube 与 Piped/Invidious 代理，4K60 AV1/VP9 音画分轨与直播、多语言字幕、章节、高能热力条与 SponsorBlock 跳过。",
      "summary_en": "YouTube Wasm plugin: InnerTube and Piped/Invidious backends, 4K60 AV1/VP9 & live streams, subtitles, chapters, and SponsorBlock.",
      "kind": "source",
      "github_spec": "iris-plugins/iris-plugin-youtube",
      "author": "Iris Community",
      "tags": ["youtube", "video", "live", "sponsorblock"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-youtube",
      "min_iris_version": "0.0.27",
      "api_version": "0.0.1",
      "permissions_hint": [
        "read_state",
        "media_source",
        "url_resolver",
        "media_enhance",
        "secrets",
        "notifications",
        "ui_sidebar",
        "ui_status",
        "ui_modal",
        "net_http"
      ]
    },
    {
      "id": "community.baidupan",
      "name": "百度网盘 (BaiduNetdisk)",
      "name_en": "Baidu Netdisk",
      "summary": "百度网盘 Wasm 沙箱插件：扫码/Cookie/OAuth 登录，全盘目录与分类浏览、原画直链与转码 HLS 切换、同目录外挂字幕自动挂载。",
      "summary_en": "Baidu Netdisk Wasm plugin: QR/Cookie/OAuth sign-in, full drive browsing, direct and HLS playback, and auto-mounted subtitles.",
      "kind": "source",
      "github_spec": "iris-plugins/iris-plugin-baidupan",
      "author": "Iris Community",
      "tags": ["baidupan", "cloud", "video", "photo"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-baidupan",
      "min_iris_version": "0.0.27",
      "api_version": "0.0.1",
      "permissions_hint": [
        "read_state",
        "media_source",
        "media_enhance",
        "secrets",
        "notifications",
        "ui_sidebar",
        "ui_status",
        "ui_modal",
        "net_http"
      ]
    },
    {
      "id": "community.slate",
      "name": "Slate 极简",
      "name_en": "Slate Minimal",
      "summary": "冷灰配色、直角控件的极简深色主题，建议搭配悬浮沉浸（Floating）布局。灵感来自 Zed 编辑器，非官方项目。",
      "summary_en": "Minimal dark theme with cool gray tones and sharp corners, paired with Floating chrome. Inspired by Zed; unofficial.",
      "kind": "theme",
      "github_spec": "iris-plugins/iris-plugin-slate",
      "author": "Iris Community",
      "tags": ["theme", "dark", "minimal", "floating"],
      "homepage": "https://github.com/iris-plugins/iris-plugin-slate",
      "min_iris_version": "0.0.27",
      "api_version": "0.0.1",
      "permissions_hint": ["ui_theme"]
    }
  ]
}
```

> 注：6 个 `example.*` 示例已从发现目录移除，仅作为本地 SDK 参考示例保留在 [`examples/plugins/`](../examples/plugins/README.md)。社区用户仍可通过「手动安装 → GitHub 仓库…」输入任意 `owner/repo` 或通过「本地安装包…」安装 `.irisplugin`。自 4.16 起内置发现目录也不再限定组织，见 [DECISIONS.md](DECISIONS.md)。

---

## 2. GitHub 组织迁移检查清单（`Alpenl/*` → `iris-plugins/*`）

- [ ] **迁移剩余社区插件仓库至 `iris-plugins` 组织**：
  - `Alpenl/iris-plugin-youtube` → `iris-plugins/iris-plugin-youtube`
  - `Alpenl/iris-plugin-baidupan` → `iris-plugins/iris-plugin-baidupan`
  - `Alpenl/iris-plugin-slate` → `iris-plugins/iris-plugin-slate`
- [ ] **归档旧 `Alpenl/iris-plugin-bilibili` 仓库**：`iris-plugins/iris-plugin-bilibili` 已独立存在并发布 `v0.1.0`，旧 `Alpenl/iris-plugin-bilibili` 应设为 Archived 并在 README 指向 `iris-plugins/iris-plugin-bilibili`。
- [ ] **更新 `iris-plugins/.github/profile/README.md`**：将表格中所有 `https://github.com/Alpenl/iris-plugin-*` 链接修正为 `https://github.com/iris-plugins/iris-plugin-*`，并补充 `iris-plugin-hongguo`（`hongguo.drama`）。
- [ ] **提交 `iris-plugins/.github/main/registry.json`**：使用本文第 1 节带 `"api_version": "0.0.1"` 的 JSON；各社区插件发布适配 API `0.0.1` 的新版 Release（上传 `<id>-v<version>.irisplugin` 与 `SHA256SUMS`）前，可将对应尚未适配条目的 `api_version` 暂时略去或待发布后再打开。
- [ ] **保持主仓库 `Alpenl/iris/main/examples/registry.json` 的旧版 v1 兼容性**：保留 `schema_version: 1` 且**不写 `"api_version"` 字段**，全部条目指向 `iris-plugins/*`（`community.bilibili`、`hongguo.drama`、`community.youtube`、`community.baidupan`、`community.slate`），确保已发布的 Iris `<= v0.0.26` 客户端仍可正常解析发现页并迁移到组织仓库。

---

## 3. 社区插件升级指南（API `0.0.1` 与单插件单预设）

### 3.1 清单声明 `"api_version": "0.0.1"`

1. 在 `plugin.json` 中显式声明 `"api_version": "0.0.1"`（纯声明式主题/预设包与 Wasm 插件均必填）：

```json
{
  "id": "vendor.demo",
  "name": "示例插件",
  "version": "0.1.0",
  "protocol": 2,
  "abi": 2,
  "api_version": "0.0.1",
  "entry": "plugin.wasm"
}
```

2. 宿主校验时机与兼容语义：
   - `Manifest::validate()` 仅校验 `api_version` 的语法格式（ASCII `major.minor.patch`，最长 32 字节），保证 `read_prior_manifest()` 仍可读取历史已安装插件用于界面展示与原地更新。
   - **安装、审核、加载与后台自动更新**阶段统一执行 `check_api_compatibility(PLUGIN_API_VERSION)`：缺失、格式非法或不兼容将明确报错（`ErrorCode::Unsupported`）；后台静默自动更新若发现上游新版本要求更高宿主接口，将保留本地已正常工作版本而不覆盖。
   - 运行期 `HostEvent::Init`（与 SDK `client::Init`）新增 `api_version: String` 字段，Guest 可直接读取当前宿主接口版本。

### 3.2 更新 `iris-plugin-sdk` / `iris-api` 依赖

将插件 `Cargo.toml` 中的依赖版本锁定到接口版本 `0.0.1`（不再跟随 Iris 主程序版本号）：

```toml
[package]
name = "my-iris-plugin"
version = "0.1.0"
edition = "2024"

[dependencies]
iris-plugin-sdk = { git = "https://github.com/Alpenl/iris", version = "0.0.1" }
```

### 3.3 从多预设迁移至单插件单预设（`PresetSpec` 奇异化）

API `0.0.1` 起，**每个插件最多声明或提供 1 个工作区预设**（规范预设 ID 统一为 `plugin:<plugin_id>`，与主题 ID `plugin:<plugin_id>` 完全对称）：

| 变更点 | 旧契约（`< 0.0.1`） | 新契约（`API 0.0.1`） |
|---|---|---|
| `plugin.json` 字段 | `"presets": [{ "id": "...", "name": "...", ... }]` | `"preset": { "name": "...", ... }`（去掉 `"id"`） |
| 数量上限常量 | `MAX_PLUGIN_PRESETS = 16` | 已移除（`Manifest.preset: Option<PresetSpec>`） |
| `PresetSpec` 结构体 | 含 `id: String` | 移除 `id`，保留 `name` / `description` / `icon` / `layout` / `playback` / `open_source_id` |
| 构造器（SDK） | `PresetBuilder::new(id, name)` | `PresetBuilder::new(name)` |
| 替换预设命令 | `HostCommand::SetPresets { presets: Vec<PresetSpec> }` / `set_presets(...)` | `HostCommand::SetPreset { preset: Option<Box<PresetSpec>> }` / `set_preset(Option<PresetSpec>)` |
| 启停预设命令 | `HostCommand::ActivatePreset { preset_id: Option<String> }` / `activate_preset(id)` | `HostCommand::ActivatePreset { active: bool }` / `activate_preset()` 与 `deactivate_preset()` |
| 生命周期事件 | `HostEvent::PresetActivated { preset_id }` / `PresetDeactivated { preset_id }` | 单元变体 `HostEvent::PresetActivated` / `HostEvent::PresetDeactivated` |
| 特性探测标记 | `init.has_feature("presets_v1")` | `init.has_feature("preset_v1")` |
| 规范预设 ID | `plugin:<plugin_id>:<preset_id>` | `plugin:<plugin_id>` |

> 开放键前向兼容：`decode_exact_with_open_keys` 已同步切换为 `&["theme", "preset"]`，`preset` 下未来视觉/布局扩展字段仍保持安全忽略与诊断提示。

#### 重点社区插件迁移示例

1. **`iris-plugins/iris-plugin-bilibili`（1 个预设 → 单预设对象）**：
   - 将 `plugin.json` 末尾的 `"presets": [ { "id": "bili-mode", "name": "B站模式", ... } ]` 改为单数对象，并删除 `"id": "bili-mode"`：
     ```json
     "api_version": "0.0.1",
     "preset": {
       "name": "B站模式",
       "description": "侧栏只显示哔哩哔哩面板，打开首页推荐，播完自动连播下一个",
       "icon": "video",
       "open_source_id": "recommend",
       "layout": {
         "directory_side": "right",
         "directory_width": 320.0,
         "directory_open": true,
         "sidebar_mode": "plugins",
         "exclusive_sidebar": true
       },
       "playback": {
         "on_eof": "next"
       }
     }
     ```

2. **`iris-plugins/iris-plugin-hongguo`（3 个预设收口为 1 个主预设 + 命令/侧栏切换）**：
   - 原 `plugin.json` 声明了 3 套预设（`binge-portrait`、`binge-landscape`、`binge-immerse`）。迁移至 API `0.0.1` 后，只保留 1 个主预设 `"preset"`（推荐以默认追剧形态 `红果追剧模式` 作为主预设，保留 `open_source_id: "hongguo"`、无边框暗夜极简主题与侧栏/连播布局）：
     ```json
     "api_version": "0.0.1",
     "preset": {
       "name": "红果追剧模式",
       "description": "无边框暗夜追剧布局，右侧常驻红果选剧面板并自动连播",
       "icon": "video",
       "open_source_id": "hongguo",
       "layout": {
         "theme": "self",
         "chrome_style": "auto",
         "fit_window_to_video": "on",
         "window_size": [800.0, 854.0],
         "directory_side": "right",
         "directory_width": 320.0,
         "directory_open": true,
         "sidebar_mode": "plugins",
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
     ```
   - 原本通过多预设切换的「竖屏 9:16 / 横屏 16:9 / 纯享沉浸置顶」改为完全使用 `hongguo.drama` 已声明的命令与控件：
     - `toggle_orientation`（切换竖屏/横屏比例与对应建议窗口行为）
     - `toggle_immerse`（发 `HostCommand::SetAlwaysOnTop` / 收起侧栏等沉浸置顶切换）
     - `exit_preset`（在用户交互回合发 `preset::deactivate_preset()` 退回 `"default"`）
     - 同时监听单元事件 `HostEvent::PresetActivated` / `HostEvent::PresetDeactivated`（不再解构 `preset_id`）及 `init.has_feature("preset_v1")`，并在 `commands` / 侧栏操作区保留方向与沉浸快捷按钮。

---

## 4. 三层版本解耦与版本号递增策略

### 4.1 三层独立版本归属

| 层级 | 包含成员 | 版本策略 | 随宿主发版递增？ |
|---|---|---|---|
| **Tier 1 · 宿主应用层** | `iris`、`iris-app`、`iris-plugin-host`、`iris-core`、`iris-base`、`iris-updater`、`iris-mpv`（7 个 crate） | 跟随根 `Cargo.toml` 的 `[workspace.package].version`（当前 `0.0.26`） | **是** |
| **Tier 2 · 插件协议与 SDK** | `iris-api`、`iris-plugin-sdk`、`crates/iris-plugin-sdk/tests/fixtures/rust`、`PLUGIN_API_VERSION`（`iris-api` 与 `scripts/iris-plugin.py` 同步） | 显式独立 `version = "0.0.1"`（禁止使用 `version.workspace = true`） | **否** |
| **Tier 3 · 官方与示例插件** | `iris-plugin-guides`、`iris-plugin-webdav`（`iris.guides` / `iris.webdav`）及 `examples/plugins/*` | 显式独立 `version = "0.1.0"` + `"api_version": "0.0.1"`（禁止使用 `version.workspace = true`） | **否** |

`scripts/build-official-plugins.py` 的 `root_cargo_closure()` 在构造确定性构建输入哈希时仅收集官方插件实际继承的 `[workspace.package]` 字段并**排除 `version`**。因此，宿主从 `0.0.26` 升级至 `0.0.27` 不会改动 `Resources/Plugins/` 中内嵌官方插件的 `source_sha256`，也不会触发无谓重编。

### 4.2 `PLUGIN_API_VERSION` 兼容规则与递增指南

`crates/iris-api/src/version.rs` 实现 `ApiVersion`、`ApiCompatibility` 与 `check_api_compatibility(plugin_api, host_api)`，遵循 Cargo SemVer `^P` 语义：

- **初期打磨期（`0.0.x`，如 `0.0.1 → 0.0.2`）**：要求**精确相等（`H == P`）**。凡发生破坏性协议/Schema 调整（如增删必填字段、改动事件/命令线格式）才递增 patch（`0.0.1 → 0.0.2`），宿主机与插件需同步匹配。
- **零主版本稳定期（`0.x.y`，`x >= 1`，如 `0.1.0 → 0.1.1 → 0.2.0`）**：
  - 仅追加向后兼容的新增可选字段/能力标识/事件时，递增 patch（`0.1.0 → 0.1.1`）：`H.major == 0 && H.minor == P.minor && H >= P`，旧插件无需重新编译即可在 `0.1.z` 宿主上继续运行。
  - 发生破坏性接口变更时，递增 minor（`0.1.x → 0.2.0`）。
- **正式稳定期（`>= 1.0.0`）**：遵循标准 SemVer，`H.major == P.major && H >= P` 兼容；仅破坏性变更才递增 `major`。
- **宿主日常发版（未改插件协议）**：只递增 `[workspace.package].version`，**保持 `PLUGIN_API_VERSION`、`iris-api`、`iris-plugin-sdk` 与官方插件版本完全不变**。
