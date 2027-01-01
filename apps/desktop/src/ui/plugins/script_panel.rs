//! Per-window mounted verified `plugin.js` / compiled JSX/TSX panel backed by
//! the single live `SemanticControlSet` gate and `Runner` script session.
//!
//! Closing the window, reopening media, unmounting the panel, disabling,
//! uninstalling, revoking permissions, or revoking version trust immediately
//! closes both `SemanticControlSet` and `ScriptSessionToken`, rejecting any
//! late callback with zero side effects on this window or sibling windows.
use super::{Desktop, catalog::Lease};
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
    Context, FocusHandle, FontWeight, MouseButton, Role, Subscription, Task, Window, div,
    prelude::*, px,
};
use iris_app::{Action as PlaybackAction, Phase};
use iris_base::{rt::CancelToken, text::has_control_or_bidi};
use iris_plugin_host::{
    Capability,
    script::{
        ControlAction, Limits, PanelOutput, ScriptEffects, ScriptPanelRender, ScriptRuntimeError,
        ScriptSessionToken, required_command_capability,
    },
};
use std::time::Instant;

const MAX_TITLE_CHARS: usize = 120;

struct ScriptControlBinding {
    id: String,
    action: ControlAction,
    focus: FocusHandle,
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
    control_set: SemanticControlSet,
    bindings: Vec<ScriptControlBinding>,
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
        self.control_set.close_window();
        self.cancel.cancel();
    }
}

fn sanitize_panel_title(title: Option<&str>, fallback: &str) -> String {
    if let Some(raw) = title {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && trimmed.chars().count() <= MAX_TITLE_CHARS
            && !has_control_or_bidi(trimmed)
            && !trimmed.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
        {
            return trimmed.to_owned();
        }
    }
    fallback.to_owned()
}

/// Convert validated `iris-script` `PanelOutput` controls into the unified
/// live `SemanticControlSet`, rejecting missing/blank labels, invalid roles,
/// duplicate IDs, or unauthorized commands before mount.
pub(in crate::ui::plugins) fn build_script_control_set(
    window_id: u64,
    mount_generation: u64,
    primary_capability: Capability,
    output: &PanelOutput,
) -> Result<(SemanticControlSet, Vec<(String, ControlAction)>), ControlError> {
    let mut descriptors = Vec::with_capacity(output.controls.len());
    let mut actions = Vec::with_capacity(output.controls.len());
    for control in &output.controls {
        let required_cap = match &control.action {
            ControlAction::Command(cmd_id) => {
                let cap = required_command_capability(cmd_id)
                    .map_err(|_| ControlError::PermissionDenied)?;
                Some(cap)
            }
            ControlAction::Callback(_) => Some(primary_capability),
            ControlAction::None => None,
        };
        let descriptor = SemanticControlDescriptor::from_script_control(control, required_cap)?;
        actions.push((descriptor.id.clone(), control.action.clone()));
        descriptors.push(descriptor);
    }
    let set = SemanticControlSet::mount(window_id, mount_generation, descriptors)?;
    Ok((set, actions))
}

fn make_bindings(
    actions: Vec<(String, ControlAction)>,
    cx: &Context<Desktop>,
) -> Vec<ScriptControlBinding> {
    actions
        .into_iter()
        .enumerate()
        .map(|(index, (id, action))| ScriptControlBinding {
            id,
            action,
            focus: cx
                .focus_handle()
                .tab_index(70 + index as isize)
                .tab_stop(true),
        })
        .collect()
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
                true
            }
            "playback.toggle" => {
                self.perform(PlaybackAction::Toggle, cx);
                true
            }
            "playback.play" => {
                if self.player.phase() == Phase::Ended {
                    self.perform(PlaybackAction::Replay, cx);
                } else if self.player.state().paused {
                    self.perform(PlaybackAction::Toggle, cx);
                }
                true
            }
            "playback.pause" => {
                if !self.player.state().paused && self.player.phase() == Phase::Playing {
                    self.perform(PlaybackAction::Toggle, cx);
                }
                true
            }
            "playback.seek" => {
                self.perform(PlaybackAction::SeekBy(5), cx);
                true
            }
            _ => false,
        }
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
        let window_id = self.script_window_id;
        let load_gen = self.script_load_gen;
        let mount_generation = self.script_panel_generation.saturating_add(1).max(1);
        self.script_panel_generation = mount_generation;

        let Ok((control_set, actions)) = build_script_control_set(
            window_id,
            mount_generation,
            primary_capability,
            &render.output,
        ) else {
            self.plugin_center.update(cx, |center, cx| {
                center.close_script_session(&render.session_token);
                if center.release_activation(&lease.id) {
                    cx.notify();
                }
            });
            return Err("脚本面板控件校验失败，已拒绝挂载。");
        };

        let bindings = make_bindings(actions, cx);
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
        let focus_target = bindings
            .iter()
            .find(|b| {
                control_set
                    .get(&b.id)
                    .is_some_and(|desc| desc.is_interactive() && !desc.disabled)
            })
            .map_or_else(|| close_focus.clone(), |b| b.focus.clone());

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
            control_set,
            bindings,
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
        self.mode == crate::startup::Mode::Normal
            && self.player.phase() != Phase::Closed
            && panel.window_id == self.script_window_id
            && panel.load_gen == self.script_load_gen
            && panel.control_set.is_open()
            && panel.token.is_live()
            && Instant::now() < panel.lease.expires
            && self
                .profile
                .as_ref()
                .is_some_and(|c| (c.profile_id(), c.session_id()) == panel.profile)
            && self
                .plugin_center
                .read(cx)
                .lease_active(panel.profile, &panel.lease)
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
            panel.control_set.close_window();
            panel.cancel.cancel();
            self.plugin_center.update(cx, |center, cx| {
                center.close_script_session(&panel.token);
                if center.release_activation(&panel.lease.id) {
                    cx.notify();
                }
            });
        }
    }

    pub(in crate::ui) fn close_script_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.script_panel.as_ref().is_some_and(|panel| {
            panel.close_focus.is_focused(window)
                || panel.bindings.iter().any(|b| b.focus.is_focused(window))
        });
        self.release_script_panel(cx);
        if focused && !self.modal_open() {
            window.focus(&self.focus, cx);
        }
        cx.notify();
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
            self.check_script_panel(window, cx);
            return;
        }
        let granted = self
            .plugin_center
            .read(cx)
            .granted_capabilities(panel.profile, &panel.lease);
        match panel
            .control_set
            .dispatch(expected_window, expected_gen, control_id, &granted)
        {
            Ok(_) => {}
            Err(ControlError::PermissionDenied) => {
                if let Some(panel) = self.script_panel.as_mut() {
                    panel.last_toast = Some("权限不足，已拒绝执行该操作。".to_owned());
                }
                cx.notify();
                return;
            }
            Err(ControlError::StaleWindow) => {
                self.check_script_panel(window, cx);
                return;
            }
            Err(_) => return,
        }
        let action = panel
            .bindings
            .iter()
            .find(|b| b.id == control_id)
            .map(|b| b.action.clone());
        let Some(action) = action else {
            return;
        };
        match action {
            ControlAction::None => {}
            ControlAction::Command(cmd) => {
                if self.apply_script_command(&cmd, cx)
                    && let Some(panel) = self.script_panel.as_mut()
                {
                    panel.last_command = Some(cmd);
                    cx.notify();
                }
            }
            ControlAction::Callback(callback_id) => {
                let profile = panel.profile;
                let token = panel.token.clone();
                let cancel = panel.cancel.clone();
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
                        if let Some(panel) = self.script_panel.as_mut() {
                            panel.busy = true;
                        }
                        cx.notify();
                        cx.spawn_in(window, async move |view, cx| {
                            let result = pending.recv().await;
                            if cancel.is_cancelled() {
                                return;
                            }
                            let _ = view.update_in(cx, |view, window, cx| {
                                view.finish_script_callback_step(
                                    expected_window,
                                    expected_gen,
                                    &cancel,
                                    result,
                                    window,
                                    cx,
                                );
                            });
                        })
                        .detach();
                    }
                    Err(err) => self.handle_script_panel_error(err, window, cx),
                }
            }
        }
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
            .filter(|panel| {
                panel.window_id == expected_window
                    && panel.mount_generation == expected_gen
                    && panel.cancel.same_token(cancel)
                    && !cancel.is_cancelled()
                    && self.script_panel_current(panel, cx)
            })
            .map(|panel| panel.profile)
    }

    fn finish_script_callback_step(
        &mut self,
        expected_window: u64,
        expected_gen: u64,
        cancel: &CancelToken,
        result: Result<iris_plugin_host::runner::ScriptReady<ScriptEffects>, ScriptRuntimeError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.script_panel_matches(expected_window, expected_gen, cancel, cx)
        else {
            self.check_script_panel(window, cx);
            return;
        };
        let finished = result.and_then(|ready| {
            self.plugin_center.update(cx, |center, _| {
                let lease = &self.script_panel.as_ref().expect("panel checked").lease;
                center.finish_script_callback(profile, lease, ready)
            })
        });
        match finished {
            Ok(effects) => {
                self.apply_script_effects(&effects, cx);
                self.rerender_script_panel(
                    expected_window,
                    expected_gen,
                    cancel.clone(),
                    window,
                    cx,
                );
            }
            Err(err) => self.handle_script_panel_error(err, window, cx),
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
        let profile = panel.profile;
        let panel_id = panel.panel_id.clone();
        let pending = self.plugin_center.update(cx, |center, _| {
            let lease = &self.script_panel.as_ref().expect("panel checked").lease;
            center.submit_script_panel_rerender(profile, lease, &panel_id, Limits::default())
        });
        match pending {
            Ok(pending) => {
                cx.spawn_in(window, async move |view, cx| {
                    let result = pending.recv().await;
                    if cancel.is_cancelled() {
                        return;
                    }
                    let _ = view.update_in(cx, |view, window, cx| {
                        if view
                            .script_panel_matches(expected_window, expected_gen, &cancel, cx)
                            .is_none()
                        {
                            view.check_script_panel(window, cx);
                            return;
                        }
                        let rendered = result.and_then(|ready| {
                            view.plugin_center.update(cx, |center, _| {
                                let lease =
                                    &view.script_panel.as_ref().expect("panel checked").lease;
                                center.finish_script_panel(profile, lease, ready)
                            })
                        });
                        match rendered {
                            Ok(render) => view.swap_script_panel_render(render, window, cx),
                            Err(err) => view.handle_script_panel_error(err, window, cx),
                        }
                    });
                })
                .detach();
            }
            Err(err) => self.handle_script_panel_error(err, window, cx),
        }
    }

    fn swap_script_panel_render(
        &mut self,
        render: ScriptPanelRender,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.script_panel.as_mut() else {
            return;
        };
        let next_gen = self.script_panel_generation.saturating_add(1).max(1);
        self.script_panel_generation = next_gen;
        let Ok((control_set, actions)) = build_script_control_set(
            panel.window_id,
            next_gen,
            panel.primary_capability,
            &render.output,
        ) else {
            self.close_script_panel(window, cx);
            self.message = Some("脚本面板刷新校验失败，已关闭面板。");
            cx.notify();
            return;
        };
        let prior_focused = panel
            .bindings
            .iter()
            .find(|b| b.focus.is_focused(window))
            .map(|b| b.id.clone());
        panel.control_set.close_window();
        panel.mount_generation = next_gen;
        panel.token = render.session_token;
        panel.title = sanitize_panel_title(render.output.title.as_deref(), &panel.panel_id);
        panel.control_set = control_set;
        panel.bindings = make_bindings(actions, cx);
        panel.busy = false;
        let focus_target = prior_focused.and_then(|id| {
            panel
                .bindings
                .iter()
                .find(|b| b.id == id)
                .map(|b| b.focus.clone())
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
            cx.notify();
        } else if err.is_rejected_late() {
            self.close_script_panel(window, cx);
        } else if err.is_permission_denied() {
            if let Some(panel) = self.script_panel.as_mut() {
                panel.busy = false;
                panel.last_toast = Some("权限不足，已拒绝执行该操作。".to_owned());
            }
            cx.notify();
        } else {
            if let Some(panel) = self.script_panel.as_mut() {
                panel.busy = false;
                panel.last_toast = Some("脚本执行未完成，已保留原状态。".to_owned());
            }
            cx.notify();
        }
    }

    pub(in crate::ui) fn script_panel_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.script_panel.as_ref()?;
        let live = self.script_panel_current(panel, cx);
        let appearance = self.workspace_appearance(cx);
        let colors = appearance.colors();
        let t = appearance.tokens();
        let [left, right] = self.gallery.insets(window);
        let size = self.gallery.stage(window);
        let width = (f32::from(size.width) - left - right - 24.).clamp(196., 304.);
        let expected_window = panel.window_id;
        let expected_gen = panel.mount_generation;

        let close_button = style_icon_button(
            command_button(
                "script-panel-close",
                appearance.label("关闭脚本面板", "Close script panel"),
                &panel.close_focus,
                cx,
                move |view, window, cx| {
                    if view.script_panel.as_ref().is_some_and(|active| {
                        active.window_id == expected_window
                            && active.mount_generation == expected_gen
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

        let header = div()
            .w_full()
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_none().size(px(6.)).bg(if live {
                        t.accent
                    } else {
                        t.danger
                    }))
                    .child(
                        ellipsis_text(panel.title.clone())
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_sm)
                            .text_color(t.text),
                    ),
            )
            .child(
                hstack(4.)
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
                    .child(close_button),
            );

        let container = div()
            .id(&panel.close_focus)
            .role(Role::Group)
            .accessibility_id("script-panel")
            .aria_label(format!("{} · {}", panel.title, panel.lease.owner.id()))
            .absolute()
            .occlude()
            .bottom(px(68.))
            .left(px(left + 10.))
            .w(px(width))
            .flex()
            .flex_col()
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
        for descriptor in panel.control_set.controls() {
            let a11y_id = format!("script-control-{}", descriptor.id);
            if descriptor.kind == ControlKind::Text {
                controls_col =
                    controls_col.child(render_semantic_text(descriptor, a11y_id, colors));
                continue;
            }
            let Some(binding) = panel.bindings.iter().find(|b| b.id == descriptor.id) else {
                continue;
            };
            let dispatch_id = descriptor.id.clone();
            let mut render_desc = descriptor.clone();
            if panel.busy {
                render_desc.disabled = true;
            }
            controls_col = controls_col.child(render_semantic_button(
                &render_desc,
                a11y_id,
                descriptor.label.clone(),
                &binding.focus,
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
        Some(container.child(body.child(controls_col)))
    }
}

#[cfg(test)]
mod tests;
