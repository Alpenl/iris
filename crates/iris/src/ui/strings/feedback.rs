//! Messages shown after a window action. Severity and lifetime belong to the caller.

l10n! {
    pub(in crate::ui), {
        // Media, playback and navigation
        open_media_first => ("请先打开视频或音频", "Open a video or audio file first");
        open_before_subtitles => ("请先打开视频或音频，再加载字幕", "Open a video or audio file before loading subtitles");
        invalid_subtitle => ("请选择有效的字幕文件（.srt / .ass / .vtt / .sub）", "Select a valid subtitle file (.srt / .ass / .vtt / .sub)");
        cannot_seek => ("当前媒体不支持按时间跳转", "Current media does not support seeking to time");
        cannot_mark_time => ("当前媒体不支持添加时间标记", "Time markers are unavailable for this media");
        session_link_marker_unavailable => ("此链接仅用于本次播放，无法保存标记", "This session-only link cannot save markers");
        stop_failed => ("无法停止当前播放", "Could not stop playback");
        session_link_favorite_unavailable => ("此链接仅用于本次播放，无法收藏", "This session-only link cannot be favorited");
        no_queue_media => ("该文件夹内没有可加入队列的媒体", "No playable media found in folder");
        no_markers_or_chapters => ("当前媒体暂无可导出的标记或章节", "No markers or chapters to export");
        markers_copied => ("已复制 Markdown 时间标记到剪贴板", "Copied Markdown markers to clipboard");
        chapters_copied => ("已复制 FFmetadata 章节元数据到剪贴板", "Copied FFmetadata chapters to clipboard");
        no_exportable_queue_items => ("当前队列无可导出的本地或直链项目", "No exportable local or direct URL items in queue");
        choose_playlist => ("请选择 .m3u 或 .m3u8 本地播放列表文件", "Select a local .m3u or .m3u8 playlist file");
        no_queue_to_export => ("播放队列为空，无可导出的项目", "Play queue is empty; nothing to export");
        progress_reset => ("已重置该项播放进度", "Item progress reset");
        progress_reset_failed => ("无法重置播放进度，请检查记录文件后重试", "Could not reset progress. Check the records file and retry.");
        bookmark_removed => ("已移除书签", "Bookmark removed");
        invalid_media_url => ("仅支持合法的 http:// 或 https:// 媒体地址", "Only valid http:// or https:// media URLs are supported");
        queue_finished => ("已播完播放队列", "Reached end of play queue");
        list_finished => ("已播完当前列表", "Reached end of current list");
        zoom_or_pan_failed => ("画面缩放或平移失败", "Failed to zoom or pan view");
        confirm_replace_queue => ("再次点击，将当前目录替换到临时队列", "Select again to replace the queue with this directory");
        entry_changed => ("条目或可用操作已变化，请重新选择", "Entry or actions changed. Choose again.");

        // Displays, windows and exports
        display_unavailable => ("没有可用的目标显示器", "The requested display is unavailable");
        display_move_failed => ("无法移动到目标显示器", "Could not move to the requested display");
        settings_window_failed => ("无法打开设置窗口", "Could not open Settings");
        window_open_failed => ("新建窗口失败", "Failed to open new window");
        open_save_dialog_failed => ("无法打开保存文件对话框", "Could not open save file dialog");
        screenshot_failed => ("截图失败，请稍后重试", "Screenshot failed; please retry");
        invalid_folder_path => ("所选目录路径包含无法识别的字符", "Selected folder path contains invalid characters");
        screenshot_folder_updated => ("已更新截图保存目录", "Screenshot folder updated");
        error_copied => ("已复制错误信息到剪贴板", "Error copied to clipboard");
        copied => ("已复制到剪贴板", "Copied to clipboard");
        text_extension => ("请使用 .txt 扩展名", "Use a .txt extension");
        media_info_saved => ("媒体详情已保存", "Media details saved");
        media_info_save_failed => ("无法保存媒体详情", "Could not save media details");
        link_copied => ("已复制链接到剪贴板", "Link copied to clipboard");
        content_copied => ("内容已复制到剪贴板", "Copied to clipboard");
        layout_reset_failed => ("无法安全恢复默认布局，已保留原文件", "Could not reset the layout safely. The original files were kept.");
        layout_partly_saved => ("面板布局已在当前窗口生效，未全部保存", "The layout is active in this window. Some changes could not be saved.");
        graphite_restored => ("已恢复默认石墨外观", "Restored default Graphite appearance");

        // Photos
        open_photo_first => ("请先打开一张照片", "Open a photo first");
        cannot_mark_photo => ("当前照片无法保存标记", "Annotations are unavailable for this photo");
        open_photo_list => ("请在含多张照片的本地列表中打开照片", "Open a photo in a local list with multiple photos");
        compare_reverted => ("此照片不支持并排比较，已恢复单图", "Comparison unavailable for this photo");
        compare_requirements => ("请在普通模式下比较同一文件夹中的两张照片", "Compare two photos from the same local folder outside private mode");
        compare_unavailable => ("此照片不支持并排比较", "Comparison unavailable for this photo");
        animation_interrupted => ("动图解码中断，已保留最后一帧", "Animation interrupted. Showing the last decoded frame.");
        archive_photo_failed => ("无法渲染此压缩包内的图片", "Unable to render this archive photo");
        background_change_failed => ("无法更改透明背景", "Could not change transparency background");
        clipboard_unavailable => ("剪贴板不可用", "Clipboard unavailable");
        copy_source_failed => ("复制失败，请检查原图", "Copy failed. Check the original photo.");
        copy_clipboard_failed => ("复制失败，剪贴板已更改或不可用", "Copy failed. Clipboard changed or unavailable.");
        wallpaper_set => ("已设为桌面背景", "Desktop background updated");
        wallpaper_failed => ("无法设为桌面背景，请检查原图", "Could not set the desktop background. Check the original photo.");
        screenshot_unavailable => ("当前图片无法截图", "Screenshot unavailable for this photo");
        screenshot_save_failed => ("截图失败，请检查原图或保存目录", "Screenshot failed. Check the original or destination.");
        copying_photos => ("正在复制照片…", "Copying photos…");
        cancelling_copy => ("正在取消复制…", "Cancelling copy…");
        cannot_copy_filter => ("当前无法复制筛选结果", "Cannot copy the selection right now");
        no_local_photos => ("没有符合条件的本地照片", "No matching local photos");
        choose_folder_failed => ("无法选择文件夹", "Folder picker unavailable");
        checking_originals => ("正在检查原图…", "Checking originals…");
        copy_cancelled => ("已取消复制", "Copy cancelled");
        slideshow_needs_photo => ("请先打开照片再开启幻灯片", "Open a photo before starting a slideshow");
        no_more_photos => ("当前列表没有其他照片", "No other photos in this list");

        // Drafts and submissions
        draft_changed_keep_open => ("草稿已更改，窗口已保留", "Drafts changed. Window kept open.");
        too_many_drafts => ("未保存的草稿过多，请先处理现有草稿", "Finish or discard existing drafts first");
        submission_uncertain => ("上次操作结果未知，再次点击可能重复提交", "Unknown result. Click again only if safe to repeat.");
        message_too_large => ("内容超出消息限制，未发送", "Message too large. Not sent.");
        submission_unavailable => ("目标已变化或队列已满，未发送", "Target changed or queue full. Not sent.");
        resolve_draft => ("请先处理现有草稿", "Finish or discard existing drafts first");
        attachment_size => ("请选择不超过 8 MiB 的非空普通文件", "Choose a regular file up to 8 MiB, larger than zero bytes");
        remove_attachment_first => ("请先移除已选文件", "Remove a selected file first");
        notes_unavailable => ("隐私模式或加载期间无法记笔记", "Cannot add a note while loading or in private mode");
        drafts_private => ("隐私模式无法写入草稿，可选择复制草稿", "Saving is disabled in privacy mode. You can copy the drafts.");
        draft_dialog_failed => ("无法打开保存文件对话框，草稿已保留", "Could not open save dialog. Drafts kept.");
        draft_save_restricted => ("未保存草稿，请检查隐私模式并使用 .txt 文件", "Drafts kept. Check privacy mode and use a .txt file.");
        draft_save_failed => ("保存失败，草稿已保留，可选择复制草稿", "Save failed. Drafts kept. You can copy them.");

        // Subtitle translation
        translator_unavailable => ("未安装或未启用可用的字幕翻译插件", "No enabled subtitle translator plugin available");
        select_subtitle => ("请先选择可读取的文本字幕轨道", "Select a readable text subtitle track first");
        unsupported_subtitle => ("无法读取整轨字幕，请选择外部 WebVTT 或 SRT 文本字幕", "Full track unavailable. Select an external WebVTT or SRT track");
        translation_changed => ("字幕或翻译提供者已变更，请重新确认", "Subtitle or translator changed. Confirm again.");
        subtitle_read_failed => ("无法读取完整字幕，请检查格式和文件大小", "Cannot read the full subtitle. Check format and size.");
        translation_cancelled => ("字幕或翻译提供者已变更，已取消传输", "Subtitle or translator changed. Transfer cancelled.");
        translation_submitted => ("已发起单次字幕翻译请求…", "Submitted single-use subtitle translation request…");
        activating_translator => ("正在按需激活翻译插件并提交字幕…", "Activating translator plugin on demand…");

        // Updates
        checking_plugin_update => ("正在检查插件更新…", "Checking plugin updates…");
        checking_plugin_updates => ("正在后台检查全部 GitHub 插件更新…", "Checking updates for all GitHub plugins…");
        no_unlocked_plugins => ("当前没有可检查更新的未锁定 GitHub 插件", "No unpinned GitHub plugins eligible for update checks");
        update_check_busy => ("插件更新检查正在进行中，请稍候…", "Plugin update check already in progress…");
        auto_update_enabled => ("已解除版本锁定并开启自动更新", "Version unpinned and auto-update enabled");
        updater_busy => ("正在执行更新任务，请稍候…", "Update task already running…");
        downloading_update => ("正在后台下载并校验新版本更新包…", "Downloading and verifying update in background…");
    }
}
