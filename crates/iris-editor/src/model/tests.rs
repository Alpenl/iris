use super::*;

/// `|` is a caret and `[a|b]`-style ranges are written as `<…>`.
fn model(marked: &str) -> Model {
    let mut text = String::new();
    let mut selections = Vec::new();
    let mut open = None;
    for c in marked.chars() {
        match c {
            '|' => selections.push(Selection::caret(text.len())),
            '<' => open = Some(text.len()),
            '>' => selections.push(Selection::new(open.take().unwrap(), text.len())),
            c => text.push(c),
        }
    }
    let mut model = Model::new(true);
    model.load(&text);
    model.select(selections, 0);
    model
}

fn show(model: &Model) -> String {
    let mut out = model.text().to_owned();
    for s in model.selections().iter().rev() {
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
fn check(before: &str, act: impl Fn(&mut Model), after: &str) {
    let mut m = model(before);
    let text = m.text().to_owned();
    act(&mut m);
    assert_eq!(show(&m), after);
    let changed = m.text().to_owned();
    while m.undo() {}
    assert_eq!(m.text(), text, "undo");
    while m.redo() {}
    assert_eq!(m.text(), changed, "redo");
    assert_eq!(show(&m), after, "redo carets");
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
    check(
        "a|b|c",
        |m| {
            m.delete(Motion::Left);
        },
        "|c",
    );
    check(
        "e\u{301}👩‍💻|",
        |m| {
            m.delete(Motion::Left);
        },
        "e\u{301}|",
    );
    check(
        "一 two| 三",
        |m| {
            m.delete(Motion::WordLeft);
        },
        "一 | 三",
    );
    check(
        "a|\nb",
        |m| {
            m.delete(Motion::Right);
        },
        "a|b",
    );
}

#[test]
fn typing_undoes_by_word_and_a_caret_move_starts_a_new_step() {
    let mut m = model("|");
    typed(&mut m, "ab cd");
    m.undo();
    assert_eq!(m.text(), "ab");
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
    assert_eq!(show(&m), "一s|han，二s|han。");
    assert_eq!(m.marks().len(), 2);
    m.insert("山", Kind::Type);
    assert_eq!(show(&m), "一山|，二山|。");
    assert!(m.marks().is_empty());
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
    assert_eq!(show(&m), "一|");
    assert!(m.marks().is_empty());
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
    let enter = |m: &mut Model| {
        m.newline();
    };
    check("- 山|脊", enter, "- 山\n- |脊");
    check("- a\n- |", enter, "- a\n|");
    check("  2. [x] a|", enter, "  2. [x] a\n  3. [ ] |");
    check("```\n- a|\n```", enter, "```\n- a\n|\n```");
    check("|- a", enter, "\n|- a");
}

#[test]
fn tab_shifts_items_and_selections() {
    check(
        "- a|",
        |m| {
            m.indent();
        },
        "  - a|",
    );
    check(
        "a|b",
        |m| {
            m.indent();
        },
        "a  |b",
    );
    check(
        "  <a\n\n b>",
        |m| {
            m.outdent();
        },
        "<a\n\nb>",
    );
}

#[test]
fn lines_move_copy_and_go() {
    check(
        "a\nb|\nc",
        |m| {
            m.move_lines(true);
        },
        "a\nc\nb|",
    );
    check(
        "a\nb|\nc",
        |m| {
            m.move_lines(false);
        },
        "b|\na\nc",
    );
    check(
        "a\nb|",
        |m| {
            m.move_lines(true);
        },
        "a\nb|",
    );
    check(
        "一|\nb|\nc",
        |m| {
            m.move_lines(true);
        },
        "c\n一|\nb|",
    );
    check(
        "一|\nb",
        |m| {
            m.duplicate_lines();
        },
        "一\n一|\nb",
    );
    check(
        "a|\nb\nc|",
        |m| {
            m.delete_lines();
        },
        "|b|",
    );
    check(
        "a|",
        |m| {
            m.delete_lines();
        },
        "|",
    );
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
    check(
        "<山> <b>",
        |m| {
            m.toggle_wrap("**");
        },
        "**<山>** **<b>**",
    );
    check(
        "**<山>**",
        |m| {
            m.toggle_wrap("**");
        },
        "<山>",
    );
}

#[test]
fn several_lines_paste_one_per_caret() {
    check(
        "|,|",
        |m| {
            m.paste("a\r\nb");
        },
        "a|,b|",
    );
    check(
        "|",
        |m| {
            m.paste("a\r\nb\u{7}");
        },
        "a\nb|",
    );
}

#[test]
fn the_limit_refuses_a_whole_edit() {
    let mut m = model("山|");
    m.limit = 5;
    assert!(!m.insert("水", Kind::Type));
    assert_eq!(show(&m), "山|");
    assert!(m.insert("ab", Kind::Type));
}

#[test]
fn folds_hide_a_section_follow_edits_and_open_for_a_caret() {
    let mut m = model("|# a\nx\n## b\ny\n\n# c\nz");
    m.toggle_fold(0);
    assert_eq!(m.next_line(0), Some(4));
    assert_eq!(m.previous_line(4), Some(0));
    assert_eq!((m.visible_index(5), m.visible_line(2)), (2, 5));
    m.insert("x\n", Kind::Other);
    // The heading moved down and is still folded.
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
    assert!(m.replace_all(""));
    assert_eq!(m.text(), "水  ab ");
}

#[test]
fn random_edits_always_undo() {
    // A fixed sequence, so a failure repeats.
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let start = "# 山\n- a **b**\n\n  水e\u{301}👩‍💻\n## c\nfoo foo";
    let mut m = model("|");
    m.load(start);
    for _ in 0..4000 {
        let len = m.text().len() + 1;
        match next(18) {
            0 => m.select_one(Selection::new(next(len), next(len))),
            1 => {
                let all = (0..3)
                    .map(|_| Selection::new(next(len), next(len)))
                    .collect();
                m.select(all, next(3));
            }
            2 => {
                m.newline();
            }
            3 => {
                m.delete(Motion::Left);
            }
            4 => {
                m.delete(Motion::WordRight);
            }
            5 => {
                m.indent();
            }
            6 => {
                m.outdent();
            }
            7 => {
                m.move_lines(next(2) == 0);
            }
            8 if len < 2000 => {
                m.duplicate_lines();
            }
            9 => {
                m.toggle_wrap("**");
            }
            10 => {
                m.compose("shan", Some(1..2));
            }
            11 => m.select_next(),
            12 => m.toggle_fold(next(m.line_count())),
            13 => {
                m.undo();
            }
            14 => {
                m.redo();
            }
            15 => m.go(Motion::WordLeft, next(2) == 0),
            16 => {
                m.commit();
            }
            _ => {
                m.insert("水 a", Kind::Type);
            }
        }
        assert_eq!(m.starts.len(), m.text.split('\n').count());
        for s in m.selections() {
            assert!(m.text.is_char_boundary(s.head) && m.text.is_char_boundary(s.anchor));
            assert!(!m.is_hidden(m.line_of(s.head)));
        }
    }
    let end = m.text().to_owned();
    while m.undo() {}
    assert_eq!(m.text(), start);
    while m.redo() {}
    assert_eq!(m.text(), end);
}

#[test]
fn chinese_words_stay_whole() {
    let mut m = model("远处的剪|影比近处的剪影更亮");
    m.select_next();
    m.select_next();
    assert_eq!(show(&m), "远处的<剪影>比近处的<剪影>更亮");
    let m = model("|橙色来自沙尘");
    let word = m.word_at("橙色来自".len());
    assert_eq!(&m.text()[word], "沙尘");
    // The end of a word still belongs to it.
    let m = model("|foo, bar");
    assert_eq!(m.word_at(3), 0..3);
}

fn concealed(text: &str) -> Model {
    let mut m = Model::new(true);
    m.conceal = Some(std::rc::Rc::new(|target: &str| target.starts_with('#')));
    m.load(text);
    m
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
    assert!(m.delete(Motion::Left));
    assert_eq!(m.text(), "山  水");
    assert!(m.undo());
    assert_eq!(m.text(), text);
    // Code shows everything, so nothing there moves as one.
    let code = concealed(&format!("```\n{link}\n```"));
    assert_eq!(code.target(4, Motion::Right), 5);
}

#[test]
fn replacing_never_touches_what_is_not_shown() {
    let mut m = concealed("abc [abc](#t=1&media=abc) abc");
    m.set_query("abc");
    assert_eq!(m.find.matches().len(), 3);
    assert!(m.replace_all("x"));
    assert_eq!(m.text(), "x [x](#t=1&media=abc) x");
}
