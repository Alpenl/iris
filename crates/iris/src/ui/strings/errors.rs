//! Bilingual (`zh-Hans` / `en`) user-facing error descriptions for mpv and player commands.

use iris_core::locale::UiLocale;

pub(in crate::ui) const fn mpv_error(locale: UiLocale, code: i32) -> &'static str {
    match code {
        -13 => locale.pick("文件打不开", "Can’t open the file"),
        -14 => locale.pick("认不出这个格式", "Unrecognized format"),
        -9 | -10 => locale.pick("不能播放这个格式", "Can’t play this format"),
        -2 => locale.pick("内存不够，请关掉一些应用", "Low memory. Close some apps."),
        _ => locale.pick("播放出错，请重新打开", "Playback failed. Reopen the file."),
    }
}

pub(in crate::ui) fn player_action_error(locale: UiLocale, err: &anyhow::Error) -> &'static str {
    iris_app::player_action_error_label(locale, err)
}
