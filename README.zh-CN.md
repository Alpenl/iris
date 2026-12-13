# Iris

[English](README.md) · **简体中文**

Iris 是一款面向 macOS 和 Windows 的照片、视频和音频播放器。它用 Rust 和 [GPUI](https://www.gpui.rs) 构建界面，通过 [mpv](https://mpv.io) 播放媒体，由原生渲染层处理画面与色彩。内置的 WebDAV 插件可直接访问远程媒体，也可以安装其他插件来添加数据源、主题和画面叠层。

> Iris 仍处于早期开发阶段。最新发布版本和未发布的改动见[变更日志](CHANGELOG.md)。

写插件：[插件文档](https://iris-plugins.github.io/iris-website/plugins/overview/) · [插件模板](https://github.com/iris-plugins/iris-plugin-template) · [主题模板](https://github.com/iris-plugins/iris-theme-template)（都在 [`iris-plugins`](https://github.com/iris-plugins) 组织）

文档：[变更日志](CHANGELOG.md) · [架构](docs/ARCHITECTURE.md) · [插件开发指南](docs/PLUGINS.md) · [API 0.0.1 迁移指南](docs/PLUGIN_API_0_0_1_MIGRATION.md) · [社区插件目录规范](docs/PLUGIN_REGISTRY.md) · [Plugin V2 架构](docs/PLUGIN_V2_ARCHITECTURE.md) · [Plugin V2 决议](docs/PLUGIN_V2_DECISIONS.md) · [决策与路线图](docs/DECISIONS.md) · [决议讨论录](docs/DISCUSSIONS.md) · [测试与实测记录](docs/TESTING.md)

## 核心特性

- **视频、音频与远程流播放**：
  - libmpv 原生硬解（macOS VideoToolbox，Windows D3D11VA），支持软硬解切换、去隔行（自动 / 开启 / 关闭）、精确/大步跳转、精确时间跳转（`MM:SS` / `HH:MM:SS`）、逐帧步进（`,` / `.`）、A-B 循环、播完策略、本地与远程统一 `MediaUri` 续播记忆（支持单条最近记录删除/重置进度，以及跳过离线 SMB/UNC 共享盘的失效本地记录安全清理）。
  - 可拖动时间轴、网络流缓冲区间、直播模式、多清晰度和线路切换、MKV/MP4 章节与时间标记（`TimeMarker` 编辑、Markdown/FFmetadata 导出及命令面板 `⌘P` 直接搜索快跳）、连续音量条与 `0.25×–4.00×` 倍速。
  - **专业字幕与音视频处理**：字幕字体/描边/阴影/背景透明度与 ASS 覆盖策略、声道混音（自动 / 立体声 / 单声道）、静态安全 `lavfi` 音频 EQ 预设、5 套一键视频 EQ 方案、**媒体信息面板只读 HDR / 色域元数据摘要**、画面比例与铺满裁剪（`C`）、临时旋转（`R`）与镜像（`H`）、音频输出设备实时枚举与切换、截图保存（`⌘S` / `Ctrl+S`）、播放期防休眠，以及 macOS 控制中心和 Windows 系统媒体控件。
- **广色域照片浏览（本地 & 远程/网盘同享）**：
  - 滚轮 / macOS 触控板与 Windows `WM_GESTURE` 双指捏合围绕光标缩放、拖拽平移、`0` 适应窗口、`Space` 或双击切换 1:1、幻灯片定时自动轮播、底部内存缩略图条（`G`）。
  - 根据容器元数据识别内嵌 ICC、照片尺寸、HEIC 旋转与镜像、EXIF 拍摄参数（并内置 EXIF 8 方向仿射几何与 150 MiB 三槽预取规划底座）。远程照片先读 256 KiB，再通过 HTTP Range 按需补读后置元数据。每张最多 16 次请求、总计 5 MiB；服务器忽略 Range 时使用已读前缀。
- **侧栏与远程存储**
  - 按 `Tab` 展开侧栏。**播放列表**显示当前媒体和播放队列，**浏览**列出最近播放和位置，插件数据源也在这里。侧栏可拖动调宽、左右换边。全屏时将指针移到停靠侧边缘即可展开。
  - 可跨文件夹和远程源排队，支持导入和导出本地 `.m3u`、`.m3u8` 播放列表。各窗口独立播放，队列改动保存在共用的 `queue.json` 中，供下次启动时恢复。支持常驻位置书签和 SMB/UNC 共享目录快速扫描。
  - 队列文件和本地播放列表各支持最多 10,000 项、8 MiB。路径编码后也占用容量。队列超限或写入失败时，改动仍在当前窗口，原文件保留。请根据提示减少条目，或排除写入故障后在播放列表底部点击「重试」。确认警告消失后再退出。
  - **远程源与凭据**：HTTP(S) 流由宿主的会话转发器打开，凭据只发给授权源。内置 `iris.webdav` 支持多台 NAS、系统凭据库和外挂字幕，`⌘U` / `Ctrl+U` 可打开网络直链。
- **外观与备份**
  - 在 **设置 → 外观 → 主题与字体** 中，可将**标准**或**无边框**窗口与**贴底**、**悬浮胶囊**或**双行**控制栏自由组合。点工作区旁的按钮即可切换无边框。首页和侧栏停靠时会显示完整顶栏。单独观看时，指针移到上沿可唤出同一排按钮，拖动画面可移动窗口。收起停靠侧栏时，窗口按视频比例贴合一次。
  - 在 macOS 上，两种模式都可点击左上角红绿灯旁的蓝色按钮切换置顶。指针移入这组按钮时，四个图标一起显示。蓝色按钮出现深色内圈表示已置顶。
  - 支持浅色和暗色主题、自定义界面字体与等宽字体，以及经过校验的静态 SVG 图标包。界面大小可选**小、标准、大、特大**四档。
  - **完整双语界面（`简体中文` / `English`）**：支持自动识别系统语言或设置内实时热切换，覆盖主界面、设置中心与原生应用菜单。
  - 在 **设置 → 常规 → 数据与备份** 中，可通过文件或剪贴板导出、还原设置、快捷键、自定义预设和可选书签，大小上限为 2 MiB。备份不含凭据、插件密钥、观看历史、标注或播放队列。若有目标配置被锁定，Iris 会停止还原。
  - 还原 v0.0.11 的备份时，Iris 会另行确认是否只恢复兼容的设置、快捷键和已勾选的书签。旧预设和旧布局会跳过，现有自定义预设与原备份保留。取消不会写入配置。
- **工作区预设**
  - **设置 → 外观 → 工作区预设** 提供**默认工作区、沉浸观影、精听学习、小窗置顶**四套预设，也支持保存自定义预设。
  - 按 `Alt+W` 循环切换预设。选择「默认工作区」可恢复个人设置。
- **多方案可录制快捷键与鼠标映射系统**：
  - 内置 **Iris 默认 / mpv 经典 / PotPlayer 风格 / IINA 风格** 四套零冲突键位方案一键热切换，支持设置全局搜索、快捷键实时过滤、解绑清空、冲突一键覆盖/定位、JSON 导入导出以及完整鼠标按键与修饰键+滚轮动作映射；内置 `!TextInput` 打字安全防火墙，命令面板自动收录全部核心动作并支持中英文/拼音模糊搜索。
- **正交 Wasm 插件系统（`iris-api`，`protocol: 2`，接口版本 `0.0.1`）、`iris-plugins` 社区目录与开发工具链**：
  - 内置只读 **社区插件与主题目录（`registry.json`）** 默认从 [`iris-plugins`](https://github.com/iris-plugins) 组织索引（`iris-plugins/.github/main/registry.json`）拉取并展示组织内社区主题与插件，配合 **已装插件权限审计总览**；「手动安装 → GitHub 仓库…」(`owner/repo`) 与「本地安装包…」(`.irisplugin`) 仍保持无组织限制，安装 100% 路由至 **npm 风格 GitHub 插件安装与自动更新**（`SHA-256` 流式校验、`api_version` 兼容性检查与宿主原生权限审核弹窗，未扩权同源更新保留凭据且播放期暂存热更新）。
  - 支持每插件单一工作区预设（`Manifest.preset` / `SetPreset` / `preset_v1`）与三层版本解耦（宿主 crate 跟随 `0.0.x`，`iris-api`/`iris-plugin-sdk` 固定 `0.0.1`，官方及示例插件独立 `0.1.0`）；配备零依赖 `scripts/iris-plugin.py` 脚手架/打包/热重载 CLI、`iris-plugin-sdk` 高层构建器与 `MockHost`、插件诊断日志/配额抽屉，以及 7 个覆盖纯声明式主题与 Wasm SDK 的回归测试示例（写插件请从 `iris-plugins` 组织的模板开始）。详见 [插件开发指南](docs/PLUGINS.md)、[API 0.0.1 迁移指南](docs/PLUGIN_API_0_0_1_MIGRATION.md) 与 [社区目录规范](docs/PLUGIN_REGISTRY.md)。

## 默认快捷键（Iris 标准方案，可在设置中切换 mpv / PotPlayer 方案或自由录制）

| 按键 | 作用 |
|---|---|
| `⌘P` / `Ctrl+P`（或 `⌘⇧P`） | 打开命令面板（动作、预设、主题、数据源与插件命令） |
| `⌘O` / `Ctrl+O` | 打开本地文件或文件夹 |
| `⌘U` / `Ctrl+U` | 打开网络流… |
| `Alt+W` | 循环切换工作区预设 |
| `⌘F` / `Ctrl+F` | 搜索当前目录（插件源支持回车触发远程搜索） |
| `⌘R` / `Ctrl+R` | 刷新当前目录 / 远程源 |
| `⌘,` / `Ctrl+,` | 打开设置（常规、外观、播放、字幕与音频、快捷键、插件、关于） |
| `⌘⇧B` / `Ctrl+Shift+B` | 切换标准与无边框窗口 |
| `⌘` 或 `Ctrl` 搭配 `=`、`-`、`0` | 放大、缩小、重置界面大小 |
| `⌘⇧N` / `Ctrl+Shift+N` | 切换隐私模式 |
| `Tab` | 展开 / 收起侧栏（全屏时弹出 / 关闭） |
| `F` / 双击画面 | 切换全屏 |
| `T` | 窗口置顶开关 |
| `I` / `⌘I` | 媒体详情、解码统计与 EXIF 面板 |
| `S` | 收藏 / 取消收藏当前本地或远程媒体 |
| `Space` | 视频/音频：播放/暂停；照片：切换 1:1 原始尺寸 |
| `←` / `→`（`Shift+←/→`） | 视频精确跳转（6 倍大步跳转）；照片上一张 / 下一张 |
| `,` / `.` | 视频逐帧后退 / 逐帧前进 |
| `↑` / `↓` / `M` | 调节音量 / 静音 |
| `[` / `]` / `Backspace` | 倍速调节 / 恢复 `1.00×` |
| `V` / `J` / `Z` / `X` | 字幕显隐 / 切轨 / 时间偏移微调 |
| `Shift+,` / `Shift+.` | 跳到上一句 / 下一句字幕，保持原有暂停状态 |
| `A` / `C` / `R` / `H` | 切换音轨 / 画面比例 / 旋转 90° / 镜像翻转 |
| `G` | 照片底部内存缩略图条开关 |
| `⌘S` / `Ctrl+S` | 保存当前帧截图 |
| `⌘⌥⇧R` / `Ctrl+Alt+Shift+R` | 恢复默认外观（固定快捷键） |
| `Esc` | 依次关闭键位录制 / 弹窗 / 菜单 / 命令面板 / 设置 / 浮层 / 搜索，最后退出全屏 |

## 构建与验证

需要 Rust `1.100.0`（2024 edition）与 libmpv；运行 `scripts/` 下的检查脚本需要 Python 3.11 及以上。macOS 可用 `brew install mpv` 开发。Windows x64 MSVC 可设置 `MPV_LIB_DIR`，或将开发用 `mpv.lib` 放到 `target/deps/mpv/`，并将运行库所在目录加入 `PATH`。

```bash
cargo build --release                      # 本地开发构建（仅开发用，不得用 Homebrew libmpv 分发）
./target/release/iris test-media           # 打开测试素材
python3 scripts/check-project.py           # 架构边界、模块行数门禁、依赖白名单、图标与插件清单检查
cargo test --locked --workspace            # 全量单元与端到端集成测试
cargo clippy --locked --workspace --all-targets -- -D warnings
```

`iris --help` 显示用法，`iris --version` 显示版本。用 `iris -- -clip.mp4` 打开以 `-` 开头的路径。

## 个人数据与配置存储

开启隐私模式（`⌘⇧N` / `Ctrl+Shift+N`）后，Iris 隐藏最近播放，暂停记录历史和播放进度。退出时恢复原队列，丢弃临时的队列改动。当前媒体继续播放时仍不记录进度，直到在普通模式下再次打开媒体。

Iris 只读访问本地与远程媒体。配置、播放数据和日志保存在以下位置。

- **macOS**：`~/Library/Application Support/Iris/`（凭据存于 macOS Keychain，日志：`~/Library/Logs/Iris/iris.log`）
- **Windows**：`%APPDATA%\Iris\`（凭据存于 Windows Credential Manager，日志：`%LOCALAPPDATA%\Iris\iris.log`）

目录下包含：
- `settings.conf`：用户的个人日常基线偏好与当前激活预设 ID（Fail-Closed 保护）
- `presets.json`：用户保存的自定义工作区预设（Fail-Closed 保护）
- `keymap.json`：快捷键方案与自定义按键映射（Fail-Closed 保护）
- `locations.json`：常驻位置书签（Fail-Closed 保护）
- `queue.json`：持久化独立播放队列（Fail-Closed 保护）
- `annotations.json`：个人时间标记（`TimeMarker`）、评分与颜色标签
- `records.tsv` / `recent.tsv`：保存收藏、续播进度与最近打开记录。包含用户信息、查询或片段的 HTTP(S) 直链仅用于当前会话；具有稳定条目 ID 的插件媒体仍可收藏与续播。
- `plugin-v2-state/`：按安装身份保存非敏感配置；敏感凭据保存在系统凭据库。旧 `plugin_state/` 为官方迁移输入，成功前保留旧资料。
- `credential_index.json` 仅索引凭据的作用域和键名。密钥正文保存在系统凭据库。
- `plugins-v2/`：审核后的 Wasm 包与安装授权（支持 `IRIS_PLUGINS_V2` 开发覆盖）；`plugin-v2-temp/` 为有配额的临时产物。

## 代码结构

```text
crates/
│  # 宿主
├── iris/                  GPUI 桌面应用：界面、原生视频合成、平台集成
├── iris-app/              无头应用编排层（零 GPUI、不直接依赖 iris-mpv）：播放、目录、插件、工作台
│                          四个控制器，以及更新检查与多窗口路由
├── iris-plugin-host/      Wasm 插件宿主（Wasmtime）：插件生命周期、能力授权、有界网络与文件访问、
│                          流中继、媒体增强
├── iris-core/             无头内核（不依赖 GPUI）：播放器状态机、目录与播放队列、工作区预设、键位、
│                          照片解析与色彩匹配、凭据库、日志
├── iris-base/             并发与网络底座（rt / net）：受管线程与取消原语、HTTP(S) 客户端、
│                          系统 DNS、本地回环 HTTP 服务、WebSocket/TCP 双工帧
├── iris-mpv/              手写 libmpv FFI（client API、mpv_node、RenderHandle）
├── iris-updater/          客户端自动更新（只依赖 iris-base）：Ed25519 签名清单校验、
│                          流式 SHA-256 下载暂存与跨平台原地替换
│  # 插件接口与官方插件
├── iris-api/              宿主与插件共用的协议（protocol: 2 / ABI: 2 / 接口 0.0.1，仅依赖 serde，
│                          已发布 crates.io）
├── iris-plugin-sdk/       Wasm 插件（Guest 侧）开发 SDK（0.0.1，已发布 crates.io）
├── iris-plugin-webdav/    官方 WebDAV 数据源插件（iris.webdav，独立版本 0.1.0）
└── iris-plugin-guides/    官方构图辅助线插件（iris.guides，独立版本 0.1.0）
examples/
├── registry.json          兼容 <= v0.0.26 客户端的社区目录镜像（仅 iris-plugins/*，schema_version = 1）
└── plugins/               宿主回归测试夹具（写插件请用 iris-plugins 组织的模板）
    ├── slate-minimal/     纯声明式极简无边框 Theme v2 + 单工作区预设示例
    ├── daylight-studio/   纯声明式浅色 Theme v2 + 细线 SVG 图标包示例
    ├── nordic-glass/      纯声明式冰蓝暗色 Theme v2 + IINA 悬浮双行胶囊示例
    ├── pot-studio/        纯声明式高密度双行工作台 Theme v2 示例
    ├── cinema-ui/         纯声明式暗琥珀主题示例（不含 Wasm 代码）
    ├── watch-stats/       观影计时与富播放快照 Rust Wasm 插件示例
    └── virtual-audio/     虚拟音频流与 SDK 构建器 Rust Wasm 插件示例
docs/                      架构、决策与插件规范
scripts/                   项目检查与构建工具
```

依赖方向单向：`iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`。`iris-app` 另外依赖 `iris-updater`，后者只依赖 `iris-base`；`iris-mpv` 只由 `iris-core` 和 `iris` 的视频层使用。只有 `iris` 使用 GPUI，宿主侧 crate 都不依赖 Guest SDK；`scripts/check-project.py` 在 CI 中检查依赖图。模块级职责与完整规则见 [架构文档](docs/ARCHITECTURE.md)。

## 参与贡献

欢迎提 Issue 和 PR。先读 [参与贡献](CONTRIBUTING.md)：较大的改动先开 issue，提交时按模板填写。

## 许可

主程序按 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 双重许可，由使用者任选。分发时动态链接源码自建的 LGPL 媒体库；第三方许可全文、构建配置与锁定源码清单（`sources.lock.json`）内置于各安装包 `compliance/` 目录，对应源码包与安装包随同一个 GitHub Release 发布，完整可复现构建脚本随仓库发布。详见 [决策记录](docs/DECISIONS.md#5-许可路线-b)。
