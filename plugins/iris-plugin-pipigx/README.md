# 皮皮搞笑 Iris 播放插件

插件只做一件事：把皮皮搞笑分享链接里的视频和图片交给 Iris 原生播放器。

## 使用方式

1. 把皮皮搞笑分享链接直接交给 Iris，插件会尝试解析并播放帖子中的第一个媒体资源。
2. 浏览多图或选择帖子中的其他媒体时，打开 Iris 的「皮皮搞笑 · 分享播放」内容源。
3. 在内容列表上方打开搜索框，粘贴完整分享链接并按 Enter。这里仅接受分享链接，不支持关键词搜索。
4. 插件会列出该帖子里的视频和图片，选择任意一项即可播放或查看。多图图集会逐张显示。首次打开内容源时会在面包屑位置显示使用提示，不会自动加载首页推荐流。

支持旧版 `/pp/post/{pid}` 和新版 `/spacey/post/{pid}` 分享链接，读取皮皮搞笑分享接口：

`POST https://h5.pipigx.com/ppapi/share/fetch_content`

不登录、不保存 Cookie，不提供推荐流、关键词搜索、评论、话题、用户主页或账号互动功能。

## 当前边界

- 分享接口返回的媒体地址交给 Iris 原生播放器；插件本身不转码、不下载、不缓存媒体。
- 单条分享链接直接解析时默认播放第一个媒体资源；需要选择图集中的其他图片时，使用「皮皮搞笑 · 分享播放」内容源粘贴链接。
- 视频和图片的实际播放效果仍需在 Windows Iris 环境中用真实分享链接验证。自动化测试和 Wasm 构建通过，不等于已完成真实服务器及播放器联调。

## 安装本地插件

Iris 的本地插件安装器接收 `.irisplugin` 包，而不是单独的 `plugin.json` / `plugin.wasm` 文件。

从 GitHub Actions 的 `iris-plugin-pipigx` 构建产物下载并解压外层 ZIP，取出其中的
`community.pipigx-v0.9.2.irisplugin`，然后在 Iris 的「设置 → 插件 → 发现 → 手动安装 → 本地包」中选择该文件。

## 构建

需要 Rust 1.100.0 与 `wasm32-unknown-unknown`。CI 会把 `plugin.json` 和 Wasm 模块打包为
Iris 可安装的 ZIP 容器 `.irisplugin`，并同时输出 `SHA256SUMS`：

```powershell
rustup target add wasm32-unknown-unknown
cargo test
cargo build --release --target wasm32-unknown-unknown
```

构建产物：`target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm`，复制并命名为 `plugin.wasm`，与 `plugin.json` 放在同一插件目录。
