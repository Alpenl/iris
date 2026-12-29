use super::*;
use crate::ui::kit::Change;
use iris_app::shortcuts::{Command::*, Content::*, Edit, Host, Scheme};

fn edit(map: &mut Keymap, command: Command, content: Content, change: Edit<'_>) {
    map.confirm(map.edit(command, content, change).unwrap())
        .unwrap();
}

fn button(map: &Keymap, content: Content, command: Command, a: Appearance) -> Hint {
    super::button(map, content, command, a, |_| true)
}

#[test]
fn mpv_buttons_report_the_same_live_keys_as_the_palette() {
    let map = Keymap::new(Host::Other, Scheme::Mpv);
    for (content, command, label) in [
        (Image, ToggleImageSize, "1"),
        (Image, FitImage, "Alt+0"),
        (Audio, NextChapter, "Pagedown"),
        (Video, PrevChapter, "Pageup"),
    ] {
        let hint = button(&map, content, command, Appearance::default());
        assert_eq!(hint.shortcut.as_deref(), Some(label));
        assert_eq!(hint.description, Some(format!("内容区快捷键 {label}")));
    }
}

#[test]
fn preview_cancellation_and_displacement_do_not_leave_stale_shortcuts() {
    let a = Appearance::default();
    let mut map = Keymap::new(Host::Other, Scheme::Iris);
    let preview = map
        .edit(NextChapter, Video, Edit::Replace("shift-["))
        .unwrap();
    assert!(!preview.conflicts().is_empty());
    drop(preview);
    assert_eq!(
        button(&map, Video, PrevChapter, a).shortcut.as_deref(),
        Some("Shift+[")
    );

    edit(&mut map, NextChapter, Video, Edit::Replace("shift-["));
    assert_eq!(map.recorded(PrevChapter, Video), ["shift-["]);
    let displaced = button(&map, Video, PrevChapter, a);
    assert_eq!(displaced.shortcut, None);
    assert_eq!(displaced.description, None);
    assert_eq!(
        button(&map, Audio, PrevChapter, a).shortcut.as_deref(),
        Some("Shift+[")
    );
    edit(&mut map, NextChapter, Video, Edit::Reset);
    assert_eq!(
        button(&map, Video, PrevChapter, a).shortcut.as_deref(),
        Some("Shift+[")
    );
}

#[test]
fn interval_exposes_only_the_current_action_as_its_shortcut() {
    let mut map = Keymap::new(Host::Other, Scheme::Iris);
    let mut a = Appearance::default();
    edit(
        &mut map,
        CycleAbLoop,
        Video,
        Edit::Replace("secondary-shift-j"),
    );
    edit(&mut map, ClearAbLoop, Video, Edit::Replace("f8"));
    let set = button(&map, Video, CycleAbLoop, a);
    let clear = button(&map, Video, ClearAbLoop, a);
    assert_eq!(set.shortcut.as_deref(), Some("Ctrl+Shift+J"));
    assert_eq!(clear.shortcut.as_deref(), Some("F8"));
    assert_eq!(set.description, clear.description);
    assert_eq!(
        set.description.as_deref(),
        Some("设置或调整 A / B 点 Ctrl+Shift+J，清除 A-B 循环 F8")
    );
    let clear_only = super::button(&map, Video, ClearAbLoop, a, |cmd| cmd != CycleAbLoop);
    assert_eq!(clear_only.shortcut.as_deref(), Some("F8"));
    assert_eq!(clear_only.description.as_deref(), Some("清除 A-B 循环 F8"));

    edit(&mut map, ClearAbLoop, Video, Edit::Disable);
    a.apply(Change::Language);
    let clear = button(&map, Video, ClearAbLoop, a);
    assert_eq!(clear.shortcut, None);
    assert_eq!(
        clear.description.as_deref(),
        Some("Set or Adjust A-B Loop Ctrl+Shift+J")
    );
    edit(&mut map, CycleAbLoop, Video, Edit::Disable);
    assert_eq!(button(&map, Video, CycleAbLoop, a).description, None);
}

#[test]
fn photo_help_follows_all_bindings_and_only_unclaimed_pan_directions() {
    let mut map = Keymap::new(Host::Other, Scheme::Iris);
    let mut a = Appearance::default();
    edit(&mut map, PhotoPeek, Image, Edit::Replace("f8"));
    edit(&mut map, PhotoPeek, Image, Edit::Add("shift-/"));
    edit(&mut map, ZoomOut, Image, Edit::Replace("up"));
    let help = photo_help(&map, true, a).unwrap();
    assert_eq!(
        help,
        "按住 F8 或 Shift+/ 临时切换预览像素与全图。放大后用 Shift 加上下键横向平移。"
    );
    edit(&mut map, PhotoPeek, Image, Edit::Disable);
    edit(&mut map, ZoomIn, Image, Edit::Replace("shift-down"));
    assert_eq!(photo_help(&map, false, a), None);
    edit(&mut map, PhotoPeek, Image, Edit::Reset);
    a.apply(Change::Language);
    assert_eq!(
        photo_help(&map, false, a).as_deref(),
        Some("Hold Z to switch between actual size and fit.")
    );
}
