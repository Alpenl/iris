# 皮皮搞笑 Iris 插件

面向 Iris 的皮皮搞笑匿名浏览与原生播放插件。目标是逐步移植 Android 客户端的公开内容浏览能力；当前处于早期开发阶段。

## 当前已实现（0.2.0 开发版）

- 原生 Iris MediaSource：注册「皮皮搞笑 · 推荐」内容源。
- 调用 Android 客户端使用的 `POST https://api.ippzone.com/index/recommend` 获取匿名推荐流。
- 从推荐响应的 `list` / `next_cb` 中提取帖子列表和分页标记。
- 解析帖子 `id`、`content`、`member.name`、`imgs`、`videos`、点赞/评论/浏览数等字段。
- 点击视频/图集条目时，通过分享内容接口读取资源，并把媒体交给 Iris 原生播放器。
- 继续支持旧版 `/pp/post/{pid}` 与新版 `/spacey/post/{pid}` 分享链接。
- 不登录、不保存 Cookie。

## 尚未实现

- 推荐流的真实服务器联调和连续翻页验收（当前已实现客户端请求与本地分页状态接线）。
- 帖子详情页面、完整多图浏览和评论分页。
- 搜索帖子/话题/用户，话题页、用户主页。
- 点赞、收藏、关注、发布和评论写入等账号功能。

APK 分析确认了推荐接口位于 `api.ippzone.com`，分享资源解析接口为 `h5.pipigx.com/ppapi/share/fetch_content`。推荐接口请求字段和响应模型依据你上传的 Android APK 还原；由于当前开发环境不能直接访问皮皮搞笑服务器，尚未宣称线上请求已经验证成功。

## 技术

- Rust + `iris-plugin-sdk 0.8`
- Wasm / Iris protocol 2 / API 0.1.8
- 原生 MediaSource + URL Resolver
- 网络域名权限限制在皮皮搞笑 API、H5 和媒体 CDN 域名

## 构建

需要 Rust 1.100.0 与 `wasm32-unknown-unknown`：

```powershell
rustup target add wasm32-unknown-unknown
cargo test
cargo build --release --target wasm32-unknown-unknown
```

构建产物：`target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm`。把它复制并命名为 `plugin.wasm`，与 `plugin.json` 一起放入插件目录，即可在支持该 ABI 的 Iris 开发者模式中测试。

> 这是开发包，不是正式发布版。仍需使用真实皮皮搞笑帖子验证推荐流、分享解析和播放器兼容性。
