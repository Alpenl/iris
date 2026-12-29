//! Messages shown after a window action. Severity and lifetime belong to the caller.

l10n! {
    pub(in crate::ui), {
        // Media, playback and navigation
        open_media_first => ("先打开一个视频或音频", "Open video or audio first");
        open_before_subtitles => ("先打开视频，再加载字幕", "Open a video before loading subtitles");
        invalid_subtitle => ("这不是字幕文件，可用 srt、ass、vtt、sub", "Choose an SRT, ASS, VTT or SUB file");
        cannot_seek => ("不能跳转时间", "Seeking unavailable");
        cannot_mark_time => ("不能添加标记", "Can’t add a marker");
        session_link_marker_unavailable => ("临时链接不能保存标记", "Can’t save markers for temporary links");
        stop_failed => ("停不下来，请重试", "Couldn’t stop playback. Try again.");
        session_link_favorite_unavailable => ("临时链接不能收藏", "Can’t favorite temporary links");
        no_queue_media => ("文件夹里没有能播放的文件", "No playable files in this folder");
        no_markers_or_chapters => ("没有标记或章节可导出", "No markers or chapters to export");
        markers_copied => ("已复制标记", "Markers copied");
        chapters_copied => ("已复制章节", "Chapters copied");
        no_exportable_queue_items => ("没有能导出的项目", "No items to export");
        choose_playlist => ("请选择 m3u 或 m3u8 文件", "Choose an M3U or M3U8 file");
        no_queue_to_export => ("播放列表是空的", "Playlist is empty");
        progress_reset => ("已清除播放进度", "Playback progress cleared");
        progress_reset_failed => ("播放进度没有清除，请重试", "Couldn’t clear progress. Try again.");
        invalid_media_url => ("网址要以 http 或 https 开头", "Enter an HTTP or HTTPS address");
        queue_finished => ("播放列表已播完", "Playlist finished");
        list_finished => ("播放列表已播完", "Playlist finished");
        zoom_or_pan_failed => ("画面没有移动，请重试", "Couldn’t adjust the view. Try again.");
        queue_cleared => ("已清空队列", "Queue cleared");
        queue_edit_failed => ("队列未更改，无法保存", "Queue unchanged. Couldn’t save changes.");
        entry_changed => ("列表已更新，请重选", "List updated. Choose again.");

        // Displays, windows and exports
        display_unavailable => ("找不到这台显示器", "Display unavailable");
        display_move_failed => ("没能移到这台显示器", "Couldn’t move to this display");
        settings_window_failed => ("设置打不开，请重试", "Couldn’t open Settings. Try again.");
        window_open_failed => ("新窗口打不开，请重试", "Couldn’t open a new window. Try again.");
        open_save_dialog_failed => ("保存窗口打不开，请重试", "Couldn’t open the save dialog. Try again.");
        screenshot_failed => ("截图没有保存，请重试", "Screenshot wasn’t saved. Try again.");
        invalid_folder_path => ("文件夹名里有不能识别的字符", "Unrecognized characters in folder name");
        screenshot_folder_updated => ("截图会存到新位置", "Screenshot folder changed");
        error_copied => ("已复制详情", "Details copied");
        copied => ("已复制", "Copied");
        text_extension => ("文件名要以 .txt 结尾", "Use a .txt file name");
        media_info_saved => ("媒体信息已保存", "Media info saved");
        media_info_save_failed => ("媒体信息没有保存", "Media info wasn’t saved");
        link_copied => ("已复制链接", "Link copied");
        content_copied => ("已复制", "Copied");
        layout_reset_failed => ("布局没有恢复，原文件还在", "Couldn’t reset the layout. Original files kept.");
        layout_partly_saved => ("布局没有全部保存，重启后可能变回", "Layout partly saved. Some changes may revert on restart.");
        graphite_restored => ("已恢复默认外观", "Default appearance restored");

        // Photos
        open_photo_first => ("先打开一张照片", "Open a photo first");
        cannot_mark_photo => ("这张照片不能保存标记", "Can’t save markers for this photo");
        open_photo_list => ("需要一个有多张照片的本地文件夹", "Open a local folder with multiple photos");
        compare_reverted => ("这张照片不能比较，已回到单张", "Can’t compare this photo. Back to single view.");
        compare_requirements => ("请选择同一文件夹的两张照片，并关闭隐私模式", "Choose two photos in one folder and turn off private mode");
        compare_unavailable => ("这张照片不能比较", "Can’t compare this photo");
        animation_interrupted => ("动图没有播完，停在最后一帧", "Animation interrupted. Last frame kept.");
        archive_photo_failed => ("压缩包里的这张图打不开", "Can’t open this photo in the archive");
        background_change_failed => ("背景没有更改", "Background unchanged");
        clipboard_unavailable => ("剪贴板用不了", "Clipboard unavailable");
        copy_source_failed => ("没有复制，请检查原图", "Couldn’t copy. Check the original.");
        copy_clipboard_failed => ("没有复制，请重试", "Couldn’t copy. Try again.");
        wallpaper_set => ("已设为桌面背景", "Desktop background set");
        wallpaper_failed => ("没有设为桌面背景，请检查原图", "Couldn’t set the background. Check the original.");
        screenshot_unavailable => ("这张图不能截图", "Can’t capture this photo");
        screenshot_save_failed => ("截图没有保存，请检查保存位置", "Screenshot wasn’t saved. Check the destination.");
        copying_photos => ("正在复制照片", "Copying photos");
        cancelling_copy => ("正在取消", "Cancelling");
        cannot_copy_filter => ("现在不能复制筛选结果", "Can’t copy filtered photos now");
        no_local_photos => ("没有符合条件的照片", "No matching photos");
        choose_folder_failed => ("文件夹选择窗口打不开", "Couldn’t open the folder picker");
        copy_cancelled => ("已取消复制", "Copy cancelled");
        slideshow_needs_photo => ("先打开一张照片", "Open a photo first");
        no_more_photos => ("没有其他照片", "No other photos");

        // Drafts and submissions
        draft_changed_keep_open => ("草稿有改动，窗口没有关闭", "Drafts changed. Window kept open.");
        too_many_drafts => ("草稿太多，先处理一些", "Too many drafts. Finish some first.");
        submission_uncertain => ("上次可能已提交，再点会重复提交", "May already be submitted. Clicking again could submit twice.");
        message_too_large => ("内容太长，没有发送", "Message too long. Not sent.");
        submission_unavailable => ("没有发送，请重试", "Not sent. Try again.");
        resolve_draft => ("先处理现有草稿", "Finish existing drafts first");
        attachment_size => ("请选择 8 MiB 以内的文件，不能是空文件", "Choose a nonempty file up to 8 MiB");
        remove_attachment_first => ("先移除一个已选文件", "Remove a selected file first");
        notes_unavailable => ("现在不能记笔记，可能处于隐私模式或正在打开", "Notes unavailable while opening media or in private mode");
        drafts_private => ("隐私模式不保存草稿，可以复制", "Private mode doesn’t save drafts. You can copy them.");
        draft_dialog_failed => ("保存窗口打不开，草稿还在", "Couldn’t open the save dialog. Drafts kept.");
        draft_save_restricted => ("草稿没有保存，请关闭隐私模式并用 .txt", "Drafts not saved. Turn off private mode and use .txt.");
        draft_save_failed => ("没有保存，草稿还在，可以复制", "Drafts not saved. You can still copy them.");

        // Subtitle translation
        translator_unavailable => ("没有可用的翻译插件", "No translation plugin available");
        select_subtitle => ("先选一条文字字幕", "Select a text subtitle track first");
        unsupported_subtitle => ("这条字幕不能翻译，请用 vtt 或 srt 文件", "Can’t translate this track. Use a VTT or SRT file.");
        translation_changed => ("字幕或翻译插件变了，请重新确认", "Subtitles or translator changed. Confirm again.");
        subtitle_read_failed => ("字幕没有读完整，请检查文件", "Couldn’t read all subtitles. Check the file.");
        translation_cancelled => ("字幕或翻译插件变了，没有发送", "Subtitles or translator changed. Nothing sent.");
        translation_submitted => ("正在翻译字幕", "Translating subtitles");
        activating_translator => ("正在翻译字幕", "Translating subtitles");

        // Updates
        checking_plugin_update => ("正在检查更新", "Checking for updates");
        checking_plugin_updates => ("正在检查全部插件", "Checking all plugins");
        no_unlocked_plugins => ("没有需要检查的插件", "No plugins to check");
        update_check_busy => ("正在检查，请稍等", "Already checking. Please wait.");
        auto_update_enabled => ("会自动更新", "Automatic updates enabled");
        updater_busy => ("正在更新，请稍等", "Updating. Please wait.");
        downloading_update => ("正在下载新版本", "Downloading the new version");
    }
}

l10n_fmt! {
    folder_queue_replaced(count: usize) => ("已换成这个文件夹里的 {count} 个文件", "Queue replaced with files from this folder ({count})"),
}
