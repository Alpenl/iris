use super::*;
use crate::profile::ProfileWorker;
use futures::executor::block_on;
use iris_app::resume::ProfileId;
use iris_data::ProfileMode;
use std::fs;

#[test]
fn playlist_errors_can_be_reread_after_switching_languages() {
    let mut a = Appearance::default();
    let status = Issue::Folder.labels();
    assert_eq!(
        a.label(status.0, status.1),
        "请先在图库添加目录，清单和媒体须在同一目录。"
    );
    a.apply(crate::ui::kit::Change::Language);
    assert_eq!(
        a.label(status.0, status.1),
        "Add the media folder in Gallery. Choose a playlist inside it."
    );
    for issue in [
        Issue::Folder,
        Issue::Invalid,
        Issue::Unresolved,
        Issue::Changed,
        Issue::Destination,
        Issue::Busy,
        Issue::Cancelled,
    ] {
        let (zh, en) = issue.labels();
        assert!(a.label(zh, en).is_ascii());
        assert!(!zh.is_ascii() && !en.is_empty());
    }
    assert_eq!(MAX_M3U_BYTES, 8 * 1024 * 1024);
    assert!(Issue::Invalid.labels().1.contains("8 MiB"));
}

#[test]
fn a_bad_last_line_never_degrades_to_a_shorter_list() {
    for invalid in [
        "https://example.invalid/movie.mp4",
        "HTTP://example.invalid/a.mp4?token=x",
        "file:///library/a.mp4",
        "edl://a.mp4",
        "data:audio,a.mp4",
        "/library/a.mp4",
        r"C:\library\a.mp4",
        r"\\server\a.mp4",
        "//server/a.mp4",
        "a.mp4:stream.mp4",
        "../a.mp4",
        r"..\a.mp4",
        "sub/../a.mp4",
        "sub/a.mp4",
        "%2e%2e%2fa.mp4",
        "nested.M3U8",
        "nested.m3u",
        "nested.pls",
        "#EXT-X-STREAM-INF:BANDWIDTH=1",
        "# mpv EDL v0",
        "#EXTVLCOPT:http-referrer=x",
        "#EXTINF:2,https://example.invalid/x\nmovie.mp4",
        "#EXTINF:-1,token=x\nmovie.mp4",
        "#EXTINF:2,dangling",
        "CON.mp4",
        "a\u{202e}.mp4",
        "a\0x.mp4",
    ] {
        let bytes = format!("#EXTM3U\ngood.mp4\n{invalid}\n");
        assert!(validate(bytes.as_bytes()).is_err(), "{invalid}");
    }
    assert!(validate(b"good.mp4\n\xff\n").is_err());
    assert!(validate(&vec![b'a'; MAX_M3U_BYTES + 1]).is_err());
    assert!(validate("a.mp4\n".repeat(MAX_PLAYLIST_ROWS + 1).as_bytes()).is_err());
    assert!(validate(format!("a.mp4\n{}.mp4", "x".repeat(8192)).as_bytes()).is_err());
    assert!(validate(b"#EXTM3U\n").is_err());
    assert!(
        validate(
            "\u{feff}#EXTM3U\r\n#EXTINF:-1,晨光 🌅\r\n./#1.mp4\r\n曲 目.mp3\r\n曲 目.mp3\r\n"
                .as_bytes()
        )
        .is_ok()
    );
}

const CONTENT: &str = concat!(
    "\u{feff}#EXTM3U\r\n",
    "#EXTINF:-1,清晨 🌅\r\n光 影.mp4\r\n",
    "失联.flac\r\n光 影.mp4\r\n./#预告.ogg\r\n",
);

async fn scan(client: &ProfileClient, scope: Scope, dir: &Path) -> Folder {
    let prepared = crate::library::prepare(client, dir.to_owned(), CancelToken::new())
        .await
        .unwrap();
    let (batch, keys) = prepared.publish(client).await.unwrap();
    let browser = SourceBrowser::new(ProfileId(scope.profile), keys.into_iter().flatten()).unwrap();
    Folder::capture(&batch, &browser, scope).unwrap()
}

fn scope(client: &ProfileClient) -> Scope {
    Scope {
        profile: client.profile_id(),
        session: client.session_id(),
    }
}

struct Sample {
    owner: ProfileWorker,
    client: ProfileClient,
    scope: Scope,
    folder: Folder,
    file: PathBuf,
    missing: MediaKey,
}

impl Sample {
    async fn new(root: &Path) -> Self {
        let dir = root.join("授权目录");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("光 影.mp4"), b"clip A").unwrap();
        fs::write(dir.join("#预告.ogg"), b"clip B").unwrap();
        let lost = dir.join("失联.flac");
        fs::write(&lost, b"clip C").unwrap();
        let file = dir.join("夜晚.M3U");
        fs::write(&file, CONTENT).unwrap();
        let owner = ProfileWorker::start(root.to_owned(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = owner.client();
        let scope = scope(&client);
        let initial = scan(&client, scope, &dir).await;
        let missing = initial
            .paths
            .iter()
            .find(|(_, p)| p.as_os_str() == lost.file_name().unwrap())
            .map(|(key, _)| *key)
            .unwrap();
        fs::remove_file(lost).unwrap();
        let folder = scan(&client, scope, &dir).await;
        assert!(!folder.paths.contains_key(&missing));
        Self {
            owner,
            client,
            scope,
            folder,
            file,
            missing,
        }
    }

    fn read(&self, path: &Path, version: Option<Version>) -> Transfer {
        let folder = Folder {
            root: self.folder.root.clone(),
            paths: self.folder.paths.clone(),
        };
        Transfer::Read(folder, path.to_owned(), version)
    }

    async fn submit(&self, work: Transfer) -> Checked<Reply> {
        run(self.client.clone(), self.scope, work, CancelToken::new()).await
    }

    async fn preview(&self, path: &Path, version: Option<Version>) -> Box<Review> {
        let Reply::Preview(review) = self.submit(self.read(path, version)).await.unwrap() else {
            panic!()
        };
        review
    }

    async fn import(&self, path: &Path) -> PlaylistStore {
        let approval = self.preview(path, None).await;
        let Reply::Created(store) = self.submit(Transfer::Confirm(approval)).await.unwrap() else {
            panic!()
        };
        store
    }

    async fn count(&self) -> usize {
        self.client
            .submit(|db| PlaylistStore::catalog(db).unwrap().len())
            .unwrap()
            .recv()
            .await
            .unwrap()
    }
}

#[test]
fn confirmed_unicode_occurrences_survive_reopen_export_and_reimport_without_granting_missing_media()
{
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    block_on(async {
        let mut sample = Sample::new(&root).await;
        let review = sample.preview(&sample.file, None).await;
        assert_eq!(review.count, 4);
        assert_eq!(review.missing, ["2. 失联.flac"]);
        assert_eq!(review.files.len(), 3);
        assert!(review.message(Appearance::default()).contains("失联.flac"));
        let mut en = Appearance::default();
        en.apply(crate::ui::kit::Change::Language);
        let english = review.message(en);
        for part in [
            "Create playlist “夜晚”",
            "Items 4 · Missing 1",
            "2. 失联.flac",
            "Restore the files",
        ] {
            assert!(english.contains(part), "{part}");
        }
        assert!(
            review
                .message(Appearance::default())
                .contains("总项数 4 · 失联项 1")
        );
        assert_eq!(sample.count().await, 0);
        let request = Request::default();
        let cancelled = request.token();
        drop(request);
        assert!(matches!(
            run(
                sample.client.clone(),
                sample.scope,
                Transfer::Confirm(review),
                cancelled
            )
            .await,
            Err(Issue::Cancelled)
        ));
        assert_eq!(sample.count().await, 0);
        let original = sample.import(&sample.file).await;
        let version = Version::of(&original);
        let entries = original.list().rows();
        assert_eq!(original.list().name(), "夜晚");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].track.title.as_deref(), Some("清晨 🌅"));
        assert_eq!(entries[1].track.media, sample.missing);
        assert_eq!(entries[0].track.media, entries[2].track.media);
        assert_ne!(entries[0].id, entries[2].id);
        assert_eq!(sample.count().await, 1);
        let output = sample.folder.root.join("重开.m3u8");
        let stale = sample.preview(&output, Some(version)).await;
        assert!(!output.exists());

        sample.owner.shutdown().unwrap();
        sample.owner = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        sample.client = sample.owner.client();
        sample.scope = scope(&sample.client);
        sample.folder = scan(&sample.client, sample.scope, &sample.folder.root).await;
        assert!(matches!(
            sample.submit(Transfer::Confirm(stale)).await,
            Err(Issue::Changed)
        ));
        assert!(!output.exists());
        let reopened = writer(
            &sample.client,
            sample.scope,
            &CancelToken::new(),
            move |db, _| version.open(db),
        )
        .await
        .unwrap();
        assert!(reopened.list().rows() == entries);
        let review = sample.preview(&output, Some(version)).await;
        assert_eq!(review.missing.len(), 1);
        assert!(!output.exists());
        assert!(matches!(
            sample.submit(Transfer::Confirm(review)).await,
            Ok(Reply::Saved)
        ));
        let written = fs::read_to_string(&output).unwrap();
        assert_eq!(
            written,
            concat!(
                "#EXTM3U\n#EXTINF:-1,清晨 🌅\n光 影.mp4\n",
                "#EXTINF:-1,失联.flac\n失联.flac\n",
                "#EXTINF:-1,光 影.mp4\n光 影.mp4\n",
                "#EXTINF:-1,#预告.ogg\n./#预告.ogg\n",
            )
        );
        let again = sample.import(&output).await;
        assert_ne!(again.list().version().id, version.list.id);
        assert!(
            again
                .list()
                .rows()
                .iter()
                .map(|r| &r.track)
                .eq(entries.iter().map(|r| &r.track))
        );
        assert_eq!(sample.count().await, 2);
        assert_eq!(fs::read_to_string(&sample.file).unwrap(), CONTENT);
        sample.owner.shutdown().unwrap();
    });
}

#[test]
fn unapproved_rows_unknown_media_and_file_swaps_cannot_create_partial_lists() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    block_on(async {
        let mut sample = Sample::new(&root).await;
        let dir = sample.folder.root.clone();
        let elsewhere = root.join("elsewhere.m3u8");
        fs::write(&elsewhere, CONTENT).unwrap();
        assert!(matches!(
            sample.submit(sample.read(&elsewhere, None)).await,
            Err(Issue::Folder)
        ));
        #[cfg(unix)]
        {
            let alias = dir.join("symlink.m3u8");
            std::os::unix::fs::symlink(&elsewhere, &alias).unwrap();
            assert!(sample.submit(sample.read(&alias, None)).await.is_err());
        }
        let wrong_scope = Scope {
            session: sample.scope.session.wrapping_add(1),
            ..sample.scope
        };
        assert!(matches!(
            run(
                sample.client.clone(),
                wrong_scope,
                sample.read(&sample.file, None),
                CancelToken::new()
            )
            .await,
            Err(Issue::Changed)
        ));
        let ungranted = Folder {
            root: dir.clone(),
            paths: HashMap::new(),
        };
        assert!(matches!(
            sample
                .submit(Transfer::Read(ungranted, sample.file.clone(), None))
                .await,
            Err(Issue::Unresolved)
        ));
        fs::write(&sample.file, format!("{CONTENT}未登记.mp4\n")).unwrap();
        assert!(matches!(
            sample.submit(sample.read(&sample.file, None)).await,
            Err(Issue::Unresolved)
        ));
        fs::write(&sample.file, CONTENT).unwrap();
        let review = sample.preview(&sample.file, None).await;
        fs::rename(&sample.file, dir.join("old.m3u")).unwrap();
        fs::write(&sample.file, CONTENT).unwrap();
        assert!(matches!(
            sample.submit(Transfer::Confirm(review)).await,
            Err(Issue::Changed)
        ));

        let media = dir.join("光 影.mp4");
        let review = sample.preview(&sample.file, None).await;
        fs::write(&media, b"clip D").unwrap();
        assert!(matches!(
            sample.submit(Transfer::Confirm(review)).await,
            Err(Issue::Changed)
        ));
        // The replacement already precedes this preview and has the same
        // filename, size and file number. Its old library digest still fails.
        let review = sample.preview(&sample.file, None).await;
        assert!(matches!(
            sample.submit(Transfer::Confirm(review)).await,
            Err(Issue::Changed)
        ));
        sample.folder = scan(&sample.client, sample.scope, &dir).await;
        assert!(matches!(
            sample.submit(sample.read(&sample.file, None)).await,
            Err(Issue::Unresolved)
        ));
        assert_eq!(sample.count().await, 0);
        assert_eq!(fs::read(&media).unwrap(), b"clip D");
        sample.owner.shutdown().unwrap();
    });
}

#[test]
fn export_requires_one_selected_new_file_and_a_current_list_revision() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    block_on(async {
        let sample = Sample::new(&root).await;
        let store = sample.import(&sample.file).await;
        let version = Version::of(&store);
        let dir = &sample.folder.root;
        for path in [
            root.join("outside.m3u8"),
            dir.join("old.m3u"),
            dir.join("x.mp4"),
            dir.join("bad:ads.m3u8"),
        ] {
            assert!(
                sample
                    .submit(sample.read(&path, Some(version)))
                    .await
                    .is_err()
            );
            assert!(!path.exists());
        }
        let race = dir.join("race.m3u8");
        let review = sample.preview(&race, Some(version)).await;
        assert!(!race.exists());
        fs::write(&race, b"original destination").unwrap();
        assert!(matches!(
            sample.submit(Transfer::Confirm(review)).await,
            Err(Issue::Destination)
        ));
        assert!(matches!(
            sample.submit(sample.read(&race, Some(version))).await,
            Err(Issue::Destination)
        ));
        assert_eq!(fs::read(&race).unwrap(), b"original destination");

        let out = dir.join("out.m3u8");
        let review = sample.preview(&out, Some(version)).await;
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(matches!(
            run(
                sample.client.clone(),
                sample.scope,
                Transfer::Confirm(review),
                cancelled
            )
            .await,
            Err(Issue::Cancelled)
        ));
        assert!(!out.exists());
        let review = sample.preview(&out, Some(version)).await;
        writer(
            &sample.client,
            sample.scope,
            &CancelToken::new(),
            move |db, _| {
                let mut current = version.open(db)?;
                let selected = current.list().select(0).unwrap();
                current
                    .edit(db, |list| list.move_before(selected, None))
                    .unwrap();
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            sample.submit(Transfer::Confirm(review)).await,
            Err(Issue::Changed)
        ));
        assert!(!out.exists());
        assert_eq!(sample.count().await, 1);
        sample.owner.shutdown().unwrap();
    });
}
