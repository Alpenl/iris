# Iris Next 主线功能对照表

[产品范围](PRODUCT.md)已确认。F01–F45 是稳定的行为编号，每组在[执行清单](TASKS.md)有首次交付节点，在[验收表](ACCEPTANCE.md)有对应场景。核对基准为 2026-12-29 访问的 [GitHub main 提交 a0453e73](https://github.com/Alpenl/iris/commit/a0453e7320117f7a67bff1612b89a83cf6a1cd97)。优先保证用户能完成原有任务，旧标识用于核对入口，具体绑定允许因焦点、权限和用户选择调整。后续 main 新增或变更的行为在切换前单独补差。

共 45 组行为。逐项列出[动作表](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/keymap/catalog.rs#L165-L467)的 100 个绑定动作和[主设置宏](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/settings/mod.rs#L198-L451)的 98 个字段。两类计数不可相加当作功能总数。动作按归属涵盖 71 个保留、25 个重新实现、4 个由独立扩展承接。所有设置均有去向，设备状态与隐私选择不得因导入或登录自动扩散。另列菜单、系统集成、数据、文档和服务行为。尚未穷尽所有平台手势和隐含入口，M0 需要真机对照。

保留表示继承产品行为，复用代码仍要重新验收。重写表示保留目标并更换实现。移出表示官方扩展接管，原入口提供发现、安装或重新绑定，不静默安装或授权。续用表示继续由来源和插件提供。阶段标注首次验收节点。带“复验”的功能还须合并其余节点的真实结果，完整交付取所有适用场景的交集。桌面首发与独立能力按[任务范围](TASKS.md#开工与签收)分别核对，M5 对拟交付范围在三端复跑。短横线表示该组没有对应的主表项。组号稳定，用于关联执行任务。

## 播放、音轨与画面

| 编号 | 去向 | 阶段 | 体验与交付条件 | 原绑定动作 | 原设置字段 |
| --- | --- | --- | --- | --- | --- |
| F01 | 保留 | M1 | <a id="f01"></a>[M1-1b](TASKS.md#m1-1b) **播放与定位**。小步、大步、逐帧、跳时及拖动预览。旧媒体的回调不能改变新画面。 复验 [M1-2b](TASKS.md#m1-2b)、[M2-1b](TASKS.md#m2-1b)。 | `toggle_pause` `seek_back` `seek_forward` `seek_back_large` `seek_forward_large` `frame_back` `frame_forward` `jump_to_time` | `seek_step` |
| F02 | 保留 | M1 | <a id="f02"></a>[M1-1c](TASKS.md#m1-1c) **倍速与临时加速**。0.25× 至 4×、步长、按住加速、松开恢复与保调。切换窗口不遗留临时速度。 | `speed_down` `speed_up` `reset_speed` `hold_speed_boost` | `speed` `speed_step` `audio_pitch_correction` `hold_right_speed_boost` `hold_speed_boost_rate` |
| F03 | 重写 | M1 | <a id="f03"></a>[M1-1b](TASKS.md#m1-1b) **队列切项与五种播完行为**。暂停、顺序播到尾、列表循环、单项循环、随机。切项失败不多推进。 复验 [M1-2b](TASKS.md#m1-2b)。 | `toggle_loop` `cycle_playback_mode` `open_prev` `open_next` | `on_eof` |
| F04 | 保留 | M1 | <a id="f04"></a>[M1-1c](TASKS.md#m1-1c) **章节与 A-B 循环**。清除循环恢复原策略。章节指向正确会话，不以复用的序号跳到新片。 | `cycle_ab_loop` `clear_ab_loop` `prev_chapter` `next_chapter` | — |
| F05 | 重写 | M2 | <a id="f05"></a>[M2-1e](TASKS.md#m2-1e) **续播、实播足迹与片头片尾**。按目录设跳过规则。仅在续播位置与片头切点之间优先取更靠后的有效位置，主动重看和跨窗冲突按[播放仲裁](ARCHITECTURE.md#系统媒体键与续播位置)处理，拖动、缓冲、暂停不补记足迹，隐私窗口不落盘。 | — | `resume_playback` |
| F06 | 保留 | M2 | <a id="f06"></a>[M2-1e](TASKS.md#m2-1e) **时间标记、章节与导出**。同一时刻的多个标记可独立选择。保留 Markdown 与 FFmetadata 复制，时间链接定位到同一媒体。 | `add_time_marker` `prev_time_marker` `next_time_marker` | — |
| F07 | 重写 | M2 | <a id="f07"></a>[M2-2a](TASKS.md#m2-2a) **进度条与覆盖层**。传统进度、缓冲、预览、精细控制、曲线绘制和已看区间归桌面。没有高能插件时保留布局与偏好，回到可用的普通进度。 | — | `timeline_visibility` `timeline_curve` `dock_precision_controls` `osd_anchor` `fullscreen_clock` |
| F08 | 移出 | M3 | <a id="f08"></a>[M3-2a](TASKS.md#m3-2a) **高能分析 → 高能片段**。采用来源热度、弹幕与点赞或授权响度数据。寻峰、连播、写入笔记按次授权。无数据、直播和无笔记目标时可降级。 | `next_highlight` `play_highlights` `note_highlight` | — |
| F09 | 保留 | M1 | <a id="f09"></a>[M1-1d](TASKS.md#m1-1d) **音量、静音、音轨、延迟及设备**。支持设备切换、增益上限和轨道偏移。移除设备时能重新选输出。 | `volume_up` `volume_down` `toggle_mute` `cycle_audio` `audio_delay_back` `audio_delay_forward` `audio_delay_reset` | `volume` `muted` `audio_device` `volume_boost` |
| F10 | 保留 | M2 | <a id="f10"></a>[M2-2b](TASKS.md#m2-2b) **音频处理**。单声道至 7.1、Dolby/DTS 直通、下混、归一化、LFE、中心与环绕混合、增益及均衡，按真实设备验收。 | — | `audio_channels` `audio_passthrough` `audio_normalize_downmix` `audio_lfe_downmix` `audio_center_mix_db` `audio_surround_mix_db` `audio_gain_db` `audio_eq_preset` |
| F11 | 保留 | M2 | <a id="f11"></a>[M2-2c](TASKS.md#m2-2c) **外挂与双字幕**。同名自动加载、上副下主拖入、轨道互换、逐句定位、延迟、偏好语言、样式、ASS、双轨跟随间距及全屏避让。 | `toggle_subs` `cycle_sub` `sub_seek_prev` `sub_seek_next` `sub_delay_back` `sub_delay_forward` `sub_delay_reset` `load_subtitle` | `sub_visible` `sub_lang` `sub_scale` `sub_pos` `secondary_sub_pos` `secondary_sub_follow_primary` `secondary_sub_gap` `sub_font` `sub_border_size` `sub_shadow_offset` `sub_back_opacity` `sub_ass_override` |
| F12 | 保留 | M2 | <a id="f12"></a>[M2-2c](TASKS.md#m2-2c) **音频卡片和歌词**。封面、标签、LRC、SRT、VTT、内嵌与纯文本，滚动跟随、点句、双轨译文及音频窗口适配。线上取词或翻译交扩展。 | — | `music_fit_window` |
| F13 | 保留 | M1 | <a id="f13"></a>[M1-1e](TASKS.md#m1-1e) **解码、反交错、画面与色彩**。软硬解回退、比例、旋转、双向镜像、亮度、对比度、饱和度与伽马。保留 AVS3 回归、跨屏色彩和设备恢复测试。 | `cycle_aspect` `rotate_cw` `rotate_ccw` `toggle_hflip` `toggle_vflip` | `hwdec` `deinterlace` `video_eq_brightness` `video_eq_contrast` `video_eq_saturation` `video_eq_gamma` |
| F14 | 保留 | M2 | <a id="f14"></a>[M2-2d](TASKS.md#m2-2d) **按物理像素调整窗口**。适应屏幕、0.5×、1×、1.5×、2× 和随画面调整窗口。跨屏时尊重最小尺寸和工作区。 | `video_window_fit` `video_window_half` `video_window_actual` `video_window_one_half` `video_window_double` | `fit_window_to_video` `open_window_size` |
| F15 | 保留 | M2 | <a id="f15"></a>[M2-2e](TASKS.md#m2-2e) **截图与媒体信息**。格式、目录、是否含字幕、复制截图、详情复制和文本导出、统计浮层。隐私限制不因换入口失效。 | `take_screenshot` `toggle_info` `toggle_stats_hud` | `screenshot_subs` `screenshot_format` `screenshot_dir` `screenshot_copy_clipboard` |

## 照片与本地文件

| 编号 | 去向 | 阶段 | 体验与交付条件 | 原绑定动作 | 原设置字段 |
| --- | --- | --- | --- | --- | --- |
| F16 | 保留 | M1 | <a id="f16"></a>[M1-2a](TASKS.md#m1-2a) **看图与切图**。适应窗口、实际大小、适宽长图、平移、临时缩放和跨图保持视图。坏图继续从失败项翻页。空格按静图、动图和轮播状态分派。 | `photo_advance` `photo_prev` `photo_next` `toggle_image_size` `fit_image` `zoom_in` `zoom_out` `photo_keep_view` `photo_peek` | `photo_double_click_actual` `photo_default` `photo_keep_view` |
| F17 | 保留 | M1 | <a id="f17"></a>[M1-2a](TASKS.md#m1-2a) **图片管线与动图**。原生预览到细节、ICC、EXIF、透明底、mpv 回退、GIF/APNG/动态 WebP。DNG、CR2、NEF、ARW、JXL 按可用解码器验有限预览。 | — | `photo_background` |
| F18 | 保留 | M2 | <a id="f18"></a>[M2-2f](TASKS.md#m2-2f) **胶片条、图库与轮播**。回到原滚动位置、间隔、随机、混合媒体和远程按需取图。 | `toggle_filmstrip` `toggle_slideshow` `photo_shuffle` `photo_gallery` | `photo_filmstrip` `slideshow_interval` `slideshow_shuffle` |
| F19 | 重写 | M2 | <a id="f19"></a>[M2-1f](TASKS.md#m2-1f) **评分、色标、淘汰与撤销**。标记写入资料，保留按标记筛选和撤销重做。清空评分不删除色标，淘汰不改变原文件。 | `clear_photo_rating` `rate_photo_1` `rate_photo_2` `rate_photo_3` `rate_photo_4` `rate_photo_5` `photo_reject` `photo_undo` `photo_redo` | — |
| F20 | 保留 | M2 | <a id="f20"></a>[M2-2e](TASKS.md#m2-2e) **复制、另存、设壁纸和回收站**。复制像素与复制文件分开。保留 Delete 和菜单主动移至系统回收站，仅限允许的本地常规照片，失败不改变视图，隐私时禁用，绝不降为永久删除。 | `photo_trash` | — |
| F21 | 移出 | M3 | <a id="f21"></a>[M3-2b](TASKS.md#m3-2b) **照片比较与工作流 → 挑片**。同目录锁左换右、联动缩放、评分后前进、批量复制筛选结果与同名避让。写目标和覆盖由宿主确认，关闭扩展仍可查看标记和原件。 | `photo_compare` | — |

## 来源、队列和作品

| 编号 | 去向 | 阶段 | 体验与交付条件 | 原绑定动作 | 原设置字段 |
| --- | --- | --- | --- | --- | --- |
| F22 | 重写 | M1 | <a id="f22"></a>[M1-1a](TASKS.md#m1-1a) **打开本地文件、文件夹与批量投放**。命令行、拖放、系统打开统一进入意图分派。混投字幕、PDF、媒体和插件包分别处理，未装查看器保留打开入口。复验 [M1-2a](TASKS.md#m1-2a)、[M3-2c](TASKS.md#m3-2c)。 | `open_file` `open_folder` | — |
| F23 | 保留 | M2 | <a id="f23"></a>[M2-1g](TASKS.md#m2-1g) **网址、网络流及归档**。受控 HTTP(S)、点播、直播、HLS、音画分轨和只读 ZIP/CBZ。代理、重定向、取消及资源限制统一处理。基本单文件下载属于桌面。完整离线包、录制与远端归档优化单独启用。 复验 [M2-1h](TASKS.md#m2-1h)，启用完整离线、录制或远端归档优化另验 [M2-1i](TASKS.md#m2-1i)。 | `open_url` | — |
| F24 | 重写 | M2 | <a id="f24"></a>[M2-1c](TASKS.md#m2-1c) **浏览、媒体库与位置**。目录索引、刷新、搜索与筛选、自然排序、拍摄日期、收藏、最近和书签。离线磁盘不误删，来源位置可重新关联。 | `refresh_directory` `toggle_search` `toggle_favorite` | `sort_by` `sort_order` |
| F25 | 重写 | M2 | <a id="f25"></a>[M2-1d](TASKS.md#m2-1d) **浏览与队列分离**。支持跨目录、跨来源、命名列表、重复项、拖入插入与重排、主动插播、返回原来源、重启和断网。导入 M3U/M3U8、导出 M3U8。 | — | — |
| F26 | 重写 | M2 | <a id="f26"></a>[M2-1f](TASKS.md#m2-1f) **用户作品与随手记**。保留通用及按媒体保存的文字、历史检索、已存帧图、字幕与转写引文、时间链接、编辑与分屏预览、备份、导出和草稿冲突检查。独立笔记窗口可贴在播放器右侧，能插入当前时间、画面、字幕和图片位置，点击后跳回原处，也能从媒体反查相关笔记。支持多份笔记并存。附件与引用可随作品迁移，缺失项可定位。旧 URI 无法匹配时保留原件。 复验 [M3-2a](TASKS.md#m3-2a)。 | — | — |
| F27 | 移出 | M3 | <a id="f27"></a>[M3-2a](TASKS.md#m3-2a) **专业笔记与协作 → 媒体笔记**。转写跟随与检索、追加纪要、协作与学习工作区按需启用。插入画面和字幕、独立窗口与分屏编辑归 [F26](#f26)。跨插件追加锁定目标并确认。已保存作品仍由用户控制，不引入第二份笔记库。 | — | — |
| F28 | 移出 | M3 | <a id="f28"></a>[M3-2c](TASKS.md#m3-2c) **本地 PDF 和 PPTX → 文档查看器**。PDF 翻页、页码、适应窗口和演示控制，PPTX 调用受信转换组件做静态预览。取消时释放临时文件，翻页失败保留原页。无插件不丢原件。PDF 首发必验，PPTX 按[首发范围](PRODUCT.md#桌面首发与独立启用)实测后优先延期。启用 PPTX 前复验 [M3-2f](TASKS.md#m3-2f)。 | — | — |
| F29 | 续用 | M3 | <a id="f29"></a>[M3-2d](TASKS.md#m3-2d) **来源业务与媒体增强**。WebDAV、网盘与站点适配各归原提供者。选季、目录分页、弹幕、字幕、章节、分集与续期由各插件请求公共能力，宿主保留统一列表与播放语义。 | — | — |

## 窗口、交互与个人设置

| 编号 | 去向 | 阶段 | 体验与交付条件 | 原绑定动作 | 原设置字段 |
| --- | --- | --- | --- | --- | --- |
| F30 | 重写 | M1 | <a id="f30"></a>[M1-2b](TASKS.md#m1-2b) **窗口、媒体键与退出**。单实例转发、多窗口、默认允许独立同时播放，可选互斥、参考会话、后台任务和退出收尾。焦点、媒体键目标和主队列独立。 复验 [M2-1b](TASKS.md#m2-1b)、[M3-2e](TASKS.md#m3-2e)。 | `new_window` `quit` | `single_window` `simultaneous_playback` |
| F31 | 保留 | M2 | <a id="f31"></a>[M2-2d](TASKS.md#m2-2d) **启动恢复、窗口尺寸与置顶**。默认空窗，可选恢复位置与状态，离屏纠正、最大化、按播放置顶及多屏切换。 | `cycle_window_size` `toggle_always_on_top` | `remember_window_size` `window_width` `window_height` `window_x` `window_y` `window_maximized` `window_fullscreen` `always_on_top_mode` |
| F32 | 重写 | M2 | <a id="f32"></a>[M2-2f](TASKS.md#m2-2f) **右栏与焦点**。宽度、窄窗移到画面下方、全屏并排、拖动取消。Tab 交给焦点，打开文件列表的命令保留并提供改键说明。 | `toggle_directory` | `directory_side` `directory_width` `directory_width_auto` `directory_open` `sidebar_row_density` `windowed_edge_hover_sidebar` |
| F33 | 保留 | M2 | <a id="f33"></a>[M2-2d](TASKS.md#m2-2d) **全屏、边框、底栏**。指定显示器按真实平台能力提供，全屏工具自动隐藏、无框与窗口控制。 | `toggle_fullscreen` `fullscreen_display_1` `fullscreen_display_2` `toggle_window_frame` | `fullscreen_hide_ms` `window_frame` `dock_style` |
| F34 | 保留 | M2 | <a id="f34"></a>[M2-2g](TASKS.md#m2-2g) **主题、字号、字体与语言**。六套默认主题、四档界面大小、界面与等宽字体、简中与英文。主线明暗、悬浮和窄窗分别对照。 | `ui_size_up` `ui_size_down` `ui_size_reset` | `theme_id` `ui_size` `ui_font` `mono_font` `locale` |
| F35 | 重写 | M2 | <a id="f35"></a>[M2-2h](TASKS.md#m2-2h) **命令面板、设置和快捷键**。中英文搜索、动态目标复验、录制冲突预览、局部重置、导入导出和 Iris、mpv、PotPlayer、IINA 四套方案。 | `open_palette` `open_settings` | — |
| F36 | 保留 | M2 | <a id="f36"></a>[M2-2h](TASKS.md#m2-2h) **指针、触控板和鼠标**。滚轮及组合键、中键、侧键、单击暂停、双击动作、捏合和手势取消。文本输入或模态交互不误触。 | — | `video_wheel` `ctrl_wheel` `shift_wheel` `middle_click` `video_double_click` `side_buttons` `single_click_pause` |
| F37 | 重写 | M3 | <a id="f37"></a>[M3-1a](TASKS.md#m3-1a) **预设与可选工作区**。保存、切换、导入、来源变更再确认，保留面板、独立窗口、播放区域和授权手势。工作区失效可返回内置界面。 | `cycle_preset` | `plugin_gestures` `active_preset` |
| F38 | 重写 | M2 | <a id="f38"></a>[M2-1j](TASKS.md#m2-1j) **隐私与安全模式**。独立隐私窗口、默认隐私、关闭清理、历史隔离。启动失败两次提示安全模式，支持 Shift 与命令行，不启动第三方代码。 | `toggle_privacy_mode` | `privacy_mode` |

## 扩展管理、服务和发行

| 编号 | 去向 | 阶段 | 体验与交付条件 | 原绑定动作 | 原设置字段 |
| --- | --- | --- | --- | --- | --- |
| F39 | 重写 | M3 | <a id="f39"></a>[M3-1e](TASKS.md#m3-1e) **安装、更新与撤权**。本地、GitHub、安装目录、版本固定、升级、禁用、卸载、权限审计、故障诊断与恢复。旧禁用和固定记录不被新安装覆盖。 复验 [M3-1g](TASKS.md#m3-1g)、[M3-2h](TASKS.md#m3-2h)、[M3-3f](TASKS.md#m3-3f)。 | — | `disabled_plugins` |
| F40 | 重写 | M3 | <a id="f40"></a>[M3-1b](TASKS.md#m3-1b) **开发与预览**。正式版保留受限本地预览和单文件编辑。诊断控制、模拟工作台与全量调试迁至独立开发工具。复验 [M3-1g](TASKS.md#m3-1g)、[M3-2j](TASKS.md#m3-2j)。 | — | `plugin_developer_mode` |
| F41 | 重写 | M2 | <a id="f41"></a>[M2-1a](TASKS.md#m2-1a) **备份、便携和旧资料导入**。配置分享、完整备份与迁移分开。未知字段和损坏原件受保护，重试不重复写入。 复验 [M5-1b](TASKS.md#m5-1b)。保留原程序与原资料。 | — | — |
| F42 | 重写 | M4 | <a id="f42"></a>[M4-1a](TASKS.md#m4-1a) **账号与私有插件**。保留 Google、GitHub 登录、绑定、退出、私有仓库独立授权。先验访客、私库隔离及模拟客户端。真实登录、设备撤销、云端保护、同步预览与恢复按服务启用。 复验 [M4-1b](TASKS.md#m4-1b)、[M4-1c](TASKS.md#m4-1c)、[M4-1d](TASKS.md#m4-1d)、[M4-1e](TASKS.md#m4-1e)。 | — | — |
| F43 | 重写 | M4 | <a id="f43"></a>[M4-2a](TASKS.md#m4-2a) **统计、报告、反馈与帮助**。两项自动发送默认关闭。免登录反馈预览与导出留在桌面，三类服务独立实测和启用。保留关于、发行、源码、插件组织、GitHub 和安全报告入口。 复验 [M4-2b](TASKS.md#m4-2b)、[M4-2c](TASKS.md#m4-2c)、[M4-2d](TASKS.md#m4-2d)、[M4-2e](TASKS.md#m4-2e)，启用截图另验 [M4-2f](TASKS.md#m4-2f)。 | — | `telemetry_enabled` `telemetry_errors` |
| F44 | 保留 | M5 | <a id="f44"></a>[M5-1a](TASKS.md#m5-1a) **系统关联、缩略图与卸载**。关联与缩略图各自选择，默认不接管。Windows 缩略图要求安装版，macOS 验证 Finder，Linux 标明支持范围。 | — | — |
| F45 | 重写 | M5 | <a id="f45"></a>[M5-1b](TASKS.md#m5-1b) **应用更新与回退**。检查并通知、预下载和关闭三种策略。区分程序与资料版本，独立通道验证签名、差分损坏、完整包与回退。旧端迁移提示默认关闭，若启用另验。复验 [M5-1c](TASKS.md#m5-1c)、[M5-1j](TASKS.md#m5-1j)。 | — | `auto_update` |

## 旧入口变化与删除范围

- 高能片段承接 `next_highlight`、`play_highlights`、`note_highlight`，挑片承接 `photo_compare`。迁移时按原动作、适用范围及用户绑定记录为待恢复，插件未启用时显示状态，拒绝安装时不反复提示。启用后先检查冲突，不把原快捷键分配给其他功能。直接启动扩展命令仍需检查当前目标和授权。
- 照片评分、淘汰、原始标记、已保存笔记和普通进度在插件停用后仍可读取。高级流程只持有受控操作权。文档迁往查看器，老用户从打开文档或资料导入报告找到安装入口。旧式 PPT、演示动画、嵌入对象和 Office 编辑均未纳入原有静态预览承诺。
- 删除旧宿主里的站点与包名特判、来源扩展名副本、第一项支配整批打开、无条件引擎初始化、示例强制跟随最新接口和随附包默认授权。删除自动统计默认开启、读其他工具登录文件以及隐式继承插件权限的路径。不得删除真实受支持插件来换取测试通过。
- 窗口改为画面加右边一栏后，左右停靠、边缘悬停和悬浮控制栏不再提供，对应的 `directory_side`、`windowed_edge_hover_sidebar` 和 `dock_style` 不再有设置项。
- 保留用户可达的安全模式、恢复、主题回退、无插件自救和资料导出。开发专用调试管道与模拟入口留在开发构建。已发更新协议由发行侧专门保护。旧存储只在一次性导入器只读处理，不产生常驻兼容路径。

## 除键位表外必须回放的证据

| 范围 | 参考入口与验收 |
| --- | --- |
| 行为和焦点 | [按 ID 的独立预期](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris/src/ui/actions/catalog_tests.rs)、[19 组交叉操作](https://github.com/Alpenl/iris/blob/a0453e73/docs/behavior-governance/ACTION-TABLES.md)和[结果验证](https://github.com/Alpenl/iris/blob/a0453e73/docs/behavior-governance/OUTCOMES.md)。例如仅把视频的下一帧改为空格，音频暂停和图片操作不能丢失。 |
| 发现入口 | [命令面板](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris/src/ui/palette.rs#L451-L647)的 import_playlist、export_playlist、copy_markers_markdown、copy_markers_ffmetadata、笔记、预设、插件管理与动态目标，以及[设置搜索](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris/src/ui/strings/settings/mod.rs#L127-L253)。另验鼠标、触控板、菜单、系统媒体键和独立控制窗。 |
| 音视频与照片 | [时间轴、音频和字幕](https://github.com/Alpenl/iris/blob/a0453e73/docs/ARCHITECTURE.md#L102-L194)、[照片实测](https://github.com/Alpenl/iris/blob/a0453e73/docs/TESTING.md#L414-L487)、[淘汰与回收站](https://github.com/Alpenl/iris/blob/a0453e73/docs/DECISIONS.md#L124-L132)。 |
| 来源和文档 | [插播与队列](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-app/src/catalog/tests/fencing_queue.rs#L939-L1268)、[本地文档](https://github.com/Alpenl/iris/blob/a0453e73/docs/ARCHITECTURE.md#L488-L494)、[选集与配套包](https://github.com/Alpenl/iris/blob/a0453e73/docs/TESTING.md#L111-L141)。 |
| 账号、资料、恢复 | [账号诊断](https://github.com/Alpenl/iris/blob/a0453e73/docs/TESTING.md#L207-L245)和[备份及升级](https://github.com/Alpenl/iris/blob/a0453e73/docs/TESTING.md#L365-L405)。分别演练未登录、拒绝、切换身份、资料损坏、断网与升级失败。 |

[冻结源码核对](../scripts/legacy_snapshot.py)按标识逐项归属 100 个可绑定动作（含 6 个评分动作）和 98 个顶层设置字段。历史工作簿的 97 项未列出 F08 的 `next_highlight`、`play_highlights`、`note_highlight`。这些动作也要保留用户绑定及待恢复状态。可绑定的动作数量与默认键位数量不同，静态清点还需用实装回放补证。

本表只定义范围和预期。后续新增编号不得重排既有 F 编号。验证记录按[测试规范](TESTING.md)给出用例、提交、环境、观察结果及缺失项。合成输入通过、人工走查完成和对外发行分别记录。
