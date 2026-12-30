use super::*;
use iris_core::{
    library::{ContentId, ContentRevision, ProfileId},
    playlist::PlaylistId,
};

fn key(n: u64) -> MediaKey {
    MediaKey {
        profile: ProfileId(1),
        content: ContentId(n),
        revision: ContentRevision(1),
    }
}

fn dir() -> PathBuf {
    if cfg!(windows) {
        r"C:\fixture".into()
    } else {
        "/fixture".into()
    }
}

#[test]
fn bom_crlf_mixed_locations_and_duplicates_survive_m3u_to_m3u8() {
    let input = concat!(
        "\u{feff}#EXTM3U\r\n",
        "#EXTINF:120,片头\r01.mp4\r",
        "#EXTINF:-1,会话专有\nhttps://example.org/b.flac?token=secret\n",
        "#EXTINF:-1,网络音频\nhttps://example.org/b.flac\r\n",
        "file:///unrelated.mp4\nedl://other.mp4\n01.mp4\n",
    );
    let locate = |location: &PlaylistLocation| match location {
        PlaylistLocation::File(path) if path == &dir().join("01.mp4") => Some(key(1)),
        PlaylistLocation::PublicHttp(url) if url == "https://example.org/b.flac" => Some(key(2)),
        _ => panic!("unexpected address passed to resolver"),
    };
    let imported = import_m3u(&dir().join("test.M3U"), input.as_bytes(), locate).unwrap();
    assert_eq!(imported.skipped, 3);
    assert_eq!(imported.tracks.len(), 3);
    assert_eq!(imported.tracks[1].title.as_deref(), Some("网络音频"));
    let mut list = Playlist::new(ProfileId(1), PlaylistId(1), "早晨".into()).unwrap();
    list.insert_before(list.version(), None, imported.tracks.clone())
        .unwrap();
    let out = dir().join("out.m3u8");
    let result = export_m3u8(&out, &list, |identity| match identity.content.0 {
        1 => Some(PlaylistLocation::File(dir().join("01.mp4"))),
        2 => Some(PlaylistLocation::PublicHttp(
            "https://example.org/b.flac".into(),
        )),
        _ => None,
    })
    .unwrap();
    assert_eq!((result.exported, result.skipped), (3, 0));
    let text = std::str::from_utf8(&result.bytes).unwrap();
    assert_eq!(
        text,
        "#EXTM3U\n#EXTINF:-1,片头\n01.mp4\n#EXTINF:-1,网络音频\nhttps://example.org/b.flac\n01.mp4\n"
    );
    let roundtrip = import_m3u(&out, &result.bytes, locate).unwrap();
    assert!(roundtrip.tracks == imported.tracks);
}

#[test]
fn a_manifest_is_not_partially_consumed_and_hidden_urls_never_reach_output() {
    let file = dir().join("test.m3u8");
    for input in [
        "first.mp4\n#ext-x-stream-inf:BANDWIDTH=2\nsegment.ts\n",
        "# mpv EDL v0\nfirst.mp4",
        "01.mp4\nbad\u{202e}title",
    ] {
        assert!(
            import_m3u(&file, input.as_bytes(), |_| panic!(
                "must validate before resolution"
            ))
            .is_err()
        );
    }
    let mut list = Playlist::new(ProfileId(1), PlaylistId(2), "离线".into()).unwrap();
    list.insert_before(
        list.version(),
        None,
        vec![Track {
            media: key(5),
            title: Some("私人标题".into()),
        }],
    )
    .unwrap();
    for text in [
        "https://someone:password@example.org/v.mp4",
        "https://example.org/track?v=secret",
        "https://example.org/track#secret",
        "https://example.org/track\nanother.mkv",
        "file:///secret",
        "edl://foo.mp4",
    ] {
        let result = export_m3u8(&file, &list, |_| {
            Some(PlaylistLocation::PublicHttp(text.into()))
        })
        .unwrap();
        assert_eq!((result.exported, result.skipped), (0, 1));
        assert!(result.bytes.is_empty());
    }
}

#[test]
fn oversized_inputs_and_network_paths_never_fall_through_as_local_media() {
    let file = dir().join("test.m3u");
    assert!(matches!(
        import_m3u(&file, &vec![0; MAX_M3U_BYTES + 1], |_| None),
        Err(PlaylistError::Limit)
    ));
    let text = "song.mp3\n".repeat(MAX_PLAYLIST_ROWS + 1);
    assert!(matches!(
        import_m3u(&file, text.as_bytes(), |_| panic!("validate first")),
        Err(PlaylistError::Limit)
    ));
    let blocked = "//host/share/1.mp4\n\\\\host\\share\\1.mp4\nuntrusted:stream.mp4\nfile:movie.mkv\nremote.m3u8\n";
    let result = import_m3u(&file, blocked.as_bytes(), |_| {
        panic!("location reached resolver")
    })
    .unwrap();
    assert_eq!(result.skipped, 5);
}

#[test]
fn sibling_paths_require_index_resolution_and_cannot_traverse_unknown_directories() {
    let file = dir().join("lists").join("music.m3u8");
    let result = import_m3u(
        &file,
        b"../media/track.mp3\nunknown/../other.mp3\n",
        |location| {
            let PlaylistLocation::File(path) = location else {
                panic!("expected file")
            };
            assert_eq!(path, &dir().join("media").join("track.mp3"));
            Some(key(1))
        },
    )
    .unwrap();
    assert_eq!(result.tracks.len(), 1);
    assert_eq!(result.skipped, 1);
    assert!(import_m3u(&file, "a.mp4\n\u{feff}b.mp4".as_bytes(), |_| None).is_err());
}

#[test]
fn export_omits_temporary_staged_files_and_remote_credentials() {
    let out = dir().join("exported.m3u8");
    let mut list = Playlist::new(ProfileId(1), PlaylistId(9), "Mixed".into()).unwrap();
    list.insert_before(
        list.version(),
        None,
        vec![
            Track {
                media: key(1),
                title: Some("Local".into()),
            },
            Track {
                media: key(2),
                title: Some("Staged Temp".into()),
            },
            Track {
                media: key(3),
                title: Some("Remote Short Link".into()),
            },
            Track {
                media: key(4),
                title: Some("Unexportable Remote".into()),
            },
        ],
    )
    .unwrap();
    let exported = export_m3u8(&out, &list, |media| match media.content.0 {
        1 => Some(PlaylistLocation::File(dir().join("keep.mp4"))),
        2 => Some(PlaylistLocation::File(
            dir().join(".source-playback-1234.mp4"),
        )),
        3 => Some(PlaylistLocation::PublicHttp(
            "https://cdn.example.org/stream.mp4?token=ephemeral".into(),
        )),
        _ => None,
    })
    .unwrap();
    assert_eq!((exported.exported, exported.skipped), (1, 3));
    let text = std::str::from_utf8(&exported.bytes).unwrap();
    assert_eq!(text, "#EXTM3U\n#EXTINF:-1,Local\nkeep.mp4\n");
    assert!(!text.contains("source-playback"));
    assert!(!text.contains("token="));
}
