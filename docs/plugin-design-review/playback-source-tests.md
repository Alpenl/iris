# #353 来源分页、封面与离线示例验证

本次定向验证环境为 macOS 27.3、arm64、Rust 1.100.0。控制器测试通过真实 Wasm 消息、来源授权和本地回环 HTTP 服务发出请求，播放器使用 `FakePlayer` 模拟 `Loaded`。网络图片解码与实际 Wasm 示例包分别验证。没有访问音乐服务，也没有把回环夹具当作真实音频设备或界面验收。

## T07 有限来源跨页播放

[控制器用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs) 和 [宿主请求表用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/requests/tests.rs) 覆盖以下场景。

| 场景 | 本次观察到的结果 |
| --- | --- |
| 目录身份和播放身份 | 两页合并时跳过文件夹与不可用行。同一目录行跨页重发只保留一次，两个不同目录行可以共用媒体 A。选中第二个 A 后，`A₁ → B → A₂` 的当前位置为下标 2。对同一行更改目标会在去重前失败。 |
| 超过一条消息 | 3 页各含 32 项，每条完整回复小于 64 KiB，合计超过 64 KiB。仅浏览第一页即可选最后一行，收集期间没有预解析其余媒体。首次打开只调用一次 `open_scoped`。确认加载后有 96 项，从下标 31 切至 32 能加载下一页的目标。 |
| 替换时机 | 发起后关闭原目录页仍能完成。收到打开回执时保留原结构修订，确认加载后才一并转入条目、出现位置、来源快照和摘要租约。释放原始页后摘要仍计入提供者额度，释放摘要后账本归零。 |
| 取消与失败 | 重选、主动取消、单页超时、禁用提供者、目标变化、重复游标、混合修订、末页错误和连续三页无新增可播放项均有测试。失败不会把已收集的前半段写成新列表。 |
| 来源列表与显式队列 | 显式队列按 URI 去重并核对预期修订。保存文件不含创作者、封面、目录出现键或授权句柄。 |

[实现上限](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits/playback_group.rs) 为每窗同时收集一组、每组同时请求一页、单页 30 秒、整组 60 秒、最多 256 页。沿用宿主每视图 10,000 个唯一目录行限制。跨页来源需要同一非空 `revision`。摘要另有 16 MiB 预算，额度不足时整组失败。测试覆盖摘要超限与单页超时，未逐一耗尽 256 页或实等 60 秒。

[SDK 分批用例](../../crates/iris-plugin-sdk/src/source.rs) 按完整的单命令回复计算大小，包含请求 ID、JSON 包装和转义后的游标。479 项入队样本覆盖单批 200 项限制、长标题触发按字节切分、下一项插入顺序和单项超限。每批分别回复，多批追加不提供队列原子替换。

## T08 封面与授权边界

| 场景 | 本次观察到的结果 |
| --- | --- |
| 延迟及缺省 | 阻塞 A 的解码回调，切到无封面的 B。B 采用自己的标题并返回空图片。回到 A 并更新封面修订后放行旧回调，迟到结果被丢弃，新请求才能填入缓存。 |
| 多个可见位置 | 同一窗口内，当前媒体、对应来源行和显式队列行在资源修订一致时共用缓存键。重复发起被拒绝，清理目录缩略图不影响播放封面。关闭最后一个可见位置后图片引用失效并释放至少 128 KiB 的图像租约。 |
| 双窗、换账号和撤权 | 同一安装下的两个宿主窗口使用不同缓存键，不能把另一窗口的请求转投本窗。关闭第二窗不影响第一窗。通过资源修订模拟账号变化，旧完成无效。重新确认同一个私有来源后，旧授权句柄立即失效。卸载并重装同一包也不能复用旧结果。 |
| 隐私与诊断 | 切换隐私代次不能命中旧图。私有媒体快照不含 URI 和标题。带测试令牌与账号请求头的封面请求不会把这些值、修订或授权字段写入缓存键、通用快照或插件诊断。另有私有 URL 解析测试。 |
| 图片预算 | [平台解码用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/platform/mod.rs) 检查不支持的格式、损坏、超大输入、EXIF 方向和像素预约被拒绝。320 × 180 的样图在解码前申请 230,400 字节。压缩输入上限 4 MiB，单边上限 4096，解码上限 64 MiB，输出限制在 160 × 160 内。 |

[封面请求与缓存](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/thumbnails.rs) 复用 [宿主下载和内存账本](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/overlay_rt.rs)。控制器测试以可控回调代替图像解码，单独的平台测试使用实际图像。尚未人工核对主窗和辅助窗的占位图外观、真实换账号界面或 Windows 上的窗口交互。

## 离线示例与同步文本

[virtual-audio](../../examples/plugins/virtual-audio/src/lib.rs) 使用现有 3 秒 PCM 测试夹具。第一页为三个独立条目，第二页的复习行指向首项。改变频率或增益后，旧游标失效。单项默认起点依次为从头、续播、从第 1 秒开始。提供原始增益和降低增益两个版本。插件没有网络权限，适合检查无远程封面时的显示。

[实际示例包联调](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/plugin_v2_examples.rs) 安装打包后的 Wasm，经宿主翻页并解析复习行。通过隔离的 `RandomAccess` 读取 48,044 字节 WAV，核对实际返回的 `quiet` 版本和起点。只有匹配请求收到 `StreamStatus` 后的首次 `MediaOpened` 才提交双语同步文本。宿主在 1.6 秒定位到第二段，段首为 1.5 秒，切换媒体后不再读取旧轨道。

### 补充回归

- 原生目录、工作台和 Wasm 的入队操作携带同一类已计费的来源摘要。测试重复别名、不可用项、替换确认、跨窗口读取、重新授权与禁用，验证稳定目标可持久化，版本、封面请求和摘要授权只随窗口保留。
- 在真实包测试中，发出 `MediaOpened` 后、接收插件回复前立即推进定位代次。修复前同步文本等待超时，修复后可正常读到两段文本。媒体打开通知和整轨提交在同媒体、同上下文内跨定位有效，时点事件仍要求精确代次。新媒体和新上下文都会使旧操作失效。

## 本地复跑

在仓库根目录执行。示例构建需要已安装 `wasm32-unknown-unknown`，`--offline` 需要本机已有依赖缓存。下面的顺序对应本次结果，分别通过 5、7、23、2、5 和 1 项测试。最后一项仅统计显式运行的忽略测试。四个包的定向严格 Clippy 也通过。

```bash
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3
cargo test --locked --offline -p iris-plugin-sdk --lib source::tests
cargo test --locked --offline -p iris-plugin-host --lib -- requests::tests redacts_secrets_strips_controls snapshot_from_input_enforces
cargo test --locked --offline -p iris-app --lib -- tests::playback_group thumbnails catalog_visits url_resolver_validates_inputs_ambiguity_and_enforces_private_identity
cargo test --locked -p iris --bin iris -- network_thumbnail
cargo test --locked -p iris-example-virtual-audio --lib
python3 -B scripts/build-example-plugins.py --output target/fixture-audio
IRIS_V2_EXAMPLES="$PWD"/target/fixture-audio cargo test --locked --offline -p iris-plugin-host --test plugin_v2_examples -- --ignored
cargo clippy --locked --offline --no-deps -p iris-plugin-sdk -p iris-example-virtual-audio -p iris-plugin-host -p iris-app --all-targets -- -D warnings
```
