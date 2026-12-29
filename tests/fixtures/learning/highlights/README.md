# 高能片段

`studio.highlights` 是一个离线演练用的 Rust/Wasm 插件。它为桌面提供三个入口。试用需要支持这些面板的宿主，以及已通过来源核验、安装、启用和授权的对应包。本地打包不会授予权限。

## 在当前媒体上试用

打开可定位的本地单音轨 16 位 PCM WAV，在普通窗口中选择一个入口。三个入口都需要 `ui_dock_panel`。如果还没有高能数据，请明确允许 `read_state` 和 `read_media_audio`，再点“分析当前位置起 15 秒响度”。桌面从当前位置向后最多分析 15 秒。没有明显峰值时，换到声音起伏较大的位置重新分析。

| 入口 | 另需权限 | 找到高能点后 |
| --- | --- | --- |
| 跳到下一个高能点 · `next_highlight` | `control_playback` | 在面板里跳到当前播放位置之后的高能点。 |
| 连播高能片段 · `play_highlights` | `control_playback` | 点“开始或停止连播”，再次点击可停止。 |
| 将高能点记入笔记 · `note_highlight` | `read_state` | 选中当前媒体的笔记，核对最近高能点的时间链接和目标，60 秒内点“确认追加一次”。取消或超时不会写入。 |

来宾只接受绑定窗口、视图和媒体的 `Window(Command)`，其中 `generation.seek` 为零，且命令不带快照。每次只请求打开一个同名面板。桌面另行核对媒体与权限，执行分析、播放和笔记追加。来宾不接收音频样本或笔记正文。

## 离线构建和反例

需要脱离主仓开发时，先在仓库根目录运行 `python3 -B tools/cli/sdk_reference.py --export-learning learning`，再把整个目录移到仓库外。按导出目录中的 [README](../../../../tools/cli/templates/learning.md) 构建 `highlights/`，不用执行下面的仓内步骤。

在仓库根目录运行。使用已准备好的 Rust 1.100.0、`wasm32-unknown-unknown` 目标和离线依赖缓存。此工程有独立锁文件，引用仓库内的公开 SDK 0.0.10，清单要求 API 0.0.9、协议和 ABI 2。

```sh
guest=tests/fixtures/learning/highlights
build_dir="$(mktemp -d)"
export CARGO_TARGET_DIR="$build_dir/target"
cargo test --offline --locked --manifest-path "$guest/Cargo.toml" --lib
cargo test --offline --locked --manifest-path "$guest/Cargo.toml" --lib -- \
  --exact tests::ignores_wrong_scope_snapshot_and_unrelated_commands
cargo build --offline --locked --manifest-path "$guest/Cargo.toml" \
  --target wasm32-unknown-unknown --release
```

单独列出的反例会投递未绑定窗口、媒体或视图的命令，以及嵌套窗口、`generation.seek` 非零、带快照、名称近似等输入。每种情况都应返回空命令列表。完整测试还核对清单、错误声明、重复字段和三个入口的精确回包。

使用 [iris-cli](../../../../tools/cli/README.md) 打包。先将独立核对的模块 SHA-256 赋给 `WASM_SHA256`。打包后另行核对归档 SHA-256 并赋给 `ARCHIVE_SHA256`，再执行最后一条检查。

```sh
wasm="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/studio_highlights.wasm"
iris-cli pack --out "$build_dir/candidate" --wasm "$wasm" \
  --wasm-sha256 "$WASM_SHA256" "$guest"
iris-cli check --sha256 "$ARCHIVE_SHA256" \
  "$build_dir/candidate/studio.highlights-v0.0.1.irisplugin"
```

本地归档仍为 `UNVERIFIED`。摘要检查不会执行 Wasm，也不证明桌面交互已通过。
