# Iris 插件规范与开发指南

**Iris Next 设计规范，待实现和验收。** 本节规定 Windows、macOS、Linux 桌面端的目标行为。下方的 [protocol 2 / ABI 2 现行实现基线](#iris-插件开发指南protocol-2--abi-2) 保留已发布接口、命令和示例。开发现行版本插件时请使用基线指南。Next 的清单片段、命令和代码均为接口示意，尚未冻结。

功能归属与首批名单见[产品范围](PRODUCT.md)，模块和状态所有权见[架构](ARCHITECTURE.md)，授权、凭据与隐私窗口见[隐私规范](PRIVACY.md)。[开发任务](TASKS.md)和[验收标准](ACCEPTANCE.md)分别记录实施顺序与通过条件。

## Next 插件能提供什么

一个插件包可以声明多个**贡献**。贡献是用户可单独使用的功能，宿主按贡献判断平台、服务及授权是否满足。官方、社区和随附插件共用公开 API、生命周期、沙箱和授权流程。随附表示安装介质中已有这个包，启用和授权仍由用户决定。

| 贡献 | 作者提供 | 宿主负责 |
| --- | --- | --- |
| 命令、面板、叠层、主题 | 操作、状态、语义控件或样式 | 菜单、快捷键、焦点、布局、绘制、读屏与恢复默认外观 |
| 来源 | 账号相关的目录、信息流、分页、稳定条目标识和资源解析 | 授权、受控读取、内容身份、查看器匹配与播放 |
| 查看器 | 支持的类型、打开意图、可用操作和视图状态 | 每次打开创建独立视图，维护历史、焦点和释放时机 |
| 工作区 | 组织已有命令、来源、查看器和布局，可隐藏播放栏 | 保留窗口边界、可信确认框、退出工作区和恢复默认界面的入口 |
| 服务 | 有类型的操作、输入输出、作用域和副作用 | 静态查询、选择提供者、绑定身份、授权、取消和回收 |

工作区可以由纯配置实现，也可以与其他贡献放在同一个包中。默认工作区随本体编译。关闭全部插件仍能离线打开视频、音频、图片，并可进入插件管理和恢复界面。

声明式多页工作区只有一个包含 `viewport` 的 `Flow` 页面时，可预览这一页的原生播放控件与时间。预览不会运行插件代码或增加权限。其他页面、附窗、目标导航、来源浏览和工具在预览中不可用。

### 从资源到视图

来源只需提供稳定身份、修订和可用的资源描述。例如 WebDAV 列出 PDF、视频和字幕时，无需维护一份播放器支持的后缀表。可播放条目直接交给原生媒体管线。清晰度切换、短期链接刷新或临时格式转换都保留原内容身份。

查看器声明类型、后缀、有限文件特征和意图。宿主先按内容、意图、设备与服务筛选，再依次考虑本次选择、已记住的来源与查看器偏好、三类原生媒体的默认处理方式、唯一合适的候选。仍有歧义时交给用户选择。安装插件不改变默认方式，用户始终能用 Iris 原生方式打开。原选择不可用时说明原因，私有内容不得自动转交另一插件。

以下是[扩展验证](TESTING.md#组合验证与独立作者挑战)的代表用法。示例不增加首发包名单，也不代表已取得外部平台接入授权。

| 用户操作 | 作者完成的部分 | 依赖的通用能力 |
| --- | --- | --- |
| 在类似 X 或微博的合成信息流中阅读、播放附件再返回 | 来源分页、帖子内容与附件关系，工作区组合列表与查看器 | [增量列表](UI-CONTROLS.md#虚拟列表与增量更新)、独立收藏、媒体键与临时打断恢复 |
| 从网盘打开漫画或电子书，调整字号后恢复批注 | 查看器解释页序、章节、段落与书内锚点 | 受控文件读取、[内容定位](ARCHITECTURE.md#内容定位与恢复)、可单独导出的用户作品 |
| 旋转模型或检查大图细节 | 解析格式、声明依赖文件与已知修订、控制相机或请求可见分块 | 核对获准文件能否组成同一版本、[分级呈现](UI-CONTROLS.md#分级呈现)、设备与视图失效处理 |
| 为双语视频转写、翻译并追加时间链接 | 顶层命令按顺序调用已授权服务，逐步核对用户意图 | [媒体时间与轨道](ARCHITECTURE.md#媒体时间与轨道)、任务恢复、独立外发确认、指定目标写入 |

独立查看字幕和为视频附加字幕是两个意图。下面的单文件脚本只提供前者。它按空行分段预览 SRT 原文，不解析时间轴。读取上限由宿主执行。

```js
// @iris {"id":"demo.srt","contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export async function open(view) {
  const text = await view.resource.readText({ maxBytes: 2 * 1024 * 1024 })
  const blocks = text.trim().split(/\r?\n[ \t]*\r?\n+/).filter(Boolean)
  return view.ui.list(blocks, block => view.ui.text(block))
}
```

## Next 编写方式与执行环境

- **纯配置**使用 `plugin.json` 和可选资源，绑定现有模板、动作和语义控件。宿主直接校验解释，无须运行脚本。
- **单文件 JS 与脚本包（`PackageEntry::Script`）**支持静态 `// @iris` 文件头单文件或含 `"entry": "plugin.js"` 的 V2 工程（与 `"plugin.wasm"` 严格互斥，沿用 `protocol: 2`、`abi: 2`、`api_version: "0.0.10"` 与 `0.0.x` 版本上限）。索引、安装与静态检查阶段仅通过纯 Rust 沙箱虚拟机 [`crates/iris-script`](../crates/iris-script/src/lib.rs)（`#![forbid(unsafe_code)]`，仅依赖 `serde`/`serde_json`）执行 `CompiledModule::compile` 静态语法与沙箱约束检查，**零脚本执行**；运行期在宿主既有 `Lane`（`ThreadRole::PluginPoolWorker` + `ThreadRole::WasmEpochTimer`，纯 JS 包不初始化 Wasmtime、不新增 OS 线程）中实例化有界 `ScriptInstance`，强制执行步数燃料、调用深度、堆/字符串/集合/命令/回调上限、超时与 `CancelToken` 轮询，禁用全局（如 `Deno`、`fetch`）与原型链（`__proto__`）逃逸，安全/上限/宿主错误不可被脚本 `try/catch` 吞没。脚本归档与 Wasm 包共用 Ed25519 `SHA256SUMS` + `SHA256SUMS.sig` + `LocalTrust` 核验与显式权限授权。
- **TypeScript 与轻量 JSX 工程**在作者侧构建/转译期仅使用锁定版本 Deno 2.9.9（内置 TypeScript 6.0.3）离线将 TS、JSX、TSX 转为纯 ES JS（轻量 JSX 转为 `createElement` / `Fragment`，零 React/DOM、零自建 TS 编译器），打包为 `"entry": "plugin.js"`。**宿主运行期与已打包 `.irisplugin` 均零 Deno 依赖**。纯配置工作区与已验证脚本面板共用实时 [`SemanticControlSet`](../apps/desktop/src/ui/semantic_control.rs)，保持一致的无障碍名称、ARIA 角色、焦点、键盘与权限边界。运行时不提供 Node.js 环境，不下载并执行远端代码。
- **Rust/Wasm**适合解析和有界计算。JS 可以通过已声明的计算接口或服务配合 Wasm。开发者使用类型化 SDK，宿主处理底层通信。

GPUI 承载原生控件、媒体画面和叠层。[M3-2m](ACCEPTANCE.md#m3-2m) 独立启用后，复杂页面才可申请受限矩形 WebView。包内页面只在当前视图获得受限桥接，导航或来源变化时收回。外部网页无插件桥接。网页环境缺失只影响依赖该环境的贡献。3D 首先用隔离 WebView 中的 WebGL 验证自包含模型，外部纹理要单独授权。

新手先用单文件 JS 或 `counter` 脚本模板（零外部工具）。标准工程默认 TypeScript，UI 模板支持轻量 `jsx` / `tsx`，同时提供 `config` 和 Rust/Wasm 模板。外部包与脚本先核对 Ed25519 来源签名与声明，安装、启用和授权分别确认。

### 生命周期与事件

1. **索引。** 安装和更新时校验静态声明，建立可重建的索引。查找命令、格式与服务不执行插件代码。启用后等待具体使用意图。
2. **激活。** 宿主确认授权后按需启动 JS 或 Wasm 工作进程，按安装身份、隐私域与数据用途隔离实例。敏感本地处理与联网功能分进程。全部停用时不初始化脚本引擎、网页或外部组件。
3. **调用。** 回调收到绑定本次窗口、视图、媒体加载或任务的上下文。命令表达用户意图，事件通知已发生的变化，服务调用返回结果。订阅只接收获准的语义事件。私有正文不得经广播传递。使用稳定标识、只读快照和受控操作，禁止直接引用内部窗口、数据库、绝对路径或 GPU 指针。
4. **挂起和释放。** 视图隐藏时暂停无用绘制和预取。活跃播放、已批准后台任务和未保存作品独立处理。切换、停用、撤权或关闭会使相应授权及派生句柄失效，随后取消在途工作，回收订阅、画面和临时资源。宿主按代次拒绝迟到结果，即便重新打开了同一文件。
5. **恢复。** 连续可归因的故障只暂停相关版本，保留作品。安全模式不激活扩展。卸载撤销授权，保留用户独立作品，其他资料按用户选择归档或删除。

SDK 在调用时注入有限期的上下文，按需提供分页来源、可播放条目与设置面板等助手。工具和类型可静态导入，不能使用可写的全局“当前窗口”。订阅要声明范围和释放时机。高频通知允许按契约合并，消费方可重取只读快照。写入结果、失败和取消按请求单独回传，不能因合并事件丢失。用户拒绝、缺少提供者、平台不支持、超时与作用域失效分别处理。缺少声明时给出最小权限建议，禁止自动增权。

### 一个最小命令

可通过 `iris-cli create --template counter`（目录生成 `plugin.json` + `plugin.js`，`.js` 目标生成单文件）快速创建计数脚本，并用 `iris-cli dev` / `iris-cli test` 在本地 `iris-script` 沙箱中预览与测试，无需账号、主仓库或外部编译器。

```js
// @iris {"id":"demo.counter","name":"本次计数","when":"media.active"}
export function run(iris) {
  const n = iris.state.media.update("clicks", 0, value => value + 1)
  iris.ui.toast(`本次播放已计数 ${n} 次`)
}
```

无媒体时命令不可用。宿主按 `(plugin_id, window_id, load_gen)` 维护有界 `MediaStateStore`：两窗播放同一资源各自从 1 开始独立计数，同次加载内跳转保留计数，切集或重新打开（`advance_media_load`）后重置，关窗或撤权后立即清理。此命令无需读取文件、标题或历史。

## Next 权限与服务协作

清单给出可请求权限的上限。宿主按来源、安装与版本、资料、隐私域、用户意图、资源修订、操作、接收方、数量和期限逐次核对。用户已选定处理器的本次只读打开无需重复确认。持久目录访问、覆盖、联网、向其他服务交付数据和扣费分别授权。后台请求不得抢焦点。账号只交给插件受限引用，凭据由宿主管理。隐私窗口默认不激活第三方插件，不继承日常账号或持久存储。

### 按功能声明依赖

公共服务名由 Iris 管理，社区可在自己的命名空间发布契约，成熟后可申请纳入公共契约并取得统一 SDK 和测试支持。宿主、插件和受信组件均可提供服务。静态登记操作、输入输出、资源范围、副作用、取消与错误语义。只有可复用或替换的能力才需要新服务。以下 JSON 只展示一个演示文稿查看器贡献的依赖。另一个 PDF 查看器贡献仅需渲染能力。

```json
{
  "id": "slides",
  "requires": ["office.convert@1", "document.render@1"],
  "optional": ["image.ocr@1"]
}
```

启用 PPTX 静态预览后，打开网盘中的演示文稿时，查看器先查两项必需服务。宿主按方法、输入、处理位置、平台与授权筛选，再按本次选择、用户确认的默认或唯一合适候选绑定，否则请用户选定。缺转换器只影响演示文稿预览。缺 OCR 时仍可看静态页面。缺失、已停用、权限不足和设备不支持分别报告。

1. 宿主固定本次提供者的安装身份、包摘要和实例代次。转换器只获得本次输入和有限临时输出。网盘凭据留在宿主。
2. 查看器等转换完成，再请渲染器只读已验证的结果。收藏指向原件，临时 PDF 只作展示。两窗页码独立，关闭最后一个使用者后回收临时文件。
3. 用户要求本地识别时，仅允许满足离线隔离的服务。只有在线服务可用时说明限制。上传页面须另行展示接收者、范围和费用并取得同意。

首版只允许单层跨插件服务调用。发起操作的命令、查看器或工作区可按配置顺序组合多个步骤，宿主逐步授权。提供者可调用获准的宿主基础 API，禁止在处理请求时递归调用其他插件服务、通过事件传递权限或隐式安装依赖。变更默认提供者只影响新任务。

**资源读取与业务调用分开处理。** 例如转换器读取网盘 PPTX 时，宿主可沿已绑定来源续期，转换器不能自行调用网盘插件。若来源正在等待本次请求，禁止同步回调形成环。可在调用前由宿主按许可与限额暂存，无法安全完成时报告暂不可用。换账号、修订改变或撤权后不再续传旧输入。关闭一个视图只取消本次消费，其他有效读者可继续。

打开有外部纹理的模型时，查看器声明相对引用与用途，宿主按[来源与关联文件规则](ARCHITECTURE.md#网络下载与虚拟文件系统)解析和授权。受限页面仅取得已批准资源，随导航、关窗或撤权失效。拒绝某张纹理可以显示占位并说明缺失，不能借此扫描整个目录。

写入笔记等有指定接收者的操作必须锁定目标。接收者失联时若无法确认结果，提示“结果未知”并核对回执，不能自动重发或改投。只有无副作用、可重放的本地操作才可在同一授权与提供者下限次重试。取消不能召回已交付的数据。

媒体笔记插件负责转写跟随、学习布局和协作。插入时间、画面、字幕和图片位置由本体的笔记窗口提供。向指定笔记追加纪要只授予本次追加权，不能借此读取正文。现有作品、历史、图片附件、引文和时间链接由本体在插件停用后继续读取、编辑和完整导出。按 [F26](FEATURES.md#f26) 和 [F27](FEATURES.md#f27) 分别验证旧作品与扩展操作。

### 原生组件、资源和数据传输

普通插件不得夹带可执行的本机程序或加载动态库。社区可提交原生组件源码。组件经独立审核、分平台构建、签名和可信目录分发，宿主按需启动隔离进程。默认离线，联网优先由宿主代理，直接联网需另审。平台无法提供所需隔离时禁用该操作。模型、字典和字体按资源包提供，单独核对许可、兼容性与摘要，禁止安装脚本及执行入口。

| 数据 | 传输约定 |
| --- | --- |
| 调用、进度、取消和结果 | 宿主建立私有本地通道，握手只能收窄已声明能力。按请求 ID 路由，身份取自绑定通道。拟用固定长度前缀和 UTF-8 JSON，64 位标识与偏移写成十进制字符串。 |
| 媒体、文档和模型输入 | 控制消息只带描述和不透明句柄。按授权顺序或分段读取，修订变化即停止合并。按接收能力限流，保留取消容量。需要完整文件时使用限额临时副本。 |
| 音频分析与画面 | 播放留在原生管线。优先提供统计，原始帧与 PCM 单独授权。画面绑定设备及视图代次，宿主限定在途缓冲数，完成后展示、消费后复用。预览可丢弃过期帧，导出须等待接收端。 |

组件和资源包复用宿主的下载、校验、暂存与安装记录。组件按系统、架构、设备、运行环境独立试启动，常规升级等旧任务结束再切换，新增权限须重新确认。撤销立即生效，卸载前列出受影响的贡献与活跃任务。

M0 用最小组件在三个桌面系统验证受限输入、输出、取消、超时、崩溃及回收。PPTX 按[产品范围](PRODUCT.md#桌面首发与独立启用)条件交付。启用前使用真实组件逐平台核对离线安装、签名、隔离、实际出页、升级、撤销和卸载后的临时文件与进程。模拟服务只能证明调用约定。缺少隔离时拒绝转换，PDF 仍可独立打开。

控制消息暂按 64 KiB、二进制块暂按 1 MiB 设计，实际限制待测。共享内存与 GPU 共享按实测收益、设备、格式和同步能力启用。无法共享时按声明降级至分块图像、低清预览或明确不可用。

专业呈现先验证分块回退。经[实测](PERFORMANCE.md#扩展场景的观测)证明必要后，再由受信组件按协商的尺寸、色彩描述和同步条件交付图像或可共享表面。接收方确认消费完成后才能复用缓冲。组件异常、设备重建或视图消失时使旧结果失效，宿主保持可操作并提供退出或降级路径。同步组与专业呈现分别按需验证，普通扩展无需依赖两者。

## Next SDK 与作者工具

`contracts/` 中的受限 JSON Schema、方法、作用域、权限、错误、代次、取消和副作用声明生成 Rust 和 TS 绑定、JS 提示、校验器、参考文档与测试夹具。行为说明引用可运行示例。模板精确锁定已验证的公开 SDK 及工具链，支持离线依赖包。核对实际解析的版本和来源，避免按历史系列的大小猜测最新可用能力。作者无需复制本体源码或手写通信协议。

独立作者工具 `iris-cli` 已提供以下离线命令（详见 [tools/cli/README.md](../tools/cli/README.md)；`publish` 与播放器启动器转发仍为拟议入口，已有路径优先，`--` 后始终按文件处理）：

```text
iris-cli create    选择模板（config / js / counter / viewer / ts / jsx / tsx）并生成独立工程
iris-cli dev       在真实 iris-script 沙箱运行脚本（runtime_executed=true，支持 --invoke / --grant / --no-grants / --watch 热重载）；纯配置保持离线预览
iris-cli fmt       先静态校验，再格式化源文件与声明，默认只查差异（--write 显式写回）
iris-cli lint      静态诊断清单、可访问性与脚本规则（runtime_executed=false）
iris-cli check     静态校验清单、类型、权限、引用、最低能力与归档摘要（runtime_executed=false）
iris-cli build     输出未压缩 V2 构建目录与 SHA256SUMS（ts/jsx/tsx 经 --deno 离线转译为 plugin.js，runtime_executed=false）
iris-cli test      运行真实沙箱行为测试（双窗独立计数、关窗迟到回调拒绝、燃料/堆/全局陷阱）或声明式定位预期
iris-cli pack      为 config / wasm / js / counter / viewer / 离线转译 ts/jsx/tsx 生成可复现的 .irisplugin 包与 SHA256SUMS
iris publish       拟议：预览待发布内容，确认后发布已验证的同一份包
```

用 `iris-cli create --template viewer pages.js` 创建单文件查看器。`dev`、`preview` 与 `test` 均可传入 `--sample-file sample.srt pages.js`。样本最多 4 MiB，监视期间固定读取最初内容。输出可包含页面原文，请用合成材料。单一查看器可改用 `magic_hex` 声明文件头，宿主优先核对文件头。需要 Rust 示例时运行 `python3 -B tools/cli/sdk_reference.py --export-viewer viewer-starter --vendor-cargo "$(command -v cargo)"`。在独立目录使用交付的 `.cargo/config.toml`、`rust-vendor`、锁文件和 `MockHost`，执行 `cargo test --offline --locked --lib --tests`。

给单文件检查传入 `--deno` 时，临时工作目录（`TMPDIR`，Windows 用 `TMP` 或 `TEMP`）须已存在、可写并在源文件的父目录之外。`fmt` 先校验再比较格式。静态规则错误可查看 `source.lint.<规则>` 和位置。

`iris-cli dev --watch` 对 `js` 与 `counter` 零外部工具可用，对 `ts`/`jsx`/`tsx` 传入 `--deno` 离线转译；遇到编译/语法/转译失败、缺少无障碍名称或权限扩张时发出 `rejected` 并**保持上一版合法的 `ScriptInstance` 存活**。已打包的 `.irisplugin` 脚本归档在 `check`、`dev`、`test` 与桌面宿主中均无需 Deno。

按[工程规范](ENGINEERING.md)提供可独立安装、版本可锁定的校验器。格式、静态规则和契约检查可在无主仓、无播放器、无个人资料的环境运行。CI 使用只读检查。格式修正不改变功能、权限、版本或兼容下限，无法可靠判断时给出诊断。不得为了检查第三方声明执行其入口、安装钩子或项目自带命令。

作者交付可复现的构建输入、最低能力、权限和数据去向说明、正反场景及包摘要。在隔离环境核对实际安装、更新、停用和卸载。独立作者挑战要求[宿主、公开 SDK 和既有来源保持冻结](TESTING.md#组合验证与独立作者挑战)。静态通过不能替代实装，播放器运行不依赖开发工具、测试框架或 Agent。

- 正式播放器保留轻量编辑、隔离预览与导出。开发宿主默认离线，接入真实文件或测试账号时重新授权。调试控制通道不能访问日常资料。
- 热重载先编译、校验、试载。失败保留最后一次成功版本。布局按稳定控件 ID 恢复焦点、滚动和草稿。代码改变时重建实例，仅迁移声明兼容的可序列化开发状态，旧授权与活动句柄不能复制。供流中的实例完成工作或经用户确认重开。
- 诊断提供稳定编号、位置、复现步骤和最小权限建议。开发工具可检查控件树、事件、权限决策、任务和资源。UI Gallery 与本地预览共用控件。模拟结果与真实 GPUI、读屏、GPU、WebView 结果分开记录。
- VS Code 与 Zed 复用相同的模板、类型和 CLI 诊断。可向用户选择的编程助手提供目标版本的公开契约和示例。默认不给个人媒体、账号、日志正文或发布能力。助手不能批准授权、安装到日常资料或自行发布。

两种编辑器和命令行共用跨文件诊断，按实际需要再提供语言服务器。没有编辑器插件或 AI 也能独立开发。文档站按任务与版本索引 API，本地预览能导出工程，网页试验区只演示可模拟能力，不连接本机资料与插件。参考[独立测试宿主](https://code.visualstudio.com/api/working-with-extensions/testing-extension)、[Zed 本地扩展](https://zed.dev/docs/extensions/developing-extensions)和 [TypeScript JSX 运行时](https://www.typescriptlang.org/tsconfig/jsxImportSource.html)。

### 单份资源的实验查看器

本分支的 `iris-api` 与 `iris-plugin-sdk` 候选为 `0.0.10`。协议和 ABI 仍为 2。只使用已发布功能的插件保留原最低版本，四种普通模板仍声明 `0.0.9`。下文 Iris 0.0.67 的包和作者文档继续对应已发布的 `0.0.9`。本分支不代表新版本已发布。

[示例清单](../crates/iris-plugin-sdk/examples/viewer/plugin.json)同时声明 `viewer.experiment = 1`、`read_selected_resource` 和 Wasm 入口。扩展名只能推荐候选。有文件特征时，宿主在用户许可后核对首部，失败不能靠文件名通过。普通内容面板、旧的事件订阅和安装确认均没有读取权。

用户选定一个查看器和一份资源后，宿主发送 [ViewerInput](../crates/iris-api/src/v2/viewer.rs)。一次回调只能请求读取范围或交付纯文本页面。首块从零开始，同一页最多读取 8 块，单块不超过 1 MiB，合计不超过 4 MiB。首块和重叠范围计入额度。每次读使用新的请求标识，插件拿不到目录、路径、网址或凭据。翻页只接受当前页面给出的定位信息，由用户触发新的一次授权。窗口、资料、账号、来源、对象和修订必须匹配。取消、切换或撤权时拒绝迟到的结果并回收会话。

[中文绑定参考](../tests/fixtures/sdk/0.0.10/zh-Hans.md)和[英文绑定参考](../tests/fixtures/sdk/0.0.10/en.md)配套[两行文本示例](../crates/iris-plugin-sdk/examples/viewer/src/lib.rs)。[实包验证](TESTING.md#离线查看器与逐页授权)使用临时签名的示例包，覆盖安装、两页显示、相邻窗口撤权和卸载前的会话回收。桌面没有默认信任根。

显式运行上述桌面测试时，[WebDAV 用例](../apps/desktop/src/ui/plugins/viewers/tests/webdav.rs)会同时覆盖匿名与认证两类回环来源：匿名用例从[本机回环服务](../tests/probes/webdav_viewer/source.rs)选取合成文件 `item.future`，要求核对候选时不读取正文，打开和翻页分别发起带 `If-Match` 的精确范围请求，版本变化、范围错位或返回 `200 OK` 即失效，取消单页仅中断阻塞中的连接，断开来源后不可复用原选择；认证用例（`authenticated_webdav_pdf_viewer_plugin_dual_window_pages_3_and_80_and_lifecycle` 与普通构建探针钩子 `probe_batch4_external_webdav_v02`）另在真实回环 HTTP Basic（RFC 7617）与 RFC 7616 Digest（优先 SHA-256、兼容 MD5 回退与 `stale=true` nonce 轮换）服务上验证匿名 `401` 拒绝、零后缀预筛列举（`.pdf`、`.cards` 与无后缀文件）、双窗分别阅读第 3 与第 80 页，以及断开、切换账号、到期、服务端 `401` 或撤权/卸载后的即时终止。宿主只读 WebDAV 适配器在 [`iris-plugin-host/src/webdav.rs`](../crates/iris-plugin-host/src/webdav.rs) 中实现，未运行旧版随附 `iris.webdav`。

使用普通界面时，先在插件中心核验、安装并启用提供浏览能力的来源插件。选定提供者后，由 `Folder::list_with_query` 在受控会话内接收目录查询。安装或启用不能代替来源授权。撤销来源、相关凭据或插件权限后，不得继续使用旧选择和读取句柄。回环用例只证明各自经过的宿主路径。

**按需抽离的离线 PDF 查看器生命周期与受控续租。** 启动阶段宿主仅初始化 `PdfEngine::default()`，不探测也不预拉起 `iris-pdf-worker`（V01）。本地与 WebDAV（含认证只读会话）打开均已移除宿主硬编码 PDF 旁路与包 ID 特判：`.pdf`、无后缀 `%PDF-` 与 `.cards` 等未知格式统一进入查看器核对流程（零后缀预筛），`.pptx` 继续按 `PPTX_DISABLED` 拒绝且不触碰 `PdfEngine` 或插件。宿主仅按经 `InstallStore` + Ed25519 `LocalTrust` 核验、已启用且获用户授权的查看器能力（如 `ViewerSpec::matches(None, b"%PDF-")`）经 `Runner::submit_viewer` 校验后，将 `(PluginLease, ReadSource)` 交接给 `Desktop::open_plugin_pdf(...)`；后者仅在此时按需调用 `platform::pdf::discover_installed()` 并拉起隔离的 `iris-pdf-worker` 按页渲染。对已授权的远端 WebDAV 条目，[查看器读取器](../apps/desktop/src/ui/plugins/viewers/input.rs)通过 `iris_app::resources::related::RenewingReader` 在总有效期内有界续租（默认单次切片 120 秒、提前 15 秒续租、最多续租 16 次，全流程核对 `!source.is_revoked()`），插件始终无法访问网址或凭据；同级关联依赖通过 `Session::open_related` 逐项显式勾选授权（未勾选条目无读取权）。断开来源、切换账号、会话到期、服务端返回 `401`、停用、暂停、卸载、撤销 `read_selected_resource` 权限或撤销版本信任时，宿主立即取消 `PluginLease` 与双向绑定的 `ReadSource`，终止在途 `iris-pdf-worker`、释放渲染图像并关闭视图，重新启用或安装有效版本前阻止再次打开。候选示例 [`studio.document-viewer`](../tests/fixtures/learning/document-viewer/plugin.json)（`0.0.1`、`api_version: "0.0.10"`、`permissions: ["read_selected_resource"]`）声明 `"extensions": ["pdf"]` 与 `%PDF-` 文件头 `"magic_hex": "255044462d"`，校验 `%PDF-1.` / `%PDF-2.` 头与 64 MiB 上限。独立外部作者挑战、真实第三方社区作者交付、物理 NAS 实测与 Linux 实窗仍按[测试说明](TESTING.md#认证-webdavv03-单控件变更与-v10-联合场景探针)与[验收表](ACCEPTANCE.md)分别验收。

## Next 社区、安装和兼容

作者发行、目录展示、版本审核和设备授权分开管理。仓库分工见[开源治理](COMMUNITY.md#谁维护什么)。[Magpie 研究记录](references/MAGPIE.md)保存社区发现与责任划分的案例，另参考其[运行时设计](https://github.com/yetone/magpie/blob/17bf8e5ada3f059c21c0cf090eff81261860bf4a/docs/subsystems/plugin-runtime.md)中的服务依赖与按需激活。

1. **发布与发现。** 作者在自己的仓库发布已校验的包、摘要、签名和说明。私钥不交给插件。公开目录要求开源。桌面首发维护基础目录、人工审核、手动与离线安装。自动发现另行启用。作者可在 Iris 之外提供赞助与付费服务。单文件脚本可本地分享，无需公开发行。
2. **审核与精选。** 机器检查通过可展示，卡片标明真实来源、人工审核状态和适用范围。精选绑定具体版本与摘要。保留命名空间由可信发行来源核验。作者署名、仓库组织、包名或目录排名均不赋予权限。
3. **安装与更新。** 先展示来源、下载大小、依赖与权限，再验证产物并独立确认启用。未验证脚本限本地审阅后受限启用，内容变化重新审查。自动更新须核对发布记录和来源连续性，保留用户固定版本与禁用状态。新增依赖、权限、用途或接收方需用户重新同意。仓库转移不得静默换源。
4. **下架与撤销。** 移出目录不删除安装与数据。明确撤销某个版本、发布者或来源时停止受影响实例。只能回退到依然受信、可运行且数据兼容的版本。回退不能恢复已撤销的权限。离线时显示信任信息的更新时间。

### 社区发现与静态索引

当前的[离线工具](../scripts/release/community_catalog.py)使用已捕获的分页结果和发行文件。`scan` 核对策略并生成候选，`stage` 核验独立签名后写入指定目录，`refresh` 复查来源和撤销后更新私有缓存，`show` 只读展示。涉及新 JS 或 Wasm 时，给 `scan`、`stage`、`community_audit.py` 和 `community_recovery.py` 传入 `--cli <本机受信 iris-cli 绝对路径>` 与 `--cli-sha256 <独立核验的工具摘要>`。签名包只执行静态 `check --sha256`，不运行作者代码。缺少校验器或结果不一致时保留上次目录。用[签名样本](../tests/probes/community/signed_matrix.py)复验多页覆盖。以下网络发现、CDN 和自动调度仍需分别启用和实测。

[M3-3d](ACCEPTANCE.md#m3-3d) 独立启用后，作者自行发布开源项目，向 GitHub 仓库添加 Topic `iris-plugin`，等待下一轮[自动发现](AUTOMATION.md#自动维护任务)。无需向主仓或目录仓提交收录 PR。Git 版本标签、Issue 标签和名称前缀均不能触发收录。以下为待实施的公开目录规则。

1. **提取候选。** 读取公开、未归档的独立源仓库及其发行记录。区分原仓与分叉，避免同一作品重复占位。超过单次搜索上限时按创建区间等条件分片，用稳定仓库身份和插件 ID 去重，覆盖无 Star 的新仓库。对变更增量核查并定期全量对账。
2. **静态核验。** 限量读取源码许可、声明、发行说明和已发布的 `.irisplugin`。核对来源与发行身份、ID、版本、签名、实际字节摘要、入口文件、最低宿主、API 能力、依赖、组件和权限。发现阶段不运行作者代码、构建脚本或安装钩子。新包缺项、身份冲突、保留名冒用、同版本换包或来源转移时隔离候选，记录可供作者复核的原因与申诉入口。
3. **发布快照。** 只读收集与受信写入分开。规则获准启用后，合格条目自动进入社区列表。目录仓以 GitHub Actions 生成带修订、生成时间、完整性状态和条目摘要的静态快照，校验后原子切换，CDN 分发。客户端优先读缓存并核对来源、时效和完整性。初期不要求中央应用服务器。计划扫描周期不保证展示时延。
4. **处理缺口。** 限流、某页失败或快照损坏时保留上次有效数据并标记未核实，不能推断作者已撤回。只在确认撤回或完整对账后移除展示。旧快照不得覆盖更新的撤销记录。信任状态无法核实时停止有关新安装和更新。索引故障不删除本机数据，不阻塞本地播放。

作者对自己发布的版本负责。客户端在搜索结果和详情中分别标出**官方或社区来源**、**指定版本及摘要的人工审核结果**、**精选推荐**。机器检查通过只允许展示。赞助、排名与下载量不影响授权。升级后重新核对审核与精选记录，未覆盖的新包不能沿用旧标识。自动发现不更改用户的更新选择。

示例中，作者发布 PDF 查看器后首次出现的是社区卡片。即使旧版已经获选，新版申请访问远端转换服务时仍要重新标注审核状态，并由用户决定是否允许上传。用户拒绝后保留旧版及作品，已撤销版本除外。

### 离线安装与撤销

普通窗口在插件中心选择“核验随附包”。[宿主](../crates/iris-plugin-host/src/catalog/bundled.rs)只核对构建时嵌入的 `iris.guides` 和 `iris.webdav`。任一包的标识、版本、包摘要或内容摘要与[随附索引](../Resources/Plugins/index.json)不符，整组停止核验。发行核验另查与该版本和摘要匹配的官方签名审批，缺少审批时拒绝安装。界面另列声明权限和本资料中该包的安装、授权与运行状态。整组核验且独立审批通过后，用户可逐件复核来源、版本、权限、摘要并确认安装。混合文件列表中的“核验插件包”需重新核对当前行。临时开发资料允许只读脚本查看器。安装不会自动启用或授予权限。

从插件中心核对上一版本时，该版的有效审批必须明确允许回退，且当前版本没有固定。取消审核不改变现有选择。回退后仍需另行启用和授权。启动修复中的停用状态在更新、回退和卸载重装后保留。

已核验并启用的 Wasm 命令可明确请求 `ui_overlay`，只在本窗当前视频或图片上绘制有界静态图文。同一授权内可逐次切换，不能借此读取画面、保存设置或注册按钮。撤权、换片或恢复默认外观时清除。

选择声明式色卡会重新核对同一注册版本，再由当前播放窗审批一小时的 `UiTheme`。只使用获准的配色，不运行脚本或应用包中的其他工作区预设。改回内置配色、撤权、卸载或到期时恢复。图标、可执行主题和浮动外壳另行验证。

发现快照只解决检索问题。安装前先检查本机已知的发布者、来源、版本撤销记录，再按下表的发行要求核对所选文件与依赖。离线界面显示信任记录的时间和适用范围，不声称已检查最新撤销状态。

| 情形 | 可验证材料与处理 |
| --- | --- |
| 新机从未联网，导入官方包 | 六个官方插件均提供与版本绑定的签名发行清单，载明发行者、插件 ID、版本、适用宿主、文件摘要、依赖及有效条件。以受信播放器提供的发行身份验证清单及实际文件，无须目录缓存。必要组件按目标平台提供可单独验证的离线材料。缺少组件只影响依赖它的贡献。 |
| 已在本机核验的社区包 | 按保存的发布者、来源、版本、摘要和仍在有效期内的信任材料复核同一产物。已核验一个版本不自动信任另一个版本。缺材料、过期或无法判断时暂停安装与更新，提示补充材料或联网核验。 |
| 新来源或身份未知 | 显示未验证状态，拒绝按受信包安装。不得借本地导入绕过签名、原生组件审核或撤销。独立单文件脚本仅按本地受限审阅规则处理。 |

发行时公布适用的有效期和离线判定条件，验收至少覆盖无缓存、期限内、过期、错包、已知撤销后恢复旧快照。程序回退、重装插件或导入旧资料均不能抹去较新的撤销记录。已知撤销立即阻止安装、更新、运行和回退到受影响版本。单纯失联保留原有安装、用户作品和可用的离线能力。安装成功仍需分别确认启用和权限。

### 版本与契约演进

本体、API、SDK、插件和组件独立标识，分别发行。发布校验以实际依赖和能力为准，允许 API 与 SDK 版本不同。项目自有发行编号沿用 `0.0.x`，已发布包和历史标识不可覆盖。最低宿主、公共 API、可选方法、服务契约代次与本地通信版本分别判断。`document.render@1` 的数字表示服务代次。新增可选操作先探测能力和授权，破坏性变化使用新代次。升级 SDK 不自动提高插件最低宿主要求。改动本体外观不要求插件重发。

| 级别 | 对作者的承诺 |
| --- | --- |
| 稳定 API | 已发布的输入、输出、作用域、完成时点、错误、取消、事件次序及副作用在同一代次内兼容。变更实现后重放原样包与独立行为样本。 |
| 实验 API | 清单显式选择，SDK 和参考页标出实验范围、平台与已知限制。调用前探测，缺失时只停用相关贡献或走声明的降级路径。调整时记录差异，转稳定前补齐行为测试与迁移说明。 |
| 内部 API | 不对插件开放，不进入作者绑定、清单可选能力或公共参考。官方插件同样不能依赖。 |

例如定位到 120 秒，行为测试需分别观察请求受理、目标位置生效和取消。若同一方法从“定位完成”改为“已排队”即返回成功，或开始操作其他窗口，即使入参和返回类型未变也属于破坏性变化。未承诺顺序的高频合并事件仍按快照规则处理。

**稳定接口弃用。** 先用声明、受支持实包和行为测试列出受影响的调用者与版本，未知项列为待核实。不得为统计依赖收集设备上的插件清单。提供可用的替代能力、迁移示例和回退办法，在 SDK 诊断、参考页及发行说明标记弃用起点、支持期限与最早移除版本，经授权通知已知作者。覆盖承诺的支持期并完成受影响包的交接和独立复核后，方可在新代次移除。仅到期或作者未回复均不能自动移除。

确有安全风险时，经安全负责人复核可提前停用受影响的能力或版本，限定范围并记录原因、通知、资料保护、修复与恢复条件。不得以紧急停用为由授予额外权限或把受影响的旧包记为通过。

### 首次切换的旧包交接

按[产品名单](PRODUCT.md#独立目录兼容范围)及后续承诺逐包固定来源、版本、实际发行文件和摘要。分别记录最低宿主、候选宿主、原地升级及用户固定版本的行为。禁止单凭普通版本号大小跨历史编号系列推断能力。每个包在首次切换时记录以下一种结论。

| 结果 | 签收条件 |
| --- | --- |
| 原样兼容 | 原始发行字节通过安装、启用、授权和实际操作验证。原件、来源和作者身份可核且无需迁移时，未回复不单独阻断。不能用重编译结果替代。 |
| 协同迁移 | 原包失败记录保留。作者发布可核验的适配版本，复核安装身份、作品与附件、设置、禁用状态、权限重审、失败恢复及拒绝迁移后原资料可用。交接独立验收通过后方可签收此包的切换。 |
| 尚未解决 | 缺包、承诺功能缺失、需要交接却失联或遭拒、不能安全恢复等，阻断该包及相关发行验收。不得删条目、改报不适用或跳过失败样本。 |

六个官方包逐一实装，四个新增按需包核对旧行为交接。两份原随附包及已承诺社区包分别留存旧实物与结果。允许作者用锁定的候选 SDK、工具和适配包提前联调，无需等待本体首发。正式交接仍验作者发布的实物并保留原包失败记录。旧 WebDAV 按[媒体分类](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-plugin-webdav/src/protocol.rs#L633-L662)筛选资源，无法直接承担未知格式的扩展验证。M0 使用受控来源。当前宿主侧 Next 认证只读 WebDAV（`iris_base::net::http_auth::HttpAuth` + `iris-plugin-host::webdav::Folder::list_with_query` + `RenewingReader`）已实现 RFC 7617 Basic / RFC 7616 Digest / Auto 认证、零后缀预筛、关联依赖显式授权与查看器有界续租；M3-2d 与 M3-2j 仍须分别按[测试说明](TESTING.md#组合验证与独立作者挑战)区分独立 Agent 净室挑战、真实第三方社区作者交付、物理 NAS 实测与三端实窗验收。

用户固定的旧版本未经确认不替换。不兼容时在新版暂停对应贡献，保留原安装和资料并告知可选路径。以 WebDAV 为例，旧连接可以帮助找回目录，登录须重新核验。适配版只接收宿主管理的账号引用，不继承旧凭据读取权限。首次协同迁移不引入常驻旧运行时或按包名放行。此后日常发版恢复原样验证，见[发行规范](RELEASE.md#独立版本与发行归属)。

---

## Iris 插件开发指南（protocol: 2 / ABI: 2）

**现行实现基线。** 以下内容记录已发布的接口和工具，供现有插件开发及重写兼容核对。历史协议号与示例版本保留原值。

[可选依赖、配套包审核及文本交付](PLUGIN_DEPENDENCIES.md) 使用 Iris v0.0.62 的接口。影音纪要通过 `iris.notes` 向[本体通用笔记](PLUGIN_STUDY.md)追加文本。SDK 的学习笔记示例保留独立存储。

## GitHub 插件更新

Iris v0.0.63 起，同一仓库、同一插件的候选包版本号更高或 GitHub 正式发布时间更晚均可触发更新。相同归档直接跳过。只有版本没有升高时才查询最新发布和已装标签的 `published_at`，并核对两个归档的 SHA-256。无法确认发布时间时不会凭日期升级。固定标签、接口要求、权限审核、暂停更新与安装前复核继续生效。

## 高能进度条（接口 0.0.9）

有媒体增强授权的插件用 SetTimelineMeta 一次提交当前媒体的章节、原生热度、分时弹幕数据和跳过区间。原生曲线放在 heat。SDK 的 source::audience_activity 可把按毫秒标记的弹幕与点赞数打包成 activity，Iris 统一计算热度。即使有原生曲线，也可以提供弹幕供悬停预览使用。只传公开内容，禁止传递令牌和用户标识。

## 目录与分季工作台（接口 0.1.8）

- 同一来源在不同页面、组件或窗口中可有各自的目录访问。返回时恢复仍有效的条目、滚动位置和键盘焦点。前进和后退仍引用的访问会保留，丢弃历史分支、卸载或退出时回收对应的访问。重试会发出新的请求。旧请求即使晚到也不能填入新的页面。
- 列表和网格的 source 由 source_id 和可选的 folder_id 组成，必须来自本包声明。每页最多引用四个不同的固定目录。title 设置区块标题，网格 max_rows 取 1 到 16，空的限行区块隐藏标题。限行网格按实际行高参与排版，多个限行区块由外层页面一起滚动。固定目录不出现在顶部标签中。
- 海报按钮可用 item.subtitle、item.badge、item.description。subtitle 和 badge 接受 TextSpec，show_progress 使用 watched_ratio。open_entry 用 folder_target 为文件夹单独指定目标，详情页可读 selection.name、selection.subtitle、selection.description、selection.badge、selection.thumbnail。
- run_entry_action 以 target 指定本插件条目的动作 ID，名称由来源提供。其他来源通过 entry_actions 选择操作。play_entry 使用来源的起播设置。
- search_field 提交到 target 页面。source_filters 根据来源给出的选项更新过滤条件。number_grid 绑定 source.entries，按实际集号每 100 集分段。侧栏每 30 集分段，空间不足时可用当前范围的下拉列表和相邻段按钮。多段时第一次回车定位，第二次回车播放。号码格在来源提供稳定的 PageBuilder.revision 时使用宿主的 play_group，跨页按同一快照收集整季，播完后的动作由用户的播放模式决定。没有快照版本时按单集解析，连播列表由来源在 ResolvedMedia.playlist 提供。
- PageBuilder.siblings 按展示顺序接收至多 64 个 ID 唯一的文件夹，非空时必须包含当前季。sibling_picker 换季只替换当前页，不启动播放。完整 JSON 见[虚拟音频工作台](../examples/plugins/virtual-audio/assets/series.json)。

> 写插件请从 [`iris-plugins`](https://github.com/iris-plugins) 组织开始：[插件文档](https://iris-plugins.github.io/iris-website/plugins/overview/)、[插件模板](https://github.com/iris-plugins/iris-plugin-template)、[主题模板](https://github.com/iris-plugins/iris-theme-template)。本文记录宿主侧契约与实现细节。

Rust 包 `iris-api` 和 `iris-plugin-sdk` 使用 Cargo 版本 `0.0.9`。清单的 `api_version` 指插件所需的最低线协议版本。当前源码使用 Wasm 插件协议 2（接口版本 `PLUGIN_API_VERSION = "0.0.9"`）。旧 Python/stdio 插件和 `BuiltinPlugin` 已退役；零调用方的外部工具（BYOB `external_tool` / `export_files`）、DASH 与受限 HLS 文本通道已精简移除。完整契约、配额与验收项见 [架构规范](PLUGIN_V2_ARCHITECTURE.md)，API 演进与版本策略见 [DECISIONS.md](DECISIONS.md)（4.13 / 4.17 / 4.20）与 [迁移指南](PLUGIN_API_0_0_1_MIGRATION.md)，实际测试和未验证范围见 [TESTING.md](TESTING.md) 与 [实施证据](PLUGIN_V2_IMPLEMENTATION.md)。

[可组合面板与多行文本开发指南](PLUGIN_PANELS.md)介绍四边停靠、浮动、独立窗口、编辑器提交和只读输出，并附两个可运行的 Wasm 示例。文件目录及播放列表也使用这个容器。

[学习笔记开发指南](PLUGIN_STUDY.md)介绍 Markdown、视频帧附件、字幕摘录和授权转写。早期调研见 [Markdown 与帧图片调研](PLUGIN_MARKDOWN_RESEARCH.md)和[视频联动讨论稿](PLUGIN_STUDY_RESEARCH.md)。当前接口以开发指南为准。

[内容面板开发指南](PLUGIN_CONTENT.md)介绍富文本、Markdown、集合、多行输入、附件和异步回执。提供内容的 Wasm 插件要订阅 `content`。取数、写入、目标标识与结果核对由插件实现，工作台只负责安排面板位置。

## 1. 安装、GitHub 分发与自动更新

在「设置 → 插件」中提供三个子页：**已安装（Installed）**、**发现（Discover）**与**权限（Permissions）**，覆盖插件浏览、安装（含开发版侧载）、详情管理与权限审计：
- **只读社区插件与主题目录（`registry.json`）**：打开「设置 → 插件 → 发现」顶部即展示「社区目录」，默认从 `https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json` 拉取并按分类/关键词浏览经审核收录的社区主题皮肤与插件，仓库由作者各自维护（仓库内同步示例索引见 [examples/registry.json](../examples/registry.json)，完整 Schema、收录规则与安全规则见 [社区目录规范](PLUGIN_REGISTRY.md)）。目录仅作只读发现，点击「安装…」前严格校验 `min_iris_version` 与必填 `api_version`，随后 100% 路由至下述 GitHub 安装校验与权限审核流，不引入任何新信任边界；同标签页下的「权限」子页提供按 5 类高敏感能力分组汇总的权限审计总览，点击插件条目可直接进入其详情页。
- **从 GitHub 安装（npm 风格）**：在「设置 → 插件 → 发现」下方的「手动安装」卡片点击「GitHub 仓库…」（或通过命令面板）输入 `owner/repo`、`github:owner/repo`、`owner/repo#v0.1.0`（或 `@v0.1.0` 锁定版本）及完整 GitHub 仓库/Release 链接。宿主优先读取 GitHub Releases 的 `SHA256SUMS` / `latest.json`（回退 `api.github.com` 资产 `digest`），流式校验 `.irisplugin` 的 `SHA-256` 摘要与 Wasm 模块后打开宿主权限审核弹窗，不在批准前执行模块。
- **我的私有插件**。在「发现」点击「我的私有插件」，或打开「常规 → 账号与诊断」。登录或绑定 GitHub 后点击「选择仓库」，仅为需要的仓库安装 GitHub App，再刷新列表。
  - 列表包含本人拥有的私有仓库，以及通过[组织成员身份](https://docs.github.com/en/rest/repos/repos#list-repositories-for-the-authenticated-user)可以读取的私有仓库。仅受邀协作的仓库不在范围内。对组织仓库，请让管理员在对应组织下安装 App 并选中目标仓库。[GitHub App 用户令牌](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app)只能读取用户和 App 共同获准访问的内容，无需写入权限。
  - 请把不超过 32 MiB 的 `.irisplugin` 上传到最新正式 Release，确认 [GitHub 资产](https://docs.github.com/en/rest/releases/assets#get-a-release-asset)带有 SHA-256 摘要。草稿和预发布不列出。每次最多检查 120 个仓库、256 个包，限时 90 秒。
  - 选择安装后按资产 ID 下载，核对摘要并复用宿主权限审核。若下载期间切换到其他应用，请回到播放器窗口查看审核。安装按本地包管理，更新时重新选择安装。退出账号会取消待下载的私有包，保留已经安装的插件。
- **从本地安装**：在「设置 → 插件 → 发现」下方的「手动安装」卡片点击「本地安装包…」选择 `.irisplugin` 包，经同样的快照校验与权限审核后安装。
- **本地开发目录侧载与热重载（正式版需在「设置 → 插件 → 发现 → 开发者模式」手动打开，默认关闭；debug / `--features devtools` 构建始终可用）**：打开后在同一卡片点击「开发目录…」选择本地解压插件目录（或通过 `scripts/iris-plugin.py open` / `IRIS_CONTROL` 的 `plugin_dev_open` 触发），首次加载仍须经标准宿主权限审核与 Wasm 预编译；后续在「已安装」中点击该插件进入详情页并点击「热重载」（或运行 `scripts/iris-plugin.py reload` / `plugin_reload`）时，若权限与 `network` 声明未扩张则保留原 `installation_id`（凭据、Cookie 与插件状态不丢失）原地热替换生效，若新增能力或变更网络范围则自动升级回权限审核弹窗（`Review`）。

在「设置 → 插件 → 已安装」点击任一插件行进入**插件详情页**，可集中查看运行状态、提供的功能（主题/数据源/命令快捷入口，若清单声明了 `settings_command_id` 则额外呈现一键「插件设置 / Settings」按钮直接派发该命令）、GitHub 来源与更新策略、已授予权限、删除入口以及可展开的**运行诊断**抽屉：宿主为每个插件维护 64 条有界环形日志缓冲（统一经 `iris_core::logging::redact_text` 脱敏、剥离控制/双向字符并按 512B 截断，限流丢弃计入 `dropped_logs`），集中记录 `HostCommand::Log`、`GuestError`、命令校验失败与 Wasm trap；抽屉同步展示实时 `Ledger` 各类配额占用，并支持刷新、清空与一键复制脱敏诊断报告。

从 GitHub 公开仓库安装且未锁定 `#tag` 的插件默认开启自动更新。Iris 会在启动后和每 12 小时检查一次。可在「已安装」中检查全部插件，或在详情页的「来源与更新」中单独检查、开关自动更新和解除版本锁定。

- 只有同一 `owner/repo` 和插件 ID 的候选包通过 SHA-256、接口版本、清单和模块校验后，才能进入更新流程。正常更新沿用 `installation_id`，保留登录状态和配置。候选需要更高接口版本时，后台检查跳过，手动检查会提示升级 Iris。
- 新增权限或网络范围变化时，需要用户重新审核。若旧包已无法解析，但仍有可验证的 GitHub 安装记录，仍可查找同源更新。此时必须重新审核新包，宿主不会为了读出版本号而运行旧包。
- 手动和自动检查都可以在播放时下载。只要有窗口仍在使用该插件供流，就等相关播放结束后再替换。更新失败保留原安装。
- 卸载保留数据时，先写好恢复记录再移除安装记录。恢复记录损坏时会阻止重装，保留原件。选择删除数据时，凭据、状态或网络授权清理失败会报告错误，保留原身份供重试。已删除的部分无法回滚。

社区插件仓库只需在 GitHub Releases 上传 `<id>-v<version>.irisplugin`（可选同时附 `<id>.irisplugin`）及标准 `SHA256SUMS` 校验文件，即可获得零 API 配额消耗的安装与自动更新支持。

| 包/功能 | 实现 |
|---|---|
| `iris.guides` | 官方 Rust/SDK Wasm：构图参考线与交互叠层（支持 `settings_command_id`） |
| `iris.webdav` | 官方 Rust/SDK Wasm 支持多连接、授权 Origin、凭据、分页目录、媒体播放与外挂字幕。目录项只用于进入下一层，不能直接播放整个目录。通过 `source_provider.short_name = "WebDAV"`、声明式表单 `visible_when` / `secondary_actions` / `status` 与结构化 `SourceError` 交互，宿主零硬编码 |
| A-B 循环 | 原生 Session 能力；不再依赖计时插件 |
| `example.amber-dial` | 纯声明式圆形唱盘工作台（零 Wasm、零权限）：响应式 `Flow`（`compact_below: 560`）、240×240 `Canvas`、宿主时钟驱动旋转 `SvgDecor`（`EffectivePlaybackTime`）、270° `RangeShape::Arc`（`ArcSpec` 拖进度）、圆形播放 `Button`、[切项、模式与音量控制](#工作台播放控制)、静态 `Region` 回退刻度、独立 `lyrics` 辅助窗（`OpenAuxiliary`）与 `zh-Hans`/`en`/`ja` 本地化目录 |
| `example.amber-dial-marks` | `example.amber-dial` 的可选 Wasm 增强：仅申请窄权限 `read_chapters`，仅响应 `WorkbenchRegionRequest` 按 `PlaybackSnapshot.chapters` 输出非交互 `DecorNode::Line` 章节刻度（`SetWorkbenchRegion`），不订阅 `Tick` |
| `example.deep-cinema` | 纯声明式多页影院工作台（零 Wasm、零权限）：`Pages` 多页导航、`media.sources` 源列表、`source.entries` 虚拟化海报 `Grid`（`GridMetrics`）、详情页、含单一矩形 `Viewport` 与字幕/翻译/全屏控制的播放页及 `media.tools` `Slot` |
| `example.subtitle-translator` | 宿主中介字幕翻译示例：仅申请 `subtitle_translate`（零原始网络能力），声明 `SubtitleTransferMode::HostMediated` 单一 HTTPS 端点；响应 `SubtitleTranslateRequest` 发起单次 `ExecuteScopedSubtitleTransfer`，解析返回 WebVTT 后通过 `SubmitTranslatedSubtitle` 交付，日志零明文 |
| `example.watch-stats` | 窗口计时与媒体概览：演示 opt-in `subscribe_events`（`workspace_changed`/`media_closed`/`media_ended`/`seeked`）、`settings_command_id`、单插件工作区预设（`Manifest.preset` + 单元事件 `PresetActivated`/`PresetDeactivated` + `ActivatePreset { active }`）、`Widget::{Row, Badge}`、矢量 HUD（`OverlayNode::{Circle, Polyline}`）、`SetPaused`/`ShowOsd`/`CopyToClipboard`；不持久化、不联网 |
| `example.virtual-audio` | 独立 StreamStore 的 RandomAccess PCM 示例：演示 `OpenSourceEntry`、`QueueAdd`、`SourceEntry.badge`/`actions`（`SourceEntryAction`）、内联 `EnhancementResource::Blob` WebVTT 字幕附加、连续滑块与列表缩略图占位，无外网请求 |
| `example.slate-minimal` | 纯声明式 Theme v2，含「石板无框观影」工作区预设（`preset.layout`: `window_frame: "frameless"` / `dock_style: "standard"` / `fit_window_to_video: true`）。`shell.hide_dividers: true`、`shell.dock_margin: 0`、`corner_radius: 0` 与 `line: #00000000` 定义贴边、直角及透明分割线。无需 Wasm 实例 |
| `example.cinema-ui` | 纯声明式暗琥珀 Theme v2（保留半透明 `dock_bg` 与显式 `danger`），无 Wasm 实例 |
| `example.daylight-studio` | 纯声明式浅色 Theme v2（显式 `danger` 与细线静态 SVG 图标包），无 Wasm 实例 |
| `example.nordic-glass` | 纯声明式冰蓝暗色 Theme v2（保留半透明 `dock_bg`、显式 `danger` 与圆润静态 SVG 图标包），无 Wasm 实例 |
| `example.pot-studio` | 纯声明式高对比工作台 Theme v2（显式 `danger` 与几何静态 SVG 图标包），无 Wasm 实例 |

官方包来自 `crates/iris-plugin-guides`、`crates/iris-plugin-webdav`，版本号各自独立于宿主，目标接口为 `api_version: "0.0.9"`。当前版本和校验摘要见[内嵌包索引](../Resources/Plugins/index.json)。官方包在构建前生成到 `Resources/Plugins/` 并嵌入宿主，宿主版本号递增不会改动官方包的源码哈希。宿主使用编译时摘要验证身份；第三方包不能自称 `iris.*`。官方包遵守同样的能力与资源检查。社区扩展插件放在作者自己的仓库里（Bilibili、红果短剧、YouTube、百度网盘、Slate 等目前在 [`iris-plugins`](https://github.com/iris-plugins) 组织下），通过公开 `iris-plugin-sdk`（面向 v0.0.43 的发布包使用 `0.0.3`）构建并发布 `.irisplugin` 归档包。

用户包存放于应用数据目录 `plugins-v2/`（开发时可用 `IRIS_PLUGINS_V2` 指定受管安装目录；初始化故障隔离记录存于 `plugins-v2/faults/<installation_id>.json`）；不要手工修改其中的安装授权记录。状态位于 `plugin-v2-state/`（含不透明源条目摘要 `<installation_id>.summaries.json`），临时产物位于 `plugin-v2-temp/`。敏感凭据按安装身份保存在系统凭据库，不降级写明文。

## 2. 选择与宿主接口对应的 SDK

Iris v0.0.43 使用已发布的 [iris-api](https://crates.io/crates/iris-api/0.0.3) 与 [iris-plugin-sdk](https://crates.io/crates/iris-plugin-sdk/0.0.3)。[社区模板](https://github.com/iris-plugins/iris-plugin-template)以这版为最低目标。v0.0.44–v0.0.53 的宿主 API 是 `0.1.0`，v0.0.54–v0.0.59 是 `0.1.1`，v0.0.60 是 `0.1.2`，v0.0.61 是 `0.1.4`。Iris v0.0.62 的宿主 API 为 `0.1.8`，可加载声明 `0.0.3` 或 `0.1.0` 至 `0.1.8` 的插件。对应的 Rust 包版本为 `0.8.0`，详见[接口升级指南](PLUGIN_API_0_0_1_MIGRATION.md)。脚手架默认将检出版本的源码与许可证放入 `vendor/`，请和工作流一起提交。

Iris 0.0.67 基线的接口和 SDK 均为 `0.0.9`。使用已发布 Rust 包时显式指定 `iris-plugin-sdk = "=0.0.9"`，支持更早宿主时按[升级指南](PLUGIN_API_0_0_1_MIGRATION.md)选择最低契约。基线工作流 `.github/workflows/plugin-sdk-publish.yml` 同步发布两个包。自有新版本只递增 `0.0.x` 的第三段，保留已发历史系列。Next 按[独立契约](#版本与契约演进)验收。

```text
rustup target add wasm32-unknown-unknown
python3 -B scripts/iris-plugin.py init ./my-plugin --id vendor.demo --name "示例插件" --template basic   # 支持 basic | source | theme | workbench
cargo fetch --locked --manifest-path ./my-plugin/Cargo.toml        # Wasm 新工程首次显式准备依赖
python3 -B scripts/iris-plugin.py check ./my-plugin                # 调用规范 Rust 校验器（validate-manifest；支持 --iris-bin 与 --allow-official）
python3 -B scripts/iris-plugin.py pack ./my-plugin --dev-dir ./my-plugin/dist/dev  # 支持 --iris-bin / --validator / --require-verified
python3 -B scripts/iris-plugin.py preview ./my-plugin --watch      # 一次性隔离预览并监听源码/资源变更自动防抖校验与热重载
python3 -B scripts/iris-plugin.py watch ./my-plugin --dev-dir ./my-plugin/dist/dev  # 监听文件变更，自动 check + pack + plugin_reload
python3 -B scripts/iris-plugin.py open ./my-plugin/dist/dev        # 需 debug / devtools 构建与 IRIS_CONTROL；正式版用「开发者模式」里的按钮
python3 -B scripts/iris-plugin.py reload vendor.demo ./my-plugin/dist/dev
python3 -B scripts/build-example-plugins.py
python3 -B scripts/test-plugin-v2-examples.py --release            # 默认即为 --release
```

示例输出为 `target/plugin-v2/examples/*.irisplugin`，源代码见 [examples/plugins](../examples/plugins/README.md)（宿主回归测试用，写新插件请用上面的模板）。脚手架把生成时的同一份打包工具保存在 `.github/iris-plugin.py`。生成的发布工作流与本地打包都会在归档前检查清单字段和接口版本。升级接口时同步更新该脚本，确保 CI 能访问 `Cargo.toml` 声明的 SDK 路径或已发布依赖。宿主安装时仍会独立验证权限和内容。

此分支的生成模板在 PR、手动运行和标签推送时构建独立校验器，对打包和最终归档均要求 `--require-verified`。标签推送只验证候选。发布需选定与包版本匹配的 `v0.0.x` 标签，手动运行并明确选择 `publish_release=true`，核对已验摘要后交付。新模板固定工具链，Wasm 使用根目录的 `Cargo.lock`，配置项目使用 `.github/validator/Cargo.lock`，按 `--locked` 构建。配置型项目的校验器源码放在 `.github/validator`，不进入插件包。若仅复制了脚手架脚本，创建时用 `--sdk-path` 指向配套 SDK，缺少材料时不能正式发布。既有模板需单独更新。本地 `pack --release` 选择构建模式，不能单凭该命令的退出码宣称已验证。

零第三方依赖 CLI `scripts/iris-plugin.py` 提供：
- **项目脚手架（`init`）**：支持 `--template basic | source | theme | workbench`，内置 `MockHost` 单测、`rust-toolchain.toml` 与 GitHub Release 打包工作流；
- **统一规范校验（`check` 与 `pack`）**：直接调用与宿主加载器共享同一套 `iris-api` 契约的 Rust 规范校验器（默认 `crates/iris-plugin-sdk/examples/validate-manifest.rs`，传入 `--iris-bin` 时直接调用已构建宿主的 `iris --check-plugin-archive [--allow-official] <archive>`；校验官方内置包时传入 `--allow-official`）。校验覆盖 `Manifest`、`WorkbenchViewDoc`、`LocaleCatalog`、安全 SVG、Wasm 魔数与资源路径，结果为 `VERIFIED` / `REJECTED` / `UNVERIFIED`——若通过 `--no-verify` 关闭或本地缺少校验器/Cargo 环境，CLI 必须显式输出 `UNVERIFIED` 告警而绝不静默伪装通过，传入 `--require-verified` 时任何 `UNVERIFIED` 直接失败；
- **确定性打包（`pack`）**：校验符号链接、路径、Wasm 魔数与体积限制，生成 Stored ZIP `<id>-v<version>.irisplugin`（包含全部 `assets/**`）、`SHA256SUMS` 及可选 `--dev-dir`；
- **隔离预览（`preview` / `preview --watch`）**：自动创建并标记 `.iris-preview-profile` 一次性隔离配置目录（拒绝符号链接或非空非预览目录，绝不触碰用户真实配置），默认离线（需 `--online` 才允许自动更新检查）并分配独立 `IRIS_CONTROL` 端点自动加载开发插件；加上 `--watch` 后在预览运行期间持续监听清单、源码与 `assets/` 变更并自动防抖校验与热重载；
- **监听自动重编与热重载（`watch`）**：按可配置轮询间隔（`--interval`）与静默防抖窗口（`--debounce`）监听插件目录（自动忽略 `target/`、`dist/`、`.git/` 与编辑器交换文件），执行规范 `check` + 确定性 `pack` 并经 `IRIS_CONTROL` 自动发送 `plugin_reload`，遇到临时语法或校验错误时输出诊断并保持监听直至下次合法修改；
- **开发热重载与 `devtools` 模拟场景面板（`open` / `reload` / `mock-panel`）**：经 `IRIS_CONTROL` 触发宿主权限审核与热替换；仅在 `--features devtools` 构建中编译的模拟场景与诊断面板（命令面板「开发工具：模拟场景与工作台诊断面板」或 `IRIS_CONTROL` `mock-panel` 命令）支持无副作用注入播放/语言/RTL/主题/视口模拟状态并实时检查隔离字体与布局诊断，绝不编入正式版、不落盘且不放宽任何沙箱/授权/双向字符红线。

Rust Guest 使用 `iris-plugin-sdk` 的 `export_typed_plugin!`、`guest::dispatch_typed` 与 `client::{Host, WasmHost, ScopedBlob, Init, crypto}`，并可直接复用高层辅助模块：`window::WindowMap`（4 窗口上限与 `Generation` 代次重置）、`ops::*`（`PendingOps` 及类型化 HTTP/WS/TCP/Auth/Artifact/Hash/StateList 辅助）、`ui::{ModalBuilder, SidebarBuilder, SectionBuilder, StatusBadgeBuilder, ToolbarButtonBuilder, OverlayBuilder, playback}`（支持 `ModalBuilder::*_when`、`secondary_action`、`status`）、`workbench_view::{DecorRegionBuilder, set_workbench_region, clear_workbench_region, ScopedSubtitleTransferBuilder, execute_scoped_subtitle_transfer, submit_translated_subtitle}`、`source::{PageBuilder, SourceEntryBuilder, StreamBuilder, source_error, publish_source_summaries}`（内置 40 KiB JSON 与 128 条目分页预算，支持 `badge`/`description`/`watched_ratio`/`action`/`playable_folder`/`breadcrumbs`/`fallback_url`/`start_position`/`chapters`、`SourceEntrySummary` 与结构化 `SourceError`）以及原生单测替身 `testing::MockHost`（`#[cfg(not(target_arch = "wasm32"))]`）。目标为 `wasm32-unknown-unknown`，无 WASI。C 的最小 ABI 夹具见 `crates/iris-plugin-sdk/tests/fixtures/contract.c`。官方 WebDAV 展示完整异步任务、Origin 确认、凭据、条件显隐表单、次级探测动作、状态保存和目录分页。

包为 ZIP（Stored/Deflate）：根目录 `plugin.json`、可选 `plugin.wasm` 和 `assets/`。可执行 entry 必须为 `plugin.wasm`；纯主题不需要 entry。包校验拒绝路径穿越、链接、重复路径、ZIP64、过大条目及不支持的 ABI。安装容量、压缩/展开限制以架构规范为准。

```json
{
  "id": "example.timer",
  "name": "窗口计时",
  "version": "0.1.0",
  "protocol": 2,
  "abi": 2,
  "api_version": "0.1.6",
  "entry": "plugin.wasm",
  "permissions": ["read_state", "ui_status"],
  "commands": [{"id":"reset","title":"重置计时","context_menu":true}]
}
```

命令面板、快捷键与当前视口右键共用声明的命令；每插件最多 16 个右键项，菜单总共最多 32 个。清单支持可选 `settings_command_id`（必须指向 `commands` 中已声明的命令 ID），宿主将在「设置 → 插件 → 详情页」渲染「插件设置 / Settings」按钮一键触发该命令。

**接口版本控制、事件订阅与严格解码（以历史清单 `protocol: 2 / ABI: 2 / api_version: "0.1.8"` 为例）**：
- **接口版本控制**。清单和社区目录声明最低接口版本，安装、审核、加载与自动更新统一调用 `iris_api::check_api_compatibility`。宿主通过 `HostEvent::Init` 提供自身 API 与授权集合，插件使用 `Init::supports` 判断可选操作。
- **Opt-in 增量事件**：宿主仅向在清单 `subscribe_events` 中显式声明订阅的插件派发增量事件：`media_closed`（`HostEvent::MediaClosed`）、`media_ended`（`HostEvent::MediaEnded`）、`seeked`（`HostEvent::Seeked`）、`workspace_changed`（`HostEvent::WorkspaceChanged`）、`queue_changed`（`HostEvent::QueueChanged`）；`HostEvent::SourceEntryAction` 仅派发给在自身 `SourceEntry.actions` 中声明了该动作的插件；单元事件 `HostEvent::PresetActivated` / `HostEvent::PresetDeactivated` 仅在用户进入或退出该插件自身的预设模式时单播给所属插件（无需 `read_state`）；工作台区域重绘 `HostEvent::WorkbenchRegionRequest` 与受限字幕翻译 `HostEvent::SubtitleTranslateRequest` / `HostEvent::SubtitleTransferCompleted` 按需定向单播给目标插件。
- **全量严格解码（`bounded_json::decode_exact` / `deny_unknown_fields`）**：宿主解析 `Manifest`（含 `theme`/`theme.shell`/`preset`/`workbench`/`locales`/`subtitle_transfer`/`component_slots`/`auto_rules`）、`WorkbenchViewDoc`、`LocaleCatalog` 与 `HostCommand` 全程严格拒绝重复键、超深嵌套、未知键与非法枚举值，不保留任何静默跳过或历史字段兼容垫片。新增功能必须保持已发布报文可解码。

### 播放区手势（API 0.1.6）

Wasm 来源插件同时声明 `media_source`、`control_playback` 和对应的 `commands` 后，可以在清单顶层添加以下字段。

```json
"viewport_gestures": {
  "swipe_up": "next_episode",
  "swipe_down": "prev_episode",
  "swipe_left": "next_drama",
  "swipe_right": "prev_drama",
  "double_click": "toggle_favorite"
}
```

每个方向可独立省略。宿主只向当前播放来源派发一次已有的 `HostEvent::Command`，不会把触点、坐标、滚动速度发给插件。SDK 导出 `ViewportGesture`。竖向翻页按播放列表相邻项预取 `PlaylistEntry.details.cover`，缺图时显示标题。插件自行决定实际播放目标和媒体缓存。单击沿用播放器暂停设置。

设置 → 播放 → 鼠标与手势 → 插件手势可关闭。滑动需要带开始与结束阶段的像素滚动事件，普通滚轮、修饰键滚动和侧栏不参与。未达距离阈值、取消、切换来源时不执行命令。

**播放快照、回放、队列、源操作与剪贴板**：
- 播放快照按接收者的授权裁剪。仅有 `read_state` 时可读当前章节索引 `chapter`，章节列表 `chapters` 为空。仅有 `read_chapters` 时只提供时长和章节列表，媒体地址、文件名、播放位置等字段保持默认值。两项都没有时，命令和动作不附带播放快照，也不接收 `MediaOpened` 或 `StateChanged`。
- 与上次快照相比，单独变化的播放位置和缓存时长不会触发 `StateChanged`。其他播放字段、工作区和队列摘要参与去重。私密流不包含外挂轨标题。
- 播放器保留有效章节的完整顺序。插件消息有 64 KiB 上限，宿主在各传递环节按实际 JSON 字节和所需信封空间计算余量。超限时从末尾移除完整的章节条目，不切断标题或重排索引。合并工作台章节后的快照在按权限裁剪后再次核算。当前章节索引可能超出收到的列表，插件访问前须检查范围。即使移除全部章节仍超限的消息会被拒绝。
- `control_playback` 开放完整类型化控制命令（全用强类型枚举，绝不透传原始 mpv 字符串）：`TogglePlayback`、`SetPaused`、`StopPlayback`、`SeekRelative`/`SeekAbsolute`/`SeekPercent`、`FrameStep`/`FrameBackStep`、`NextChapter`/`PrevChapter`/`SelectChapter`、`SubSeekPrev`/`SubSeekNext`、`SetSpeed`、`SetVolume`（`0..=200`）、`ToggleMute`、`OpenNext`/`OpenPrevious`、`ToggleFavorite`、`SetAbLoop`/`ClearAbLoop`、`SelectSubtitleTrack`/`SelectSecondarySubtitleTrack`/`SelectAudioTrack`、`ToggleSubtitles`/`ToggleSecondarySubtitles`、`SetSubtitleDelay`/`SetSubtitlePosition`、`SetAudioDelay`/`SetAudioEqPreset`/`SetAudioChannels`、`SetLoop`、`CycleAspect`/`SetAspect`、`RotateMedia`/`ToggleHFlip`/`ToggleVFlip`、`SetVideoEq`/`ResetVideoEq`、`SetDeinterlace`、`TakeScreenshot`、`ToggleFullscreen`、`SetAlwaysOnTop`，以及队列管理 `QueueRemove`/`QueueClear`/`QueuePlayIndex`/`SetQueueOrder`。
- 拥有 `media_source` 的插件可发送严格限定在自身已声明 `source_id` 内的 `OpenSourceEntry`、`OpenSourceFolder`、`SwitchVariant`（同时授予 `control_playback` 时可发 `QueueAdd`，单次 ≤ 200 项）；`SourceEntry` 另支持 `badge`、`description`、`watched_ratio`、右键动作 `actions`（触发 `HostEvent::SourceEntryAction`）与 `playable_folder`，`SourcePage` 支持 `breadcrumbs`，`ResolvedMedia` 支持 `start_position_secs`/`chapters`/`heat`/`skip`。
- `notifications` 除 `ShowToast` 外另开放 `ShowOsd` 轻提示；`ui_sidebar` 开放 `FocusSidebar`；无需额外权限即可使用 `CopyToClipboard`（≤ 64 KiB UTF-8），但宿主强制校验当前事件回合为真实用户交互（`Command` / 点击 `Action` / `ModalSubmit` / `SourceEntryAction`），严禁 `Tick` / `ViewTimer` / `Completed` 后台静默写剪贴板。后台事件触发的 `TakeScreenshot` 只保存文件，用户交互触发的截图按播放器设置决定是否复制。

**声明式 UI 槽位、增量控件与矢量叠层（两层自由度哲学）**：
- **面板与多行文本**　从清单 API `0.1.4` 起，`ui_dock_panel` 配合 `dock_panel` 事件与 `dock_panels` 声明提供原生面板。`Document` 可用于面板、侧栏和弹窗。侧栏和弹窗里的短文输入用 `TextArea`。文档需要订阅 `text_area`，自动交付编辑内容还需 `ui_text_changes`。详见[开发指南](PLUGIN_PANELS.md)。
- **侧栏与弹窗（`UiSidebar` / `UiModal`）**：单面板上限为 **64** 分区、**512** 控件、容器嵌套深度 **≤ 4**；共用 `Widget` 控件树支持布局与富媒原语 `Row`、`Column`、`Card`、`Badge`、`Image`（远端 `NetHttp` 缩略图或安全子集静态内联 SVG，二选一）。仅在 `PluginModal`（含在侧栏中内联显示的弹窗）中，7 类表单/布局控件（`Label`/`Input`/`Toggle`/`Select`/`Row`/`Column`/`Card`）支持通用声明式条件显隐 `visible_when: Option<FieldCondition>`，同步控制渲染、Tab 焦点轮转与提交值收集。普通 `SidebarPanel` 不求值这些条件，插件应在生成面板时自行选择可见控件。宿主为 `Label`/`Stat`/`Progress`/`Button`/`ListItem`/`StatusBadge`/`ToolbarButton` 提供色彩、禁用、提示与次级操作等可选样式字段；`SidebarSection` 支持 `collapsible`/`collapsed` 折叠；`PluginModal` 支持自定义 `width`（`320..=920`）、`max_height`（`240..=820`）、`hide_footer`、次级提交动作 `secondary_actions: Vec<ModalAction>`（点击时收集当前可见字段并派发 `HostEvent::ModalSubmit { action: Some(id), .. }`，主提交 `action: None`）与页脚状态行 `status: Option<ModalStatus>`；`ViewTimer` 最小间隔为 `250..=300_000 ms`（隐藏面板自动停表）。侧栏提供「播放列表 / 浏览」（`SidebarTab::{Playlist, Browse}`）两页；数据源提供方在 `Manifest.source_provider` 可声明可选 `short_name`，失败时通过结构化 `HostCommand::SourceError { request_id, message, kind: SourceErrorKind, focus_field }` 驱动侧栏恢复与表单字段聚焦。
- **底栏状态与工具栏槽位（`UiStatus` / `UiToolbar`）** 随底栏可用宽度变化。`UiStatus` 在有可用槽位时显示 **2 至 6** 枚徽标，每个插件经 `SetStatuses` 最多声明 **8** 枚。`UiToolbar` 有独立的内联槽位，底栏过窄时通过「更多」访问隐藏的插件按钮和状态徽标。槽位可用时，按实测底栏逻辑宽度除以界面缩放比例计算。归一化宽度小于 1120 时最多显示 **2** 枚，达到 1120、1440、1760 时分别增至 **4、8、12** 枚。多出的按钮和徽标由 `+N` 打开 `PluginOverflow` 浮层。按钮 ID 与 `plugin_id` 一起标识操作。
- **视口叠层（`UiOverlay` / `TimedOverlay`）**：解除大面积 `OverlayNode::Box` 透明度封顶与强制边框，上限提升至 **256** 节点、总元素成本 **2,048**、`Bars` **256** 柱，并对齐校验与渲染边界（`Box` 圆角 `0..=64` / 描边 `0..=16`、`Line` 线宽 `0.5..=16`、`Text` 字号 `8..=160`、`Grid` `1..=32`、`Crosshair` `0.005..=1.0`）；支持矢量折线/多边形 `OverlayNode::Polyline`（≤ 256 点）与正圆 `OverlayNode::Circle`，`TimedOverlay` 文本弹幕/字幕（`CueContent::Text`）支持独立 `opacity` 与 `bg` 背景色。为确保完全可恢复，全局逃生键 `⌘⌥⇧R` / `Ctrl+Alt+Shift+R`（`ResetAppearance`）除禁用主题插件与关闭弹窗外，会同步清空全部静态与时间轴叠层，并自动禁用持有大面积不透明视口遮罩（`w * h > 0.65 && fill && opacity > 0.75`）的非主题插件以阻断重绘循环（良性参考线插件如 `iris.guides` 保持启用）。

**纯声明式与运行期主题及壳层契约（`UiThemeSpec` + `UiShellSpec`）**：
- 插件通过 `Manifest.theme` 或运行期 `HostCommand::SetTheme { theme: Option<Box<UiThemeSpec>> }` 声明视觉主题与可选外观壳层提示（均严格 `deny_unknown_fields`）：包含 `mode`、24 项组件级色彩（含 `accent_text` 与 `danger`，支持 `#RRGGBB` / `#RRGGBBAA` 及 `#00000000` 全透明无边框分割线）、放宽的栏高/行高/圆角指标（`titlebar_height` `20..=96`、`dock_height` `28..=120`、`row_height` `18..=72`、`corner_radius` `0..=32` 及独立 `corner_radius_md`/`corner_radius_sm`）、`ui_font`/`mono_font`、最多 **128** 枚安全静态 `<svg>...</svg>` 图标覆盖（同时支持宿主图标覆写与插件自定义图标名），以及仅含 3 项外观覆盖的可选 `shell: Option<UiShellSpec>`：`hide_dividers`（隐藏标题栏/底栏边框、侧栏分区与边线以及底栏控件组竖向分隔线并保留原有间距）、`floating_dock_max_width`（`0` 表示全宽，其余钳制至 `420..=1600`）、`dock_margin`（钳制至 `0..=48`）。栏高和行高按标准档理解，随用户「界面大小」按比例变化。顶层 `Manifest.chrome` 保持禁用；纯声明式包无须 `entry`。
- **主题插画**。已授权且当前选中的主题可以在包内放置 `assets/theme/illustration.png`（静态 PNG，≤ 1 MiB，宽高各 ≤ 768 像素，推荐正方形）。宿主按安装身份与内容摘要读取，在首页留白区、无封面音频卡片及宽窗媒体标题栏使用。首页可额外提供 `theme.icons["illustration-frame"]`，这是 3∶1 的单色静态 SVG，按 `accent` 着色，中间三分之一留给原图。空间不足时先隐藏装饰，再收起首页插画。缺失或无效的插画不占位。图片不参与媒体尺寸计算，不替换专辑封面，也不遮盖照片和视频。
- **主题首页图**。主题还可以放置 `assets/theme/home.png`（静态 PNG，≤ 1 MiB，宽高各 ≤ 1536 像素，正方形，主体靠右下，左侧和上侧留透明渐变）。首页空间足够时改为左文右图：左侧是按本机时间变化的问候、打开文件与网络流入口和最近 3 条记录，右下角贴放这张图。标准界面大小下，媒体区约需 780 × 477。空间不足、缺失或无效时使用原首页。
- **权限、布局分离原则与零家长式配色篡改**：选用或覆写主题均须已授予 `ui_theme`（`Capability::UiTheme`），未授权 `select_theme` 返回 `Err(ErrorCode::Denied)`。壳层布局在 `iris-app::EffectiveShellConfig::resolve` 中严格按**用户设置决定窗口结构（`WindowFrame`（`Standard` / `Frameless`）× `DockStyle`（`Standard` / `Floating`）× `FitWindowToVideoPreference`），活跃主题仅叠加上述 3 项外观覆盖**解析，切换主题绝不改写用户的边框、底栏样式或贴合视频开关。内置 6 套配色仍受 WCAG AA 单测保护；插件主题不再被强制改写对比度或色相，宿主仅强制 `window_bg |= 0xFF` 守护原生视频底层合成。所有宿主权限审核弹窗（`HostConsent`）始终锁定内置 `"graphite"` 渲染。用户选择无边框时，首页和停靠侧栏保留完整顶栏，单独观看时移到上沿可唤出同一顶栏。工作区、边框、设置、侧栏和原生窗控由宿主统一提供。视口右键菜单保留恢复默认外观入口。
- **3 态运行期 `SetTheme` 语义**：`HostCommand::SetTheme` 受 500ms 限流，并在宿主内按 `Manifest` / `Runtime` / `Cleared` 三态管理——初始生效静态 `Manifest`；`SetTheme { theme: Some(spec) }` 切换为 `Runtime` 覆盖；`SetTheme { theme: None }` 进入 `Cleared` 彻底清空（不回滚到 `manifest.theme`）；仅在插件重绑或重载时恢复 `Manifest`。非当前选中主题的插件发送 `SetTheme` 仅更新自身槽位，不置脏也不触发主窗口重绘。

**工作区预设与单插件预设模式**：
- 每个插件最多拥有 **1 个**工作区预设：可通过 `Manifest.preset` 静态声明（纯声明式包无须 `entry` 亦可提供预设），或在运行期使用 `HostCommand::SetPreset { preset: Option<Box<PresetSpec>> }` 动态设置或清空（500ms 限流，与 `SetTheme` 一致采用 `Manifest` / `Runtime` / `Cleared` 三态槽位）。`PresetSpec` 严格 `deny_unknown_fields`，包含 `name` / `description` / `icon` / `layout`（含正交 `window_frame: Option<PresetWindowFrame>`、`dock_style: Option<PresetDockStyle>`、`fit_window_to_video: Option<bool>` 等） / `playback` / `open_source_id`。SDK 提供 `iris_plugin_sdk::preset::{PresetBuilder, PresetLayoutBuilder, PresetPlaybackBuilder, set_preset, activate_preset, deactivate_preset}` 辅助构造器（`PresetBuilder::new(name)`）。
- **单向安全隔离边界**：插件预设在结构上禁止启用/禁用其他插件，也禁止引用其他插件的主题；`layout.theme: "self"` 受 `Capability::UiTheme` 门禁（未授权时自动忽略），内置主题 ID 仅限 6 个宿主规范值（`graphite`/`oled`/`studio`/`glacier`/`daylight`/`paper`）；`open_source_id` 受 `Capability::MediaSource` 门禁且严格限定在所属插件自身已声明的 `source_id` 内；特权实时播放与窗口置顶项（`speed`/`aspect`/`volume_boost`/`audio_eq_preset`/`audio_channels`/`deinterlace`/`sub_pos`/`always_on_top`）受 `Capability::ControlPlayback` 门禁。
- **专属侧栏（`layout.exclusive_sidebar: true`）**：插件预设激活期间，侧栏只显示该插件自己的面板，隐藏「播放列表 / 浏览」标签条与插件管理入口；其他插件的侧栏面板、工具栏按钮和状态徽章同时隐藏。空白视口也不再显示打开本地文件、管理数据源和最近播放，只留一句提示。需要 `Capability::UiSidebar`；该插件没有在显示的侧栏面板时（未就绪、崩溃或已清空）自动退回普通侧栏，避免空侧栏。只改变显示，不改写用户保存的侧栏标签，退出预设即恢复；预设菜单、设置和应用菜单入口始终保留作为退路。
- **生命周期协作与用户交互门禁**：用户从标题栏右上角预设下拉菜单、命令面板、快捷键或插件详情页切入/切出插件预设（规范 ID `plugin:<plugin_id>`，与主题 `plugin:<plugin_id>` 对称）时，宿主自动单播单元事件 `HostEvent::PresetActivated` 与 `HostEvent::PresetDeactivated` 供插件同步开关弹幕/HUD/侧栏状态；插件在响应真实用户交互（`Command` / `Action` / `ModalSubmit` / `SourceEntryAction`）时可通过 `HostCommand::ActivatePreset { active: true | false }` 激活自身预设或退回 `"default"`，后台 `Tick`/`ViewTimer`/`Completed` 调用将返回 `ErrorCode::Denied`，且程序化激活同样校验对应权限（`ControlPlayback` / `UiTheme` / `UiSidebar`），禁止零权限插件借 `SetPreset` + `ActivatePreset` 越权改动播放或窗口状态。切回 `"default"` 始终完整恢复用户的个人基线配置，不污染 `settings.conf`。

**声明式与 Wasm 增强自定义工作台、本地化、组件槽位与自动化规则（API `0.1.x`）**：
- **声明式工作台（`Manifest.workbench` / `WorkbenchViewDoc`）**：支持纯声明式工作台包（`entry: null`，零 Wasm / 零权限）与可选 Wasm 局部增强。`WorkbenchSpec` 声明主视图 JSON（`view`）、可选窗口初始尺寸与边框（`WorkbenchWindowSpec`，`240..=3840 × 120..=2160`）、最多 **128** 枚安全静态 SVG 图标（`icons`）及最多 **8** 个辅助窗（`AuxiliaryWindowSpec`，由 `ViewAction::OpenAuxiliary` 打开；辅助窗禁止放置媒体视口与嵌套再开辅助窗）。视图树 `ViewNode` 包含 15 类受控原语，分别为`Canvas`、`Flow`（含 `compact_below` 响应式切换）、`Pages`（多页声明式导航）、`List`、`Grid`（由 `GridMetrics` 统一计算列数与虚拟化可见行，`min_column_width >= 48`、`prefetch_rows <= 4`）、`Range`（支持条形与弧形 `ArcSpec` 拖动几何与中心死区保护）、`Button`、`Text`（`Time`/`Percent`/`Speed`/`Plain` 宿主格式化）、`Viewport`（每个主工作台布局至多 **1** 个原生矩形媒体视口，禁止置于模板或 `Region` 内）、`Slot`、`Region`（含无 Wasm 或故障时的静态 `fallback`）、`SvgDecor`（支持宿主时钟 `DecorClock::{Static, EffectivePlaybackTime, MediaPosition}` 零 Wasm 唤醒旋转）、`Line`、`ComponentValue` 与 `ComponentSwitch`。单视图树限 **512** 节点、深度 **≤ 16**。宿主与 SDK 通过 `WorkbenchViewDoc::validate_for_api` 校验清单门槛并计算 `DerivedWorkbenchScope`，在审核/切换界面向用户呈现工作台直接操作范围；激活态与临时几何覆盖严格为**窗口本地状态**，不影响其他窗口或持久化基线。
- **可选 Wasm 非交互装饰区域与窄章节权限**：声明了 `ViewNode::Region` 的 Wasm 插件可响应 `HostEvent::WorkbenchRegionRequest` 并发送 `HostCommand::SetWorkbenchRegion { region_id, generation, nodes }`，仅可提交最多 **256** 个严格非交互矢量图元 `DecorNode::{Line, Arc, Circle, Polyline}`（零按钮、零动作、零文本/URL，不按帧驱动）。仅需绘制章节刻度而无需读取完整播放状态的插件可只申请窄权限 `Capability::ReadChapters`（`read_chapters`），此时播放快照只提供 `duration` 和 `chapters`。
- **每包 / 每窗隔离自定义字体与显式 RTL 双向布局镜像（API `0.1.5`）**：插件可在 `theme.fonts` 或 `workbench.fonts` 中声明至多 2 个槽位（`"ui"` / `"mono"`）指向包内只读 `assets/*.ttf` / `.otf` 文件（单文件 ≤ 4 MiB），并在 `theme.direction` / `workbench.direction` / `ViewNode::Flow.{layout_direction, align, padding_start, padding_end}` 中声明显式结构化布局方向（`"ltr"` | `"rtl"`，未显式指定时按当前工作台 BCP-47 语言标签自动识别阿拉伯语/希伯来语/波斯语/乌尔都语等 RTL 语言）。宿主纯 Rust SFNT 校验器拒绝字体合集（`ttcf`）、Web 压缩包（`wOFF`/`wOF2`）、越界/重叠/坏校验和表与内嵌 `SVG ` 表，并将 `name` 表家族名确定性重写为保留前缀 `irf-{u|m}-{22hex}`（按 `(plugin_id, install_digest, generation, slot)` 唯一派生，同步重算表校验和与 `head.checkSumAdjustment`），且严格在归属窗口内解析（不写入进程级全局字体且屏蔽外部 `irf-` 引用，安全授权弹窗始终锁定内置字体），彻底消除跨窗口与卸载/重载后的字体残留。RTL 模式镜像水平行顺序、起止对齐与逻辑边距、`Grid` 行序、`Pages` 导航栏与方向提示、辅助窗关闭按钮及 `Range`（条形与弧形）进度方向与指针/方向键交互，同时保持 `is_bidi_control` 双向控制字符拒收红线不变。
- **包内本地化目录（`Manifest.locales`）**：`PluginLocalesSpec` 声明 `default_locale` 与最多 **32** 份 `assets/*.json` `LocaleCatalog`（单文件 ≤ **512** 条消息、单条 ≤ **1024 B**、格式化结果 ≤ **2048 B**）。宿主按 BCP-47 校验标签并执行 CLDR 字形感知解析（`resolve_locale_tag`：`zh-TW`/`zh-HK`/`zh-MO` 归 `Hant`、`zh-CN`/`zh-SG` 归 `Hans`，`zh-Hant` 绝不回退至 `zh-Hans`）；缺失键按整条回退至 `default_locale`，`format_message_with_fallback` 仅执行单遍非递归 `{name}` 占位替换。
- **工作台与组件分页**　每个 `Pages` 从自己的 `start` 开始，按视图内的结构路径独立保存历史。跳转从当前容器逐级向外查找，不跨组件边界。隐藏分支、卸载或替换后的组件不能再接收旧回调。`Canvas` 内没有坐标的布局容器按声明顺序横向排列，矢量图和带坐标的控件仍使用画布坐标。目录条目的显示、播放、菜单和导航使用该页绑定的访问记录，绑定失效后停止操作。进度控件的鼠标、键盘与辅助功能输入都校验所属挂载、当前页面和媒体代次。
- **规则归属**　从 API `0.1.4` 起，SDK `ui::playback::apply_auto_rule` 可显式指定规则。例如 `{"command":"apply_auto_rule","rule_id":"podcast","value":{"command":"set_speed","speed":1.5}}`。宿主要求当前插件声明该 ID 及其控制键。普通播放命令统一归插件，不推断规则。安装标识、包摘要、播放控制授权和规则声明共同决定控制权是否有效。宿主按控制项分别保留待裁决命令。确认和取消都绑定具体请求，替换后的旧回调失效。裁决时复核双方，只有播放器接受提交才切换控制方并记录偏好。`default_enabled` 用于默认唤醒，不决定命令归属。自动倍速在规则释放、停止或切换媒体时恢复，手动或预设接管后保留新值。长按期间暂存规则目标，松键提交失败时恢复上一个已接受的倍速。手动或预设提交失败不会取消长按恢复。临时加速与自动倍速都不会写入用户设置。开启记忆倍速后，切换媒体再启动自动化也会保存先前手动选择的倍速。首选控制方接管会同时撤回该项已失效的冲突。
- **工作台动态组件** 详见[组件作者指南](PLUGIN_COMPONENTS.md)。从清单 API `0.1.2` 起，订阅 `component_use` 的 Wasm 提供者可以在自己的组件中展示时长、触发本包已声明的命令、设置 HUD。首次使用由用户选择。宿主按当前贡献核对命令和字段，按使用期交付回执与快照，外层工作台只决定摆放位置。动态贡献不适用于列表模板、画布、区域回退或辅助窗。静态贡献保留原有宿主动作。
- **声明式组件槽位、自动化规则与不透明源摘要**：`Manifest.component_slots` 允许声明最多 **16** 个 `ComponentSlotSpec` 嵌入工作台 `ViewNode::Slot`；`Manifest.auto_rules` 允许带 Wasm `entry` 且授予 `control_playback` 的插件声明最多 **16** 条 `AutoRuleSpec`（可控键 `PlaybackSpeed`/`AspectRatio`/`SubtitleSelection`/`Deinterlace`/`AudioEq`），运行期接入每会话 `SessionOwnership` 手动接管与冲突仲裁（用户主动改动立即接管当前媒体，多规则竞争显式呈报冲突）。拥有 `media_source` 的插件可通过 `HostCommand::PublishSourceSummaries` 为自身数据源发布最多 **256** 条轻量不透明 `SourceEntrySummary`（仅含 `entry_id`/`display_name`/可选 `icon`，严禁 URL、令牌或凭据），持久化于 `<state_dir>/<installation_id>.summaries.json`，使宿主在插件处于 `Dormant` 态时即可零 Wasm 唤醒展示源入口摘要（卸载、摘要变更或撤销 `media_source` 时自动失效）。

**宿主中介受限字幕翻译传输（`Manifest.subtitle_transfer` + `Capability::SubtitleTranslate`）**：
- 清单声明 `subtitle_translate` 权限时必须同时提供 `Manifest.subtitle_transfer: SubtitleTransferSpec`，且**强制禁止与任何原始网络能力（`net_http`/`net_ws`/`net_tcp`）同时申请**，从结构上隔离联网共享 Wasm 实例与字幕明文。
- 支持两种传输边界（`SubtitleTransferMode`）：
  - `local_only`：`endpoints` 必须为空，宿主将可读文本字幕作为受控 Blob 随 `HostEvent::SubtitleTranslateRequest` 交付本地 Wasm 翻译，零外部网络外发；
  - `host_mediated`：须声明 **1..=8** 个 HTTPS 端点（`max_payload_bytes <= 1 MiB` 与可选透明说明 `disclosure`）；字幕明文**永不进入 Wasm 内存**，宿主下发不透明 `transfer_ref`（置于 `source_blob` 字段），插件通过 `HostCommand::ExecuteScopedSubtitleTransfer` 提交 ≤ 64 KiB 请求模板，由宿主在宿主内存完成 `{{subtitle}}` 替换并向用户明确同意的唯一声明 HTTPS 端点（Server A）发起**至多一次、禁用 30x 重定向、严格固定目标地址**的受限请求（Server B 接收 0 字节），响应经 `HostEvent::SubtitleTransferCompleted` 返回，插件解析后调用 `HostCommand::SubmitTranslatedSubtitle` 提交译文。
- 单次授权（`SubtitleTransferGrant`，120s TTL，每宿主活跃上限 16 条）绑定 `session_id`、`media_generation`、`track_id`、`track_revision`、`installation_id`、`content_digest` 与 `workbench_instance_id`：普通 seek 容忍不失效；轨道修订变更、切集、关闭工作台、权限撤销、包摘要变化、过期或重放均拒绝交付（0 交付），且日志与运行诊断严格零字幕明文。

插件可无需额外权限发送 `HostCommand::Log { level, message }`，由宿主统一 20 条/秒限流、脱敏后写入结构化日志及每插件 64 条诊断环形缓冲（超限丢弃记入 `dropped_logs`），与 `GuestError`、命令校验失败、Wasm trap 和实时 `Ledger` 配额一并呈现在插件诊断抽屉中。

### 升级插件接口时的版本契约

`api_version`、协议与 ABI、`min_iris_version`、插件自己的发布版本分别检查。仓库索引满足最低应用版本时，宿主仍要验证接口兼容、权限和事件订阅。遇到不兼容或缺失的 `api_version`，在加载 Wasm 前即拒绝并指出需要更新的是插件还是 Iris。

### 工作台播放控制

清单接口 `0.1.3` 的工作台和静态组件可以直接使用本窗播放器。宿主从播放缓存绘制文字和滑块，用户操作沿用原生播放器入口。[Amber Dial 示例](../examples/plugins/amber-dial/assets/player.json)没有 Wasm，权限列表为空。布局无法取得原始播放器数据，也没有后台 `control_playback` 权限。

| 位置 | 声明 | 显示或操作 |
| --- | --- | --- |
| `text.bind` | `playback.duration` | 默认按时间显示，`plain` 返回秒数。直播和未知时长使用节点的备用文字 |
| `text.bind` 或标签 | `playback.paused`、`playback.buffering`、`playback.seekable`、`playback.muted` | 宿主本地化状态文字。进度条和定位状态共用同一个可用性判断 |
| `text.bind` | `playback.volume` | 默认或 `percent` 显示用户音量百分比，`plain` 只显示数值。开启音量增强时可超过 100% |
| `text.bind` | `playback.mode` | 显示当前实际生效的播放模式，包含队列顺序和播完此项停止。直播时无此值 |
| `button.action` | `open_previous`、`open_next`、`toggle_mute`、`cycle_playback_mode` | 对当前媒体执行操作，无需 `target`。没有可切项时对应按钮禁用，直播时禁用模式切换 |
| `range` | `playback.volume` 配 `set_volume` | 只支持 `bar`。步长按百分点计算，范围为 `(0, 200]`。键盘和读屏写入用户音量，指针按原生曲线换算 |

```json
{
  "kind": "range", "id": "volume",
  "bind": "playback.volume", "action": "set_volume", "step": 5,
  "shape": { "kind": "bar", "width": 128, "height": 6 },
  "label": { "value": "音量" }
}
```

- 新动作放在主视图或组件的普通布局、画布中。列表模板和只读辅助窗可用文字显示状态。每个本地化模板只接收本节点 `bind` 声明的值，可用 `{value}` 或该字段名引用。
- 没有可用音视频或正在更换媒体时，新读数暂不可用，控件禁用。可在文字节点上提供 `value` 作为备用文字。直播或未知时长可以调音量。
- 进度继续使用 `playback.position` 配 `seek_absolute`，步长按秒计算。音量拖动只预览，松开时提交一次。切换媒体、离开页面或改变音量上限会使原拖动失效。静音保留音量读数。

[播放工作台开发指南](PLUGIN_PLAYBACK.md)列出来源行与稳定媒体身份、跨页整组播放、插播、起点、版本和失败重试的约定。纯布局可用 `media_cover`、`playback_list`、`timed_text`、`audio_levels` 和 `audio_spectrum`。分析另需用户对当前音轨授权。可以同时安装 [playback-desk](../examples/plugins/playback-desk) 与 [virtual-audio](../examples/plugins/virtual-audio) 试用。

## 3. 运行时、安全模式、按需生命周期与故障隔离

**安全模式（Safe Mode）**：通过 `--safe-mode`、冷启动按住 Shift 或连续 2 次未完成正常启动弹窗（`STARTUP_CRASH_LOOP_THRESHOLD = 2`）进入时，宿主调用 `PluginHost::open_safe_mode`：不启动 `Hub`、`RuntimeEngine`、`IoPool` 或 `PluginCoordinator`，零 Wasm 编译与执行，禁用插件主题、插件预设、自定义工作台与后台插件自动更新器；仅提供原生只读插件清单核查（`SafeModeInventory`，损坏目录 Fail-Closed 保留原件）、持久化禁用与安全卸载（同时保持原生照片标注可用）。若已有常规实例运行，单实例冲突守卫拒绝转发或并发写盘并提示先退出旧实例。

普通启动和安全模式共用当前配置目录的实例锁。第二个进程无法获得锁时会在读取启动健康记录和恢复设置前退出。Windows 上普通打开请求仍优先交给现有实例，安全模式请求不转发。

安全模式界面的卸载会保留数据。它和普通卸载共用安装记录校验，先保存恢复身份，再移除安装包。若候选版本尚未完成首次初始化，保留已确认数据并丢弃该候选的暂存写入。用户重装时可明确选择恢复原身份及其状态和凭据。安装记录损坏时，界面保留禁用入口，隐藏卸载按钮。恢复身份损坏或写入失败时，卸载中止并保留原安装。

**按需懒激活与运行依赖透明化**：常规启动与目录扫描仅执行静态包发现（解析 `plugin.json`、预校验 `ValidatedWorkbenchBundle` 与加载不透明 `SourceEntrySummary`），不触发任何 Wasm 编译或实例化；纯声明式主题/预设/工作台进入 `DeclarativeApplied`，未使用的 Wasm 插件保持 `Dormant`。首次用户交互（命令、数据源浏览、URL 匹配、工作台区域请求、字幕翻译）按需唤醒目标插件，多窗口并发请求合并为单次加载。宿主在 `PluginInfo.runtime_state` 向 UI 透明呈现结构化状态：`DeclarativeApplied` / `Dormant` / `Loading` / `Running { reasons }`（列出精确存活原因与计数 `RuntimeReason::{ActiveUi(usize), Streaming(usize), InFlightRequests(usize), BackgroundTasks(usize)}`） / `Standby { since_ms }` / `FaultSuspended { consecutive_init_failures, last_error }` / `SecurityBlocked { code }` / `Disabled`。当全部活跃依赖归零后，控制面进入 `Standby` 并在宿主固定不可配置的 `STANDBY_TTL = 30s` 到期后自动回收 `ControlStore`（保留已编译 `Module` 缓存以加速再唤醒）；任何活跃 `StreamSession` 或媒体增强附件存在时绝不触发回收。

只有工具栏、状态栏等动态入口的 Wasm 插件，可以从插件详情页选择“在此窗口启动”。其他窗口已经运行同一个插件时，本窗口首次操作仍需建立自己的会话。一次性请求完成后，宿主按存活的界面、任务、授权等依赖判断是否进入待机。安装记录有效但无法验证插件包时，保留安装身份供修复审核，禁止激活。

工作台确认只适用于当前窗口中用户看到的安装身份和内容摘要。替换或重装插件后需要重新确认。辅助窗归属于打开它的工作台实例，重复打开同一目标只聚焦已有窗口。退出或切换工作台时一并关闭辅助窗。

工作台每个目录访问独立持有宿主视图，回包必须匹配原请求、访问代次、安装身份、内容摘要及分页游标。标签切换不转移请求。视图被回收后使用已有的有界重查流程。组件卸载时取消该挂载实例的进度拖动与待确认状态。

工作台的“更多操作”使用宿主选择框。用户选择并确认后，宿主复查当前工作台实例、访问编号、提供者安装身份和摘要、来源、目录、条目与操作列表。条目已消失、操作重排或来源发生变化时，用户需要重新选择。返回历史页面不会代为提交。

工作台的整轨翻译入口只读取当前选中的完整外部 WebVTT 或 SRT 文本字幕。宿主列出提供者和具体目的地。只有一条可用路线时预选，目标语言总由用户选择。用户确认后在后台读取，大小上限取插件声明与 1 MiB 中较小者。无法取得整轨时停止请求。切换媒体、字幕内容版本变化、提供者被替换或工作台退出后，旧确认失效。普通跳转保留当前轨道授权。从 API `0.1.2` 起，`SubtitleTranslateRequest.endpoint_index` 是用户所选端点在当前安装清单 `subtitle_transfer.endpoints` 中从零开始的序号。本地模式省略该字段。插件按清单原序向 SDK `ScopedSubtitleTransferBuilder::for_route` 提供端点表，缺失或越界时停止。事件不携带目标 URL，序号只用于选路。使用 `host_mediated` 的插件提交端点时必须与授权一致，不匹配即拒绝，宿主不会替换目的地重试。

**本窗口的自动唤醒**　插件详情页可以选择关闭、视频、音频或照片。仅已启用、具备 `read_state` 和 `control_playback` 权限、声明至少一条 `default_enabled` 规则的 Wasm 插件提供此入口。初始为关闭，作者声明不能代替用户选择。选择绑定当前窗口、安装身份和内容摘要。同一媒体代次只公告一次，只有类型匹配才会因此唤醒插件。自动公告不表示用户点击，不增加文件、网络或字幕权限。关窗、停用、故障挂起、换包后需要重新选择。关闭唤醒不卸载已运行的实例，普通订阅事件和已有权限仍按各自规则处理。这里只配置唤醒时机，具体规则由插件处理。

**官方 WebDAV 容量**　将 XML 节点上限和目录溢出归类为容量错误，保留选择更深起始目录的操作提示。响应上限 32 MiB，XML 节点上限 524,288，目录上限 10,000，解析后缓存另受 8 MiB 估算预算约束，单文件名支持至 1,024 字节 UTF-8（完整覆盖 CJK 255 字符文件名且忽略无关非媒体文件），目录 `PROPFIND` 超时上限 60 秒。客户端从一次完整的 `PROPFIND` 结果分页，超限不会返回截断的成功页。

**可归因故障隔离与 `PendingFirstUse` 更新提交边界**：可归因的 Wasm 初始化失败（trap、超时、非法 ABI/命令或 Guest 初始化报错）按 `(version, content_digest)` 持久化于 `plugins-v2/faults/<installation_id>.json`（`FaultStore`），非可归因的外部/宿主错误（取消、网络、配额、撤销、I/O）不计次，多窗共享初始化失败只计 1 次；正常安装连续 2 次可归因失败进入 `FaultSuspended`（用户可在插件详情页触发显式单次手动重试）。原地更新写入 `UpdateCommitState::PendingFirstUse` 并保留 `PreviousGoodRecord`：候选版本在首次激活即发生 1 次可归因失败时，宿主立即丢弃该候选的暂存状态写入，仅在旧包仍满足当前接口校验且未封禁时回滚至旧包——绝不覆写更新后已确认的新数据，也绝不复活更新后被用户撤销的权限；首次激活成功后原子晋升为 `UpdateCommitState::Confirmed`。

**暂存状态恢复**　暂存记录保存写入前正式文件的修订号 `base_revision` 和原始字节摘要 `base_file`。只有来源与当前正式文件一致，且安装记录已经确认对应的插件内容时，才能在重启后提交。缺少来源摘要只允许从修订号零且没有正式文件的状态开始。若正式文件修订号相同但内容已变，或缺少核对所需的摘要，宿主拒绝覆盖并保留两份文件。若正式文件修订号更高，恢复时保留正式文件并清理已被取代的暂存。正式状态格式不变。

**社区包原地升级**　同一安装身份下，自动更新跳过已暂停的候选内容摘要。手动检查该候选会要求审核。审核通过的候选仍为 `PendingFirstUse`。保留已确认包并重新审核时，本次首次使用的失败次数从零开始，故障记录仍保留暂停状态及上次错误，重启后也须显式重试才可启动。若首次启动失败且已记入暂停记录，回滚在写盘时被中断，下次正常扫描会复核已确认包并继续回滚。审核更新和开发目录热重载均保留禁用状态。策略变更只更新同一安装及仓库的偏好。安装变更或重试期间过期的扫描结果会丢弃并重新扫描。回滚保留同源安装最新的自动更新和版本固定策略，发布标签与归档摘要随已确认的包恢复。

**官方包恢复**　当前包和恢复包均由宿主内嵌索引固定插件 ID、版本、完整归档 SHA-256 和内容摘要。安装、复用磁盘对象和加载时都必须匹配。官方包扩大权限时，用户审核的是原安装的权限变更，保留安装身份和禁用状态。在候选包首次使用前切回上次已确认的内嵌包，校验通过后仍为已确认状态。候选包首次使用失败并在该安装身份下暂停后，只能恢复该安装保留的已确认对象。恢复时复核接口和授权，不恢复已撤销的权限。连续换版遇到已暂停的内嵌版本时，未确认的中间包必须先退回其已确认对象，无法验证则阻止加载。重启后保留恢复结果，后续不同摘要的新包仍可升级。切回已暂停的已确认包或恢复包本身再被暂停时，仍显示已验证的身份，并阻止执行，直到用户显式重试。该索引不适用于社区包。

**发版门禁**　在包含完整正式标签的检出目录执行 `python3 -B scripts/release/plugin_rollback.py --version <待发布版本号> --write`，版本号不带 v。提交生成的 `Resources/PluginRollback.json`。脚本从冻结契约的起始发行版 v0.0.43 到待发布版本之前的每个正式标签读取官方包，校验清单、接口、归档和内容摘要，按插件及内容摘要去重。当期内嵌包也必须通过校验并与历史归档比对，但只在发布后才可进入后续版本的恢复索引。缺失标签、同内容对应不同归档或校验失败均阻止生成。发布工作流只读重算并逐字节核对索引，不从用户安装记录获取信任。

每个安装身份共享一个 ControlStore；进程级 `WindowManager` 持有共享 `Arc<PluginHost>`，支持最多 `MAX_PLUGIN_WINDOWS = 4` 个并发插件窗口会话（第 5 个及以上窗口优雅降级为原生播放、不打开新插件会话），线协议按单调递增的 `window: Id` 会话纪元令牌与 `WindowOpened`/`WindowClosed` 事件隔离多窗及关窗重开。每路需要 Guest 读取的播放会话有独立 StreamStore，共享已编译 Module；目录或配置等待不占播放 Store。

控制面采用有界、严格 JSON；宿主导入 `host_submit` 立即返回请求 ID，后台完成以事件交付。回调不能阻塞等待网络或用户。64 位 ID/长度以十进制字符串编码，`u64(ptr,len)` 为高 32 位指针、低 32 位长度。消息上限 64 KiB、单次 Blob 1 MiB，错误表及导出签名见 [ABI 规范](PLUGIN_V2_ARCHITECTURE.md#4-abi-v2控制编码字节与所有权)。

Guest 输出和 Blob 需遵循转移/关闭约定；任何跨 Guest 调用保存 `Memory` 借用的实现都不符合契约。`memory.grow` 后必须重新取得范围。短读、EOF、取消各有明确返回值，不能把空缓冲当作未完成轮询。SDK 负责基础编解码与内存交接，但业务请求和资源仍须正确结束。

请求、窗口、媒体、seek、流上下文分别有作用域与代次。普通 seek 取消旧流读取，保留同窗口的目录/配置请求；切集或关闭撤销媒体作用域（`Role::Stream` HTTP、WS/TCP 套接字与私有临时产物），而控制面（`Role::Control`）HTTP 请求（`OriginLookup`/`HttpStart`/`HttpRead`/`HttpWrite`）、安装级状态读写（`StorageExecutor`）、OAuth 浏览器登录（`AuthExecutor`）与 `RequestOrigin` 仅绑定 `(window, generation.context)`，切视频不再误杀正在同步的侧栏/目录/配置或登录流程（`SourceResolve` 等可取消请求仍通过 `request_cancel` 立即中止并回收配额）。状态存储配额提升至单插件 **1 MiB** 总量 / **512** 键 / 单值 **48 KiB**，并开放 `Task::StateList { prefix }` 枚举键名。晚到结果在交付和应用前复核；取消中的作业仍占账本，直到实际退出。Epoch 是执行中断的墙钟机制，不能代替宿主 I/O 超时与取消。

## 4. 网络、登录和文件权限

网络同时需要传输能力（`net_http`/`net_ws`/`net_tcp`）与目的地授权（`net_hosts` 或 `net_public`）。`net_public` 仅允许公网，不自动允许私网。初始请求、每次重定向、DNS 解析后实际连接及宿主代发流/字幕/缩略图都使用所属插件的策略；公网请求不能借 NAS 授权跳进内网。

NAS 等私有服务经宿主确认具体 Origin 与地址集合（每插件持久化 `OriginStore` 上限提升至 **64** 条；`RequestOrigin` 仅需 `net_http`/`net_ws`/`net_tcp` 不再强绑 `ui_modal`，`BeginAuth`/`OpenAuth` 允许 `net_http` 或 `ui_modal` 触发）。HTTP 明文凭据另行确认，DNS 改变不能悄悄扩大授权。跨源时剥离敏感头；凭据、Cookie、OAuth state/PKCE 均受各自作用域、配额和期限约束：私网 `ConfirmedOrigin` CookieJar 保持严格精确源匹配，公网 `NetworkExecutor` CookieJar 支持受 `NetworkGrant`、≥ 2 级非公共后缀及 `Secure`/`__Secure-`/`__Host-` 不变量约束的 RFC 6265 `Domain=` 子域共享（绝不泄露至私网）。插件表单和域名匹配声明本身不算授权。

`read_media_audio`（清单接口 `0.1.5` 起，须同时声明 `read_state`）允许插件用 `ops::read_media_audio` 分段读取当前本地文件所选内置音轨的原始声音，每次最多 15 秒。它可以与 `net_http` 同用，因此用户授权后插件能把声音发往自己获准访问的地址；请在插件界面写明发给谁。网络媒体、外置音轨、私密媒体和隐私模式下不可读。`read_state` 仅授予播放快照及当前授权媒体指纹（`HashCurrentMedia`），不授予任意文件读取；仅需读取章节列表（如工作台章节刻度区域）时应改申请更窄的 `read_chapters`。`annotations` 仅操作用户选定媒体的应用标记；私有临时产物（`ArtifactBegin` / `ArtifactWrite` / `ArtifactRead`）受配额目录隔离，仅作为惰性数据句柄使用。

`read_local_files`（清单接口 `0.1.5` 起）用于读取本机其他工具已有的登录信息。清单必须在 `local_files` 里逐个写明文件，例如 `["~/.demo/auth.json"]`：只接受用户主目录下的完整路径，最多 8 个，不能写目录、通配符或 `..`。安装时，宿主会把这些路径逐条列给用户；升级后清单有变化时须重新确认。插件用 `ops::read_local_file` 按清单里的原文读取，每个文件最多 256 KiB，只读，不跟随文件本身的符号链接。文件不存在时返回 `IoError`。读到的内容可以随网络请求发出，请只声明必需的文件，并把其中的密钥字段名加进 `sensitive_keys`。

## 5. 三种流源与媒体增强

| 流源 | 约定 |
|---|---|
| DirectHttp | 宿主拉取授权 HTTP 流（含远端 HLS 自动重写），校验备用表示与范围语义，可附独立音轨 |
| RandomAccess | Guest 根据 offset/len 提供有界字节，宿主处理 Range/HEAD/EOF |
| VirtualManifest | 结构化 `VirtualHls`；宿主生成仅含本会话能力 URL 的清单 |

原始 `.m3u8` 不能直接交给 libmpv；不支持的标签/格式明确失败，不回退未经清洗文本。会话令牌支持合法的重复 Range，不能跨会话复用。插件只负责字节和元数据，实际解复用、解码和硬件加速依赖媒体库与驱动。

`media_enhance` 允许受限字幕（支持远端 `RemoteResource`、私有产物 `Artifact` 或 ≤ 1 MiB 内联 UTF-8 `EnhancementResource::Blob`，支持 SRT/VTT/ASS 并严格拦截 `[Fonts]`/`[Graphics]`）、音轨、监看 LUT 与时间轴元数据。时间轴包含最多 1,000 个章节、256 个热力区间、64 个跳过区间；区间有序、不重叠，最多覆盖 7 天。跳过是用户点击操作，不会因提交元数据自动 seek。

TimedOverlayTrack 使用宿主播放时钟和驻留窗口，默认过去 30 秒至未来 120 秒；每插件至多 10,000 条/4 MiB，窗口外提交返回明确错误。长节目通过窗口分页加载；暂停/空轨道不持续驱动自身动画。标记、评分和颜色写应用数据库，不修改媒体文件。60/120Hz 与 4K 吞吐需另有实测报告。

## 6. 验证与贡献

```text
python3 -B scripts/check-project.py
cargo test --locked --workspace --future-incompat-report   # 含默认启用的纯 WAT ABI v2、安全模式/懒加载与字幕翻译契约测试
cargo clippy --locked --workspace --all-targets -- -D warnings
python3 -B -m unittest scripts/test_iris_plugin_cli.py
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
python3 -B scripts/test-plugin-v2.py --zig <Zig-0.14.1可执行文件>
python3 -B scripts/test-plugin-v2-official.py
python3 -B scripts/test-plugin-v2-examples.py
python3 -B scripts/plugin-ui-harness.py --bin target/release/iris   # 需 --features devtools，实窗几何与主题视觉回归
iris --check-plugin-runtime
iris --check-plugin-archive [--allow-official] <path/to/plugin.irisplugin>
```

`iris --check-plugin-runtime` 校验嵌入包并在实际宿主进程执行 Pulley64 字节码编译、实例化和回调，输出 JSON，不启动 UI 或读取用户插件。`iris --check-plugin-archive [--allow-official] <path>` 离线校验 `.irisplugin` 包（清单、声明式工作台、本地化、安全 SVG、Wasm 魔数、`iris.*` 命名空间与推导授权范围）并输出 JSON（不实例化 Wasm、不启动 UI），同样可供 `scripts/iris-plugin.py check|pack --iris-bin` 调用。CI 在 Windows、macOS Intel/ARM 上运行真实 Guest。发布脚本对签名后的实际产物重复执行冒烟检查。配置了流水线不等于平台已验证，详见实施证据与 [总 issue #2](https://github.com/Alpenl/iris/issues/2)。

### 工具栏实窗验证

运行方法见[实窗交互测试](TESTING.md#无边框窗口键盘工具栏和跨窗口预览)。实窗脚本从 `ui_json.bounds.dock.w` 读取已考虑侧栏和浮动边距的底栏宽度，按 `ui_size` 独立换算，Small、Standard、Large、XLarge 的比例依次为 12/12、13/12、15/12、17/12。脚本同时核对宿主报告的 `layout_scale`。例如底栏宽 1440 且界面为 XLarge，归一化后约为 1016，最多显示两枚按钮。

`plugins.toolbar_total` 是符合显示条件的按钮总数，`toolbar_inline` 表示底栏是否开放内联槽位，`toolbar_visible` 是布局预计显示的数量。底栏隐藏或整组移入「更多」时预计数量为零。调试构建及 `devtools` 构建另外记录当帧的 `toolbar_buttons`、`toolbar_overflow_buttons` 和 `bounds.plugin_overflow`。两组按钮分别属于底栏和已打开的 `+N` 浮层，包含 `plugin_id`、`id`、`action_id` 和裁剪后的 `bounds`。验证交互时点击矩形中心并检查插件响应，几何测量本身无法证明点击生效。可见底栏缺少有效实测矩形或缺少 `ui_size` / `layout_scale` 时，脚本直接报错而不做降级估算。
