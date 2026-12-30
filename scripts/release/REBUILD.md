# 从对应源码离线复建桌面程序

适用范围是 Windows x64 MSVC、macOS arm64/x86_64 与 Linux x86_64 的签名前 Rust 主程序（以及 `iris-pdf-worker`；Windows 同时生成更新助手）。只验包或解析 Cargo 依赖时无需目标平台的媒体库。这里没有发布、签名或安装步骤。

## 先固定输入

1. 从同一次受信构建取得提交号、版本、目标、两份源码归档及各自的 SHA-256。独立核实签名、来源证明和撤销状态。只从下载文件重算摘要，无法判断文件是否属于获批候选。
2. 在对应修订的干净检出上，先用 `verify_payload.py` 对照 Git 文件和原有发行 ZIP 内的 `compliance/CORRESPONDING-SOURCE.txt`。核对 Iris、Rust 和媒体三份归档，保留原始文件、锁和授权记录。媒体源码包的上游内容、构建命令和本地修改另行复核。新装配布局须按相应目标另核对包内路径。
3. 在隔离机上预装 Python 3.11 以上及所需工具。先核对 Iris 归档的可信摘要，再从中取出完整 `scripts/` 作为本次复建工具。工作目录中只放这些脚本和经核实的输入。断开网络，移除凭据，使用全新的输出目录，父目录不得有 Cargo 配置。Cargo 的离线参数不能限制第三方构建脚本访问网络。

## 逐步验证

下例在 POSIX shell 中运行。将 `IRIS_SOURCE`、`RUST_SOURCE` 指向同一候选的 `*.iris-corresponding-source.tar.gz` 和 `*.rust-corresponding-source.tar.gz`，两个摘要变量使用独立记录的小写十六进制值。Windows 可在 x64 开发者命令行中用相同参数传入对应的实际值。

```sh
python3 -I -B scripts/release/rebuild.py \
  --iris-source "$IRIS_SOURCE" --iris-sha256 "$IRIS_SHA256" \
  --rust-source "$RUST_SOURCE" --rust-sha256 "$RUST_SHA256" \
  --output cold-1
```

默认只解包到 `cold-1/source`。程序核对必需的工作区文件、本地补丁、测试夹具和复建说明，将每个依赖目录、版本、包摘要及文件清单与 `Cargo.lock` 和 `.cargo-checksum.json` 比对。还检查 SQLite 的 C 源、头文件与原生绑定。目录中的包摘要来自上游归档，不能从解压后的文件还原原始 `.crate` 压缩字节。须保存可信的整包摘要。

每次改用新的输出目录，按需追加以下参数。

| 参数 | 执行内容 | 额外准备 |
| --- | --- | --- |
| `--metadata` | 新建空 Cargo 主目录与构建目录，按锁离线解析全部特性。确认工作区和依赖实际来自解包目录。 | 按 `rust-toolchain.toml` 预装同版本的 Cargo、rustc 和目标标准库。当前为 1.100.0。 |
| `--build --target macos-arm64 --sdk /path/to/sdk --sdk-manifest-sha256 "$SDK_MANIFEST_SHA256"` | 先执行上述依赖核对，再按 `package.py` 的发行编译参数离线构建，打印可执行文件的 SHA-256。 | 在目标系统上操作。另两个需要 `--sdk` 的目标为 `macos-x86_64` 与 `windows-x86_64`。Windows 需 MSVC、Windows SDK 和 `rc.exe`，macOS 需 Xcode、命令行工具和匹配的系统 SDK。 |
| `--build --target linux-x86_64`（可选附加 `--sdk` 与 `--sdk-manifest-sha256`） | 在 Linux x86_64 离线构建未签名的 `iris` 与 `iris-pdf-worker` 并打印 SHA-256，不附加 macOS 链接器参数。 | 省略 `--sdk` 时使用系统 `libmpv` 与 `pkg-config`；若传入 `--sdk`，须同时提供 `--sdk-manifest-sha256` 以核对清单、文件摘要、LGPL 配置及 ELF64 x86_64 `libmpv.so`。 |

SDK 目录包含 `prefix/` 及 `compliance/`。传入独立保存的 `compliance/build-manifest.json` 摘要。按目标核对 `scripts/release/media-sdk-prebuilt.lock.json` 中的版本、地址和压缩包摘要，以及 `sources.lock.json` 中的源代码、许可证和工具链锁。使用未发布的同修订 SDK 候选时，先用 `fetch-media-sdk.py consume-candidate` 和来自该构建任务的独立摘要离线提取。复建会核对来源、目标、配置、头文件、库架构和文件清单。仅有媒体源码包或测试运行库无法完成这一步。

## 如何判定

在第二个独立干净环境再运行一次。分别保存工具及系统 SDK 的版本、获取来源、许可与摘要，比较两次 `target/<Rust 目标>/release/` 下的程序与原构建的 `unsigned/` 文件。逐项解释路径、时间戳、调试信息及链接顺序引起的差异。缺失构建输入、来源不明或差异无法解释时停止交付。

复建不生成原生缩略图组件、安装器、Linux AppImage 或正式插件包。另验插件所需的 Rust 提交、Wasm 目标和容器摘要见 `scripts/build-official-plugins.py`，Inno Setup 版本、地址及摘要见 `scripts/release/install-inno.ps1`。许可复核另需 cargo-deny 0.22.0、`deny.toml` 和受信的公告库快照。工具安装脚本可能联网，勿在离线复建时运行。

从解包后的 `source/` 目录运行 `python3 -E -S -B scripts/test_next_install.py`，可用临时样本核对独立装配、目录和模板。使用另行核实的同修订 CLI 运行 `iris-cli check --sdk-reference tests/fixtures/sdk`，可回放 0.0.3、0.0.9 和 0.0.10 的 JSON 样例。生成页面和工程文档不在这组样本中，`tools/cli/sdk_reference.py` 的完整文档比对需在原修订的全仓检出中执行。

只有在专用测试系统上才能运行原有 `scripts/check-windows-installer.py` 的安装、重装和卸载检查。macOS 磁盘映像、平台签名、公证、真实媒体播放及 Next 的独立安装身份须分别验证。缺少外部工具、样片、来源、版本、摘要或实际复测记录时，保留缺项，不得宣称完整离线复测、逐字节复现或正式验收通过。
