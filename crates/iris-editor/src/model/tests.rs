use super::*;

/// `|` is a caret and `[a|b]`-style ranges are written as `<…>`.
fn model(marked: &str) -> Model {
    let (mut text, mut sels, mut open) = (String::new(), Vec::new(), None);
    for c in marked.chars() {
        match c {
            '|' => sels.push(Selection::caret(text.len())),
            '<' => open = Some(text.len()),
            '>' => sels.push(Selection::new(open.take().unwrap(), text.len())),
            c => text.push(c),
        }
    }
    let mut m = Model::new(true);
    m.load(&text);
    m.select(sels, 0);
    m
}

fn concealed(text: &str) -> Model {
    let mut m = Model::new(true);
    m.conceal = Some(std::rc::Rc::new(|t: &str| t.starts_with('#')));
    m.load(text);
    m
}

fn show(model: &Model) -> String {
    let mut out = model.text.clone();
    for s in model.selections.iter().rev() {
        let r = s.range();
        if s.is_empty() {
            out.insert(r.start, '|');
        } else {
            out.insert(r.end, '>');
            out.insert(r.start, '<');
        }
    }
    out
}

#[track_caller]
fn check<T>(before: &str, act: impl Fn(&mut Model) -> T, after: &str) {
    let mut m = model(before);
    let text = m.text.clone();
    act(&mut m);
    assert_eq!(show(&m), after);
    let changed = m.text.clone();
    while m.undo() {}
    assert_eq!(m.text, text, "undo");
    while m.redo() {}
    assert_eq!((&m.text, show(&m)), (&changed, after.into()), "redo");
}

fn typed(m: &mut Model, text: &str) {
    for c in text.chars() {
        m.insert(&c.to_string(), Kind::Type);
    }
}

#[test]
fn every_caret_types_and_deletes() {
    check(
        "前景<剪影>，远处<剪影>。",
        |m| typed(m, "山脊"),
        "前景山脊|，远处山脊|。",
    );
    check("a|b|c", |m| m.delete(Motion::Left), "|c");
    check("e\u{301}👩‍💻|", |m| m.delete(Motion::Left), "e\u{301}|");
    check("一 two| 三", |m| m.delete(Motion::WordLeft), "一 | 三");
    check("a|\nb", |m| m.delete(Motion::Right), "a|b");
}

#[test]
fn typing_undoes_by_word_and_a_caret_move_starts_a_new_step() {
    let mut m = model("|");
    typed(&mut m, "ab cd");
    m.undo();
    assert_eq!(m.text, "ab");
    m.redo();
    m.go(Motion::Left, false);
    typed(&mut m, "x");
    m.undo();
    assert_eq!(show(&m), "ab c|d");
}

#[test]
fn composition_reaches_every_caret_and_is_one_step() {
    let mut m = model("一|，二|。");
    m.compose("s", None);
    m.compose("shan", Some(1..1));
    assert_eq!((show(&m), m.marks.len()), ("一s|han，二s|han。".into(), 2));
    m.insert("山", Kind::Type);
    assert_eq!(
        (show(&m), m.marks.is_empty()),
        ("一山|，二山|。".into(), true)
    );
    m.compose("shui", None);
    m.insert("水", Kind::Type);
    m.undo();
    assert_eq!(show(&m), "一山|，二山|。");
    m.undo();
    assert_eq!(show(&m), "一|，二|。");
}

#[test]
fn a_cancelled_composition_restores_the_text() {
    let mut m = model("一|");
    m.compose("shan", None);
    m.compose("", None);
    assert_eq!((show(&m), m.marks.is_empty()), ("一|".into(), true));
}

#[test]
fn a_correction_moves_every_caret_by_the_same_amount() {
    let mut m = model("teh|, teh|");
    m.retarget(0..3);
    m.insert("the", Kind::Other);
    assert_eq!(show(&m), "the|, the|");
}

#[test]
fn enter_carries_lists_on_and_ends_them() {
    check("- 山|脊", Model::newline, "- 山\n- |脊");
    check("- a\n- |", Model::newline, "- a\n|");
    check("  2. [x] a|", Model::newline, "  2. [x] a\n  3. [ ] |");
    check("```\n- a|\n```", Model::newline, "```\n- a\n|\n```");
    check("|- a", Model::newline, "\n|- a");
}

#[test]
fn tab_shifts_items_and_selections() {
    check("- a|", Model::indent, "  - a|");
    check("a|b", Model::indent, "a  |b");
    check("  <a\n\n b>", Model::outdent, "<a\n\nb>");
}

#[test]
fn lines_move_copy_and_go() {
    check("a\nb|\nc", |m| m.move_lines(true), "a\nc\nb|");
    check("a\nb|\nc", |m| m.move_lines(false), "b|\na\nc");
    check("a\nb|", |m| m.move_lines(true), "a\nb|");
    check("一|\nb|\nc", |m| m.move_lines(true), "c\n一|\nb|");
    check("一|\nb", Model::duplicate_lines, "一\n一|\nb");
    check("a|\nb\nc|", Model::delete_lines, "|b|");
    check("a|", Model::delete_lines, "|");
}

#[test]
fn next_and_every_match_add_carets() {
    let mut m = model("|foo bar foo Foo foo");
    m.select_next();
    m.select_next();
    assert_eq!(show(&m), "<foo> bar <foo> Foo foo");
    m.select_next();
    m.select_next();
    assert_eq!(show(&m), "<foo> bar <foo> Foo <foo>");
    let mut m = model("foo bar |foo");
    m.select_every();
    assert_eq!(show(&m), "<foo> bar <foo>");
}

#[test]
fn marks_wrap_and_unwrap() {
    check("<山> <b>", |m| m.toggle_wrap("**"), "**<山>** **<b>**");
    check("**<山>**", |m| m.toggle_wrap("**"), "<山>");
}

#[test]
fn several_lines_paste_one_per_caret() {
    check("|,|", |m| m.paste("a\r\nb"), "a|,b|");
    check("|", |m| m.paste("a\r\nb\u{7}"), "a\nb|");
}

#[test]
fn the_limit_refuses_a_whole_edit() {
    let mut m = model("山|");
    m.limit = 5;
    assert!(!m.insert("水", Kind::Type) && show(&m) == "山|");
    assert!(m.insert("ab", Kind::Type));
}

#[test]
fn folds_hide_a_section_follow_edits_and_open_for_a_caret() {
    let mut m = model("|# a\nx\n## b\ny\n\n# c\nz");
    m.toggle_fold(0);
    assert_eq!((m.next_line(0), m.previous_line(4)), (Some(4), Some(0)));
    assert_eq!((m.visible_index(5), m.visible_line(2)), (2, 5));
    m.insert("x\n", Kind::Other);
    assert_eq!((m.line(1), m.is_folded(1)), ("# a", true));
    m.select_one(Selection::caret(8));
    assert!(!m.is_hidden(2));
    m.toggle_fold(1);
    assert_eq!(show(&m), "x\n# a|\nx\n## b\ny\n\n# c\nz");
}

#[test]
fn find_wraps_and_replaces() {
    let mut m = model("|Ab 山 ab 山");
    m.set_query("AB");
    assert_eq!(m.find.matches().len(), 2);
    m.find_step(false, true);
    assert_eq!(m.current_match(), Some(0));
    m.replace_one("水");
    assert_eq!(show(&m), "水 山 <ab> 山");
    m.find_step(false, false);
    assert_eq!(m.current_match(), Some(0));
    m.set_query("山");
    assert!(m.replace_all("") && m.text == "水  ab ");
}

#[test]
fn random_edits_always_undo() {
    let (mut seed, start) = (7u64, "# 山\n- a **b**\n\n  水e\u{301}👩‍💻\n## c\nfoo foo");
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut m = model("|");
    m.load(start);
    for _ in 0..4000 {
        let len = m.text.len() + 1;
        match next(18) {
            0 => m.select_one(Selection::new(next(len), next(len))),
            1 => {
                let s = (0..3)
                    .map(|_| Selection::new(next(len), next(len)))
                    .collect();
                m.select(s, next(3));
            }
            2 => _ = m.newline(),
            3 => _ = m.delete(Motion::Left),
            4 => _ = m.delete(Motion::WordRight),
            5 => _ = m.indent(),
            6 => _ = m.outdent(),
            7 => _ = m.move_lines(next(2) == 0),
            8 if len < 2000 => _ = m.duplicate_lines(),
            9 => _ = m.toggle_wrap("**"),
            10 => _ = m.compose("shan", Some(1..2)),
            11 => m.select_next(),
            12 => m.toggle_fold(next(m.line_count())),
            13 => _ = m.undo(),
            14 => _ = m.redo(),
            15 => m.go(Motion::WordLeft, next(2) == 0),
            16 => _ = m.commit(),
            _ => _ = m.insert("水 a", Kind::Type),
        }
        assert_eq!(m.starts.len(), m.text.split('\n').count());
        assert_eq!(m.kinds, markdown::line_kinds(&m.text));
        assert_eq!(m.total_utf16(), m.text.encode_utf16().count());
        for s in &m.selections {
            assert!(m.text.is_char_boundary(s.head) && m.text.is_char_boundary(s.anchor));
            assert!(!m.is_hidden(m.line_of(s.head)) && !m.is_hidden(m.line_of(s.anchor)));
            let u = m.utf16_at(s.head);
            let exp_u = m.text[..s.head].encode_utf16().count();
            assert_eq!((u, m.byte_at_utf16(u)), (exp_u, s.head));
        }
    }
    let end = m.text.clone();
    while m.undo() {}
    assert_eq!(m.text, start);
    while m.redo() {}
    assert_eq!(m.text, end);
}

#[test]
fn delete_to_merges_overlapping_and_unsorted_ranges() {
    check("a<b>c<d>e|", |m| m.delete(Motion::WordLeft), "|");
    check("01<23>45|", |m| m.delete_to(|_, _| 0), "|");
}

#[test]
fn retarget_normalizes_inverted_and_colliding_ranges() {
    let mut m = model("一|，二|。");
    m.compose("shan", None);
    m.retarget(Range { start: 6, end: 3 });
    assert!(m.insert("山", Kind::Type) && m.text.is_char_boundary(m.primary().head));

    let mut m = model("a|, b|");
    m.compose("x", None);
    m.retarget(0..6);
    assert_eq!(m.marks.len(), m.selections.len());
    assert!(m.insert("Z", Kind::Type) && m.text == "Z");

    let mut m = model("abc|");
    m.compose("x", None);
    m.retarget(0..0);
    assert!(m.marks.is_empty() && m.primary_mark().is_none());
    m.compose("y", None);
    m.retarget(usize::MAX..usize::MAX);
    assert!(m.marks.is_empty());
}

#[test]
fn compose_maps_utf16_selection_through_cleaning() {
    let mut m = Model::new(true);
    m.load("前后");
    m.select_one(Selection::caret("前".len()));
    assert!(m.compose("a\r\n\u{7}山👩", Some(4..7)));
    assert_eq!(
        (m.text.as_str(), &m.text[m.primary().range()]),
        ("前a\n山👩后", "山👩")
    );

    let mut m = model("x|");
    assert!(m.insert("y", Kind::Other));
    m.select_one(Selection::new(1, 2));
    assert!(m.compose("y", Some(0..1)) && m.undo() && m.text == "x");
    assert!(m.redo() && show(&m) == "xy|");
}

#[test]
fn noop_move_lines_and_replace_one_do_not_corrupt_undo() {
    let mut m = model("a|\na\nb");
    assert!(m.insert("!", Kind::Other) && m.delete(Motion::Left));
    let before = m.selections.clone();
    assert!(m.move_lines(true) && m.undo() && m.redo());
    assert_eq!(m.selections, before);

    let mut m = model("|ab cd");
    assert!(m.insert("x", Kind::Other));
    m.set_query("ab");
    m.find_step(false, true);
    assert!(m.replace_one("ab") && m.undo() && m.text == "ab cd");
}

#[test]
fn cut_and_copy_handle_single_line_and_multi_cursor() {
    let mut single = Model::new(false);
    single.load("hello");
    single.select_one(Selection::caret(2));
    assert_eq!(single.copy_text(), None);

    let mut m = model("<foo> bar|");
    assert_eq!(m.copy_text().as_deref(), Some("foo"));
    assert!(m.delete_selected() && show(&m) == "| bar|");

    let mut m = model("one|\ntwo\nthree|");
    assert_eq!(m.copy_text().as_deref(), Some("one\nthree\n"));
    assert!(m.delete_lines() && m.text == "two");
}

#[test]
fn select_lines_preserves_primary_and_select_next_handles_blank_caret() {
    let mut m = model("a|b|c\ndef\nghi|");
    let (sels, last) = (m.selections.clone(), m.selections.len() - 1);
    m.select(sels, last);
    m.select_lines();
    assert_eq!(m.line_of(m.primary().range().start), 2);

    let mut m = model("|\n<foo> foo");
    let sels = m.selections.clone();
    m.select(sels, 1);
    m.select_next();
    assert_eq!(m.selections.len(), 3);
}

#[test]
fn drop_unseen_filters_multiline_match_touching_hidden_target() {
    let mut m = concealed("line1\n[lbl](#t=secret)");
    m.set_query("line1\n[lbl](#t=");
    assert!(m.find.matches().is_empty());
}

#[test]
fn undo_preserves_folds_and_reveal_carets_checks_anchor() {
    let mut m = model("|# a\nx\ny\n# b\nz");
    m.toggle_fold(0);
    assert!(m.is_folded(0));
    m.insert("top\n", Kind::Other);
    assert!(m.is_folded(1) && m.undo() && m.is_folded(0));
    let (h, v) = (m.line_range(1).start, m.line_range(3).start);
    m.select_one(Selection::new(h, v));
    assert!(!m.is_hidden(1));
}

#[test]
fn incremental_fences_and_find_match_full_reparse() {
    let src = "# h1\nfoo [foo](#t=foo)\n```rs\n# h2\nfoo [foo](#t=foo)\n```\n# h3\nfoo";
    let mut m = concealed(src);
    m.set_query("FOO");
    let verify = |m: &Model| {
        assert_eq!(m.kinds, markdown::line_kinds(&m.text));
        assert_eq!(m.total_utf16(), m.text.encode_utf16().count());
        let exp = m.drop_unseen(find::occurrences(&m.text, m.find.query(), false));
        assert_eq!(m.find.matches(), exp.as_slice());
        for l in 0..m.line_count() {
            let s = m.line_range(l).start;
            let u = m.utf16_at(s);
            assert_eq!(
                (u, m.byte_at_utf16(u)),
                (m.text[..s].encode_utf16().count(), s)
            );
        }
    };
    verify(&m);
    let fs = m.line_range(2).start;
    m.select_one(Selection::new(fs, fs + 3));
    assert!(m.insert("", Kind::Other));
    verify(&m);
    assert!(m.insert("```\n", Kind::Other));
    verify(&m);
    for ok in [m.undo(), m.undo(), m.redo()] {
        assert!(ok);
        verify(&m);
    }
}

#[test]
fn utf16_roundtrip_handles_cjk_emoji_and_mid_surrogate() {
    let mut m = Model::new(true);
    m.load("abc\n山👩‍💻水\n\nend");
    for (i, _) in m.text.char_indices() {
        let u = m.utf16_at(i);
        assert_eq!(
            (u, m.byte_at_utf16(u)),
            (m.text[..i].encode_utf16().count(), i)
        );
    }
    let w = m.utf16_at("abc\n山".len());
    assert_eq!(m.byte_at_utf16(w + 1), "abc\n山👩".len());
    assert_eq!(m.byte_at_utf16(9999), m.text.len());
}

#[test]
fn move_lines_jumps_over_and_carries_folded_sections() {
    let mut m = model("# A\nbody1\nbody2\n# B|");
    m.toggle_fold(0);
    assert!(m.is_folded(0) && m.move_lines(false));
    assert_eq!(
        (m.text.as_str(), m.is_folded(1)),
        ("# B\n# A\nbody1\nbody2", true)
    );
    m.select_one(Selection::caret(m.line_range(1).start));
    assert!(m.move_lines(false));
    assert_eq!(
        (m.text.as_str(), m.is_folded(0)),
        ("# A\nbody1\nbody2\n# B", true)
    );

    let mut m = model("# A|\nbody\n# B|\nc");
    m.toggle_fold(0);
    assert!(m.move_lines(true));
    assert_eq!(
        (m.text.as_str(), m.is_folded(1)),
        ("c\n# A\nbody\n# B", true)
    );
}

#[test]
fn word_at_and_toggle_wrap_keep_concealed_links_whole() {
    let link = "[00:12](#t=1)";
    let (s, e) = ("山 ".len(), "山 ".len() + link.len());
    let mut m = concealed(&format!("山 {link} 水"));
    assert_eq!(
        (m.word_at(s), m.word_at(s + 3), m.word_at(e)),
        (s..e, s..e, s..e)
    );
    m.select_one(Selection::caret(s));
    assert!(m.toggle_wrap("**") && m.text == "山 **[00:12](#t=1)** 水");
    assert!(m.toggle_wrap("**") && m.text == "山 [00:12](#t=1) 水");

    let m2 = concealed(&format!("见{link}这里\te\u{301}👩‍💻"));
    let (ls, le) = ("见".len(), "见".len() + link.len());
    assert_eq!((m2.word_at(ls), &m2.text[m2.word_at(le)]), (ls..le, "这里"));
    let end = m2.text.len();
    let prev = m2.previous_grapheme(end);
    assert_eq!((&m2.text[prev..end], m2.next_grapheme(prev)), ("👩‍💻", end));
    assert_eq!(m2.snap(prev + "👩".len()), prev);
}

#[test]
fn chinese_words_stay_whole() {
    let mut m = model("远处的剪|影比近处的剪影更亮");
    m.select_next();
    m.select_next();
    assert_eq!(show(&m), "远处的<剪影>比近处的<剪影>更亮");
    let m = model("|橙色来自沙尘");
    assert_eq!(&m.text[m.word_at("橙色来自".len())], "沙尘");
    assert_eq!(model("|foo, bar").word_at(3), 0..3);
}

#[test]
fn the_caret_steps_over_a_concealed_link_and_delete_takes_all_of_it() {
    let link = "[00:12](#t=12&media=abc)";
    let (start, end) = ("山 ".len(), "山 ".len() + link.len());
    let text = format!("山 {link} 水");
    for motion in [Motion::Right, Motion::WordRight] {
        assert_eq!(concealed(&text).target(start, motion), end);
    }
    for motion in [Motion::Left, Motion::WordLeft] {
        assert_eq!(concealed(&text).target(end, motion), start);
    }
    let mut m = concealed(&text);
    assert_eq!(m.word_at(start + 9), start..end);
    m.select_one(Selection::caret(end));
    assert!(m.delete(Motion::Left) && m.text == "山  水");
    assert!(m.undo() && m.text == text);
    let fenced = concealed(&format!("```\n{link}\n```"));
    assert_eq!(fenced.target(4, Motion::Right), 5);
}

#[test]
fn replacing_never_touches_what_is_not_shown() {
    let mut m = concealed("abc [abc](#t=1&media=abc) abc");
    m.set_query("abc");
    assert_eq!(m.find.matches().len(), 3);
    assert!(m.replace_all("x") && m.text == "x [x](#t=1&media=abc) x");
}

#[test]
#[ignore]
fn bench_hot_paths() {
    use std::{hint::black_box as bb, time::Instant};
    fn run<T>(name: &str, n: usize, mut f: impl FnMut() -> T) -> T {
        let t = Instant::now();
        let mut r = f();
        for _ in 1..n {
            r = f();
        }
        println!("{name}: {:?}", t.elapsed());
        r
    }
    let mut doc = String::with_capacity(500_000);
    for i in 0..200 {
        doc.push_str(&format!("# Section {i} 光线笔记\n\n"));
        for j in 0..45 {
            let (mm, s) = (j % 60, i * 60 + j);
            doc.push_str(&format!("- [00:{mm:02}](#t={s}&media=abc) 第{j}段 **剪影** 与 *细节* section token_{j} [[光线总览]]\n"));
        }
        doc.push_str("```rust\nlet x = 42; // section in code\n```\n\n");
    }
    let (len, nl) = (doc.len(), doc.split('\n').count());
    println!("bench_doc: {len} bytes, {nl} lines");

    let mut m = run("load_700kb", 1, || concealed(&doc));
    m.select_one(Selection::caret(m.text.len()));
    run("type_1000_eof", 1000, || m.insert("a", Kind::Type));
    m.select_one(Selection::caret(m.text.len() / 2));
    run("type_500_mid", 500, || m.insert("b", Kind::Type));

    m = concealed(&doc);
    for (name, q) in [
        ("find_ascii_ci_x10", "SECTION"),
        ("find_cjk_x10", "光线笔记"),
    ] {
        run(name, 10, || {
            m.set_query("");
            m.set_query(q);
            bb(m.find.matches().len())
        });
    }
    m.set_query("section");
    m.select_one(Selection::caret(m.text.len()));
    run("type_200_with_find_open", 200, || m.insert("z", Kind::Type));
    run("find_step_and_current_x2000", 2000, || {
        bb((m.find_step(false, false), m.current_match()))
    });

    m = concealed(&doc);
    let pos = m.text.find("token_1").unwrap();
    m.select_one(Selection::new(pos, pos + 7));
    run("multicursor_edit5", 1, || {
        m.select_every();
        (0..5).for_each(|_| _ = m.insert("X", Kind::Type));
    });
    run("multicursor_undo_redo", 1, || assert!(m.undo() && m.redo()));

    m = concealed(&doc);
    m.set_query("section");
    run("replace_all", 1, || assert!(m.replace_all("CHAPTER")));
    run("replace_all_undo_redo", 1, || assert!(m.undo() && m.redo()));

    m = concealed(&doc);
    for l in (0..m.line_count()).step_by(100) {
        if m.fold_range(l).is_some() {
            m.toggle_fold(l);
        }
    }
    run("fold_queries_10k_x20", 20, || {
        let mut acc = 0;
        for l in 0..m.line_count() {
            let fr = m.fold_range(l).map_or(0, |r| r.len());
            acc += fr + usize::from(m.is_hidden(l)) + m.visible_index(l);
        }
        bb(acc)
    });

    let m = concealed(&doc);
    let (tb, tu) = (m.text.len() - 20, m.utf16_at(m.text.len() - 20));
    let exp = m.text[..tb].encode_utf16().count();
    assert_eq!((tu, m.byte_at_utf16(tu)), (exp, tb));
    run("utf16_roundtrip_x200_eof", 200, || {
        bb(m.utf16_at(tb) + m.byte_at_utf16(tu))
    });

    let patho = "[".repeat(10_000);
    run("markdown_links_10k_brackets", 1, || {
        bb(markdown::links(&patho))
    });
    run("markdown_runs_10k_lines", 1, || {
        let mut n = 0;
        for l in doc.split('\n') {
            n += markdown::runs(l, markdown::LineKind::Text, &markdown::links(l), &[]).len();
        }
        bb(n)
    });

    let long = "远处的剪影比近处的剪影更亮 hello world ".repeat(150);
    let m = concealed(&long);
    let mid = m.boundary(long.len() / 2);
    run("motion_word_snap_x200_longline", 200, || {
        let (r, l) = (
            m.target(mid, Motion::WordRight),
            m.target(mid, Motion::WordLeft),
        );
        bb(m.word_at(mid).end + r + l + m.snap(mid))
    });
}
