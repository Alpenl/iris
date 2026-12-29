# 社区插件与主题目录规范（`registry.json`）

> **旧版目录规范。** 下文的收录 PR 和旧索引适用于原有目录。Iris Next 请查[作者自行发布与 Topic 发现](PLUGINS.md#社区发现与静态索引)。

Iris 在 **设置 → 插件 → 发现** 内提供只读的社区插件与主题目录（**Community Directory**），用于发现纯声明式主题皮肤包和基于 `iris-plugin-sdk` 的社区 Wasm 插件，同时保持零新增下载信任边界。

---

## 1. 安全与信任模型

1. **零新增信任边界与组织收口**：
   - `registry.json` 仅作为**只读发现索引**，绝不直接提供可执行二进制字节或跳过审核。
   - **收口在目录审核，不在仓库归属**：`github_spec` 可以指向任意 GitHub owner 的仓库，作者保留自己的仓库。能否进入目录由 `iris-plugins/.github` 仓库 `registry.json` 的 PR 审核决定，该仓库 CI 按本节规则校验条目。卡片显示 `github_spec`，`author` 只是自述署名，不作身份依据。
   - 用户点击目录条目的「安装…」后，宿主首先验证 `min_iris_version` 与 `api_version`（遵循 `check_api_compatibility(PLUGIN_API_VERSION)` 语义），随后 **100% 委托给既有 `install_plugin_from_github(&entry.github_spec)` 流程**：经可信 GitHub 域名白名单解析 `SHA256SUMS` / `latest.json`（回退 GitHub Releases API）、流式校验 `.irisplugin` 的 `SHA-256`、执行包前检与 Wasm 预编译，并弹出**宿主原生高对比度权限审核弹窗**，未经用户显式批准绝不执行任何 Guest 代码。
2. **传输与重定向约束**：
   - 复用现有 `PluginUpdaterHandle` 的 `ThreadRole::PluginUpdater` 后台线程（**零新增 OS 线程**）。
   - 仅允许 **HTTPS**（测试模式除外），且初始 URL 与**每一跳 HTTP 重定向**均须通过受信任域名白名单：`github.com`、`api.github.com`、`raw.githubusercontent.com`、`objects.githubusercontent.com`、`release-assets.githubusercontent.com`，拒绝包含 `userinfo` 凭据的 URL。
   - 响应体硬上限 **`512 KiB`**（`MAX_REGISTRY_BYTES`），单次请求超时 `20s`。
3. **严格有界 JSON 与文本净化校验**：
   - 通过 `iris_base::bounded_json::decode` 解析：拒绝超过 `512 KiB`、嵌套超深、重复 JSON 键或未知字段（`#[serde(deny_unknown_fields)]`）。
   - `schema_version` 必须为 `2`，`entries` 最多 `256` 条（`MAX_REGISTRY_ENTRIES`）。
   - 每条记录的 `id` 必须通过 `iris_api::is_valid_id`，全目录唯一，且**严禁以 `iris.` 开头**（保留给官方内嵌插件）。
   - 每条记录的 `github_spec` 必须通过 `GithubPluginSpec::parse_for` 校验。
   - `api_version` 为必填项，须为不超过 32 字节的合法 `major.minor.patch` 接口版本（`ApiVersion::parse`）。
   - 所有可读文本字段（`id`、`name`、`name_en`、`summary`、`summary_en`、`author`、`tags`、`updated_at`、`min_iris_version`、`api_version`）拒绝 ASCII 控制字符及 Unicode 双向控制符（`\u{061C}`、`\u{200E}..=\u{200F}`、`\u{202A}..=\u{202E}`、`\u{2066}..=\u{2069}`）。
   - `homepage` 若提供，必须为无凭据的 `https://` URL。

---

### 正式发布前检查

在宿主正式发布之前保持线上地址不变。仓库中的 `examples/registry.json` 必须是当前格式，且条目与线上完整清单一致，包括次序、版本、下载来源及可选依赖。目录有任何条目变更都需重新同步并审核快照。`scripts/release/community_plugins.py` 验证这个条件后，逐一下载真实发布包，检查摘要、宿主校验结果、接口和依赖声明。此检查只比较线上发布清单，客户端发现页仍严格只读格式 2。支持新格式的宿主正式发布后再合入目录改动，随后才能收录新发布的配套包。

## 2. Schema 定义（`schema_version = 2`）

默认拉取地址：`https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json`（完整可提交清单及接口契约见 [PLUGIN_API_0_0_1_MIGRATION.md](PLUGIN_API_0_0_1_MIGRATION.md)；仓库内 [examples/registry.json](../examples/registry.json) 保留已验收的目录快照，每个条目的 `api_version` 与实际发布包一致）。

| 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|
| `schema_version` | `u32` | 是 | 必须为 `2` |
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
| `github_spec` | `string` | 是 | 通过 `GithubPluginSpec::parse_for` 校验的 `owner/repo`、`#tag` 或 `github.com/.../releases/.../*.irisplugin` 链接 |
| `author` | `string` | 否 | 作者名，≤ 64B |
| `tags` | `string[]` | 否 | 最多 8 个，每个非空 ≤ 32B，自动去重 |
| `homepage` | `string` | 否 | 仅允许无凭据 `https://` 链接，≤ 512B |
| `min_iris_version` | `string` | 否 | 合法 SemVer（如 `"0.0.26"`）；宿主版本低于此值时禁止安装并提示升级 |
| `dependencies` | `array` | 否 | 与安装包声明一致，最多 8 项，仅用于展示。详见[可选依赖](PLUGIN_DEPENDENCIES.md) |
| `api_version` | `string` | 是（兼容性必填） | 合法 `major.minor.patch` 插件接口版本（例如 `"0.0.3"`，≤ 32B）；缺失或不兼容时禁止安装并提示升级插件或宿主 |
| `permissions_hint` | `Capability[]` | 否 | 仅作浏览期预览提示；实际授权仍以 `.irisplugin` 内 `plugin.json` 与宿主审核弹窗为准 |

### 示例片段（`iris-plugins/.github/main/registry.json`）

```json
{
  "schema_version": 2,
  "updated_at": "2026-12-13",
  "entries": [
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

---

## 3. 已安装插件权限审计总览

**设置 → 插件 → 权限** 子页提供 **权限审计总览（Capability Audit Summary）** 视图，按 5 个高敏感能力桶聚合当前所有已安装插件（读取 `Installed.grants` 与 `NetworkDeclaration.net_public`），点击任意插件标签即可进入其详情页：

1. **网络访问（Network）**：`net_http`、`net_ws`、`net_tcp` 或 `net_public = true`
2. **播放控制（Playback Control）**：`control_playback`
3. **标注写入（Annotations）**：`annotations`
4. **外观与主题（Theme & Style）**：`ui_theme`
5. **媒体数据源（Media Source）**：`media_source`
