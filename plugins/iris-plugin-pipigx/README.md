# 皮皮搞笑 Iris 播放插件

插件提供两个内容入口：

- **皮皮搞笑 · 推荐**：匿名游客初始化后读取推荐流，自动列出帖子中的视频和图片；向下翻页继续加载。
- **皮皮搞笑 · 分享播放**：粘贴完整分享链接，列出该帖子里的全部视频和图片。

媒体地址交给 Iris 原生播放器处理。插件不下载、不转码、不提供评论、点赞、关注或账号互动功能。

## 使用方式

1. 在 Iris 的内容源中打开「皮皮搞笑 · 推荐」，首次使用时插件会自动完成游客初始化并请求推荐列表。
2. 在推荐列表中选择视频或图片即可播放、查看；继续翻页会沿用同一推荐会话请求下一页。
3. 需要打开指定帖子时，切换到「皮皮搞笑 · 分享播放」，在列表上方打开搜索框，粘贴完整分享链接并按 Enter。
4. 分享入口支持旧版 /pp/post/{pid} 和新版 /spacey/post/{pid} 链接；多图图集会逐张列出。

## 当前边界与验证状态

- 推荐源使用皮皮搞笑匿名游客注册接口和 /index/recommend 推荐接口；不要求用户提供个人账号或 Cookie。
- 推荐请求依赖 App 原生加密协议。请求签名已通过 ARM64 原生库固定向量和多长度输入验证；AES/RSA 请求封装、游客初始化与响应解密已在真实 Wasm 网络探针中完成，用户已确认 Windows Iris 0.0.67 安装后正常显示推荐内容。
- Iris 分页游标使用逐页唯一值，避免宿主拒绝重复游标；媒体 URL 在交给 Iris 前先做规范化，页面正文、作者名和 API 错误文本按宿主字段限制清洗与截断。网络任务提交/读取失败会显示在数据源页面，不再直接让整个插件停用。
- 为避免插件与宿主使用不同版本的协议类型，插件现在直接依赖 Iris 仓库内的 `iris-plugin-sdk`。新增完整的推荐源事件回归测试：模拟游客注册、推荐请求、视频/图片列表生成，并用宿主同一套严格 JSON 解码器验证最终 ABI 回复。
- 修复首次打开推荐源时的 Wasm 崩溃：Wasm 目标不支持 `SystemTime::now()`，API 时间戳和协议头有效期判断现在统一使用 Iris `host_clock(kind=0)`（Unix 毫秒）。
- CI 在 Wasm 编译后会通过 Node WebAssembly 引擎执行完整回调冒烟测试，模拟游客注册、推荐请求和视频/图片列表回复；它覆盖真实 `iris_on_event` 导出及宿主导入接口，不再只在原生 Rust 测试中调用状态机。
- 修复真实接口响应解密：皮皮搞笑原生 AES 帧先加入随机前缀对齐到 16 字节，再使用 AES-128-CBC `NoPadding`；PKCS#7 会额外增加一个整块并导致 `AuthFailed`。真实 Wasm 网络探针成功完成游客注册和推荐接口，返回 12 条媒体（6 视频、6 图片）。
- 自动化单元测试、Wasm 构建和 .irisplugin 规范校验通过，只能证明代码及包结构符合构建要求，不能替代真实客户端联调。
- 分享播放使用 POST https://h5.pipigx.com/ppapi/share/fetch_content，直接解析分享链接时默认播放第一个媒体资源；通过内容源打开时可选择帖子内的其他媒体。

## 安装方式

### GitHub 仓库安装（目标方式）

独立仓库与第一个 GitHub Release 准备好后，在 Iris 中打开：

**设置 → 插件 → 发现 → 手动安装 → GitHub 仓库…**

输入独立仓库地址（例如 `ecco2005/iris-plugin-pipigx`），Iris 会读取该仓库最新 Release，校验 `SHA256SUMS`，并在权限审阅后安装。仓库地址最终以实际创建的 owner/repository 为准。

### 本地安装包

Iris 的本地插件安装器接收 `.irisplugin` 包，而不是单独的 `plugin.json` 或 `plugin.wasm` 文件。

从 GitHub Release 下载 `community.pipigx.irisplugin`，或下载版本化的 `community.pipigx-v0.9.9.irisplugin`，然后在 Iris 的「设置 → 插件 → 发现 → 手动安装 → 本地包」中选择该文件。两个包都会附带 `SHA256SUMS` 校验。

## 构建与发布

需要 Rust 1.100.0 与 `wasm32-unknown-unknown`。独立仓库内的 `package.py` 会把 `plugin.json` 和 Wasm 模块打包为 Iris 可安装的 ZIP 容器 `.irisplugin`，同时生成版本化副本与 `SHA256SUMS`。推送与清单版本相同的 `v<version>` 标签后，Release 工作流会自动校验、构建并发布安装包：

```powershell
rustup target add wasm32-unknown-unknown
cargo generate-lockfile
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release --target wasm32-unknown-unknown
python3 -B package.py --locked --verify-reproducible --versioned-copy
```

构建产物：target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm，复制并命名为 plugin.wasm，与 plugin.json 放在同一插件目录。
