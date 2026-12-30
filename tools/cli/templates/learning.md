# 在本机构建四个官方按需候选插件工程

请保留整个目录。`notebook/`、`highlights/`、`culling/` 和 `document-viewer/` 是四个可编辑的独立工程，各有自己的 `Cargo.lock`。它们使用 `vendor/` 中的公开 SDK 和 API 0.0.10；前三者清单要求 API 0.0.9，`document-viewer/` 使用 0.0.10 实验查看器契约。根目录的锁供 SDK 校验器使用。`reference/` 是只读协议参考。

| 工程 | 命令 / 贡献 | 宿主负责的操作 |
| --- | --- | --- |
| 媒体笔记 · `studio.notebook` | `study` | 保存草稿和作品。摘录当前字幕和插入暂停帧需另外授权。 |
| 高能片段 · `studio.highlights` | `next_highlight`、`play_highlights`、`note_highlight` | 分析、定位、连播或确认追加时间链接。 |
| 挑片 · `studio.culling` | `photo_compare` | 比较照片、锁左换右、评级与确认批量复制。 |
| 文档查看器 · `studio.document-viewer` | `viewer.experiment = 1` (`pdf` / `%PDF-`) | 绑定选中资源 Blob，验证 `%PDF-` 首部并配合隔离 PDF 工作进程分页渲染。 |

四个来宾均为本地候选工程，打包不会安装、授权或发布，也不具备官方签名权限。

## 离线构建与跨目录可复现验证

准备本地的 Rust 1.100.0、`wasm32-unknown-unknown` 目标、锁定的第三方依赖缓存和 `iris-cli`。导出物不含这些工具或第三方缓存。缺少依赖时应停止。在本目录运行以下 POSIX shell 命令，每次运行新建输出目录，完整映射源码、依赖与 sysroot 路径以实现跨目录字节一致。

```sh
(
set -eu
export RUSTUP_AUTO_INSTALL=0
export CARGO_PROFILE_RELEASE_DEBUG=0
export CARGO_PROFILE_RELEASE_STRIP=symbols
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
export CARGO_PROFILE_RELEASE_PANIC=abort
cd -P .
out="$(mktemp -d "$PWD/build.XXXXXX")"
printf '%s\n' "$out"
iris-cli check --sdk-reference reference
cargo build --offline --locked -p iris-plugin-sdk --example validate-manifest --target-dir "$out/sdk"
for project in notebook highlights culling document-viewer
do
  crate="studio_$(printf '%s' "$project" | tr '-' '_')"
  iris-cli lint "$project"
  cargo test --offline --locked --lib --manifest-path "$project/Cargo.toml" --target-dir "$out/$project"
  CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s' \
    "--remap-path-prefix=$PWD=/project" \
    "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
    "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup")" \
    cargo build --offline --locked --release --target wasm32-unknown-unknown \
      --manifest-path "$project/Cargo.toml" --target-dir "$out/$project"
  input="$out/$project/input"
  mkdir "$input"
  cp "$project/plugin.json" "$input/"
  cp "$out/$project/wasm32-unknown-unknown/release/${crate}.wasm" "$input/plugin.wasm"
  "$out/sdk/debug/examples/validate-manifest" --dir "$input"
  iris-cli check "$input"
  iris-cli pack --out "$out/$project/candidate" "$input"
done
)
```

操作前保留一份干净副本，移动工程时不必带上构建结果。需要回读时，另行核对输出目录下的归档 SHA-256，再运行 `iris-cli check --sha256 "$REVIEWED_SHA256" "$ARCHIVE"`。

`UNVERIFIED` 表示本地包尚未通过发行核验。`iris-cli` 静态检查核对声明、资源、Wasm 段结构、`iris_v2` 导入白名单与必需 ABI 导出。真实命令响应、面板挂载、撤权和作品保存需要在宿主中另验。
