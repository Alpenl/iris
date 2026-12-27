# Iris Agent 开发准则

本文件是所有 AI Agent 在本仓库动手写代码、提 Issue 或做重构前的**必读入口约束**。详细架构、决策与测试基线见：

- 分层边界与模块职责：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [界面控件开发规范与隔离预览](docs/UI-CONTROLS.md)
- 产品定位、单向门与历史否决项：[docs/DECISIONS.md](docs/DECISIONS.md)
- 插件契约与沙箱规范：[docs/PLUGINS.md](docs/PLUGINS.md)
- 测试策略与平台验证记录：[docs/TESTING.md](docs/TESTING.md)

---

## 版本上限

未经用户主动明确要求，本体、插件接口、SDK、官方和社区插件、示例及新项目模板均只使用 `0.0.x`，禁止升至 `0.1.0` 或以上。只递增第三段，发版、破坏性变更或工具建议均不构成例外。保留已发布版本的历史标识、恢复摘要和外部依赖版本。不要用普通 SemVer 大小判断跨编号系列的接口能力。

## 0. 零补丁堆叠与零历史兼容铁律（动笔前必读）

本仓库处于 `0.0.x` 快速演进期，本节与第 1 节「防过度重构」构成对称双红线：**完全禁止补丁式修补与历史兼容写法**。遇到架构、数据模型或协议不匹配时，直接治本重做单一干净模型，同步删净旧路径、旧开关、旧脚本、旧测试与旧文档；绝不在旧模型外围叠加特例分支或保留双轨过渡代码。

1. **严禁补丁式修复与特例堆叠**
   - 禁止通过局部特判、重复状态、文案/报错字符串嗅探，或“绕开现行模型再叠一层兜底”的方式修补缺陷（历史反例：v0.0.39 之前围绕无边框极简模式与 `ChromeStyle` 堆叠的多层特例、宿主 UI 硬编码特定插件表单逻辑）。
   - 修复真实缺陷或落地功能撞到结构墙时，必须直接治本并收口为单一事实来源，不得以“改动小”“先绕过”为由打补丁。

2. **严禁历史兼容垫片与双轨过渡**
   - **淘汰即删除**：禁止为旧版本、旧配置键、旧目录/文件名布局、旧协议字段、旧命令别名或旧脚本/测试格式保留兼容分支、静默迁移代码、advisory 死字段、宽容未知键回退、双轨壳层或过渡白名单（如 `legacy/` 迁移、`RETIRED_KEYS`、旧版 CLI/JSON 回退键、已废止客户端特例门禁）。
   - 全仓只维护**唯一现行事实来源**：淘汰一个概念、键或字段时，必须在同一变更中彻底清除核心库、插件、UI、脚本、CI、测试与文档里的全部残留。

3. **严守三类非兼容边界（既不误删，也不许夹带私货）**
   - **持久化数据保护**。解析失败时阻断覆盖并保留磁盘原件。文本配置的未知键和 TSV 尾部扩展列仅随原记录带回，不参与当前版本的业务判断，也不触发历史格式迁移。
   - **外部已发布不可变契约 → 升版切断 / 显式护栏，不做内部垫片**：`crates.io` 已发布 SDK 清理旧协议时直接升版本切断；存量客户端在线自动更新契约受升级门禁保护（见第 2 节）。
   - **客观环境与安全适配 ≠ 历史兼容**：针对 macOS/Windows 平台差异、GPUI/libmpv 上游限制、代码签名/公证或 CI 工具链约束的最小定向适配，必须注明具体根因与作用域，既不得误删，也严禁借此在其他子系统夹带历史兼容代码。

---

## 1. 防过度重构与防过度抽象铁律（动笔前必读）

除非用户明确要求，否则**不要发起独立的“纯架构美化”重构**。重构应严格按 **Just-in-Time（按需触发）** 原则，仅在修复真实缺陷或落地具体功能撞到结构墙时就地进行；**撞墙时必须遵守第 0 节治本统一模型，绝不得以“避免重构”为由打补丁或保留兼容垫片**。

1. **不为假想的未来抽象（Rule of Three / 真实第二消费者）**
   - **禁止为假想的未来扩展新增 Trait**（历史反例：已拆除的仅由 `WindowShell` 实现的 `TextFieldHost`、`MediaBackend` 假想接口）。
   - 服务于当前能力边界或测试替身的接口按实际成本审查，不因只有一个生产实现就机械拆除。现存正例：`PlaybackView` 只向 UI 开放非阻塞的缓存读取；`SessionPort` 让无头单测用内存替身代替 mpv；`HostCallbacks` 让 Wasm 导入层不依赖 actor 内部。
   - 只有一个下游 crate 消费时，**禁止提前上提公共库或拆分新 Crate**（历史反例：`iris-base` 中曾滞留且仅由宿主消费的 `wire`/`ws_tcp`、以及提前拆 crate 提案）。
   - 宁可保留 2 处清晰可读的小重复，也不要为“以后可能复用”提前发明一层脆弱抽象。

2. **重构优先做“减法”，审慎做“加法”**
   - 高价值重构的直观标志是**概念更少、状态同步点更少、净代码行下降**（如拆除 `DirtyRegions` 与 5 个冗余区域包装实体、合并重复端口 `PlaybackSessionPort`）。
   - 凡提议“新增一层 Manager / Coordinator / Adapter / Port Trait 来解耦或为未来扩展预留”的方案，默认按**负资产**审视；没有当前已存在的具体故障或真实复用方，不予引入。

3. **性能与并发优化必须“先测量，后重构”**
   - 在没有 profiler 热点数据、基准回归或真实用户卡顿复现前，一律维持简单直观的同步或单根模型（例如 GPUI 单根重绘；不提前把低频边角路径改写成复杂异步状态机）。

4. **静态门禁只守架构红线，不写审美洁癖**
   - [scripts/check-project.py](scripts/check-project.py) 与各 crate 的 `clippy.toml` 只应拦截**越层依赖、模块循环、安全边界、线程登记、确定性构建**等硬不变量。
   - crate 间分层是硬红线（见第 2 节）。crate 内顶层模块默认零环；确有理由的局部环，可以在评审后登记到 `KNOWN_MODULE_CYCLE_EDGES` 并写明原因。登记的是该强连通分量内的全部环边，不止一条，并要同步改 `scripts/test_package.py` 里对应的零环断言。不得自动登记，也不得为了过门禁而新造单实现接口。
   - 不要把过严的行数切分、命名偏好或微观结构洁癖写成硬阻断——否则会倒逼出无意义的碎片文件和透传薄壳。

5. **每个改动先答两问；独立结构提案再过“三问”**
   - 开工前：**哪个用户问题或具体风险要求现在改？**
   - 完成前：**哪个证据证明该流程现在可用？**（测试、实机记录或 CI 链接；没验证的部分写明未验证。）
   - 普通 bug 修复说明问题、改法和验证即可。开重构 Issue 或动手做独立结构调整前，还要过“三问”：
     - **现在坏了什么？**（是否对应真实 Bug、数据安全、安全漏洞或具体功能阻塞，而非“看着不够优雅”？）
     - **能删掉什么概念？**（如果是“加一层”而非“删一层”，必须给出不可替代的理由。）
     - **推迟 3 个月不做会怎样？**（如果 3 个月后修改成本相同，现在就不要动，优先交付用户可感知的功能与修复。）

6. **先验收再叠加，按条件关闭**
   - 某个用户流程有高风险改动还没验收时，先验收，再继续往这个流程上叠加改动。
   - 跟踪 Issue 只按它自己写明的关闭条件关闭；要改条件，先在 Issue 里写明，并同步相关文档。
   - AI 评审以正确性、安全和数据完整性为主。结构类意见要写出具体的故障机制才开 Issue；没有当前影响的审美建议不归档。

---

## 2. 不可逾越的架构与安全红线

- **严格单向依赖**：`iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`；`iris-updater` 不得依赖 `iris-core`；`iris-api` 常规依赖仅限 `serde`；`iris-app` 全目标传递依赖零 `gpui`。严禁通过 `#[allow(clippy::disallowed_*)]` 绕过 `clippy.toml` 边界。
- **受管线程与取消传播**：全仓生产代码禁止直接调用 `std::thread::spawn` 或未登记的 `std::thread::Builder`，必须经 `iris_base::rt::{spawn_thread, spawn_thread_named}` 按 `ThreadRole` 登记并在 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 同步记录。
- **外部输入零注入 & 统一脱敏**：任何外源输入、URL 与插件消息绝不拼接为 mpv 命令字符串；所有运行日志与结构化事件必须走 `iris-core::logging` 的单一脱敏路径。
- **持久化 Fail-Closed 与前向兼容**。配置文件或记录读盘、解析失败时必须阻断后续覆盖写回，保留磁盘原件。文本配置与 TSV 写回时保留未知键和未来扩展列，无法安全保留时拒绝写入。
- **官方插件确定性同步**：修改 `crates/iris-api`、`crates/iris-plugin-sdk`、`crates/iris-plugin-guides` 或 `crates/iris-plugin-webdav` 时，必须同步运行 `scripts/build-official-plugins.py` 校验或更新 `Resources/Plugins/` 内嵌产物与摘要。
- **已发布 SDK 不可覆盖，破坏性变更升版切断**：`iris-api`、`iris-plugin-sdk` 已发布到 crates.io（见 [docs/DECISIONS.md](docs/DECISIONS.md) 4.17），已发布的版本不可覆盖。清理旧协议或改动会进入发布包的内容时，同一 PR 里直接给对应 crate 升版本（在 `0.0.x` 范围内使用新的未发布补丁版本）并同步重建 `Resources/Plugins/` 与示例清单；**严禁**为了兼容旧版 SDK 在源码中保留死字段、开放未知键或过渡垫片。
- **在线更新契约与客观环境适配边界**：存量客户端自动更新契约（`latest.json`、`latest.json.sig`、`IRIS-DELTA v1`）受 [scripts/release/verify_upgrade.py](scripts/release/verify_upgrade.py) 门禁保护，变更须显式设计切换方案而不得静默破坏；针对 macOS/Windows 平台差异、GPUI/libmpv 上游限制、签名/公证与 CI 工具链的最小定向适配（须写明具体根因与作用域）属于客观环境/安全边界，不属于历史兼容——两者均不得误删，也不得借此在其他子系统夹带兼容代码。
- **实事求是验证**：不在未编译或未实测的平台上宣称“已验证”；若本机环境无法编译 GPUI（`crates/iris`）或链接 `libmpv`，最终验收一律以 GitHub Actions 的 macOS / Windows 全量 CI 为准。

---

## 3. 提交前最小验证清单

```bash
# 1. 仓库边界、依赖图、线程登记与策略门禁
python3 -B scripts/check-project.py

# 2. 格式检查
cargo fmt --all -- --check

# 3. 单元测试与严格 Clippy（全平台环境直接跑 --workspace）
# Windows 直接运行 `cargo test` 需将 `target/deps/mpv`（或 `MPV_LIB_DIR`）前置加入 `PATH`，
# 否则链接 `libmpv` 的测试可执行文件会报 `0xc0000135` (`STATUS_DLL_NOT_FOUND`)；
# 也可直接运行 `python -B scripts/dev.py check` 或 `python -B scripts/dev.py test ...` 自动注入 `PATH`。
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings

# 4. 涉及插件 API / SDK / 官方插件源码时，校验官方 Wasm 包一致性
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
```

---

## 4. 批量合并 PR 与发版协作准则

1. **不私自打碎已绿 PR**：Review 已在 CI 全绿的 PR 时，先向用户汇报高优先级缺陷并确认处理策略（直接合并 / 汇总到最后一个 PR 统一修复 / 单独开 follow-up PR），不要逐个强推覆盖已绿提交导致串行重跑多轮 CI。
2. **批量合并只在最终整合树上验一次**：连续合入多个 PR 时，不在每个中间 rebase 节点反复跑全套本地测试、`clippy` 或 Wasm 重建；只在最终整合好的代码树上集中跑一次验证。
3. **合并后立即发版走单次 `main` Checks 闭环**：用户要求“合并后直接发下个版本”时，将版本号 bump 与 `CHANGELOG.md` 直接跟在合并之后提交到 `main`（不再额外开版本 bump PR 跑重复的 `pull_request` CI），只等待最终发版 commit 的一次受信任 `push` `Checks` 全绿后即打 tag 触发发布构建。
4. **失败只重跑失败项**：`main` 的 push `Checks` 失败时，在该次运行上选择 “Re-run failed jobs”，不要用 `workflow_dispatch` 重跑整套；门禁读取同一次运行最新 attempt 的 jobs，要求必需 job 均属于该 attempt 且成功。
5. **Tag 选择已绿提交**：tag 不必打在 prepare 提交上；任何已在 `main` 上、`Cargo.toml` 版本正确且 push `Checks` 全绿的后续提交都可以。
6. **发版期间暂停合并**：暂停合并其他 PR，避免 `main` 前移导致 `Checks` 被取消重跑。
7. **媒体配方与预编译包同步**：改动 `build-media.py` 或 `sources.lock.json` 的 PR，必须从该分支通过 `media-sdk-release.yml` 的 `workflow_dispatch` 构建预编译包，再用 `fetch-media-sdk.py write-lock` 在同一 PR 刷新 lock；PR 离线校验会拒绝过期 lock。
8. **每次本体或接口发版都验收社区包**。按[兼容矩阵](docs/PLUGIN_API_0_0_1_MIGRATION.md)检查最低宿主、候选宿主和已安装插件的原地升级。普通本体升级保持接口版本，新增可选操作须检查版本和已授权能力。发版前用 `scripts/release/community_plugins.py` 驱动候选宿主验证线上目录全部真实包。发现不兼容时先完成 SDK、官方包、社区包与主题、模板、目录和文档的协同交付，禁止删条目或跳过失败包放行。

---

## 5. Issue、标签与提交约定

1. **用模板开 issue**：用户反馈走 `.github/ISSUE_TEMPLATE/` 的问题反馈 / 功能建议表单；重构、设计调整和多步骤功能用“规划 / 跟踪”表单，必须写关闭条件。用 `gh` 等 API 开 issue 时同样按对应表单的小节写。
2. **模块看标签，不看标题前缀**：用 `area:*` 标记模块（`player`、`ui`、`plugin`、`core`、`updater`）；只在部分平台复现的问题加 `platform:macos` / `platform:windows`。标题不再加 `[UI/侧栏]`、`[重构]` 这类前缀，类型交给 `bug` / `enhancement` / `refactor` / `tracking` 标签。
3. **关闭时说明版本**：PR 用 `Fixes #N` 关联。用户报的 bug 或建议在修复发版后，回复一句“vX.Y.Z 已修复/已加入”，请对方验证；不修的用“Close as not planned”并写原因。
4. **插件需求转社区仓库**：确定由插件实现的需求，在 `iris-plugins` 组织新建社区插件仓库，写明 `README.md` 并关联主仓与原 Issue，在原 Issue `@` 提交者回复仓库链接后关闭。
5. **争议或长期规划需求转 Discussions**：有争议或决定长期延后讨论的需求（如 Linux 版本支持），在 `https://github.com/Alpenl/iris/discussions` 开设关联讨论帖并写明原 Issue 链接，在原 Issue 评论讨论帖链接后关闭。
6. **提交与 PR 标题**：Conventional Commits，`类型(范围): 说明`，范围用 crate 或模块名（`player`、`ui`、`plugin-host`、`sidebar` 等），中文或英文都行。PR 按 `.github/pull_request_template.md` 填写验证证据，未验证的平台写明。
