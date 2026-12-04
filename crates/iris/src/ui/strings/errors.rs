//! Bilingual (`zh-Hans` / `en`) user-facing error descriptions for mpv and player commands.

use iris_core::locale::UiLocale;

pub(in crate::ui) const fn mpv_error(locale: UiLocale, code: i32) -> &'static str {
    match code {
        -13 => locale.pick("无法打开或读取文件", "Unable to open or read file"),
        -14 => locale.pick("未识别的媒体格式", "Unrecognized media format"),
        -9 | -10 => locale.pick("不支持的解码格式或操作", "Unsupported codec or operation"),
        -1 => locale.pick("事件队列溢出", "Event queue overflow"),
        -2 => locale.pick("内存不足", "Out of memory"),
        _ => locale.pick("解码或播放失败", "Decoding or playback failed"),
    }
}

pub(in crate::ui) fn player_action_error(locale: UiLocale, err: &anyhow::Error) -> &'static str {
    iris_app::player_action_error_label_for(locale, err)
}
