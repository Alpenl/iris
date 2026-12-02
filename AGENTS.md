# Iris Agent 开发准则

本文件是所有 AI Agent 在本仓库动手写代码、提 Issue 或做重构前的**必读入口约束**。详细架构、决策与测试基线见：

- 分层边界与模块职责：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 产品定位、单向门与历史否决项：[docs/DECISIONS.md](docs/DECISIONS.md)
- 插件契约与沙箱规范：[docs/PLUGINS.md](docs/PLUGINS.md)
- 测试策略与平台验证记录：[docs/TESTING.md](docs/TESTING.md)

---

## 1. 防过度重构与防过度抽象铁律（动笔前必读）

除非用户明确要求，否则**不要发起独立的“纯架构美化”重构**。重构应严格按 **Just-in-Time（按需触发）** 原则，仅在修复真实缺陷或落地具体功能撞到结构墙时就地小步进行。

1. **单实现不抽象（Rule of Three / 真实第二消费者）**
   - 只有一个具体类型实现时，**禁止抽取 Trait**（历史反例：已拆除的仅由 `WindowShell` 实现的 `TextFieldHost`、`MediaBackend` 假想接口）。
   - 只有一个下游 crate 消费时，**禁止提前上提公共库或拆分新 Crate**（历史反例：`iris-base` 中曾滞留且仅由宿主消费的 `wire`/`ws_tcp`、以及提前拆 crate 提案）。
   - 宁可保留 2 处清晰可读的小重复，也不要为“以后可能复用”提前发明一层脆弱抽象。

2. **重构优先做“减法”，审慎做“加法”**
   - 高价值重构的直观标志是**概念更少、状态同步点更少、净代码行下降**（如拆除 `DirtyRegions` 与 5 个冗余区域包装实体、合并重复端口 `PlaybackSessionPort`）。
   - 凡提议“新增一层 Manager / Coordinator / Adapter / Port Trait 来解耦或为未来扩展预留”的方案，默认按**负资产**审视；没有当前已存在的具体故障或真实复用方，不予引入。

3. **性能与并发优化必须“先测量，后重构”**
   - 在没有 profiler 热点数据、基准回归或真实用户卡顿复现前，一律维持简单直观的同步或单根模型（例如 GPUI 单根重绘；不提前把低频边角路径改写成复杂异步状态机）。

4. **静态门禁只守架构红线，不写审美洁癖**
   - [scripts/check-project.py](scripts/check-project.py) 与各 crate 的 `clippy.toml` 只应拦截**越层依赖、模块循环、安全边界、线程登记、确定性构建**等硬不变量。
   - 不要把过严的行数切分、命名偏好或微观结构洁癖写成硬阻断——否则会倒逼出无意义的碎片文件和透传薄壳。

5. **开重构 Issue / 动手重构前的“三问”准入**
   - **现在坏了什么？**（是否对应真实 Bug、数据安全、安全漏洞或具体功能阻塞，而非“看着不够优雅”？）
   - **能删掉什么概念？**（如果是“加一层”而非“删一层”，必须给出不可替代的理由。）
   - **推迟 3 个月不做会怎样？**（如果 3 个月后修改成本相同，现在就不要动，优先交付用户可感知的功能与修复。）

---

## 2. 不可逾越的架构与安全红线

- **严格单向依赖**：`iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`；`iris-updater` 不得依赖 `iris-core`；`iris-api` 常规依赖仅限 `serde`；`iris-app` 全目标传递依赖零 `gpui`。严禁通过 `#[allow(clippy::disallowed_*)]` 绕过 `clippy.toml` 边界。
- **受管线程与取消传播**：全仓生产代码禁止直接调用 `std::thread::spawn` 或未登记的 `std::thread::Builder`，必须经 `iris_base::rt::{spawn_thread, spawn_thread_named}` 按 `ThreadRole` 登记并在 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 同步记录。
- **外部输入零注入 & 统一脱敏**：任何外源输入、URL 与插件消息绝不拼接为 mpv 命令字符串；所有运行日志与结构化事件必须走 `iris-core::logging` 的单一脱敏路径。
- **持久化 Fail-Closed 与前向兼容**：配置文件/记录读盘或解析失败时必须阻断后续覆盖写回（保留磁盘原件），严禁静默回退为空默认值并在下次保存时覆盖用户数据；文本/TSV 配置写回时保留未知键或未来扩展列。
- **官方插件确定性同步**：修改 `crates/iris-api`、`crates/iris-plugin-sdk`、`crates/iris-plugin-guides` 或 `crates/iris-plugin-webdav` 时，必须同步运行 `scripts/build-official-plugins.py` 校验或更新 `Resources/Plugins/` 内嵌产物与摘要。
- **实事求是验证**：不在未编译或未实测的平台上宣称“已验证”；若本机环境无法编译 GPUI（`crates/iris`）或链接 `libmpv`，最终验收一律以 GitHub Actions 的 macOS / Windows 全量 CI 为准。

---

## 3. 提交前最小验证清单

```bash
# 1. 仓库边界、依赖图、线程登记与策略门禁
python3 -B scripts/check-project.py

# 2. 格式检查
cargo fmt --all -- --check

# 3. 单元测试与严格 Clippy（全平台环境直接跑 --workspace）
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings

# 4. 涉及插件 API / SDK / 官方插件源码时，校验官方 Wasm 包一致性
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
```
