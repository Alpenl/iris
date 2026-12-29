# Iris 查看用户选中的资源 · 0.0.10

[English](en.md) · [简体中文](zh-Hans.md) · [0.0.9](../0.0.9/zh-Hans.md) · [0.0.3](../0.0.3/zh-Hans.md)

[plugin.json](plugin.json) · [Rust](bindings.rs) · [TypeScript](bindings.d.ts) · [Replay](../replay.rs)

## 实验 1 · SDK 0.0.10

此候选使用协议 2 和 ABI 2。仅使用新查看器的 Wasm 插件需声明 API 0.0.10。旧插件保留原最低要求，无需为此重发。0.0.10 宿主接纳 0.0.3、0.1.0 至 0.1.8、0.0.9 和 0.0.10。

同时声明 viewer.experiment = 1 和 read_selected_resource。宿主优先核对 magic_hex。匹配成功后仍需用户为本次打开授权。

## 回放两行文本

SDK 示例用一个数据块逐行显示文本。本次回放额外请求第二块，验证续读命令。

1. 将[窗口事件](viewer_input.json)交给 iris_plugin_sdk::viewer::dispatch。宿主通过 Blob 21 提供 `first\nsecond` 共 12 字节。标识、大小和偏移使用无符号十进制字符串。插件拿不到路径或凭据。
2. 对请求 11 只回复一次。[续读结果](viewer_read.json)从偏移 6 再读 6 字节。本例第二次输入使用请求 12、Blob 22、偏移 6 和长度 6。窗口、代次和定位键 line-2 保持不变。
3. 向请求 12 返回[显示结果](viewer_display.json)，此时才提交纯文本。取消或撤权时丢弃旧请求和未完成输出。

每次打开含首块最多 8 块、总计 4 MiB，单块最多 1 MiB，单条控制消息最多 64 KiB。离线回放不验证真实授权。
