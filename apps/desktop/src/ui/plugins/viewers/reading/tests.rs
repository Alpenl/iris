use super::*;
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
    let base = source();
    for (origin, package) in [
        (
            ResourceId {
                account: 10,
                ..base
            },
            [1; 32],
        ),
        (
            ResourceId {
                revision: 101,
                ..base
            },
            [1; 32],
        ),
        (base, [2; 32]),
    ] {
        view.enter_page(origin, package, "key", "top", text);
        assert!(view.sections.index().is_none() && view.viewport.anchor().is_none());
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
    let en = zh.with_english(true);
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
    for (mut c, expected) in [
        (
            {
                let mut c = chapter();
                c.locator = "chapter-2".into();
                c
            },
            Mismatch::Page,
        ),
        (
            {
                let mut c = chapter();
                c.package = [2; 32];
                c
            },
            Mismatch::Viewer,
        ),
        (
            {
                let mut c = chapter();
                c.profile.1 += 1;
                c
            },
            Mismatch::File,
        ),
    ] {
        assert_eq!(saved.locate(&c, &sections, &revised), Err(expected));
        c.locator.clear();
    }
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
    use Control::*;
    for control in [Remember, Forget, Locate, Annotate] {
        assert!(local.contains(&Action::Read(control)) && !source.contains(&Action::Read(control)));
    }
    let zh = Appearance::default();
    let en = zh.with_english(true);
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

#[test]
fn grapheme_safe_chunking_preserves_zwj_emoji_combining_marks_and_flags_and_bounds_bookmark_ordinal()
 {
    use unicode_segmentation::UnicodeSegmentation;
    for cluster in ["e\u{0301}", "👨\u{200D}👩\u{200D}👧\u{200D}👦", "👋🏽", "🇨🇳"]
    {
        let line = format!("{}{cluster}{}", "a".repeat(511), "z".repeat(12));
        let mut s = Sections::default();
        s.reset(&line);
        assert_eq!(s.count(), 2);
        s.select(Some(0));
        let first = s.selected(&line).unwrap();
        s.select(Some(1));
        let second = s.selected(&line).unwrap();
        assert_eq!(first.graphemes(true).count(), 512);
        assert!(first.ends_with(cluster) && second == "z".repeat(12));
        assert_eq!(format!("{first}{second}"), line);
    }

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("huge.txt");
    fs::write(&path, b"huge").unwrap();
    let stamp = FileStamp::read(&path).unwrap().unwrap();
    let huge = (0..32_770)
        .map(|i| format!("p{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut s = Sections::default();
    s.reset(&huge);
    s.select(Some(32_767));
    assert!(Passage::capture(stamp, &s, &huge).unwrap().valid());
    s.select(Some(32_768));
    assert!(Passage::capture(stamp, &s, &huge).is_none());

    let find::Outcome::Found(mut hit) = find::locate("甲乙丙", "乙", 0, false) else {
        panic!()
    };
    assert_eq!(hit.in_literal_str(0..9, "甲乙丙"), Some(3..6));
    assert_eq!(hit.in_literal_str(0..8, "甲乙丙"), None);
    (hit.start, hit.end) = (6, 3);
    assert_eq!(hit.in_literal_str(0..9, "甲乙丙"), None);
}

#[test]
#[ignore = "benchmark"]
fn bench_hotspot_viewer_reading() {
    use std::{hint::black_box, time::Instant};
    let tmp = tempfile::tempdir().unwrap();
    let (p1, p2) = (tmp.path().join("orig.txt"), tmp.path().join("rev.txt"));
    fs::write(&p1, b"orig-v1").unwrap();
    fs::write(&p2, b"rev-v2-longer").unwrap();
    let (orig_stamp, rev_stamp) = (
        FileStamp::read(&p1).unwrap().unwrap(),
        FileStamp::read(&p2).unwrap().unwrap(),
    );
    let doc = (0..20_000usize)
        .map(|i| {
            if i % 40 == 0 {
                format!("第 {i} 章节正文：包含关键锚点与多语种 Unicode 文本 e\u{0301} 🍀 Alpha-{i}")
            } else {
                format!("Paragraph {i}: viewer reading performance test line with CJK 阅读段落 and unique-token-{i}.")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let revised_doc = format!("修订版导言段落\n{doc}");
    let mut base_sections = Sections::default();

    let median = |body: &mut dyn FnMut() -> usize| {
        let mut s: Vec<_> = (0..6)
            .filter_map(|r| {
                let t0 = Instant::now();
                black_box(body());
                (r > 0).then(|| t0.elapsed())
            })
            .collect();
        s.sort();
        s[2]
    };
    let chunk_ms = median(&mut || {
        (0..20).fold(0usize, |acc, _| {
            base_sections.reset(black_box(&doc));
            acc ^ black_box(base_sections.count())
        })
    });
    let search_ms = median(&mut || {
        let index = find::MatchIndex::new(black_box(&doc), "关键锚点").unwrap();
        let (mut cursor, mut acc) = (0usize, 0usize);
        for _ in 0..500 {
            if let find::Outcome::Found(hit) =
                index.locate(black_box(&doc), "关键锚点", cursor, false)
            {
                cursor = hit.end;
                acc ^= black_box(hit.ordinal ^ hit.total);
            }
        }
        acc
    });
    let bookmarks: Vec<_> = (0..200usize)
        .map(|k| {
            base_sections.select(Some((k * 97) % 20_000));
            Passage::capture(orig_stamp, &base_sections, &doc).unwrap()
        })
        .collect();
    let mut locate_samples: Vec<_> = (0..6)
        .filter_map(|r| {
            let mut rev_sections = Sections::default();
            rev_sections.reset(&revised_doc);
            let t0 = Instant::now();
            let acc = bookmarks.iter().fold(0usize, |acc, mark| {
                let (idx, rev) = mark
                    .locate(rev_stamp, &rev_sections, black_box(&revised_doc))
                    .unwrap();
                acc ^ black_box(idx ^ usize::from(rev))
            });
            black_box(acc);
            (r > 0).then(|| t0.elapsed())
        })
        .collect();
    locate_samples.sort();
    let locate_ms = locate_samples[2];
    println!(
        "[BENCH AFTER] reading_20k_chunk_x20 = {chunk_ms:?}, reading_20k_search_x500 = {search_ms:?}, reading_20k_bookmark_locate_x200 = {locate_ms:?}"
    );
}
