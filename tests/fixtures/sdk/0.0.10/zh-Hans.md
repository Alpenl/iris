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

## 运行 JavaScript 查看器

请在空目录里使用合成的 UTF-8 样本。预览和测试成功后会输出页面正文。

```sh
iris-cli create --template viewer pages.js
printf '1\nFirst line\n\n2\nSecond line\n' > sample.srt
iris-cli check pages.js
iris-cli dev --sample-file sample.srt pages.js
iris-cli test --sample-file sample.srt pages.js
iris-cli pack --out candidate pages.js
```

生成的 `pages.js` 包含以下完整示例。

```js
// @iris {"id":"demo.viewer","name":"Text viewer","permissions":["read_selected_resource"],"contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export function open(view) {
  const text = view.resource.readText({ maxBytes: 16384 });
  const blocks = text.trim().replace(/\r\n?/g, "\n").split(/\n[ \t]*\n+/)
    .filter(Boolean);
  return view.ui.list(blocks, (block) => view.ui.text(block));
}
```

只声明一个查看器。要识别以 `BOOK#` 开头且无扩展名的文本，把 `"extensions":["srt"]` 换成 `"magic_hex":"424f4f4b23"`。运行 `printf "BOOK#First" > sample` 和 `iris-cli preview --sample-file sample pages.js`。文件头优先于扩展名。省略 `--sample-file` 时使用内置的双段 SRT。热重载会话始终使用初次选择的内容。

每次 `open(view)` 从头只读。`view.resource.readText({maxBytes: 16384})` 按指定的正字节数上限顺序读取 UTF-8 文本，首次读取应包含完整文件头。至少读一次，返回纯文本、`{title, body}` 或文本列表。宿主在块之间插入空行。正文最多 32 KiB，编码后的整条回复最多 64 KiB。脚本拿不到路径、网络权限或账号。

CLI 生成 `entry: "plugin.js"`、`viewer.experiment = 1` 和必需的 `read_selected_resource` 声明。脚本包用 `iris-cli check` 校验。Rust SDK 清单示例要求查看器入口为 `plugin.wasm`。测试 Wasm 查看器时，在 Rust 起步工程内用 `cargo test --offline --locked --lib --tests` 和 `MockHost` 回放。CLI 预览与测试只运行脚本入口。
