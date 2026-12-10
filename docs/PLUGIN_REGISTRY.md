# 社区插件与主题目录规范（`registry.json`）

Iris 在 **设置 → 插件 → 发现** 内提供只读的社区插件与主题目录（**Community Directory**），用于发现纯声明式主题皮肤包和基于 `iris-plugin-sdk` 的社区 Wasm 插件，同时保持零新增下载信任边界。

---

## 1. 安全与信任模型

1. **零新增信任边界与组织收口**：
   - `registry.json` 仅作为**只读发现索引**，绝不直接提供可执行二进制字节或跳过审核。
   - **仅发现目录限 `iris-plugins` 组织**：内置目录（`PLUGIN_REGISTRY_ORG = "iris-plugins"`）仅展示 `github_spec` 归属 `iris-plugins` 组织的社区插件与主题；「手动安装 → GitHub 仓库…」(`owner/repo`) 与「本地安装包…」(`.irisplugin`) 仍保持无组织限制。
   - 用户点击目录条目的「安装…」后，宿主首先验证 `min_iris_version` 与 `api_version`（遵循 `check_api_compatibility(PLUGIN_API_VERSION)` 语义），随后 **100% 委托给既有 `install_plugin_from_github(&entry.github_spec)` 流程**：经可信 GitHub 域名白名单解析 `SHA256SUMS` / `latest.json`（回退 GitHub Releases API）、流式校验 `.irisplugin` 的 `SHA-256`、执行包前检与 Wasm 预编译，并弹出**宿主原生高对比度权限审核弹窗**，未经用户显式批准绝不执行任何 Guest 代码。
2. **传输与重定向约束**：
   - 复用现有 `PluginUpdaterHandle` 的 `ThreadRole::PluginUpdater` 后台线程（**零新增 OS 线程**）。
   - 仅允许 **HTTPS**（测试模式除外），且初始 URL 与**每一跳 HTTP 重定向**均须通过受信任域名白名单：`github.com`、`api.github.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`release-assets.githubusercontent.com`，拒绝包含 `userinfo` 凭据的 URL。
   - 响应体硬上限 **`512 KiB`**（`MAX_REGISTRY_BYTES`），单次请求超时 `20s`。
3. **严格有界 JSON 与文本净化校验**：
   - 通过 `iris_base::bounded_json::decode` 解析：拒绝超过 `512 KiB`、嵌套超深、重复 JSON 键或未知字段（`#[serde(deny_unknown_fields)]`）。
   - `schema_version` 必须为 `1`，`entries` 最多 `256` 条（`MAX_REGISTRY_ENTRIES`）。
   - 每条记录的 `id` 必须通过 `iris_api::is_valid_id`，全目录唯一，且**严禁以 `iris.` 开头**（保留给官方内嵌插件）。
   - 每条记录的 `github_spec` 必须通过 `GithubPluginSpec::parse_for` 校验，且 `spec.owner` 必须匹配 `iris-plugins`（大小写不敏感）；非组织条目会在 `parse_registry_json_for` 中记录告警并跳过，不会阻塞其余目录展示。
   - 若提供 `api_version`，须为不超过 32 字节的合法 `major.minor.patch` 接口版本（`ApiVersion::parse`）。
   - 所有可读文本字段（`id`、`name`、`name_en`、`summary`、`summary_en`、`author`、`tags`、`updated_at`、`min_iris_version`、`api_version`）拒绝 ASCII 控制字符及 Unicode 双向控制符（`\u{061C}`、`\u{200E}..=\u{200F}`、`\u{202A}..=\u{202E}`、`\u{2066}..=\u{2069}`）。
   - `homepage` 若提供，必须为无凭据的 `https://` URL。

---

## 2. Schema 定义（`schema_version = 1`）

默认拉取地址：`https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json`（完整可提交清单及迁移说明见 [PLUGIN_API_0_0_1_MIGRATION.md](PLUGIN_API_0_0_1_MIGRATION.md)；仓库内 [examples/registry.json](../examples/registry.json) 保留为兼容旧版 `<= v0.0.26` 客户端的同源 `schema_version = 1` 索引，条目同样限定 `iris-plugins/*` 但不写入 `api_version` 字段）。

| 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|
| `schema_version` | `u32` | 是 | 必须为 `1` |
| `updated_at` | `string` | 否 | 建议 `YYYY-MM-DD`，最长 64 字节 |
| `entries` | `RegistryEntry[]` | 是 | 最多 256 项 |

### `RegistryEntry` 字段

| 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|
| `id` | `string` | 是 | 合法插件 ID，全目录唯一，禁止 `iris.*`，≤ 64B |
| `name` | `string` | 是 | 默认中文显示名，非空，≤ 80B |
| `name_en` | `string` | 否 | 英文显示名，非空，≤ 80B |
| `summary` | `string` | 是 | 默认中文简介，非空，≤ 280B |
| `summary_en` | `string` | 否 | 英文简介，非空，≤ 280B |
| `kind` | `"theme" \| "source" \| "tool"` | 是 | 分类过滤徽标 |
| `github_spec` | `string` | 是 | 通过 `GithubPluginSpec::parse_for` 校验且 `owner` 为 `iris-plugins` 的 `owner/repo`、`#tag` 或 `github.com/.../releases/.../*.irisplugin` 链接 |
| `author` | `string` | 否 | 作者名，≤ 64B |
| `tags` | `string[]` | 否 | 最多 8 个，每个非空 ≤ 32B，自动去重 |
| `homepage` | `string` | 否 | 仅允许无凭据 `https://` 链接，≤ 512B |
| `min_iris_version` | `string` | 否 | 合法 SemVer（如 `"0.0.26"`）；宿主版本低于此值时禁止安装并提示升级 |
| `api_version` | `string` | 否 | 合法 `major.minor.patch` 插件接口版本（如 `"0.0.1"`，≤ 32B）；不兼容时禁止安装并提示升级插件或宿主（旧版 `examples/registry.json` 为兼容 `<= v0.0.26` `deny_unknown_fields` 省略此字段） |
| `permissions_hint` | `Capability[]` | 否 | 仅作浏览期预览提示；实际授权仍以 `.irisplugin` 内 `plugin.json` 与宿主审核弹窗为准 |

### 示例片段（`iris-plugins/.github/main/registry.json`）

```json
{
  "schema_version": 1,
  "updated_at": "2026-12-10",
  "entries": [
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
      "min_iris_version": "0.0.26",
      "api_version": "0.0.1",
      "permissions_hint": ["ui_theme"]
    }
  ]
}
```

---

## 3. 已安装插件权限审计总览

**设置 → 插件 → 权限** 子页提供 **权限审计总览（Capability Audit Summary）** 视图，按 5 个高敏感能力桶聚合当前所有已安装插件（读取 `Installed.grants` 与 `NetworkDeclaration.net_public`），点击任意插件标签即可进入其详情页：

1. **网络访问（Network）**：`net_http`、`net_ws`、`net_tcp` 或 `net_public = true`
2. **播放控制（Playback Control）**：`control_playback`
3. **标注写入（Annotations）**：`annotations`
4. **外观与主题（Theme & Style）**：`ui_theme`
5. **媒体数据源（Media Source）**：`media_source`

---

## 4. v0.0.8–v0.0.11 双平台 CI 与实机验收操作手册

由于 Linux 开发环境缺少 `libmpv` 与 macOS/Windows GPUI 渲染后端，推送前请按以下清单在 GitHub Actions 与实体机完成闭环验收：

### A. GitHub Actions CI（macOS 15 + Windows 2025，无硬件依赖）

```bash
# 1. 仓库策略、依赖图、模块环与线程登记门禁
python3 -B scripts/check-project.py

# 2. 代码格式与全工作区严格 Clippy（含 crates/iris GPUI 与 devtools）
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings

# 3. 全工作区单元测试（含 libmpv 链接、backup、store、registry、directory、i18n 双语门禁）
cargo test --locked --workspace

# 4. 官方插件确定性与 6 个示例插件打包及端到端契约回归
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
python3 -B scripts/build-example-plugins.py
python3 -B scripts/test-plugin-v2-examples.py --release
python3 -B scripts/test_iris_plugin_cli.py
```

### B. 实体机手工点验清单（macOS Apple Silicon/Intel + Windows 11）

- [ ] **外观、界面样式与主题 v2**：在 **设置 → 外观 → 主题与字体** 切换内置主题与已授权插件主题（如 `Daylight` / `example.daylight-studio`）、切换 `界面样式`（`跟随主题` / `标准停靠` / `悬浮沉浸` / `双行工作台`）并调整界面缩放与自定义字体（确认安全确认弹窗保持原生高对比度主题）；在 **设置 → 外观 → 布局与悬浮层** 调整侧栏方向/宽度、OSD 位置与自动隐藏延迟。
- [ ] **双语热切换与基础设置**：在 **设置 → 常规 → 基础设置** 切换「跟随系统 / 简体中文 / English」，验证主窗口、设置弹窗、右键菜单与 macOS 原生应用菜单实时联动，同时验证启动窗口状态、自动更新与系统文件关联。
- [ ] **专业音视频与字幕**：在 **设置 → 播放（视频播放 / 鼠标与手势 / 照片浏览）** 与 **设置 → 字幕与音频（字幕 / 音频）** 验证字幕自定义字体/描边/阴影/背景透明度、去隔行、声道混音、静态 `lavfi` 音频 EQ 预设、视频 EQ 一键方案，以及 HDR 视频在信息面板中的色域/峰值亮度摘要。
- [ ] **队列、播放列表与标记快跳**：导入/导出 `.m3u8` 播放列表、重启验证 `queue.json` 持久化、在命令面板（`⌘P` / `Ctrl+P`）搜索并跳转当前视频章节与 `TimeMarker`。
- [ ] **配置备份与历史清理**：在 **设置 → 常规 → 数据与备份** 导出便携配置备份 JSON（确认不包含 `screenshot_dir` / 凭据 / 历史），在干净数据目录一键还原；在损坏 `keymap.json` 时确认还原被 Fail-Closed 拦截且零写入；点击「清理失效」或「清除最近」并在侧栏「数据源 → 最近」确认逐条重置进度/移除条目且跳过离线 SMB/UNC 路径。
- [ ] **社区插件目录、详情页与权限审计**：在 **设置 → 插件 → 发现** 刷新社区目录、按分类与中英文关键词过滤并触发条目「安装…」确认弹出宿主原生 SHA-256 + 权限审核弹窗；在 **设置 → 插件 → 已安装** 点击插件行进入详情页检查更新与诊断抽屉；在 **设置 → 插件 → 权限** 查看权限审计总览并点击跳转插件详情页。
- [ ] **平台原生交互**：macOS 触控板捏合、媒体键、无边框顶缘悬停唤醒与 `⌘⌥⇧R` 逃生；Windows `WM_GESTURE` 捏合、文件关联默认应用设置与双屏 ICC 跟随。
- [ ] **后续硬件门控轨道（Track 2A / 2B）**：原生色彩管理照片管线（`MacPhotoSurface` / `WinPhotoSurface` 消费 `PhotoViewportTransform` 与 `PhotoPrefetchPlan`，由 `scripts/photo-harness.py` + `scripts/icc-report.py` 验收）与真 HDR/EDR 输出，待实机专项推进。
