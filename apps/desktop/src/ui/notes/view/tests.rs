use super::{
    attempt,
    files::omitted,
    follow::destination,
    keep::{Waiting, pieces},
    progress::{Job, Progress},
    tabs::{FlushState, FlushWaiter, Frame, Leave, finish_frame, leave, neighbor, step},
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
    assert!(progress.dirty() && progress.exposed() && progress.failed());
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
        revision: u64::from(b),
        inserted: 0..0,
    };
    let mut frames = VecDeque::from([mk(1, &sha_a), mk(2, &sha_b)]);
    assert!(finish_frame(&mut frames, None, false, &mut []).is_none());
    assert_eq!(frames.len(), 2);
    let failed = finish_frame(&mut frames, Some(&sha_a), false, &mut []).unwrap();
    assert_eq!(failed.sha, sha_a);
    assert_eq!((frames.len(), frames[0].sha.as_str()), (1, sha_b.as_str()));
    assert!(finish_frame(&mut frames, Some(&sha_b), true, &mut []).is_none());
    assert!(frames.is_empty());
}

#[test]
fn wiki_links_resolve_a_single_live_title_without_choosing_between_twins() {
    use super::follow::{Named, named};
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let one = store::create(&db, NoteTarget::General).unwrap();
    let two = store::create(&db, NoteTarget::General).unwrap();
    let key = store::checkpoint(&mut db, &one.work, "# Étude".into()).unwrap();
    let rows = store::list(&db, "").unwrap().rows;
    let tabs = [(key, "Étude", 7)];
    assert_eq!(named("étude", tabs.into_iter(), &rows), Named::Tab(7));
    assert_eq!(
        named("étude", std::iter::empty(), &rows),
        Named::Row(rows[0].key)
    );
    assert_eq!(
        named("étude", [(key, "新标题", 7)].into_iter(), &rows),
        Named::Missing
    );
    store::save(&mut db, &two.work, "# ÉTUDE".into()).unwrap();
    let rows = store::list(&db, "").unwrap().rows;
    assert_eq!(named(" Étude ", tabs.into_iter(), &rows), Named::Ambiguous);
    assert_eq!(named("étude", std::iter::empty(), &rows), Named::Ambiguous);
}

#[test]
fn stale_rows_follow_the_selected_window_through_a_conflict_copy() {
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let base = store::create(&db, NoteTarget::General).unwrap();
    let id = store::save(&mut db, &base.work, "原稿".into()).unwrap().id;
    let one = store::open(&db, store::Key::Saved(id)).unwrap();
    let two = store::open(&db, store::Key::Saved(id)).unwrap();
    store::checkpoint(&mut db, &one.work, "甲".into()).unwrap();
    let first = store::list(&db, "").unwrap().rows[0].key;
    store::checkpoint(&mut db, &one.work, "甲二".into()).unwrap();
    store::checkpoint(&mut db, &two.work, "乙".into()).unwrap();
    let second = store::list(&db, "").unwrap().rows[0].key;
    assert_eq!(store::open(&db, first.latest()).unwrap().text, "甲二");
    store::save(&mut db, &two.work, "乙定稿".into()).unwrap();
    assert_eq!(store::open(&db, second.latest()).unwrap().text, "乙定稿");
    let copy = store::save(&mut db, &one.work, "甲定稿".into()).unwrap();
    assert!(copy.copied);
    drop((one, two, db));
    let db = Database::open(&profile).unwrap();
    assert_eq!(store::open(&db, first.latest()).unwrap().text, "甲定稿");
    assert_eq!(store::open(&db, second.latest()).unwrap().text, "乙定稿");
    assert_eq!(db.note(copy.id).unwrap().conflict_of(), Some(id));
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
    let reopened = store::open(&db, stale_key.latest()).unwrap();
    assert_eq!(
        (reopened.text.as_str(), reopened.key.saved()),
        ("v2", false)
    );

    // After saving, the same stale draft key resolves to the saved note.
    store::save(&mut db, &created.work, "v3".into()).unwrap();
    let saved = store::open(&db, stale_key.latest()).unwrap();
    assert_eq!((saved.text.as_str(), saved.key.saved()), ("v3", true));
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
    assert_eq!(
        reading.moments(Some(&a), true),
        [1000, 3000, 5000].map(Duration::from_millis)
    );
    assert_eq!(
        reading.moments(Some(&a), false),
        [1000, 5000].map(Duration::from_millis)
    );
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
    hot("2b_4k_headings_2k_section_sync_lookups", 20, || {
        let _ = Destination::parse("#t=1000");
        (0..2_000usize).fold(0usize, |sum, tick| {
            let caret = (tick * 450) % note_20k.len().max(1);
            sum.wrapping_add(cached.section(caret).unwrap_or(0))
        })
    });
    hot("3_5k_same_name_disambiguations", 10, || {
        store::bench_twins(&same_name)
    });
}

#[test]
fn a_corrupt_original_save_failure_during_flush_still_checkpoints_newer_text() {
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;
    use std::fs;

    // 1. Real profile + saved note whose original .md is corrupted externally (S3).
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let created = store::create(&db, NoteTarget::General).unwrap();
    let saved = store::save(&mut db, &created.work, "原稿".into()).unwrap();
    let opened = store::open(&db, store::Key::Saved(saved.id)).unwrap();
    let works = profile.works_dir().unwrap();
    for entry in fs::read_dir(&works).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "md") {
            fs::write(&path, "corrupted-by-external-writer").unwrap();
        }
    }

    // 2. Simulate in-flight Job::Save(rev=2) while user types rev=3 and flush() starts.
    let mut progress = Progress::opened(1, true, true);
    progress.edited(2);
    progress.want(Job::Save);
    assert_eq!(progress.next(), Some(Job::Save));
    // User types new text while Job::Save is in flight, then flush() starts.
    progress.edited(3);
    progress.clear_failure();
    assert!(!progress.settled());

    // 3. In-flight Job::Save fails with DbError::Corrupt on the real Database
    //    after committing a draft checkpoint for rev=2.
    let err = store::save(&mut db, &opened.work, "原稿+A".into())
        .err()
        .unwrap();
    assert_eq!(err.error, DbError::Corrupt);
    assert!(err.kept.is_some());
    progress.done_with_checkpoint();
    assert!(progress.failed());
    assert_eq!(leave(&progress, false), Leave::Stay);

    // 4. answer_flushes MUST still dispatch Job::Keep for the exposed rev=3 text!
    assert!(
        progress.needs_keep(),
        "Job::Save failure must not block answer_flushes from dispatching Job::Keep"
    );
    progress.want(Job::Keep);
    assert_eq!(progress.next(), Some(Job::Keep));

    // 5. SQLite NoteDrafts checkpoint safely persists "原稿+A+B" despite corrupt .md,
    //    and reopening the profile recovers the exact new text.
    store::checkpoint(&mut db, &opened.work, "原稿+A+B".into()).unwrap();
    progress.done(true);
    assert!(!progress.exposed() && !progress.needs_keep() && progress.dirty());
    drop((opened, db));

    let reopened_db = Database::open(&profile).unwrap();
    let rows = store::list(&reopened_db, "").unwrap().rows;
    assert_eq!(rows.len(), 1);
    let recovered = store::open(&reopened_db, rows[0].key.latest()).unwrap();
    assert_eq!(recovered.text, "原稿+A+B");
}

#[test]
fn flush_waits_for_pending_insertions_creations_tabs_and_reports_failures() {
    let settled_clean = FlushState {
        pending_insertions: 0,
        pending_creates: 0,
        tabs_settled: true,
        any_exposed: false,
        waiting: Some(true),
    };
    assert_eq!(settled_clean.verdict(false), Some(true));

    // Pending insertions (e.g. awaiting digest or note creation) must hold flush open.
    assert_eq!(
        FlushState {
            pending_insertions: 1,
            ..settled_clean
        }
        .verdict(false),
        None
    );

    // Pending create_note (e.g. Piece::Excerpt / Piece::Page / insert-triggered) must hold flush open.
    assert_eq!(
        FlushState {
            pending_creates: 1,
            ..settled_clean
        }
        .verdict(false),
        None
    );

    // In-flight tab jobs or unattached frames must hold flush open.
    assert_eq!(
        FlushState {
            tabs_settled: false,
            ..settled_clean
        }
        .verdict(false),
        None
    );

    // In-flight kept text (Waiting) must hold flush open.
    assert_eq!(
        FlushState {
            waiting: None,
            ..settled_clean
        }
        .verdict(false),
        None
    );

    // Any exposed tab, failed waiting write, or failed capture/create during flush reports false.
    assert_eq!(
        FlushState {
            any_exposed: true,
            ..settled_clean
        }
        .verdict(false),
        Some(false)
    );
    assert_eq!(
        FlushState {
            waiting: Some(false),
            ..settled_clean
        }
        .verdict(false),
        Some(false)
    );
    assert_eq!(settled_clean.verdict(true), Some(false));
}

#[test]
fn a_failed_frame_never_erases_user_edits_or_other_copies_of_the_same_image() {
    let sha = "a".repeat(64);
    let fragment = format!("[00:10](#t=10000)\n![视频帧](attachment:{sha})\n");
    let other = format!("![历史图](attachment:{sha})\n");
    let frame = Frame {
        jpeg: Arc::new(vec![]),
        sha: sha.clone(),
        revision: 7,
        inserted: other.len()..other.len() + fragment.len(),
    };
    let doc = format!("{other}{fragment}{other}");
    let mut cleaned = doc.clone();
    cleaned.replace_range(frame.retraction(&doc, 7, false).unwrap(), "");
    assert_eq!(cleaned, format!("{other}[00:10](#t=10000)\n{other}"));

    let edited = doc.replace("视频帧", "我的批注");
    let duplicated = format!("{doc}![我的副本](attachment:{sha})");
    let removed = format!("{other}{other}");
    for changed in [edited, duplicated, removed] {
        assert_eq!(frame.retraction(&changed, 8, false), None);
    }
    assert_eq!(frame.retraction(&doc, 7, true), None);
}

#[test]
fn attach_failure_retracts_broken_frame_reference_before_drive_or_flush() {
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;
    use std::collections::VecDeque;

    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let created = store::create(&db, NoteTarget::General).unwrap();

    // Oversized JPEG exceeds IMAGE_LIMIT (4 MiB) and triggers DbError::Limit in store::attach.
    let oversized = vec![0xFFu8; 4 * 1024 * 1024 + 16];
    let sha =
        iris_base::text::hex_encode(&iris_base::fs_util::new_file::content_sha256(&oversized));
    let mut doc = format!("[00:10](#t=10000)\n![视频帧](attachment:{sha})\n");
    let mut frames = VecDeque::from([Frame {
        jpeg: Arc::new(oversized.clone()),
        sha: sha.clone(),
        revision: 2,
        inserted: 0..doc.len(),
    }]);
    let (waiter, answer) = FlushWaiter::channel();
    let (second, second_answer) = FlushWaiter::channel();
    let mut flushes = vec![waiter, second];
    let mut progress = Progress::opened(1, false, false);
    progress.edited(2);
    progress.start(Job::Keep);
    // User presses Cmd+S while attach is in flight.
    progress.want(Job::Save);

    // 1. store::attach fails with Limit; synchronous retract removes attachment:<sha>
    //    and advances Progress BEFORE drive() dispatches the queued Job::Save.
    assert_eq!(
        store::attach(&mut db, &created.work, doc.clone(), &oversized),
        Err(DbError::Limit)
    );
    progress.done(false);
    let frame = finish_frame(&mut frames, Some(&sha), false, &mut flushes).unwrap();
    let range = frame
        .retraction(&doc, 2, false)
        .expect("broken attachment reference present");
    doc.replace_range(range, "");
    assert!(!doc.contains(&format!("attachment:{sha}")));
    assert!(doc.contains("[00:10](#t=10000)"));
    assert!(progress.edited(3));
    progress.want(Job::Keep); // Save still outranks Keep.

    // 2. Subsequent drive() dispatches Job::Save with clean retracted text (rev 3).
    assert_eq!(progress.next(), Some(Job::Save));
    let saved = store::save(&mut db, &created.work, doc.clone()).unwrap();
    progress.done(true);
    assert!(!progress.dirty() && !progress.exposed() && frames.is_empty());
    let persisted = db.note(saved.id).unwrap();
    assert!(!persisted.markdown().contains("attachment:"));
    assert!(persisted.markdown().contains("[00:10](#t=10000)"));

    // All concurrent exits must see the attachment failure even though the
    // retracted text was saved successfully. A new request can retry.
    let state = FlushState {
        pending_insertions: 0,
        pending_creates: 0,
        tabs_settled: progress.settled() && frames.is_empty(),
        any_exposed: progress.exposed(),
        waiting: Some(true),
    };
    state.answer(&mut flushes);
    assert!(flushes.is_empty());
    assert!(!block_on(answer).unwrap());
    assert!(!block_on(second_answer).unwrap());
    let (retry, retried) = FlushWaiter::channel();
    flushes.push(retry);
    state.answer(&mut flushes);
    assert!(block_on(retried).unwrap());
}

#[test]
fn revert_reloads_latest_saved_text_without_conflict_copies_and_fails_closed_on_corrupt_original() {
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;

    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();

    let created = store::create(&db, NoteTarget::General).unwrap();
    let saved = store::save(&mut db, &created.work, "v1".into()).unwrap();
    let tab_a = store::open(&db, store::Key::Saved(saved.id)).unwrap();
    let tab_b = store::open(&db, store::Key::Saved(saved.id)).unwrap();

    // Another session advances the saved note to v2 while tab_a has local unsaved edits.
    store::save(&mut db, &tab_b.work, "v2 from other session".into()).unwrap();
    let reverted = store::revert(&mut db, &tab_a.work).unwrap();
    assert_eq!(reverted.key, store::Key::Saved(saved.id));
    assert_eq!(reverted.text, "v2 from other session");
    // No conflict copy was created!
    assert_eq!(db.search_notes("").unwrap().matches, [saved.id]);

    // Read-only profile still reverts cleanly without trying to write.
    drop((tab_a, tab_b, reverted, db));
    let mut ro = Database::open_read_only(&profile).unwrap();
    let ro_tab = store::open(&ro, store::Key::Saved(saved.id)).unwrap();
    let ro_reverted = store::revert(&mut ro, &ro_tab.work).unwrap();
    assert_eq!(ro_reverted.text, "v2 from other session");
    drop((ro_tab, ro_reverted, ro));

    // S3 corrupt original: revert fails closed with DbError::Corrupt without writing a draft or conflict copy.
    let mut db = Database::open_current(&profile).unwrap();
    let tab_c = store::open(&db, store::Key::Saved(saved.id)).unwrap();
    let works = profile.works_dir().unwrap();
    let md = works
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| std::fs::read_to_string(p).is_ok_and(|s| s == "v2 from other session"))
        .unwrap();
    std::fs::write(&md, "tampered").unwrap();
    assert_eq!(
        store::revert(&mut db, &tab_c.work).err(),
        Some(DbError::Corrupt)
    );
    assert!(db.drafts().unwrap().open.is_empty());

    // Guard check: revert only applies when tab is idle, not closing/damaged, and revision matches.
    use super::tabs::revert_may_apply;
    assert!(revert_may_apply(true, false, false, 7, 7));
    assert!(!revert_may_apply(false, false, false, 7, 7));
    assert!(!revert_may_apply(true, true, false, 7, 7));
    assert!(!revert_may_apply(true, false, true, 7, 7));
    assert!(!revert_may_apply(true, false, false, 8, 7));
}

#[test]
fn failed_save_on_corrupt_original_returns_committed_draft_key_and_updates_progress() {
    use iris_data::{Profile, db::Database};
    use iris_plugin_host::highlights::NoteTarget;
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();

    let created = store::create(&db, NoteTarget::General).unwrap();
    let saved = store::save(&mut db, &created.work, "原稿".into()).unwrap();
    let mut tab_key = store::open(&db, store::Key::Saved(saved.id)).unwrap().key;
    let opened = store::open(&db, store::Key::Saved(saved.id)).unwrap();
    assert_eq!(tab_key, store::Key::Saved(saved.id));

    // Externally corrupt the saved .md original before 800ms debounce, then press Cmd+S.
    let works = profile.works_dir().unwrap();
    let md = works
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| std::fs::read_to_string(p).is_ok_and(|s| s == "原稿"))
        .unwrap();
    std::fs::write(&md, "corrupted").unwrap();

    let mut progress = Progress::opened(1, true, true);
    progress.edited(2);
    progress.want(Job::Save);
    assert_eq!(progress.next(), Some(Job::Save));

    let err = store::save(&mut db, &opened.work, "修改后的正文".into())
        .err()
        .unwrap();
    assert_eq!(err.error, DbError::Corrupt);
    let kept_key = err
        .kept
        .expect("committed NoteDrafts(Open) key must be returned on corrupt-original failure");
    tab_key = kept_key;
    progress.done_with_checkpoint();

    // Sidebar draft row matches `tab_key` so clicking it reuses the existing damaged tab.
    let rows = store::list(&db, "").unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key.latest(), tab_key);
    assert!(progress.failed() && progress.dirty() && !progress.exposed());

    // Normal control: a later edit marks the tab exposed again so flush checkpoints it.
    assert!(progress.edited(3));
    assert!(progress.exposed() && progress.needs_keep());
}
