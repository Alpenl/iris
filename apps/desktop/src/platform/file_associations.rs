//! Honest platform detection and manual guidance for OS file associations
//! and system video thumbnails.
//!
//! `iris-next` intentionally does not write Windows `HKCU` ProgID entries (which
//! would collide with the stable `Iris.Media` registration and requires the
//! `Win32_System_Registry` feature not present in `Cargo.lock`) and does not
//! bundle `IrisThumbnails.appex` or `iris-thumbnails.exe`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileAssociationPlatform {
    MacOs,
    Windows,
    Linux,
}

pub(crate) const fn platform() -> FileAssociationPlatform {
    if cfg!(target_os = "macos") {
        FileAssociationPlatform::MacOs
    } else if cfg!(target_os = "windows") {
        FileAssociationPlatform::Windows
    } else {
        FileAssociationPlatform::Linux
    }
}

pub(crate) const fn can_register_automatically() -> bool {
    false
}

pub(crate) const fn status_note(english: bool) -> &'static str {
    status_note_for(platform(), english)
}

pub(crate) const fn guidance_steps(english: bool) -> &'static [&'static str] {
    guidance_steps_for(platform(), english)
}

pub(crate) const fn thumbnails_note(english: bool) -> &'static str {
    thumbnails_note_for(platform(), english)
}

const fn status_note_for(os: FileAssociationPlatform, english: bool) -> &'static str {
    match (os, english) {
        (FileAssociationPlatform::MacOs, false) => {
            "macOS 文件关联由系统访达管理，当前版本不提供自动切换。"
        }
        (FileAssociationPlatform::MacOs, true) => {
            "File associations on macOS are managed in Finder; automatic switching is unavailable."
        }
        (FileAssociationPlatform::Windows, false) => {
            "Iris Next 并行开发版不会改写稳定版 Iris.Media 注册表项，请在系统设置中手动选择默认应用。"
        }
        (FileAssociationPlatform::Windows, true) => {
            "Iris Next does not modify the stable Iris.Media registry entries; choose defaults in Windows Settings."
        }
        (FileAssociationPlatform::Linux, false) => "请在桌面环境的默认应用设置中关联媒体格式。",
        (FileAssociationPlatform::Linux, true) => {
            "Configure default media apps in your desktop environment settings."
        }
    }
}

const fn guidance_steps_for(os: FileAssociationPlatform, english: bool) -> &'static [&'static str] {
    match (os, english) {
        (FileAssociationPlatform::MacOs, false) => &[
            "在访达中选中一个视频或音频文件。",
            "按下 ⌘I 打开「显示简介」。",
            "在「打开方式」中选择 Iris，然后点按「全部更改…」。",
        ],
        (FileAssociationPlatform::MacOs, true) => &[
            "Select a video or audio file in Finder.",
            "Press ⌘I to open Get Info.",
            "Choose Iris under Open With, then click Change All….",
        ],
        (FileAssociationPlatform::Windows, false) => &[
            "打开「设置 → 应用 → 默认应用」。",
            "搜索对应扩展名（如 .mp4、.mkv）或播放器名称。",
            "手动选择要使用的播放器。",
        ],
        (FileAssociationPlatform::Windows, true) => &[
            "Open Settings → Apps → Default apps.",
            "Search for the file extension (e.g. .mp4, .mkv) or player name.",
            "Select your preferred app manually.",
        ],
        (FileAssociationPlatform::Linux, false) => &[
            "打开桌面环境的「默认应用」设置。",
            "在视频与音频分类中选择播放器。",
        ],
        (FileAssociationPlatform::Linux, true) => &[
            "Open Default Applications in your desktop settings.",
            "Select your player under Video and Audio.",
        ],
    }
}

const fn thumbnails_note_for(os: FileAssociationPlatform, english: bool) -> &'static str {
    match (os, english) {
        (FileAssociationPlatform::MacOs, false) => {
            "当前构建未内置 Quick Look 缩略图扩展（IrisThumbnails.appex），系统缩略图保持由 macOS 处理。"
        }
        (FileAssociationPlatform::MacOs, true) => {
            "This build does not bundle IrisThumbnails.appex; system thumbnails remain managed by macOS."
        }
        (FileAssociationPlatform::Windows, false) => {
            "当前构建未内置资源管理器缩略图组件（iris-thumbnails.exe），系统缩略图保持由 Windows 处理。"
        }
        (FileAssociationPlatform::Windows, true) => {
            "This build does not bundle iris-thumbnails.exe; system thumbnails remain managed by Windows."
        }
        (FileAssociationPlatform::Linux, false) => "当前构建不注册系统文件管理器缩略图扩展。",
        (FileAssociationPlatform::Linux, true) => {
            "This build does not register a system file-manager thumbnailer."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_guidance_covers_every_platform_without_faking_registration() {
        assert!(!can_register_automatically());
        for os in [
            FileAssociationPlatform::MacOs,
            FileAssociationPlatform::Windows,
            FileAssociationPlatform::Linux,
        ] {
            for english in [false, true] {
                assert!(!status_note_for(os, english).is_empty());
                assert!(!guidance_steps_for(os, english).is_empty());
                assert!(!thumbnails_note_for(os, english).is_empty());
            }
        }
    }
}
