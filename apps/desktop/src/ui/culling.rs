//! A granted comparison surface. Its right-hand candidate is a reference,
//! never an open request or a second queue. All paths stay with the host.
mod copy;
mod presentation;
mod reference;
#[cfg(test)]
mod tests;
mod viewport;
mod work;

use super::{Desktop, controls::command_button};
use crate::startup::Mode;
use copy::Plan;
use gpui::{Context, KeyDownEvent, RenderImage, Subscription, Task, WeakFocusHandle, Window};
use iris_app::{
    LocalBatch, OpenIntent, file_intent,
    playlist::SourceBrowser,
    resume::{MediaKey, Target},
    shortcuts::{
        Chord, Command, Content, Focus,
        extension::{Availability, ExtensionBindings, Review, Status},
    },
};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use iris_data::annotations::MarkSnapshot;
use iris_plugin_host::{
    ProfileMode,
    culling::{Album, Contribution, Folder, Permit, PhotoFilter, PhotoRatingFilter, Use},
    grants::Scope,
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use presentation::{Action, Controls};
use std::{
    rc::Rc,
    sync::{Arc, Weak},
    time::Instant,
};

const COMPARE: Command = Command::PhotoCompare;
const BUSY: &str = "资料库暂不可用，请稍后重试。";
const CHANGED: &str = "照片或目录已改变，请重新打开。";
const STOPPED: &str = "操作已取消或授权已失效。";

#[derive(Clone)]
struct Job {
    display: Arc<Permit>,
    stop: CancelToken,
    marks: Option<Arc<Permit>>,
}

impl Job {
    fn new(display: Arc<Permit>, marks: Option<Arc<Permit>>) -> Option<Self> {
        let stop = display.token().child().ok()?;
        if let Some(grant) = &marks {
            grant.token().link(&stop).ok()?;
        }
        let job = Self {
            display,
            stop,
            marks,
        };
        job.check().ok()?;
        Some(job)
    }

    /// Even an identical album under a fresh view needs fresh user decisions.
    fn check_origin(&self, display: &Weak<Permit>) -> Result<(), &'static str> {
        if self.marks.is_none() || !display.ptr_eq(&Arc::downgrade(&self.display)) {
            return Err(STOPPED);
        }
        self.check()
    }

    fn check(&self) -> Result<(), &'static str> {
        if self.stop.is_cancelled()
            || !self.display.active()
            || self.marks.as_ref().is_some_and(|m| !m.active())
        {
            Err(STOPPED)
        } else {
            Ok(())
        }
    }
}

struct Authorized {
    target: Target,
    entry: Contribution,
}

/// These are the choices on the confirmation page. A different command
/// in the same installation can request exactly the same capabilities.
pub(super) struct Approval {
    pub(super) folder: Folder,
    pub(super) command: String,
    pub(super) marks: bool,
}

impl Approval {
    pub(super) fn matches(
        &self,
        entry: &Contribution,
        index: &ManifestIndex,
        session: &Session,
    ) -> bool {
        let purpose = if self.marks { Use::Marks } else { Use::Compare };
        self.command == iris_plugin_host::runner::PHOTO_COMPARE
            && self.command == entry.command()
            && self.marks == entry.marks_expiry().is_some()
            && entry.available(index, std::slice::from_ref(session), self.folder, purpose)
    }
}

#[derive(Default)]
pub(super) struct Culling {
    pub(super) bindings: ExtensionBindings<Registration>,
    selected: Option<Authorized>,
    panel: Option<Panel>,
}

impl Culling {
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some()
    }
}

struct Panel {
    prior: WeakFocusHandle,
    _watch: Subscription,
    _expiry: Task<()>,
    display: Arc<Permit>,
    controls: Rc<Controls>,
    resume_focus: Option<Action>,
    album: Album,
    views: viewport::Viewports,
    last_rating: Option<Box<reference::Rating>>,
    left: Arc<RenderImage>,
    image: Option<Arc<RenderImage>>,
    stamp: Option<FileStamp>,
    can_mark: bool,
    marks: Option<MarkSnapshot>,
    filter: PhotoFilter,
    review: Option<Review<Registration>>,
    plan: Option<Plan>,
    retry: Option<copy::Retry>,
    receipt: Option<copy::Receipt>,
    reading_receipt: bool,
    page: usize,
    pending: Option<CancelToken>,
    status: String,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.display.cancel();
        if let Some(stop) = self.pending.take() {
            stop.cancel();
        }
    }
}

fn selected_directory(
    batch: &LocalBatch,
    source: &SourceBrowser,
    scope: Scope,
    left: MediaKey,
) -> Option<Folder> {
    let slot = batch.start_row()?;
    let item = batch.items().get(slot)?;
    if source.profile() != left.profile
        || source.row(slot.checked_sub(1)?)?.media() != left
        || source.len() + 1 != batch.items().len()
        || file_intent(item.path()?) != OpenIntent::Image
        || !matches!(scope, Scope::Normal {profile, window, view, media}
            if profile != 0 && profile == left.profile.0
                && window != 0 && view != 0 && media != 0)
        || source.scope() == 0
        || source.revision() == 0
        || left.content.0 == 0
        || left.revision.0 == 0
        || !matches!(
            batch.items().first()?.intent(),
            OpenIntent::Directory { truncated: false }
        )
    {
        return None;
    }
    Some(Folder {
        scope,
        source: source.scope(),
        revision: source.revision(),
        left,
    })
}

fn directory_album(batch: &LocalBatch, source: &SourceBrowser, folder: Folder) -> Option<Album> {
    if selected_directory(batch, source, folder.scope, folder.left) != Some(folder) {
        return None;
    }
    let (directory, files) = batch.items().split_first()?;
    let rows = files.iter().enumerate().filter_map(|(i, file)| {
        let path = file.path()?;
        if file_intent(path) != OpenIntent::Image {
            return None;
        }
        Some((source.row(i)?.media(), path.to_owned()))
    });
    Album::new(directory.path()?, folder.left, rows)
}

impl Desktop {
    /// Losing focus cancels the original queued command permanently. A
    /// subsequent focus event must not revive its approval or a pending write.
    pub(super) fn watch_culling_job(
        stop: &CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 2] {
        let blur = stop.clone();
        let hide = stop.clone();
        [
            cx.observe_window_activation(window, move |_, window, _| {
                if !window.is_window_active() {
                    blur.cancel();
                }
            }),
            cx.observe_window_visibility(window, move |_, visibility, _, _| {
                if !visibility.is_visible() {
                    hide.cancel();
                }
            }),
        ]
    }

    /// Only the current selected row of an explicit directory grant can
    /// supply siblings. Browsing a different folder must not follow playback.
    pub(super) fn culling_folder(&self, scope: Scope) -> Option<Folder> {
        let target = self.current_progress()?;
        let profile = self.profile.as_ref()?;
        if self.mode != Mode::Normal
            || target.mode != ProfileMode::Normal
            || profile.session_id() != target.session
            || profile.profile_id() != target.media.profile.0
            || self.command_owner() != Some(target.load)
            || self.shortcut_content() != Content::Image
            || self.video.bitmap().is_none()
        {
            return None;
        }
        selected_directory(
            self.inputs.gallery_batch(),
            self.inputs.gallery_source()?,
            scope,
            target.media,
        )
    }

    pub(super) fn comparison_album(&self, folder: Folder) -> Option<Album> {
        if self.culling_folder(folder.scope) != Some(folder) {
            return None;
        }
        directory_album(
            self.inputs.gallery_batch(),
            self.inputs.gallery_source()?,
            folder,
        )
    }

    /// Attach only the host contribution created by the current approval.
    /// Neither a shortcut nor opening the panel may acquire new permissions.
    pub(super) fn bind_culling(&mut self, entry: Contribution, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.current_progress() else {
            return false;
        };
        if self.modal_open()
            || self.choosing
            || self.culling.selected.is_some()
            || !self.approved_comparison(&entry, cx)
        {
            return false;
        }
        self.culling.selected = Some(Authorized { target, entry });
        cx.notify();
        true
    }

    fn culling_entry(&self) -> Option<&Contribution> {
        let selected = self.culling.selected.as_ref()?;
        (self.target == Some(selected.target)).then_some(&selected.entry)
    }

    pub(super) fn culling_allowed(&self, purpose: Use, cx: &Context<Self>) -> bool {
        self.culling_entry().is_some_and(|entry| {
            (purpose == Use::Compare || entry.marks_expiry().is_some())
                && self.approved_comparison(entry, cx)
        })
    }

    pub(super) fn culling_status(&self, cx: &Context<Self>) -> Status {
        let access = match self.culling.selected.as_ref() {
            None => Availability::Missing,
            Some(selected) if self.culling_allowed(Use::Compare, cx) => {
                Availability::Ready(selected.entry.owner())
            }
            Some(selected) => {
                let enabled = self.plugin_center.read(cx).inspect(|index, sessions| {
                    let owner = selected.entry.owner();
                    index.get(owner).is_some() && sessions.iter().any(|s| s.is_enabled(owner))
                });
                if enabled == Some(true) {
                    Availability::Locked
                } else {
                    Availability::Disabled
                }
            }
        };
        self.culling
            .bindings
            .status(&self.keymap, COMPARE, Content::Image, access)
    }

    fn culling_permit(&self, purpose: Use, cx: &mut Context<Self>) -> Option<Arc<Permit>> {
        if !self.culling_allowed(purpose, cx) {
            return None;
        }
        let entry = self.culling_entry()?;
        self.plugin_center.update(cx, |center, cx| {
            let result = center.edit(|index, sessions| {
                entry
                    .start(index, sessions, entry.folder(), purpose)
                    .ok()
                    .map(Arc::new)
            });
            cx.notify();
            result.flatten()
        })
    }

    pub(super) fn culling_shortcut(
        &mut self,
        focus: Focus,
        key: &Chord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.culling_status(cx) != Status::Restored {
            return false;
        }
        let Some(entry) = self.culling_entry() else {
            return false;
        };
        if self.culling.bindings.resolve(
            &self.keymap,
            self.shortcut_content(),
            focus,
            key,
            entry.owner(),
        ) != Some(COMPARE)
        {
            return false;
        }
        self.begin_culling(window, cx)
    }

    pub(super) fn begin_culling(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modal_open()
            || self.choosing
            || !window.is_window_active()
            || !window.is_visible()
            || !self.culling_allowed(Use::Compare, cx)
        {
            return false;
        }
        let Some(entry) = self.culling_entry() else {
            return false;
        };
        let Some(album) = self.comparison_album(entry.folder()) else {
            self.message = Some("请从同一目录中选择至少两张照片。");
            cx.notify();
            return false;
        };
        // Share the current still frame. Painting a second video stage here
        // would change the main viewport used for screenshots.
        let Some(left) = self.video.bitmap() else {
            return false;
        };
        let review = self
            .culling
            .bindings
            .review(&self.keymap, COMPARE, Content::Image, entry.owner())
            .ok();
        let marks_expiry = entry.marks_expiry();
        let can_mark = marks_expiry.is_some();
        let Some(display) = self.culling_permit(Use::Compare, cx) else {
            return false;
        };
        self.photo.release(cx);
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.shortcut_keys.clear();
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        let watch = cx.observe_in(&self.plugin_center, window, |view, _, window, cx| {
            if view.culling.is_open() && !view.culling_live(cx) {
                view.revoke_culling(window, cx);
            }
        });
        let expires_at = marks_expiry.map_or(display.expires(), |time| time.min(display.expires()));
        let expiry = expires_at.saturating_duration_since(Instant::now());
        let deadline = cx.background_executor().timer(expiry);
        let expires = cx.spawn_in(window, async move |view, cx| {
            deadline.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.culling.is_open() && !view.culling_live(cx) {
                    view.revoke_culling(window, cx);
                }
            });
        });
        self.culling.panel = Some(Panel {
            prior,
            _watch: watch,
            _expiry: expires,
            display,
            controls: Controls::new([Action::Close], cx),
            resume_focus: None,
            album,
            views: Default::default(),
            last_rating: None,
            left,
            image: None,
            stamp: None,
            can_mark,
            marks: None,
            filter: PhotoFilter {
                rating: PhotoRatingFilter::AtLeast(1),
                hide_rejected: true,
                ..Default::default()
            },
            review,
            plan: None,
            retry: None,
            receipt: None,
            reading_receipt: false,
            page: 0,
            pending: None,
            status: String::new(),
        });
        self.load_candidate(window, cx);
        if self.culling_live(cx)
            && self
                .culling
                .panel
                .as_ref()
                .is_some_and(|p| p.pending.is_some())
        {
            true
        } else {
            self.revoke_culling(window, cx);
            false
        }
    }

    fn culling_live(&self, cx: &Context<Self>) -> bool {
        self.culling.panel.as_ref().is_some_and(|p| {
            p.display.active() && (!p.can_mark || self.culling_allowed(Use::Marks, cx))
        }) && self.culling_allowed(Use::Compare, cx)
    }

    pub(super) fn close_culling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut panel) = self.culling.panel.take() {
            if let Some(old) = panel.image.take() {
                let _ = window.drop_image(old);
            }
            let prior = panel.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            drop(panel);
            window.focus(&prior, cx);
            cx.notify();
        }
    }

    pub(super) fn revoke_culling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_culling(window, cx);
        if let Some(selected) = self.culling.selected.take() {
            self.culling.bindings.revoke(selected.entry.owner());
        }
    }
}
