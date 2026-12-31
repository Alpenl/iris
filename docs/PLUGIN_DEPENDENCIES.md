# 可选插件依赖（Iris v0.0.62）

> **旧版作者指南。** 保留旧依赖与文本交付接口。Iris Next 请查[服务协作](PLUGINS.md#按功能声明依赖)。

声明最低需要清单接口 0.1.7。宿主查询与文本交付使用接口 0.1.8，配套 Rust 包为 0.8.0。社区目录示例使用格式 2。线上目录须在支持新格式的宿主发布并完成社区包验证后再切换。

## 清单

发送方可以在 plugin.json 写入以下片段。仓库名仅用于说明格式。

```json
{
  "api_version": "0.1.8",
  "dependencies": [{
    "id": "vendor.notes",
    "github_spec": "vendor/notes",
    "min_version": "0.2.0",
    "feature": "记到笔记",
    "feature_en": "Save to notes",
    "contract": {"id": "notes.append", "version": 1}
  }]
}
```

接收方在自己的清单中声明 `"delivery_contracts": [{"id":"notes.append","version":1}]`。纯组件依赖可省略 contract。接口类型通过 `iris_plugin_sdk::api::v2::{PluginDependency, DeliveryContract}` 使用。直接构造 Manifest 时两个列表都须初始化。无需配套插件时可以在 JSON 中省略这两个数组。

- 两个列表分别最多 8 项。依赖 ID 不得与自身或其他项重复，比较时忽略 ASCII 大小写。最低版本只接受三个无前导零的非负整数。功能名为非空单行文本，每种语言最多 120 个 UTF-8 字节。
- 社区插件须写明不带标签的 owner/repo。内置的 iris.* 插件省略仓库。约定需给出有效 ID 和 1 到 65535 的版本号。接收方可列出同一约定的不同版本。
- 发现页只展示目录元数据。审核以安装包为准。安装主插件不会自动下载、启用或授权其他插件。CI 按条目比对正式包中的依赖声明，遗漏和多报都会阻止通过。

## 状态与权限

状态来自窗口的插件列表，按未安装、来源不符、包或接口异常、版本过低、已停用、暂停、缺少约定、可用的顺序判定。GitHub 来源忽略大小写，本地包在详情页标明来源。页面查询不唤醒插件，也不向插件暴露安装列表。停用或卸载前，已安装列表和详情页会列出受影响的功能。

主包审核时可取消勾选。主包安装成功后，发起窗口依次处理选中的配套包。已停用的插件可启用，缺少或版本不足的插件按声明的仓库下载。宿主校验来源、标识、版本与接收约定，再单独展示权限审核。配套包自身的依赖默认不选。取消、失败或关窗不会卸载主包。锁定版本的插件需先在详情页解锁。

## 追加到本体通用笔记

[影音纪要](https://github.com/iris-plugins/iris-plugin-minutes)使用宿主保留的目标 `iris.notes`。它使用现有文本交付接口。清单中省略仓库，最低版本指宿主插件接口版本。这个目标由 Iris 提供，无需下载、启用或安装配套包，也没有独立的社区目录条目。

```json
{
  "api_version": "0.1.8",
  "dependencies": [{
    "id": "iris.notes",
    "min_version": "0.1.8",
    "feature": "记到通用笔记",
    "feature_en": "Save to general notes",
    "contract": {"id": "notes.append", "version": 1}
  }]
}
```

在面板点击事件里调用 `ui::deliver_text(request_id, "iris.notes", text)`。每次点击最多交付一次，限 16 KiB 纯文本。每次追加前 Iris 都显示发送方、通用笔记、约定和字节数。宿主只接受 `notes.append` v1，插件看不到笔记正文、文件路径和媒体笔记，也不能指定文件或覆盖原文。

Iris 将文本按缩进代码块追加到用户核对时选定的那份笔记。用户拒绝，或确认前目标已更换时返回 `Rejected`。读盘失败、超出文档容量或目标已有新修订时不写入，原件保留。原子保存成功才返回 `Completed`。结果通过同一个 `DeliveryResult` 返回，插件不得自动重试。

## 插件之间的文本交付

1. 可用 `ui::check_dependency(request_id, id)` 查询清单内的一项声明，异步收到 `HostEvent::DependencyAvailability`。未声明的 ID 始终得到不可用，查询不唤醒对方。
2. 在用户点击事件里返回 `ui::deliver_text(request_id, id, text)`。一次点击只能发送一条，正文为非空 UTF-8 文本，最多 16 KiB，允许换行与制表符。依赖缺失时宿主可提示安装，补装后须再次手动发送。
3. 首次确认显示发送方、接收方、约定和字节数。授权只在当前窗口有效，绑定双方的安装身份、内容摘要、约定及版本。任一端更换后重新确认。每个窗口同时仅允许一笔交付。
4. 接收方在 `HostEvent::ReceiveText` 中核对约定和正文，完成操作后返回 `ui::resolve_delivery(delivery_id, outcome)`。该事件不携带用户点击权限。异步写入必须等待存储回执，读盘失败时保留原件。
5. 发送方按 `HostEvent::DeliveryResult.request_id` 匹配请求。`Completed`、`Rejected`、`Failed` 和 `Unknown` 分别表示已完成、拒绝、失败和结果不确定。送出后 15 秒没有回执则取消等待并报告结果未知，禁止自动重发。

## SDK 跨插件示例

运行 `python3 -B scripts/build-example-plugins.py`。在隔离配置里手动安装 `example.minutes`，取消勾选学习笔记，打开媒体并记录时间点。另行安装 `example.study`，关闭笔记编辑器，点击“记到笔记”，确认后重新打开笔记检查追加结果。学习笔记在存在编辑会话时会拒绝追加，防止覆盖未提交内容。示例仓库名仅供演示声明格式，未在本地测试中验证任何线上仓库或发布包。
