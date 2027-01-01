use iris_app::{LocalBatch, LocalInput, Player, State, playlist::*, resume::*, shortcuts::*};
use iris_base::net::{http_auth::*, loopback_http::parse_http_request};
use iris_core::{ProfileMode, library::*};
use std::{
    hint::black_box,
    path::PathBuf,
    time::{Duration, Instant},
};

macro_rules! b {
    ($name:literal => $body:expr) => {{
        let t0 = Instant::now();
        let out = black_box($body);
        println!("BENCH_{}: {:?} ({out:?})", $name, t0.elapsed());
    }};
}

#[test]
#[ignore]
fn measure_hotspots() {
    let mut clean = Vec::with_capacity(1_000);
    let mut mixed = Vec::with_capacity(1_000);
    for i in 0..1_000 {
        let c = if i % 3 == 0 {
            format!("https://cdn.example.com/media/ep_{i:04}.mp4?page=3&quality=1080p")
        } else {
            format!("https://cdn.example.com/media/season01/episode_{i:04}.mp4")
        };
        let m = if i % 10 == 0 {
            format!(
                "https://alice:s3cret@nas.example.com/dav/ep_{i:04}.mp4?token=abc{i}&page=2#t=10"
            )
        } else {
            c.clone()
        };
        clean.push(c);
        mixed.push(m);
    }
    b!("URL_REDACT_CLEAN_100K" => (0..100).flat_map(|_| &clean).map(|u| black_box(redact_url_credentials_cow(black_box(u))).len()).sum::<usize>());
    b!("URL_REDACT_COW_100K" => (0..100).flat_map(|_| &mixed).map(|u| black_box(redact_url_credentials_cow(black_box(u))).len()).sum::<usize>());
    b!("URL_REDACT_OWNED_100K" => (0..100).flat_map(|_| &mixed).map(|u| black_box(redact_url_credentials(black_box(u))).len()).sum::<usize>());

    let req = b"GET /stream/seg_0001.ts HTTP/1.1\r\nHost: 127.0.0.1:18420\r\nRange: bytes=0-65535\r\n\r\n";
    b!("LOOPBACK_PARSE_100K" => (0..100_000).filter(|_| parse_http_request(black_box(req), "127.0.0.1:18420").is_ok()).count());

    let p = ProfileId(1);
    let key = |i| MediaKey {
        profile: p,
        content: ContentId(i),
        revision: ContentRevision(1),
    };
    let mut pl = Playlist::new(p, PlaylistId(1), "Bench".into()).unwrap();
    pl.insert_before(
        pl.version(),
        None,
        (1..=10_000).map(|i| Track::from(key(i))).collect(),
    )
    .unwrap();
    let sels: Vec<_> = (0..10_000).map(|i| pl.select(i).unwrap()).collect();
    b!("PLAYLIST_GET_50K" => (0..5).flat_map(|_| &sels).map(|&s| pl.get(black_box(s)).unwrap().media.content.0).fold(0u64, u64::wrapping_add));
    b!("PLAYLIST_MOVE_1K" => for _ in 0..1_000 { pl.move_before(pl.select(9_999).unwrap(), Some(pl.rows()[0].id)).unwrap(); });
    let sels: Vec<_> = (0..10_000).map(|i| pl.select(i).unwrap()).collect();
    let mut p_pl = Player::default();
    let _ = p_pl.play_playlist(&pl, sels[0]).unwrap();
    b!("PLAY_PLAYLIST_SWITCH_10K" => sels.iter().filter(|&&s| p_pl.play_playlist(&pl, black_box(s)).is_ok()).count());

    let entries = (1..=50_000u64).map(|i| {
        let title = format!("电影_Episode_{i:05}.mkv");
        let path = PathBuf::from(format!("/media/{title}"));
        let f = LocalFile {
            path,
            object: Some((1, i)),
            digest: [0; 32],
            captured: Some(i as i64),
        };
        Entry {
            key: key(i),
            location: Location::Local(f),
            title,
            available: true,
            favorite: i % 10 == 0,
            bookmarked: false,
            last_opened: Some(i),
        }
    });
    let lib = Library::restore(p, entries).unwrap();
    let qs = ["episode_49999", "第99999集", "EPISODE_2500", "电影_ep_none"];
    b!("LIBRARY_SEARCH_4x50K" => qs.into_iter().map(|q| lib.search(Scope::Local, black_box(q), Filter::All, Sort::Name, false).len()).sum::<usize>());
    b!("LIBRARY_SORT_RECENT_50K" => lib.search(Scope::Local, "", Filter::All, Sort::Recent, true).len());

    let sha = "a5".repeat(32);
    let mut md = String::with_capacity(50_000 * 48);
    for i in 0..50_000 {
        match i % 50 {
            10 => md.push_str("```rust\nlet x = \"[fake](#t=1)\";\n```\n"),
            0 | 25 => md.push_str(&format!(
                "- 笔记段落 {i} [01:23](#t={}&media={sha})\n",
                i * 100
            )),
            _ => md.push_str("普通学习笔记文本行，没有任何链接或引用标记。\n"),
        }
    }
    b!("MARKDOWN_REFS_50K_LINES" => References::lines(black_box(&md)).times.len());

    let km = Keymap::default();
    let st = [
        ("space", 0u8, Content::Video, Focus::Content),
        ("right", 8, Content::Video, Focus::Content),
        ("l", 10, Content::Video, Focus::Content),
        ("p", 9, Content::Image, Focus::Workspace),
        ("g", 0, Content::Image, Focus::Text),
    ];
    b!("KEYMAP_RESOLVE_200K" => (0..200_000).filter(|&i| {
        let (k, m, ct, fc) = st[i % 5];
        km.resolve(ct, fc, &Chord::from_parts(black_box(k), m & 1 != 0, m & 2 != 0, m & 4 != 0, m & 8 != 0).unwrap()) != Route::Unbound
    }).count());

    let mk_in = || {
        (0..50_000)
            .map(|i| LocalInput::File(PathBuf::from(format!("/movies/clip_{i:05}.mp4"))))
            .collect::<Vec<_>>()
    };
    let (batch, raw_in) = (LocalBatch::route(mk_in()), mk_in());
    b!("LOCAL_BATCH_ROUTE_50K" => LocalBatch::route(raw_in).items().len());

    let mut player = Player::default();
    let _ = player.open_batch(&batch, 0).unwrap();
    b!("OPEN_BATCH_SWITCH_10K_ON_50K" => (0..10_000).filter_map(|i| player.open_batch(&batch, (i * 5) % 50_000)).count());

    let mut br = SourceBrowser::new(p, (1..=50_000).map(key)).unwrap();
    let rev: Vec<_> = (1..=50_000).rev().map(RowId).collect();
    b!("SOURCE_BROWSER_REORDER_50K" => br.reorder(black_box(&rev)).unwrap());

    let items: Vec<_> = (0..1_000u64)
        .rev()
        .map(|i| TimeMarker {
            id: format!("mk_{i:04}"),
            position_ms: i * 500,
            label: format!("Marker {i}"),
            color: Some(ColorLabel::Blue),
        })
        .collect();
    let enc = TimeMarker::encode(&sha, &items).unwrap();
    let mut mp = Player::default();
    let load = mp.open("/tmp/v.mp4".into()).unwrap().id();
    mp.observe(
        load,
        State {
            duration: Some(Duration::from_secs(3600)),
            ..State::default()
        },
    );
    let tgt = Target {
        mode: ProfileMode::Normal,
        session: 1,
        media: key(1),
        load,
    };
    b!("MARKERS_RESTORE_100x1K" => (0..100).map(|_| tgt.markers(&mp, &sha, Some(black_box(&enc))).unwrap().items().len()).sum::<usize>());
}
