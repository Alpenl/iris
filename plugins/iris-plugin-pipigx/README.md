# 皮皮搞笑 Iris 插件

面向 Iris 的皮皮搞笑匿名浏览与原生播放插件。目标是逐步移植 Android 客户端的公开内容浏览能力；当前处于早期开发阶段。

## 当前已实现（0.3.0 开发版）

- 原生 Iris MediaSource：注册「皮皮搞笑 · 推荐」内容源。
- 调用 Android 客户端使用的 `POST https://api.ippzone.com/index/recommend` 获取匿名推荐流。
- 支持匿名帖子搜索：`POST https://api.ippzone.com/search/post`，可传递搜索分页游标。
- 将推荐和搜索结果转换成 Iris 内容条目，包含正文、作者、点赞/评论/浏览数和缩略图。
- 多图帖子可展开成独立图集目录；帖子视频和图集图片可分别解析。
- 点击媒体条目时，通过分享内容接口读取资源，并把媒体交给 Iris 原生播放器。
- 支持旧版 `/pp/post/{pid}` 与新版 `/spacey/post/{pid}` 分享链接。
- 不登录、不保存 Cookie。

## 尚未实现 / 尚待验证

- 推荐流与搜索接口的真实服务器联调和连续翻页验收。客户端请求和本地解析已接入，但当前构建环境无法解析皮皮搞笑 API 的 DNS，尚未做线上响应验证。
- 帖子详情中的完整文字排版、评论列表与楼中楼。
- 话题发现、话题页、用户主页。
- 点赞、收藏、关注、发布和评论写入等账号功能。

APK 分析确认推荐接口为 `api.ippzone.com/index/recommend`，搜索接口为 `api.ippzone.com/search/post`，分享资源解析接口为 `h5.pipigx.com/ppapi/share/fetch_content`。推荐、搜索请求字段来自上传的 Android APK 方法体和调用点；响应字段解析仍需通过真实服务器响应验证。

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

> 这是开发包，不是正式发布版。仍需使用真实皮皮搞笑账号外匿名数据验证推荐、搜索、帖子解析和播放器兼容性。
