# 第二轮审查复核

2026-12-14 · 对照 [08 审查原文](08-second-review.md)和 Iris `35c1f80ff944` · 另与本地 `origin/main@34172aa14272` 比对

**最重要的两处修正**　保留 [06 §14](06-minimal-contracts.md#14-字幕协作的最小交付)的内容交付限制。GPUI 0.3.0 的收益还包括 macOS 原生视图与定时 SVG，详见[三项实窗验证](09-gpui-macos.md)。本次不改变已登记的发布规则、不开放插件新权限。

独立复核覆盖 08 的十条意见、原探针、数字、引用和本地源码。下文区分已确认的行为、对设计的建议和仍需实测的部分。08 保留审查时的原文，条号均沿用该文。

## 1. 先决定什么内容可以交付

**§3.5 建议不采纳。** 例如，一个插件同时获准连接翻译服务 A 和目录服务 B。即使两者都列在安装界面，用户此次只选择了 A。把字幕明文交给这个插件后，普通网络授权无法判断下一次发送给 B 的请求是否携带了这段字幕。只允许单一主机也不能证明插件不会留存明文。

| 核对点 | 源码证据 | 能得出的结论 |
| --- | --- | --- |
| 关闭 `net_public` | [NetworkDeclaration](../../crates/iris-api/src/v2/manifest.rs) 和 [check_url](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/network/grant.rs) | 关闭的是广泛公网访问。指定主机仍可匹配公网地址和通配子域。还须考虑已确认的来源、TCP 目标及受限制的重定向授权。列举主机不等于指定一次请求的接收方 |
| 缩略图和封面 | [spawn_thumbnail_worker](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/overlay_rt.rs) → [RemoteFactory::fetch_thumbnail](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/stream/remote/document.rs) → [request_normalized 调用处](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/stream/remote.rs) | 通过这条远端图片路径发起的请求使用插件网络授权，含来源和凭据检查。未发现此处绕过授权。不能由此推断所有封面路径只认 `net_hosts` |
| 更新与留存 | [安装身份复用条件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/installation.rs)、[按安装身份存储的状态](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/storage.rs)、[StateRead 和 StateWrite](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/storage/executor.rs) | 批准沿用旧身份的更新可以继续使用旧状态。新增权限需要复核，但不会因此证明旧内容已删除。这里核实的是数据路径，未用真实字幕做外发测试 |

**建议的最小验证**　用合成文本、接收方 A/B 和一次授权，分别测正常交付、重复请求、变更字幕版本、撤权、关窗和更换安装内容。仅正常情形允许 A 收到一次，B 和其余情形的交付次数全部为零。再检查更新后是否可读到正文。只记录代号和计数。限定服务时由宿主持有正文，核准目的地后执行单次传输。无法确保限制时保留原轨与本地操作，关闭该组合。外部服务收到内容后的留存还取决于服务自身，宿主不能替它提供保证。

## 2. 设计方向与现行规则

| 条目 | 复核结果 | 处理建议 |
| --- | --- | --- |
| §3.1 版本和更新 | **部分成立。** [01 专题 08、10](01-product.md)已有演进方向与现行行为的区分，[02 §8.2](02-architecture-review.md)也列明同号要求。“共识”容易被理解为已生效 | 仍按[现行决议 2.15、4.13、4.17](../DECISIONS.md)执行。独立发版与第三方默认仅通知保留为设计目标。切换前按 [06 §17 第 4 项](06-minimal-contracts.md#17-对照原问题清单逐项复核)核实独立交付需求、修复延迟、主动开启、密钥独立保管、遗失和撤销。仓库与密钥由同一方控制时不能视为独立保障 |
| §3.6 工作台命名 | **歧义成立。** 基线 Rust 文件中忽略大小写检索 `workbench`，共 51 个文件、955 个匹配行。现有 API 控件、应用设置、用户所说的界面和未来作品含义不同。未发现必然的 Rust 名称冲突 | 设计文档用 `WorkbenchView` 指代作品。等清单键有真实消费者，再统一确定公开名称及是否需要升版 |
| §3.7 安全启动 | **成立。** `--safe-mode` 仍是候选。核对了[启动分派](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/main.rs)、[窗口和宿主初始化](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager.rs)及[插件宿主生命周期](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/product.rs)。界面失效时仍缺少普通用户能用的入口 | 后续要明确桌面启动方式、单实例转交、宿主首次创建及重建前的判断，验证异常退出后仍能进入原生管理。修饰键和异常退出提示均待选型 |

[SDK 清单](../../crates/iris-plugin-sdk/Cargo.toml)锁定当前 API 依赖值。两个包的版本号恰好相同，清单本身不会动态比较两个版本。执行同号检查的是[插件工具](../../scripts/iris-plugin.py)和[项目检查脚本](../../scripts/check-project.py)。因此 08 提到的三处约束不能都算作独立的同号检查。

## 3. GPUI 能否支撑工作台

| 条目 | 复核结果 | 进入下一阶段的条件 |
| --- | --- | --- |
| §3.2 升级理由 | **“唯一的实质差别是读屏”不成立。** 0.2.2 已能画路径、变换单色 SVG。0.3.0 另提供 macOS NativeView、`Svg::data`、`with_timed_transformation` 和限帧。已在 macOS 看到真实视频、辅助调节回读与 SVG 像素变化 | 现有 0.2.2 路径缺少工作台的原生读屏接入。第一组通过前须有可用接入并分别通过 VoiceOver 和 Windows 讲述人实测。不能把版本号或合成动作当作验收，也未实测默认播放器对读屏完全不可见 |
| §3.4 旋转范围 | **需要区分作品愿景和宿主能力。** [03](03-ui-design.md) §1 是作品设想，§3、17、35 容易读成已经支持。[06](06-minimal-contracts.md) §11 的静止封面仍适合作为基础样例 | 已验证路径进度环和旋转单色 SVG。保留直立文字、静止彩色封面。彩色位图与字形旋转、非矩形裁剪、同变换命中均待验证。定时 SVG 的视觉位置不会带动点击区域 |
| §3.9 按窗外观 | **标题建议合理。** 全局主题同步符合现行设计。[图标加载](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/assets.rs)忽略路径中的版本，旧地址读到新字节确有复现 | 将其视为按窗外观的前置约束。没有用户可见性数据，不能据此判定已有用户故障或断言用户一定看不出来 |
| §3.10 原实验 | **边界成立。** [双窗实验](../../scripts/probes/gpui_workbench.rs)各自持有一个 `Dial`，拖动仍检查半径，进入缺口保留上一值。覆盖固定事件序列和局部状态 | 未验证两个窗口如何共享状态、跨出命中带、越过缺口锁定端点或真实跳转。原实验未锁全部传递依赖且未进 CI。[本轮独立实验](../../scripts/probes/gpui_macos/run.py)有单独锁文件，覆盖范围不同 |

本地发布包中，`gpui` 和 `gpui_platform` 0.3.0 的 `.cargo_vcs_info.json` 均指向 `531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`。本次比较以发布包为准，不把后续主干变更当作 0.3.0 的现有能力。

## 4. 基线、引用与数字

**§3.3 基线差异成立。** 当前分支含[窗口尺寸方案](https://github.com/Alpenl/iris/blob/35c1f80ff9442a1125f4d7657c8439171f0b80ac/docs/WINDOW-GEOMETRY-PROPOSAL.md)，本地对照的 main 不含该文件。08 所列七处引用涉及分支改动，其中三处在对照版本发生漂移。另有三处受 main 自身改动影响，涉及 [preset/runtime.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/preset/runtime.rs)、[workbench/mod.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/mod.rs) 和 [workbench_ops.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/workbench_ops.rs)。跨分支使用前重查链接和窗口行为。此处未查询远端 #265、#267 的实时状态，也未取得 05 首版用于逐字比对。

**§3.8 引用统计可复现。** 以新增索引项之前的 README 和 01–07 为准，352 个相对链接，157 个行号引用，02、03、04、06 各有 57、63、29、8 个，另有 12 个标题锚点。目标文件存在不保证落在正确的语句上。08 的前四处错位成立，其中两处建议落点需要修正。

| 旧引用所在段 | 在本次基线应核对的内容 |
| --- | --- |
| 06 §2 | [Manifest](../../crates/iris-api/src/v2/manifest.rs) 定义在第 50 行，第 43 行是 `HostRule.host` |
| 04 §5 | [MAX_WIDGET_COUNT](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/validation/ui.rs) 在第 9 行，第 8 行是主题图标上限 |
| 04 §3 | [WebDAV 读取](../../crates/iris-plugin-webdav/src/browse.rs)第 304 行限制 16 MiB XML，308 行处理 EOF，316 行解析。2 MiB 目录缓存须看 [Cache::new](../../crates/iris-plugin-webdav/src/browse/page.rs) |
| 02 §6.2 | [flush_shared_idle_github_updates](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/github.rs) 起于第 449 行，448 行仍是注释 |

[ui/mod.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs) 第 1406 行也落在结束括号上。新增引用优先链接文件并写明符号，固定行号需要绑定提交。原文的行号按其历史基线阅读。

**其余复算**　进度环从 135° 起算，80 秒时为 135° + 270° × 80 / 240 = 225°，顶部 120 秒、右侧 200 秒，命中带 82–110，80 秒增加一步到 85 秒。网格为 6 或 3 列，共 36 或 18 个位置。按每项 219 字节，第 9,576 项累计 2,097,144 字节，距 2 MiB 还差 8 字节，第 9,577 项累计 2,097,363 字节并超限。七轮决定共 5 + 6 × 6 = 41 项。08 的十一项分组加总正确，授权和打包检查的“已解决”只表示设计已有回应，实际实现与验收仍需各自留证。

---

[返回专题目录](README.md)　|　[第二轮审查原文](08-second-review.md)　|　[GPUI 专项验证](09-gpui-macos.md)
