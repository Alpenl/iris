# Windows 资源管理器视频缩略图验收

使用[正式实现](../../../apps/desktop/native/thumbnails/)和随机测试注册，保留日常文件关联。参见[系统视频缩略图](../../../docs/SYSTEM-THUMBNAILS.md)。

在 Windows x64 普通权限 PowerShell 中从仓库根目录运行。需要 x64 Python 3.11+、Visual Studio 2022 C++ x64 构建工具和 Windows SDK。测试样片由 PATH 中带 libx264、libx265、libaom-av1、libvpx-vp9 与 AAC 编码器的 ffmpeg 生成。处理器本身不运行 ffmpeg.exe。

```powershell
$work = Join-Path $env:TEMP ("iris-thumb335-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
python -B scripts/release/fetch-media-sdk.py fetch --target windows-x86_64 --output "$work\sdk.tar.gz"
tar.exe -xzf "$work\sdk.tar.gz" -C $work media-sdk/prefix/include media-sdk/prefix/bin media-sdk/compliance/build-manifest.json
python -B scripts/probes/windows_thumbnail/run.py --sdk "$work\media-sdk" --runtime "$env:LOCALAPPDATA\Programs\Iris" --out "$work\run" --shell
Get-Content "$work\run\results.json"
```

默认使用 SDK 的 DLL，也可按示例指定安装目录。脚本核对每个媒体 DLL 的 SHA-256。两种模式均临时使用随机 CLSID、安装标记和测试后缀。结束后清理注册并复查。系统可能保留测试缩略图缓存。

- 直接调用验证 96、256 像素以及超过 1024 像素（钳制到 1024）输出。加上 `--shell` 共 42 项，额外检查 `IThumbnailCache` 的隔离取帧（含 1024 请求触发的 1280 缓存桶）和缓存回读。
- H.264、HEVC、AV1、VP9、带黑色片头的 4K、DCI 4K（4096×2160）、带 AAC 音轨与尾部 `moov` 的长 GOP / 超长单 GOP 60fps MP4 检查尺寸、上下方向和色块。纯音频、损坏数据、截断 MP4 和播放列表必须返回预期错误。
- 注册测试覆盖默认关闭、组件缺失时事务回滚、已有处理器、全部格式被占用时显式优先使用 Iris 与关闭后恢复、另一安装目录、重复同步、替换 DLL、第三方接管以及非字符串绑定的保留。
