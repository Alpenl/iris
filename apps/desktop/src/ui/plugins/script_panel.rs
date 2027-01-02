//! Per-window mounted verified `plugin.js` / compiled JSX/TSX panel backed by
//! the single live `SemanticControlSet` gate and `Runner` script session.
use super::{
    Desktop,
    catalog::{Lease, sanitize_label},
};
use crate::ui::{
    kit::{
        BadgeTone, BannerTone, Glyph, badge, command_button, ellipsis_text, hstack, status_banner,
        style_icon_button, tooltip_view, vstack,
    },
    semantic_control::{
        ControlError, ControlKind, SemanticControlDescriptor, SemanticControlSet,
        render_semantic_button, render_semantic_text,
    },
    tools::Tab,
};
use gpui::{
    AnyElement, AnyWindowHandle, Context, FocusHandle, Role, SharedString, Subscription, Task,
    Window, div, prelude::*, px,
};
use iris_app::{Action as PlaybackAction, Phase};
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    Capability,
    runner::ErrorCode,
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

impl ScriptPanelProjection {
    pub(in crate::ui::plugins) fn mount(
        window_id: u64,
        mount_generation: u64,
        primary_capability: Capability,
        output: &PanelOutput,
        mut make_focus: impl FnMut(usize) -> Option<FocusHandle>,
    ) -> Result<Self, ControlError> {
        let mut raw_descriptors = Vec::with_capacity(output.controls.len());
        let mut actions = Vec::with_capacity(output.controls.len());
        for raw in &output.controls {
            let cap = required_capability_for(&raw.action, primary_capability)?;
            raw_descriptors.push(SemanticControlDescriptor::from_script_control(raw, cap)?);
            actions.push(raw.action.clone());
        }
        let control_set = SemanticControlSet::mount(window_id, mount_generation, raw_descriptors)?;
        let mut controls = Vec::with_capacity(actions.len());
        let mut by_id = HashMap::with_capacity(actions.len());
        let mut interactive_idx = 0usize;
        for (idx, (desc, action)) in control_set.controls().iter().zip(actions).enumerate() {
            let id: SharedString = desc.id.clone().into();
            let a11y_id: SharedString = format!("script-control-{}", desc.id).into();
            let focus = desc
                .is_interactive()
                .then(|| {
                    let handle = make_focus(interactive_idx);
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
                let has_text_updates = !text_updates.is_empty();
                for (i, updated) in text_updates {
                    let mut busy_desc = updated.clone();
                    busy_desc.disabled = true;
                    let slot = &mut self.controls[i];
                    slot.label = updated.label.clone().into();
                    slot.normal_desc = updated;
                    slot.busy_desc = busy_desc;
                }
                if has_text_updates {
                    self.control_set = SemanticControlSet::mount(
                        window_id,
                        current_gen,
                        self.controls
                            .iter()
                            .map(|c| c.normal_desc.clone())
                            .collect(),
                    )?;
                }
                for (proj, action) in self.controls.iter_mut().zip(next_actions) {
                    proj.action = action;
                }
                return Ok(false);
            }
        }
        let next = Self::mount(
            window_id,
            next_generation,
            primary_capability,
            output,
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
}

pub(in crate::ui) struct ScriptPanel {
    key: SharedString,
    /// The player. Callbacks return here, wherever the panel is drawn.
    home: AnyWindowHandle,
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

#[inline]
fn script_phase_allowed(phase: Phase) -> bool {
    !matches!(phase, Phase::Closed | Phase::Failed)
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

    pub(in crate::ui::plugins) fn apply_script_commands(
        &mut self,
        effects: &ScriptEffects,
        cx: &mut Context<Self>,
    ) {
        for command in &effects.commands {
            let _ = self.apply_script_command(command, cx);
        }
    }

    /// The effects of a panel's own callback or render. A command can end the
    /// panel, which then has no place any more.
    fn apply_panel_effects(
        &mut self,
        expected_gen: u64,
        effects: &ScriptEffects,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.apply_script_commands(effects, cx);
        let at = self.panel_at(expected_gen)?;
        let panel = &mut self.script_panels[at];
        if let Some(toast) = effects.toasts.last() {
            panel.last_toast = Some(toast.clone());
        }
        if let Some(cmd) = effects.commands.last() {
            panel.last_command = Some(cmd.clone());
        }
        Some(at)
    }

    pub(in crate::ui) fn script_tabs(&self) -> Vec<Tab> {
        let panels = self.script_panels.iter();
        panels.map(|panel| Tab::Script(panel.key.clone())).collect()
    }

    pub(in crate::ui) fn script_title(&self, key: &SharedString) -> SharedString {
        let mut panels = self.script_panels.iter();
        let panel = panels.find(|panel| panel.key == *key);
        panel.map_or_else(|| key.clone(), |panel| panel.title.clone().into())
    }

    fn script_mount_allowed(&self, profile: (u64, u64), lease: &Lease, cx: &Context<Self>) -> bool {
        self.mode == crate::startup::Mode::Normal
            && script_phase_allowed(self.player.phase())
            && !self.choosing
            && Instant::now() < lease.expires
            && self
                .profile
                .as_ref()
                .is_some_and(|c| (c.profile_id(), c.session_id()) == profile)
            && self.plugin_center.read(cx).lease_active(profile, lease)
    }

    /// Advance the window's script media load generation, clear prior-load
    /// `MediaStateStore` entries, and reclaim mounted `ScriptPanel`s whose
    /// generation or playback phase is no longer current.
    pub(in crate::ui) fn advance_script_media_load(&mut self, cx: &mut Context<Self>) {
        self.script_load_gen = self.script_load_gen.saturating_add(1).max(1);
        let script_window = self.script_window_id;
        let script_load = self.script_load_gen;
        self.plugin_center.update(cx, |center, _| {
            center.advance_media_load(script_window, script_load)
        });
        self.check_script_panels(cx);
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
        if !self.script_mount_allowed(profile, &lease, cx) || !render.session_token.is_live() {
            self.reject_script_mount(&lease, &render.session_token, cx);
            return Err("脚本面板授权已失效，未挂载面板。");
        }
        let key = SharedString::from(format!("{}/{panel_id}", lease.owner.id()));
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
        let watch = cx.observe(&self.plugin_center, |view, _, cx| {
            view.check_script_panels(cx)
        });
        let alarm = cx
            .background_executor()
            .timer(lease.expires.saturating_duration_since(Instant::now()));
        let expiry = cx.spawn(async move |view, cx| {
            alarm.await;
            let _ = view.update(cx, |view, cx| view.check_script_panels(cx));
        });
        let focus_target = projection
            .first_enabled_focus()
            .cloned()
            .unwrap_or_else(|| close_focus.clone());

        let panel = ScriptPanel {
            key: key.clone(),
            home: window.window_handle(),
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
        };
        // Mounting a panel again replaces it where it stands.
        match self.script_panels.iter().position(|p| p.key == key) {
            Some(at) => {
                self.release_panel(at, cx);
                self.script_panels.insert(at, panel);
            }
            None => self.script_panels.push(panel),
        }
        let kept = self.apply_panel_effects(mount_generation, &render.effects, cx);
        let tab = Tab::Script(key);
        if kept.is_some() && !self.tools.is_apart(&tab) {
            self.open_tab(&tab, window, cx);
            if !self.modal_open() && !self.choosing {
                window.focus(&focus_target, cx);
            }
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

    pub(in crate::ui) fn check_script_panels(&mut self, cx: &mut Context<Self>) {
        while let Some(at) = self
            .script_panels
            .iter()
            .position(|panel| !self.script_panel_current(panel, cx))
        {
            self.close_panel(at, cx);
        }
    }

    fn release_panel(&mut self, at: usize, cx: &mut Context<Self>) {
        let mut panel = self.script_panels.remove(at);
        panel.projection.control_set.close_window();
        panel.cancel.cancel();
        self.reject_script_mount(&panel.lease, &panel.token, cx);
    }

    /// Every panel goes with the player.
    pub(in crate::ui) fn release_script_panels(&mut self, cx: &mut Context<Self>) {
        while !self.script_panels.is_empty() {
            self.release_panel(0, cx);
        }
    }

    fn close_panel(&mut self, at: usize, cx: &mut Context<Self>) {
        let home = self.script_panels[at].home;
        self.release_panel(at, cx);
        cx.notify();
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            _ = home.update(cx, |_, window, cx| {
                _ = view.update(cx, |view, cx| view.settle_tools(window, cx));
            });
        });
    }

    fn panel_at(&self, expected_gen: u64) -> Option<usize> {
        let mut panels = self.script_panels.iter();
        panels.position(|panel| panel.mount_generation == expected_gen)
    }

    fn script_panel_matches(
        &self,
        expected_window: u64,
        expected_gen: u64,
        cancel: &CancelToken,
        cx: &Context<Self>,
    ) -> Option<usize> {
        self.panel_at(expected_gen).filter(|at| {
            let panel = &self.script_panels[*at];
            panel.window_id == expected_window
                && panel.cancel.same_token(cancel)
                && !cancel.is_cancelled()
                && self.script_panel_current(panel, cx)
        })
    }

    fn script_panel_activate(
        &mut self,
        expected_window: u64,
        expected_gen: u64,
        control_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || !script_phase_allowed(self.player.phase()) {
            return;
        }
        let Some(at) = self.panel_at(expected_gen) else {
            return;
        };
        let panel = &self.script_panels[at];
        if panel.busy || !self.script_panel_current(panel, cx) {
            self.check_script_panels(cx);
            return;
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
                self.script_panels[at].last_toast = Some("权限不足，已拒绝执行该操作。".to_owned());
                cx.notify();
                return;
            }
            Err(ControlError::StaleWindow) => {
                self.check_script_panels(cx);
                return;
            }
            Err(_) => return,
        }
        let Some(action) = panel.projection.action_for(control_id).cloned() else {
            return;
        };
        match action {
            ControlAction::None => {}
            ControlAction::Command(cmd) => {
                if self.apply_script_command(&cmd, cx)
                    && let Some(at) = self.panel_at(expected_gen)
                {
                    self.script_panels[at].last_command = Some(cmd);
                    cx.notify();
                }
            }
            ControlAction::Callback(callback_id) => {
                let (profile, token, cancel) =
                    (panel.profile, panel.token.clone(), panel.cancel.clone());
                let pending = self.plugin_center.update(cx, |center, _| {
                    let lease = &self.script_panels[at].lease;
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
                        self.script_panels[at].busy = true;
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let result = pending.recv().await;
                            if cancel.is_cancelled() {
                                return;
                            }
                            let _ = view.update(cx, |view, cx| {
                                view.finish_script_callback_step(
                                    expected_window,
                                    expected_gen,
                                    &cancel,
                                    result,
                                    cx,
                                );
                            });
                        })
                        .detach();
                    }
                    Err(err) => self.handle_script_panel_error(at, err, cx),
                }
            }
        }
    }

    fn finish_script_callback_step(
        &mut self,
        expected_window: u64,
        expected_gen: u64,
        cancel: &CancelToken,
        result: Result<iris_plugin_host::runner::ScriptReady<ScriptEffects>, ScriptRuntimeError>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.script_panel_matches(expected_window, expected_gen, cancel, cx) else {
            self.check_script_panels(cx);
            return;
        };
        let profile = self.script_panels[at].profile;
        let finished = result.and_then(|ready| {
            self.plugin_center.update(cx, |center, _| {
                let lease = &self.script_panels[at].lease;
                center.finish_script_callback(profile, lease, ready)
            })
        });
        match finished {
            Ok(effects) => {
                if let Some(at) = self.apply_panel_effects(expected_gen, &effects, cx) {
                    self.rerender_script_panel(at, cancel.clone(), cx);
                }
            }
            Err(err) => self.handle_script_panel_error(at, err, cx),
        }
    }

    fn rerender_script_panel(&mut self, at: usize, cancel: CancelToken, cx: &mut Context<Self>) {
        let panel = &self.script_panels[at];
        let (expected_window, expected_gen) = (panel.window_id, panel.mount_generation);
        let profile = panel.profile;
        let panel_id = panel.panel_id.clone();
        let pending = self.plugin_center.update(cx, |center, _| {
            let lease = &self.script_panels[at].lease;
            center.submit_script_panel_rerender(profile, lease, &panel_id, Limits::default())
        });
        match pending {
            Ok(pending) => {
                cx.spawn(async move |view, cx| {
                    let result = pending.recv().await;
                    if cancel.is_cancelled() {
                        return;
                    }
                    let _ = view.update(cx, |view, cx| {
                        let Some(at) =
                            view.script_panel_matches(expected_window, expected_gen, &cancel, cx)
                        else {
                            view.check_script_panels(cx);
                            return;
                        };
                        let rendered = result.and_then(|ready| {
                            view.plugin_center.update(cx, |center, _| {
                                let lease = &view.script_panels[at].lease;
                                center.finish_script_panel(profile, lease, ready)
                            })
                        });
                        match rendered {
                            Ok(render) => view.swap_script_panel_render(at, render, cx),
                            Err(err) => view.handle_script_panel_error(at, err, cx),
                        }
                    });
                })
                .detach();
            }
            Err(err) => self.handle_script_panel_error(at, err, cx),
        }
    }

    fn swap_script_panel_render(
        &mut self,
        at: usize,
        render: ScriptPanelRender,
        cx: &mut Context<Self>,
    ) {
        if !render.session_token.is_live() {
            self.close_panel(at, cx);
            return;
        }
        let candidate_gen = self.script_panel_generation.saturating_add(1).max(1);
        let prior_focus: Vec<_> = self.script_panels[at]
            .projection
            .controls
            .iter()
            .filter_map(|c| Some((c.id.clone(), c.focus.clone()?)))
            .collect();
        let reconciled = {
            let mut mk = focus_factory(cx);
            let panel = &mut self.script_panels[at];
            panel.projection.reconcile(
                candidate_gen,
                panel.primary_capability,
                &render.output,
                &mut mk,
            )
        };
        let Ok(remounted) = reconciled else {
            self.close_panel(at, cx);
            self.message = Some("脚本面板刷新校验失败，已关闭面板。");
            return cx.notify();
        };
        if remounted {
            self.script_panel_generation = candidate_gen;
        }
        let panel = &mut self.script_panels[at];
        if remounted {
            panel.mount_generation = candidate_gen;
        }
        panel.token = render.session_token;
        panel.title = sanitize_panel_title(render.output.title.as_deref(), &panel.panel_id);
        panel.busy = false;
        let panel_gen = panel.mount_generation;
        let home = panel.home;
        let tab = Tab::Script(panel.key.clone());
        let host_window = self
            .tools
            .apart_windows()
            .into_iter()
            .find(|(t, _, _)| *t == tab)
            .map(|(_, handle, _)| handle.into())
            .unwrap_or(home);
        if remounted && !prior_focus.is_empty() {
            let restore = move |view: &mut Self, window: &mut Window, cx: &mut gpui::App| {
                let Some((focused_id, _)) = prior_focus
                    .iter()
                    .find(|(_, handle)| handle.is_focused(window))
                else {
                    return;
                };
                if view.modal_open() || view.choosing {
                    return;
                }
                if let Some(at) = view.panel_at(panel_gen) {
                    let panel = &view.script_panels[at];
                    let target = panel
                        .projection
                        .focus_for(focused_id)
                        .or_else(|| panel.projection.first_enabled_focus())
                        .unwrap_or(&panel.close_focus);
                    window.focus(target, cx);
                }
            };
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                if let Some(player) = host_window.downcast::<Self>() {
                    _ = player.update(cx, |view, window, cx| restore(view, window, cx));
                } else {
                    _ = host_window.update(cx, |_, window, cx| {
                        _ = view.update(cx, |view, cx| restore(view, window, cx));
                    });
                }
            });
        }
        self.apply_panel_effects(panel_gen, &render.effects, cx);
        self.tools.tell(&tab);
        cx.notify();
    }

    fn handle_script_panel_error(
        &mut self,
        at: usize,
        err: ScriptRuntimeError,
        cx: &mut Context<Self>,
    ) {
        let token_live = self.script_panels[at].token.is_live();
        match classify_script_panel_error(&err, token_live) {
            PanelErrorAction::CloseWithNotice(notice) => {
                self.close_panel(at, cx);
                self.message = Some(notice);
            }
            PanelErrorAction::CloseQuietly => {
                self.close_panel(at, cx);
            }
            PanelErrorAction::KeepWithToast(toast) => {
                let panel = &mut self.script_panels[at];
                panel.busy = false;
                panel.last_toast = Some(toast.to_owned());
            }
        }
        cx.notify();
    }

    /// What the panel draws, in the area or in a window of its own.
    pub(in crate::ui) fn script_panel_body(
        &self,
        key: &SharedString,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let panel = self.script_panels.iter().find(|panel| panel.key == *key)?;
        let live = self.script_panel_current(panel, cx);
        let appearance = self.workspace_appearance(cx);
        let (colors, t) = (appearance.colors(), appearance.tokens());
        let (expected_window, expected_gen) = (panel.window_id, panel.mount_generation);

        let label = appearance.label("关闭面板", "Close panel");
        let close_button = style_icon_button(
            command_button(
                "script-panel-close",
                label,
                &panel.close_focus,
                cx,
                move |view, _, cx| {
                    if let Some(at) = view.panel_at(expected_gen) {
                        view.close_panel(at, cx);
                    }
                },
            ),
            Glyph::Close,
            true,
            false,
            false,
            t,
        )
        .tooltip(tooltip_view(t, label, None));

        let header = hstack(6.)
            .w_full()
            .flex_none()
            .h(px(38. * t.ui_scale.max(1.)))
            .pl(px(12.))
            .pr(px(8.))
            .border_b_1()
            .border_color(t.line)
            .child(
                ellipsis_text(panel.lease.owner.id().to_owned())
                    .flex_1()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim),
            )
            .when(panel.busy && live, |row| {
                row.child(badge(
                    appearance.label("运行中", "Busy"),
                    BadgeTone::Accent,
                    t,
                ))
            })
            .child(close_button);

        let container = div()
            .id(SharedString::from(format!("script-panel-{key}")))
            .role(Role::Group)
            .accessibility_id("script-panel")
            .aria_label(format!("{} · {}", panel.title, panel.lease.owner.id()))
            .size_full()
            .flex()
            .flex_col()
            .font_family(t.font_ui)
            .text_color(t.text)
            .child(header);
        let content = div()
            .id(SharedString::from(format!("script-content-{key}")))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut body = vstack(8.).w_full().p(px(12.));

        if !live {
            let notice = appearance.label(
                "脚本权限、安装或媒体已变化，请关闭面板。",
                "Script permission, installation, or media changed.",
            );
            let banner = status_banner("script-panel-stale", notice, BannerTone::Danger, t);
            return Some(
                container
                    .child(content.child(body.child(banner)))
                    .into_any_element(),
            );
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
                    move |view, _, cx| {
                        view.script_panel_activate(expected_window, expected_gen, &dispatch_id, cx);
                    },
                ));
            }
        }
        Some(
            container
                .child(content.child(body.child(controls_col)))
                .into_any_element(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelErrorAction {
    CloseWithNotice(&'static str),
    CloseQuietly,
    KeepWithToast(&'static str),
}

fn classify_script_panel_error(err: &ScriptRuntimeError, token_live: bool) -> PanelErrorAction {
    if err.is_sandbox_trap() {
        PanelErrorAction::CloseWithNotice("脚本插件触发沙箱限制，已安全停止。")
    } else if err.is_rejected_late() {
        PanelErrorAction::CloseQuietly
    } else if !token_live
        || err.should_fault_lane()
        || matches!(
            err,
            ScriptRuntimeError::Host(ErrorCode::Timeout | ErrorCode::Internal)
        )
    {
        PanelErrorAction::CloseWithNotice(match err {
            ScriptRuntimeError::Host(ErrorCode::Timeout) => "脚本插件执行超时，已安全停止。",
            _ => "脚本插件运行异常，已安全停止。",
        })
    } else if err.is_permission_denied() {
        PanelErrorAction::KeepWithToast("权限不足，已拒绝执行该操作。")
    } else {
        PanelErrorAction::KeepWithToast("脚本执行未完成，已保留原状态。")
    }
}

#[cfg(test)]
mod tests;
