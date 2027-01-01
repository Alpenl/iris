# Iris 查看器起步工程

这个可独立移动的 Rust 工程使用 SDK 0.0.10 的查看器实验 1。复制整个目录后，在副本根目录操作。需要同版 `iris-cli`、Rust 1.100、`wasm32-unknown-unknown` 目标，以及 `Cargo.lock` 锁定的第三方依赖。完整离线版含 `rust-vendor/` 和 `.cargo/config.toml`，复制时请保留隐藏目录。未附第三方源码时，需另备锁内各版本的离线缓存。两个版本均含公开 Iris API、SDK、校验器源码和许可。以下命令不会下载依赖。

## 检查和打包

请在新工程中运行。不同副本生成同名 Rust 库，共用 Cargo 目标目录可能直接复用上一份插件。每个工程都要新建自己的 `build/`。复制源码时不要带走 `build/`、`plugin.wasm` 或先前的输出目录。以下 POSIX shell 命令在目标已存在或任一步失败时停止。

```sh
(
set -eu
test ! -e plugin.wasm
test ! -L plugin.wasm
test ! -e candidate
test ! -L candidate
mkdir build
iris-cli --version
iris-cli check --sdk-reference reference
iris-cli lint .
cargo test --offline --locked --lib --tests --target-dir "$PWD/build"
CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s' \
  "--remap-path-prefix=$PWD=/viewer" \
  "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
  "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup")" \
  cargo build --offline --locked --release --target wasm32-unknown-unknown --target-dir "$PWD/build"
cp build/wasm32-unknown-unknown/release/iris_viewer_example.wasm plugin.wasm
iris-cli check .
iris-cli pack --out candidate .
iris-cli check candidate/example.viewer-v0.0.1.irisplugin
)
```

第一次请先跑原样例。修改插件 ID 或版本后，把最后一条命令中的包名替换为 `pack` 返回的 `archive`。Windows 使用同样的 Rust 路径映射，可用 PowerShell 的 `Copy-Item` 复制构建结果。

构建命令只为本次编译重映射路径。即使移除了调试符号，Wasm 的错误消息里仍可能包含本机依赖目录。分享前，用可信工具运行 `python3 -B /opt/iris/author_archive.py --cli /opt/bin/iris-cli --viewer-project "$PWD"`。确认 `viewer.build_output_matched` 为 `true`，即 `plugin.wasm` 与本工程 `build/` 中的入口逐字节一致。脚本会拒绝常见本机路径残留，仍需复核自定义构建目录。另行复核归档后，使用 `iris-cli check --sha256 "$REVIEWED_SHA256" candidate/example.viewer-v0.0.1.irisplugin` 绑定已复核的摘要。

## 让它识别自己的资源

1. 示例读取 `first\nsecond` 这 12 个 UTF-8 字节，不带末尾换行。即使没有扩展名，首部 `first\n` 也会匹配 `plugin.json` 中的 `magic_hex`。把 `id`、`name`、首部和 `src/lib.rs` 中的 `render` 改成自己的格式。保留 `viewer.experiment = 1`、`entry = "plugin.wasm"` 和唯一请求的 `read_selected_resource`。
2. 把 `src/tests.rs` 中的样本、预期文字和失败输入一起更新。先验证错误首部、坏编码、过大输入和无效定位，再验证前后翻页。示例只接受完整且不超过 256 字节的输入。更大的资源可以按 `reference/0.0.10/zh-Hans.md` 请求下一段。授权由用户决定，插件拿不到路径或账号。
3. 保留 `reference/`、SDK 源码、依赖锁及随附的离线依赖，在干净的工程副本中重跑检查。独立校验器可用 `cargo run --offline --locked -p iris-plugin-sdk --example validate-manifest --target-dir "$PWD/build" -- --dir .` 检查当前目录。

`lint` 只检查声明。`check` 和 `pack` 静态检查 Wasm 段、导入与必需导出。使用上面的 `cargo test` 在 SDK 模拟宿主中回放样本，`iris-cli dev` 和 `iris-cli test` 不执行 Wasm。归档始终标为 `UNVERIFIED`，不授予资源权限，不安装或发布。真实宿主、来源和独立作者验收另行进行。
