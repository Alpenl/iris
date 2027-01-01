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
            Block::Picture(digest, caption) => {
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
            Block::List(start, items) => {
                for (task, body) in items {
                    *out += &format!("{pad}item {start:?} {task:?}\n");
                    blocks(body, depth + 1, out);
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
        let tags: String = [
            (Mark::BOLD, 'b'),
            (Mark::ITALIC, 'i'),
            (Mark::STRIKE, 's'),
            (Mark::CODE, 'c'),
            (Mark::LINK, 'a'),
            (Mark::STAMP, 't'),
        ]
        .iter()
        .filter_map(|&(bit, tag)| mark.has(bit).then_some(tag))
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
    rich.links()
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
fn short_links_before_long_multibyte_text_keep_their_targets() {
    let source = format!("[时间](#t=12){}", "中".repeat(1000));
    assert_eq!(links(&source), [("时间".to_owned(), "#t=12".to_owned())]);
    let _ = super::title_and_excerpt(&source);
    let source = format!(
        "[一](#t=0009&media={A} \"原文\") [二](  #t=0&media={A}) [图](#p=1,2&media={A} \"地点\")"
    );
    let preview: Vec<_> = links(&source).into_iter().map(|l| l.1).collect();
    let editor: Vec<_> = iris_editor::links(&source)
        .into_iter()
        .map(|l| l.target)
        .collect();
    assert_eq!(
        preview,
        [
            format!("#t=0009&media={A}"),
            format!("#t=0&media={A}"),
            format!("#p=1,2&media={A}")
        ]
    );
    assert_eq!(editor, preview);
    assert!(editor.iter().all(|v| matches!(
        Destination::parse(v),
        Some(Destination::Time { .. } | Destination::Point { .. })
    )));
}

#[test]
fn malformed_or_overlong_titles_cannot_rebind_text_or_export_hidden_pictures() {
    use iris_app::resume::References;

    let long = format!(" \"{}\"", "中".repeat(701));
    for suffix in [" 漏掉引号", " \"题\"x", " \"半句", &long] {
        let source = format!(
            "[时](#t=10&media={A}{suffix}) [点](#p=1,2&media={A}{suffix}) ![帧](attachment:{A}{suffix})"
        );
        assert!(iris_editor::links(&source).is_empty());
        assert!(links(&source).is_empty());
        assert!(!show(&source).contains("picture "));
        let refs = References::read(&source);
        assert_eq!(refs.bind_times(|_| Some(B.into())), source);
        assert_eq!(refs.portable(Some(B)), source);
        assert!(refs.media.is_empty());
        assert_eq!(refs.frames().count(), 0);
    }

    let source = format!(
        "[错](#t=12 无效) [时]( #t=13&media={A}\t\"题 ) 续\" ) ![帧](attachment:{B} \"图 (1)\")"
    );
    let refs = References::read(&source);
    let editor = iris_editor::links(&source)
        .into_iter()
        .map(|l| l.target)
        .collect::<Vec<_>>();
    let preview = links(&source).into_iter().map(|l| l.1).collect::<Vec<_>>();
    assert_eq!(
        editor,
        [format!("#t=13&media={A}"), format!("attachment:{B}")]
    );
    assert_eq!(preview, editor);
    assert_eq!(refs.frames().collect::<Vec<_>>(), [B]);
    assert_eq!(refs.media, [Some(A.into())]);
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
            Destination::Time { .. },
            Destination::Note(_),
            Destination::Time { .. },
            Destination::Point { .. },
            Destination::Web(_),
            Destination::Time { .. },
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
    let parts: Vec<&str> = concat!(
        "[|]|(|)|![|[[|]]|](|*|**|_|~~|`|``|\\|\n|\r| |\t|    |",
        "#|# |> |- |1. |PIPE|PIPE-PIPE|---|===|```|山|👨‍👩‍👧|a|#t=1|attachment:|\"|[x]"
    )
    .split('|')
    .map(|s| match s {
        "PIPE" => "|",
        "PIPE-PIPE" => "|-|",
        other => other,
    })
    .collect();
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
                for link in text.links() {
                    assert!(!text.text[link.range.clone()].is_empty(), "{source:?}");
                }
            }
        }
    }
}

#[test]
fn the_largest_note_is_read_quickly() {
    const SIZE: usize = 256 * 1024;
    let units = concat!(
        "[00:12:41.000](#t=761000) 太阳落到**山脊**后面，见 [[光线笔记]]。\n\0",
        "- a\n\0> \0- \01. \0  - a\n\0[\0![\0[[\0[[#t=\0](\0[a](\0[a](b)\0![a\0",
        "*a \0*a **b \0a* \0**a_b\0`a``b```\0~~\0|\0a|\0|a|\n|-|\n\0# \0\\\0\t\0\n\0```\n\0a\n\0山"
    )
    .split('\0');
    for unit in units {
        for (head, tail) in [
            ("", ""),
            ("![", "](x)"),
            ("", ")"),
            ("", " \")"),
            ("", "]]"),
        ] {
            if !tail.is_empty() && !unit.contains('[') {
                continue;
            }
            let source = format!("{head}{}{tail}", unit.repeat(SIZE / unit.len()));
            assert_quick(&source, &format!("{head}{unit:?}{tail}"));
        }
    }
    let deep = SIZE / 12;
    let nested = format!(
        "{}{}{}",
        "![b".repeat(deep),
        "a".repeat(9999),
        "](x)".repeat(deep)
    );
    assert_quick(&nested, "nested captions");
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

#[test]
fn count_matches_non_whitespace_across_unicode_and_pathological_brackets() {
    let own = |target: &str| target.starts_with("#t=");
    // Exact match to `char::is_whitespace` across every BMP codepoint (including
    // vertical tab 0x0B, NEL 0x85, NBSP 0xA0, Ogham 0x1680, U+2000..205F, U+3000)
    // plus supplementary emoji, and wiki-links following unclosed `[` or `](`.
    let all_bmp: String = (0u32..=0xFFFF).filter_map(char::from_u32).collect();
    let expected_bmp = all_bmp.chars().filter(|c| !c.is_whitespace()).count();
    assert_eq!(count(&all_bmp, |_| false), expected_bmp);
    for sample in [
        "山\u{00A0}谷\u{3000}a\u{2003}🍀\x0b\t\r\n[01:00](#t=60000)",
        "[foo [[#t=60000]]",
        "[foo](bar [[#t=60000]]",
        "[[#t=1000]] [unclosed [[#t=2000]] [ok](#t=3000)",
        "[[[a]]] [a[b](#t=1000) [[#t=2000]]",
    ] {
        let shown = sample.chars().filter(|c| !c.is_whitespace()).count();
        let hidden: usize = sample
            .lines()
            .flat_map(iris_editor::links)
            .filter(|l| own(&l.target))
            .map(|l| l.target.chars().count() + 2)
            .sum();
        assert_eq!(
            count(sample, own),
            shown.saturating_sub(hidden),
            "{sample:?}"
        );
    }
    // 256 KiB of unclosed `[` stays strictly O(N).
    let brackets = "[".repeat(256 * 1024);
    let start = Instant::now();
    assert_eq!(count(&brackets, own), 256 * 1024);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn title_and_outline_match_independent_passes() {
    for source in [
        "",
        "正文\n\n## **山谷** 的[黄昏](https://x) ##\n### 尾",
        "第一行\n第二行\n---\n\n普通段",
        "```\n# 码\n```\n- 项\n> # 引\n实际文字",
        "![图](attachment:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\n",
    ] {
        assert_eq!(
            super::title_and_outline(source),
            (title(source), outline(source)),
            "{source:?}"
        );
    }
    // Escaped pipe and trailing double-bar edge cases in tables.
    assert_eq!(
        show("a | b ||\n---|---|---\n1 | 2 | 3\n"),
        "row a / b / \nrow 1 / 2 / 3\n"
    );
}

#[test]
fn unclosed_link_never_swallows_timestamp_and_balanced_parens_work() {
    let url = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
    let found = links(&format!(
        "[broken](not_closed   [00:12.000](#t=12000) [Rust]({url})"
    ));
    assert_eq!(
        found,
        [
            ("00:12".into(), "#t=12000".into()),
            ("Rust".into(), url.into())
        ]
    );
    for invalid in [
        "attachment:",
        "attachment:zz",
        "attachment:../etc/passwd",
        "https://",
        "http://   ",
        "https://example.com/\u{202E}evil",
        "note\u{202E}spoof",
    ] {
        assert_eq!(Destination::parse(invalid), None, "{invalid:?}");
    }
    assert_eq!(
        Destination::parse(&format!("attachment:{A}")),
        Some(Destination::Picture(A))
    );
}

#[test]
fn fenced_code_and_empty_or_tabbed_tasks_never_pollute_title_or_excerpt() {
    use super::{excerpt, title_and_excerpt};
    let fenced = "```rust\n# 内部代码\nlet x = 1;\n```\n真正的正文\n补充说明";
    assert_eq!(title(fenced), "真正的正文");
    assert_eq!(excerpt(fenced, "真正的正文"), "补充说明");
    assert_eq!(
        title_and_excerpt("# 标题\n```sh\nrm -rf /\n```\n安全摘要"),
        ("标题".into(), "安全摘要".into())
    );
    assert_eq!(
        title_and_excerpt("# 标题\n标题\n后续正文"),
        ("标题".into(), "后续正文".into())
    );
    assert_eq!(title("- [x]\n- [ ]\t实际任务"), "实际任务");
    let custom_own = |t: &str| t.starts_with("#t=");
    assert_eq!(count("山谷 [[#t=1000   ]]", custom_own), 4);
    assert_eq!(count("山谷 [00:01](#t=1000   )", custom_own), 9);
}

#[test]
#[ignore = "benchmark"]
fn bench_preview_workloads() {
    use super::excerpt;
    use crate::ui::notes::view::tests::bench_run;
    const SIZE: usize = 256 * 1024;
    let own =
        |t: &str| t.starts_with("#t=") || t.starts_with("#p=") || t.starts_with("attachment:");
    let unit = format!(
        "## 章节 标题\n[00:12:41.000](#t=761000&media={A}) 太阳落到**山脊**后面，见 [[光线笔记]] 和 `code`。\n- [x] 要点 *一* ~~旧~~\n> 引用段落\n| 镜头 | 光圈 |\n|:--|--:|\n| **35** | 1.4 |\n![视频帧](attachment:{B})\n\n"
    );
    let realistic = unit.repeat(SIZE / unit.len());
    let r_title = title(&realistic);
    let plain = "a\n".repeat(SIZE / 2);
    let (delims, table, pipes, brackets) = (
        "*a **b ".repeat(SIZE / 7),
        "|a|\n|-|\n".repeat(SIZE / 8),
        "a|".repeat(SIZE / 2),
        "[".repeat(SIZE),
    );
    let deep = SIZE / 12;
    let nested = format!(
        "{}{}{}",
        "![b".repeat(deep),
        "a".repeat(9999),
        "](x)".repeat(deep)
    );
    let cjk = "山".repeat(SIZE / "山".len());
    let all = |s: &str| (Page::parse(s), title(s), outline(s));

    bench_run("BENCH", "realistic_256k/parse", 5, || {
        Page::parse(&realistic)
    });
    bench_run("BENCH", "realistic_256k/title", 5, || title(&realistic));
    bench_run("BENCH", "realistic_256k/excerpt", 5, || {
        excerpt(&realistic, &r_title)
    });
    bench_run("BENCH", "realistic_256k/outline", 5, || outline(&realistic));
    bench_run("BENCH", "realistic_256k/count", 5, || {
        count(&realistic, own)
    });
    bench_run("BENCH", "headingless_256k/title", 5, || title(&plain));
    bench_run("BENCH", "headingless_256k/outline", 5, || outline(&plain));
    bench_run("BENCH", "headingless_256k/parse", 5, || Page::parse(&plain));
    for (name, src) in [
        ("delims_256k/parse+title+outline", delims.as_str()),
        ("table_256k/parse+title+outline", table.as_str()),
        ("pipes_256k/parse+title+outline", pipes.as_str()),
        ("brackets_256k/parse+title+out", brackets.as_str()),
        ("nested_cap_256k/parse+t+o", nested.as_str()),
    ] {
        bench_run("BENCH", name, 3, || all(src));
    }
    bench_run("BENCH", "cjk_256k/parse+title+out+count", 3, || {
        (all(&cjk), count(&cjk, own))
    });
}
