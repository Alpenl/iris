# 静态检查、格式化与自动修复

[决定 0004](decisions/0004-extensibility-and-harness.md)适用于宿主、SDK、插件模板和仓库维护工具。基础规则优先用语言自带工具，Iris 专用规则只覆盖通用工具看不到的契约。产品不依赖开发环境，普通配置和单文件脚本无需另装 Node.js。语义、运行性能和实际用户行为仍由测试与复核证明。

## 当前入口与目标

现行门禁通过 Cargo 的全目标、全特性依赖树分别检查 8 个根包（`iris-app`、`iris-media`、`iris-data`、`iris-script`、`iris-plugin-host`、`iris-cli`、`iris-updater`、`iris-pdf-worker`，见 `scripts/check-project.py` 的 `TREE_ARGS`），包括测试与构建依赖。`iris-app` 排除媒体引擎和界面，`iris-media` 可调用 `iris-mpv` 但不得传递引入界面和应用编排，其余适配器包同样严禁传递引入原生界面或越层依赖。桌面实窗探针仅在显式 `devtools` 构建中可用。对照[反例](../scripts/test_next_workspace.py)。

现有检出使用[开发手册](DEVELOPMENT.md#选取检查)中的 Python 与 Cargo。Rust 已有 [rustfmt](../rustfmt.toml)、[Clippy](../Cargo.toml) 与 [Iris 工程检查](../scripts/check-project.py)。文档与任务共用[登记表解析](../scripts/iris_tasks.py)。[工作流检查](AUTOMATION.md)与[作者模板](../scripts/iris-plugin.py)使用各自的验证环境。

现有脚本同时检查 `apps/`、`tools/`、`sdk/`、`contracts/` 与 `plugins/bundled/` 中的 Rust 输入。新增包核对登记和依赖图，同时核对 CI 选测、缓存键及重建路径。在各根目录及其任意层级子目录按 `src/lib.rs` 和 `src/main.rs` 发现模块环检查入口。随附 Rust 插件不能凭 `plugin.json`、同名包或嵌套目录跳过。自定义入口在采用前需补齐扫描和反例。仅旧 WebDAV 原路径保留 `config` 与 `modal` 现有环边上限。消除环时在同次变更中撤销对应例外，迁入 `plugins/bundled/` 时清零。以未登记的包、目录外的生产输入、全跳过的必需套件对照已登记包与实际通过的用例。M0-3a 起核对工作区包名、实际来源与常规、可选、平台、测试和构建依赖。应用层另查所有目标与特性的传递路径。旧视频代码的 Clippy 豁免和 UI 环边清零。保留冻结的扩展名、图标清单及文件摘要，现有引用必须可解析。系统关联与更多控件接入时恢复对应的运行期一致性检查。

播放宿主和运行时通过 `iris_base::rt` 登记线程。独立工具默认禁止直接开线程。首次确需并发时，提交有界并发、取消、退出回收和日志脱敏测试，经审查将 `tools/` 下的确切文件路径加入 `TOOL_THREAD_ENTRIES`。该文件只允许一处直接调用 `std::thread::scope`，其他调用和同目录文件仍受检。当前登记为空。文本检查无法证明线程实际行为，`iris-cli` 不引入 `iris-base`。

作者脚本构建 Wasm 始终传 `--offline --locked`，关闭 rustup 自动安装。由 Cargo 选择有效的本地或工作区锁。缺锁、需改锁、缺缓存或工具链时直接失败。生成的作者工作流在只读作业中显式准备依赖。推送标签或未勾选 `publish_release` 只验证和上传候选。手动勾选发布时先检查选中的是规范 `v0.0.x` 标签，选分支或非法标签立即失败。独立写作业再核对标签、包名和摘要。

[决定 0006](decisions/0006-scope-and-verification.md)保留主仓 Python 入口。下表按职责列出目标动作，维护者通过 [dev.py](DEVELOPMENT.md#m0-起的目标开发流程) 调度适用检查，独立作者使用 Rust 工具 `iris-cli`，经[入口分派](DEVELOPMENT.md#播放器与开发工具同机安装)也可用 `iris`。已实现的子命令以对应工具帮助为准。

| 目标动作 | 负责范围 | CI 与失败语义 |
| --- | --- | --- |
| `fmt`、`fmt --check` | 前者只格式化适用源文件，后者只比对 | CI 只检查。相同输入二次格式化应零差异 |
| `lint` | 代码质量、Iris 规则、适用的类型感知诊断 | 默认只读，按规则给出位置、原因、修复建议 |
| `check` | 汇总格式、Lint、类型、依赖、清单、契约、生成漂移及适用检查 | 输出选择理由、命中数和排除依据。必需工具缺失或影响未知时不得降成成功 |
| `test` | 独立预期、回归、行为、构建产物及适用实机检查 | 零命中、未执行和失败分列 |
| 维护者 `task --verify` 与证据汇总 | 按任务、环境和产物核对证据与前置 | 有效摘要仅供复核，无授权不能签收或发布 |
| 作者 `create`、`dev`、`pack`、`publish` | 脚手架、预览、确定性归档、已验证产物交付 | 校验器与 SDK 配套，检查实际打出的包，正式交付前重新核对授权、版本与摘要 |

## 工具分工

M0 先覆盖 Rust、Python、文档与工作流。M3 随 JS/TS 工程接入项目级检查，作者只需所选模板涉及的工具。接入一个语言或模板时，锁定版本、依赖和配置，检查工具身份及兼容性。不得仅因列入此表就向播放器添加编译依赖。尚无该语言的工程时，不创建空项目维持检查。

| 范围 | 格式 | 质量与类型检查 |
| --- | --- | --- |
| Rust | rustfmt | cargo check、Clippy、Cargo 元数据全目标依赖、Iris 边界与依赖治理 |
| JS、TS、轻量 JSX、TSX 工程 | Prettier | ESLint，TS 工程使用类型感知规则与 `tsc --noEmit`。JSX 输出另查 Iris 控件语义 |
| Python 维护工具 | Ruff format | Ruff check、语法与单测。核心编排仅依赖标准库 |
| JSON | 手写工程文件用 Prettier，规范字节由对应生成器负责 | Schema、能力、资源路径、引用、包与实际最低需求 |
| TOML | 每个工作区统一一种锁定工具，落地时用清单往返样本选定 | 结构、配置约束、工具链与锁文件一致性 |
| Markdown | 限定维护范围，保护锚点、基线表和历史证据 | markdownlint 加仓库链接、任务、场景与证据检查 |
| YAML、GitHub Actions | 保留事件和表达式语义的受控格式化 | 解析 YAML，工作流另跑 actionlint、权限与触发范围检查 |
| Shell | shfmt | ShellCheck，区分脚本所用 shell 和运行平台 |

分工参考 [Prettier 的格式和质量规则说明](https://prettier.io/docs/comparison)、[TypeScript ESLint 类型检查](https://typescript-eslint.io/getting-started/typed-linting/)、[TypeScript noEmit](https://www.typescriptlang.org/tsconfig/noEmit.html) 和 [Ruff](https://docs.astral.sh/ruff/)。每个文件只让一个格式化器写入，禁止用重复风格规则制造互相冲突的诊断。轻量入口由 SDK 提供内置语法和声明检查，工程检查在作者工具或 CI 运行。

## 专用规则

每条规则记录稳定编号、风险与适用版本、位置、期望与实际、最小建议、能失败的输入、应通过的对照、负责的检查层和例外。编辑器、命令行和 CI 共享诊断。下列**已登记现行规则（14 条）**与 `python3 -B scripts/check-project.py --list-rules`（`RULE_CATALOG`）及 [规则自检](../scripts/test_arch_rules.py) 保持一一对应，编号不得冲突重定义：

| 编号 | 执行层 | 现行契约与阻断样本 / 正常对照 |
| --- | --- | --- |
| `IRIS-ARCH-001` | 静态（清单依赖） | 保持单向依赖边界（`iris -> iris-app -> iris-core -> iris-base`）、禁用越层后端/界面 crate 与工作区本地路径锁定；领域包引入 GPUI/SQLite 应失败，纯领域模型通过 |
| `IRIS-ARCH-002` | 静态（全目标依赖树） | 8 个非宿主根包（`TREE_ARGS`）的全目标、全特性传递依赖图零 GPUI/AccessKit/禁用后端；经中间包把原生 UI 或媒体后端带入非宿主目标应失败，正常装配通过 |
| `IRIS-ARCH-003` | 静态（模块环门禁） | 顶层 crate 模块与 `apps/desktop/src/ui/` 子模块零环棘轮；新增模块环或未登记环边应失败，拆出共享类型或由调用方持有反向依赖后通过 |
| `IRIS-ARCH-004` | 静态（锁中毒） | 生产代码禁止对锁使用 `.unwrap()`/`.expect()`（含拆分局部绑定）；直接 unwrap 锁应失败，显式 `.unwrap_or_else(PoisonError::into_inner)` 恢复通过 |
| `IRIS-ARCH-005` | 静态（受管线程） | 生产代码禁止未登记的 OS 线程创建（含 `std::thread` 模块/项别名）；裸 `spawn`/`Builder`/`scope` 应失败，经 `iris_base::rt::{spawn_thread, spawn_thread_named}` 按 `ThreadRole` 登记通过 |
| `IRIS-ARCH-006` | 静态（Clippy 边界） | 守卫 `Cargo.toml` 及各 crate `clippy.toml` 的 `disallowed_methods`/`disallowed_types` 配置，禁止未授权 `#[allow(clippy::disallowed_*)]`；绕过禁用 lint 应失败，移除豁免通过 |
| `IRIS-ARCH-007` | 静态（UI 平台隔离） | 禁止在 `apps/desktop/src/ui/` 散落 `target_os` 条件编译；UI 写 `#[cfg(target_os = ...)]` 应失败，下沉至 `apps/desktop/src/platform/` 暴露平台无关接口通过 |
| `IRIS-ARCH-008` | 静态（devtools 门禁） | `devtools` 探针与调试控制须以 `#[cfg(feature = "devtools")]` 隔离、默认特性关闭且阻止发布构建启用 `debug_assertions`；默认开启或漏门禁应失败，严格隔离通过 |
| `IRIS-ARCH-009` | 静态（线程文档同步） | `crates/iris-base/src/rt/mod.rs` 的 `thread_roles!` 与 [架构文档第 6 节](ARCHITECTURE.md) 1-to-1 同步；漏记、残留或线程名不符应失败，双向同步后通过 |
| `IRIS-ARCH-010` | 静态（校验同源） | `iris-base`、`iris-api` 与 `iris-plugin-sdk` 的 `bounded_json` 深度/校验器及 Unicode Bidi 过滤表保持单一事实来源一致；任一副本漂移应失败，同源一致通过 |
| `IRIS-UI-001` | 行为（控件语义） | 所有交互控件/按钮经 `semantic_control.rs` 暴露有效无障碍标签并通过 `ui_gallery/fault_oracle.rs` 故障探针；缺可访问名称或重复触发应失败，语义完备且装饰元素不抢朗读通过 |
| `IRIS-TYPE-001` | 类型（只读投影） | UI 渲染仅通过只读快照投影（`iris_core::State`/`Session`、`iris_app::OpenRequest`）读取播放状态，不阻塞媒体/mpv、网络或磁盘；渲染同步访问 I/O 应失败，读快照通过 |
| `IRIS-TYPE-002` | 类型（安全文件句柄） | 用户选定文件跨边界须传递 `iris_base::fs_util::selected_file::SelectedFile`（非符号链接常规文件 + `FileStamp` 核验），而非裸路径；裸路径或符号链接越界应失败，句柄传递通过 |
| `IRIS-TYPE-003` | 类型（受限读取租约） | 远端/归档媒体读取须经可随取消与宿主状态切换即时撤销的 `iris_app::resources::ReadHandle`；使用环境网络/文件句柄应失败，受租约约束读取通过 |

下列**扩展/领域审查目标**由对应领域测试、契约夹具与人工复核承担（尚未纳入 `check-project.py --list-rules` 的静态目录；未来落地静态门禁时须与上表编号无冲突并同步登记至 `RULE_CATALOG`）：

| 编号 | 责任层 | 阻断样本与正常对照 |
| --- | --- | --- |
| `IRIS-ARCH-011`（规划） | 扩展场景与人工审查 | 核心按插件包名开特例应失败，按公开能力匹配通过 |
| `IRIS-UI-002`（规划） | 清单和控件引用 | 拼错动作、重复交互 ID 或默认翻译缺失应失败，正确模板通过 |
| `IRIS-MEDIA-001`（规划） | 会话运行时与重放 | 旧代次或旧音轨结果不能改投，同代目标正常生效 |
| `IRIS-PLUGIN-001`（规划） | 声明与运行时 | 未声明或已撤销的操作被拒绝，用户选定的本次只读打开可用 |
| `IRIS-PLUGIN-002`（规划） | 绑定和兼容夹具 | 直接使用高于声明下限的方法应失败，探测后可用的降级实现通过 |
| `IRIS-PLUGIN-003`（规划） | 契约生成与行为测试 | 漏更新绑定或静默改单位应失败，旧包仍可原样运行 |
| `IRIS-PLUGIN-004`（规划） | 依赖与包检查 | 普通扩展引入宿主不提供的运行时或原生库被拒，受限纯 JS 依赖可用 |
| `IRIS-DATA-001`（规划） | 类型边界与卸载回归 | 把用户作品纳入缓存清理应失败，清理临时块后附件仍可导出 |
| `IRIS-TEST-001`（规划） | 证据检查 | 缺证据、零命中或基准失配被拒，完整同版摘要可进入复核 |
| `IRIS-RELEASE-001`（规划） | 验包与独立交付 | 缺校验器、归档改动或标签错配均停止，确认同份字节后才允许交付 |

编译器、可见性或已有 Clippy 能判断的规则不再另写文本策略。现有线程和锁检查增加显式导入别名、同文件简单绑定与遮蔽对照，仍无法证明宏展开、跨函数数据流或实际线程行为。遇到无法静态判断的情况，保留反例并明确交给编译期、运行时或人工复核。定位步长 120 秒可以是合法值，但预期 5 秒的项目仍须以交互样本验证。

本地工程检查在 `IRIS-ARCH-001` 中标明相对清单路径、依赖分组、声明名和真实包名。能从工作区确定正确路径时给出修复建议。遇到 `IRIS-ARCH-002`，按诊断中的离线命令重建全目标依赖树，核对报错行所属的引入链。建议仍须人工判断，禁止自动登记例外。

## 自动修复边界

- 只对可证明等价的修改提供显式 `--fix`。先展示范围，可撤回，修正后重跑原检查与幂等性测试。CI 不写回源码。
- 禁止自动扩大权限、提高最低版本、替换用户体验、改动协议、覆盖金样、改预期或接受新例外。签名输入、历史归档、锁定样本和生成物不能交给通用格式化器重写。生成物由唯一生成器重建并核对差异。
- 例外需有具体范围、原因、责任人、复查时点和移除条件。保留 [AGENTS.md](../AGENTS.md) 已有的禁用规则，不能靠忽略文件隐藏失败。
- 改规则先让原实现暴露错误或误报，再让正反例同时满足预期。工具自身变更和影响不明走完整验证。执行证据见 [M0-3f](ACCEPTANCE.md#m0-3f)、[M0-3g](ACCEPTANCE.md#m0-3g) 与 [M3-1g](ACCEPTANCE.md#m3-1g)。
