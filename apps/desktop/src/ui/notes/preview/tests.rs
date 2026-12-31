use super::{
    Block, Heading, Page, count,
    inline::{Mark, Rich, rich},
    outline, title,
};
use crate::ui::notes::Destination;
use std::time::{Duration, Instant};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// A short form of the page: marks as HTML-like tags, one block per line.
fn show(source: &str) -> String {
    let mut out = String::new();
    blocks(&Page::parse(source).blocks, 0, &mut out);
    out
}

fn blocks(list: &[Block], depth: usize, out: &mut String) {
    for block in list {
        let pad = "  ".repeat(depth);
        match block {
            Block::Heading(level, text) => *out += &format!("{pad}h{level} {}\n", tagged(text)),
            Block::Text(text) => *out += &format!("{pad}p {}\n", tagged(text)),
            Block::Code(text) => *out += &format!("{pad}code {text:?}\n"),
            Block::Rule => *out += &format!("{pad}rule\n"),
            Block::Picture { digest, caption } => {
                let digest = digest.as_deref().map_or("none", |d| &d[..1]);
                *out += &format!("{pad}picture {digest} {caption}\n");
            }
            Block::Table(rows) => {
                for row in rows {
                    let cells: Vec<_> = row.iter().map(tagged).collect();
                    *out += &format!("{pad}row {}\n", cells.join(" / "));
                }
            }
            Block::Quote(inner) => {
                *out += &format!("{pad}quote\n");
                blocks(inner, depth + 1, out);
            }
            Block::List { start, items } => {
                for item in items {
                    *out += &format!("{pad}item {start:?} {:?}\n", item.task);
                    blocks(&item.body, depth + 1, out);
                }
            }
        }
    }
}

fn tagged(rich: &Rich) -> String {
    let mut out = String::new();
    let mut at = 0;
    for (len, mark) in &rich.runs {
        let text = &rich.text[at..at + len];
        at += len;
        let Mark {
            bold,
            italic,
            strike,
            code,
            link,
            stamp,
        } = *mark;
        let tags: String = [
            (bold, 'b'),
            (italic, 'i'),
            (strike, 's'),
            (code, 'c'),
            (link, 'a'),
            (stamp, 't'),
        ]
        .iter()
        .filter_map(|(on, tag)| on.then_some(*tag))
        .collect();
        if tags.is_empty() {
            out += text;
        } else {
            out += &format!("<{tags}:{text}>");
        }
    }
    assert_eq!(at, rich.text.len(), "runs cover {:?}", rich.text);
    out
}

fn links(source: &str) -> Vec<(String, String)> {
    let rich = rich(source);
    rich.links
        .iter()
        .map(|l| (rich.text[l.range.clone()].to_owned(), l.target.clone()))
        .collect()
}

#[test]
fn blocks_are_told_apart() {
    let source = format!(
        "# 山谷\n一行\n二行\n\n标题二\n---\n- 顶\n  - 内\n\n    续\n- [x] 完\n- [ ] 未\n\n3. 三\n4. 四\n> 引\n> - 点\n\n***\n```rust\n# 不是标题\n\n  x\n```\n    缩进\n![帧](attachment:{A})\n尾"
    );
    assert_eq!(
        show(&source),
        "h1 山谷\np 一行\n二行\nh2 标题二\nitem None None\n  p 顶\n  item None None\n    p 内\n    p 续\nitem None Some(true)\n  p 完\nitem None Some(false)\n  p 未\nitem Some(3) None\n  p 三\nitem Some(3) None\n  p 四\nquote\n  p 引\n  item None None\n    p 点\nrule\ncode \"# 不是标题\\n\\n  x\"\ncode \"缩进\"\npicture a 帧\np 尾\n"
    );
}

#[test]
fn tables_keep_their_columns() {
    assert_eq!(
        show("| 镜头 | 光圈 |\n|:--|--:|\n| **35** | a\\|b | 多 |\n| 50 |\n后"),
        "row 镜头 / 光圈\nrow <b:35> / a|b\nrow 50\np 后\n"
    );
    // A row of dashes of another width is no table.
    assert_eq!(show("a | b\n---|---|---"), "p a | b\n---|---|---\n");
}

#[test]
fn inline_marks_nest_and_leave_the_rest_alone() {
    for (source, expected) in [
        ("**粗体。**后", "<b:粗体。>后"),
        ("***都***", "<bi:都>"),
        ("**a *b***", "<b:a ><bi:b>"),
        ("**a *b** c", "<b:a *b> c"),
        ("**foo*bar**", "<b:foo*bar>"),
        ("~~删 `*x*`~~", "<s:删 ><sc:*x*>"),
        ("``a`b``", "<c:a`b>"),
        ("a ` b", "a ` b"),
        ("snake_case_name _斜_", "snake_case_name <i:斜>"),
        ("2 * 3 * 4 ****", "2 * 3 * 4 ****"),
        ("\\*不\\* \\山", "*不* \\山"),
        ("*a [b* c](https://x)", "*a <a:b* c>"),
        ("[**粗**](https://x)", "<ba:粗>"),
        ("[空]() [x] [锚](#abc) ]", "[空]() [x] 锚 ]"),
        ("`[[不]]`", "<c:[[不]]>"),
    ] {
        assert_eq!(tagged(&rich(source)), expected, "{source}");
    }
}

#[test]
fn links_carry_the_target_the_editor_would_send() {
    let time = format!("#t=761000&media={A}");
    let point = format!("#p=5000,2500&media={A}");
    let source = format!(
        "[00:12:41.000]({time}) 见 [[光线笔记]]、[山脊]({time})、[位置 1]({point})、[网](https://x/a \"题\")、[01:12:41.500](#t=4361500)"
    );
    let found = links(&source);
    let expected = [
        ("12:41", time.as_str()),
        ("光线笔记", "光线笔记"),
        ("山脊", &time),
        ("位置 1", &point),
        ("网", "https://x/a"),
        ("1:12:41", "#t=4361500"),
    ];
    assert_eq!(found, expected.map(|(a, b)| (a.to_owned(), b.to_owned())),);
    assert!(matches!(
        found
            .iter()
            .map(|(_, t)| Destination::parse(t))
            .collect::<Option<Vec<_>>>()
            .unwrap()[..],
        [
            Destination::Time(_),
            Destination::Note(_),
            Destination::Time(_),
            Destination::Point(_),
            Destination::Web(_),
            Destination::Time(_),
        ]
    ));
}

#[test]
fn pictures_are_listed_once_in_order() {
    let source = format!(
        "![一](attachment:{B})字![二](attachment:{A})\n- ![](attachment:{B})\n> ![重[复]](attachment:{A})\n\n```\n![码](attachment:{A})\n```\n![坏](attachment:zz) ![外](https://x/y.jpg)"
    );
    assert_eq!(Page::parse(&source).pictures(), [B, A]);
    assert_eq!(
        show(&source),
        "picture b 一\np 字\npicture a 二\nitem None None\n  picture b \nquote\n  picture a 重[复]\ncode \"![码](attachment:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\"\npicture none 坏\np <a:外>\n"
    );
}

#[test]
fn a_title_is_the_first_heading_or_the_first_text() {
    for (source, expected) in [
        ("", ""),
        ("\n \n---\n```\n", ""),
        ("正文\n\n## **山谷** 的[黄昏](https://x) ##", "山谷 的黄昏"),
        ("```\n# 代码\n```\n题\n==", "题"),
        ("#\n# ![最亮](frames/1.png)", "最亮"),
        ("#标签", "#标签"),
        ("\n> - [x] **先做** `这个`\n别的", "先做 这个"),
        ("---\n12. 第十二", "第十二"),
        ("\r\n一\r\n二", "一"),
    ] {
        assert_eq!(title(source), expected, "{source:?}");
    }
    let time = format!("[00:01:00.120](#t=60120&media={A})");
    let frame = format!("![视频帧](attachment:{B})");
    assert_eq!(title(&format!("{time}\n{frame}\n\n{time} 山谷")), "山谷");
    assert_eq!(title(&format!("{frame}\n")), "视频帧");
    assert_eq!(title(&"山".repeat(200)), "山".repeat(80));
    let family = "👨‍👩‍👧";
    assert_eq!(
        title(&format!("{}{family}", "山".repeat(78))),
        "山".repeat(78)
    );
}

#[test]
fn an_outline_points_at_its_lines() {
    let source =
        "# 一\r\n\r\n~~~\n# 码\n~~~\n    # 缩进\n题\n二\n---\n####### 七\n###### 六 #\n> # 引\n";
    let found = outline(source);
    let heading = |level, text: &str, line: &str| Heading {
        level,
        text: text.to_owned(),
        offset: source.find(line).unwrap(),
    };
    assert_eq!(
        found,
        [
            heading(1, "一", "# 一"),
            heading(2, "题 二", "题"),
            heading(6, "六", "###### 六"),
        ]
    );
    let own = |target: &str| target.starts_with("#t=");
    assert_eq!(count(" 山 a\n\t谷", own), 3);
    assert_eq!(count("山 [01:00](#t=60000)\n[b](c)", own), 14);
}

#[test]
fn broken_input_never_panics() {
    let parts = [
        "[",
        "]",
        "(",
        ")",
        "![",
        "[[",
        "]]",
        "](",
        "*",
        "**",
        "_",
        "~~",
        "`",
        "``",
        "\\",
        "\n",
        "\r",
        " ",
        "\t",
        "    ",
        "#",
        "# ",
        "> ",
        "- ",
        "1. ",
        "|",
        "|-|",
        "---",
        "===",
        "```",
        "山",
        "👨‍👩‍👧",
        "a",
        "#t=1",
        "attachment:",
        "\"",
        "[x]",
    ];
    // A fixed sequence, so a failure can be repeated.
    let mut seed = 7u32;
    for _ in 0..20_000 {
        let mut source = String::new();
        for _ in 0..12 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            source += parts[(seed >> 16) as usize % parts.len()];
        }
        show(&source);
        for heading in outline(&source) {
            assert!(source.is_char_boundary(heading.offset), "{source:?}");
        }
        title(&source);
        for block in Page::parse(&source).blocks {
            if let Block::Text(text) = block {
                for link in &text.links {
                    assert!(!text.text[link.range.clone()].is_empty(), "{source:?}");
                }
            }
        }
    }
}

#[test]
fn the_largest_note_is_read_quickly() {
    const SIZE: usize = 256 * 1024;
    for unit in [
        "[00:12:41.000](#t=761000) 太阳落到**山脊**后面，见 [[光线笔记]]。\n",
        "- a\n",
        "> ",
        "- ",
        "1. ",
        "  - a\n",
        "[",
        "![",
        "[[",
        "[[#t=",
        "](",
        "[a](",
        "[a](b)",
        "![a",
        "*a ",
        "*a **b ",
        "a* ",
        "**a_b",
        "`a``b```",
        "~~",
        "|",
        "a|",
        "|a|\n|-|\n",
        "# ",
        "\\",
        "\t",
        "\n",
        "```\n",
        "a\n",
        "山",
    ] {
        for (head, tail) in [
            ("", ""),
            ("![", "](x)"),
            ("", ")"),
            ("", " \")"),
            ("", "]]"),
        ] {
            // The endings only matter to an open bracket.
            if !tail.is_empty() && !unit.contains('[') {
                continue;
            }
            let source = format!("{head}{}{tail}", unit.repeat(SIZE / unit.len()));
            assert_quick(&source, &format!("{head}{unit:?}{tail}"));
        }
    }
    // Captions inside captions.
    let deep = SIZE / 12;
    let source = format!(
        "{}{}{}",
        "![b".repeat(deep),
        "a".repeat(9999),
        "](x)".repeat(deep)
    );
    assert_quick(&source, "nested captions");
}

/// The best of three runs counts, and the limit leaves room for a busy machine.
/// Work that grows with the square of the length takes far longer than this.
fn assert_quick(source: &str, name: &str) {
    let mut best = Duration::MAX;
    for _ in 0..3 {
        let start = Instant::now();
        Page::parse(source);
        title(source);
        outline(source);
        best = best.min(start.elapsed());
        if best < Duration::from_secs(3) {
            return;
        }
    }
    panic!("{name} took {best:?}");
}
