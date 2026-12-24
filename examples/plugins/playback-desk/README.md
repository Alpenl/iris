# 声页 · Playback Desk

[工作台](assets/desk.json)把同一段播放放进两种布局。专辑页显示封面、创作者、集合、电平、频谱和音频参数。课程页留出原生视频画面，方便边看边读同步文本。两个页面都能打开[只读辅助窗](assets/notes.json)，切页时使用同一份宿主播放状态。

工作台只包含声明式视图、图标和中英文文案。它没有 Wasm 入口、额外权限或内置媒体。播放、拖动、切换版本、队列编辑和封面加载都由宿主执行。

## 在仓库根目录校验和打包

```sh
cargo run --locked --offline -p iris-plugin-sdk --example validate-manifest -- --dir examples/plugins/playback-desk
python3 -B scripts/build-example-plugins.py
```

安装 `example.playback-desk.irisplugin` 和 [`example.virtual-audio.irisplugin`](../virtual-audio)，启用虚拟音频来源后进入声页。也可以直接在正在播放的窗口进入专辑或课程页。显示内容取决于当前媒体，缺少封面、同步文本或音频参数时无需生成占位数据。

## 用离线示例走一遍

1. 在来源页选择虚拟音频，浏览到第二页。第一项和末尾的「复习」共用播放目标 `tone`。选择「复习」，点「从此处播放整组」，打开播放队列，检查当前出现位置是第四项。
2. 在专辑页切换「原始增益」和「半增益」。观察标题和版本，切换到课程页并打开同步文本窗。暂停和拖动时，两个窗口的文本应跟随同一个播放位置。
3. 回到目录，选一项试用「从头播放」和「继续上次进度」。有有效历史进度时可恢复。三秒样本用于核对动作和文本切换，验证持久进度时建议使用自己的长媒体。
4. 从专辑中间开始整组播放，再从目录选另一项点「下一项播放」。在队列页调整顺序或移除插播项。插播结束后应按当前来源模式继续，修改不会写回提供者目录。
5. 单独验证「用完整目录替换队列」。只在目录已加载完毕时操作，已有队列时按提示再次确认。四个来源位置按媒体 URI 去重后得到三个手动队列条目。若目录尚未收齐，原队列应保留。

复用的播放图标来自 [Amber Dial](../amber-dial/assets/play.svg)。本地化文案见 [简体中文](assets/locales/zh-Hans.json) 和 [English](assets/locales/en.json)。
