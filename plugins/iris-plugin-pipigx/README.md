# 皮皮搞笑 Iris 插件

面向 Iris 的皮皮搞笑匿名内容浏览与原生媒体播放插件，目标是逐步移植 Android 客户端的公开浏览能力。

## 当前已实现（0.4.0 开发版）

- 原生 Iris MediaSource：注册「皮皮搞笑 · 推荐」内容源。
- 匿名首页推荐：调用 Android 客户端使用的 `POST https://api.ippzone.com/index/recommend`，使用 APK 首页推荐页确认的内容类型与场景参数。
- 匿名帖子搜索：调用 `POST https://api.ippzone.com/search/post`，传递关键词和服务端分页游标。
- 帖子浏览：推荐/搜索结果以帖子目录显示；进入后可浏览视频、图集图片以及评论入口。
- 图集浏览：多张图片按独立媒体条目列出，可单独打开。
- 匿名只读评论：调用 `POST https://api.ippzone.com/review/reviewsV2`，解析评论正文、昵称、点赞数、回复数和分页游标；评论条目可继续发起指定评论线程查询。
- 分享链接解析：支持旧版 `/pp/post/{pid}` 与新版 `/spacey/post/{pid}`，通过 `h5.pipigx.com/ppapi/share/fetch_content` 读取资源。
- 视频/图片交给 Iris 原生播放和显示。
- 不登录、不保存 Cookie。

## 尚未实现 / 尚待验证

- 推荐、搜索、评论接口的真实服务器联调和连续翻页验收。请求/解析代码已接入并通过本地自动测试与 Wasm 构建；当前构建环境无法解析皮皮搞笑 API DNS，尚未做线上响应验证。
- 完整帖子文字排版、楼中楼显示样式和评论排序筛选。
- 话题发现与话题页、用户主页。
- 点赞、收藏、关注、发布和评论写入等需要账号的功能。

APK 静态分析确认了以上接口路径、请求字段和 Java/Kotlin 数据模型。由于当前环境不能直接连接皮皮搞笑服务器，响应 envelope 的兼容性和服务端参数校验仍以实际运行结果为准。

## 技术

- Rust + `iris-plugin-sdk 0.8`
- Wasm / Iris protocol 2 / API 0.1.8
- 原生 MediaSource + URL Resolver
- 网络权限限制在皮皮搞笑 API、H5 和媒体 CDN 域名

## 构建

需要 Rust 1.100.0 与 `wasm32-unknown-unknown`：

```powershell
rustup target add wasm32-unknown-unknown
cargo test
cargo build --release --target wasm32-unknown-unknown
```

构建产物：`target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm`。把它复制并命名为 `plugin.wasm`，与 `plugin.json` 一起放入插件目录，即可在支持该 ABI 的 Iris 开发者模式中测试。

> 这是开发包，不是正式发布版。仍需在 Iris 实际运行并使用匿名真实帖子验证推荐、搜索、图集、评论和播放器兼容性。
