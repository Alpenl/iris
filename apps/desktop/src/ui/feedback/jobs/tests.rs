//! Exercise the exact jobs used by the overlay through two independent
//! window clients. Every profile and export belongs to the isolated fixture.
use super::*;
use crate::profile::{Pending, ProfileClient, ProfileWorker};
use futures::executor::block_on;
use iris_app::diagnostics::{Diagnostics, Scope};
use iris_data::ProfileMode;
use std::{fs, sync::mpsc, time::Duration};

mod attachments;

type Reply = Pending<Result<Draft, DbError>>;

fn queue_in(
    client: &ProfileClient,
    request: Request,
    token: CancelToken,
    window: WindowLive,
) -> Reply {
    let (profile, session) = (client.profile_id(), client.session_id());
    client
        .submit(move |db| request.run(db, profile, session, &token, &window))
        .unwrap()
}

fn queue(client: &ProfileClient, request: Request, token: CancelToken) -> Reply {
    let owner = Diagnostics::new(Scope::Normal);
    let window = owner.window_live();
    let (profile, session) = (client.profile_id(), client.session_id());
    client
        .submit(move |db| {
            let _keep_open = owner;
            request.run(db, profile, session, &token, &window)
        })
        .unwrap()
}

fn finish(pending: Reply) -> Result<Draft, DbError> {
    block_on(pending.recv()).unwrap()
}

fn start_worker(root: &tempfile::TempDir) -> ProfileWorker {
    block_on(ProfileWorker::start(
        root.path().into(),
        ProfileMode::Normal,
    ))
    .unwrap()
}

fn try_run(client: &ProfileClient, request: Request) -> Result<Draft, DbError> {
    finish(queue(client, request, CancelToken::new()))
}

fn run(client: &ProfileClient, request: Request) -> Draft {
    try_run(client, request).unwrap()
}

#[test]
fn a_reopened_draft_uses_the_editors_character_and_accessibility_limits() {
    assert!(editable(&"🎬".repeat(4_000)));
    assert!(!editable(&"🎬".repeat(4_001)));
    assert!(editable(&format!("e{}", "\u{301}".repeat(127))));
    assert!(!editable(&format!("e{}", "\u{301}".repeat(128))));
}

#[test]
fn a_reread_is_not_approval_and_a_late_restore_cannot_reinstate_a_peers_old_text() {
    use Command::{Delete, Replace, Restore, Retry, Save, ShowDraft};
    let root = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let client = writer.client();
    let peer = writer.client();
    let owner = Diagnostics::new(Scope::Normal);
    let mut drafts = Drafts::default();
    let own = FeedbackPreview::new("当前未保存的文字", &owner).unwrap();
    let first = run(&client, drafts.request(Retry, None).unwrap());
    let empty = first.revision();
    assert_eq!(drafts.accept(first, Retry, false), Ok(Storage::Empty));
    let old_save = drafts.request(Save, Some(&own)).unwrap();
    assert!(drafts.request(Replace, Some(&own)).is_none());
    let original = run(
        &peer,
        Request::Replace(empty, Some("其他窗口的文字".into())),
    );
    assert!(drafts.changed(original.revision().generation()));
    assert!(matches!(try_run(&client, old_save), Err(DbError::Conflict)));

    // Opening or refreshing discovers only presence. Composition started
    // during an explicit read also prevents us from showing its result.
    for (action, composing) in [(Retry, false), (ShowDraft, true)] {
        let read = run(&client, drafts.request(action, None).unwrap());
        assert_eq!(drafts.accept(read, action, composing), Ok(Storage::Written));
        assert!(drafts.shown().is_none());
        for denied in [Save, Replace, Restore, Delete] {
            assert!(drafts.request(denied, Some(&own)).is_none());
        }
    }
    let shown = run(&client, drafts.request(ShowDraft, None).unwrap());
    assert_eq!(
        drafts.accept(shown, ShowDraft, false),
        Ok(Storage::Reviewed)
    );
    assert_eq!(drafts.shown(), Some("其他窗口的文字"));
    assert!(drafts.request(Save, Some(&own)).is_none());
    // Composition can also begin while the writer rechecks the revision
    // selected for restore. A fresh read is required before another action.
    let interrupted = run(&client, drafts.request(Restore, None).unwrap());
    assert_eq!(
        drafts.accept(interrupted, Restore, true),
        Ok(Storage::Written)
    );
    assert!(drafts.shown().is_none());
    for denied in [Restore, Delete, Replace] {
        assert!(drafts.request(denied, Some(&own)).is_none());
    }
    let reread = run(&client, drafts.request(ShowDraft, None).unwrap());
    assert_eq!(
        drafts.accept(reread, ShowDraft, false),
        Ok(Storage::Reviewed)
    );
    assert_eq!(drafts.shown(), Some("其他窗口的文字"));
    let late = run(&client, drafts.request(Restore, None).unwrap());
    let old_delete = drafts.request(Delete, None).unwrap();
    let changed = run(
        &peer,
        Request::Replace(original.revision(), Some("新修订".into())),
    );
    assert!(drafts.changed(changed.revision().generation()));
    assert_eq!(drafts.accept(late, Restore, false), Err(DbError::Conflict));
    assert!(drafts.shown().is_none());
    assert!(drafts.request(Replace, Some(&own)).is_none());
    assert!(matches!(
        try_run(&client, old_delete),
        Err(DbError::Conflict)
    ));
    assert_eq!(own.text(), "当前未保存的文字");
    let fresh = run(&client, drafts.request(ShowDraft, None).unwrap());
    assert_eq!(
        drafts.accept(fresh, ShowDraft, false),
        Ok(Storage::Reviewed)
    );
    assert!(!drafts.changed(original.revision().generation()));
    assert!(!drafts.changed(changed.revision().generation()));
    assert_eq!(drafts.shown(), Some("新修订"));
    let accepted = run(&client, drafts.request(Replace, Some(&own)).unwrap());
    assert_eq!(
        drafts.accept(accepted, Replace, false),
        Ok(Storage::Reviewed)
    );
    assert_eq!(run(&peer, Request::Read(None)).text(), Some(own.author()));
    writer.shutdown().unwrap();
}

#[test]
fn replacing_a_draft_with_the_same_generation_and_length_requires_a_fresh_review() {
    use Command::{Delete, Replace, Restore, Retry, ShowDraft};
    let root = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let client = writer.client();
    let empty = run(&client, Request::Read(None));
    let original = run(
        &client,
        Request::Replace(empty.revision(), Some("line-A".into())),
    );
    let mut drafts = Drafts::default();
    let shown = run(&client, drafts.request(ShowDraft, None).unwrap());
    assert_eq!(
        drafts.accept(shown, ShowDraft, false),
        Ok(Storage::Reviewed)
    );
    let owner = Diagnostics::new(Scope::Normal);
    let current = FeedbackPreview::new("未保存的本次文字", &owner).unwrap();
    let stale = [Restore, Replace, Delete].map(|cmd| drafts.request(cmd, Some(&current)).unwrap());

    // A restored file can legitimately carry the same counter. Retain
    // both fixture files so the old object identity cannot be recycled.
    let path = root.path().join("iris-next/feedback-draft.json");
    let backup = root.path().join("old-draft.json");
    let initial = fs::read_to_string(&path).unwrap();
    let replaced = initial.replace("line-A", "line-B");
    assert_ne!(initial, replaced);
    assert_eq!(initial.len(), replaced.len());
    fs::rename(&path, &backup).unwrap();
    fs::write(&path, &replaced).unwrap();
    for request in stale {
        assert!(matches!(try_run(&client, request), Err(DbError::Conflict)));
        assert_eq!(fs::read_to_string(&path).unwrap(), replaced);
    }
    assert_eq!(fs::read_to_string(&backup).unwrap(), initial);
    assert_eq!(current.text(), "未保存的本次文字");
    drafts.forget();
    let found = run(&client, drafts.request(Retry, None).unwrap());
    assert_eq!(
        found.revision().generation(),
        original.revision().generation()
    );
    assert!(found.revision() != original.revision());
    assert_eq!(drafts.accept(found, Retry, false), Ok(Storage::Written));
    assert!(drafts.request(Restore, None).is_none());
    let shown = run(&client, drafts.request(ShowDraft, None).unwrap());
    assert_eq!(
        drafts.accept(shown, ShowDraft, false),
        Ok(Storage::Reviewed)
    );
    let restored = run(&client, drafts.request(Restore, None).unwrap());
    assert_eq!(restored.text(), Some("line-B"));
    writer.shutdown().unwrap();
}

#[test]
fn a_profile_draft_that_cannot_be_previewed_is_left_intact_and_does_not_authorize_writes() {
    let root = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let client = writer.client();
    let mut base = run(&client, Request::Read(None)).revision();
    // Simulate a record accepted by the file schema but unsuitable for the
    // feedback editor. It must never be exposed as a normal text draft.
    let file = root.path().join("iris-next/feedback-draft.json");
    for body in [
        "synthetic://example.invalid/private".to_owned(),
        format!("e{}", "\u{301}".repeat(128)),
    ] {
        let seed = client
            .submit(move |db| feedback::replace(db, base, Some(&body), || true))
            .unwrap();
        base = finish(seed).unwrap().revision();
        let before = fs::read(&file).unwrap();
        for request in [Request::Read(None), Request::Read(Some(base))] {
            assert!(matches!(try_run(&client, request), Err(DbError::Corrupt)));
        }
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    writer.shutdown().unwrap();
}

#[test]
fn two_open_editors_cannot_restore_replace_or_delete_an_obsolete_draft() {
    let root = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let first = writer.client();
    let second = writer.client();
    let empty = run(&first, Request::Read(None)).revision();
    let other = run(&second, Request::Read(None)).revision();
    let a = queue(
        &first,
        Request::Replace(empty, Some("第一份".into())),
        CancelToken::new(),
    );
    let b = queue(
        &second,
        Request::Replace(other, Some("过期内容".into())),
        CancelToken::new(),
    );
    // Consume the replies in the opposite order from submission.
    assert!(matches!(finish(b), Err(DbError::Conflict)));
    let first_reply = finish(a).unwrap();
    assert_eq!(first_reply.text(), Some("第一份"));
    for rejected in [
        "synthetic://example.invalid/private.mov",
        "token=synthetic",
        "文字\nplayer open 1",
        &format!("e{}", "\u{301}".repeat(128)),
    ] {
        let invalid = Request::Replace(first_reply.revision(), Some(rejected.into()));
        assert!(matches!(try_run(&first, invalid), Err(DbError::Invalid)));
    }
    assert_eq!(
        run(&second, Request::Read(Some(first_reply.revision()))).text(),
        Some("第一份")
    );
    let displayed = run(&second, Request::Read(None)).revision();
    let saved = run(
        &first,
        Request::Replace(first_reply.revision(), Some("第二份".into())),
    );
    assert!(saved.revision().generation() > displayed.generation());
    for stale in [
        Request::Read(Some(displayed)),
        Request::Replace(displayed, None),
    ] {
        assert!(matches!(try_run(&second, stale), Err(DbError::Conflict)));
    }
    let fresh = run(&second, Request::Read(Some(saved.revision())));
    assert_eq!(fresh.text(), Some("第二份"));
    let removed = run(&first, Request::Replace(saved.revision(), None));
    assert!(removed.revision().generation() > fresh.revision().generation());
    for stale in [
        Request::Read(Some(fresh.revision())),
        Request::Replace(other, Some("旧草稿".into())),
    ] {
        assert!(matches!(try_run(&second, stale), Err(DbError::Conflict)));
    }
    assert!(run(&second, Request::Read(None)).text().is_none());
    writer.shutdown().unwrap();
}

#[test]
fn cancellation_while_queued_and_a_late_owner_do_not_resurrect_or_erase_text() {
    let root = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let first = writer.client();
    let initial = run(&first, Request::Read(None));
    let saved = run(
        &first,
        Request::Replace(initial.revision(), Some("仍需保留".into())),
    );
    let (release, gate) = mpsc::channel();
    let block = first
        .submit(move |_| gate.recv_timeout(Duration::from_secs(5)).unwrap())
        .unwrap();
    let job = Job {
        token: CancelToken::new(),
        command: Command::Delete,
    };
    let pending = queue(
        &writer.client(),
        Request::Replace(saved.revision(), None),
        job.token.clone(),
    );
    drop(job);
    release.send(()).unwrap();
    block_on(block.recv()).unwrap();
    assert!(matches!(finish(pending), Err(DbError::Stale)));
    writer.shutdown().unwrap();
    let reopened = start_worker(&root);
    let current = reopened.client();
    assert!(matches!(
        try_run(&current, Request::Read(Some(saved.revision()))),
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        try_run(&current, Request::Replace(saved.revision(), None)),
        Err(DbError::Stale)
    ));
    assert_eq!(run(&current, Request::Read(None)).text(), Some("仍需保留"));
    reopened.shutdown().unwrap();
}

#[test]
fn a_real_draft_and_text_export_keep_different_approved_fields() {
    use super::super::privacy;
    use crate::startup::Mode;
    use iris_app::diagnostics::{Diagnostics, Fault, Scope};
    let root = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let first = writer.client();
    let mut diagnostics = Diagnostics::new(Scope::Normal);
    diagnostics.record_open(&Err::<(), _>("synthetic://guest@example.invalid/film.mov"));
    let (recording, ticket) = privacy::inspect(Mode::Normal, &diagnostics, |counts| {
        assert_eq!(counts, "player open 1\n");
    });
    assert_eq!(recording, Some(true));
    privacy::change_recording(
        Mode::Normal,
        &mut diagnostics,
        false,
        crate::ui::kit::Appearance::default(),
    );
    diagnostics.record_error(Fault::Decoder);
    assert!(diagnostics.current_local(&ticket.unwrap()));
    let mut approved = FeedbackPreview::new("  原文与空格 🎬  ", &diagnostics).unwrap();
    assert!(approved.include_errors(&diagnostics));
    let initial = run(&first, Request::Read(None));
    let saved = run(
        &first,
        Request::Replace(initial.revision(), Some(approved.author().to_owned())),
    );
    let restored = run(&writer.client(), Request::Read(Some(saved.revision())));
    assert_eq!(restored.text(), Some("  原文与空格 🎬  "));
    let body = destination.path().join("iris-feedback.txt");
    assert!(!body.exists());
    let review = export::Review::new(approved, None);
    review
        .save(destination.path(), &CancelToken::new())
        .unwrap();
    assert_eq!(
        fs::read_to_string(&body).unwrap(),
        "  原文与空格 🎬  \n\n本机错误摘要\nplayer open 1\n"
    );
    let revoked = tempfile::tempdir().unwrap();
    privacy::change_recording(
        Mode::Normal,
        &mut diagnostics,
        true,
        crate::ui::kit::Appearance::default(),
    );
    assert!(review.current(&diagnostics));
    diagnostics.record_error(Fault::Worker);
    assert_eq!(
        review.save(revoked.path(), &CancelToken::new()),
        Err(export::SaveError::Cancelled)
    );
    assert_eq!(fs::read_dir(revoked.path()).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(body).unwrap(), review.text());
    writer.shutdown().unwrap();
    let reopened = start_worker(&root);
    let draft = run(&reopened.client(), Request::Read(None));
    assert_eq!(draft.text(), Some("  原文与空格 🎬  "));
    reopened.shutdown().unwrap();
}

#[test]
fn closing_window_diagnostics_aborts_queued_draft_write_even_before_job_drop() {
    let root = tempfile::tempdir().unwrap();
    let writer = start_worker(&root);
    let client = writer.client();
    let initial = run(&client, Request::Read(None));
    let saved = run(
        &client,
        Request::Replace(initial.revision(), Some("保留原草稿".into())),
    );
    let mut owner = Diagnostics::new(Scope::Normal);
    let window_live = owner.window_live();
    let (release, gate) = mpsc::channel();
    let block = client
        .submit(move |_| gate.recv_timeout(Duration::from_secs(5)).unwrap())
        .unwrap();
    // Simulate Desktop::stop calling diagnostics.close() while Job::drop has not yet run.
    let job = Job {
        token: CancelToken::new(),
        command: Command::Replace,
    };
    let pending = queue_in(
        &writer.client(),
        Request::Replace(saved.revision(), Some("关窗后不应落盘的新草稿".into())),
        job.token.clone(),
        window_live,
    );
    owner.close();
    release.send(()).unwrap();
    block_on(block.recv()).unwrap();
    assert!(matches!(finish(pending), Err(DbError::Stale)));
    drop(job);
    assert_eq!(
        run(&writer.client(), Request::Read(None)).text(),
        Some("保留原草稿")
    );
    writer.shutdown().unwrap();
}
