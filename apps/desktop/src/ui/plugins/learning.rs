//! The plugin center owns approval. The native panels receive only the
//! selected, scoped contribution. A notification preview has no media grant.
mod comparison;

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
    runner::{self, Runner, ScriptPending},
    script::{Limits, ScriptEffects, ScriptPanelRender},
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

// The install may expire while an otherwise valid panel is still awaiting
// confirmation or a write is queued. Bound the grant itself, not just its UI.
fn approval_window(until: SystemTime, now: SystemTime) -> Result<Duration, &'static str> {
    until
        .duration_since(now)
        .ok()
        .filter(|remaining| !remaining.is_zero())
        .map(|remaining| remaining.min(Duration::from_secs(3600)))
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
    let now = Instant::now();
    Ok(now + approval_window(release.valid_until, SystemTime::now())?)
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
        match self.offer.purpose {
            Purpose::Notifications => HostSupport {
                wasm: Runner::supports(runner::Mode::PreviewNotifications, self.notification()),
                capabilities: &[Notifications],
            },
            Purpose::Compare => HostSupport {
                wasm: self.offer.command == runner::PHOTO_COMPARE
                    && self.folder.is_some_and(|folder| {
                        Runner::supports(
                            runner::Mode::comparison(folder),
                            folder.access(culling::Use::Compare),
                        )
                    }),
                capabilities: &[UiModal, Annotations],
            },
            Purpose::Highlights | Purpose::Study | Purpose::Minutes => HostSupport {
                wasm: self.offer.panel_command
                    && self
                        .context
                        .target
                        .and_then(|target| Lease::panel_mode(self.scope, target))
                        .is_some(),
                capabilities: &[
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
                ],
            },
            Purpose::ScriptCommand => HostSupport {
                wasm: false,
                capabilities: &[Notifications, ReadState, Annotations, ControlPlayback],
            },
            Purpose::ScriptPanel => HostSupport {
                wasm: false,
                capabilities: &[
                    UiDockPanel,
                    UiSidebar,
                    UiToolbar,
                    UiModal,
                    ReadState,
                    Notifications,
                    Annotations,
                    ControlPlayback,
                ],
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
            .map(|cap| self.access(*cap).ok_or(CHANGED))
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
            target: self.current_progress(),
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
        let center = self.plugin_center.read(cx);
        let view = center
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
        let duration_ms = match offer.purpose {
            Purpose::Highlights | Purpose::Study | Purpose::Minutes => {
                learning_duration(self.player.state())
            }
            Purpose::Notifications
            | Purpose::Compare
            | Purpose::ScriptCommand
            | Purpose::ScriptPanel => None,
        };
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
        } else if matches!(review.offer.purpose, Purpose::Study | Purpose::Highlights)
            && !review.offer.panel_command
        {
            Some("需更新插件。学习或高能面板需声明同名命令、面板权限和面板事件订阅。")
        } else if matches!(
            review.offer.purpose,
            Purpose::Study | Purpose::Highlights | Purpose::Minutes
        ) && (context.target.is_none()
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
            Purpose::Notifications | Purpose::ScriptCommand | Purpose::ScriptPanel
        ) {
            None
        } else if comparison {
            folder
                .and_then(|folder| self.comparison_album(folder))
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
                let previous = page.run.as_ref().ok_or(CHANGED)?;
                focus = action;
                self.review_contribution(
                    snapshot,
                    (previous.index + 1) % snapshot.offers.len(),
                    cx,
                )?
            }

            Action::Optional(cap) => {
                let mut review = page.run.clone().ok_or(CHANGED)?;
                if review.blocked.is_some()
                    || !review.offer.optional.contains(&cap)
                    || !review.supports(cap)
                {
                    return Err(CHANGED);
                }
                if review.optional.contains(&cap) {
                    review.optional.retain(|selected| {
                        *selected != cap
                            && !(cap == Capability::ReadMediaAudio
                                && *selected == Capability::ReadState)
                    });
                } else {
                    if cap == Capability::ReadMediaAudio
                        && review.offer.optional.contains(&Capability::ReadState)
                        && !review.optional.contains(&Capability::ReadState)
                    {
                        review.optional.push(Capability::ReadState);
                    }
                    review.optional.push(cap);
                }
                focus = action;
                review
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
            || active.comparison.as_ref().is_some_and(|review| {
                active.lease.scope != review.folder.scope
                    || self.culling_folder(active.lease.scope) != Some(review.folder)
            })
        {
            return None;
        }
        self.plugin_center
            .read(cx)
            .installation(active.context.profile, &active.lease.owner)
            .map(|_| active)
    }

    /// Restored shortcuts use the same confirmed surface as the original
    /// command. A running request or another window's session cannot open it.
    pub(in crate::ui) fn approved_study(
        &self,
        auth: &Authorization,
        target: Target,
        cx: &Context<Self>,
    ) -> bool {
        let Some(active) = self.current_contribution(cx) else {
            return false;
        };
        if active.cancel.is_some()
            || !matches!(
                active.purpose,
                Purpose::Study | Purpose::Highlights | Purpose::Minutes
            )
            || active.context.target != Some(target)
            || active.lease.scope != auth.scope()
            || &active.lease.owner != auth.owner()
        {
            return false;
        }
        self.plugin_center.read(cx).inspect(|index, sessions| {
            sessions.iter().any(|session| {
                active.lease.matches(index, session)
                    && auth.available(index, std::slice::from_ref(session))
            })
        }) == Some(true)
    }

    pub(in crate::ui) fn approved_comparison(
        &self,
        entry: &culling::Contribution,
        cx: &Context<Self>,
    ) -> bool {
        let Some(active) = self.current_contribution(cx) else {
            return false;
        };
        if active.cancel.is_some() {
            // The guest has not yet returned an approved modal request.
            return false;
        }
        let Some(review) = &active.comparison else {
            return false;
        };
        // Another window may have approved the very same package and folder.
        // Check both sets of bindings on the exact session issued here.
        self.plugin_center.read(cx).inspect(|index, sessions| {
            sessions
                .iter()
                .any(|s| active.lease.matches(index, s) && review.matches(entry, index, s))
        }) == Some(true)
    }

    pub(in crate::ui) fn check_contributions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.contributions.active.is_none()
            || self.current_contribution(cx).is_some_and(|active| {
                self.plugin_center.read(cx).inspect(|index, sessions| {
                    sessions.iter().any(|s| active.lease.matches(index, s))
                }) == Some(true)
            })
        {
            return;
        }
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.release_contributions(cx);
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
        let started = self.plugin_center.update(cx, |center, cx| {
            let result = center.start_review(&page.snapshot, review);
            if result.is_ok() {
                cx.notify();
            }
            result
        })?;
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.release_contributions(cx);
        let Started { lease, bound } = started;
        let Scope::Normal {
            window: window_id,
            media,
            ..
        } = lease.scope
        else {
            unreachable!()
        };
        let cancel = match &bound {
            Bound::Preview(pending) | Bound::Panel(_, pending) => Some(pending.cancel_token()),
            Bound::ScriptCommand(pending) => Some(pending.cancel_token()),
            Bound::ScriptPanel(_, _, pending) => Some(pending.cancel_token()),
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
            Bound::Preview(pending) => {
                self.wait_preview(page, pending, window, cx);
                true
            }
            Bound::Panel(entry, pending) => {
                return self.wait_panel(page, entry, pending, window, cx);
            }
            Bound::Minutes(entry) => {
                self.plugin_action(page, Action::Close, window, cx);
                self.message = None;
                self.bind_study(entry, cx) && self.begin_study(window, cx)
            }
            Bound::ScriptCommand(pending) => {
                self.wait_script_command(page, pending, window, cx);
                true
            }
            Bound::ScriptPanel(panel_id, primary_cap, pending) => {
                self.wait_script_panel(page, panel_id, primary_cap, pending, window, cx);
                true
            }
        };
        if mounted {
            self.contributions.window = Some(window_id);
            self.contributions.media = review.context.load.map(|load| (load, media));
            return Ok(());
        }
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.release_contributions(cx);
        self.message
            .get_or_insert("当前媒体无法使用该面板，请检查媒体和授权。");
        cx.notify();
        Ok(())
    }

    fn wait_preview(
        &mut self,
        page: &Page,
        pending: runner::Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.contributions.active else {
            return;
        };
        let id = active.lease.id.clone();
        let snapshot = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            page.snapshot.filters,
            Some(&active.lease.owner),
        );
        let waiting = Page::notification(
            snapshot,
            "正在等待插件通知，可随时取消。".to_owned(),
            true,
            cx,
        );
        if let Some(panel) = &mut self.plugins {
            waiting.focus(Action::Refresh, window, cx);
            panel.page = waiting.clone();
        }
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = pending.recv().await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view
                    .plugins
                    .as_ref()
                    .is_some_and(|panel| Rc::ptr_eq(&panel.page, &waiting))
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
                    view.check_contributions(window, cx);
                    return;
                }
                let owner = active.lease.owner.clone();

                let message = if view.contribution_context(cx) != Some(active.context) {
                    CHANGED.to_owned()
                } else {
                    match result {
                        Ok(ready) => view
                            .plugin_center
                            .update(cx, |center, _| {
                                center.finish_preview(active.context.profile, &active.lease, ready)
                            })
                            .unwrap_or_else(|error| error.to_owned()),
                        Err(_) => "未能取得通知，已停止运行。".to_owned(),
                    }
                };
                view.release_contributions(cx);
                let snapshot = view.plugin_center.read(cx).snapshot(
                    ProfileMode::Normal,
                    waiting.snapshot.filters,
                    Some(&owner),
                );
                let done =
                    Page::notification(snapshot, format!("{}\n{message}", owner.id()), false, cx);
                done.focus(Action::Refresh, window, cx);
                if let Some(panel) = &mut view.plugins {
                    panel.page = done;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn wait_script_command(
        &mut self,
        page: &Page,
        pending: ScriptPending<ScriptEffects>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.contributions.active else {
            return;
        };
        let id = active.lease.id.clone();
        let snapshot = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            page.snapshot.filters,
            Some(&active.lease.owner),
        );
        let waiting = Page::notification(
            snapshot,
            "正在沙箱中运行脚本命令，可随时取消。".to_owned(),
            true,
            cx,
        );
        if let Some(panel) = &mut self.plugins {
            waiting.focus(Action::Refresh, window, cx);
            panel.page = waiting.clone();
        }
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = pending.recv().await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view
                    .plugins
                    .as_ref()
                    .is_some_and(|panel| Rc::ptr_eq(&panel.page, &waiting))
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
                    view.check_contributions(window, cx);
                    return;
                }
                let owner = active.lease.owner.clone();
                let message = if view.contribution_context(cx) != Some(active.context) {
                    CHANGED.to_owned()
                } else {
                    match result {
                        Ok(ready) => {
                            let finished = view.plugin_center.update(cx, |center, _| {
                                center.finish_script_command(
                                    active.context.profile,
                                    &active.lease,
                                    ready,
                                )
                            });
                            match finished {
                                Ok(effects) => {
                                    view.apply_script_effects(&effects, cx);
                                    let mut lines = effects.toasts;
                                    for cmd in effects.commands {
                                        lines.push(format!("已执行命令 · {cmd}"));
                                    }
                                    if lines.is_empty() {
                                        "脚本命令已完成。".to_owned()
                                    } else {
                                        lines.join("\n")
                                    }
                                }
                                Err(err) if err.is_sandbox_trap() => {
                                    "脚本触发沙箱限制，已安全停止。".to_owned()
                                }
                                Err(err) if err.is_permission_denied() => {
                                    "权限不足，已拒绝执行该操作。".to_owned()
                                }
                                Err(_) => "脚本命令已取消或授权失效。".to_owned(),
                            }
                        }
                        Err(err) if err.is_sandbox_trap() => {
                            "脚本触发沙箱限制，已安全停止。".to_owned()
                        }
                        Err(err) if err.is_permission_denied() => {
                            "权限不足，已拒绝执行该操作。".to_owned()
                        }
                        Err(_) => "未能完成脚本命令，已停止运行。".to_owned(),
                    }
                };
                view.release_contributions(cx);
                let snapshot = view.plugin_center.read(cx).snapshot(
                    ProfileMode::Normal,
                    waiting.snapshot.filters,
                    Some(&owner),
                );
                let done =
                    Page::notification(snapshot, format!("{}\n{message}", owner.id()), false, cx);
                done.focus(Action::Refresh, window, cx);
                if let Some(panel) = &mut view.plugins {
                    panel.page = done;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn wait_script_panel(
        &mut self,
        page: &Page,
        panel_id: String,
        primary_cap: Capability,
        pending: ScriptPending<ScriptPanelRender>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.contributions.active else {
            return;
        };
        let id = active.lease.id.clone();
        let snapshot = self.plugin_center.read(cx).snapshot(
            ProfileMode::Normal,
            page.snapshot.filters,
            Some(&active.lease.owner),
        );
        let waiting = Page::notification(
            snapshot,
            "正在沙箱中渲染脚本面板，可随时取消。".to_owned(),
            true,
            cx,
        );
        if let Some(panel) = &mut self.plugins {
            waiting.focus(Action::Refresh, window, cx);
            panel.page = waiting.clone();
        }
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = pending.recv().await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view
                    .plugins
                    .as_ref()
                    .is_some_and(|panel| Rc::ptr_eq(&panel.page, &waiting))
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
                    view.check_contributions(window, cx);
                    return;
                }
                let owner = active.lease.owner.clone();
                let profile = active.context.profile;
                let still_valid = view.contribution_context(cx) == Some(active.context);
                let rendered = if !still_valid {
                    Err(CHANGED)
                } else {
                    match result {
                        Ok(ready) => view
                            .plugin_center
                            .update(cx, |center, _| {
                                center.finish_script_panel(profile, &active.lease, ready)
                            })
                            .map_err(|err| {
                                if err.is_sandbox_trap() {
                                    "脚本触发沙箱限制，已安全停止。"
                                } else if err.is_permission_denied() {
                                    "权限不足，已拒绝挂载脚本面板。"
                                } else {
                                    "脚本面板渲染已取消或授权失效。"
                                }
                            }),
                        Err(err) if err.is_sandbox_trap() => Err("脚本触发沙箱限制，已安全停止。"),
                        Err(err) if err.is_permission_denied() => {
                            Err("权限不足，已拒绝挂载脚本面板。")
                        }
                        Err(_) => Err("未能渲染脚本面板，已停止运行。"),
                    }
                };
                match rendered {
                    Ok(render) => {
                        let Some(mut active) = view.contributions.active.take() else {
                            return;
                        };
                        active.cancel = None;
                        let lease = active.lease.clone();
                        view.plugin_action(&waiting, Action::Close, window, cx);
                        if let Err(err) = view.mount_script_panel(
                            profile,
                            lease,
                            panel_id,
                            primary_cap,
                            render,
                            window,
                            cx,
                        ) {
                            view.message = Some(err);
                            cx.notify();
                        }
                    }
                    Err(problem) => {
                        view.release_contributions(cx);
                        let snapshot = view.plugin_center.read(cx).snapshot(
                            ProfileMode::Normal,
                            waiting.snapshot.filters,
                            Some(&owner),
                        );
                        let done = Page::notification(
                            snapshot,
                            format!("{}\n{problem}", owner.id()),
                            false,
                            cx,
                        );
                        done.focus(Action::Refresh, window, cx);
                        if let Some(panel) = &mut view.plugins {
                            panel.page = done;
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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
            .and_then(|item| item.owner.registration())
            .ok_or(CHANGED)?;
        let selected = self.installation(profile, owner).ok_or(CHANGED)?;
        let decisions = review.decisions()?;
        let expires = match review.offer.purpose {
            Purpose::Notifications => Instant::now() + Duration::from_secs(10),
            Purpose::ScriptCommand => {
                lease_deadline(&selected)?.min(Instant::now() + Duration::from_secs(10))
            }
            Purpose::Compare
            | Purpose::Highlights
            | Purpose::Study
            | Purpose::Minutes
            | Purpose::ScriptPanel => lease_deadline(&selected)?,
        };
        let (lease, mut session) = self
            .inspect(|index, _| Lease::issue(index, owner, review.scope, expires, decisions))
            .ok_or(CHANGED)??;
        let command = &review.offer.command;
        let bound = match review.offer.purpose {
            Purpose::Notifications => {
                Bound::Preview(self.submit_preview(&lease, &mut session, selected, command)?)
            }
            Purpose::ScriptCommand => {
                let pending = self
                    .submit_script_command(
                        &lease,
                        &mut session,
                        selected,
                        command,
                        None,
                        Limits::default(),
                    )
                    .map_err(|_| "未能启动脚本命令，请检查安装记录和权限。")?;
                Bound::ScriptCommand(pending)
            }
            Purpose::ScriptPanel => {
                let primary_cap = *review.offer.required.first().ok_or(CHANGED)?;
                let pending = self
                    .submit_script_panel(&lease, &mut session, selected, command, Limits::default())
                    .map_err(|_| "未能启动脚本面板，请检查安装记录和权限。")?;
                Bound::ScriptPanel(command.clone(), primary_cap, pending)
            }

            Purpose::Compare => {
                let entry = self
                    .inspect(|index, _| {
                        culling::Contribution::bind(
                            index,
                            &session,
                            review.support(),
                            owner,
                            command,
                            review.folder.ok_or(CHANGED)?,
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
                    .inspect(|index, _| {
                        study::Contribution::bind(
                            index,
                            &session,
                            owner,
                            review.scope,
                            review.view,
                            command,
                            target,
                        )
                    })
                    .ok_or(CHANGED)??;
                if review.offer.purpose == Purpose::Minutes {
                    Bound::Minutes(entry)
                } else {
                    let pending =
                        self.submit_learning(&lease, &mut session, selected, target, command)?;
                    Bound::Panel(PanelRequest::Learning(entry, command.clone()), pending)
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
                    let (lease, mut session) =
                        Lease::issue(index, &owner, scope, until, [access]).unwrap();
                    let binding = session.bind(index, access).unwrap();
                    let call = session
                        .begin(index, &binding, scope, access, until)
                        .unwrap();
                    sessions.push(session);
                    (lease.id, call)
                };
                (start(3), start(4))
            })
            .unwrap();

        // The same decoder and LoadId can lose the reviewed clock. Waiting
        // until the next action would miss this temporary invalidation.
        let still = iris_app::State {
            still_image: true,
            ..original
        };
        assert!(player.observe(load, still));
        assert_eq!(player.state().duration, None);
        assert_eq!(learning_duration(player.state()), None);
        assert!(center.release_activation(&first));
        assert!(player.observe(load, original));
        assert_eq!(learning_duration(player.state()), Some(approved));
        assert!(delayed.cancel_token().is_cancelled());
        assert!(delayed.worker().is_cancelled());
        assert!(!center.release_activation(&first));
        assert!(!other.cancel_token().is_cancelled());
        assert!(center.release_activation(&peer));
        assert!(other.cancel_token().is_cancelled());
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
        for duration in [Duration::ZERO, Duration::from_micros(999), Duration::MAX] {
            state.duration = Some(duration);
            assert_eq!(learning_duration(state), None);
        }
        state.duration = Some(Duration::from_millis(1257));
        let approved = learning_duration(state);
        assert_eq!(approved, Some(1257));
        state.position = Duration::from_millis(632);
        assert_eq!(learning_duration(state), approved);
        state.duration = Some(Duration::from_millis(1258));
        assert_ne!(learning_duration(state), approved);
        state.still_image = true;
        assert_eq!(learning_duration(state), None);
    }
}
