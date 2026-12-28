# 皮皮搞笑 Iris 插件

面向 Iris 的皮皮搞笑匿名内容浏览与原生媒体播放插件，目标是逐步移植 Android 客户端的公开浏览能力。

## 当前已实现（0.8.0 开发版）

- 原生 Iris MediaSource：注册「皮皮搞笑 · 推荐」内容源。
- 匿名首页推荐：调用 `POST https://api.ippzone.com/index/recommend`；按 APK 的首页 `RecommendListModel` 调用链修正默认 `filter=all`、`tab=推荐`、首页 `c_types`、`scenes_type=10`，并为每个 Iris 窗口维持稳定的 `session_id`，用 `direction=up/down` 翻页。
- 匿名帖子搜索：调用 `POST https://api.ippzone.com/search/post`，传递关键词和服务端分页游标。
- 帖子浏览：推荐/搜索结果以帖子目录显示；进入后可浏览视频、图集图片以及评论入口。
- 图集浏览：多张图片按独立媒体条目列出，可单独打开。
- 匿名只读评论：接入 `POST /review/reviewsV2` 评论列表；点击评论后，使用 Android 客户端对应的 `POST /review/flat_sub_reviews` 加载该评论的平铺回复（`pid`、`prid`、`next_cb`）。
- 分享链接解析：支持旧版 `/pp/post/{pid}` 与新版 `/spacey/post/{pid}`，通过 `h5.pipigx.com/ppapi/share/fetch_content` 读取资源。
- 话题浏览：推荐首页提供「话题广场」入口，调用 `POST /topic/tab_square` 获取话题；进入话题后调用 `POST /topic/posts_list` 加载公开帖子。
- 作者主页：帖子详情中提供「作者主页」入口，调用 `POST /user/profile` 显示公开资料、头像、用户标签和关联话题，并可进入「公开帖子」列表调用 `POST /user/posts` 浏览用户发布的帖子。
- 视频/图片交给 Iris 原生播放和显示。
- 不登录、不保存 Cookie。

## 尚未实现 / 尚待验证

- 推荐、搜索、评论接口的真实服务器联调和连续翻页验收。请求/解析代码已接入并通过本地自动测试与 Wasm 构建；当前构建环境无法解析皮皮搞笑 API DNS，尚未做线上响应验证。
- 完整帖子文字排版、评论排序筛选，以及更深层级回复的显示样式。
- 用户主页更完整的资料区块、关注/粉丝列表和用户帖子分类/排序筛选。
- 点赞、收藏、关注、发布和评论写入等需要账号的功能。

APK 静态分析已进一步核对首页真实调用链：默认导航项为 `ename=all`、`name=推荐`，首页使用的 `c_types` 与其他列表页不同，并由客户端会话 ID 控制上下页方向。当前 Iris 插件按窗口维持稳定的会话标识。APK 静态分析也确认了搜索、评论回复、话题浏览和用户主页/公开帖子所用的接口路径及主要调用字段。特别是 `/review/flat_sub_reviews` 的 `pid`、`prid`、`next_cb` 来自 Android 客户端请求构造方法。评论列表和话题接口的完整参数、响应 envelope 与翻页行为仍须在真实客户端网络环境中验收；当前开发环境无法直接连接皮皮搞笑服务器。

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
