# 独立 WebView 调查

本目录只用于 M0-6d。M3-2m 仍需独立验收，普通播放器不载入这里的代码。先核对 [调查要求](../../../docs/ACCEPTANCE.md#m0-6d) 和 [启用要求](../../../docs/ACCEPTANCE.md#m3-2m)。以下命令从仓库根目录运行。

```sh
python3 -B tests/probes/webview/test_run.py
python3 -B tests/probes/webview/run.py offline
python3 -B tests/probes/webview/run.py missing
python3 -B tests/probes/webview/run.py compile
```

`offline` 用本机 Node 读取合成 GLB，覆盖外部纹理、外部缓冲区、扩展及损坏几何的拒绝。脚本仅理解这一种单网格三角面夹具。页面 CSP 只允许随模型生成的脚本摘要。测试不下载任何依赖。`missing` 在创建子进程前模拟网页环境缺失。`compile` 只编译独立的 macOS Swift 6 试验程序。无可用后端时实窗命令返回非零，记录未覆盖。

以下两条命令会打开独立窗口和转移焦点。请在隔离测试桌面断网运行，单独记录系统版本、硬件、输入法、辅助技术和现场限制。macOS 的风险在于原生窗口与 WebKit 内容进程异步交接键盘和读屏焦点。

```sh
python3 -B tests/probes/webview/run.py native
python3 -B tests/probes/webview/run.py manual
```

- `native` 先让试验程序模拟网页环境缺失，确认原生重试按钮可用。它创建的 WKWebView 使用非持久存储。页面只来自编译进程序的固定资源。拒绝纹理与导航时使用合成协议，即使测试失效也不指向真实网络和本机文件。四次加载检查 WebGL 像素变化、合成方向键、Esc、Tab 和 Shift+Tab 的焦点交接、图像与链接拒绝。第三次用 WebGL 的 `WEBGL_lose_context` 主动触发上下文丢失，须等到浏览器的真实事件、焦点退回及下次打开成功。切页、撤权、上下文丢失和关窗时先收回权限，再从旧页发送真实消息验证拒绝。进程退出且收据完整才报出实测计数。
- `manual` 用于核对真实键盘、读屏和窗口焦点。按“进入模型”，确认画布只有一个可读说明。按方向键和旋转按钮，检查角度、焦点顺序、Tab 和 Shift+Tab 边界、Esc 返回。切页后重复，撤销后确认网页子树消失、焦点回到“重新打开”，再关闭窗口。四分钟内完成。正常关闭只表示进程退出，不表示人工验收通过。
- 独立试验无法证明播放器内合成、原生播放连续性、真实权限入口、WebKit 辅助进程全部退出或屏幕阅读器结果。需在缺网页环境与正常环境分别运行原生本地播放检查，另验 Windows、Linux Wayland 和 X11。按 `webview-resolution` 逐项解决调查阻碍，在此之前不得开放或宣传网页能力。
