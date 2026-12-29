# Iris 离线作者工具

安装独立的 `iris-cli` 后，在自己的空目录里使用。以下示例只创建本地文件，不安装插件，不启动播放器。

## 从单文件或配置开始

```sh
iris-cli create --template js mark.js
iris-cli check mark.js
iris-cli create --template config review
iris-cli lint review
iris-cli check review/plugin.json
```

`create` 要求父目录已存在且目标尚未占用。已有文件、同名空目录和符号链接都会使创建失败。单文件目标必须以 `.js` 结尾。以短横线开头的路径放在 `--` 后。

| 模板 | 输出 | 可改动的内容 |
| --- | --- | --- |
| `js` | 一个 JS 文件 | 修改首行 ID 和命令名。保留唯一的 `// @iris` 声明及 `activate` 导出。 |
| `config` | 目录中的 `plugin.json` | 修改 V2 工作区预设名称或 `preset.playback.seek_step`。初始步长为 5 秒。 |
| `ts`，默认 | `main.ts` 和锁定文件 | 使用类型标注编写同一按钮命令。 |
| `jsx`、`tsx` | `panel.jsx` 或 `panel.tsx` 和锁定文件 | 修改按钮的 `label` 或三个槽位的顺序。 |

配置模板使用已发布的 Plugin API。单文件头、示例命令和 UI 模板沿用离线示例，不能据此推断播放器已支持安装脚本。检查器不调用脚本入口。修改声明不产生实际授权。

## 离线检查脚本工程

先用 `iris-cli --version` 查看工具要求。准备可信的本机 Deno 2.9.9 稳定版，内置 TypeScript 6.0.3。将下列绝对路径换成本机安装位置。只有显式提供 `--deno` 才会启动外部工具。不要使用作者工程内附带的可执行文件。

```sh
iris-cli create notes
iris-cli create --template tsx controls
iris-cli lint --deno /opt/bin/deno notes
iris-cli check --deno /opt/bin/deno controls
iris-cli fmt --check --deno /opt/bin/deno controls
iris-cli fmt --write --deno /opt/bin/deno controls
```

- 不带 `--deno` 时，单文件 JS 只查声明与开头的导出。配置和解包目录会检查实际声明、视图、默认翻译与资源引用。`check` 还核对 Wasm 文件及版本头。
- 提供 `--deno` 后，脚本的 `lint` 使用 Deno 解析器和工具内置规则。`check` 额外对 TS、TSX 做类型检查，在临时目录把 TS、JSX、TSX 转为 JS。UI 模板在转换前后都提取按钮和槽位字面量，复用配置示例的语义检查。表达式生成的控件不在本次支持范围内。
- 这些模板不含第三方依赖。TS、JSX 和 TSX 工程必须保留生成的 `.deno-version`、`deno.json` 和 `deno.lock`。缺少锁、修改了工具配置或版本不符时，请先在新目标生成同版模板，再人工比较。检查器不会补锁、联网、读取用户缓存或加载项目插件。
- `fmt` 默认为只读检查，只处理选中的源文件或主清单。显式 `--write` 才会在校验新旧内容后替换原件。锁定文件和其它资源保持原样。出现格式错误、拒绝写入、工具不可用或已检测到的并发修改时，先复核诊断。请避免在写入期间同时编辑文件。

标准输出为 JSON。退出码 0 表示当前范围通过，1 表示校验失败、格式差异或操作被拒绝，2 表示命令用法有误。`scope` 给出实际检查范围。错误字段、原因、建议及可用的行列位于 `diagnostics`。

本入口覆盖无外部依赖的入门模板，格式化使用指定版本的 Deno。完整工程的 Prettier、ESLint 与独立 `tsc` 流程、运行时权限执行、归档验签和发布仍需单独验证。

## 在终端预览并跟随保存

在第一节创建的 `review` 工程里改动预设的名字或步长，就能在下一次有效保存后看到新结果。配置预览不依赖外部工具。

```sh
iris-cli dev --plain review
iris-cli dev --plain --watch 60 --stop-file stop-preview review
iris-cli dev mark.js
iris-cli dev --watch 30 --deno /opt/bin/deno controls
```

`preview` 与 `dev` 等价。默认只预览一次。配置预览显示预设、命令、主工作台初始页的文本、按钮和滑块，并使用默认语言。示例中的媒体长 180 秒，从窗口 1 的 0 秒开始。单文件 JS 可只预览首行声明。监听 JS 或预览 TS、JSX、TSX 时必须指定已锁版本的本机 Deno。JSX 两种模板显示校验后的按钮、标签和顺序。临时目录须在工程以外。

- `--watch` 接受 1 到 120 的整秒，计时包含编译。每轮检查后至少间隔 250 毫秒。要提前停止，从另一终端在指定位置新建一个文件即可。CLI 只检查停止标记是否存在，保留该文件。再次监听请选一个尚不存在的标记。
- 默认每个事件输出一行 JSON。首次成功为 `ready`。完整候选通过后才会发出 `reloaded` 并增大 `revision`。控件 ID 和角色相同才沿用焦点。重复错误不会刷屏。
- 翻译缺失、类型错误、插件身份变化、权限扩大或新增网络范围都会产生 `rejected`。若之前已经成功，`preview` 仍显示上一版。修复到原内容会发出 `restored`。结束时 `stopped` 附带 `timeout` 或 `cancelled`。尚无成功版本或最后仍有错误时退出码为 1。

终端只展示已校验的声明和离线样例，不执行提交的 JS、Wasm 或动作，不授予权限，不接入播放器、日常资料或网络。这里只能检查显示文本、控件角色、顺序和拟定焦点。原生窗口、键盘操作、朗读、草稿和供流实例仍需宿主另验。

## 在作者 CI 中检查预期落点

没有主仓时可使用随工具提供的版本参考目录。下例中的 `example-reference` 是从仓内导出后带到作者工程外的目录，也可用仓内的 `tests/fixtures/sdk`。

```sh
iris-cli check --sdk-reference example-reference
iris-cli dev --plain --sdk-reference example-reference review
iris-cli test --expect-position 124.75 --sdk-reference example-reference review
```

`check --sdk-reference` 读取 0.0.3、0.0.9 和 0.0.10 的清单。0.0.9 的命令和事件用于检查定位单位、权限、未知可选事件、窗口和代次。0.0.10 的实验样本用于检查查看器输入、分段读取和显示结果。检查只读取这些 JSON，不打开用户资源，也不核对生成页和源文件摘要。

示例窗口 2 请求 120 秒，实际完成事件位于 119.75 秒。默认步长 5 秒对应下一目标 124.75 秒。把步长改为合法的 10 秒后，`check review` 仍通过，上述 `test` 会定位到 `preset.playback.seek_step` 并退出 1。运行 `iris-cli dev --sdk-reference example-reference review` 可查看 `sample_seek_target_seconds`。不带参考目录时可直接用 `iris-cli test --expect-position 5 review`。这项断言只比较离线预览的目标秒数，未测量真实媒体的跳转结果。

## 创建和回读本地包

在独立空目录中操作。输出目录必须尚不存在。通过独立复核取得归档的 64 位十六进制 SHA-256 并赋给 `REVIEWED_SHA256`。

```sh
iris-cli create --template config review
iris-cli check review
iris-cli pack --out candidate review
iris-cli check candidate/demo.review-v0.0.1.irisplugin
iris-cli check --sha256 "$REVIEWED_SHA256" candidate/demo.review-v0.0.1.irisplugin
iris-cli preview --plain --sha256 "$REVIEWED_SHA256" candidate/demo.review-v0.0.1.irisplugin
iris-cli test --expect-position 5 --sha256 "$REVIEWED_SHA256" candidate/demo.review-v0.0.1.irisplugin
```

`pack` 按路径排序，固定 ZIP 时间与权限，收取 V2 清单、声明的 Wasm 入口和普通资产，同时生成 `SHA256SUMS`。本地回读只接受单盘、无注释、非 ZIP64 的 Stored ZIP。脚本模板仅作开发预览，Wasm 只查版本头。省略摘要时 `check` 返回 `digest_matched=false`，归档预览和行为测试必须提供摘要。

即使没有源码目录或定位预设，也能用 `preview` 查看归档里声明的按钮、默认翻译和焦点。去掉 `--plain` 可同时读取 JSON 中的 `archive` 校验报告和 `preview` 结果。需要用参考落点时，在文件名前加 `--sdk-reference example-reference`。归档只做单次预览，不能使用 `--watch` 或 `--deno`。摘要不符、存在 Wasm 入口或请求超出离线预览范围的权限时不会展示控件。

- 配置模板的最低 API 仍是 0.0.9。使用 [0.0.10 查看器实验](../../tests/fixtures/sdk/0.0.10/zh-Hans.md)时，需显式声明 `viewer`、`read_selected_resource` 和 `plugin.wasm`。用 `iris-cli --version` 核对检查器的 `api_version`，以归档报告的 `minimum_api` 核对插件要求。
- 在 `plugin.json` 顶层加入 `"dependencies": []` 可复现草稿和交付检查的区别。`lint` 允许空占位，`check` 和 `pack` 会指出这个键。没有条目时省略 `dependencies`、`delivery_contracts` 和 `viewport_gestures`。`permissions: []` 仍可用于不请求权限的模板。
- `check review` 只检查声明、引用和入口。`pack` 与归档回读还会检查未引用的资产。`assets/` 算第 1 层，最多 16 层目录。清单、入口、文件和目录共用 1024 项上限，ZIP 省略的父目录也占一项。

本地结果始终显示 `UNVERIFIED`、`publishable=false` 和 `signed=false`。它不执行作者代码、安装或发布。正式交付还须由对应版本的独立校验器检查同一归档并经过审核。

### 更新前对照两份本地包

从独立复核记录取得旧包和候选包各自的归档摘要。把两个本地文件放在当前目录并分别命名为 `previous.irisplugin`、`candidate.irisplugin`。文件名不参与插件身份判断。

```sh
iris-cli check --against previous.irisplugin --against-sha256 "$PREVIOUS_SHA256" \
  --sha256 "$CANDIDATE_SHA256" candidate.irisplugin
```

两份原件都按单包规则在内存中检查。缺少任一摘要是用法错误。归档损坏、摘要不符或插件 ID 不同会停止比较，旧包错误的 `field` 以 `against.` 开头。顶层仍是候选包的静态检查结果，`comparison` 列出变化。

- `permissions.added` 和 `permissions.removed` 是新增和移除的请求。`grants: []` 表示工具未授权。即使权限列表相同，也要查看 `scope_fields_changed` 中的网络、文件、订阅等声明变化。这里只列字段名，不打印具体地址或文件路径。
- `contributions` 按种类和标识列出新增、移除和声明已变的命令、面板、依赖等。`previous.minimum_api` 对照顶层 `minimum_api`。`previous_api_satisfies_candidate` 只判断旧包要求的最低 API 能否满足新声明，不证明旧宿主实际运行成功。
- `same_version_different_bytes=true` 表示同一版本换了归档内容，须单独复核。静态检查成功不证明来源连续、签名有效或允许更新。Wasm 和资产内容仍需独立检查。

单包 `check` 也会给出 `contributions` 和 `preview_blocker`。例如声明 `annotations` 的配置包可能通过检查，但 `preview_blocker.field` 会指出 `permissions`，终端预览会拒绝它。`preview_blocker=null` 仅表示声明未触发预览限制。允许预览时，`--plain` 会列出请求的权限并注明未授权。

### 使用独立构建目录中的 Wasm

对清单已声明 `"entry": "plugin.wasm"` 的工程，可直接选择构建结果，保留原项目目录。以下示例使用影音纪要的旧工程。请将 `WASM_SHA256` 设为独立核对过的该模块摘要，`ARCHIVE_SHA256` 设为打包后另行核对的归档摘要。

```sh
iris-cli pack --out candidate --wasm build/iris_example_minutes.wasm \
  --wasm-sha256 "$WASM_SHA256" minutes
iris-cli check --sha256 "$ARCHIVE_SHA256" candidate/example.minutes-v0.0.1.irisplugin
```

`--wasm` 与 `--wasm-sha256` 必须同时给出。工程已有 `plugin.wasm` 时，省略这两个参数。两处同时提供会拒绝打包。CLI 不调用 Cargo。`wasm_digest_matched` 只说明选中的模块字节匹配，归档摘要由 `digest_matched` 单独报告。包仍须按既有流程核验来源和签名。

维护者可用[离线重打包测试](tests/legacy_pack.py)复验[锁定的 11 个 Wasm 示例](tests/legacy_build.py)。在有冻结 Git 对象的主仓中运行，`LOCK_SHA256` 取自独立复核的候选目录 `SHA256SUMS` 文件。

```sh
python3 -B tools/cli/tests/legacy_pack.py --cli /opt/bin/iris-cli \
  --wasm-examples /work/rebuilt-examples --wasm-lock-sha256 "$LOCK_SHA256" \
  --validator /opt/iris/0.0.10/validate-manifest
```

测试每次在临时目录重打包，逐文件比较清单、资源和模块，再用新归档摘要回读。原候选和新 ZIP 的摘要分别记录。省略 `--validator` 时 `sdk_checked` 为 `false`。此项不执行插件，不签收安装和交互。

## 在主仓外创建查看器

查看器实验使用[独立 Rust 起步工程](templates/viewer.md)。请从可信的 SDK 提供方取得已导出的 `viewer-starter` 目录、匹配的 `iris-cli` 和离线依赖。复制整个工程，在副本中编辑 `plugin.json`、`src/lib.rs` 和 `src/tests.rs`。工程自带公开 API、SDK 源码、依赖锁和三版参考，无需检出主仓。`iris-cli create` 的配置和脚本模板不生成 Wasm。

在副本目录中，先运行 `iris-cli check --sdk-reference reference` 和 `iris-cli lint .`。按工程内的 `README.md` 运行离线测试、构建 Wasm 并复制为 `plugin.wasm`，再运行 `iris-cli check .` 与 `iris-cli pack --out candidate .`。起步示例通过文件首部识别无扩展名的两行文本。它不覆盖冻结后由独立作者选择的未知格式。

## 在主仓外构建媒体笔记和高能片段

维护者运行 `python3 -B tools/cli/sdk_reference.py --export-learning learning`，目标可以是新目录或已有空目录。把整个目录交给作者，按其中的 [README](templates/learning.md) 离线构建。两个示例保留各自的源码、清单与依赖锁，共用随附的公开 SDK 和校验器源码。另需预先安装编译工具和锁定的第三方依赖。示例不代表官方发行或安装授权。

## 在主仓外对照 SDK

将 [author_archive.py](tests/author_archive.py) 单独复制到空目录，准备可信的预编译程序和下文导出的 `example-reference`。将示例中的绝对路径换成本机路径。只使用 Python 标准库和 CLI 时，可单独运行第一条命令。

```sh
python3 -B author_archive.py --cli /opt/bin/iris-cli
python3 -B author_archive.py --cli /opt/bin/iris-cli \
  --validator /opt/iris/0.0.10/validate-manifest \
  --legacy-validator /opt/iris/0.0.9/validate-manifest \
  --sdk-reference /opt/iris/example-reference
```

第一条会在临时目录里预览单文件 JS，确认脚本不能当作 V2 包打包。接着打包配置、删除源码，对照归档与源码预览，替换同 ID、同版本包的权限后用原摘要复查，检查、预览和行为测试都应拒绝替换件。

第二条还会把同一份归档中的文件交给两个校验器。两者都应接受 0.0.9 时间笔记，只有 0.0.10 候选应接受查看器实验。两份样本使用公开清单和合成的八字节 Wasm 文件头，只验证打包与声明。即使摘要一致，这些带 Wasm 入口的包也不能在终端预览。

双版本复验成功时，`sdk_checked`、`legacy_sdk_checked`、`reference_checked` 均为 `true`。省略可选输入时对应项为 `false`。显式传入缺失或版本错配的校验器会使复验失败。

在第二条命令中把 `--sdk-reference /opt/iris/example-reference` 换成 `--viewer-project /work/my-viewer`，可再复核已经构建的查看器起步工程。脚本会读工程的 `reference/`，在临时目录打包真实的 `plugin.wasm`，检查归档只含入口和清单，复验权限、版本、文件特征及替换入口的反例。若 Wasm 仍含常见本机目录，请按工程说明启用路径重映射再构建。`viewer.archive_sha256` 和 `viewer.wasm_sha256` 对应查看器，顶层 `sha256` 仍对应配置夹具。脚本不构建或执行插件。

每份工程使用独立的新 `build/` 目录，避免同名 Rust 库复用旧输出。自检会比对当前工程的构建结果与 `plugin.wasm`，不一致时停止。无本地构建目录时可检查预编译入口，报告中的 `viewer.build_output_matched` 为 `false`，无法据此判断源码与入口是否一致。

## 测试

```sh
cargo test --locked -p iris-cli
python3 -B tools/cli/tests/offline.py --cli /opt/bin/iris-cli --deno /opt/bin/deno
```

第一条覆盖解析、创建冲突、版本锁、缺授权、参考回放、行为断言及监听过程中的翻译缺失、焦点保留、权限扩张、恢复和停止。第二条需要显式选择两个现成的本地程序，在隔离目录检查五种模板、写入前后的字节、类型错误、缺失名称、非授权命令、导入和版本锁错误。它还会在真实 TSX 保存过程中制造编译错误，确认保留上一版并在修复后更新。

## 版本参考与兼容检查

维护者从主仓运行以下离线检查。分发给作者的[版本索引](../../tests/fixtures/sdk/README.md)可单独阅读，包含中英文页面、绑定和原始 JSON 样本。

```sh
python3 -B tools/cli/sdk_reference.py
python3 -B scripts/test_sdk_reference.py
cargo test --offline --locked -p iris-cli --test sdk_reference
```

第一条只读核对三个定位方法的公开 Rust 包装函数、命令字段、授权、SDK 锁、示例清单、文档引用和生成字节。发生差异时输出首个文件、字段及可用行号。检查只覆盖列出的公开方法。已锁定片段发生变化时需要人工判断兼容性。改动非相关原生界面或单独增加未收录的辅助方法，不会自动扩充稳定参考。

第二条制造单位变更、错误窗口、过早通知、取消失效、权限探测错误、提前弃用、旧链接损坏和翻译过时等反例。第三条用真实 CLI 和 `iris-api` 检验原样清单、可选依赖、必需授权、未知事件、单位和落点。对 SDK 的独立验证另有以下入口。

```sh
python3 -B tools/cli/sdk_reference.py --emit example-reference
python3 -B tools/cli/sdk_reference.py --snapshot example-reference
python3 -B tools/cli/sdk_reference.py --export-example example-consumer
cargo test --offline --locked --manifest-path example-consumer/Cargo.toml --lib
python3 -B tools/cli/sdk_reference.py --export-viewer viewer-starter
python3 -B tools/cli/tests/test_viewer_starter.py
python3 -B tools/cli/tests/test_learning_starter.py
```

上面三个导出命令要求目标目录尚不存在。`--emit` 生成参考，`--export-example` 生成独立 Rust 测试工程。`--export-viewer` 提取同一套公开 SDK、锁定依赖和查看器示例，生成可编辑的插件工程。最后两条测试独立目录结构、依赖锁和保护已有文件的行为。导出不调用 Cargo。构建需要本机已备齐锁中的依赖。运行 `tests/offline.py` 时还会把相同命令样本交给 TypeScript 检查，并验证误用毫秒的反例。

原始 0.0.3 清单来自 Iris v0.0.43。0.0.9 示例使用时间笔记插件。异步任务的取消与定位完成分别验证。源码摘要用于标记需要复核的改动，静态检查的 `runtime_tested` 始终为 `false`。旧版二进制重放、真实播放器的事件时机、迁移通知与紧急停用审批仍需独立验证。
