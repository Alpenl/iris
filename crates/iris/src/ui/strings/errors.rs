//! Localized user-facing error descriptions for mpv and player commands.

pub(in crate::ui) fn mpv_error(code: i32) -> &'static str {
    match code {
        -13 => "无法打开或读取文件",
        -14 => "未识别的媒体格式",
        -9 | -10 => "不支持的解码格式或操作",
        -1 => "事件队列溢出",
        -2 => "内存不足",
        _ => "解码或播放失败",
    }
}

pub(in crate::ui) fn player_action_error(err: &anyhow::Error) -> &'static str {
    iris_app::player_action_error_label(err)
}
