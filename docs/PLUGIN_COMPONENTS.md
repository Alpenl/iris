# 工作台工具组件作者指南

> **旧版作者指南。** 文中的工作树版本仅指编写时的检出。Iris Next 请查[插件与控件](PLUGINS.md#next-编写方式与执行环境)。

工作台工具组件最低清单 API 为 `0.1.2`，协议 2，ABI 2，Rust 包 `iris-api` 和 `iris-plugin-sdk` 为当前工作树的 `0.4.0`。发布状态见[接口升级指南](PLUGIN_API_0_0_1_MIGRATION.md)。示例使用仓库内的路径依赖。

要在媒体旁阅读正文、滚动加载条目或输入文字，请使用清单 API `0.1.3` 的 [`content_panel`](PLUGIN_CONTENT.md)。它由用户选择内容来源，操作直达提供者，工具组件的权限保持不变。

## 先决定谁负责什么

| 需要 | 可以使用的接口 | 边界 |
| --- | --- | --- |
| 在影院里留一个工具区 | 工作台里的 `slot` 与用途 `accept` | 工作台决定位置和可用空间。没有匹配包时收起，不能指定执行对象 |
| 放一个播放按钮 | 静态组件的 `toggle_playback` 等已有宿主动作 | 可完全不带 Wasm。用户直接操作宿主，组件取不到播放器原始对象 |
| 展示自己窗口内的计时 | `component_value` 与 `ComponentState` | 宿主只给当前组件呈现它声明的字段。工作台和其他提供者读不到值 |
| 重置或设置 HUD | 同包公开命令与 `ComponentCommand` | 仅限当前挂载的本地命令。不能调用其他包、私有 Widget 动作或任意 RPC |
| 将字幕交给翻译插件 | 原有字幕选择、端点审核和一次性授权 | 工具槽没有数据转交能力。展示权限不包含读取或转授权 |

同一个 `slot_kind` 只说明适合摆在一起。两个插件都叫“计时”、都有毫秒字段或都声明 `reset`，也不能互相代办。工作台不能读取后重新绘制别人的数据。选择、排序、隐藏、启停以及操作来源由宿主管理。

## 工作台作者

将下列节点置于普通布局中。工作台包无需知道统计插件的 ID、命令、字段或资源。

```json
{"kind":"slot","id":"tools","accept":"media.tools"}
```

[Deep Cinema](../examples/plugins/deep-cinema) 在播放器底栏预留此槽。[Skyline](../examples/plugins/skyline) 把它放在视频上方。两个包都用 `entry: null` 且权限列表为空。播放、退出和导航要在没有任何工具的情况下可用。不要把必须显示的控件放进可选槽。

## 功能插件作者

先看 [Watch Stats 清单](../examples/plugins/watch-stats/plugin.json)、[组件视图](../examples/plugins/watch-stats/assets/watch-tools.json) 和 [Wasm 处理逻辑](../examples/plugins/watch-stats/src/lib.rs)。以下是新增声明的最小片段，完整清单还需身份、版本等必填项。

```json
{
  "api_version": "0.1.2",
  "protocol": 2,
  "abi": 2,
  "entry": "plugin.wasm",
  "subscribe_events": ["component_use"],
  "permissions": ["ui_overlay"],
  "commands": [
    {"id":"reset","title":"重置计时"},
    {"id":"toggle_hud","title":"设置 HUD"}
  ],
  "component_slots": [
    {"id":"watch_tools","slot_kind":"media.tools","view":"assets/watch-tools.json","title":"观影统计"}
  ]
}
```

```json
{
  "kind":"flow", "direction":"row", "gap":6,
  "children":[
    {"kind":"component_value","id":"elapsed","field":"watched_ms","format":"duration_ms"},
    {"kind":"button","id":"reset_timer","action":"invoke_component_command","target":"reset","label":{"value":"重置"}},
    {"kind":"component_switch","id":"hud","field":"hud_enabled","target":"toggle_hud","presentation":"overlay","label":{"value":"HUD"}}
  ]
}
```

- 动态组件需要 Wasm 入口、`component_use` 订阅和满足最低版本的清单。只提供静态工具时无需这些声明。读取播放状态、侧栏、徽标、HUD 等能力各自按需声明和审核。只做重置可以省去开关和 `ui_overlay`。
- 每包最多 16 份贡献。相同命令的输入类型、相同字段的值类型须全包一致。命令在 `commands` 注册，还要被本贡献的控件实际引用才可执行。普通 `button` 发送 `Trigger`，开关发送 `SetBool { field, expected, desired }`。宿主不会把菜单里所有命令自动暴露给组件。
- 主视图、辅助窗、组件各按各自角色校验。不允许组件嵌套槽、开启辅助窗或拥有播放器视口。动态节点放在组件自身的普通布局内，不放进条目模板、画布或区域回退。静态的 `region` 回退只承载装饰。
- 文字支持本包的 `message_key`。长标题需在窄窗检验。入口旁的来源、状态、授权、更多和退出由宿主绘制。

## 一次使用如何工作

1. 发现、列出候选、打开“更多”不运行工具代码。首次选用先开始显示，不执行重置或打开 HUD。当前窗口按工作台与提供者的安装身份、内容摘要及贡献记住使用同意。窗口关闭、禁用或换包后需重新确认。隐藏、恢复和优先展示按工作台安装与槽位、提供者安装与贡献分别记录。同一安装原地升级保留对应位置的偏好，重装不继承。布局偏好不会授予执行权。
2. 使用 SDK 的 `WindowMap` 分窗保存业务状态。`WindowOpened` 可以接收已有授权范围内的初始信息。收到 `ComponentUse { use_id, change: Begin }` 时才为新使用期初始化业务。同一窗口的多个挂载与原生入口共用这份状态。不要把使用期和 Wasm 实例寿命绑定。
3. 返回 `component::state(use_id, revision, values)`。修订为非零单调递增整数，值是该提供者全包动态贡献所声明字段的完整并集，类型限 `DurationMs(WireU64)` 与 `Bool`。同修订不同值无效，倒序值不覆盖新值。宿主按每份贡献过滤可展示字段。没有字段的纯命令工具可省略快照。
4. 当用户按下按钮，宿主按安装、摘要、工作台实例、挂载及窗口核对归属。Guest 收到当前窗口范围内的 `ComponentCommand { use_id, component_id, command_id, input }`，只处理当前使用期、已声明的命令和输入。不能从这次调用取得媒体地址、标注、剪贴板权限或额外播放控制权。
5. 每次命令在同一次回调里恰好返回一个 `component::applied()`、`component::rejected(reason)` 或 `component::failed(code)`。有字段的成功操作同时交付完整快照。拒绝可说明冲突、预设控制、不可用或未获允许。组件回调只允许结果、快照和已审核的侧栏、状态栏、Overlay 更新。任务、复制、调速、弹窗、提示和其他副作用会被拒绝。普通宿主动作继续走各自的权限和仲裁路径。
6. 回执槽按提供者和窗口串行占用。忙时拒绝重复操作。进入回调前可取消，已开始后结束等待不代表已撤销。30 秒到期前仍未取得执行权可判定取消，进入执行后未确认则显示未知。仅原挂载接收该次提示。其他合法入口只共享已确认的业务状态。每次独立的回执或状态缺失最多触发一次只读 `Refresh`。读回最新快照不能重放原命令或将未知改报成功。读回仍失败则显示不可用并停止自动刷新。手动重试时，若原生入口或其他挂载仍在使用，沿用本期并重新读取。
7. `End` 用于结束当前使用期，不回送展示。窗口销毁、异常和撤权可能来不及送达。新 `Begin` 必须独立建立新状态。临时使用结束后，同片立即重开不能继承原值。旧请求不能转发给重新安装或重启的实例。

## 计时、开关和原生入口

示例累计本窗口实际播放时的单调时钟间隔。1.5 倍速仍按自然秒计时，暂停不计，跳转不计跳过的媒体时长，连续定位也不丢掉两次跳转间实际播放的时间。长间隔单次最多计 5 秒。没有使用者时只更新播放上下文，不累计时间或采集播放节奏。内部用毫秒，按秒呈现，小时不按 24 取模。重置只清当前窗口。一个使用期内换片仍沿用这份累计值。

开关记录目标值。插件按当前值、预设来源和权限判断，已经满足目标时不再反转。手动偏好与预设分开，预设退出恢复手动偏好。HUD 初次开启需提交匹配的非空 `SetOverlay`，关闭需清空。宿主分别观察请求值、槽位是否已接纳和当前视口可见性。槽位有节点并不能证明屏幕像素已绘出。

默认只在实际使用时运行。需要离开工作台后继续计时，可在插件详情选择“在本窗口持续使用”。主动开启的 HUD 或预设可以独立保留，原生入口可关闭 HUD。结束持续使用只释放该理由。最后一个理由消失后清除派生展示，其他窗口和独立供流不受影响。普通安装、闲置侧栏和自动刷新均不构成持续使用理由。预设激活未入队时立即释放为它新建的临时使用期。Hub 或 Actor 队列满时仅等待投递尚未交给 Actor 的预设退出通知。再次选用同一预设可取消这次等待。

最后一个临时入口退出时，普通重置或刷新不会延长本期统计。此时立即重开会创建新的使用期。若用户刚刚明确开启 HUD，宿主等待已经开始执行的开启操作产生结果。在窗口完成接纳判断前，新入口可能收到忙。确认失败或被拒绝时，不根据旧投影推断 HUD 已开启，也不自动重试。

## 键盘和辅助功能

“更多”展开后用 Tab 进入列表。优先显示一个工具或按 Esc 关闭时，焦点回到原来的“更多”入口。用 Enter 或空格可再次打开。提供者名称和贡献 ID 用于区分同名的选择操作。计时字段作为计时器呈现，开关只在拿到已确认的布尔值后提供开关状态。组件作者仍应提供有意义的本地化标签，避免只用图标或颜色表达开关含义。

## 构建与排错

在仓库根目录使用锁定工具链。

```sh
cargo build --locked -p iris --features devtools
cargo build --locked -p iris-plugin-sdk --example validate-manifest
python3 -B scripts/build-example-plugins.py --output target/plugin-v2/examples
python3 -B scripts/iris-plugin.py check target/plugin-v2/examples/example.watch-stats.irisplugin --validator target/debug/examples/validate-manifest --iris-bin target/debug/iris --require-verified
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-components target/plugin-v2/examples --output-report target/components.json
```

Windows 使用对应的 `.exe` 和项目测试环境中的 mpv。分别安装所需归档即可，工作台包不需要重新编译。先查安装诊断的包内文件、路径和错误码，再检查最低版本、实际授予、是否在当前窗口选用以及贡献是否在可见范围内。运行失败时保留播放器和退出入口。诊断与验收边界见[实施记录](plugin-design-review/composition-acceptance.md)。
