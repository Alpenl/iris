# Google Drive 多账号云盘插件（`community.gdrive`）

`community.gdrive` 是基于 Iris Plugin Protocol v2 / ABI v2（`wasm32-unknown-unknown`，纯沙箱零 WASI）构建的 Google Drive REST API v3 多账号媒体数据源插件。它支持同时挂载并独立管理多达 **24 个** Google 账号（个人 Gmail 与 Google Workspace 账号可混用），涵盖 4 种 OAuth 2.0 / 令牌登录模式、四大虚拟目录与共享云端硬盘（团队盘）浏览、远端文件名搜索（`Ctrl+F`）、同目录外挂字幕自动挂载以及零 Wasm 内存拷贝的 `DirectHttp` 直连流式播放。

---

## 1. 核心特性总览

- **多账号并行挂载与完全隔离**：
  - 最多同时登录 **24 个** Google Drive 账号，每个账号在 Iris 侧栏「数据源（Sources）」中注册为独立条目（主标题显示自定义备注名或 Google 昵称，副标题显示邮箱，右侧带 `GDrive` 徽标）。
  - 各账号的 OAuth 客户端配置、系统凭据库密钥（`cred.<hex>`）、内存令牌缓存、默认起始目录与风险文件下载策略完全隔离；支持随时单独配置、重新认证或安全移除。
- **4 种 OAuth 2.0 与令牌登录方式**：
  1. **一键浏览器回环登录（`desktop_loopback`，推荐）**：调用 Iris 宿主原生一次性回环监听器（`127.0.0.1:<随机端口>/oauth/callback`）与 S256 PKCE，强制唤起 Google 账号选择器（`prompt=consent select_account`），即使浏览器已登录默认账号也能轻松点选添加第 2、第 3 个 Google 账号。
  2. **手动粘贴回调链接 / 授权码（`desktop_paste`）**：沙箱内独立生成 S256 PKCE，使用 `http://127.0.0.1` 回调地址，零本地监听端口依赖；非常适合远程环境、隔离浏览器或无默认浏览器场景，直接复制浏览器跳转后的完整地址栏 URL（即使页面显示“无法访问此网站”）粘贴即可完成换票。
  3. **设备验证码登录（`device_code`，RFC 8628）**：面向 Google Cloud「电视和输入受限设备」OAuth 客户端，支持手机扫码/输入设备码并通过 `ViewTimer` 自动轮询（受 Google 平台策略限制仅支持 `drive.file` 范围，详见第 2 节说明）。
  4. **直接导入令牌（`token_import`）**：支持粘贴 Refresh Token、直接导入 `rclone` / OAuth Playground 的完整 JSON 令牌块，或导入短期调试用 Access Token。
- **零等待虚拟目录总览与完整云盘覆盖**：
  - 内置本地秒开的虚拟总览根目录（`v:hub`），统一聚合 **我的云端硬盘（My Drive）**、**与我共享（Shared with me）**、**已加星标（Starred）** 与 **共享云端硬盘 / 团队盘（Shared Drives）**，并支持按账号自定义默认起始目录。
  - 自动解析云盘快捷方式（`.shortcut`，最多 2 跳防环），自动过滤 Google Docs / Sheets / Slides 等非二进制在线文档，并对文档与媒体混排文件夹内置稀疏空页自动续翻（单次最多跳过 3 页纯非媒体结果）。
- **远端搜索（`Ctrl+F` / `Cmd+F`）**：
  - 在团队盘内精确按该共享云端硬盘检索，在其他目录跨全部用户可见云盘空间远端检索，保持文件夹优先与自然排序（`folder,name_natural`）。
- **高吞吐直连流式播放、自动外挂字幕与同目录播放队列**：
  - 通过宿主 `DirectHttp` 回环中继流式读取 `files.get?alt=media`，支持任意 HTTP `Range` 拖拽定位、暂停后空闲连接断开自动按精确字节偏移续传，以及照片前 512 KiB EXIF/ICC 按需探测。
  - 打开视频时自动扫描所在父目录，精确匹配同名或带语言后缀的 `.srt` / `.vtt` / `.ass` / `.ssa` 外挂字幕（≤ 10 MiB），并将同目录下其余同类型媒体（≤ 64 项）自动组装为连续播放列表。

---

## 2. 准备工作：在 Google Cloud Console 创建 OAuth 2.0 凭据

为避免公共共享凭据触发 Google 全局速率限制（`403 rateLimitExceeded` / `userRateLimitExceeded`），强烈建议花 2 分钟在您自己的 Google Cloud 项目中创建专属 OAuth 客户端：

### 第一步：启用 Google Drive API

1. 打开 [Google Cloud Console](https://console.cloud.google.com/)，新建或选择一个现有项目。
2. 前往 **API 和服务 → 库（APIs & Services → Library）**，搜索 **`Google Drive API`** 并点击 **启用（Enable）**。

### 第二步：配置 OAuth 权限请求页面（Consent Screen）

1. 前往 **API 和服务 → OAuth 权限请求页面（OAuth consent screen / Google Auth Platform）**。
2. 用户类型（User Type）：
   - Google Workspace 组织内部自用可选择 **内部（Internal）**；
   - 普通个人 `@gmail.com` 账号请选择 **外部（External）**，填写应用名称（如 `Iris Player`）与联系邮箱。
3. **关于「测试中（Testing）」7 天令牌过期的关键提示**：
   - 若应用发布状态保持为 **测试中（Testing）**，您不仅需要在 **测试用户（Test users）** 列表中添加所有拟登录的 Google 账号邮箱，而且 Google 对测试模式应用签发的 Refresh Token **会在 7 天后强制失效（报错 `invalid_grant`）**。
   - **推荐做法**：在受众（Audience）页面点击 **发布应用（Publish App）** 切换至 **正式版（In production）**。对于仅供您本人使用的自建客户端，无需提交漫长的 Google 官方品牌审核；首次在浏览器登录时只需点击页面底部的 **高级（Advanced）→ 继续前往 …（不安全）**，即可获得长期有效、不会每 7 天过期的 Refresh Token。
4. 权限范围（Scopes）：按需添加只读权限 `https://www.googleapis.com/auth/drive.readonly`（若使用设备流则添加 `https://www.googleapis.com/auth/drive.file`）。

### 第三步：创建 OAuth 客户端 ID（请根据登录模式选择类型）

前往 **API 和服务 → 凭据（Credentials）→ 创建凭据 → OAuth 客户端 ID**：

#### 方案 A（强烈推荐）：应用类型选择「桌面应用（Desktop app）」

- **适用登录模式**：
  - 一键浏览器回环登录（`desktop_loopback`）
  - 手动粘贴回调链接 / 授权码（`desktop_paste`）
  - Refresh Token / `rclone` JSON 导入（`token_import`）
- **权限优势**：支持完整的只读云盘范围 `https://www.googleapis.com/auth/drive.readonly`，可完整浏览并播放您网盘、他人共享以及共享云端硬盘中的**全部既有视频、音频、图片与外挂字幕**。
- 创建完成后，复制弹出的 **客户端 ID（Client ID，形如 `123456-abc.apps.googleusercontent.com`）** 与 **客户端密钥（Client Secret，形如 `GOCSPX-...`）**。
  > 注：Google Cloud 的「桌面应用」客户端虽然属于公开安装类应用，但 Google 的 `/token` 接口即使在启用 PKCE 时也**强制要求一并提交该 `GOCSPX-...` 客户端密钥**；请在插件登录弹窗中同时填入 `Client ID` 与 `Client Secret`。

#### 方案 B（仅特定受限场景）：应用类型选择「电视和输入受限设备（TVs and Limited-Input devices）」

- **适用登录模式**：仅用于 **设备验证码登录（`device_code`）**。
- **重要限制（`drive.file` 权限范围说明）**：
  - Google 的设备授权端点（`POST https://oauth2.googleapis.com/device/code`）在平台层面**严格拒绝** `drive.readonly` 与 `drive` 全盘权限（请求该范围会直接返回 `400 invalid_scope`），**仅允许 `https://www.googleapis.com/auth/drive.file`**。
  - 在 `drive.file` 范围下，Google Drive API **仅允许访问由同一个 Client ID 上传创建或显式授权打开的文件，无法列出网盘中已有的普通上传媒体文件夹与视频**。
  - 因此：**如果您需要浏览和播放云盘里的既有媒体库，请务必创建「桌面应用（Desktop app）」客户端，并使用一键回环、手动粘贴回调或 Refresh Token / `rclone` 导入模式登录！**

---

## 3. 登录流程与多账号管理

### 打开添加与管理弹窗

| 入口 / 视图 | 命令 / 弹窗 ID | 说明 |
|---|---|---|
| **添加 Google Drive 账号…** | 命令 `add_account` → 弹窗 `gdrive.account` | 从侧栏「数据源」点击 `Google Drive` 旁的添加按钮，或从命令面板触发 |
| **管理 Google Drive 账号…** | 命令 `manage_accounts`（`settings_command_id`）→ 弹窗 `gdrive.manage` | 从「设置 → 插件 → 已安装 → Google Drive」点击「插件设置」，或从命令面板触发；集中查看已登录计数（`N / 24`）、授权模式徽标、单账号配置与移除入口 |

### 弹窗表单字段与四种登录方式说明

在 `gdrive.account` 弹窗顶部可统一设置以下账号级通用字段（对已登录账号打开配置时，默认选中 `settings_only` **仅修改显示名称与目录偏好（保留当前登录）**，无需重新走 OAuth 即可保存）：

- **操作 / OAuth 2.0 登录模式（`mode`）**：`desktop_loopback` / `desktop_paste` / `device_code` / `token_import`（编辑既有账号时额外提供 `settings_only`）。
- **显示名称 / 备注（`display_name`）**：可选自定义别名；留空自动采用 Google 账号名称（同一邮箱需挂载多个不同起始目录视图时，可填写不同备注名）。
- **默认起始目录（`default_root`）**：`hub`（全部位置导航页，推荐）、`mydrive`（我的云端硬盘）、`shared`（与我共享）、`starred`（已加星标）、`drives`（共享云端硬盘）。
- **允许下载被 Google 标记风险的文件（`acknowledge_abuse`）**：开启后在媒体下载流附加 `acknowledgeAbuse=true`。

#### 1. 桌面浏览器一键授权（`desktop_loopback`，Loopback PKCE · 默认推荐）

1. 将登录模式选为 **桌面浏览器一键授权 (Loopback PKCE · 推荐)**。
2. 填入桌面应用的 **OAuth Client ID（`client_id`）** 与 **Client Secret（`client_secret`）**，点击 **打开浏览器一键授权**。
3. 宿主会在本地随机端口（`127.0.0.1:<port>/oauth/callback`）启动受沙箱保护的一次性回调监听并拉起系统浏览器（弹窗内同步提供 **打开 Google 授权页** 链接、**复制授权链接** `copy_loopback_url` 与 **取消等待** `cancel_auth_flow` 按钮）。
4. 由于授权请求带有 `prompt=consent select_account`，浏览器会始终展示 Google 账号选择列表——点选目标 Google 账号并同意授权后，插件自动换取离线 `refresh_token`、读取账号身份并将新数据源挂载至侧栏。

#### 2. 手动粘贴回调链接 / 授权码（`desktop_paste`，PKCE 无监听）

1. 将登录模式切换为 **手动粘贴回调链接/授权码 (PKCE 无监听)**，填入桌面应用的 **OAuth Client ID（`client_id`）** 与 **Client Secret（`client_secret`）**，留空下方回调输入框并点击 **生成授权链接 / 验证登录**。
2. 点击弹窗生成的 **打开授权页** 链接（或点击 **复制授权链接** `copy_paste_url` 粘贴到远程机器 / 独立隐私浏览器窗口中打开；如需刷新挑战可点 **重新生成 PKCE 链接** `reset_paste_pkce`）。
3. 在浏览器完成账号选择与授权后，浏览器会重定向至 `http://127.0.0.1/?state=...&code=4%2F0A...`（此时浏览器提示“无法访问此网站 / `ERR_CONNECTION_REFUSED`”**属于完全正常的预期现象**，因为该模式不开启任何本地监听端口）。
4. 直接复制浏览器地址栏中的**完整 `http://127.0.0.1/...` URL**（也支持仅粘贴查询参数串或裸 `code` 值），粘贴回 **第 2 步：粘贴浏览器跳转后的回调 URL 或授权码 (`pasted_callback`)** 输入框并点击 **验证回调并登录**。

#### 3. TV / 受限输入设备验证码（`device_code`，Device Code）

1. 将登录模式切换为 **TV / 受限输入设备验证码 (Device Code)**，填入「电视和输入受限设备」类型的 **OAuth Client ID（`client_id`）** 与 **Client Secret（`client_secret`）**（**OAuth Scope `device_scope`** 默认填好 `https://www.googleapis.com/auth/drive.file`），点击 **获取设备验证码**。
2. 弹窗将展示 **`user_code` 设备验证码**、**复制设备验证码**（`copy_device_code`）、**打开 Google 设备验证页**（`https://www.google.com/device`）、有效期进度条，以及 **立即检查授权**（`poll_device_now`）与 **重置设备码**（`reset_device_flow`）按钮。
3. 在手机或任意电脑浏览器输入设备验证码并确认授权；保持 Iris 弹窗处于打开状态，内置 `ViewTimer`（`poll_device_token`，5 秒–60 秒，遇到 `slow_down` 自动增加间隔退避）会在授权通过后自动完成绑定。

#### 4. 直接导入令牌（`token_import`，Refresh / `rclone` JSON / Access Token）

- **Refresh Token 或 `rclone` JSON（`token_kind = refresh_token`，支持后台自动续期 · 推荐）**：
  - 填入签发该令牌的 **OAuth Client ID（`client_id`）** 与 **Client Secret（`client_secret`）**（若粘贴的 JSON 内已包含 `client_id` / `client_secret` 亦可自动提取）。
  - 在 **Refresh Token 或 `rclone` token JSON（`token_payload`）** 中粘贴纯 `refresh_token`（如 `1//0g...`），或直接粘贴 `rclone config` / OAuth Playground 导出的完整 JSON 字符串：
    ```json
    {"access_token":"ya29.a0...","token_type":"Bearer","refresh_token":"1//0g...","expiry":"2026-12-07T20:00:00Z"}
    ```
  - 点击 **验证并导入账号**，插件会立即请求 `/token` 刷新校验并读取账号邮箱与昵称。
- **临时 Access Token（`token_kind = access_token`，约 1 小时有效，无需 Client ID）**：
  - 将 **导入令牌类型（`token_kind`）** 切换为临时 Access Token，在 **`token_payload`** 中直接粘贴有效的 `ya29....` 访问令牌（支持自动剥离 `Bearer ` 前缀）或含 `access_token` 的 JSON。
  - 点击 **验证并导入账号**，经 `/drive/v3/about` 校验通过后即刻挂载。注意临时令牌过期后无法后台续期，浏览目录时会提示重新导入或切换 OAuth 登录。

### 多账号切换、配置、重新认证与安全移除

- **并存与切换**：每个已登录账号在侧栏「数据源」下独立列出，直接点击对应账号条目即可切换浏览不同 Google 账号的云盘内容，无需反复登出。
- **智能去重与原地重认证**：当您对某个现有账号重新发起登录，或在未指定不同自定义名称的情况下再次登录同一个 Google 账号（按 `permissionId` / 邮箱自动匹配）时，插件会原地更新该账号并采用两阶段版本化密钥轮换系统凭据，不会产生重复条目。
- **修改单账号配置（`Configure`）**：在侧栏数据源条目上点击齿轮配置按钮，或在 `manage_accounts` 管理弹窗中选择对应账号，可随时修改该账号的**显示名称**、**默认起始目录**、**`acknowledgeAbuse` 开关**，或重新执行 OAuth 认证。
- **安全移除账号（`Remove`）**：在侧栏数据源点击移除按钮，或在 `manage_accounts` 管理弹窗中移除指定账号。移除操作会同步清理所有窗口的编辑状态、更新持久化账号表，并立即从系统凭据库（macOS Keychain / Windows Credential Manager）彻底删除该账号的密钥，不影响其他任何已登录账号。
- **后台无感令牌续期**：
  - 目录浏览与搜索时，若 `access_token` 剩余有效期不足 **5 分钟**（300 秒）会自动单飞合并（Single-Flight）刷新；若遭遇上游 HTTP `401` 会自动清空旧缓存并透明重试一次。
  - 解析媒体播放地址（`SourceResolve`）前，若剩余有效期不足 **45 分钟**（2700 秒）会提前主动刷新，确保每次长视频 `DirectHttp` 播放会话都拥有近 1 小时的新鲜令牌。

---

## 4. 目录浏览、搜索、外挂字幕与播放技巧

### 虚拟目录层级与起始位置

每个 Google Drive 数据源默认提供零网络请求的虚拟总览根目录（`v:hub`），清晰划分四大区域：

| 虚拟目录 | 内部标识 | 内容说明 |
|---|---|---|
| **我的云端硬盘（My Drive）** | `v:mydrive` | 当前账号个人云端硬盘根目录（`'root' in parents`）及全部子目录 |
| **与我共享（Shared with me）** | `v:shared` | 其他用户分享给当前账号的文件夹、视频、音频与照片 |
| **已加星标（Starred）** | `v:starred` | 您在 Google Drive 中标星收藏的常用媒体或剧集目录 |
| **共享云端硬盘（Shared Drives）** | `v:drives` | 当前账号加入的所有 Google Workspace 共享云端硬盘（团队盘 `sd:<driveId>`）及子目录 |

> 提示：您可以在各账号的设置中将**默认起始目录**改为直接打开「我的云端硬盘」「与我共享」「已加星标」或「共享云端硬盘」；更改后顶部面包屑导航仍会保留虚拟总览入口，方便随时一键切回其他分区。

### 媒体识别、快捷方式与非媒体过滤

- **双层媒体分类**：优先按文件扩展名精确匹配 Iris 全量媒体格式（视频如 `mp4`/`mkv`/`mov`/`webm`/`avi`/`ts`/`m2ts`/`m4v`/`flv`/`wmv` 等；音频如 `mp3`/`flac`/`wav`/`m4a`/`aac`/`ogg`/`opus` 等；图片如 `jpg`/`png`/`webp`/`gif`/`heic`/`avif`/`tiff`/`bmp` 等），完美兼容被 Google Drive 标记为 `application/octet-stream` 或 `application/typescript`（`.ts`）的媒体文件；对于无扩展名文件则自动按 `video/*`、`audio/*`、`image/*` MIME 类型兜底识别。
- **快捷方式透明跳转**：云盘中的文件夹快捷方式会带「快捷方式」徽标直接进入目标目录，媒体文件快捷方式可直接点击播放（最多解析 2 跳快捷方式链路）。
- **纯净媒体视图**：Google 在线文档（Docs / Sheets / Slides / Forms 等）无法通过二进制流直接播放，会自动过滤隐藏；`.srt` / `.vtt` / `.ass` / `.ssa` 字幕文件在目录列表中自动隐藏并在播放同目录视频时作为外挂字幕自动挂载。

### 远端搜索（`Ctrl+F` / `Cmd+F`）

在浏览任意 Google Drive 账号时按下 **`Ctrl+F`**（macOS 为 **`Cmd+F`**）输入关键词即可触发远端文件名检索：

- 当位于某个**共享云端硬盘（`sd:<driveId>`）**及其子文件夹内时，搜索范围自动限定在该共享云端硬盘内（`corpora=drive`）。
- 当位于其他目录或虚拟总览页时，自动跨当前账号可见的**全部云盘空间**（`corpora=user` + `includeItemsFromAllDrives=true`，涵盖我的云端硬盘、与我共享及已加入的共享云端硬盘）统一检索。
- 清空搜索词后自动返回原浏览目录。

### 自动外挂字幕匹配与同目录连播队列

点击播放任意视频时，插件会在一次轻量级父目录元数据查询中同时完成**外挂字幕发现**与**同目录播放列表构建**：

- **外挂字幕匹配规则**：
  - 自动匹配同一父目录下大小 ≤ **10 MiB** 的 `.srt`、`.vtt`、`.ass`、`.ssa` 字幕文件（宿主会对字幕内容做 UTF-8 与格式安全校验，自动拦截内嵌危险段）。
  - 大小写不敏感匹配视频主文件名：支持**完全同名**（如 `Episode01.mkv` 匹配 `Episode01.ass`），也支持后接 `.`、`_`、`-` 或空格的**语言/版本后缀**（如 `[Fansub] Show - 01 [1080p].mkv` 匹配 `[Fansub] Show - 01 [1080p].zh-CN.ass`、`[Fansub] Show - 01 [1080p].简体.srt`、`[Fansub] Show - 01 [1080p]_en.vtt`）。
  - 含括弧、连字符与中日韩字符的番剧/影视命名均可精确匹配（不依赖易在特殊符号处断词的 Drive `name contains` 模糊分词）。
  - 第一条匹配字幕默认启用，其余匹配字幕可在播放器字幕菜单中随时切换。
- **同目录连续播放**：同一父目录下的同类型媒体条目（按自然顺序排列，有界窗口最多 64 项）会自动填入当前会话播放列表，可直接点击「下一集 / 上一集」连播。

### 风险标记文件下载（`acknowledgeAbuse`）与常见错误排查

| 现象 / 提示信息 | 原因说明与解决办法 |
|---|---|
| 提示文件被 Google 标记风险（`403 cannotDownloadAbusiveFile`） | 部分正常影视文件可能被 Google 自动扫描误判为潜在风险并阻断默认下载。若您确认该文件安全可信，可打开该账号的「配置」弹窗，勾选开启 **允许下载被标记风险的文件（`acknowledgeAbuse`）** 后保存重试（插件将在 `alt=media` 流地址上附加 `acknowledgeAbuse=true`）。 |
| 今日下载/播放配额已耗尽（`403 downloadQuotaExceeded`） | 单个热门共享文件触发了 Google Drive 的 24 小时流量配额限制；可等待配额重置，或先在网页端将该文件的副本存入自己的云端硬盘后从「我的云端硬盘」播放。 |
| API 请求过于频繁（`403 rateLimitExceeded` / `429`） | 触发了当前 OAuth 客户端或账号的短时 QPS 限制；请使用第 2 节自建的专属 Client ID，并稍候几秒再试。 |
| 授权已失效（`400 invalid_grant`） | Refresh Token 已过期（最常见原因是 Google Cloud OAuth 同意屏幕处于「测试中 Testing」状态满 7 天）或用户在 Google 账号安全设置中撤销了授权；在账号设置中重新登录即可恢复，并将 Google Cloud 应用发布为「正式版 In production」可避免 7 天周期性失效。 |
| 设备码模式登录后看不到网盘已有视频 | 「电视和输入受限设备」客户端受 Google 限制仅拥有 `drive.file` 权限；请改用「桌面应用（Desktop app）」客户端配合一键回环登录、手动粘贴回调或 Refresh Token 导入。 |

---

## 5. 沙箱安全与隐私设计

- **最小权限原则**：仅申请 `media_source`、`net_http`、`secrets`、`ui_modal`、`notifications` 五项能力，不请求任意本地文件系统或公网通配访问（`net_public: false`）。
- **静态 HTTPS 域名白名单**：仅允许端口 `443` 的 HTTPS 连接访问 Google 官方认证、API 与媒体分发域名（`accounts.google.com`、`oauth2.googleapis.com`、`www.googleapis.com`、`*.googleusercontent.com`、`drive.usercontent.google.com`、`www.google.com`）。当 `www.googleapis.com` 将媒体流 `302`/`307` 跨源重定向至 `*.googleusercontent.com` 或 `drive.usercontent.google.com` CDN 节点时，Iris 宿主网络层会**自动剥离 `Authorization` 与 `Cookie` 请求头**并仅保留 `Range` 等安全头，彻底杜绝 Bearer 令牌跨源泄露。
- **系统凭据库隔离与防损坏写回**：`client_secret`、`refresh_token` 等敏感数据仅存放于操作系统原生凭据库（macOS Keychain / Windows Credential Manager，带 2048 字节上限守卫与两阶段原子轮换）；非敏感账号配置在磁盘读取或解析异常时严格执行 **Fail-Closed**（拒绝静默回退为空列表覆盖原文件）。
- **全链路日志脱敏**：`access_token`、`refresh_token`、`client_secret`、`code_verifier`、`device_code`、`authorization` 均在 `plugin.json` 的 `sensitive_keys` 中显式登记，宿主诊断日志自动掩码脱敏。

---

## 6. 构建、打包、测试与安装

### 环境要求

- Rust 工具链 **`1.100.0`**（含 `wasm32-unknown-unknown` 编译目标，仓库根目录 `rust-toolchain.toml` 已锁定）
- Python **3.11+**（运行零第三方依赖打包工具 `scripts/iris-plugin.py`）

### 构建与打包 `.irisplugin`

在仓库根目录下执行（因 `plugins/google-drive` 为工作区成员，运行 `iris-plugin.py pack` 时可通过 `CARGO_TARGET_DIR` 指向工作区共享 `target` 目录）：

```bash
# 1. 确保已安装 wasm32-unknown-unknown 目标
rustup target add wasm32-unknown-unknown

# 2. 编译 Release Wasm 模块
cargo build --locked --release --target wasm32-unknown-unknown -p iris-community-gdrive

# 3. 打包生成确定性 .irisplugin 归档包与 SHA256SUMS
# macOS / Linux:
CARGO_TARGET_DIR="$PWD/target" python3 -B scripts/iris-plugin.py pack plugins/google-drive --no-build --out target/plugin-v2/google-drive
# Windows PowerShell:
$env:CARGO_TARGET_DIR = "$PWD\target"; python -B scripts/iris-plugin.py pack plugins/google-drive --no-build --out target/plugin-v2/google-drive
```

打包完成后将在 `target/plugin-v2/google-drive/` 下生成：
- `community.gdrive-v0.0.20.irisplugin`（也可在分发时额外复制或命名为 `community.gdrive.irisplugin`）
- `SHA256SUMS`（供 GitHub Releases 安装与自动更新校验 `SHA-256` 摘要）

### 运行单元测试与 Wasmtime 宿主端到端测试

```bash
# Windows 下若运行宿主集成测试，请确保 target/deps/mpv 位于 PATH 中以加载 mpv-2.dll：
# $env:PATH = "$PWD\target\deps\mpv;$env:PATH"

# 运行全部 MockHost 单元测试 + 真实 Wasmtime PluginHost / WindowSession 端到端集成测试
cargo test --locked -p iris-community-gdrive

# 单独运行真实 Wasm 二进制宿主端到端测试
cargo test --locked -p iris-community-gdrive --test host_wasm_e2e

# 严格 Clippy 静态检查
cargo clippy --locked -p iris-community-gdrive --all-targets -- -D warnings
```

### 在 Iris 中安装与热重载

1. **从本地 `.irisplugin` 安装**：
   打开 Iris **设置 → 插件 → 发现（Discover）**，在底部「手动安装」卡片点击 **本地安装包…**，选择构建好的 `community.gdrive-v0.0.20.irisplugin`（或 `community.gdrive.irisplugin`），在弹出的宿主权限审核窗口中确认权限与 Google 域名白名单后点击批准即可。
2. **从 GitHub Releases 安装与自动更新**：
   将 `community.gdrive-v<version>.irisplugin` 与 `SHA256SUMS` 作为 Release 资产发布至 GitHub 仓库后，用户可在 **设置 → 插件 → 发现 → GitHub 仓库…** 中输入 `owner/repo` 一键校验安装，并在后续版本更新时保留全部已登录 Google 账号凭据无感热更新。
3. **开发态目录侧载与热重载**（仅限 debug 构建或启用 `--features devtools` 的宿主）：
   ```bash
   python -B scripts/iris-plugin.py pack plugins/google-drive --out target/plugin-v2/google-drive --dev-dir target/plugin-v2/google-drive/dev
   python -B scripts/iris-plugin.py open target/plugin-v2/google-drive/dev
   # 修改代码重新 pack --dev-dir 后原地热重载（保留已登录账号状态与凭据）：
   python -B scripts/iris-plugin.py reload community.gdrive target/plugin-v2/google-drive/dev
   ```
