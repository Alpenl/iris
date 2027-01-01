# 从对应源码离线复建桌面程序

适用范围是 Windows x64 MSVC、macOS arm64/x86_64 与 Linux x86_64 的签名前 Rust 主程序和 `iris-pdf-worker`。原版 Windows 构建另生成更新助手。只验包或解析 Cargo 依赖时无需目标平台的媒体库。复建不会安装或发布程序。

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

macOS 的 `gpui_platform_apple` 0.3 会从同级 `gpui` 目录生成 Metal 头文件。缺少该目录时，上游脚本会自行解析另一份依赖锁，其中包含主工程没有的包。复建工具先按版本和摘要核验归档，再在临时副本内将唯一锁定的 `gpui` 目录命名为 `gpui`。依赖解析仍逐包核对原版本和路径。macOS 的未签名预览也用 `cargo vendor --locked --versioned-dirs` 准备同样的私有目录，编译阶段保持离线。无需修改系统 Cargo 缓存。

每次改用新的输出目录，按需追加以下参数。

| 参数 | 执行内容 | 额外准备 |
| --- | --- | --- |
| `--metadata` | 新建空 Cargo 主目录与构建目录，按锁离线解析全部特性。确认工作区和依赖实际来自解包目录。 | 按 `rust-toolchain.toml` 预装同版本的 Cargo、rustc 和目标标准库。当前为 1.100.0。 |
| `--build --target macos-arm64 --sdk /path/to/sdk --sdk-manifest-sha256 "$SDK_MANIFEST_SHA256"` | 先执行上述依赖核对，再按 `package.py` 的发行编译参数离线构建，打印可执行文件的 SHA-256。 | 在目标系统上操作。另两个需要 `--sdk` 的目标为 `macos-x86_64` 与 `windows-x86_64`。Windows 需 MSVC、Windows SDK 和 `rc.exe`，macOS 需 Xcode、命令行工具和匹配的系统 SDK。 |
| `--build --target linux-x86_64`（可选附加 `--sdk` 与 `--sdk-manifest-sha256`） | 在 Linux x86_64 离线构建未签名的 `iris` 与 `iris-pdf-worker` 并打印 SHA-256，不附加 macOS 链接器参数。 | 省略 `--sdk` 时使用系统 `libmpv` 与 `pkg-config`；若传入 `--sdk`，须同时提供 `--sdk-manifest-sha256` 以核对清单、文件摘要、LGPL 配置及 ELF64 x86_64 `libmpv.so`。 |

SDK 目录包含 `prefix/` 及 `compliance/`。传入独立保存的 `compliance/build-manifest.json` 摘要。按目标核对 `scripts/release/media-sdk-prebuilt.lock.json` 中的版本、地址和压缩包摘要，以及 `sources.lock.json` 中的源代码、许可证和工具链锁。使用未发布的同修订 SDK 候选时，先用 `fetch-media-sdk.py consume-candidate` 和来自该构建任务的独立摘要离线提取。复建会核对来源、目标、配置、头文件、库架构和文件清单。仅有媒体源码包或测试运行库无法完成这一步。

## 核对 Next Dev 测试包

先在干净检出上准备好锁定工具链、依赖缓存和新的仓外输出目录名。下例使用 macOS arm64，`$COMMIT` 必须是当前完整提交，`$VERSION` 必须匹配工作区，`$BUILD` 为 1 至 65535 的构建号。准备阶段从媒体锁指定的发行包取得完整 SDK 并核对压缩包摘要，解出 `prefix/` 和 `compliance/`，包括原始许可、声明和对应源码归档。下载步骤与离线构建分开。

```sh
python3 -B scripts/release/package.py --next-dev \
  --commit "$COMMIT" --version "$VERSION" --build "$BUILD" \
  --target macos-arm64 --sdk "$SDK" --sdk-manifest-sha256 "$SDK_MANIFEST_SHA256" \
  --output "$OUT"
```

- macOS 两个架构各用自己的 SDK，Intel 使用 `macos-x86_64`。从同一应用目录生成 ZIP 与 DMG，运行 `hdiutil verify`。重写动态库路径和移除调试映射会破坏 Apple Silicon 所需的代码目录，脚本仅在本地用 `codesign --sign -` 重建这些目录。没有 Developer ID、公证或交付资格。
- Windows 使用 `windows-x86_64`。默认只生成 ZIP，另加 `--windows-setup` 调用预装的 Inno Setup 6 生成当前用户安装器。可按需用 `--open-with mp4 --open-with png` 提供未勾选的安装选项。ZIP 不写注册表。打包脚本只检查安装器的输入和生成文件，未运行安装器。
- Linux 使用 `linux-x86_64`，省略两个 SDK 参数，依赖系统的 libmpv 和 PDF 运行库。解开 `.AppDir.tar.gz` 后执行目录内的 `./AppRun`。另加 `--appimage-runtime "$RUNTIME" --appimage-runtime-sha256 "$RUNTIME_SHA256"` 生成 AppImage。须事先准备 squashfs-tools 和独立核实的 AppImage/type2-runtime 20251108 x86_64 文件。脚本检查 ELF 边界，用 `unsquashfs` 核对整棵目录和权限。缺少 FUSE 时可以在空目录中执行 `./文件名.AppImage --appimage-extract`，再运行 `./squashfs-root/AppRun`。解包版手动更新。

输出中的 `artifacts/` 只含测试程序包。每种安装形式单独保存 `next-build.json` 和 `assembly.json`。同架构构建在隔离副本核对启动、更新关闭、便携资料初始化和重新打开，以及移走安装身份后拒绝启动。跨架构 macOS 构建将 `startup_checked` 记为 `false`。这些检查不覆盖安装后的实机播放、系统集成、FUSE 挂载或卸载。拿到测试包后保留应用根目录名称及内部文件。程序在选择资料前核对 Dev 身份、版本、构建号与提交。

使用开发包的便携模式时，在可写目录中运行程序并添加 `--portable --init-profile`，随后用 `--portable --verify-profile` 核对，日常启动添加 `--portable`。程序在 `Iris Next Dev.app`、Windows 的 `Iris Next Dev` 程序目录或 Linux 的 `Iris Next Dev.AppDir` / `squashfs-root` 同级创建 `iris-next-dev-data/iris-next-portable`。Windows 安装版还会确认程序目录在当前用户的 `LOCALAPPDATA/Programs` 下。AppImage 挂载点无法证明原始镜像的位置，使用便携资料前须先解包。目标已占用时初始化会停止。移动或删除程序时保留独立的资料目录。

在上文的 `rebuild.py --build` 命令中追加 `--dev-build "$OUT/dev-build.json" --dev-build-sha256 "$DEV_BUILD_SHA256"`，使用独立保存的回执摘要，另行核实同一修订的源码归档。复建脚本会比对源码清单、工具链、原始宿主架构与 SDK 摘要，按原 Dev 构建号和提交编译，再比较两个程序在重定位前的 SHA-256。原生构建输出在 `target/release/`。差异会导致命令失败，保留文件供复核。这份回执不授予签名、自动更新或发布权限。

Next Dev 的初次编译和归档复建都从 Cargo 实际解析的清单确定路径。写入程序的源码位置统一使用 `/iris`，生成文件使用 `/iris/target`，依赖使用 `/cargo/deps/名称-版本`。这些是编译器记录的路径，无需创建同名目录。复验时分别选用不同的源码位置与构建目录，比较两个程序的完整字节，保留实际使用的 SDK 和系统工具版本。

macOS 的 Next Dev 构建不带调试信息。Apple 链接器生成 `LC_UUID` 时，原生依赖的调试映射可能仍含本机对象文件的绝对路径。等到链接后再删除映射，构建标识和首页签名摘要已经不同。两个构建入口都用 `-Wl,-S` 在链接时排除调试映射，保留内容相关的 UUID。此选项仅用于 macOS 测试包，常规发行保留原有调试设置。若工具链改变了生成顺序，须先用两个不同位置的完整构建确认字节一致，再移除此选项。

## 如何判定

在第二个独立干净环境再运行一次。分别保存工具及系统 SDK 的版本、获取来源、许可与摘要，比较两次 `target/<Rust 目标>/release/` 下的程序与原构建的 `unsigned/` 文件。逐项解释路径、时间戳、调试信息及链接顺序引起的差异。缺失构建输入、来源不明或差异无法解释时停止交付。

复建不生成原生缩略图组件、安装器、Linux AppImage 或正式插件包。另验插件所需的 Rust 提交、Wasm 目标和容器摘要见 `scripts/build-official-plugins.py`，Inno Setup 版本、地址及摘要见 `scripts/release/install-inno.ps1`。许可复核另需 cargo-deny 0.22.0、`deny.toml` 和受信的公告库快照。工具安装脚本可能联网，勿在离线复建时运行。

从解包后的 `source/` 目录运行 `python3 -E -S -B scripts/test_next_install.py`，可用临时样本核对独立装配、目录和模板。使用另行核实的同修订 CLI 运行 `iris-cli check --sdk-reference tests/fixtures/sdk`，可回放 0.0.3、0.0.9 和 0.0.10 的 JSON 样例。生成页面和工程文档不在这组样本中，`tools/cli/sdk_reference.py` 的完整文档比对需在原修订的全仓检出中执行。

核对两份原始内置包时，从本次复建的输出根目录（如 `cold-1/`）运行以下命令。用尚不存在的 `frozen` 目录保存副本，与 `source/` 分开。工具会拒绝含 `..` 的路径和重定向目录。

```sh
python3 -E -S -B source/scripts/official_packages.py prepare frozen
python3 -E -S -B source/scripts/official_packages.py verify frozen
```

核对两次报告的 `static_archives`、`index_sha256` 和 `source_sha256`。两份内置包完整时，缺少正式签批仍会显示 `readiness: blocked`。另行核对六个候选时，使用 `verify-candidates 目录 --index-sha256 独立保存的摘要`。归档保留 WebDAV 脚本和声明、四份待选插件工程与 `crates/iris-plugin-host/examples/distribution.rs`。候选检查不授予安装权限。

### 离线重建四份按需插件

这一步另需锁定工具链的 `wasm32-unknown-unknown` 目标和四份独立的 Cargo 锁。它们当前共用 11 个注册表依赖，其中 `memchr 2.8.4` 未包含在桌面依赖归档中。按[查看器锁文件](../../tests/fixtures/learning/document-viewer/Cargo.lock)及其余三个项目的锁核对 crates.io 来源、版本和校验值。缺项时停止，不能用桌面锁中的版本替换。

在准备机上从同一修订执行下列命令。将 `GUEST_HOME` 设为仓外尚不存在的绝对路径。依赖已缓存时可附加 `--offline`。独立保存依赖目录的文件清单和归档摘要。

```sh
mkdir "$GUEST_HOME"
cargo vendor --locked --versioned-dirs \
  --manifest-path tests/fixtures/learning/document-viewer/Cargo.toml \
  --sync tests/fixtures/learning/culling/Cargo.toml \
  --sync tests/fixtures/learning/highlights/Cargo.toml \
  --sync tests/fixtures/learning/notebook/Cargo.toml \
  "$GUEST_HOME/deps" > "$GUEST_HOME/config.toml"
```

在复建机上核对每份 `.cargo-checksum.json` 中的包摘要与文件摘要，将配置中的 `directory` 指向复建机的 `$GUEST_HOME/deps` 绝对路径。另取一份已核实的 Iris 源码归档单独解包，避免继承桌面复建生成的 `.cargo/config.toml`。在这份源码的根目录执行以下命令。`GUESTS` 是新的仓外绝对路径，`PIN` 来自相同构建环境的独立记录。

```sh
CARGO_HOME="$GUEST_HOME" CARGO_NET_OFFLINE=true python3 -E -S -B scripts/official_packages.py assemble "$GUESTS"
python3 -E -S -B scripts/official_packages.py verify-candidates "$GUESTS" --index-sha256 "$PIN"
```

不同主机的独立重建结果要分开记录。未签名联调时，Ubuntu x86_64 在两个独立目录中组装，逐字节核对六个归档及索引。四个原生目标共用核对后的同一批归档和独立记录的索引摘要。其他主机重建的包不能替换其中任何一份。

### 从桌面源码回放插件测试

还可在同一输出根目录下复验源码是否足以运行插件测试。以下 POSIX 示例接在 `--metadata` 后执行，沿用本次新建的 Cargo 主目录和目标目录。在 `source/` 内运行测试，确保它们能读到示例的实际清单、脚本和资源。缺一份示例或依赖时应先修正归档输入，不能从工作检出拷贝补齐。

```sh
(
  export CARGO_HOME="$PWD/cargo-home" CARGO_TARGET_DIR="$PWD/target"
  export CARGO_NET_OFFLINE=true RUSTUP_AUTO_INSTALL=0
  cd source && cargo test --frozen -p iris-plugin-host --test bundled_runtime
)
```

只有在专用测试系统上才能运行原有 `scripts/check-windows-installer.py` 的安装、重装和卸载检查。macOS 磁盘映像、平台签名、公证、真实媒体播放及 Next 的独立安装身份须分别验证。缺少外部工具、样片、来源、版本、摘要或实际复测记录时，保留缺项，不得宣称完整离线复测、逐字节复现或正式验收通过。
