# Iris 离线作者工具

安装独立的 `iris-cli` 后，在自己的空目录里使用。以下示例只创建本地文件并在受限沙箱内检查或执行脚本，不安装插件，不启动播放器。

## 从单文件、计数脚本或配置开始

```sh
iris-cli create --template js mark.js
iris-cli check mark.js
iris-cli create --template counter counter
iris-cli check counter
iris-cli dev --invoke counter.increment counter
iris-cli test counter
iris-cli create --template config review
iris-cli lint review
iris-cli check review/plugin.json
```

`create` 要求父目录已存在且目标尚未占用。已有文件、同名空目录和符号链接都会使创建失败。`js` 和 `viewer` 单文件目标必须以 `.js` 结尾；`counter` 传入 `.js` 路径时生成单文件 `counter.js`，传入目录名时生成包含 `plugin.json`（`"entry": "plugin.js"`）与 `plugin.js` 的独立 V2 脚本工程。以短横线开头的路径放在 `--` 后。

| 模板 | 输出 | 外部工具 | 可改动的内容 |
| --- | --- | --- | --- |
| `js` | 一个 JS 文件（`mark.js`） | 无 | 修改首行 `// @iris` 声明及 `activate` 导出。 |
| `viewer` | 一个 JS 文件（`pages.js`） | 无 | 修改文件选择规则与 `open(view)`，把选定样本排成只读文本块。 |
| `counter` | 目录（`plugin.json` + `plugin.js`）或单文件 `.js` | 无 | 每窗独立媒体计数（从 1 开始、跳转保留、重开重置）、交互按钮 `onClick` 回调与无障碍标签。 |
| `config` | 目录中的 `plugin.json` | 无 | 修改 V2 工作区预设名称或 `preset.playback.seek_step`。初始步长为 5 秒。 |
| `ts`，默认 | `main.ts` 和锁定文件 | `--deno` | 使用类型标注编写命令，离线转译为干净 ES JS。 |
| `jsx`、`tsx` | `panel.jsx` 或 `panel.tsx` 和锁定文件 | `--deno` | 使用轻量 JSX（`createElement` / `Fragment`，零 React/DOM）编写语义面板与交互回调。 |

`lint` 和 `check` 严格保持 `runtime_executed: false`：只做静态清单、资源、Wasm 段结构以及 `iris-script` 语法与沙箱 AST 编译校验（`CompiledModule::compile`），绝不执行提交的脚本。已打包的 `.irisplugin` 脚本归档在 `check`、`dev` 和 `test` 阶段同样无需 Deno。

## 用自己的样本预览脚本查看器

在空目录中生成一个查看器。下面的命令只使用合成文本。成功的预览与测试会输出页面正文，请勿使用私人资料。

```sh
iris-cli create --template viewer pages.js
iris-cli check pages.js
iris-cli dev pages.js
printf '1\nFirst line\n\n2\nSecond line\n' > sample.srt
iris-cli preview --plain --sample-file sample.srt pages.js
iris-cli test --sample-file sample.srt pages.js
iris-cli build --out built pages.js
iris-cli dev --sample-file sample.srt --invoke open built
iris-cli pack --out candidate pages.js
```

首行的 `contributes.viewers` 只接受一个查看器。保留 `read_selected_resource` 和 `intents: ["view"]`。把 `"extensions":["srt"]` 换成 `"magic_hex":"424f4f4b23"` 后，可用 `printf 'BOOK#First page' > sample` 和 `iris-cli dev --sample-file sample pages.js` 预览无扩展名的文本。声明文件头后必须匹配它，即使扩展名吻合也不能跳过。省略样本时只提供内置的双段 SRT，格式不符会在执行前拒绝。

`dev`、`preview` 和 `test` 可给单文件、构建目录和已核对摘要的脚本归档指定一个非空、非链接的本地样本，最多 4 MiB。`--watch` 固定本次打开的内容，更换样本需重启命令。`dev --no-grants` 在读取样本前拒绝。脚本只收到本次 `open(view)` 的顺序文本读取能力，拿不到路径。每次重开从头读取，返回后关闭实例。

`view.resource.readText({maxBytes: 16384})` 按 UTF-8 字节限额取下一段，末尾返回空串。首次读取要容纳完整文件头。一次打开累计最多 8 块，每块最多 1 MiB，总计 4 MiB。必须实际读取资源，并返回非空纯文本、`{title: "Page", body: text}` 或模板中的文本列表。页面正文含块间空行最多 32 KiB，编码后的整条回复最多 64 KiB。交互控件请放在面板中。

## 离线检查、构建与转译脚本工程

先用 `iris-cli --version` 查看工具要求。准备可信的本机 Deno 2.9.9 稳定版，内置 TypeScript 6.0.3。将下列绝对路径换成本机安装位置。只有显式提供 `--deno` 才会启动外部工具。不要使用作者工程内附带的可执行文件。

```sh
iris-cli create notes
iris-cli create --template tsx controls
iris-cli lint --deno /opt/bin/deno notes
iris-cli check --deno /opt/bin/deno controls
iris-cli fmt --check --deno /opt/bin/deno controls
iris-cli fmt --write --deno /opt/bin/deno controls
iris-cli build --out built --deno /opt/bin/deno controls
iris-cli pack --out dist --deno /opt/bin/deno controls
```

- `config`、`js`、`viewer`、`counter` 与已构建的 `plugin.js` 工程全程无需 `--deno`。`check` 与 `lint` 直接通过内建 `iris-script` 静态校验语法、导出入口与禁用全局（`Deno`、`fetch`、`__proto__` 等），`runtime_executed` 始终为 `false`。
- 提供 `--deno` 后，`ts`、`jsx`、`tsx` 的 `lint` 使用 Deno 解析器和工具内置规则。单文件 TS 的 `lint` 还会转译后核对真实入口。`check`、`build`、`pack` 额外对 TS、TSX 做离线类型检查，并利用 Deno 内建发射器在隔离临时目录转为干净 ES JS（`createElement` / `Fragment`，零自研 TS 编译器、宿主运行时零 Deno 依赖），随后交给 `iris-script::CompiledModule::compile` 静态复核。
- 这些模板不含第三方依赖。TS、JSX 和 TSX 工程必须保留生成的 `.deno-version`、`deno.json` 和 `deno.lock`。缺少锁、修改了工具配置或版本不符时，请先在新目标生成同版模板，再人工比较。检查器不会补锁、联网、读取用户缓存或加载项目插件。
- `fmt` 默认为只读检查，只处理选中的源文件或主清单。显式 `--write` 才会在校验新旧内容后替换原件。锁定文件和其它资源保持原样。`fmt` 先执行校验再比较格式。给单文件使用 `--deno` 时，`TMPDIR`（Windows 的 `TMP`、`TEMP`）要指向现有可写、位于源文件父目录之外的目录。Deno 原生 `fmt` 只检查格式，不能替代 `iris-cli` 的工具链、声明和 lint 校验。

标准输出为 JSON。退出码 0 表示当前范围通过，1 表示校验失败、格式差异或操作被拒绝，2 表示命令用法有误。`scope` 给出实际检查范围。错误字段、原因、建议及可用的行列位于 `diagnostics`。

## 在终端沙箱运行并热重载

```sh
iris-cli dev counter
iris-cli dev --invoke counter.increment --invoke counter.increment counter
iris-cli dev --no-grants counter
iris-cli dev --watch 30 --stop-file stop-dev counter
iris-cli dev --watch 30 --deno /opt/bin/deno controls
iris-cli dev --plain review
iris-cli dev --plain --watch 60 --stop-file stop-preview review
```

`preview` 与 `dev` 等价。默认运行一次：

- **脚本工程与脚本归档（`js`、`viewer`、`counter`、`plugin.js` 包、带 `--deno` 的 `ts`/`jsx`/`tsx` 以及带 `--sha256` 的脚本 `.irisplugin`）**：在真实的 `iris-script::ScriptInstance` 沙箱内运行，输出 `runtime_executed: true`。执行 `activate` / `run` / `render_panel` / `open`，核验每个控件的非空无障碍名称与语义角色，并通过 `--invoke <control_id|entry>` 触发真实交互回调或宿主命令。默认仅授予声明的本地沙箱权限；可通过 `--grant <cap>` 精确收窄或通过 `--no-grants` 验证未授权拒绝（`field: "permissions"`，零宿主副作用）。`js`、`viewer` 和 `counter` 的 `--watch` 无需 Deno。
- **纯配置工程（`entry: null`）**：保持声明式离线预览（`runtime_executed: false`、`grants: []`），不启动外部工具。
- **`--watch` 热重载**：接受 1 到 120 的整秒，每轮间隔约 250 毫秒；在另一终端创建 `--stop-file` 即可干净停止。
  - 合法编辑重新编译并实例化新的 `ScriptInstance`，发出 `reloaded` 并递增 `revision`，按相同控件 ID 与角色保留焦点。
  - 语法错误、类型错误、转译失败、缺失无障碍名称、插件 ID 变更或**权限扩张**（新增会话初始未批准的权限）均会发出 `rejected`，同时**保留上一次通过检查的页面或交互实例**。恢复原内容后发出 `restored`。

## 运行沙箱行为测试与作者 CI 检查

### 真实沙箱脚本测试（`runtime_executed: true`）

```sh
iris-cli test counter
iris-cli test counter.js
iris-cli test --deno /opt/bin/deno controls
iris-cli test --sha256 "$REVIEWED_SHA256" dist/demo.counter-v0.0.1.irisplugin
```

针对脚本文件、脚本工程或已打包的脚本 `.irisplugin` 归档，不传 `--expect-position` 时直接执行真实 `iris-script` 沙箱测试套件（`runtime_executed: true`），完整覆盖：

1. **授权前拒绝（`permission_refusal_before_grant`）**：零授权实例调用入口与回调，确认拒绝执行且零宿主副作用。
2. **语义控件与交互执行（`semantic_controls_and_execution`）**：核验所有控件的非空无障碍标签、语义角色与回调重渲染。
3. **双窗独立媒体计数（`dual_window_media_state`）**：窗口 1 与窗口 2 各自从 1 开始独立递增，同次加载内跳转保留计数，重开后重置为 1 且互不干扰。
4. **关窗后迟到回调拒绝（`late_callback_after_close`）**：关闭窗口 1 实例后触发旧回调必须返回 `ScriptError::Closed`，零宿主调用且不影响窗口 2。
5. **沙箱隔离探针（`sandbox_isolation`）**：验证死循环燃料中断（`StepLimitExceeded`）、堆/内存上限中断（`HeapLimitExceeded`）以及禁用全局与原型逃逸拦截（`Deno`、`fetch`、`__proto__`）。

脚本查看器在第 2 项校验实际读取与页面输出，在第 3 项执行 `dual_window_viewer`，检查两窗独立打开、关闭与重新读取。需要网络或密钥的插件请在受控宿主验证，终端预览与测试不会授予这些权限。

### 声明式定位预期与 SDK 参考回放

没有主仓时可使用随工具提供的版本参考目录。下例中的 `example-reference` 指包含三个版本和 README 的参考根目录。

```sh
iris-cli check --sdk-reference example-reference
iris-cli dev --plain --sdk-reference example-reference review
iris-cli test --expect-position 124.75 --sdk-reference example-reference review
```

`check --sdk-reference` 读取 0.0.3、0.0.9 和 0.0.10 的清单，保持 `runtime_executed: false`。示例窗口 2 请求 120 秒，实际完成事件位于 119.75 秒；默认步长 5 秒对应下一目标 124.75 秒。

## 创建和回读本地包

在独立空目录中操作。输出目录必须尚不存在。通过独立复核取得归档的 64 位十六进制 SHA-256 并赋给 `REVIEWED_SHA256`。

```sh
# 零外部工具打包 counter / js / config
iris-cli create --template counter counter
iris-cli check counter
iris-cli pack --out candidate counter
iris-cli check --sha256 "$REVIEWED_SHA256" candidate/demo.counter-v0.0.1.irisplugin
iris-cli dev --sha256 "$REVIEWED_SHA256" --invoke counter.increment candidate/demo.counter-v0.0.1.irisplugin
iris-cli test --sha256 "$REVIEWED_SHA256" candidate/demo.counter-v0.0.1.irisplugin

# 离线转译并打包 TS / JSX / TSX（成品 .irisplugin 后续无需 Deno）
iris-cli pack --out tsx-candidate --deno /opt/bin/deno controls
iris-cli check --sha256 "$TSX_SHA256" tsx-candidate/demo.panel-v0.0.1.irisplugin
iris-cli test --sha256 "$TSX_SHA256" tsx-candidate/demo.panel-v0.0.1.irisplugin
```

`pack` 按路径排序，固定 ZIP 时间（`1980-01-01 00:00:00`）与权限（`0644`），输出可复现的 Stored ZIP 与 `SHA256SUMS`。支持：

- 纯配置 V2 工程（`entry: null`）与 Wasm V2 工程（`entry: "plugin.wasm"`）。
- `counter` / `plugin.js` V2 脚本工程与单文件 `.js`（零外部工具）。
- 带 `--deno` 的 `ts` / `jsx` / `tsx` 工程（离线转译为 `plugin.js` + 规范 V2 `plugin.json`，`protocol: 2`、`abi: 2`、`api_version: "0.0.10"`、`version: "0.0.x"`、`entry: "plugin.js"`）。

`build --out <NEW_DIR>` 生成同构的未压缩 V2 目录（`plugin.json`、`plugin.js` 与 `SHA256SUMS`），同样零执行（`runtime_executed: false`）。归档严格互斥 `plugin.wasm` 与 `plugin.js`；`check` 与 `pack` 均通过 `iris_script::CompiledModule::compile` 静态校验 `plugin.js`，绝不执行脚本。

省略摘要时 `check` 返回 `digest_matched=false`，归档的 `dev`/`preview` 和 `test` 必须提供 `--sha256`。Wasm 归档不能在 `dev`/`test` 中执行；脚本归档在 `dev`/`test` 中以 `runtime_executed: true` 运行且无需 Deno。

- 配置模板的最低 API 仍是 0.0.9；脚本包使用 0.0.10；[0.0.10 查看器实验](../../tests/fixtures/sdk/0.0.10/zh-Hans.md)需显式声明 `viewer` 与 `read_selected_resource`。
- 在 `plugin.json` 顶层加入 `"dependencies": []` 可复现草稿和交付检查的区别。`lint` 允许空占位，`check` 和 `pack` 会指出这个键。
- `assets/` 算第 1 层，最多 16 层目录。清单、入口、文件和目录共用 1024 项上限。

只读远程来源脚本使用目录工程。`plugin.json` 声明 `source_provider`，其中的 `add_command_id` 必须引用已声明命令。`plugin.js` 同时导出 `browse(request)`。需要 `media_source` 和 `net_http`，仅在确需凭据时声明 `secrets`。`check`、`build` 和 `pack` 可离线静态核对，`dev` 和 `test` 拒绝授予网络能力。请在受控宿主中经用户授权后验证实际浏览。

本地结果始终显示 `UNVERIFIED`、`publishable=false` 和 `signed=false`。正式安装与发行仍需标准 Ed25519 签名与信任核验。

### 更新前对照两份本地包

从独立复核记录取得旧包和候选包各自的归档摘要。把两个本地文件放在当前目录并分别命名为 `previous.irisplugin`、`candidate.irisplugin`。文件名不参与插件身份判断。

```sh
iris-cli check --against previous.irisplugin --against-sha256 "$PREVIOUS_SHA256" \
  --sha256 "$CANDIDATE_SHA256" candidate.irisplugin
```

两份原件都按单包规则在内存中检查（`runtime_executed: false`）。顶层仍是候选包的静态检查结果，`comparison` 列出权限、贡献、作用域字段和最低 API 变化。

### 使用独立构建目录中的 Wasm

对清单已声明 `"entry": "plugin.wasm"` 的工程，可直接选择构建结果，保留原项目目录。以下示例使用影音纪要的旧工程。请将 `WASM_SHA256` 设为独立核对过的该模块摘要，`ARCHIVE_SHA256` 设为打包后另行核对的归档摘要。

```sh
iris-cli pack --out candidate --wasm build/iris_example_minutes.wasm \
  --wasm-sha256 "$WASM_SHA256" minutes
iris-cli check --sha256 "$ARCHIVE_SHA256" candidate/example.minutes-v0.0.1.irisplugin
```

`--wasm` 与 `--wasm-sha256` 必须同时给出。工程已有 `plugin.wasm` 或为脚本工程时拒绝组合。CLI 不调用 Cargo。

## 在主仓外创建查看器

按照[独立 Rust 起步工程](templates/viewer.md)准备完整工程、匹配的 `iris-cli` 与离线依赖。复制整个工程，在副本中编辑 `plugin.json`、`src/lib.rs` 和 `src/tests.rs`。工程自带公开 API、SDK 源码、依赖锁和三版参考，无需检出主仓。使用 `cargo test --offline --locked --lib --tests` 和 SDK 的 `MockHost` 回放 Wasm 查看器。脚本查看器使用上文的 `--sample-file`，用 `iris-cli check` 核对脚本声明。SDK 里的 Rust 清单校验示例要求查看器入口为 `plugin.wasm`。

## 在主仓外对照 SDK

将 [author_archive.py](tests/author_archive.py) 单独复制到空目录，准备可信的预编译程序和独立参考目录 `example-reference`。

```sh
python3 -B author_archive.py --cli /opt/bin/iris-cli
python3 -B author_archive.py --cli /opt/bin/iris-cli \
  --validator /opt/iris/0.0.10/validate-manifest \
  --legacy-validator /opt/iris/0.0.9/validate-manifest \
  --sdk-reference /opt/iris/example-reference
```

<!-- repository-only -->

## 维护者导出与复验

在主仓生成 Rust 起步工程时，提供可信 Cargo 的绝对路径可将锁定的第三方源码和本地配置一起导出。示例命令只读取已备好的依赖，锁不匹配或缓存缺项时停止。

```sh
python3 -B tools/cli/sdk_reference.py --export-viewer viewer-starter --vendor-cargo "$(command -v cargo)"
```

`--export-example` 也支持 `--vendor-cargo`。省略这个参数时不调用 Cargo，作者须自行备齐锁内依赖。交接前请在主仓外用完整副本复验，核对 `registry_vendored` 与实际交付内容。

维护者可用[离线重打包测试](tests/legacy_pack.py)复验[锁定的 11 个 Wasm 示例](tests/legacy_build.py)。

```sh
python3 -B tools/cli/tests/legacy_pack.py --cli /opt/bin/iris-cli \
  --wasm-examples /work/rebuilt-examples --wasm-lock-sha256 "$LOCK_SHA256" \
  --validator /opt/iris/0.0.10/validate-manifest
```

## 在主仓外构建媒体笔记和高能片段

维护者运行 `python3 -B tools/cli/sdk_reference.py --export-learning learning`，目标可以是新目录或已有空目录。把整个目录交给作者，按其中的 [README](templates/learning.md) 离线构建。

## 测试

```sh
cargo test --locked -p iris-cli
python3 -B tools/cli/tests/offline.py --cli /opt/bin/iris-cli --deno /opt/bin/deno
```

第一条覆盖静态校验、打包回读、零工具 `config`/`js`/`counter`/`viewer` 工作流、真实沙箱 `dev` 交互回调与权限拦截、零 Deno `--watch` 热重载（合法重载、语法错误回滚、权限扩张拒绝）、真实沙箱 `test`（双窗独立计数、关窗迟到回调拒绝、燃料/OOM/全局隔离）以及在检测到本机 Deno 2.9.9 时自动运行的 TS/JSX/TSX 离线转译与打包回放。第二条在隔离目录端到端验证七种模板、格式化、打包、沙箱测试与 TSX 热重载恢复。

## 版本参考与兼容检查

维护者从主仓运行以下离线检查。分发给作者的[版本索引](../../tests/fixtures/sdk/README.md)可单独阅读，包含中英文页面、绑定和原始 JSON 样本。

```sh
python3 -B tools/cli/sdk_reference.py
python3 -B scripts/test_sdk_reference.py
cargo test --offline --locked -p iris-cli --test sdk_reference
python3 -B tools/cli/tests/test_viewer_starter.py
python3 -B tools/cli/tests/test_learning_starter.py
```
