use super::*;
use crate::ui::kit::Change;
use iris_base::fs_util::FileStamp;
use std::{collections::HashSet, fs};

fn source() -> ResourceId {
    ResourceId {
        profile: 7,
        account: 9,
        source: 3,
        object: 27,
        revision: 100,
        representation: 1,
    }
}

#[test]
fn returns_to_the_visible_unicode_passage_without_running_another_guest() {
    let text = (0..1000)
        .map(|i| format!("段落 {i} ☘"))
        .collect::<Vec<_>>()
        .join("\n");
    let byte = text.find("段落 713 ☘").unwrap() + "段".len();
    let anchor = Anchor {
        byte,
        clipped: 0.25,
    };
    let mut view = State::default();
    view.enter_page(source(), [3; 32], "chapter-1", "章节", &text);
    view.viewport = viewport::Viewport::resume(Some(anchor));
    view.turn(Control::Start);
    assert_eq!(view.sections.index(), Some(713));
    view.turn(Control::Larger);
    view.turn(Control::Full);
    assert_eq!(view.viewport.anchor(), Some(anchor));
    assert_eq!(view.size(), Some(18.));
    view.turn(Control::Start);
    view.leave_page();
    view.enter_page(source(), [3; 32], "chapter-2", "下页", "second");
    assert!(view.sections.index().is_none());
    view.turn(Control::Start);
    view.turn(Control::Larger);
    view.leave_page();
    view.enter_page(source(), [3; 32], "chapter-1", "章节", &text);
    assert_eq!(view.sections.index(), Some(713));
    assert_eq!(view.viewport.anchor(), Some(anchor));
    assert_eq!(view.size(), Some(20.));
    let visible = view
        .visible("viewer", "1", &display(&text), Appearance::default())
        .unwrap();
    assert!(visible.ends_with("段落 713 ☘") && visible.contains("714 / 1000"));
    view.turn(Control::Next);
    assert_eq!(view.sections.index(), Some(714));
    assert_eq!(view.viewport.anchor(), None);
    view.turn(Control::Full);
    assert_eq!(
        view.viewport.anchor().unwrap().byte,
        text.find("段落 714 ☘").unwrap()
    );
}

#[test]
fn changed_document_source_revision_package_and_withdrawn_session_never_reuse_a_page() {
    let mut view = State::default();
    let text = "one\ntwo";
    view.enter_page(source(), [1; 32], "key", "top", text);
    view.turn(Control::Start);
    view.turn(Control::Next);
    view.leave_page();
    for (origin, package) in [
        (
            ResourceId {
                account: 10,
                ..source()
            },
            [1; 32],
        ),
        (
            ResourceId {
                revision: 101,
                ..source()
            },
            [1; 32],
        ),
        (source(), [2; 32]),
    ] {
        view.enter_page(origin, package, "key", "top", text);
        assert_eq!(view.sections.index(), None);
        assert!(view.viewport.anchor().is_none());
        view.leave_page();
    }
    view.enter_page(source(), [1; 32], "key", "top", "two\none\ntwo");
    assert_eq!(view.sections.index(), None);
    view.checking(Appearance::default());
    assert!(view.notice(Appearance::default()).unwrap().contains("页首"));
    view.turn(Control::Start);
    view.turn(Control::Next);
    view.leave_page();
    view.load("");
    view.enter_page(source(), [1; 32], "key", "top", "two\none\ntwo");
    assert_eq!(view.sections.index(), None);
    assert!(view.notice(Appearance::default()).is_none());
}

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
fn find_reveals_exact_offsets_in_a_passage_and_reports_the_character_index() {
    let text = "起点\n云·云\n云";
    let page = display(text);
    let mut view = State::default();
    view.load(text);
    view.turn(Control::Start);
    let find::Outcome::Found(hit) = find::locate(text, "云", 10, false) else {
        panic!()
    };
    view.reveal_hit(hit);
    assert_eq!(view.sections.index(), Some(1));
    assert_eq!(view.viewport.anchor().unwrap().byte, 12);
    let zh = Appearance::default();
    let mut en = zh;
    assert!(en.apply(Change::Language));
    let label = view.hit_label(text, hit, zh).unwrap();
    assert!(label.contains("第 2 / 3 处") && label.contains("第 2 段，第 3 个字符"));
    assert!(
        view.hit_label(text, hit, en)
            .unwrap()
            .contains("Passage 2, character 3")
    );
    let visible = view.visible("云", "1", &page, zh).unwrap();
    let target = hit
        .in_literal(view.source_range(&page).unwrap(), visible.len())
        .unwrap();
    assert_eq!(target.start, visible.rfind('云').unwrap());
    let combined = "e\u{301}🐚云";
    view.load(combined);
    let find::Outcome::Found(hit) = find::locate(combined, "云", 0, false) else {
        panic!()
    };
    assert!(
        view.hit_label(combined, hit, zh)
            .unwrap()
            .contains("第 3 个字符")
    );
    view.load("");
    assert!(view.viewport.anchor().is_none());
    assert!(view.sections.index().is_none());
    assert!(view.find_field().is_none());
    let mut controls = vec![];
    view.actions(&mut controls, false);
    assert!(controls.is_empty());
}

#[test]
fn find_reveals_a_match_across_a_forced_split_and_never_supplies_guest_navigation() {
    let text = format!("{}叶子", "甲".repeat(511));
    let mut view = State::default();
    view.load(&text);
    view.turn(Control::Start);
    let find::Outcome::Found(hit) = find::locate(&text, "叶子", 0, false) else {
        panic!()
    };
    view.reveal_hit(hit);
    assert_eq!(view.sections.index(), None);
    assert_eq!(view.viewport.anchor().unwrap().byte, 511 * 3);
    let page = display(&text);
    let visible = view
        .visible("test", "1", &page, Appearance::default())
        .unwrap();
    let target = hit
        .in_literal(view.source_range(&page).unwrap(), visible.len())
        .unwrap();
    assert_eq!(&visible[target], "叶子");
    let mut actions = vec![];
    view.actions(&mut actions, false);
    assert!(actions.contains(&Action::Read(Control::Find)));
    for control in [
        Control::Find,
        Control::FindNext,
        Control::FindPrevious,
        Control::CloseFind,
    ] {
        assert!(Action::Read(control).locator(Some(&page)).is_err());
    }
    let padding = format!("{}叶", " ".repeat(512));
    view.load(&padding);
    let find::Outcome::Found(hit) = find::locate(&padding, " 叶", 0, false) else {
        panic!()
    };
    assert!(
        view.hit_label(&padding, hit, Appearance::default())
            .is_some()
    );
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
