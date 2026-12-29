# 在本机构建媒体笔记与高能片段

请保留整个目录。`notebook/` 和 `highlights/` 是两个可编辑的独立工程，各有自己的 `Cargo.lock`。它们使用 `vendor/` 中的公开 SDK 和 API 0.0.10，插件清单只要求 API 0.0.9。根目录的锁供 SDK 校验器使用。`reference/` 是只读协议参考。

| 工程 | 命令 | 宿主负责的操作 |
| --- | --- | --- |
| 媒体笔记 · `studio.notebook` | `study` | 保存草稿和作品。摘录当前字幕和插入暂停帧需另外授权。 |
| 高能片段 · `studio.highlights` | `next_highlight`、`play_highlights`、`note_highlight` | 分析、定位、连播或确认追加时间链接。 |

两个来宾只为当前窗口的有效命令请求同名面板。它们收不到音频样本或笔记正文。两者均为开发示例，打包不会安装、授权或发布。

## 离线构建与回读

准备本地的 Rust 1.100.0、`wasm32-unknown-unknown` 目标、锁定的第三方依赖缓存和 `iris-cli`。导出物不含这些工具或第三方缓存。缺少依赖时应停止。在本目录运行以下 POSIX shell 命令。每次运行都新建输出目录，可以断网再跑一次。

```sh
(
set -eu
export RUSTUP_AUTO_INSTALL=0
cd -P .
out="$(mktemp -d "$PWD/build.XXXXXX")"
printf '%s\n' "$out"
iris-cli check --sdk-reference reference
cargo build --offline --locked -p iris-plugin-sdk --example validate-manifest --target-dir "$out/sdk"
for project in notebook highlights
do
  iris-cli lint "$project"
  cargo test --offline --locked --lib --manifest-path "$project/Cargo.toml" --target-dir "$out/$project"
  CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s' \
    "--remap-path-prefix=$PWD=/learning" \
    "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
    "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup")" \
    cargo build --offline --locked --release --target wasm32-unknown-unknown \
      --manifest-path "$project/Cargo.toml" --target-dir "$out/$project"
  input="$out/$project/input"
  mkdir "$input"
  cp "$project/plugin.json" "$input/"
  cp "$out/$project/wasm32-unknown-unknown/release/studio_$project.wasm" "$input/plugin.wasm"
  "$out/sdk/debug/examples/validate-manifest" --dir "$input"
  iris-cli check "$input"
  iris-cli pack --out "$out/$project/candidate" "$input"
done
)
```

操作前保留一份干净副本，移动工程时不必带上构建结果。需要回读时，另行核对输出目录下的归档 SHA-256，再运行 `iris-cli check --sha256 "$REVIEWED_SHA256" "$ARCHIVE"`。两次构建分别验证清单、模块和归档，不要求不同路径下的 Wasm 摘要相同。

`UNVERIFIED` 表示本地包尚未通过发行核验。静态检查只核对声明、资源和 Wasm 版本头。真实命令响应、面板挂载、撤权和作品保存需要在宿主中另验。
