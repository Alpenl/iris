use super::*;
use crate::ui::kit::Change;
use iris_base::fs_util::FileStamp;
use std::{collections::HashSet, fs};

fn display(text: &str) -> ViewerResult {
    ViewerResult::Display {
        title: "章节".into(),
        text: text.into(),
        locator: "chapter-1".into(),
        previous: None,
        next: Some("chapter-2".into()),
    }
}

#[test]
fn resizing_keeps_the_selected_original_and_full_text_is_still_available() {
    let text = "序言\r\n\r\n第一章\n想保留的段落\u{2028}收尾";
    let page = display(text);
    let a = Appearance::default();
    let mut reading = State::default();
    reading.load(text);
    assert_eq!(reading.sections.count(), 4);
    reading.turn(Control::Start);
    reading.turn(Control::Next);
    reading.turn(Control::Next);
    for (control, expected) in [(Control::Larger, 18.), (Control::Smaller, 16.)] {
        reading.turn(control);
        assert_eq!(reading.size(), Some(expected));
        assert_eq!(reading.sections.selected(text), Some("想保留的段落"));
        let body = reading.visible("test.viewer", "0.0.1", &page, a).unwrap();
        assert!(body.contains("3 / 4"));
        assert!(body.ends_with("想保留的段落"));
        assert!(!body.contains("收尾"));
    }
    reading.turn(Control::Full);
    assert!(
        reading
            .visible("test.viewer", "0.0.1", &page, a)
            .unwrap()
            .ends_with(text)
    );
    assert!(reading.sections.selected(text).is_none());
    reading.load("next page");
    assert_eq!(reading.size(), None);
    assert_eq!(reading.sections.count(), 1);
}

#[test]
fn dense_unicode_is_bounded_and_does_not_split_utf8() {
    let long = "🍀".repeat(8192);
    let mut sections = Sections::default();
    sections.reset(&long);
    assert_eq!(sections.count(), 16);
    let mut joined = String::new();
    for i in 0..sections.count() {
        sections.select(Some(i));
        let quote = sections.selected(&long).unwrap();
        assert_eq!(quote.chars().count(), 512);
        joined.push_str(quote);
    }
    assert_eq!(joined, long);
    sections.reset("\n  \r\n");
    assert_eq!(sections.count(), 0);
    assert_eq!(sections.selected(&long), None);
}

#[test]
fn same_local_object_relocates_only_one_exact_passage_in_the_same_authorized_chapter() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("chapter");
    let original = "序言\n第一章\n想保留的段落\n收尾";
    fs::write(&path, original).unwrap();
    let chapter = || Chapter {
        profile: (7, 9),
        revision: FileStamp::read(&path).unwrap().unwrap(),
        package: [1; 32],
        locator: "chapter-1".to_owned(),
    };
    let mut sections = Sections::default();
    sections.reset(original);
    assert!(Bookmark::new(chapter(), &sections, original).is_none());
    sections.select(Some(2));
    let saved = Bookmark::new(chapter(), &sections, original).unwrap();
    assert_eq!(
        saved.locate(&chapter(), &sections, original),
        Ok((2, false))
    );
    assert!(!State::new(Some(&saved), (7, 10)).remembered);
    assert!(State::new(Some(&saved), (7, 9)).remembered);

    let revised = format!("修订说明\n{original}");
    fs::write(&path, &revised).unwrap();
    sections.reset(&revised);
    assert_eq!(saved.locate(&chapter(), &sections, &revised), Ok((3, true)));
    let mut other = chapter();
    other.locator = "chapter-2".into();
    assert_eq!(
        saved.locate(&other, &sections, &revised),
        Err(Mismatch::Page)
    );
    let mut changed = chapter();
    changed.package = [2; 32];
    assert_eq!(
        saved.locate(&changed, &sections, &revised),
        Err(Mismatch::Viewer)
    );
    let mut session = chapter();
    session.profile.1 += 1;
    assert_eq!(
        saved.locate(&session, &sections, &revised),
        Err(Mismatch::File)
    );
    let ambiguous = format!("想保留的段落\n{revised}");
    fs::write(&path, &ambiguous).unwrap();
    let mut view = State::new(Some(&saved), (7, 9));
    view.load(&ambiguous);
    view.turn(Control::Start);
    view.restore(Appearance::default(), &saved, &chapter(), &ambiguous);
    assert!(view.status.unwrap().contains("多处"));
    assert_eq!(view.sections.index(), Some(0));
    assert_eq!(
        saved.locate(&chapter(), &view.sections, &ambiguous),
        Err(Mismatch::Ambiguous)
    );
    let missing = "序言\n第一章\n相似的段落\n收尾";
    fs::write(&path, missing).unwrap();
    sections.reset(missing);
    assert_eq!(
        saved.locate(&chapter(), &sections, missing),
        Err(Mismatch::Missing)
    );
    fs::rename(&path, tmp.path().join("older")).unwrap();
    fs::write(&path, original).unwrap();
    sections.reset(original);
    assert_eq!(
        saved.locate(&chapter(), &sections, original),
        Err(Mismatch::File)
    );
}

#[test]
fn reading_never_supplies_a_page_key_or_exports_a_source_grant() {
    let page = display("alpha\nbeta\ngamma");
    let mut view = State::default();
    view.load("alpha\nbeta\ngamma");
    view.remembered = true;
    view.turn(Control::Start);
    view.turn(Control::Next);
    let mut source = Vec::new();
    view.actions(&mut source, false);
    let mut local = Vec::new();
    view.actions(&mut local, true);
    for control in [
        Control::Remember,
        Control::Forget,
        Control::Locate,
        Control::Annotate,
    ] {
        assert!(local.contains(&Action::Read(control)));
        assert!(!source.contains(&Action::Read(control)));
    }
    let zh = Appearance::default();
    let mut en = zh;
    assert!(en.apply(Change::Language));
    let mut ids = HashSet::new();
    for action in local {
        assert!(action.locator(Some(&page)).is_err());
        let Action::Read(control) = action else {
            panic!()
        };
        let (id, label) = control.label(zh, true);
        assert!(ids.insert(id));
        assert_ne!(label, control.label(en, true).1);
    }
    view.busy = true;
    let mut pending = Vec::new();
    view.actions(&mut pending, true);
    assert!(pending.is_empty());
}
