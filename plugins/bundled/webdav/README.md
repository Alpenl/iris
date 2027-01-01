# WebDAV 只读来源适配包

这是 Iris Next 的候选来源脚本，使用协议 2、ABI 2 和接口 0.0.10。只有明确提供 `browse` 来源能力的候选宿主和作者工具能运行这份契约。冻结的 WebDAV 0.0.13 原包、已发布的旧宿主和单文件脚本入口均不支持该契约。0.0.14 候选不会覆盖原包，也不会导入旧凭据、旧授权或保存的登录。旧连接、收藏找回、物理 NAS 与三端实窗需分别验收。

## 作者接入

将随附归档中的 `plugin.js` 与 `plugin.json` 复制到空目录 `my-source`。作者须将清单中的 `id` 换成自己命名空间内的标识，例如 `demo.directory`，同时填写自己的作者、名称和说明。`iris.*` 是受保护的官方命名空间。保留 `source_provider.add_command_id` 与 `commands` 中同一命令的对应关系。按需改为自己的命令标识和标题。

```sh
iris-cli check my-source
iris-cli pack --out candidate my-source
iris-cli check --sha256 "$REVIEWED_SHA256" candidate/demo.directory-v0.0.14.irisplugin
```

最后一步的摘要取自独立核对的发布材料。这些命令做离线静态检查，不会连接网盘。需要联网能力的来源不能在终端脚本预览中运行。普通构建只接受通过来源、版本、摘要和发行审批核验的安装。候选文件和摘要本身没有安装或运行授权。安装时核对插件中心列出的身份、来源和权限，再显式确认。受信审批缺失时停止，不能将开发演练当作发行签批。

通过命令面板搜索“浏览来源”，选择已核验的来源插件，在当前窗口启用。输入地址后核对目标、账号和只读范围，再确认访问。公共地址只允许 HTTPS，明确确认的局域网 IP 和端口可以用 HTTP。认证仅在声明 `secrets` 后提供，支持 Basic、Digest 或自动选择。不会转发重定向，连接网盘不会启用云同步。

## 脚本契约

清单声明 `media_source` 和 `net_http`，可选 `secrets`。脚本导出同步函数 `browse(request)`，仅交换 JSON 数据。宿主管理地址、凭据、网络、资源版本与可撤销读取器，脚本不会收到这些对象。每次授权或列表操作可启动新的脚本实例，不能依赖跨调用的可变状态。

1. `{"phase":"request"}` 要求返回 `{"method":"PROPFIND","depth":1,"properties":["resourcetype","getcontentlength","getetag","displayname"]}`。最后一项可省略。不能增加网址、请求头、正文、其他属性或任意方法。
2. `{"phase":"entries","entries":[{"id":0,"collection":false},{"id":1,"collection":true}]}` 要求返回当前页全部序号的排列，例如 `{"entries":[1,0]}`。一页至多 128 项，序号跨页递增。空目录也调用一次并返回空数组。重复、越页、缺项或额外字段会使整次列举失败。

本例在页内将目录排在文件之前，不按文件名、扩展名或查看器筛选。打开文件、关联依赖、保存和播放各有独立确认。切换账号、断开或撤权后，原窗口不能继续使用旧结果。浏览授权最长 30 分钟，并受发行信任期限约束。
