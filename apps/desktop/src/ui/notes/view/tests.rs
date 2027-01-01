use super::{
    attempt,
    files::omitted,
    follow::destination,
    keep::{Waiting, pieces},
    progress::{Job, Progress},
    tabs::{Frame, Leave, carry, finish_frame, leave, neighbor, open_latest, step},
};
use crate::{
    profile::{ProfileClient, ProfileWorker},
    ui::notes::{Destination, store},
};
use futures::executor::block_on;
use iris_data::{ProfileMode, annotations::FrameIssue, db::DbError};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn test_worker() -> (tempfile::TempDir, ProfileWorker, ProfileClient) {
    let dir = tempfile::TempDir::new().unwrap();
    let worker = block_on(ProfileWorker::start(
        dir.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap();
    let client = worker.client();
    (dir, worker, client)
}

#[test]
fn closing_never_drops_text() {
    let fresh = Progress::opened(1, false, false);
    assert_eq!(leave(&fresh, true), Leave::Remove);

    // Typed and deleted again before anything was stored.
    let mut blank = Progress::opened(1, false, false);
    blank.edited(2);
    assert_eq!(leave(&blank, true), Leave::Remove);
    assert_eq!(leave(&blank, false), Leave::Save);

    // Emptying a saved note is an edit like any other.
    let mut emptied = Progress::opened(1, true, true);
    assert_eq!(leave(&emptied, false), Leave::Remove);
    emptied.edited(2);
    assert_eq!(leave(&emptied, true), Leave::Save);

    emptied.want(Job::Save);
    emptied.next();
    emptied.done(false);
    assert_eq!(leave(&emptied, true), Leave::Stay);
}

#[test]
fn tabs_wrap_around_and_closing_moves_to_a_neighbour() {
    assert_eq!(step(2, 3, false), 0);
    assert_eq!(step(0, 3, true), 2);
    assert_eq!(step(0, 1, true), 0);
    assert_eq!(neighbor(1, 2), Some(1));
    assert_eq!(neighbor(2, 2), Some(1));
    assert_eq!(neighbor(0, 0), None);
}

#[test]
fn a_dragged_tab_takes_the_place_it_is_dropped_on() {
    let moved = |from, to| {
        let mut tabs = vec!['a', 'b', 'c'];
        carry(&mut tabs, from, to);
        String::from_iter(tabs)
    };
    assert_eq!(moved(0, 1), "bac");
    assert_eq!(moved(0, 2), "bca");
    assert_eq!(moved(2, 0), "cab");
    assert_eq!(moved(1, 1), "abc");
    // Single-tab, empty, and out-of-bounds drops stay safe and unchanged.
    let mut single = vec!['a'];
    carry(&mut single, 0, 0);
    assert_eq!(single, ['a']);
    carry(&mut single, 0, 5);
    carry(&mut single, 5, 0);
    assert_eq!(single, ['a']);
    let mut empty = Vec::<char>::new();
    carry(&mut empty, 0, 0);
    assert!(empty.is_empty());
}

#[test]
fn omitted_reports_missing_and_damaged_attachments_separately() {
    assert_eq!(omitted(&[], true), None);
    let issues = [
        FrameIssue::Missing("11111111aaaa".into()),
        FrameIssue::Damaged("22222222bbbb".into()),
    ];
    let en = omitted(&issues, true).unwrap();
    assert!(en.contains("1 missing") && en.contains("1 damaged"));
    assert!(en.contains("11111111") && en.contains("22222222"));
    let zh = omitted(&issues, false).unwrap();
    assert!(zh.contains("缺失 1 张") && zh.contains("损坏 1 张"));
}

#[test]
fn read_only_failure_preserves_unsaved_text_without_busy_retries() {
    let (_dir, _worker, client) = test_worker();
    let pauses = AtomicUsize::new(0);
    let res: store::Result<()> = block_on(attempt(
        &client,
        |_| Err(DbError::ReadOnly),
        || {
            pauses.fetch_add(1, Ordering::SeqCst);
            std::future::ready(())
        },
    ));
    assert_eq!(res, Err(DbError::ReadOnly));
    assert_eq!(pauses.load(Ordering::SeqCst), 0);

    let mut progress = Progress::opened(1, true, true);
    progress.edited(2);
    progress.want(Job::Save);
    assert_eq!(progress.next(), Some(Job::Save));
    progress.done(false);
    assert!(progress.dirty() && progress.exposed() && progress.failed);
    assert_eq!(leave(&progress, false), Leave::Stay);
}

#[test]
fn links_lead_to_known_places_only() {
    let a = "a".repeat(64);
    assert!(matches!(
        destination(&format!("#t=5000&media={a}")),
        Some(Destination::Time { .. })
    ));
    assert!(matches!(
        destination(&format!("#p=1,2&media={a}")),
        Some(Destination::Point { .. })
    ));
    assert!(matches!(
        destination("https://example.com"),
        Some(Destination::Web(_))
    ));
    assert_eq!(destination("镜头笔记"), Some(Destination::Note("镜头笔记")));
    for target in [
        "file:///etc/hosts",
        "mailto:a@example.com",
        "x://y",
        "#t=x",
        " ",
    ] {
        assert_eq!(destination(target), None, "{target}");
    }
}

#[test]
fn a_flush_waits_for_kept_text_and_reports_what_is_only_in_memory() {
    let mut waiting = Waiting::default();
    assert_eq!(waiting.verdict(), Some(true));
    let (first, second) = (waiting.push("一".into()), waiting.push("二".into()));
    assert_eq!(waiting.verdict(), None);

    waiting.stored(first);
    assert!(waiting.failed(second));
    assert!(!waiting.failed(second), "said once, not on every try");
    assert_eq!(waiting.verdict(), Some(false));
    assert_eq!(waiting.text(second), Some("二"));

    // The next flush judges by a newer try, not by the old failure.
    waiting.ask_again();
    assert_eq!(waiting.verdict(), None);
    waiting.stored(second);
    assert_eq!(waiting.verdict(), Some(true));
}

#[test]
fn long_text_is_kept_whole_across_notes() {
    let text = "字a".repeat(50);
    let parts = pieces(&text, 10);
    assert!(parts.iter().all(|part| part.len() <= 10));
    assert_eq!(parts.concat(), text);
    assert_eq!(pieces(" 短\n", 10), [" 短\n"]);
    assert!(pieces("", 10).is_empty());
    // Limit smaller than a multibyte char still makes forward progress.
    assert_eq!(pieces("山谷", 1), ["山", "谷"]);
}

#[test]
fn a_failed_save_never_retracts_a_frame_queued_meanwhile() {
    use std::collections::VecDeque;
    let (sha_a, sha_b) = ("a".repeat(64), "b".repeat(64));
    let mk = |b: u8, s: &str| Frame {
        jpeg: Arc::new(vec![b]),
        sha: s.to_owned(),
    };
    let mut frames = VecDeque::from([mk(1, &sha_a), mk(2, &sha_b)]);
    assert_eq!(
        (finish_frame(&mut frames, None, false), frames.len()),
        (None, 2)
    );
    assert_eq!(finish_frame(&mut frames, Some(&sha_a), false), Some(sha_a));
    assert_eq!((frames.len(), frames[0].sha.as_str()), (1, sha_b.as_str()));
    assert_eq!(finish_frame(&mut frames, Some(&sha_b), true), None);
    assert!(frames.is_empty());
}

#[test]
fn opening_a_stale_draft_key_resolves_latest_draft_or_saved_note() {
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();

    let created = store::create(&db, NoteTarget::General).unwrap();
    store::checkpoint(&mut db, &created.work, "v1".into()).unwrap();
    let stale_key = store::list(&db, "").unwrap().rows[0].key;
    store::checkpoint(&mut db, &created.work, "v2".into()).unwrap();

    // Stale draft revision resolves directly to the newest checkpoint.
    let reopened = open_latest(&db, stale_key).unwrap();
    assert_eq!((reopened.text.as_str(), reopened.saved), ("v2", false));

    // After saving, the same stale draft key resolves to the saved note.
    store::save(&mut db, &created.work, "v3".into()).unwrap();
    let saved = open_latest(&db, stale_key).unwrap();
    assert_eq!((saved.text.as_str(), saved.saved), ("v3", true));
}

/// The profile refuses the job twice; the text goes along each time.
#[test]
fn a_busy_profile_is_asked_again_with_the_same_text() {
    let (_dir, _worker, client) = test_worker();
    let (tries, pauses, text) = (
        Arc::new(AtomicUsize::new(0)),
        AtomicUsize::new(0),
        "没提交的草稿".to_owned(),
    );
    let run = |refusals: usize| {
        tries.store(0, Ordering::SeqCst);
        pauses.store(0, Ordering::SeqCst);
        let (tries, text) = (tries.clone(), text.clone());
        let job = move |_: &mut iris_data::db::Database<'_>| -> store::Result<String> {
            if tries.fetch_add(1, Ordering::SeqCst) < refusals {
                Err(DbError::Busy)
            } else {
                Ok(text.clone())
            }
        };
        block_on(attempt(&client, job, || {
            pauses.fetch_add(1, Ordering::SeqCst);
            std::future::ready(())
        }))
    };
    assert_eq!(run(2).unwrap(), text);
    assert_eq!(pauses.load(Ordering::SeqCst), 2);
    assert!(matches!(run(usize::MAX), Err(DbError::Busy)));
}

pub(in crate::ui) fn bench_run<R>(prefix: &str, name: &str, iters: u32, mut f: impl FnMut() -> R) {
    use std::time::Instant;
    std::hint::black_box(f());
    let best = (0..3)
        .map(|_| {
            let s = Instant::now();
            (0..iters).for_each(|_| _ = std::hint::black_box(f()));
            s.elapsed()
        })
        .min()
        .unwrap();
    let per = best / iters;
    println!(
        "{prefix} {name:<42} {:>9.3} ms ({:>9} ns)",
        per.as_secs_f64() * 1000.0,
        per.as_nanos()
    );
}

#[test]
#[ignore = "benchmark"]
fn bench_reading_workloads() {
    use super::text::Reading;
    const SIZE: usize = 256 * 1024;
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let unit = format!(
        "## 章节 标题\n[00:12:41.000](#t=761000&media={a}) 太阳落到**山脊**后面，见 [[光线笔记]] 和 `code`。\n- [x] 要点 *一* ~~旧~~\n> 引用段落\n| 镜头 | 光圈 |\n|:--|--:|\n| **35** | 1.4 |\n![视频帧](attachment:{b})\n\n"
    );
    let realistic = unit.repeat(SIZE / unit.len());
    let headingless = "普通文字行，记录日常观察。\n".repeat(SIZE / 39);
    for (name, src) in [
        ("reading_of/realistic_256k", &realistic),
        ("reading_of/headingless_256k", &headingless),
    ] {
        bench_run("BENCH", name, 5, || Reading::of(src));
    }
}

#[test]
fn grapheme_clusters_and_bidi_controls_stay_safe_in_splits_filenames_and_omitted() {
    use super::text::file_name;
    let family = "👨‍👩‍👧";
    let text = format!("甲{family}乙{family}丙");
    let split = pieces(&text, 20);
    assert_eq!(split.concat(), text);
    assert!(
        split
            .iter()
            .all(|p| !p.starts_with('\u{200D}') && !p.ends_with('\u{200D}'))
    );
    assert_eq!(
        file_name(&format!("{}{family}", "a".repeat(58)), "笔记"),
        format!("{}.zip", "a".repeat(58))
    );
    let bidi_zip = file_name("report\u{202E}piz.exe", "笔记");
    assert!(!bidi_zip.contains('\u{202E}') && bidi_zip.ends_with(".zip"));
    assert!(
        omitted(&[FrameIssue::Damaged("山谷图片损坏第99号帧".into())], false)
            .unwrap()
            .contains("（山谷图片损坏第9）")
    );
}

#[test]
fn tab_step_handles_empty_or_stale_indices_and_reading_sync_index_matches_linear() {
    use super::text::Reading;
    use std::time::Duration;
    assert_eq!(
        [
            step(0, 0, false),
            step(0, 0, true),
            step(99, 3, false),
            step(99, 3, true)
        ],
        [0, 0, 1, 2]
    );
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let md = format!(
        "# 一\n[0:01](#t=1000&media={a}) [0:05](#t=5000&media={a})\n## 二\n[0:03](#t=3000) [0:02](#t=2000&media={b})\n### 三\n正文"
    );
    let reading = Reading::of(&md);
    for (ms, own, expected_ms) in [
        (500, true, None),
        (1000, true, Some(1000)),
        (2999, true, Some(1000)),
        (3500, true, Some(3000)),
        (3500, false, Some(1000)),
        (6000, true, Some(5000)),
        (1500, true, Some(1000)),
    ] {
        assert_eq!(
            reading.active_moment(Some(&a), own, Duration::from_millis(ms)),
            expected_ms.map(Duration::from_millis)
        );
    }
    for caret in [0, 3, md.find("## 二").unwrap(), md.len(), 2] {
        let linear = reading.outline.iter().rposition(|h| h.offset <= caret);
        assert_eq!(reading.section(caret), linear);
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_notes_deliverable_hotspots() {
    use super::text::{Piece, Reading};
    use crate::ui::notes::preview::{self, Page};
    use iris_app::resume::{ContentId, ContentRevision, MediaKey, ProfileId};
    use std::time::Duration;

    fn hot<R>(name: &str, iters: u32, f: impl FnMut() -> R) {
        bench_run("BENCH_HOTSPOT", name, iters, f);
    }

    let (da, db) = ("a".repeat(64), "b".repeat(64));
    let mut note_20k = String::with_capacity(900_000);
    for i in 0..4_000 {
        note_20k.push_str(&format!(
            "## 章节 {i}\n[00:12:41.000](#t={}&media={da}) 太阳落到**山脊**后面，见 [[光线笔记]] 和 `code`。\n- [x] 要点 *一* ~~旧~~\n> 引用段落 {i}\n\n",
            i * 1000
        ));
    }
    let plain_20k = "普通观察记录行，记录镜头与声音的细节。\n".repeat(20_000);
    let mut anchors_src = String::with_capacity(960_000);
    for i in 0..10_000u64 {
        let d = if i % 5 == 0 { &db } else { &da };
        anchors_src.push_str(&format!("[00:01:00](#t={}&media={d}) 锚点 {i}\n", i * 500));
    }
    anchors_src.push_str(&format!("[位置 1](#p=2500,5000&media={da})\n"));
    let body = "课堂讨论细节与镜头时间轴分析记录。\n".repeat(40);
    let same_name: Vec<_> = (0..5_000)
        .map(|i| format!("# 电影摄影课笔记\n第 {i} 讲重点摘要与光线对比\n{body}"))
        .collect();

    hot("1a_20k_headingless_title_outline", 5, || {
        (preview::title(&plain_20k), preview::outline(&plain_20k))
    });
    hot("1b_20k_note_reading_plus_page_parse", 3, || {
        (Reading::of(&note_20k), Page::parse(&note_20k))
    });
    let cached = Reading::of(&note_20k);
    hot("1c_20k_note_60_frames_uncached_vs_cached", 10, || {
        (0..60usize)
            .map(|f| cached.words + cached.section(f * 200).unwrap_or(0))
            .sum::<usize>()
    });

    let r10k = Reading::of(&anchors_src);
    let key = MediaKey {
        profile: ProfileId(1),
        content: ContentId(1),
        revision: ContentRevision(1),
    };
    let pt = Piece::Point(0.4, 0.6);
    hot("2a_10k_anchors_moments_and_point_insert", 20, || {
        let (m, cnt) = (r10k.moments(Some(&da), true), Some(r10k.point_count(&da)));
        (
            m.len(),
            pt.text_with_points(key, &da, cnt, &anchors_src, false)
                .unwrap()
                .len(),
        )
    });
    hot("2b_10k_anchors_2k_time_sync_lookups", 20, || {
        let _ = Destination::parse("#t=1000");
        (0..2_000u64).fold(0u64, |sum, tick| {
            let at = Duration::from_millis(tick * 2_500 + 250);
            let hit = r10k.active_moment(Some(&da), true, at);
            sum.wrapping_add(hit.map_or(0, |d| d.as_millis() as u64))
        })
    });
    hot("3_5k_same_name_disambiguations", 10, || {
        store::bench_twins(&same_name)
    });
}
