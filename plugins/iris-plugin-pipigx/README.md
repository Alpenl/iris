# 皮皮搞笑 Iris 插件

独立的 Iris Protocol 2 / ABI 2 Wasm 插件，目标是把皮皮搞笑的公开内容浏览与播放能力整合进 Iris。

## 当前阶段（0.1.0）

- 不登录、不保存 Cookie。
- 识别皮皮搞笑分享链接（旧版 `/pp/post/{pid}` 与新版 `/spacey/post/{pid}`）。
- 通过皮皮搞笑 H5 分享接口（`h5.pipigx.com/ppapi/share/fetch_content`）读取帖子数据；保留旧域名分享链接兼容。
- 支持将公开视频交给 Iris / libmpv 原生播放；图片帖子先打开首张图片。
- 不依赖第三方解析站点。

## 正在研究、尚未实现

- 首页推荐 / 热门 / 最新内容流与分页。
- 搜索、话题、作者主页。
- 帖子详情的完整图集浏览。
- 评论列表与楼中楼。
- 点赞、收藏、关注、发布等需要账号的功能。

匿名模式下，关注、收藏、个人历史、发帖、评论互动等账号功能不会伪装成可用。即使目标是完整移植，也会按“公开浏览 → 登录能力（用户明确要求后）”分阶段实现。

## 技术

- Rust + `iris-plugin-sdk 0.8`
- Wasm / Iris protocol 2 / API 0.1.8
- 网络权限仅覆盖皮皮搞笑相关域名及其媒体 CDN 子域名
- 视频播放交给 Iris，不在插件内嵌浏览器或自建播放器

## 本地构建

需要 Rust 1.100.0 与 wasm32 target：

```powershell
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

构建产物位于 `target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm`，复制并命名为 `plugin.wasm` 放入本目录后，可在 Iris 开发者模式中侧载该目录。

> 当前源码是第一阶段的开发基线；尚未完成真实设备样本验证和 Wasm 构建验收。
