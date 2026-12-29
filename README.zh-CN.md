<div align="center">

<img src="Resources/AppIcon.svg" width="96" alt="Iris 图标">

# Iris

**基于 mpv 的照片、视频和音频播放器，支持 macOS 和 Windows。**

[![最新版本](https://img.shields.io/github/v/release/Alpenl/iris?color=ff5b1f&label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/Alpenl/iris/releases/latest)
[![Checks](https://github.com/Alpenl/iris/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/Alpenl/iris/actions/workflows/check.yml)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#许可)

[下载](#下载) · [使用文档](https://iris-plugins.github.io/iris-website/guide/getting-started/) · [每个版本加了什么](https://iris-plugins.github.io/iris-website/guide/whats-new/) · [插件](https://iris-plugins.github.io/iris-website/guide/featured-plugins/) · [社区](https://iris-plugins.github.io/iris-website/community/)

[English](README.md) · **简体中文**

</div>

> **此分支用于 Iris Next 重写。** 本文介绍 [Iris 0.0.67](https://github.com/Alpenl/iris/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97) 的 macOS 与 Windows 版。下载链接指向最新发行版，版本可能不同。Windows、macOS、Linux 桌面重写版的目标和进度请看[工程文档](docs/README.md)、[任务清单](docs/TASKS.md)和[验收表](docs/ACCEPTANCE.md)。

![Iris 正在播放视频，侧栏显示播放列表](docs/images/player-zh.webp)

Iris 可以播放视频和音频，也可以看照片。[libmpv](https://mpv.io) 负责音视频播放以及不支持静态照片的回退解码，界面用 Rust 和 [GPUI](https://www.gpui.rs) 编写，画面在单独的原生图层里显示。远程来源、主题和画面叠层由 WebAssembly 沙箱里的插件提供。

> [!NOTE]
> Iris 还在早期开发阶段，版本之间可能有较大改动。

## 下载

| 平台 | 在[最新发布](https://github.com/Alpenl/iris/releases/latest)里下载 |
|---|---|
| macOS Apple 芯片 | `Iris-<版本>-macos-arm64.dmg` |
| macOS Intel | `Iris-<版本>-macos-x86_64.dmg` |
| Windows x86_64 | `Iris-<版本>-windows-x86_64-setup.exe`，或者免安装的 `.zip` |

第一次打开时系统可能会提示风险，处理方法见[安装 Iris](https://iris-plugins.github.io/iris-website/guide/install/#首次打开)。之后 Iris 可以自动更新。暂不支持 Linux。

macOS 版的签名方式见发行说明。首次升级到使用固定自签证书的版本时，钥匙串可能再次请求授权。确认请求来自可信的 Iris 后，可选择**始终允许**。后续使用同一证书签名的更新通常可沿用授权。这些自签版本未经 Apple 公证。

## 界面

<table>
<tr>
<td width="50%" valign="top"><img src="docs/images/floating-zh.webp" alt="无边框窗口和悬浮控制栏"><br><b>无边框窗口和悬浮控制栏。</b>点工作区旁的按钮即可切换无边框。单独观看时，指针移到上沿可唤出同一排按钮。</td>
<td width="50%" valign="top"><img src="docs/images/photos-zh.webp" alt="照片、缩略图条和拍摄信息"><br><b>看照片。</b>识别内嵌色彩配置，显示拍摄信息和缩略图条，围绕指针缩放。</td>
</tr>
<tr>
<td valign="top"><img src="docs/images/light-zh.webp" alt="日光主题下浏览文件夹"><br><b>带缩略图的浏览。</b>文件夹、书签和 WebDAV 都在侧栏里，图中是浅色主题。</td>
<td valign="top"><img src="docs/images/palette-zh.webp" alt="命令面板"><br><b>命令面板。</b>动作、最近播放、预设和主题，搜一下就能用。</td>
</tr>
</table>

## 功能

- **[播放](https://iris-plugins.github.io/iris-website/guide/playback/)**：硬件解码，不支持时自动改用软件解码；章节、A-B 循环、逐帧、0.25×–4× 倍速、续播、画面调整、截图并复制到剪贴板、多窗口播放、在指定显示器上全屏（Windows），以及系统媒体键。
- **[字幕与音频](https://iris-plugins.github.io/iris-website/guide/subtitles-audio/)**：双字幕、字幕样式、按句跳转、延迟调整、音效预设和输出设备切换。
- **[照片](https://iris-plugins.github.io/iris-website/guide/photos/)**：从图库总览到并排比较，按标记筛选并复制原图，也能循环看动图。远程照片只读取需要的部分。
- **[播放列表与浏览](https://iris-plugins.github.io/iris-website/guide/sidebar/)**：跨文件夹和远程来源的队列、M3U 导入导出、收藏、书签，内置 WebDAV 可以直接连 NAS。
- **[系统视频缩略图](docs/SYSTEM-THUMBNAILS.md)** 默认关闭。在「设置 → 常规 → 基础设置」中为访达或 Windows 资源管理器开启，无需更改默认播放器。Windows 需使用安装版。
- **[外观与预设](https://iris-plugins.github.io/iris-website/guide/appearance/)**：六套内置主题、四档界面大小、工作区预设，以及 [Iris、mpv、PotPlayer、IINA](https://iris-plugins.github.io/iris-website/guide/shortcuts/) 四套快捷键。
- **[插件](https://iris-plugins.github.io/iris-website/guide/plugins/)**：从目录或公开 GitHub 仓库手动安装时，先由你确认所需权限。[随附插件](#写插件和主题)首次安装时的授权方式另有说明。
- **[隐私](https://iris-plugins.github.io/iris-website/guide/privacy/)**：不改动你的媒体文件。隐私模式不记录历史，密码存在系统凭据库，设置可以备份成文件。

界面支持简体中文和英文。

## 账号与诊断

播放和安装公开插件都无需登录。在「设置 → 常规 → 账号与诊断」中，可以通过系统浏览器登录 Google 或 GitHub，并主动绑定另一个账号。使用 GitHub 时，选择允许 Iris 读取的个人或所属组织的私有仓库，即可[安装自己的插件](docs/PLUGINS.md#1-安装github-分发与自动更新)。

配置了在线服务的构建默认开启遥测。可在同一页关闭全部遥测，或只关闭错误上报。隐私模式和安全模式会暂停上报。

- 使用统计按随机安装标识去重，包含应用版本、系统和处理器架构，不关联登录账号。首次上报至少等 60 秒，统计保留 30 天。
- 错误摘要只含预定义的错误类型、代码和次数。排查具体问题时可手动发送本次运行最近 32 条脱敏错误记录，将报告编号提供给维护者。报告保留 7 天。两种方式均不上传日志原文、媒体路径、播放地址或凭据。

未配置服务地址的构建保留本地功能，不会发起登录或遥测请求。Go 服务端在独立私有仓库维护，运行[桌面端测试](docs/TESTING.md#账号私有插件与遥测)无需访问该仓库。

## 开始使用

把文件或文件夹拖进窗口，或者按 `⌘O` / `Ctrl+O`。先记住这几个键就够用：

| 按键 | 作用 |
|---|---|
| `Space` | 播放或暂停音视频、动图。静态图下一张，轮播时停止轮播 |
| `Alt+I` | 图片切换 1:1 原始尺寸（mpv 键位为 `1`） |
| `Alt+Shift+1/2/3/4` | 普通视频窗口按 0.5×、1×、1.5×、2× 显示，`Alt+Shift+0` 适应屏幕 |
| `←` `→` | 视频快退、快进，看照片时只在照片之间翻页 |
| `Page Up` `Page Down` | 上一个、下一个媒体，包含视频 |
| `0` | 让照片适应窗口 |
| `1`–`5` / `X` | 给照片评星 / 清除评分。缩略图条会显示星级和色标。 |
| `G` / `P` / `I` | 分别开关缩略图条、幻灯片、照片详情 |
| `Shift+G` | 打开当前筛选结果的图库。按 Enter 或双击看大图，按 Esc 回到原位置。 |
| `Shift+X` | 标记或取消淘汰，保留原文件 |
| `Shift+P` | 开关幻灯片随机播放 |
| `C` / `Esc` | 并排比较两张本地照片 / 返回单图 |
| 按住 `Z` / 按 `K` | 临时切换显示比例 / 翻页时保持缩放和位置 |
| `⌘Z` / `Ctrl+Z` | 撤销评分、色标或淘汰标记。加按 Shift 重做。 |
| `Tab` | 侧栏 |
| `F` | 全屏 |
| `⌘P` / `Ctrl+P` | 命令面板 |
| `⌘,` / `Ctrl+,` | 设置 |

将媒体文件拖到「播放列表」标签或列表空白处可追加到手动队列，拖到队列某一行可插在该行前面。也可以从「浏览」拖到「播放列表」标签。队列内播放项保留序号并原地高亮，来源的自动续播项单独显示。

视频窗口倍率按屏幕物理像素计算，受工作区和最小窗口尺寸限制。「窗口贴合视频」生效时，`-` 和 `=` 连同窗口一起缩放。按 `I` 可复制面板中的媒体详情，或点「保存详情」导出 UTF-8 格式的 `.txt` 文件。隐私模式下隐藏这两个入口。

使用 mpv 经典方案时，Mac 用 `⌘1`–`⌘5` 评分，Windows 用 `Ctrl+1`–`Ctrl+5`。单按 `1` 仍切换原尺寸。标记保存在个人配置里，原图保持不变。隐私模式会隐藏标记，停用标记编辑、复制照片和批量导出。

按 `I` 打开照片详情，可以按星级、色标筛选，隐藏已淘汰的照片，或开启「评分后自动下一张」。在侧栏选择「拍摄时间」可以给本地目录排序，缺失时间的文件始终排在末尾，播放队列顺序保持不变。

右键点本地照片，选「复制图片」可粘贴到其他应用，选「复制文件」可粘贴到文件夹。「复制筛选结果到文件夹…」会复制当前结果里的原文件。没有筛选时，范围是列表里的所有本地照片。遇到同名文件，Iris 会为副本另取名字，保留已有文件。

并排比较时，左图固定，方向键切换右图。缩放和平移两边联动，评分和色标只改右图。请在非隐私模式下选择同一文件夹中受支持的两张本地照片。

点缩放百分比选择「适应宽度」，再用滚轮阅读长图。「更多」菜单可把透明区域背景切换为深色、浅色或棋盘格。本地 GIF、APNG 和动态 WebP 会自动循环。遇到坏图时，画面可能保留上一张，方向键从出错的位置继续翻页。

受支持的本地照片默认启用原生照片管线，会先显示预览，放大时再补充细节；不支持的格式、尺寸或色彩配置会自动回退到 mpv。退出比较后可为支持的原生图片截图。本地 DNG、CR2、NEF、ARW 和 JPEG XL 的预览能力取决于可用的解码器，内嵌预览的细节可能少于原图。

完整列表见[快捷键与鼠标](https://iris-plugins.github.io/iris-website/guide/shortcuts/)，更多用法从[快速上手](https://iris-plugins.github.io/iris-website/guide/getting-started/)开始。也可以在命令行里打开文件：`iris [路径]`；路径以 `-` 开头时用 `iris -- -clip.mp4`。

## 写插件和主题

主题是一个 JSON 文件。Rust 插件在 [Wasmtime](https://wasmtime.dev) 沙箱里运行。

首次安装随附的构图辅助线（`iris.guides`）和 WebDAV（`iris.webdav`）插件时，Iris 会自动授予各自清单声明的全部权限。更新时如有新增权限，须经你确认。

- [做一个主题](https://iris-plugins.github.io/iris-website/plugins/theme-quickstart/) · [主题模板](https://github.com/iris-plugins/iris-theme-template)
- [写一个 Rust 插件](https://iris-plugins.github.io/iris-website/plugins/rust-quickstart/) · [插件模板](https://github.com/iris-plugins/iris-plugin-template)
- [收录到社区目录](https://iris-plugins.github.io/iris-website/plugins/publish/)

[目录样例](examples/registry.json)收录了 [iris-plugins](https://github.com/iris-plugins) 组织和独立作者的仓库，例如 [leesing/iris-theme-aurora-glass](https://github.com/leesing/iris-theme-aurora-glass)。每项的 `github_spec` 标明了来源仓库。

## 求助与参与

- 提问和想法：[Discussions](https://github.com/Alpenl/iris/discussions)
- 遇到问题：先看[故障排查](https://iris-plugins.github.io/iris-website/guide/troubleshooting/)，再[提交 issue](https://github.com/Alpenl/iris/issues/new/choose)
- 安全漏洞：请私下报告，见 [SECURITY.md](SECURITY.md)
- 写代码、改文档、帮忙测试：先读[参与贡献](CONTRIBUTING.md)和[行为准则](CODE_OF_CONDUCT.md)

## 从源码构建

需要 Rust **1.100.0**（`rustup` 会自动安装指定版本）和 libmpv：

- **macOS**：`brew install mpv`
- **Windows（x64 MSVC）**：设置 `MPV_LIB_DIR`，或把开发用的 `mpv.lib` 放到 `target/deps/mpv/`，并把 mpv DLL 所在目录加入 `PATH`。

```bash
cargo build --release
```

```bash
./target/release/iris path/to/media
```

> [!NOTE]
> 链接 Homebrew libmpv 的构建只能在本地开发使用，不能再分发。发布版链接从源码构建的 LGPL 媒体库，见 [`release-build.yml`](.github/workflows/release-build.yml) 和[许可决策](docs/DECISIONS.md#5-许可路线-b)。

<details>
<summary>代码结构</summary>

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
├── iris-api/              宿主与插件共用的协议类型（包版本 0.0.9，protocol 2 / ABI 2，仅依赖 serde）
├── iris-plugin-sdk/       Wasm 插件开发 SDK（包版本 0.0.9）
├── iris-plugin-webdav/    官方 WebDAV 数据源插件（iris.webdav）
└── iris-plugin-guides/    官方构图辅助线插件（iris.guides）
examples/
├── registry.json          社区目录样例（schema_version = 2，各条目声明 api_version = 0.0.3 / 0.0.9）
└── plugins/               宿主回归测试夹具（写插件请用 iris-plugins 组织的模板）
    ├── slate-minimal/     纯声明式极简无边框 Theme v2 + 单工作区预设示例
    ├── daylight-studio/   纯声明式浅色 Theme v2 + 细线 SVG 图标包示例
    ├── nordic-glass/      纯声明式冰蓝暗色 Theme v2 + 圆润 SVG 图标包示例
    ├── pot-studio/        纯声明式紧凑暗色 Theme v2 + 锐利几何 SVG 图标包示例
    ├── cinema-ui/         纯声明式暗琥珀主题示例（不含 Wasm 代码）
    ├── watch-stats/       观影计时与富播放快照 Rust Wasm 插件示例
    └── virtual-audio/     虚拟音频流与 SDK 构建器 Rust Wasm 插件示例
docs/                      架构、决策与插件规范
scripts/                   项目检查与构建工具
```

官方插件的版本号独立于宿主，当前版本和校验摘要见[内嵌包索引](Resources/Plugins/index.json)。

依赖方向单向：`iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`。`iris-app` 另外依赖 `iris-updater`，后者只依赖 `iris-base`；`iris-mpv` 只由 `iris-core` 和 `iris` 的视频层使用。只有 `iris` 使用 GPUI，宿主侧 crate 都不依赖 Guest SDK；`scripts/check-project.py` 在 CI 中检查依赖图。模块级职责与完整规则见 [架构文档](docs/ARCHITECTURE.md)。

</details>

设计文档：[架构](docs/ARCHITECTURE.md) · [决策与路线图](docs/DECISIONS.md) · [决议讨论录](docs/DISCUSSIONS.md) · [插件契约](docs/PLUGINS.md) · [面板和多行文本](docs/PLUGIN_PANELS.md) · [已发布插件 API 兼容表](docs/PLUGIN_API_0_0_1_MIGRATION.md) · [社区插件目录规范](docs/PLUGIN_REGISTRY.md) · [Plugin V2 架构](docs/PLUGIN_V2_ARCHITECTURE.md)与[决议](docs/PLUGIN_V2_DECISIONS.md) · [测试](docs/TESTING.md) · [变更日志](CHANGELOG.md)（英文）

## 许可

主程序按 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 双重许可，由使用者任选。分发时动态链接源码自建的 LGPL 媒体库；第三方许可全文、构建配置与锁定源码清单（`sources.lock.json`）内置于各安装包 `compliance/` 目录，对应源码包与安装包随同一个 GitHub Release 发布，完整可复现构建脚本随仓库发布。详见 [决策记录](docs/DECISIONS.md#5-许可路线-b)。
