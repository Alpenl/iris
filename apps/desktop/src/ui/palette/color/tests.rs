use super::super::catalog::{Menu, results};
use super::*;
use iris_app::shortcuts::{Command, Content, Keymap};

#[test]
fn either_language_reaches_the_same_color_controls_from_settings_and_search() {
    let map = Keymap::default();
    for english in [false, true] {
        let mut menu = Menu::default();
        if english {
            menu.appearance.apply(kit::Change::Language);
        }
        let items = |page, content, query: &str| {
            results(menu, page, content, &map, query, |cmd| {
                cmd == Command::TogglePause
            })
            .into_iter()
            .map(|row| row.item)
            .collect::<Vec<_>>()
        };
        for page in [Page::Settings, Page::Commands] {
            for query in ["亮度", "gamma", "饱和度", "contrast", "video color"] {
                assert_eq!(
                    items(page, Content::Video, query),
                    [Item::Page(Page::Color)]
                );
            }
            for other in [
                Content::Idle,
                Content::Image,
                Content::Audio,
                Content::Document,
            ] {
                assert!(!items(page, other, "").contains(&Item::Page(Page::Color)));
                assert!(items(Page::Color, other, "").is_empty());
            }
        }
        assert_eq!(
            items(Page::Color, Content::Video, ""),
            Choice::ALL.map(Item::Color)
        );
        assert!(results(menu, Page::Color, Content::Video, &map, "", |_| false).is_empty());
        for choice in Choice::ALL {
            let (zh, en) = choice.names();
            for query in [zh, en] {
                let rows = results(menu, Page::Color, Content::Video, &map, query, |_| true);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].item, Item::Color(choice));
                assert_eq!(rows[0].name, choice.name(menu.appearance));
            }
        }
    }
}
