//! Exercise the same profile-writer entry as the native panel. The ordinary
//! profile and directory here are unique to this test. No runtime is started.
use super::*;
use iris_app::Player;
use iris_data::{
    Profile, ProfileMode,
    db::Database,
    library::{AuthorizedFile, LibraryIndex},
};
use iris_plugin_host::{
    grants::{Requester, Scope},
    highlights::{
        Generation, Id,
        delivery::Position,
        study::{Captured, Insertion},
    },
    manifest::ManifestIndex,
    session::Session,
};
use std::{fs, time::Duration};

pub(super) const STUDY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/plugins/study/plugin.json"
));

const MINUTES: &[u8] = br#"{
    "id":"probe.highlights","name":"Highlights","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm",
    "permissions":["ui_sidebar"],
    "dependencies":[{"id":"iris.notes","min_version":"0.1.8","feature":"Save minutes",
        "contract":{"id":"notes.append","version":1}}]
}"#;

pub(super) fn with_library(test: impl FnOnce(&mut Database<'_>, Target)) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("media");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("sample.mkv");
    fs::write(&path, b"fixture").unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let input = AuthorizedFile {
        path: path.clone(),
        captured: None,
    };
    let scan = index.revision().scan(&dir, [Ok(input)]).unwrap();
    index.publish(&mut db, scan).unwrap();
    let target = Target {
        session: db.session_id(),
        mode: ProfileMode::Normal,
        media: index.view().entries().next().unwrap().key,
        load: Player::default().open(path.clone()).unwrap().id(),
    };
    test(&mut db, target);
    assert_eq!(fs::read(path).unwrap(), b"fixture");
}

pub(super) fn expires() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

pub(super) fn approved(
    target: Target,
    editor: bool,
) -> (ManifestIndex, Session, Contribution, Guard) {
    let mut index = ManifestIndex::default();
    let owner = index
        .register(if editor { STUDY } else { MINUTES })
        .unwrap();
    let scope = Scope::normal(target.media.profile.0, 7, 8, 9);
    let mut session = Session::enabled(owner.clone(), scope);
    let command = if editor { "study" } else { "" };
    assert!(Contribution::bind(&index, &session, &owner, scope, 1, command, target).is_err());
    let caps: &[Capability] = if editor {
        &[
            Capability::UiDockPanel,
            Capability::ReadState,
            Capability::ReadSubtitleCue,
        ]
    } else {
        &[Capability::UiSidebar]
    };
    for &cap in caps {
        let access = access(scope, target, cap).unwrap();
        session
            .grant(&index, Requester::User, access, expires())
            .unwrap();
    }
    let entry = Contribution::bind(&index, &session, &owner, scope, 1, command, target).unwrap();
    assert!(!entry.auth.contains(Capability::InsertVideoFrame));
    let guard = guard_for(&entry, &index, &mut session, entry.primary);
    (index, session, entry, guard)
}

pub(super) fn guard_for(
    entry: &Contribution,
    index: &ManifestIndex,
    session: &mut Session,
    cap: Capability,
) -> Guard {
    let sessions = std::slice::from_mut(session);
    Guard::new(
        entry,
        cap,
        Arc::new(entry.auth.lease(index, sessions, entry.primary).unwrap()),
        Arc::new(entry.auth.lease(index, sessions, cap).unwrap()),
    )
    .unwrap()
}

pub(super) fn row(reply: work::Reply) -> AppendTarget {
    assert_eq!(reply.outcome, Outcome::Completed);
    reply.result.unwrap().row().unwrap().target
}

#[test]
fn an_incomplete_window_or_expired_grant_cannot_mount_a_contribution() {
    with_library(|_, target| {
        let profile = target.media.profile.0;
        let cap = Capability::UiSidebar;
        for scope in [
            Scope::Private,
            Scope::Safe,
            Scope::normal(profile, 0, 2, 3),
            Scope::normal(profile, 1, 0, 3),
            Scope::normal(profile, 1, 2, 0),
            Scope::normal(profile.wrapping_add(1), 1, 2, 3),
        ] {
            assert!(access(scope, target, cap).is_none());
        }
        let mut index = ManifestIndex::default();
        let owner = index.register(MINUTES).unwrap();
        let scope = Scope::normal(profile, 1, 2, 3);
        let mut session = Session::enabled(owner.clone(), scope);
        let decision = access(scope, target, cap).unwrap();
        assert!(
            session
                .grant(&index, Requester::User, decision, Instant::now())
                .is_err()
        );
        assert!(Contribution::bind(&index, &session, &owner, scope, 1, "", target).is_err());
        session
            .grant(&index, Requester::User, decision, expires())
            .unwrap();
        assert!(Contribution::bind(&index, &session, &owner, scope, 1, "", target).is_ok());
        assert!(Contribution::bind(&index, &session, &owner, scope, 1, "study", target).is_err());
    });
}

#[test]
fn expired_review_lost_activation_and_reissued_grants_cannot_revive_queued_work() {
    with_library(|db, target| {
        let (index, mut session, entry, guard) = approved(target, true);
        let selected = row(work::run(db, &guard, target, entry.mode, None, Work::New));
        let write = |db: &mut Database<'_>, permit: &Guard, mode| {
            work::run(
                db,
                permit,
                target,
                mode,
                None,
                Work::Record(selected, "过期".into()),
            )
        };
        let mut expired = guard.clone();
        expired.limit(Instant::now());
        expired.limit(expires());
        assert_eq!(write(db, &expired, entry.mode).outcome, Outcome::Rejected);
        assert_eq!(write(db, &guard, Mode::Minutes).outcome, Outcome::Rejected);
        let refused = access(entry.auth.scope(), target, entry.primary).unwrap();
        session.revoke(entry.primary);
        session
            .grant(&index, Requester::User, refused, expires())
            .unwrap();
        assert_eq!(write(db, &guard, entry.mode).outcome, Outcome::Rejected);

        let (_, _other, newer, switched) = approved(target, true);
        let waiting = switched.clone();
        switched.stop.cancel();
        assert_eq!(write(db, &waiting, newer.mode).outcome, Outcome::Rejected);
        let stored = db.drafts().unwrap().open.pop().unwrap();
        assert!(stored.markdown.is_empty());
        assert!(stored.append_target(db) == Ok(selected));
    });
}

#[test]
fn a_late_excerpt_for_a_different_cut_cannot_change_the_selected_draft() {
    with_library(|db, target| {
        let (index, mut session, entry, editor) = approved(target, true);
        let digest = work::digest(db, target).unwrap();
        let selected = row(work::run(db, &editor, target, entry.mode, None, Work::New));
        let old = db.revision().unwrap();
        let guard = guard_for(&entry, &index, &mut session, Capability::ReadSubtitleCue);
        let foreign = if digest.starts_with('0') { "b" } else { "0" }.repeat(64);
        let item = Addition::Excerpt {
            at: iris_app::resume::TimeLink {
                position_ms: 325,
                media: Some(foreign),
            },
            text: "另一剪辑的字幕".into(),
        };
        let reply = work::run(
            db,
            &guard,
            target,
            entry.mode,
            Some(&digest),
            Work::Insert(selected, item),
        );
        assert_eq!(reply.outcome, Outcome::Rejected);
        assert_eq!(db.revision().unwrap(), old);
        assert_eq!(db.drafts().unwrap().open[0].markdown, "");
    });
}

macro_rules! with_auth {
    ($entry:expr, $index:expr, $session:expr, $cap:expr, |$host:ident, $grant:ident| $body:block) => {
        $entry
            .auth
            .with(
                $index,
                std::slice::from_mut(&mut $session),
                $cap,
                |$host, $grant| $body,
            )
            .unwrap()
    };
}

#[test]
fn note_and_current_subtitle_survive_save_but_stale_or_revoked_work_cannot_append() {
    with_library(|db, target| {
        let (index, mut session, entry, guard) = approved(target, true);
        assert!(entry.mode == Mode::Editor);
        let digest = work::digest(db, target).unwrap();
        let apply = |db: &mut Database<'_>, command| {
            work::run(db, &guard, target, entry.mode, Some(&digest), command)
        };
        let start = row(apply(db, Work::New));
        let edited = row(apply(db, Work::Record(start, "我的批注".into())));
        assert!(edited.draft.is_some());
        assert_eq!(apply(db, Work::Save(start)).outcome, Outcome::Rejected);

        let scene = Scene {
            key: target.media,
            generation: Generation {
                media: Id(9),
                context: Id(8),
                seek: Id(1),
            },
            duration_ms: 5000,
            live: false,
        };
        let position = Position {
            scene,
            ms: 2500,
            digest: &digest,
        };
        let cap = Capability::ReadSubtitleCue;
        let subtitle = guard_for(&entry, &index, &mut session, cap);
        let bad_save = work::run(
            db,
            &subtitle,
            target,
            entry.mode,
            Some(&digest),
            Work::Save(edited),
        );
        assert_eq!(bad_save.outcome, Outcome::Rejected);
        let mut task = None;
        with_auth!(entry, &index, session, cap, |host, binding| {
            let event = Invocation::begin(host, binding, expires())?;
            Insertion::begin(host, event, edited, position)?.finish(
                host,
                Some(edited),
                position,
                Captured::Subtitle("当前字幕".into()),
                |to, item| {
                    task = Some(Work::Insert(to, item));
                    Outcome::Unknown
                },
            )
        });
        let added = row(work::run(
            db,
            &subtitle,
            target,
            entry.mode,
            Some(&digest),
            task.unwrap(),
        ));
        assert_eq!(edited.draft, added.draft);
        let saved = row(apply(db, Work::Save(added)));
        assert!(saved.draft.is_none());
        let token = db.search_notes("").unwrap().matches[0];
        let document = db.note(token).unwrap();
        for needle in ["我的批注", "当前字幕", &format!("#t=2500&media={digest}")] {
            assert!(document.markdown().contains(needle));
        }

        let mut peer = document.edit().unwrap();
        peer.markdown.push_str("\n\n另一个窗口");
        peer.checkpoint(db).unwrap();
        assert_eq!(
            apply(db, Work::Record(saved, "旧选择".into())).outcome,
            Outcome::Rejected
        );
        let current = peer.append_target(db).unwrap();
        session.revoke(entry.primary);
        assert_eq!(apply(db, Work::Save(current)).outcome, Outcome::Rejected);
        assert!(peer.append_target(db).is_ok());
        assert_eq!(db.note(token).unwrap().revision(), saved.revision);
    });
}

#[test]
fn native_minutes_must_be_reviewed_once_and_do_not_target_a_peer_draft() {
    with_library(|db, target| {
        let (index, mut session, entry, guard) = approved(target, false);
        assert!(entry.mode == Mode::Minutes);
        let apply = |db: &mut Database<'_>, command| {
            work::run(db, &guard, target, entry.mode, None, command)
        };
        let selected = row(apply(db, Work::New));
        let (mut deliveries, mut task) = (Deliveries::default(), None);
        with_auth!(entry, &index, session, entry.primary, |host, grant| {
            let event = Invocation::begin(host, grant, expires())?;
            let review = deliveries.review_minutes(host, event, selected, "这是一条纪要".into())?;
            assert!(review.note == Some(selected));
            deliveries.confirm_note(review.id, host, Some(selected), None, |to, item| {
                task = Some(Work::Insert(to, item));
                Outcome::Unknown
            })?;
            assert!(
                deliveries
                    .confirm_note(review.id, host, Some(selected), None, |_, _| panic!())
                    .is_err()
            );
            Ok(())
        });
        let token = db.search_notes("").unwrap().matches[0];
        assert!(db.note(token).unwrap().markdown().is_empty());
        let committed = row(apply(db, task.unwrap()));
        assert_eq!(committed.note, selected.note);
        let note = db.note(token).unwrap();
        assert_eq!(note.markdown().matches("这是一条纪要").count(), 1);
        let mut peer = note.edit().unwrap();
        peer.checkpoint(db).unwrap();
        assert!(apply(db, Work::Read).result.unwrap().rows.is_empty());
        let dup = Work::Insert(committed, Addition::Minutes("另一次".into()));
        assert_eq!(apply(db, dup).outcome, Outcome::Rejected);
        assert_eq!(db.note(token).unwrap().revision(), committed.revision);
    });
}

#[test]
fn study_preview_preserves_emoji_graphemes_strips_bidi_and_filters_target_notes() {
    use iris_data::annotations::Draft;
    with_library(|db, target| {
        let (_index, _session, entry, guard) = approved(target, true);
        let digest = work::digest(db, target).unwrap();
        for i in 0..8 {
            let mut other = Draft::new(db, NoteTarget::General).unwrap();
            other.markdown = format!("通用 {i}");
            other.save(db).unwrap();
        }
        let body = format!("{}\u{202E}👨‍👩‍👧", "山".repeat(378));
        let mut draft = Draft::new(db, NoteTarget::Media(target.media)).unwrap();
        draft.markdown = body.clone();
        draft.checkpoint(db).unwrap();
        let to = draft.append_target(db).unwrap();
        let rec = work::run(
            db,
            &guard,
            target,
            entry.mode,
            Some(&digest),
            Work::Record(to, body),
        );
        assert_eq!(rec.outcome, Outcome::Failed);
        let catalog = work::run(db, &guard, target, entry.mode, Some(&digest), Work::Read)
            .result
            .unwrap();
        assert_eq!(catalog.rows.len(), 1);
        let preview = &catalog.rows[0].preview;
        assert!(!preview.contains('\u{202E}') && !preview.contains('\u{200D}'));
        assert_eq!(preview, &"山".repeat(378));
    });
}

pub(super) fn bench<R>(name: &str, iters: u32, f: impl FnMut() -> R) {
    crate::ui::notes::bench_run("BENCH_HOTSPOT", name, iters, f);
}

#[test]
#[ignore = "benchmark"]
fn bench_study_deliverable_hotspots() {
    use iris_data::annotations::Draft;
    with_library(|db, target| {
        let (_index, _session, entry, guard) = approved(target, true);
        let body = "普通课堂笔记内容，包含多行观察与讨论。\n".repeat(40);
        for i in 0..300 {
            let mut d = Draft::new(db, NoteTarget::General).unwrap();
            d.markdown = format!("# 通用笔记 {i}\n{body}");
            d.save(db).unwrap();
        }
        for i in 0..3 {
            let mut d = Draft::new(db, NoteTarget::Media(target.media)).unwrap();
            d.markdown = format!("# 本片笔记 {i}\n{body}");
            d.save(db).unwrap();
        }
        let digest = work::digest(db, target).unwrap();
        bench("5_study_catalog_read_300_profile_notes", 5, || {
            work::run(db, &guard, target, entry.mode, Some(&digest), Work::Read)
                .result
                .unwrap()
                .rows
                .len()
        });
    });
}
