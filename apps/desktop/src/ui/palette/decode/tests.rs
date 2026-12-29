use super::super::catalog::{Menu, results};
use super::*;
use iris_app::shortcuts::{Command, Keymap};

fn items(page: Page, content: Content, playing: bool, query: &str) -> Vec<Item> {
    results(
        Menu::default(),
        page,
        content,
        &Keymap::default(),
        query,
        |command| playing && command == Command::TogglePause,
    )
    .into_iter()
    .map(|row| row.item)
    .collect()
}

#[test]
fn ordinary_settings_and_search_reach_the_same_live_video_choices() {
    let entry = Item::Page(Page::Decode);
    for page in [Page::Settings, Page::Commands] {
        for query in [
            "hwdec",
            "硬件解码",
            "软解",
            "去隔行",
            "deinterlace",
            "反交错",
        ] {
            assert_eq!(items(page, Content::Video, true, query), [entry]);
        }
        for other in [
            Content::Idle,
            Content::Audio,
            Content::Image,
            Content::Document,
        ] {
            assert!(!items(page, other, true, "").contains(&entry));
            assert!(items(Page::Decode, other, true, "").is_empty());
        }
        assert!(!items(page, Content::Video, false, "").contains(&entry));
    }
    assert_eq!(
        items(Page::Decode, Content::Video, true, ""),
        DecodeChoice::ALL.map(Item::Decode)
    );
    assert_eq!(
        items(Page::Decode, Content::Video, true, "deinterlace 开启"),
        [Item::Decode(DecodeChoice::ALL[3])]
    );
    assert!(items(Page::Decode, Content::Video, false, "").is_empty());
}

#[test]
fn switching_language_keeps_each_search_result_bound_to_the_same_video_control() {
    use crate::ui::kit::Change;
    let map = Keymap::default();
    for english in [false, true] {
        let mut menu = Menu::default();
        if english {
            menu.appearance.apply(Change::Language);
        }
        for (term, choice) in [
            ("硬解 auto", DecodeChoice::ALL[0]),
            ("software 软解", DecodeChoice::ALL[1]),
            ("去隔行 AUTO", DecodeChoice::ALL[2]),
            ("反交错 yes", DecodeChoice::ALL[3]),
            ("deinterlace 关闭", DecodeChoice::ALL[4]),
        ] {
            let rows = results(menu, Page::Decode, Content::Video, &map, term, |cmd| {
                cmd == Command::TogglePause
            });
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].item, Item::Decode(choice));
            assert_eq!(rows[0].name, choice.name(menu.appearance));
            assert!(rows[0].hint.is_empty());
            assert!(menu.permits(rows[0].item));
        }
    }
}

#[test]
fn tab_f6_and_arrows_skip_disabled_choices_without_stealing_text_input() {
    use Position::*;
    let enabled = [2, 3, 4];
    for (from, key, shift, to) in [
        (Search, "tab", false, Row(2)),
        (Row(2), "tab", true, Search),
        (Close, "tab", true, Row(4)),
        (Row(4), "tab", false, Close),
        (Row(3), "f6", false, Close),
        (Row(3), "f6", true, Search),
        (Close, "f6", true, Row(2)),
        (Search, "up", false, Row(4)),
        (Row(4), "down", false, Row(2)),
        (Row(2), "up", false, Row(4)),
    ] {
        assert_eq!(move_among(&enabled, from, key, shift), Some(to));
    }
    for key in ["enter", "space", "left", "right", "escape"] {
        assert_eq!(move_among(&enabled, Search, key, false), None);
    }
    for key in ["tab", "f6"] {
        assert_eq!(move_among(&[], Search, key, false), Some(Close));
        assert_eq!(move_among(&[], Close, key, true), Some(Search));
    }
    assert_eq!(move_among(&[], Search, "down", false), None);
}
