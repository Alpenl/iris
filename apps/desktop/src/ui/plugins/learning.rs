//! The plugin center owns approval. The native panels receive only the
//! selected, scoped contribution. A notification preview has no media grant.
mod comparison;
mod overlay;

use super::{
    Action, Desktop, Page, PluginCenter,
    catalog::{Lease, Offer, Purpose, Snapshot},
};
use crate::ui::{culling::Approval, study};
use gpui::{Context, EntityId, Subscription, Task, Window};
use iris_app::{LoadId, Phase, resume::Target};
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    Capability, HostSupport, ProfileMode,
    culling::{self, Folder},
    grants::{Access, Requester, Scope},
    highlights::native::Authorization,
    install::ReleaseVerifier,
    manifest::{ManifestIndex, Registration},
    runner::{self, Runner, ScriptPending},
    script::{Limits, ScriptEffects, ScriptPanelRender, ScriptRuntimeError},
    session::Session,
};
use std::{
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

const CHANGED: &str = "媒体、插件或授权已变化，请重新选择。";
const NO_ROUTE: &str = "当前版本不能执行这项操作。不会授予权限。";

fn learning_duration(state: iris_app::State) -> Option<u64> {
    let millis = u64::try_from(state.duration?.as_millis()).ok()?;
    (!state.still_image && millis != 0).then_some(millis)
}

fn approval_window(until: SystemTime, now: SystemTime) -> Result<Duration, &'static str> {
    until
        .duration_since(now)
        .ok()
        .filter(|r| !r.is_zero())
        .map(|r| r.min(Duration::from_secs(3600)))
        .ok_or(CHANGED)
}

fn lease_deadline(installation: &runner::Installation) -> Result<Instant, &'static str> {
    let (_, selected, trust) = installation;
    let release = trust
        .verify(selected.id(), selected.version())
        .map_err(|_| CHANGED)?;
    if release.sha256 != selected.sha256() || &release.source != selected.source() {
        return Err(CHANGED);
    }
    Ok(Instant::now() + approval_window(release.valid_until, SystemTime::now())?)
}

#[derive(Default)]
pub(in crate::ui) struct Contributions {
    window: Option<u64>,
    media: Option<(LoadId, u64)>,
    active: Option<Active>,
}

struct Active {
    lease: Lease,
    purpose: Purpose,
    context: ContextKey,
    duration_ms: Option<u64>,
    comparison: Option<Approval>,
    overlay: Option<overlay::Layer>,
    cancel: Option<CancelToken>,
    _watch: Subscription,
    _expiry: Task<()>,
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(token) = &self.cancel {
            token.cancel();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ContextKey {
    window: EntityId,
    profile: (u64, u64),
    load: Option<LoadId>,
    target: Option<Target>,
}

#[derive(Clone)]
pub(super) struct Review {
    pub(super) index: usize,
    pub(super) offer: Offer,
    pub(super) optional: Vec<Capability>,
    pub(super) blocked: Option<&'static str>,
    context: ContextKey,
    duration_ms: Option<u64>,
    scope: Scope,
    view: u64,
    load_gen: u64,
    folder: Option<Folder>,
}

enum Bound {
    Panel(PanelRequest, runner::Pending),
    Minutes(study::Contribution),
    Preview(runner::Pending),
    Overlay(runner::Pending),
    ScriptCommand(ScriptPending<ScriptEffects>),
    ScriptPanel(String, Capability, ScriptPending<ScriptPanelRender>),
}

enum PanelRequest {
    Comparison(culling::Contribution),
    Learning(study::Contribution, String),
}

struct Started {
    lease: Lease,
    bound: Bound,
}

impl Review {
    fn notification(&self) -> Access {
        Access::local(Capability::Notifications, Requester::User, self.view, 0)
    }

    fn support(&self) -> HostSupport<'static> {
        use Capability::*;
        const STUDY_CAPS: &[Capability] = &[
            UiDockPanel,
            UiSidebar,
            UiToolbar,
            UiModal,
            ReadState,
            ControlPlayback,
            ReadMediaAudio,
            ReadSubtitleCue,
            InsertVideoFrame,
            TranscribeAudio,
        ];
        const SCRIPT_PANEL_CAPS: &[Capability] = &[
            UiDockPanel,
            UiSidebar,
            UiToolbar,
            UiModal,
            ReadState,
            Notifications,
            Annotations,
            ControlPlayback,
        ];
        match self.offer.purpose {
            Purpose::Notifications => HostSupport {
                wasm: Runner::supports(runner::Mode::PreviewNotifications, self.notification()),
                capabilities: &[Notifications],
            },
            Purpose::Overlay => HostSupport {
                wasm: runner::Mode::overlay(self.scope)
                    .is_some_and(|(mode, access)| Runner::supports(mode, access)),
                capabilities: &[UiOverlay],
            },
            Purpose::Compare => HostSupport {
                wasm: self.offer.command == runner::PHOTO_COMPARE
                    && self.folder.is_some_and(|f| {
                        Runner::supports(
                            runner::Mode::comparison(f),
                            f.access(culling::Use::Compare),
                        )
                    }),
                capabilities: &[UiModal, Annotations],
            },
            Purpose::Highlights | Purpose::Study | Purpose::Minutes => HostSupport {
                wasm: self.offer.panel_command
                    && self
                        .context
                        .target
                        .and_then(|t| Lease::panel_mode(self.scope, t))
                        .is_some(),
                capabilities: STUDY_CAPS,
            },
            Purpose::ScriptCommand => HostSupport {
                wasm: false,
                capabilities: &[Notifications, ReadState, Annotations, ControlPlayback],
            },
            Purpose::ScriptPanel => HostSupport {
                wasm: false,
                capabilities: SCRIPT_PANEL_CAPS,
            },
        }
    }

    pub(super) fn supports(&self, capability: Capability) -> bool {
        self.support().capabilities.contains(&capability)
            && !(capability == Capability::ReadState
                && self.offer.optional.contains(&Capability::ReadMediaAudio))
    }

    fn access(&self, cap: Capability) -> Option<Access> {
        match self.offer.purpose {
            Purpose::Notifications => {
                (cap == Capability::Notifications).then(|| self.notification())
            }
            Purpose::Overlay => runner::Mode::overlay(self.scope)
                .map(|(_, access)| access)
                .filter(|access| access.capability() == cap),
            Purpose::Compare => Some(self.folder?.access(match cap {
                Capability::UiModal => culling::Use::Compare,
                Capability::Annotations => culling::Use::Marks,
                _ => return None,
            })),
            Purpose::ScriptCommand | Purpose::ScriptPanel => Some(Access::local(
                cap,
                Requester::User,
                self.view,
                self.load_gen,
            )),
            _ => study::access(self.scope, self.context.target?, cap),
        }
    }

    fn decisions(&self) -> Result<Vec<Access>, &'static str> {
        if let Some(problem) = self.blocked {
            return Err(problem);
        }
        if !self.offer.supported(self.support(), &self.optional) {
            return Err(NO_ROUTE);
        }
        self.offer
            .required
            .iter()
            .chain(&self.optional)
            .map(|c| self.access(*c).ok_or(CHANGED))
            .collect()
    }
}

impl Desktop {
    fn contribution_context(&self, cx: &Context<Self>) -> Option<ContextKey> {
        if self.mode != crate::startup::Mode::Normal
            || self.player.phase() == Phase::Closed
            || self.plugin_owner().entity_id() != self.plugin_center.entity_id()
        {
            return None;
        }
        let client = self.profile.as_ref()?;
        Some(ContextKey {
            window: cx.entity_id(),
            profile: (client.profile_id(), client.session_id()),
            load: self.command_owner(),
            target: self.current_media(),
        })
    }

    fn review_contribution(
        &self,
        snapshot: &Snapshot,
        index: usize,
        cx: &Context<Self>,
    ) -> Result<Review, &'static str> {
        let context = self.contribution_context(cx).ok_or("普通资料尚未就绪。")?;
        let offer = snapshot.offers.get(index).ok_or(CHANGED)?.clone();
        let view = self
            .plugin_center
            .read(cx)
            .next_activation(snapshot, context.profile, &offer)
            .ok_or(CHANGED)?;
        let is_script = matches!(offer.purpose, Purpose::ScriptCommand | Purpose::ScriptPanel);
        let window = if is_script {
            self.script_window_id
        } else {
            self.contributions.window.unwrap_or(view)
        };
        let media = if is_script {
            self.script_load_gen
        } else {
            context.load.map_or(0, |id| {
                self.contributions
                    .media
                    .filter(|(old, _)| *old == id)
                    .map_or(view, |(_, n)| n)
            })
        };
        let scope = Scope::normal(context.profile.0, window, view, media);
        let comparison = offer.purpose == Purpose::Compare;
        let folder = comparison.then(|| self.culling_folder(scope)).flatten();
        let is_study = matches!(
            offer.purpose,
            Purpose::Highlights | Purpose::Study | Purpose::Minutes
        );
        let duration_ms = is_study
            .then(|| learning_duration(self.player.state()))
            .flatten();
        let mut review = Review {
            index,
            offer,
            optional: vec![],
            blocked: None,
            context,
            duration_ms,
            scope,
            view,
            load_gen: self.script_load_gen,
            folder,
        };
        review.blocked = if comparison && folder.is_none() {
            Some("请先从已授权的资料库目录打开照片。")
        } else if review.offer.purpose == Purpose::Overlay && !self.overlay_target() {
            Some("请先打开视频或图片，再运行画面叠层命令。")
        } else if matches!(review.offer.purpose, Purpose::Study | Purpose::Highlights)
            && !review.offer.panel_command
        {
            Some("需更新插件。学习或高能面板需声明同名命令、面板权限和面板事件订阅。")
        } else if is_study
            && (context.target.is_none()
                || context.target.map(|t| t.load) != context.load
                || self.player.state().still_image)
        {
            Some("请先打开资料库中的本地影音。")
        } else if !review.offer.supported(review.support(), &[]) {
            Some(if comparison {
                "照片比较缺少执行器。不会授予权限。"
            } else {
                NO_ROUTE
            })
        } else if matches!(
            review.offer.purpose,
            Purpose::Notifications
                | Purpose::Overlay
                | Purpose::ScriptCommand
                | Purpose::ScriptPanel
        ) {
            None
        } else if comparison {
            folder
                .and_then(|f| self.comparison_album(f))
                .is_none()
                .then_some("请从同一目录中选择至少两张照片。")
        } else if duration_ms.is_none() {
            Some("直播或时长不确定的媒体无法使用此功能。")
        } else {
            None
        };
        Ok(review)
    }

    pub(super) fn review_action(
        &mut self,
        page: &Rc<Page>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let snapshot = &page.snapshot;
        let mut focus = Action::Refresh;
        let review = match action {
            Action::ReviewRun => self.review_contribution(snapshot, 0, cx)?,
            Action::NextRun => {
                let prev = page.run.as_ref().ok_or(CHANGED)?;
                focus = action;
                self.review_contribution(snapshot, (prev.index + 1) % snapshot.offers.len(), cx)?
            }
            Action::Optional(cap) => {
                let mut r = page.run.clone().ok_or(CHANGED)?;
                if r.blocked.is_some() || !r.offer.optional.contains(&cap) || !r.supports(cap) {
                    return Err(CHANGED);
                }
                if r.optional.contains(&cap) {
                    r.optional.retain(|&s| {
                        s != cap
                            && !(cap == Capability::ReadMediaAudio && s == Capability::ReadState)
                    });
                } else {
                    if cap == Capability::ReadMediaAudio
                        && r.offer.optional.contains(&Capability::ReadState)
                        && !r.optional.contains(&Capability::ReadState)
                    {
                        r.optional.push(Capability::ReadState);
                    }
                    r.optional.push(cap);
                }
                focus = action;
                r
            }
            _ => return Err(CHANGED),
        };
        let next = Page::review_run(snapshot.clone(), review, cx);
        next.focus(focus, window, cx);
        self.plugins.as_mut().ok_or(CHANGED)?.page = next;
        cx.notify();
        Ok(())
    }

    pub(in crate::ui) fn release_contributions(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.contributions.active.take() {
            self.plugin_center.update(cx, |center, cx| {
                if center.release_activation(&active.lease.id) {
                    cx.notify();
                }
            });
        }
    }

    pub(super) fn clear_contributions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.release_contributions(cx);
    }

    pub(super) fn cancel_preview_run(&mut self, cx: &mut Context<Self>) {
        if self
            .contributions
            .active
            .as_ref()
            .is_some_and(|a| a.cancel.is_some())
        {
            self.release_contributions(cx);
        }
    }

    fn current_contribution(&self, cx: &Context<Self>) -> Option<&Active> {
        let active = self.contributions.active.as_ref()?;
        if active.lease.expires <= Instant::now()
            || self.contribution_context(cx) != Some(active.context)
            || active
                .duration_ms
                .is_some_and(|d| learning_duration(self.player.state()) != Some(d))
            || active.comparison.as_ref().is_some_and(|r| {
                active.lease.scope != r.folder.scope
                    || self.culling_folder(active.lease.scope) != Some(r.folder)
            })
        {
            return None;
        }
        self.plugin_center
            .read(cx)
            .installation(active.context.profile, &active.lease.owner)
            .map(|_| active)
    }

    fn active_session_holds(
        &self,
        active: &Active,
        cx: &Context<Self>,
        pred: impl Fn(&ManifestIndex, &Session) -> bool,
    ) -> bool {
        self.plugin_center.read(cx).inspect(|index, sessions| {
            sessions
                .iter()
                .any(|s| active.lease.matches(index, s) && pred(index, s))
        }) == Some(true)
    }

    pub(in crate::ui) fn approved_study(
        &self,
        auth: &Authorization,
        target: Target,
        cx: &Context<Self>,
    ) -> bool {
        self.current_contribution(cx).is_some_and(|active| {
            active.cancel.is_none()
                && matches!(
                    active.purpose,
                    Purpose::Study | Purpose::Highlights | Purpose::Minutes
                )
                && active.context.target == Some(target)
                && active.lease.scope == auth.scope()
                && &active.lease.owner == auth.owner()
                && self.active_session_holds(active, cx, |i, s| {
                    auth.available(i, std::slice::from_ref(s))
                })
        })
    }

    pub(in crate::ui) fn approved_comparison(
        &self,
        entry: &culling::Contribution,
        cx: &Context<Self>,
    ) -> bool {
        self.current_contribution(cx).is_some_and(|active| {
            active.cancel.is_none()
                && active.comparison.as_ref().is_some_and(|r| {
                    self.active_session_holds(active, cx, |i, s| r.matches(entry, i, s))
                })
        })
    }

    pub(in crate::ui) fn check_contributions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.contributions.active.is_none()
            || self
                .current_contribution(cx)
                .is_some_and(|a| self.active_session_holds(a, cx, |_, _| true))
        {
            return;
        }
        self.clear_contributions(window, cx);
        cx.notify();
    }

    pub(super) fn confirm_run(
        &mut self,
        page: &Rc<Page>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.choosing || !window.is_window_active() || !window.is_visible() {
            return Err(CHANGED);
        }
        let review = page.run.as_ref().ok_or(CHANGED)?;
        let current = self.review_contribution(&page.snapshot, review.index, cx)?;
        if current.scope != review.scope
            || current.context != review.context
            || current.duration_ms != review.duration_ms
            || current.offer != review.offer
            || current.folder != review.folder
            || current.blocked.is_some()
        {
            return Err(CHANGED);
        }
        if review.offer.purpose == Purpose::Overlay
            && self.update_overlay(page, review, window, cx)?
        {
            return Ok(());
        }
        let Started { lease, bound } = self.plugin_center.update(cx, |center, cx| {
            let result = center.start_review(&page.snapshot, review);
            if result.is_ok() {
                cx.notify();
            }
            result
        })?;
        self.clear_contributions(window, cx);
        let Scope::Normal {
            window: window_id,
            media,
            ..
        } = lease.scope
        else {
            unreachable!()
        };
        let cancel = match &bound {
            Bound::Preview(p) | Bound::Overlay(p) | Bound::Panel(_, p) => Some(p.cancel_token()),
            Bound::ScriptCommand(p) => Some(p.cancel_token()),
            Bound::ScriptPanel(_, _, p) => Some(p.cancel_token()),
            Bound::Minutes(_) => None,
        };
        let watch = cx.observe_in(&self.plugin_center, window, |view, _, window, cx| {
            view.check_contributions(window, cx)
        });
        let alarm = cx
            .background_executor()
            .timer(lease.expires.saturating_duration_since(Instant::now()));
        let expiry = cx.spawn_in(window, async move |view, cx| {
            alarm.await;
            let _ = view.update_in(cx, |view, window, cx| view.check_contributions(window, cx));
        });
        self.contributions.active = Some(Active {
            lease,
            purpose: review.offer.purpose,
            context: review.context,
            duration_ms: review.duration_ms,
            overlay: None,
            comparison: review.folder.map(|folder| Approval {
                folder,
                command: review.offer.command.clone(),
                marks: review.optional.contains(&Capability::Annotations),
            }),
            cancel,
            _watch: watch,
            _expiry: expiry,
        });
        let mounted = match bound {
            Bound::Preview(p) => {
                self.wait_preview(page, p, window, cx);
                true
            }
            Bound::Overlay(p) => {
                self.wait_overlay(page, &review.offer, p, window, cx);
                true
            }
            Bound::Panel(entry, p) => return self.wait_panel(page, entry, p, window, cx),
            Bound::Minutes(entry) => {
                self.plugin_action(page, Action::Close, window, cx);
                self.message = None;
                self.bind_study(entry, cx) && self.begin_study(window, cx)
            }
            Bound::ScriptCommand(p) => {
                self.wait_script_command(page, p, window, cx);
                true
            }
            Bound::ScriptPanel(panel_id, cap, p) => {
                self.wait_script_panel(page, panel_id, cap, p, window, cx);
                true
            }
        };
        if mounted {
            self.contributions.window = Some(window_id);
            self.contributions.media = review.context.load.map(|load| (load, media));
            return Ok(());
        }
        self.clear_contributions(window, cx);
        self.message
            .get_or_insert("当前媒体无法使用该面板，请检查媒体和授权。");
        cx.notify();
        Ok(())
    }

    fn finish_waiting_notification(
        &mut self,
        waiting: &Page,
        owner: &Registration,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_contributions(cx);
        let snap = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            waiting.snapshot.filters,
            Some(owner),
        );
        let done = Page::notification(snap, format!("{}\n{message}", owner.id()), false, cx);
        done.focus(Action::Refresh, window, cx);
        if let Some(panel) = &mut self.plugins {
            panel.page = done;
        }
        cx.notify();
    }

    fn spawn_waiting_contribution<R: 'static>(
        &mut self,
        page: &Page,
        waiting_text: &'static str,
        fut: impl std::future::Future<Output = R> + 'static,
        finish: impl FnOnce(
            &mut Self,
            &Rc<Page>,
            Lease,
            (u64, u64),
            bool,
            R,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.contributions.active.as_ref() else {
            return;
        };
        let id = active.lease.id.clone();
        let snap = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            page.snapshot.filters,
            Some(&active.lease.owner),
        );
        let waiting = Page::notification(snap, waiting_text.to_owned(), true, cx);
        if let Some(panel) = &mut self.plugins {
            waiting.focus(Action::Refresh, window, cx);
            panel.page = waiting.clone();
        }
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = fut.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view
                    .plugins
                    .as_ref()
                    .is_some_and(|p| Rc::ptr_eq(&p.page, &waiting))
                {
                    return;
                }
                let Some(active) = view.contributions.active.as_ref() else {
                    return;
                };
                let same = view.plugin_center.read(cx).inspect(|_, sessions| {
                    sessions
                        .iter()
                        .any(|s| active.lease.id.belongs_to(s) && id.belongs_to(s))
                }) == Some(true);
                if !same {
                    return view.check_contributions(window, cx);
                }
                let (lease, profile) = (active.lease.clone(), active.context.profile);
                let valid = !view.choosing && view.current_contribution(cx).is_some();
                finish(view, &waiting, lease, profile, valid, result, window, cx);
            });
        })
        .detach();
    }

    fn wait_preview(
        &mut self,
        page: &Page,
        pending: runner::Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_waiting_contribution(
            page,
            "正在等待插件通知，可随时取消。",
            async move { pending.recv().await },
            |view, waiting, lease, profile, valid, result, window, cx| {
                let msg = if !valid {
                    CHANGED.to_owned()
                } else if let Ok(ready) = result {
                    view.plugin_center
                        .update(cx, |c, _| c.finish_preview(profile, &lease, ready))
                        .unwrap_or_else(str::to_owned)
                } else {
                    "未能取得通知，已停止运行。".to_owned()
                };
                view.finish_waiting_notification(waiting, &lease.owner, &msg, window, cx);
            },
            window,
            cx,
        );
    }

    fn wait_script_command(
        &mut self,
        page: &Page,
        pending: ScriptPending<ScriptEffects>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_waiting_contribution(
            page,
            "正在沙箱中运行脚本命令，可随时取消。",
            async move { pending.recv().await },
            |view, waiting, lease, profile, valid, result, window, cx| {
                let denied = "权限不足，已拒绝执行该操作。";
                let msg = if !valid {
                    CHANGED.to_owned()
                } else {
                    match result {
                        Ok(ready) => view
                            .plugin_center
                            .update(cx, |c, _| c.finish_script_command(profile, &lease, ready))
                            .map(|effects| {
                                view.apply_script_commands(&effects, cx);
                                let mut lines = effects.toasts;
                                lines.extend(
                                    effects
                                        .commands
                                        .into_iter()
                                        .map(|c| format!("已执行命令 · {c}")),
                                );
                                if lines.is_empty() {
                                    "脚本命令已完成。".into()
                                } else {
                                    lines.join("\n")
                                }
                            })
                            .unwrap_or_else(|e| {
                                script_error_text(e, denied, "脚本命令已取消或授权失效。").into()
                            }),
                        Err(e) => {
                            script_error_text(e, denied, "未能完成脚本命令，已停止运行。").into()
                        }
                    }
                };
                view.finish_waiting_notification(waiting, &lease.owner, &msg, window, cx);
            },
            window,
            cx,
        );
    }

    fn wait_script_panel(
        &mut self,
        page: &Page,
        panel_id: String,
        primary_capability: Capability,
        pending: ScriptPending<ScriptPanelRender>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_waiting_contribution(
            page,
            "正在沙箱中渲染脚本面板，可随时取消。",
            async move { pending.recv().await },
            move |view, waiting, lease, profile, valid, result, window, cx| {
                let denied = "权限不足，已拒绝挂载脚本面板。";
                let rendered = if !valid || !window.is_window_active() || !window.is_visible() {
                    Err(CHANGED)
                } else {
                    result
                        .map_err(|e| script_error_text(e, denied, "未能渲染脚本面板，已停止运行。"))
                        .and_then(|ready| {
                            view.plugin_center
                                .update(cx, |c, _| c.finish_script_panel(profile, &lease, ready))
                                .map_err(|e| {
                                    script_error_text(e, denied, "脚本面板渲染已取消或授权失效。")
                                })
                        })
                };
                match rendered {
                    Ok(render) => {
                        let Some(mut active) = view.contributions.active.take() else {
                            return;
                        };
                        active.cancel = None;
                        view.plugin_action(waiting, Action::Close, window, cx);
                        let mount = super::script_panel::ScriptPanelMount {
                            profile,
                            lease,
                            panel_id,
                            primary_capability,
                            render,
                        };
                        if let Err(err) = view.mount_script_panel(mount, window, cx) {
                            view.message = Some(err);
                            cx.notify();
                        }
                    }
                    Err(msg) => {
                        view.finish_waiting_notification(waiting, &lease.owner, msg, window, cx)
                    }
                }
            },
            window,
            cx,
        );
    }
}

fn script_error_text(
    err: ScriptRuntimeError,
    denied: &'static str,
    fallback: &'static str,
) -> &'static str {
    if err.is_sandbox_trap() {
        "脚本触发沙箱限制，已安全停止。"
    } else if err.is_permission_denied() {
        denied
    } else {
        fallback
    }
}

impl PluginCenter {
    fn start_review(
        &mut self,
        snapshot: &Snapshot,
        review: &Review,
    ) -> Result<Started, &'static str> {
        let profile = review.context.profile;
        if self.next_activation(snapshot, profile, &review.offer) != Some(review.view) {
            return Err(CHANGED);
        }
        let owner = snapshot
            .current()
            .and_then(|i| i.owner.registration())
            .ok_or(CHANGED)?;
        let selected = self.installation(profile, owner).ok_or(CHANGED)?;
        let decisions = review.decisions()?;
        let ten_s = Instant::now() + Duration::from_secs(10);
        let expires = match review.offer.purpose {
            Purpose::Notifications => ten_s,
            Purpose::ScriptCommand => lease_deadline(&selected)?.min(ten_s),
            _ => lease_deadline(&selected)?,
        };
        let (lease, mut session) = self
            .inspect(|index, _| Lease::issue(index, owner, review.scope, expires, decisions))
            .ok_or(CHANGED)??;
        let cmd = &review.offer.command;
        let bound = match review.offer.purpose {
            Purpose::Notifications => {
                Bound::Preview(self.submit_preview(&lease, &mut session, selected, cmd)?)
            }
            Purpose::Overlay => {
                Bound::Overlay(self.submit_overlay(profile, &lease, Some(&mut session), cmd)?)
            }
            Purpose::ScriptCommand => Bound::ScriptCommand(
                self.submit_script_command(
                    &lease,
                    &mut session,
                    selected,
                    cmd,
                    None,
                    Limits::default(),
                )
                .map_err(|_| "未能启动脚本命令，请检查安装记录和权限。")?,
            ),
            Purpose::ScriptPanel => Bound::ScriptPanel(
                cmd.clone(),
                *review.offer.required.first().ok_or(CHANGED)?,
                self.submit_script_panel(&lease, &mut session, selected, cmd, Limits::default())
                    .map_err(|_| "未能启动脚本面板，请检查安装记录和权限。")?,
            ),
            Purpose::Compare => {
                let folder = review.folder.ok_or(CHANGED)?;
                let entry = self
                    .inspect(|index, _| {
                        culling::Contribution::bind(
                            index,
                            &session,
                            review.support(),
                            owner,
                            cmd,
                            folder,
                        )
                        .map_err(|_| NO_ROUTE)
                    })
                    .ok_or(CHANGED)??;
                let pending = self.submit_comparison(&lease, &mut session, selected, &entry)?;
                Bound::Panel(PanelRequest::Comparison(entry), pending)
            }
            Purpose::Highlights | Purpose::Study | Purpose::Minutes => {
                let target = review.context.target.ok_or(CHANGED)?;
                let entry = self
                    .inspect(|i, _| {
                        study::Contribution::bind(
                            i,
                            &session,
                            owner,
                            review.scope,
                            review.view,
                            cmd,
                            target,
                        )
                    })
                    .ok_or(CHANGED)??;
                if review.offer.purpose == Purpose::Minutes {
                    Bound::Minutes(entry)
                } else {
                    let pending =
                        self.submit_learning(&lease, &mut session, selected, target, cmd)?;
                    Bound::Panel(PanelRequest::Learning(entry, cmd.clone()), pending)
                }
            }
        };
        self.publish_activation(review.view, &lease, session)?;
        Ok(Started { lease, bound })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_change_retires_only_the_affected_windows_pending_read() {
        let mut player = iris_app::Player::default();
        let load = player.open("local.wav".into()).unwrap().id();
        let original = iris_app::State {
            duration: Some(Duration::from_secs(90)),
            ..Default::default()
        };
        assert!(player.observe(load, original));
        let approved = learning_duration(player.state()).unwrap();
        let mut center = PluginCenter::for_profile(ProfileMode::Normal);
        let ((first, delayed), (peer, other)) = center
            .edit(|index, sessions| {
                let owner = index
                    .register(include_bytes!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../tests/fixtures/learning/notebook/plugin.json"
                    )))
                    .unwrap();
                let mut start = |window| {
                    let scope = Scope::normal(7, window, 1, 12);
                    let access = Access::local(Capability::ReadState, Requester::User, 12, 3);
                    let until = Instant::now() + Duration::from_secs(30);
                    let (lease, mut s) =
                        Lease::issue(index, &owner, scope, until, [access]).unwrap();
                    let call = s
                        .begin(index, &s.bind(index, access).unwrap(), scope, access, until)
                        .unwrap();
                    sessions.push(s);
                    (lease.id, call)
                };
                (start(3), start(4))
            })
            .unwrap();

        assert!(player.observe(
            load,
            iris_app::State {
                still_image: true,
                ..original
            }
        ));
        assert!(player.state().duration.is_none() && learning_duration(player.state()).is_none());
        assert!(center.release_activation(&first));
        assert!(player.observe(load, original));
        assert_eq!(learning_duration(player.state()), Some(approved));
        assert!(delayed.cancel_token().is_cancelled() && delayed.worker().is_cancelled());
        assert!(!center.release_activation(&first) && !other.cancel_token().is_cancelled());
        assert!(center.release_activation(&peer) && other.cancel_token().is_cancelled());
    }

    #[test]
    fn a_learning_panel_is_limited_by_both_the_approval_and_the_media_clock() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(20);
        assert!(approval_window(wall - Duration::from_secs(1), wall).is_err());
        assert!(approval_window(wall, wall).is_err());
        for (lifetime, expected) in [(3, 3), (7200, 3600)] {
            assert_eq!(
                approval_window(wall + Duration::from_secs(lifetime), wall),
                Ok(Duration::from_secs(expected))
            );
        }
        let mut state = iris_app::State::default();
        assert_eq!(learning_duration(state), None);
        for d in [Duration::ZERO, Duration::from_micros(999), Duration::MAX] {
            state.duration = Some(d);
            assert_eq!(learning_duration(state), None);
        }
        state.duration = Some(Duration::from_millis(1257));
        assert_eq!(learning_duration(state), Some(1257));
        state.position = Duration::from_millis(632);
        assert_eq!(learning_duration(state), Some(1257));
        state.duration = Some(Duration::from_millis(1258));
        assert_ne!(learning_duration(state), Some(1257));
        state.still_image = true;
        assert_eq!(learning_duration(state), None);
    }
}
