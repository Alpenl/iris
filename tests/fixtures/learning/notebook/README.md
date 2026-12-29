# 媒体笔记的独立作者工程

`studio.notebook` 是离线演练用的独立 Wasm 插件。它向宿主请求打开当前窗口的媒体笔记面板。身份、安装来源和授权由宿主核对。该工程未登记为官方插件。

## 插件和宿主各做什么

- 清单同时声明命令和面板 `study`。来宾只处理窗口内的同名命令，窗口、媒体和视图标识必须有效，定位代次为零，不接收播放快照。响应只有一项 `OpenDockPanel { panel_id: "study" }`。没有挂载确认前不能假设面板已经打开。
- 打开笔记需要用户授权 `ui_dock_panel` 和 `read_state`。宿主负责核对当前媒体与作品修订。可在原生面板内新建媒体草稿，把输入的文字记入草稿，再选“保存作品”。正文、附件和时间链接保存在宿主作品库。来宾没有自己的笔记副本，不能代用户写入或接收其他插件的纪要。
- “摘录当前字幕”和“插入暂停帧”分别需要另行授权 `read_subtitle_cue` 和 `insert_video_frame`，并取决于当前可见文字字幕和可读暂停帧。清单为这两项声明 `text_area` 订阅，来宾不会回写编辑事件。无联网、转写、控制播放或读取本地文件的请求。

## 离线构建

需要 Rust 1.100、已安装的 `wasm32-unknown-unknown` 目标、本机已准备好的锁定依赖、`iris-cli` 和 SDK 0.0.10 的 `validate-manifest`。清单只用 API 0.0.9 已有的能力，协议和 ABI 均为 2。

维护者从仓库根目录导出一次。将 `OUT` 设为尚不存在的仓外绝对路径。下面只重定位导出副本中的 SDK，保留原有笔记工程、锁和源码。

```sh
(
set -eu
python3 -B tools/cli/sdk_reference.py --export-example "$OUT"
python3 -B - "$OUT" <<'PY'
from pathlib import Path
import shutil, sys
root = Path(sys.argv[1])
manifest = root / "Cargo.toml"
text = manifest.read_text(encoding="utf-8")
if text.count("vendor/iris-plugin-sdk") != 1:
    raise SystemExit("请检查 SDK 导出目录结构")
(root / "vendor").rename(root / "crates")
manifest.write_text(text.replace("vendor/iris-plugin-sdk", "crates/iris-plugin-sdk"), encoding="utf-8")
project = Path("tests/fixtures/learning/notebook")
for name in ("Cargo.toml", "Cargo.lock", "plugin.json", "src/lib.rs", "README.md"):
    out = root / project / name
    out.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(project / name, out)
PY
)
```

作者可带走整个导出目录。以下命令只在该目录内工作。每个副本使用全新的构建目录。只要锁文件或所需依赖缺失就停止，保留诊断。

```sh
(
set -eu
cd -P "$OUT"
guest=tests/fixtures/learning/notebook
mkdir build
iris-cli lint "$guest"
cargo test --offline --locked --lib --manifest-path "$guest/Cargo.toml" --target-dir "$PWD/build"
CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s' \
  "--remap-path-prefix=$PWD=/notebook" \
  "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
  "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup")" \
  cargo build --offline --locked --release --target wasm32-unknown-unknown \
    --manifest-path "$guest/Cargo.toml" --target-dir "$PWD/build"
mkdir input
cp "$guest/plugin.json" input/
cp build/wasm32-unknown-unknown/release/studio_notebook.wasm input/plugin.wasm
validate-manifest --dir input
iris-cli check input
iris-cli pack --out candidate input
)
```

另行复核候选归档后，在导出目录运行 `iris-cli check --sha256 "$REVIEWED_SHA256" candidate/studio.notebook-v0.0.1.irisplugin`。本地包仍为 `UNVERIFIED`。CLI 只检查 Wasm 版本头，终端预览会拒绝此类包。

## 复核边界

在临时副本中移除 `text_area` 订阅或 `read_state` 权限，校验应失败。只改命令 ID 时，通用清单检查仍可能通过，工程测试应指出命令和面板不再对应。还须在真实宿主中核实单次命令、拒绝可选授权、换片或撤权后停止写入，以及停用后仍可从作品库重开笔记。此工程不签名、不安装，也不代表上述宿主行为已验收。
