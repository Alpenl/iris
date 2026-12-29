//! A native button owns a single request for the selected cue. Neither an
//! incoming transport command nor text inside the SRT can manufacture a click.
use super::{
    super::{
        AppendTarget, BUSY, CHANGED, DbError, Guard, Invocation, NoteTarget, Outcome, Scene, Work,
        work,
    },
    Capability, Context, Contribution, Control, Cut, Desktop, Document, Duration, Rc, Window,
    allowed, foreground,
};
use iris_app::{Action, resume::TimeLink};
use iris_data::db::Database;
use iris_plugin_host::highlights::{
    ErrorCode, Host,
    delivery::Position,
    study::{Captured, Insertion},
};
use std::time::Instant;

#[derive(PartialEq, Eq)]
pub(super) struct Citation {
    cut: Cut,
    marker: TimeLink,
}

impl Citation {
    pub(super) fn resolve(&self, db: &Database<'_>, guard: &Guard) -> Result<Duration, DbError> {
        guard.check()?;
        let target = self.cut.target;
        let digest = work::digest(db, target)?;
        let requested = NoteTarget::Media(target.media).seek(
            &self.marker,
            target.media,
            &digest,
            self.cut.duration,
        );
        guard.check()?;
        match requested {
            Some(Action::Seek(position)) => Ok(position),
            _ => Err(DbError::Stale),
        }
    }
}

impl Document {
    pub(super) fn citation(&self) -> Option<Citation> {
        let line = self.lines.selected()?;
        Some(Citation {
            cut: self.cut,
            marker: TimeLink {
                position_ms: line.span.start,
                media: Some(self.digest.clone()),
            },
        })
    }

    pub(super) fn quote(
        &self,
        host: &mut Host<'_>,
        event: Invocation,
        scene: Scene,
        target: AppendTarget,
    ) -> Result<Work, ErrorCode> {
        let line = self.lines.selected().ok_or(ErrorCode::BadState)?;
        if scene.key != self.cut.target.media
            || u128::from(scene.duration_ms) != self.cut.duration.as_millis()
        {
            return Err(ErrorCode::StaleHandle);
        }
        let position = Position {
            scene,
            ms: line.span.start,
            digest: &self.digest,
        };
        let mut work = None;
        Insertion::begin(host, event, target, position)?.finish(
            host,
            Some(target),
            position,
            Captured::Subtitle(line.text.to_string()),
            |to, item| {
                work = Some(Work::Insert(to, item));
                Outcome::Unknown
            },
        )?;
        work.ok_or(ErrorCode::Denied)
    }
}

/// Constructed only by the continuation of a foreground native click. Kept
/// on the stack so no pending/global flag can enable a different command.
pub(in crate::ui) struct Link<'a> {
    window: &'a Window,
    guard: &'a Guard,
    citation: &'a Citation,
}

impl Link<'_> {
    pub(in crate::ui) fn permits(
        &self,
        view: &Desktop,
        action: Action,
        cx: &Context<Desktop>,
    ) -> bool {
        let Some(panel) = view.study.panel.as_ref() else {
            return false;
        };
        let Some(doc) = panel.transcript.as_ref() else {
            return false;
        };
        foreground(self.window)
            && !view.choosing
            && !view.non_study_modal_open()
            && view.study.notes.is_none()
            && !view.study.marks.is_open()
            && !panel.discard
            && panel.review.is_none()
            && panel
                .pending
                .as_ref()
                .is_some_and(|p| p.same_token(&self.guard.stop))
            && self.guard.active()
            && view.study_live(cx)
            && view.study.entry.as_deref().is_some_and(allowed)
            && view.transcript_cut() == Some(doc.cut)
            && panel
                .catalog
                .as_ref()
                .is_some_and(|c| c.digest == doc.digest)
            && doc.citation().as_ref() == Some(self.citation)
            && action == Action::Seek(Duration::from_millis(self.citation.marker.position_ms))
    }
}

impl Desktop {
    pub(super) fn use_transcript(
        &mut self,
        entry: Rc<Contribution>,
        action: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.study.panel else {
            return;
        };
        let Some(doc) = &panel.transcript else {
            return;
        };
        let Some(scene) = self.study_scene(&entry) else {
            return;
        };
        let cap = Capability::ReadSubtitleCue;
        let Some(mut guard) = self.study_guard(&entry, cap, cx) else {
            self.revoke_study(window, cx);
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        guard.limit(deadline);
        if action == Control::Quote {
            let Some(row) = panel.row() else {
                return;
            };
            let result = entry.call(self, cap, cx, |host, binding| {
                let event = Invocation::begin(host, binding, deadline)?;
                doc.quote(host, event, scene, row)
            });
            match result {
                Ok(task) => self.study_work(guard, task, None, window, cx),
                Err(_) => self.study_done("无法验证所选句或写入授权，没有摘录。", window, cx),
            }
            return;
        }
        if action != Control::Jump {
            return;
        }
        let Some(citation) = doc.citation() else {
            return;
        };
        let Some(profile) = self.profile.as_ref() else {
            self.study_done(CHANGED, window, cx);
            return;
        };
        let writer = guard.clone();
        let Ok(task) = profile.submit(move |db| {
            let position = citation.resolve(db, &writer)?;
            Ok::<_, DbError>((citation, position))
        }) else {
            self.study_done(BUSY, window, cx);
            return;
        };
        self.study_pending(&guard, "正在核对所选句和当前媒体…", window, cx);
        cx.spawn_in(window, async move |weak, cx| {
            let reply = task.recv().await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view.study_current(&guard, window, cx) {
                    return;
                }
                let Ok(Ok((citation, position))) = reply else {
                    view.study_done(CHANGED, window, cx);
                    return;
                };
                if view.study_scene(&entry) != Some(scene) {
                    view.study_done(CHANGED, window, cx);
                    return;
                }
                let link = Link {
                    window,
                    guard: &guard,
                    citation: &citation,
                };
                let sent = view.perform_with_link(Action::Seek(position), Some(link), cx);
                if let Some(doc) = view
                    .study
                    .panel
                    .as_mut()
                    .and_then(|p| p.transcript.as_mut())
                {
                    doc.sent = sent;
                }
                let status = if sent.is_some() {
                    "已请求定位，等待播放器回执。"
                } else {
                    "当前无法定位，请核对授权和媒体后重试。"
                };
                view.study_done(status, window, cx);
            });
        })
        .detach();
    }
}
