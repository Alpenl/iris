//! Use the ordinary profile writer and the existing editor test grants.
use super::{
    super::{
        DbError, Guard, Invocation, Outcome, Scene, Work, access,
        tests::{STUDY, approved, expires, row, with_library},
        work,
    },
    Capability, Contribution, Cut, Document, Duration, Target, allowed, read, settle,
};
use iris_app::{Action, Player, Receipt, State, resume::References};
use iris_plugin_host::{
    grants::{Requester, Scope},
    highlights::{Generation, Id},
    manifest::ManifestIndex,
    session::Session,
};
use std::{fs, sync::Arc};

fn scene(target: Target) -> Scene {
    Scene {
        key: target.media,
        generation: Generation {
            media: Id(9),
            context: Id(8),
            seek: Id(1),
        },
        duration_ms: 5000,
        live: false,
    }
}

#[test]
fn a_panel_and_state_grant_alone_cannot_read_or_quote_a_transcript() {
    with_library(|_, target| {
        let mut index = ManifestIndex::default();
        let owner = index.register(STUDY).unwrap();
        let scope = Scope::normal(target.media.profile.0, 7, 8, 9);
        let mut session = Session::enabled(owner.clone(), scope);
        for cap in [Capability::UiDockPanel, Capability::ReadState] {
            session
                .grant(
                    &index,
                    Requester::User,
                    access(scope, target, cap).unwrap(),
                    expires(),
                )
                .unwrap();
        }
        let entry =
            Contribution::bind(&index, &session, &owner, scope, 1, "study", target).unwrap();
        assert!(!allowed(&entry));
        let sessions = std::slice::from_mut(&mut session);
        let cap = Capability::ReadSubtitleCue;
        assert!(entry.auth.lease(&index, sessions, cap).is_err());
        let panel = Arc::new(entry.auth.lease(&index, sessions, entry.primary).unwrap());
        assert!(Guard::new(&entry, cap, panel.clone(), panel).is_none());
    });
}

#[test]
fn one_local_srt_selection_supplies_both_the_verified_seek_and_durable_excerpt() {
    with_library(|db, target| {
        let (index, mut session, entry, editor) = approved(target, true);
        assert!(allowed(&entry));
        assert!(!entry.auth.contains(Capability::ControlPlayback));
        assert!(!entry.auth.contains(Capability::TranscribeAudio));
        let digest = work::digest(db, target).unwrap();
        let selected = row(work::run(
            db,
            &editor,
            target,
            entry.mode,
            Some(&digest),
            Work::New,
        ));
        let duration = Duration::from_secs(5);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("本次选择.SRT");
        let source = format!(
            "1\n00:00:01,250 --> 00:00:01,750\n选中的展品\n[别处](#t=8) ![文件](attachment:{digest})\n\n2\n00:00:02,000 --> 00:00:03,250\n后来显示的文字\n"
        );
        fs::write(&path, &source).unwrap();
        let mut doc = Document {
            cut: Cut {
                target,
                duration,
                audio: None,
            },
            digest: digest.clone(),
            lines: read(&path, duration).unwrap(),
            sent: None,
        };
        assert!(doc.citation().is_none());
        assert!(doc.lines.pin(1350));
        assert_eq!(doc.lines.displayed(2500).unwrap().1.span.start, 1250);
        let cap = Capability::ReadSubtitleCue;
        let sessions = std::slice::from_mut(&mut session);
        let guard = Guard::new(
            &entry,
            cap,
            Arc::new(entry.auth.lease(&index, sessions, entry.primary).unwrap()),
            Arc::new(entry.auth.lease(&index, sessions, cap).unwrap()),
        )
        .unwrap();
        let citation = doc.citation().unwrap();
        assert_eq!(
            citation.resolve(db, &guard),
            Ok(Duration::from_millis(1250))
        );
        doc.digest = if digest.starts_with('0') { "11" } else { "00" }.repeat(32);
        assert_eq!(
            doc.citation().unwrap().resolve(db, &guard),
            Err(DbError::Stale)
        );
        doc.digest = digest.clone();
        let task = entry
            .auth
            .with(&index, sessions, cap, |host, binding| {
                let event = Invocation::begin(host, binding, expires())?;
                doc.quote(host, event, scene(target), selected)
            })
            .unwrap();
        let added = row(work::run(
            db,
            &guard,
            target,
            entry.mode,
            Some(&digest),
            task,
        ));
        let saved = row(work::run(
            db,
            &editor,
            target,
            entry.mode,
            Some(&digest),
            Work::Save(added),
        ));
        let queued = entry
            .auth
            .with(&index, sessions, cap, |host, binding| {
                let event = Invocation::begin(host, binding, expires())?;
                doc.quote(host, event, scene(target), saved)
            })
            .unwrap();
        session.revoke(cap);
        assert_eq!(citation.resolve(db, &guard), Err(DbError::Stale));
        assert_eq!(
            work::run(db, &guard, target, entry.mode, Some(&digest), queued).outcome,
            Outcome::Rejected
        );
        let note = db.note(db.search_notes("").unwrap().matches[0]).unwrap();
        assert!(note.markdown().contains("选中的展品"));
        assert!(!note.markdown().contains("后来显示的文字"));
        let refs = References::read(note.markdown());
        assert_eq!(refs.times.len(), 1);
        assert_eq!(refs.times[0].position_ms, 1250);
        assert!(refs.times[0].matches(&digest));
        assert_eq!(refs.frames().count(), 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    });
}

#[test]
fn reject_non_srt_paths_invalid_utf8_and_a_cue_beyond_the_confirmed_cut() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let duration = Duration::from_secs(2);
    let source = "1\n00:00:00,000 --> 00:00:02,001\n展厅\n";
    for path in [
        root.join("甲.txt"),
        root.join("乙.ass"),
        root.join("丙.srt"),
    ] {
        fs::write(&path, source).unwrap();
        assert!(read(&path, duration).is_none());
        assert_eq!(
            read(&path, Duration::from_secs(3)).is_some(),
            path.ends_with("丙.srt")
        );
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert!(read(&path, duration).is_none());
    }
    assert!(read(&root, duration).is_none());
    assert!(read(std::path::Path::new("relative.srt"), duration).is_none());
}

#[test]
fn repeated_clicks_at_one_timestamp_only_accept_the_matching_receipt() {
    let mut player = Player::default();
    let state = State {
        duration: Some(Duration::from_secs(6)),
        ..State::default()
    };
    let id = player.open("sample.mkv".into()).unwrap().id();
    assert!(player.observe(id, state));
    let action = Action::Seek(Duration::from_millis(1250));
    let first = player.command(action).unwrap();
    let second = player.command(action).unwrap();
    let mut pending = Some(second);
    assert_eq!(settle(&mut pending, &[]), None);
    assert_eq!(settle(&mut pending, &[Receipt::Applied(first)]), None);
    assert_eq!(
        settle(&mut pending, &[Receipt::Rejected(second)]),
        Some(false)
    );
    assert_eq!(settle(&mut pending, &[Receipt::Applied(second)]), None);
    let id = player.open("sample.mkv".into()).unwrap().id();
    assert!(player.observe(id, state));
    let fresh = player.command(action).unwrap();
    pending = Some(fresh);
    assert_eq!(settle(&mut pending, &[Receipt::Applied(second)]), None);
    assert_eq!(settle(&mut pending, &[Receipt::Applied(fresh)]), Some(true));
    assert!(pending.is_none());
}
