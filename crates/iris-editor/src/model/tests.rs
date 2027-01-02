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
    for (b, mv, a) in [
        ("a|b|c", Motion::Left, "|c"),
        ("e\u{301}👩‍💻|", Motion::Left, "e\u{301}|"),
        ("一 two| 三", Motion::WordLeft, "一 | 三"),
        ("a|\nb", Motion::Right, "a|b"),
    ] {
        check(b, |m| m.delete(mv), a);
    }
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
fn cancelling_input_keeps_reversed_selections_and_the_previous_redo() {
    for marked in [false, true] {
        let mut m = model("原稿/👩/原稿|");
        assert!(m.insert("!", Kind::Other));
        assert!(m.undo());
        let end = m.text.len();
        let ranges = vec![Selection::new(6, 0), Selection::new(end - 6, end)];
        m.select(ranges.clone(), 1);
        let cancel = |m: &mut Model| {
            if marked {
                m.compose("", None)
            } else {
                m.insert("", Kind::Type)
            }
        };
        assert!(cancel(&mut m));
        assert_eq!(show(&m), "<原稿>/👩/<原稿>");
        assert!(m.compose("原稿", Some(0..1)));
        assert!(m.compose("x", None));
        assert!(m.compose("xiu", Some(1..1)));
        assert!(cancel(&mut m) && cancel(&mut m));
        assert_eq!(m.selections, ranges);
        assert_eq!(m.primary, 1);
        assert_eq!(m.text, "原稿/👩/原稿");
        assert!(m.marks.is_empty());
        assert!(m.redo() && m.text == "原稿/👩/原稿!");
        assert!(m.undo() && !m.undo());
    }
}

#[test]
fn a_pending_candidate_never_becomes_a_durable_revision() {
    let mut m = model("原<文本>/👩/<文本>");
    let revision = m.revision;
    for candidate in ["临", "临时", "临时\n多行"] {
        assert!(m.compose(candidate, None));
        assert_eq!(m.revision, revision);
        assert_eq!(m.committed_text(), "原文本/👩/文本");
        assert_eq!(m.text, format!("原{candidate}/👩/{candidate}"));
    }
    assert!(m.compose("", None));
    assert_eq!(m.revision, revision);
    assert_eq!(m.text, "原文本/👩/文本");
    assert!(m.compose("正文", None));
    assert!(m.insert("正文", Kind::Type));
    assert_eq!(m.revision, revision + 1);
    assert_eq!(m.text, "原正文/👩/正文");
    assert!(m.undo() && m.revision == revision + 2);
    assert!(m.redo() && m.revision == revision + 3);
    assert_eq!(m.committed_text(), "原正文/👩/正文");
    assert!(m.compose("!", None));
    m.select_one(Selection::caret(0));
    assert_eq!(m.revision, revision + 4);
    assert_eq!(m.committed_text(), "原正文!/👩/正文!");
}

#[test]
fn cancelling_input_is_distinct_from_committing_or_deleting_the_marked_text() {
    let mut m = model("山<水>");
    assert!(m.compose("shui", None));
    assert!(m.insert("", Kind::Type));
    assert_eq!(show(&m), "山<水>");
    assert!(!m.undo() && !m.redo());
    assert!(m.compose("水", None));
    assert!(m.compose("", None));
    assert_eq!(show(&m), "山<水>");
    assert!(m.compose("树", None) && m.commit());
    assert!(m.insert("", Kind::Type));
    assert_eq!(show(&m), "山树|");
    assert!(m.undo() && show(&m) == "山<水>");
    assert!(m.insert("", Kind::Other));
    assert_eq!(show(&m), "山|");
    assert!(m.undo() && show(&m) == "山<水>");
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
fn ir041_counterexample_move_lines_preserves_full_line_selection_ending_at_next_line_col_zero() {
    // 3-line doc: select_lines() on line 1 produces anchor=4, head=7 (col 0 of line 2).
    let mut m = model("aaa\n|bb\ncccc");
    m.select_lines();
    assert_eq!(m.primary(), Selection::new(4, 7));

    // Move UP: must cover only "bb\n" (0..3), never expand to swallow "aaa".
    assert!(m.move_lines(false));
    assert_eq!(m.text, "bb\naaa\ncccc");
    assert_eq!(m.primary(), Selection::new(0, 3));

    // Move DOWN: must cover only "bb\n" (4..7), never reverse onto "aaa".
    assert!(m.move_lines(true));
    assert_eq!(m.text, "aaa\nbb\ncccc");
    assert_eq!(m.primary(), Selection::new(4, 7));

    // Move DOWN to final line (no trailing newline): must clamp cleanly to 9..11 ("bb").
    assert!(m.move_lines(true));
    assert_eq!(m.text, "aaa\ncccc\nbb");
    assert_eq!(m.primary(), Selection::new(9, 11));

    // Reversed full-line selection (anchor at next line col 0, head at line start) keeps direction.
    let mut rev = model("aaa\nbb\ncccc\ndd");
    rev.select_one(Selection::new(7, 4));
    assert!(rev.move_lines(false));
    assert_eq!(rev.text, "bb\naaa\ncccc\ndd");
    assert_eq!(rev.primary(), Selection::new(3, 0));
    assert!(rev.move_lines(true));
    assert_eq!(rev.text, "aaa\nbb\ncccc\ndd");
    assert_eq!(rev.primary(), Selection::new(7, 4));
    assert!(rev.move_lines(true));
    assert_eq!(rev.text, "aaa\ncccc\nbb\ndd");
    assert_eq!(rev.primary(), Selection::new(12, 9));

    // Multi-line selection ending at col 0 of next line + multi-cursor + partial control.
    let mut multi = model("a\nb\nc\nd");
    multi.select(vec![Selection::new(0, 2), Selection::new(4, 6)], 0);
    assert!(multi.move_lines(true));
    assert_eq!(multi.text, "b\na\nd\nc");
    assert_eq!(
        multi.selections,
        vec![Selection::new(2, 4), Selection::new(6, 7)]
    );

    let mut span = model("aaa\nbb\ncccc");
    span.select_one(Selection::new(0, 7)); // lines 0..2 ("aaa\nbb\n")
    assert!(span.move_lines(true));
    assert_eq!(span.text, "cccc\naaa\nbb");
    assert_eq!(span.primary(), Selection::new(5, 11));

    // Normal control: partial selection strictly inside a line preserves exact substring.
    let mut part = model("aaa\nbb\ncccc");
    part.select_one(Selection::new(4, 6));
    assert!(part.move_lines(false));
    assert_eq!(part.text, "bb\naaa\ncccc");
    assert_eq!(part.primary(), Selection::new(0, 2));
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
            1 => m.select(
                (0..3)
                    .map(|_| Selection::new(next(len), next(len)))
                    .collect(),
                next(3),
            ),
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
            assert_eq!(
                (u, m.byte_at_utf16(u)),
                (m.text[..s.head].encode_utf16().count(), s.head)
            );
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
    assert_eq!(m.text, "前a\n山👩后");
    assert_eq!(&m.text[m.primary().range()], "山👩");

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
            assert_eq!(u, m.text[..s].encode_utf16().count());
            assert_eq!(m.byte_at_utf16(u), s);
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
fn editing_literal_indentation_reclassifies_links_and_search_results() {
    let mut m = concealed("    [一](#t=1)\n[二](#t=2)");
    m.set_query("#t");
    assert!(m.atoms(0).is_empty());
    assert_eq!(m.find.matches().len(), 1);
    m.select_one(Selection::new(0, 4));
    assert!(m.insert("", Kind::Other));
    assert_eq!(m.atoms(0).len(), 1);
    assert!(m.find.matches().is_empty());
    assert!(m.undo());
    assert_eq!(m.kinds, markdown::line_kinds(&m.text));
    assert_eq!(m.find.matches().len(), 1);
    assert!(m.atoms(0).is_empty());
    assert_eq!(m.atoms(1).len(), 1);
}

#[test]
fn concealed_atoms_match_links_around_wiki_links_holding_a_link_marker() {
    let m = concealed("[[a](#t=1)]]\n[[a](b]] [00:12](#t=1)");
    assert!(m.atoms(0).is_empty());
    let a = m.atoms(1);
    assert_eq!(a.len(), 1);
    assert_eq!((a[0].range.clone(), a[0].target.as_str()), (22..35, "#t=1"));
}

#[test]
fn mid_utf8_and_oob_offsets_never_panic_in_motion_or_utf16() {
    use Motion::*;
    let m = concealed("山e\u{301}👩‍💻 [00:12](#t=1)\n·°©\r\n尾");
    assert_eq!(m.line(1), "·°©");
    for at in (0..=m.text.len() + 8).chain([usize::MAX]) {
        let (w, u) = (m.word_at(at), m.utf16_at(at));
        let pts = [
            m.snap(at),
            m.previous_grapheme(at),
            m.next_grapheme(at),
            m.clear(at, false),
            m.clear(at, true),
            w.start,
            w.end,
            m.byte_at_utf16(u),
            m.target(at, Left),
            m.target(at, Right),
            m.target(at, WordLeft),
            m.target(at, WordRight),
        ];
        assert!(pts.into_iter().all(|p| m.text.is_char_boundary(p)));
    }
}

#[test]
fn ime_composition_commit_same_text_limit_and_multicursor_retarget() {
    let mut m = model("|");
    assert!(m.compose("ni", Some(2..2)) && !m.marks.is_empty());
    assert!(m.insert("ni", Kind::Type) && m.marks.is_empty());
    assert!(m.insert("!", Kind::Type) && m.text == "ni!");

    let (mut m, mk) = (model("ab|"), std::slice::from_ref(&(2..4)));
    m.limit = 5;
    assert!(m.compose("xy", Some(1..2)) && m.marks == mk);
    assert!(!m.insert("超过限制", Kind::Type) && m.marks == mk);
    assert!(!m.paste("超过限制") && m.marks == mk);
    assert!(!m.compose("超过限制", None) && m.marks == mk);
    assert!(m.compose("", None) && m.marks.is_empty() && m.text == "ab");

    let mut m = model("|,山|");
    m.select(vec![Selection::caret(0), Selection::caret(4)], 1);
    assert!(m.compose("x", None) && m.primary_mark() == Some(5..6));
    m.retarget(2..5);
    assert!(m.marks.iter().all(|r| !r.is_empty()));
}

#[test]
fn folds_survive_heading_edits_and_indent_keeps_line_selection_bounds() {
    let mut m = model("# A\na1\na2\n# B\nb1\n# C\nc1");
    m.toggle_fold(0);
    m.toggle_fold(3);
    let vis: Vec<_> = (0..m.line_count()).map(|l| m.visible_index(l)).collect();
    assert!(vis.windows(2).all(|w| w[0] <= w[1]));
    m.set_query("# ");
    assert!(m.replace_all("## ") && m.is_folded(0) && m.is_folded(3));
    assert!(m.is_hidden(1) && m.is_hidden(4) && !m.is_hidden(5));

    let mut m = model("a|\n  b\nc|");
    m.select_lines();
    assert!(m.indent() && m.text == "  a\n  b\n  c");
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
        println!("EDITOR_BENCH {name}: {:?}", t.elapsed());
        r
    }
    let mut doc = String::with_capacity(6_000_000);
    doc.push_str("# Master Outline · 光线总纲\n\n");
    for i in 0..1200 {
        if i % 100 == 0 {
            doc.push_str(&format!("## Part {} · 篇章\n\n", i / 100));
        }
        doc.push_str(&format!("### Section {i} · 光线笔记A\n"));
        for j in 0..45 {
            let (mm, s) = (j % 60, i * 60 + j);
            doc.push_str(&format!(
                "- [00:{mm:02}](#t={s}&media=abc) 第{j}段 · **剪影** 与 *细节* section token_{} [[光线总览]]\n",
                i * 100 + j
            ));
        }
        doc.push_str("```rust\nlet x = 42; // section in code\n```\n");
    }
    let (len, nl) = (doc.len(), doc.split('\n').count());
    println!("EDITOR_BENCH doc: {len} bytes, {nl} lines");
    assert!(nl > 50_000);

    let mut m = run("load_60k_lines", 1, || concealed(&doc));
    run("fold_top_heading_x10k", 10_000, || bb(m.fold_range(0)));
    for l in 0..m.line_count() {
        if matches!(m.kinds[l], markdown::LineKind::Heading(3)) && l % 2 == 0 {
            m.toggle_fold(l);
        }
    }
    run("fold_heading_and_visible_queries_x50", 50, || {
        let mut acc = 0usize;
        for l in (0..m.line_count()).step_by(25) {
            let vi = m.visible_index(l);
            acc += m.fold_range(l).map_or(0, |r| r.len()) + vi + m.visible_line(vi);
        }
        bb(acc + m.fold_range(0).map_or(0, |r| r.len()))
    });

    m = concealed(&doc);
    for (name, q) in [
        ("find_ascii_ci_x10", "SECTION"),
        ("find_mixed_cjk_ci_x10", "光线笔记a"),
    ] {
        run(name, 10, || {
            m.set_query("");
            m.set_query(q);
            bb(m.find.matches().len())
        });
    }

    m = concealed(&doc);
    m.set_query("section");
    let caret_at = |m: &Model, p| Selection::caret(m.boundary(p));
    let sparse: Vec<_> = (1..=4)
        .map(|k| caret_at(&m, m.text.len() * k / 5))
        .collect();
    m.select(sparse, 0);
    let type_n = |m: &mut Model, n, s| (0..n).for_each(|_| assert!(m.insert(s, Kind::Type)));
    run("sparse_4cursor_type10_with_find", 1, || {
        type_n(&mut m, 10, "x")
    });
    run("sparse_4cursor_undo_redo", 1, || {
        assert!(m.undo() && m.redo())
    });

    m = concealed(&doc);
    let dense: Vec<_> = (0..200)
        .map(|k| caret_at(&m, (k + 1) * (m.text.len() / 205)))
        .collect();
    m.select(dense, 0);
    run("dense_200cursor_type5", 1, || type_n(&mut m, 5, "X"));
    run("dense_200cursor_undo_redo", 1, || {
        assert!(m.undo() && m.redo())
    });

    m = concealed(&doc);
    m.select_one(caret_at(&m, m.text.len() / 2));
    run("single_type200_mid", 1, || type_n(&mut m, 200, "b"));
    run("single_type200_mid_undo_redo", 1, || {
        assert!(m.undo() && m.redo())
    });

    m = concealed(&doc);
    m.set_query("光线笔记a");
    run("replace_all_1200_matches", 1, || {
        assert!(m.replace_all("章节标题B"))
    });
    run("replace_all_1200_undo_redo", 1, || {
        assert!(m.undo() && m.redo())
    });

    run("markdown_runs_60k_lines", 1, || {
        doc.split('\n')
            .map(|l| markdown::runs(l, markdown::LineKind::Text, &markdown::links(l), &[]).len())
            .sum::<usize>()
    });
}
