//! Only publish checked marker rows. Reads and writes use the shared profile
//! queue. The window holds a single outstanding read or edit for this cut.
mod panel;

use super::{Desktop, scale};
use crate::progress::markers::{Access, Draft, Read, Row};
use futures::FutureExt;
use gpui::{Context, Task};
use iris_app::{
    Action,
    resume::{Markers, Target},
    shortcuts::Command,
};
use iris_data::db::DbError;
use std::{rc::Rc, time::Duration};

type Cut = (Target, Duration);

#[derive(Default)]
pub(super) struct Notes {
    mount: Rc<()>,
    cut: Option<Cut>,
    row: Option<Row>,
    items: Option<Rc<Markers>>,
    pending: bool,
    draft: Option<Draft>,
    pressed: Option<String>,
    panel: Option<panel::Panel>,
    _read: Option<Task<bool>>,
}

impl Desktop {
    fn marker_access(&self) -> Option<Access<'_>> {
        Some(Access {
            client: self.profile.as_ref()?,
            tracking: self.tracking.as_ref(),
        })
    }

    fn marker_seek(&self, command: Command) -> Option<Action> {
        let forward = match command {
            Command::NextTimeMarker => true,
            Command::PrevTimeMarker => false,
            _ => return None,
        };
        let notes = self.timeline_notes()?;
        let marker = scale::adjacent(notes.playable(), self.player.state().position, forward)?;
        notes.seek(self.current_progress()?.media, &marker.id)
    }

    pub(in crate::ui) fn marker_available(&self, command: Command) -> bool {
        if self.marker_panel_open()
            || self.timeline.pressing()
            || self.timeline.notes.pending
            || !self.marker_access().is_some_and(|t| t.markers_ready())
        {
            return false;
        }
        if command == Command::AddTimeMarker {
            self.timeline.notes.draft.is_none()
                && self
                    .timeline_notes()
                    .is_some_and(|items| items.items().len() < Markers::LIMIT)
        } else {
            self.marker_seek(command).is_some()
        }
    }

    pub(in crate::ui) fn marker_command(&mut self, command: Command, cx: &mut Context<Self>) {
        if !self.marker_available(command) || self.timeline_range().is_none() {
            return;
        }
        self.cancel_preview(cx);
        if command == Command::AddTimeMarker {
            self.add_current_marker(cx);
        } else if let Some(action) = self.marker_seek(command) {
            self.perform(action, cx);
        }
    }

    pub(super) fn press_marker(&mut self) {
        self.timeline.notes.pressed = self.timeline.scrub.preview.and_then(|p| {
            if !p.pressed || p.fine.is_some() {
                return None;
            }
            let notes = self.timeline_notes()?;
            let mark = scale::nearest(notes.playable(), p.at(), p.range.duration, p.width)?;
            Some(mark.id.clone())
        });
    }

    /// A plain click on a marker seeks its exact timestamp. A drag, a
    /// changed marker row or a missed release keeps ordinary slider behavior.
    pub(super) fn clicked_marker(&mut self, ratio: Option<f32>) -> Option<Action> {
        let id = self.timeline.notes.pressed.take()?;
        let p = self.timeline.scrub.preview?;
        if p.dragged || p.fine.is_some() {
            return None;
        }
        let notes = self.timeline_notes()?;
        let mark = scale::nearest(
            notes.playable(),
            p.range.at(ratio?),
            p.range.duration,
            p.width,
        )?;
        if mark.id != id {
            return None;
        }
        notes.seek(self.current_progress()?.media, &id)
    }

    fn marker_cut(&self) -> Option<Cut> {
        let target = self.current_progress()?;
        let state = self.player.state();
        if state.still_image
            || self
                .tracking
                .as_ref()
                .is_some_and(|t| !t.current(&self.player, target))
        {
            return None;
        }
        Some((target, state.duration.filter(|t| !t.is_zero())?))
    }

    pub(super) fn timeline_notes(&self) -> Option<Rc<Markers>> {
        let notes = &self.timeline.notes;
        if self.marker_cut()? != notes.cut? {
            return None;
        }
        notes.items.clone()
    }

    fn read_markers(&mut self, cut: Cut, work: Read, edit: Option<Draft>, cx: &mut Context<Self>) {
        let saving = edit.is_some();
        self.timeline.notes.pending = true;
        let mount = self.timeline.notes.mount.clone();
        let receipt = cx.spawn(async move |weak, cx| {
            let result = work.await;
            let success = result.is_ok();
            let _ = weak.update(cx, |view, cx| {
                if view.marker_cut() != Some(cut)
                    || view.timeline.notes.cut != Some(cut)
                    || !Rc::ptr_eq(&mount, &view.timeline.notes.mount)
                {
                    return;
                }
                let a = view.appearance;
                let notes = &mut view.timeline.notes;
                notes.pending = false;
                match result {
                    Ok(row) => {
                        if let Some(items) = row.decode(cut.0, &view.player) {
                            notes.pressed = None;
                            notes.items = Some(Rc::new(items));
                            notes.row = Some(row);
                            if saving && notes.draft.take().is_some() {
                                view.message = Some(a.label("已在原位置追加标记","Added the marker at the original time"));
                            } else if saving {
                                view.message = Some(a.label(
                                    "已在当前播放位置添加标记",
                                    "Marked the current position",
                                ));
                            }
                        } else {
                            view.message = Some(a.label(
                                "时间标记与此媒体不匹配，已保留原记录",
                                "Markers do not match this media. The original markers are safe.",
                            ));
                            notes.row = None;
                            notes.items = None;
                        }
                    }
                    Err(DbError::Conflict) if saving => {
                        view.message = Some(a.label(
                            "标记有冲突。已保留原位置，请打开“时间标记与导出”核对。",
                            "Marker conflict. Original time retained. Open Time markers and export.",
                        ));
                        notes.draft = edit;
                        notes.row = None;
                        notes.items = None;
                        if let Some(load) = view.marker_access().and_then(|access| access.load_markers(&view.player,cut.0)) {
                            view.read_markers(cut,load,None,cx);
                        }
                    }
                    Err(_) => {
                        notes.row = None;
                        notes.items = None;
                        if saving {
                            view.message = Some(a.label(
                                "未能保存标记，请重新读取后重试",
                                "Could not save this marker. Reload and try again.",
                            ));
                        }
                    }
                }
                cx.notify();
            });
            success
        });
        if !saving {
            self.timeline.notes._read = Some(receipt);
            return;
        }
        // Keep an explicit edit alive across a rapid close or replacement.
        // The callback above may only update the originally mounted cut.
        let earlier = self.retiring.take();
        self.retiring = Some(
            cx.spawn(async move |weak, cx| {
                let saved = receipt.await;
                if let Some(done) = earlier {
                    done.await?;
                }
                if !saved
                    && weak
                        .update(cx, |view, _| view.player.phase() == iris_app::Phase::Closed)
                        .unwrap_or(true)
                {
                    return Err(iris_media::Error::Worker);
                }
                Ok(())
            })
            .shared(),
        );
    }

    pub(super) fn refresh_markers(&mut self, cx: &mut Context<Self>) {
        let cut = self.marker_cut();
        if self.timeline.notes.cut == cut {
            return;
        }
        self.timeline.notes = Notes {
            cut,
            ..Notes::default()
        };
        if let Some(cut) = cut
            && let Some(load) = self
                .marker_access()
                .and_then(|t| t.load_markers(&self.player, cut.0))
        {
            self.read_markers(cut, load, None, cx);
        }
    }

    pub(super) fn add_current_marker(&mut self, cx: &mut Context<Self>) {
        let a = self.appearance;
        let notes = &self.timeline.notes;
        let current = self.marker_cut();
        self.message = Some(if notes.pending {
            a.label(
                "正在更新标记，请稍后重试",
                "Updating markers. Try again in a moment.",
            )
        } else if notes.draft.is_some() {
            a.label(
                "请先在“时间标记与导出”核对待保存的标记。",
                "Review your pending marker in Time markers and export first.",
            )
        } else if current.is_none() {
            a.label(
                "请在普通模式下从资料库打开媒体后添加标记",
                "Open a library item in a normal window to add markers.",
            )
        } else if notes.cut != current || notes.row.is_none() {
            self.timeline.notes = Notes::default();
            self.refresh_markers(cx);
            a.label(
                "正在重新读取标记，请稍后重试",
                "Reloading markers. Try again in a moment.",
            )
        } else if let Some(cut) = current
            && let Some((draft, save)) = self
                .marker_access()
                .and_then(|t| t.add_marker(&self.player, cut.0, notes.row.as_ref()?))
        {
            self.read_markers(cut, save, Some(draft), cx);
            a.label("正在保存时间标记", "Saving marker")
        } else {
            a.label(
                "暂时无法添加标记，请检查播放位置和标记数量",
                "Check the playback position and marker limit.",
            )
        });
        cx.notify();
    }
}
