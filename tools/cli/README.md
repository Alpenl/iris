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

本入口覆盖无外部依赖的入门模板，格式化使用指定版本的 Deno。完整工程的 Prettier、ESLint 与独立 `tsc` 流程、运行时权限执行、预览、归档验签和发布仍需单独验证。

## 测试

```sh
cargo test --locked -p iris-cli
python3 -B tools/cli/tests/offline.py --cli /opt/bin/iris-cli --deno /opt/bin/deno
```

第一条覆盖解析、创建冲突、版本锁、缺授权及不带外部工具的二进制流程。第二条需要显式选择两个现成的本地程序，在隔离目录检查五种模板、写入前后的字节、类型错误、缺失名称、非授权命令、导入和版本锁错误。
