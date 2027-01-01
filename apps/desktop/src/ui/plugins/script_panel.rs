//! Per-window mounted verified `plugin.js` / compiled JSX/TSX panel backed by
//! the single live `SemanticControlSet` gate and `Runner` script session.
use super::{
    Desktop,
    catalog::{Lease, sanitize_label},
};
use crate::ui::{
    kit::{
        BadgeTone, BannerTone, Glyph, badge, command_button, ellipsis_text, hstack, status_banner,
        style_icon_button, vstack,
    },
    semantic_control::{
        ControlError, ControlKind, SemanticControlDescriptor, SemanticControlSet,
        render_semantic_button, render_semantic_text,
    },
};
use gpui::{
    Context, FocusHandle, FontWeight, MouseButton, Role, SharedString, Subscription, Task, Window,
    div, prelude::*, px,
};
use iris_app::{Action as PlaybackAction, Phase};
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    Capability,
    script::{
        ControlAction, ControlDescriptor as RawScriptControl, Limits, PanelOutput, ScriptEffects,
        ScriptPanelRender, ScriptRuntimeError, ScriptSessionToken, required_command_capability,
    },
};
use std::{collections::HashMap, time::Instant};

const MAX_TITLE_CHARS: usize = 120;

pub(in crate::ui::plugins) struct ProjectedControl {
    pub id: SharedString,
    pub a11y_id: SharedString,
    pub label: SharedString,
    pub action: ControlAction,
    focus: Option<FocusHandle>,
    normal_desc: SemanticControlDescriptor,
    busy_desc: SemanticControlDescriptor,
}

pub(in crate::ui::plugins) struct ScriptPanelProjection {
    control_set: SemanticControlSet,
    controls: Vec<ProjectedControl>,
    by_id: HashMap<SharedString, usize>,
}

fn required_capability_for(
    action: &ControlAction,
    primary_capability: Capability,
) -> Result<Option<Capability>, ControlError> {
    match action {
        ControlAction::Command(cmd) => required_command_capability(cmd)
            .map(Some)
            .map_err(|_| ControlError::PermissionDenied),
        ControlAction::Callback(_) => Ok(Some(primary_capability)),
        ControlAction::None => Ok(None),
    }
}

fn raw_matches_descriptor(
    raw: &RawScriptControl,
    cap: Option<Capability>,
    desc: &SemanticControlDescriptor,
) -> bool {
    let role = match desc.kind {
        ControlKind::Button => "button",
        ControlKind::Toggle => "toggle",
        ControlKind::Text => "text",
    };
    raw.id == desc.id
        && raw.role == role
        && raw.disabled == desc.disabled
        && cap == desc.capability
        && raw.description == desc.description
        && raw.value == desc.value
        && if !raw.label.trim().is_empty() {
            raw.label == desc.label
        } else {
            desc.kind == ControlKind::Text && raw.value.as_deref().unwrap_or_default() == desc.label
        }
}

type ReconcileOld<'a> = (
    &'a HashMap<SharedString, usize>,
    &'a mut [Option<ProjectedControl>],
);

impl ScriptPanelProjection {
    fn build(
        window_id: u64,
        mount_generation: u64,
        primary_capability: Capability,
        output: &PanelOutput,
        mut old: Option<ReconcileOld<'_>>,
        mut make_focus: impl FnMut(usize) -> Option<FocusHandle>,
    ) -> Result<Self, ControlError> {
        let mut raw_descriptors = Vec::with_capacity(output.controls.len());
        let mut actions = Vec::with_capacity(output.controls.len());
        for raw in &output.controls {
            let cap = required_capability_for(&raw.action, primary_capability)?;
            let desc = if let Some((map, slots)) = old.as_ref()
                && let Some(&idx) = map.get(raw.id.as_str())
                && let Some(prev) = slots[idx].as_ref()
                && raw_matches_descriptor(raw, cap, &prev.normal_desc)
            {
                let mut cloned = prev.normal_desc.clone();
                cloned.window_id = 0;
                cloned.mount_generation = 0;
                cloned
            } else {
                SemanticControlDescriptor::from_script_control(raw, cap)?
            };
            raw_descriptors.push(desc);
            actions.push(raw.action.clone());
        }
        let control_set = SemanticControlSet::mount(window_id, mount_generation, raw_descriptors)?;
        let mut controls = Vec::with_capacity(actions.len());
        let mut by_id = HashMap::with_capacity(actions.len());
        let mut interactive_idx = 0usize;
        for (idx, (desc, action)) in control_set.controls().iter().zip(actions).enumerate() {
            let reused = old
                .as_mut()
                .and_then(|(map, slots)| map.get(desc.id.as_str()).and_then(|&i| slots[i].take()));
            let (id, a11y_id, prior_focus) = match reused {
                Some(p) => (p.id, p.a11y_id, p.focus),
                None => (
                    desc.id.clone().into(),
                    format!("script-control-{}", desc.id).into(),
                    None,
                ),
            };
            let focus = desc
                .is_interactive()
                .then(|| {
                    let handle = prior_focus
                        .map(|h| h.tab_index(70 + interactive_idx as isize).tab_stop(true))
                        .or_else(|| make_focus(interactive_idx));
                    interactive_idx += 1;
                    handle
                })
                .flatten();
            let normal_desc = desc.clone();
            let mut busy_desc = desc.clone();
            busy_desc.disabled = true;
            by_id.insert(id.clone(), idx);
            controls.push(ProjectedControl {
                id,
                a11y_id,
                label: desc.label.clone().into(),
                action,
                focus,
                normal_desc,
                busy_desc,
            });
        }
        Ok(Self {
            control_set,
            controls,
            by_id,
        })
    }

    pub(in crate::ui::plugins) fn mount(
        window_id: u64,
        mount_generation: u64,
        primary_capability: Capability,
        output: &PanelOutput,
        make_focus: impl FnMut(usize) -> Option<FocusHandle>,
    ) -> Result<Self, ControlError> {
        Self::build(
            window_id,
            mount_generation,
            primary_capability,
            output,
            None,
            make_focus,
        )
    }

    pub(in crate::ui::plugins) fn reconcile(
        &mut self,
        next_generation: u64,
        primary_capability: Capability,
        output: &PanelOutput,
        make_focus: impl FnMut(usize) -> Option<FocusHandle>,
    ) -> Result<bool, ControlError> {
        let (window_id, current_gen) = (
            self.control_set.window_id(),
            self.control_set.mount_generation(),
        );
        if self.control_set.is_open() && output.controls.len() == self.controls.len() {
            let mut can_patch = true;
            let mut text_updates = Vec::new();
            let mut next_actions = Vec::with_capacity(output.controls.len());
            for (i, raw) in output.controls.iter().enumerate() {
                let cap = required_capability_for(&raw.action, primary_capability)?;
                let existing = &self.controls[i].normal_desc;
                if raw_matches_descriptor(raw, cap, existing) {
                    next_actions.push(raw.action.clone());
                } else if existing.kind == ControlKind::Text
                    && raw.role == "text"
                    && raw.id == existing.id
                    && cap.is_none()
                {
                    text_updates.push((
                        i,
                        SemanticControlDescriptor::from_script_control(raw, None)?
                            .mounted(window_id, current_gen),
                    ));
                    next_actions.push(raw.action.clone());
                } else {
                    can_patch = false;
                    break;
                }
            }
            if can_patch {
                for (i, updated) in text_updates {
                    let mut busy_desc = updated.clone();
                    busy_desc.disabled = true;
                    let slot = &mut self.controls[i];
                    slot.label = updated.label.clone().into();
                    slot.normal_desc = updated;
                    slot.busy_desc = busy_desc;
                }
                for (proj, action) in self.controls.iter_mut().zip(next_actions) {
                    proj.action = action;
                }
                return Ok(false);
            }
        }
        let mut old_slots: Vec<Option<ProjectedControl>> = std::mem::take(&mut self.controls)
            .into_iter()
            .map(Some)
            .collect();
        let old_by_id = std::mem::take(&mut self.by_id);
        let next = Self::build(
            window_id,
            next_generation,
            primary_capability,
            output,
            Some((&old_by_id, &mut old_slots)),
            make_focus,
        )?;
        self.control_set.close_window();
        *self = next;
        Ok(true)
    }

    #[inline]
    pub(in crate::ui::plugins) fn controls_len(&self) -> usize {
        self.controls.len()
    }

    #[inline]
    pub(in crate::ui::plugins) fn render_pair(
        &self,
        index: usize,
        busy: bool,
    ) -> (&SemanticControlDescriptor, &ProjectedControl) {
        let proj = &self.controls[index];
        (
            if busy {
                &proj.busy_desc
            } else {
                &proj.normal_desc
            },
            proj,
        )
    }

    #[inline]
    pub(in crate::ui::plugins) fn action_for(&self, control_id: &str) -> Option<&ControlAction> {
        self.by_id
            .get(control_id)
            .map(|&i| &self.controls[i].action)
    }

    pub(in crate::ui::plugins) fn focus_for(&self, control_id: &str) -> Option<&FocusHandle> {
        let c = &self.controls[*self.by_id.get(control_id)?];
        (c.normal_desc.is_interactive() && !c.normal_desc.disabled)
            .then_some(c.focus.as_ref())
            .flatten()
    }

    fn first_enabled_focus(&self) -> Option<&FocusHandle> {
        self.controls
            .iter()
            .find(|c| c.normal_desc.is_interactive() && !c.normal_desc.disabled)
            .and_then(|c| c.focus.as_ref())
    }

    fn any_focused(&self, window: &Window) -> bool {
        self.focused_id(window).is_some()
    }

    fn focused_id(&self, window: &Window) -> Option<SharedString> {
        self.controls
            .iter()
            .find(|c| c.focus.as_ref().is_some_and(|f| f.is_focused(window)))
            .map(|c| c.id.clone())
    }
}

pub(in crate::ui) struct ScriptPanel {
    window_id: u64,
    load_gen: u64,
    mount_generation: u64,
    profile: (u64, u64),
    lease: Lease,
    panel_id: String,
    primary_capability: Capability,
    title: String,
    token: ScriptSessionToken,
    projection: ScriptPanelProjection,
    close_focus: FocusHandle,
    last_toast: Option<String>,
    last_command: Option<String>,
    busy: bool,
    cancel: CancelToken,
    _watch: Subscription,
    _expiry: Task<()>,
}

impl Drop for ScriptPanel {
    fn drop(&mut self) {
        self.projection.control_set.close_window();
        self.cancel.cancel();
    }
}

fn sanitize_panel_title(title: Option<&str>, fallback: &str) -> String {
    sanitize_label(title, MAX_TITLE_CHARS).unwrap_or_else(|| fallback.to_owned())
}

#[cfg(test)]
pub(in crate::ui::plugins) fn build_script_control_set(
    window_id: u64,
    mount_generation: u64,
    primary_capability: Capability,
    output: &PanelOutput,
) -> Result<(SemanticControlSet, Vec<(String, ControlAction)>), ControlError> {
    let proj = ScriptPanelProjection::mount(
        window_id,
        mount_generation,
        primary_capability,
        output,
        |_| None,
    )?;
    let actions = proj
        .controls
        .into_iter()
        .map(|c| (c.id.to_string(), c.action))
        .collect();
    Ok((proj.control_set, actions))
}

fn focus_factory<'a, 'b>(
    cx: &'a Context<'b, Desktop>,
) -> impl FnMut(usize) -> Option<FocusHandle> + 'a {
    move |i| Some(cx.focus_handle().tab_index(70 + i as isize).tab_stop(true))
}

pub(in crate::ui::plugins) struct ScriptPanelMount {
    pub profile: (u64, u64),
    pub lease: Lease,
    pub panel_id: String,
    pub primary_capability: Capability,
    pub render: ScriptPanelRender,
}

impl Desktop {
    pub(in crate::ui::plugins) fn apply_script_command(
        &mut self,
        command_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        match command_id {
            "bookmark.add" => {
                self.script_bookmarks.push(self.player.state().position);
                cx.notify();
            }
            "playback.toggle" => self.perform(PlaybackAction::Toggle, cx),
            "playback.play" if self.player.phase() == Phase::Ended => {
                self.perform(PlaybackAction::Replay, cx);
            }
            "playback.play" => {
                if self.player.state().paused {
                    self.perform(PlaybackAction::Toggle, cx);
                }
            }
            "playback.pause" => {
                if !self.player.state().paused && self.player.phase() == Phase::Playing {
                    self.perform(PlaybackAction::Toggle, cx);
                }
            }
            "playback.seek" => self.perform(PlaybackAction::SeekBy(5), cx),
            _ => return false,
        }
        true
    }

    pub(in crate::ui::plugins) fn apply_script_effects(
        &mut self,
        effects: &ScriptEffects,
        cx: &mut Context<Self>,
    ) {
        for command in &effects.commands {
            let _ = self.apply_script_command(command, cx);
        }
        if let Some(panel) = self.script_panel.as_mut() {
            if let Some(toast) = effects.toasts.last() {
                panel.last_toast = Some(toast.clone());
            }
            if let Some(cmd) = effects.commands.last() {
                panel.last_command = Some(cmd.clone());
            }
        }
    }

    fn script_mount_allowed(&self, profile: (u64, u64), lease: &Lease, cx: &Context<Self>) -> bool {
        self.mode == crate::startup::Mode::Normal
            && self.player.phase() != Phase::Closed
            && !self.choosing
            && Instant::now() < lease.expires
            && self
                .profile
                .as_ref()
                .is_some_and(|c| (c.profile_id(), c.session_id()) == profile)
            && self.plugin_center.read(cx).lease_active(profile, lease)
    }

    fn reject_script_mount(
        &self,
        lease: &Lease,
        token: &ScriptSessionToken,
        cx: &mut Context<Self>,
    ) {
        self.plugin_center.update(cx, |center, cx| {
            center.close_script_session(token);
            if center.release_activation(&lease.id) {
                cx.notify();
            }
        });
    }

    pub(in crate::ui::plugins) fn mount_script_panel(
        &mut self,
        mount: ScriptPanelMount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let ScriptPanelMount {
            profile,
            lease,
            panel_id,
            primary_capability,
            render,
        } = mount;
        self.close_script_panel(window, cx);
        if !self.script_mount_allowed(profile, &lease, cx) || !render.session_token.is_live() {
            self.reject_script_mount(&lease, &render.session_token, cx);
            return Err("脚本面板授权已失效，未挂载面板。");
        }
        let (window_id, load_gen) = (self.script_window_id, self.script_load_gen);
        let mount_generation = self.script_panel_generation.saturating_add(1).max(1);
        self.script_panel_generation = mount_generation;

        let Ok(projection) = ScriptPanelProjection::mount(
            window_id,
            mount_generation,
            primary_capability,
            &render.output,
            focus_factory(cx),
        ) else {
            self.reject_script_mount(&lease, &render.session_token, cx);
            return Err("脚本面板控件校验失败，已拒绝挂载。");
        };

        let close_focus = cx.focus_handle().tab_index(69).tab_stop(true);
        let title = sanitize_panel_title(render.output.title.as_deref(), &panel_id);
        let watch = cx.observe_in(&self.plugin_center, window, |view, _, window, cx| {
            view.check_script_panel(window, cx);
        });
        let alarm = cx
            .background_executor()
            .timer(lease.expires.saturating_duration_since(Instant::now()));
        let expiry = cx.spawn_in(window, async move |view, cx| {
            alarm.await;
            let _ = view.update_in(cx, |view, window, cx| view.check_script_panel(window, cx));
        });
        let focus_target = projection
            .first_enabled_focus()
            .cloned()
            .unwrap_or_else(|| close_focus.clone());

        self.script_panel = Some(ScriptPanel {
            window_id,
            load_gen,
            mount_generation,
            profile,
            lease,
            panel_id,
            primary_capability,
            title,
            token: render.session_token,
            projection,
            close_focus,
            last_toast: None,
            last_command: None,
            busy: false,
            cancel: CancelToken::new(),
            _watch: watch,
            _expiry: expiry,
        });
        self.apply_script_effects(&render.effects, cx);
        if !self.modal_open() && !self.choosing {
            window.focus(&focus_target, cx);
        }
        cx.notify();
        Ok(())
    }

    fn script_panel_current(&self, panel: &ScriptPanel, cx: &Context<Self>) -> bool {
        panel.window_id == self.script_window_id
            && panel.load_gen == self.script_load_gen
            && panel.projection.control_set.is_open()
            && panel.token.is_live()
            && self.script_mount_allowed(panel.profile, &panel.lease, cx)
    }

    pub(in crate::ui) fn check_script_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .script_panel
            .as_ref()
            .is_some_and(|panel| !self.script_panel_current(panel, cx))
        {
            self.close_script_panel(window, cx);
        }
    }

    pub(in crate::ui) fn release_script_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(mut panel) = self.script_panel.take() {
            panel.projection.control_set.close_window();
            panel.cancel.cancel();
            self.reject_script_mount(&panel.lease, &panel.token, cx);
        }
    }

    pub(in crate::ui) fn close_script_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self
            .script_panel
            .as_ref()
            .is_some_and(|p| p.close_focus.is_focused(window) || p.projection.any_focused(window));
        self.release_script_panel(cx);
        if focused && !self.modal_open() {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn script_panel_matches(
        &self,
        expected_window: u64,
        expected_gen: u64,
        cancel: &CancelToken,
        cx: &Context<Self>,
    ) -> Option<(u64, u64)> {
        self.script_panel
            .as_ref()
            .filter(|p| {
                p.window_id == expected_window
                    && p.mount_generation == expected_gen
                    && p.cancel.same_token(cancel)
                    && !cancel.is_cancelled()
                    && self.script_panel_current(p, cx)
            })
            .map(|p| p.profile)
    }

    fn spawn_panel_future<R: 'static>(
        &mut self,
        (expected_window, expected_gen): (u64, u64),
        cancel: CancelToken,
        fut: impl std::future::Future<Output = R> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, (u64, u64), &CancelToken, R, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        cx.spawn_in(window, async move |view, cx| {
            let result = fut.await;
            if !cancel.is_cancelled() {
                let _ = view.update_in(cx, |view, window, cx| {
                    let Some(profile) =
                        view.script_panel_matches(expected_window, expected_gen, &cancel, cx)
                    else {
                        return view.check_script_panel(window, cx);
                    };
                    done(view, profile, &cancel, result, window, cx);
                });
            }
        })
        .detach();
    }

    fn script_panel_activate(
        &mut self,
        expected_window: u64,
        expected_gen: u64,
        control_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let Some(panel) = self.script_panel.as_ref() else {
            return;
        };
        if panel.busy || !self.script_panel_current(panel, cx) {
            return self.check_script_panel(window, cx);
        }
        let granted = self
            .plugin_center
            .read(cx)
            .granted_capabilities(panel.profile, &panel.lease);
        match panel.projection.control_set.dispatch(
            expected_window,
            expected_gen,
            control_id,
            &granted,
        ) {
            Ok(_) => {}
            Err(ControlError::PermissionDenied) => {
                if let Some(p) = self.script_panel.as_mut() {
                    p.last_toast = Some("权限不足，已拒绝执行该操作。".to_owned());
                }
                return cx.notify();
            }
            Err(ControlError::StaleWindow) => return self.check_script_panel(window, cx),
            Err(_) => return,
        }
        let Some(action) = panel.projection.action_for(control_id).cloned() else {
            return;
        };
        match action {
            ControlAction::None => {}
            ControlAction::Command(cmd) => {
                if self.apply_script_command(&cmd, cx)
                    && let Some(p) = self.script_panel.as_mut()
                {
                    p.last_command = Some(cmd);
                    cx.notify();
                }
            }
            ControlAction::Callback(callback_id) => {
                let (profile, token, cancel) =
                    (panel.profile, panel.token.clone(), panel.cancel.clone());
                let pending = self.plugin_center.update(cx, |center, _| {
                    let lease = &self.script_panel.as_ref().expect("panel checked").lease;
                    center.submit_script_callback(
                        profile,
                        lease,
                        &token,
                        callback_id,
                        Limits::default(),
                    )
                });
                match pending {
                    Ok(pending) => {
                        if let Some(p) = self.script_panel.as_mut() {
                            p.busy = true;
                        }
                        cx.notify();
                        self.spawn_panel_future(
                            (expected_window, expected_gen),
                            cancel,
                            async move { pending.recv().await },
                            window,
                            cx,
                            move |view, profile, cancel, result, window, cx| {
                                let finished = result.and_then(|ready| {
                                    view.plugin_center.update(cx, |center, _| {
                                        let lease =
                                            &view.script_panel.as_ref().expect("checked").lease;
                                        center.finish_script_callback(profile, lease, ready)
                                    })
                                });
                                match finished {
                                    Ok(effects) => {
                                        view.apply_script_effects(&effects, cx);
                                        view.rerender_script_panel(
                                            expected_window,
                                            expected_gen,
                                            cancel.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                    Err(err) => view.handle_script_panel_error(err, window, cx),
                                }
                            },
                        );
                    }
                    Err(err) => self.handle_script_panel_error(err, window, cx),
                }
            }
        }
    }

    fn rerender_script_panel(
        &mut self,
        expected_window: u64,
        expected_gen: u64,
        cancel: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.script_panel.as_ref() else {
            return;
        };
        let (profile, panel_id) = (panel.profile, panel.panel_id.clone());
        let pending = self.plugin_center.update(cx, |center, _| {
            let lease = &self.script_panel.as_ref().expect("panel checked").lease;
            center.submit_script_panel_rerender(profile, lease, &panel_id, Limits::default())
        });
        match pending {
            Ok(pending) => self.spawn_panel_future(
                (expected_window, expected_gen),
                cancel,
                async move { pending.recv().await },
                window,
                cx,
                |view, profile, _, result, window, cx| {
                    let rendered = result.and_then(|ready| {
                        view.plugin_center.update(cx, |center, _| {
                            let lease = &view.script_panel.as_ref().expect("checked").lease;
                            center.finish_script_panel(profile, lease, ready)
                        })
                    });
                    match rendered {
                        Ok(render) => view.swap_script_panel_render(render, window, cx),
                        Err(err) => view.handle_script_panel_error(err, window, cx),
                    }
                },
            ),
            Err(err) => self.handle_script_panel_error(err, window, cx),
        }
    }

    fn swap_script_panel_render(
        &mut self,
        render: ScriptPanelRender,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !render.session_token.is_live() {
            return self.close_script_panel(window, cx);
        }
        let candidate_gen = self.script_panel_generation.saturating_add(1).max(1);
        let prior_focused = self
            .script_panel
            .as_ref()
            .and_then(|p| p.projection.focused_id(window));
        let reconciled = {
            let mut mk = focus_factory(cx);
            let Some(panel) = self.script_panel.as_mut() else {
                return;
            };
            panel.projection.reconcile(
                candidate_gen,
                panel.primary_capability,
                &render.output,
                &mut mk,
            )
        };
        let Ok(remounted) = reconciled else {
            self.close_script_panel(window, cx);
            self.message = Some("脚本面板刷新校验失败，已关闭面板。");
            return cx.notify();
        };
        if remounted {
            self.script_panel_generation = candidate_gen;
        }
        let focus_target = self.script_panel.as_mut().and_then(|panel| {
            if remounted {
                panel.mount_generation = candidate_gen;
            }
            panel.token = render.session_token;
            panel.title = sanitize_panel_title(render.output.title.as_deref(), &panel.panel_id);
            panel.busy = false;
            prior_focused.map(|id| {
                panel
                    .projection
                    .focus_for(&id)
                    .or_else(|| panel.projection.first_enabled_focus())
                    .cloned()
                    .unwrap_or_else(|| panel.close_focus.clone())
            })
        });
        self.apply_script_effects(&render.effects, cx);
        if let Some(target) = focus_target
            && !self.modal_open()
            && !self.choosing
        {
            window.focus(&target, cx);
        }
        cx.notify();
    }

    fn handle_script_panel_error(
        &mut self,
        err: ScriptRuntimeError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if err.is_sandbox_trap() {
            self.close_script_panel(window, cx);
            self.message = Some("脚本插件触发沙箱限制，已安全停止。");
        } else if err.is_rejected_late() {
            return self.close_script_panel(window, cx);
        } else if let Some(panel) = self.script_panel.as_mut() {
            panel.busy = false;
            panel.last_toast = Some(
                if err.is_permission_denied() {
                    "权限不足，已拒绝执行该操作。"
                } else {
                    "脚本执行未完成，已保留原状态。"
                }
                .to_owned(),
            );
        }
        cx.notify();
    }

    pub(in crate::ui) fn script_panel_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.script_panel.as_ref()?;
        let live = self.script_panel_current(panel, cx);
        let appearance = self.workspace_appearance(cx);
        let (colors, t) = (appearance.colors(), appearance.tokens());
        let [left, right] = self.gallery.insets(window);
        let width =
            (f32::from(window.viewport_size().width) - left - right - 24.).clamp(196., 304.);
        let (expected_window, expected_gen) = (panel.window_id, panel.mount_generation);

        let close_button = style_icon_button(
            command_button(
                "script-panel-close",
                appearance.label("关闭脚本面板", "Close script panel"),
                &panel.close_focus,
                cx,
                move |view, window, cx| {
                    if view.script_panel.as_ref().is_some_and(|a| {
                        a.window_id == expected_window && a.mount_generation == expected_gen
                    }) {
                        view.close_script_panel(window, cx);
                    }
                },
            ),
            Glyph::Close,
            true,
            false,
            false,
            t,
        );

        let dot = div()
            .flex_none()
            .size(px(6.))
            .bg(if live { t.accent } else { t.danger });
        let left_row = hstack(6.).flex_1().min_w_0().child(dot).child(
            ellipsis_text(panel.title.clone())
                .flex_1()
                .font_weight(FontWeight::MEDIUM)
                .text_size(t.text_sm)
                .text_color(t.text),
        );
        let right_row = hstack(4.)
            .flex_none()
            .when(panel.busy && live, |row| {
                row.child(badge(
                    appearance.label("运行中", "Busy"),
                    BadgeTone::Accent,
                    t,
                ))
            })
            .child(
                badge(panel.lease.owner.id().to_owned(), BadgeTone::Muted, t)
                    .max_w(px(96.))
                    .overflow_hidden(),
            )
            .child(close_button);
        let header = hstack(6.)
            .w_full()
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .justify_between()
            .child(left_row)
            .child(right_row);

        let container = vstack(0.)
            .id(&panel.close_focus)
            .role(Role::Group)
            .accessibility_id("script-panel")
            .aria_label(format!("{} · {}", panel.title, panel.lease.owner.id()))
            .absolute()
            .occlude()
            .bottom(px(68.))
            .left(px(left + 10.))
            .w(px(width))
            .rounded(t.r_lg)
            .border_1()
            .border_color(if live { t.line_strong } else { t.danger })
            .bg(t.overlay)
            .shadow(t.elevation_shadow())
            .overflow_hidden()
            .font_family(t.font_ui)
            .text_color(t.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header);

        let mut body = vstack(8.).w_full().p(px(10.));
        if !live {
            let notice = appearance.label(
                "脚本权限、安装或媒体已变化，请关闭面板。",
                "Script permission, installation, or media changed.",
            );
            return Some(container.child(body.child(status_banner(
                "script-panel-stale",
                notice,
                BannerTone::Danger,
                t,
            ))));
        }
        if let Some(toast) = panel.last_toast.as_ref() {
            let tone = if toast.contains("拒绝") || toast.contains("未完成") {
                BannerTone::Danger
            } else {
                BannerTone::Accent
            };
            body = body.child(status_banner("script-panel-toast", toast.clone(), tone, t));
        }

        let mut controls_col = vstack(6.).w_full();
        for idx in 0..panel.projection.controls_len() {
            let (render_desc, projected) = panel.projection.render_pair(idx, panel.busy);
            if render_desc.kind == ControlKind::Text {
                controls_col = controls_col.child(render_semantic_text(
                    render_desc,
                    projected.a11y_id.clone(),
                    colors,
                ));
            } else if let Some(focus) = projected.focus.as_ref() {
                let dispatch_id = projected.id.clone();
                controls_col = controls_col.child(render_semantic_button(
                    render_desc,
                    projected.a11y_id.clone(),
                    projected.label.clone(),
                    focus,
                    colors,
                    cx,
                    move |view, window, cx| {
                        view.script_panel_activate(
                            expected_window,
                            expected_gen,
                            &dispatch_id,
                            window,
                            cx,
                        );
                    },
                ));
            }
        }
        Some(container.child(body.child(controls_col)))
    }
}

#[cfg(test)]
mod tests;
