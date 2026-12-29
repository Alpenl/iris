# 学习笔记中的 Markdown 与帧图片

> **历史调研。** 保留原始样本与设计取舍。Iris Next 请查[作品边界](FEATURES.md#f26)。

> 本文记录实现前的调研。已交付功能和限制见[学习笔记开发指南](PLUGIN_STUDY.md)。

**讨论稿。** 现有 [Document 和 DockPanel](PLUGIN_PANELS.md) 能编辑 Markdown 原文。建议首版增加宿主本地预览，保留现有草稿、撤销栈与保存回执。用时间链接把文字和视频连起来，图片等附件有了独立存储和授权后再接入。下文的新增接口均未实现。

## 从 Quiet 借鉴什么

核对了 [quiet-md 的源码快照 e1cab92e74](https://github.com/s1dashu/quiet-md/tree/e1cab92e7410571ba18f9d3da1ea49997672211f)，未运行该应用。项目使用 [MIT 许可证](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/LICENSE)。这里仅借鉴设计。若以后引入实现，需核对各依赖许可并保留适用的版权和许可声明。

| 上游实现 | 对 Iris 的启发 |
|---|---|
| [文档核心 fdl_core](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/crates/core/Cargo.toml#L1-L16) 与 [GPUI 编辑界面](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/src/editor/mod.rs#L15-L48) 分开。应用还使用[仓库内的 GPUI 补丁](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/Cargo.toml#L183-L195) | 借鉴文档与显示分离。Iris 继续使用自己的 GPUI、输入法处理和插件权限校验，不整体引入 Quiet 的编辑器或文档库 |
| [读取 Markdown](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/crates/core/src/markdown.rs#L1571-L1591) 时构造文档块，[保存时](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/crates/core/src/markdown.rs#L1652-L1693)需要处理原始行、空行与重新解析后的含义 | 对视频笔记，首版让原文成为唯一可保存的内容，预览单向派生。暂缓所见即所得、跨块编辑与 DocxXML，避免仅切换视图就改写笔记 |
| [文档附件](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/crates/core/src/store/doc_assets.rs#L1-L15)能跟随文档移动，[图片布局](https://github.com/s1dashu/quiet-md/blob/e1cab92e7410571ba18f9d3da1ea49997672211f/src/editor/image.rs#L357-L374)按列宽计算 | 帧图随笔记管理，预览只按面板内容宽度等比缩放。持久引用由宿主解析，插件无需访问磁盘路径 |

## 现有接口能做什么

- 在清单接口 `0.1.4` 中，插件可把 [Document::editor](../crates/iris-plugin-sdk/src/ui/panels.rs) 放进 DockPanel，用普通按钮插入标题或时间文字。开启 `read_state` 后可从 [DockPanelAction](../crates/iris-api/src/v2/wire.rs) 的可选播放快照取位置。插件获得 `control_playback` 后，可发 `FrameStep`、`FrameBackStep` 和 `SeekAbsolute`。快照位置不能作为解码帧的精确时间凭据。
- [多行控件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_field/multiline.rs)按原文执行换行、命中和输入法定位。[协议](../crates/iris-api/src/panel.rs)没有 Markdown 显示模式。把图片写成 Markdown 语法，当前只会看到文字。
- [TakeScreenshot](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ctrl.rs) 触发宿主截图操作，未向插件交付帧图片。[插入命令校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor.rs)要求在用户点击的同一回合使用一次指定编辑器。[控件落地时](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/panels/documents.rs)还会核对修订、选区与输入法状态。异步抓帧完成后直接复用旧插入命令不可行。
- 文档上限 256 KiB，单次增量上限 32 KiB。[插件状态存储](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/storage.rs)单值最多 48 KiB，总计 1 MiB，另受编码预算限制。[随手记](../examples/plugins/notes/src/lib.rs)只保存 24 KiB。长笔记需要明确的文档存储方案，图片不能编码进正文或状态值。

## 建议的最小改动

### 1. 同一份原文的编辑和预览

给 `Widget::Document` 增加可选显示格式，SDK 用 `.markdown()` 声明。默认纯文本，首版只适用于编辑器和只读文档。新增字段按[接口版本规则](PLUGIN_API_0_0_1_MIGRATION.md)升版并严格校验。显示格式放在文档身份之外，避免[会话协调](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/panels.rs)把预览切换判成换文档。宿主持有当前视图，插件刷新控件树不重置视图。

首版支持标题、段落、强调、引用、列表、行内代码和围栏代码块。可评估 [pulldown-cmark 的带偏移解析](https://docs.rs/pulldown-cmark/latest/pulldown_cmark/struct.Parser.html#method.into_offset_iter)，从事件生成 GPUI 原生文本和块，记录来源字节范围。解析和绘制放在宿主 UI，保持 `iris-api` 只依赖 serde。原始 HTML 按文字显示，禁用脚本、自动联网和任意文件读取。未知图片显示替代文字。为嵌套深度、节点数与图片解码设置上限，超限时保留可编辑原文并提示原因。

预览读取本机已确认输入的修订，不把未提交的草稿额外发送给插件，不要求 `ui_text_changes`。组合输入未完成时沿用上次预览。宽面板可并排预览，空间不足时切换编辑和预览。以面板实际宽度和字号判断，保留首个可见块的原文偏移。拖动、拆窗和回停靠沿用会话，代码块仅在块内横向滚动。

### 2. 每条笔记可以回到视频

例如用户在 83.42 秒点击「插入时间」，插件可用现有 `InsertAtSelection` 插入 `[01:23.420](#t=83420)`。建议预览把严格匹配的片段识别为本篇笔记的毫秒位置。只在用户点击时提交类型化跳转，检查当前播放窗口、媒体绑定、授权、可定位性和时长范围。代码块、普通文字和其他链接不触发操作。插件的逐帧和跳转按钮可用原有播放命令。

持久笔记按插件管理的稳定媒体关联保存，不把当前会话的 `media` ID 或含凭据的播放地址写进笔记。文件重开后要重新确认关联，无法匹配时保留可读时间，禁用跳转。跨影片复习需要额外的选片与授权流程。

### 3. 一键插入当前画面

建议提供独立授权的宿主动作，例如 `InsertCurrentFrame(editor, media)`。插件在用户点击时发起，宿主当场锁定正在展示的画面及其实际时间，后台只处理该帧。无法确认画面时提示失败。首版只取视频画面，字幕、弹幕和窗口控件是否合成需另行决定。

1. 宿主记录安装身份、窗口、媒体和播放代次、编辑器会话、文档修订及选区。单次授权限本次插入，不给插件持续读帧或上传图片的权限。
2. 宿主暂存图片，完成时复核目标与输入法状态。目标有效时一次性插入时间链接和 `![板书](attachment:资源ID)`，用户可一次撤销。若已切片、跳转、移动选区或继续输入，终止本次写入并清理临时资源，提示重新插入。
3. 持久附件按安装身份和文档隔离，引用字符串本身不授予读取权。先保证图片可恢复，再确认引用它的正文已保存。保存失败保留草稿可重试。撤销、重做或其他已保存版本仍引用的图片不能提前删除。另设单图、像素、总量和回收配额，导出时经用户同意才生成相对路径与附件目录。

## 验收与待定事项

| 用例 | 预期 |
|---|---|
| 中文组合输入、表情、连续空行、未闭合代码块，反复预览、拆窗及缩窄 | 原文、修订、选区和撤销记录不因视图切换而改变，未提交内容不离开宿主 |
| 代码里包含时间链接、跨媒体点击、权限被撤回、直播不可定位 | 不触发误跳转。合法时间链接只作用于关联播放器 |
| 图片引用来自另一篇笔记，或包含远程地址、文件路径、内嵌 HTML | 无文件读取、网络请求或脚本执行，显示替代文字 |
| 抓帧时继续输入、拖动进度、关窗、切换媒体、存储已满 | 不覆盖后续输入，不留下已确认但没有图片的引用 |
| 插入后撤销重做、保存重开、跨窗口冲突 | 图片与时间对应同一帧，旧版本不能覆盖新版本，失败可恢复 |

建议先确认三个产品选择。第一，原文加预览能否满足首版，还是需直接在排版结果里编辑。第二，笔记保留在插件私有库，还是以用户选定的 Markdown 文件夹为主。第三，默认抓取纯视频画面，还是允许用户选择带字幕画面。语音转写、字幕读取和模型端点授权独立讨论，预览 Markdown 本身不授予这些权限。
