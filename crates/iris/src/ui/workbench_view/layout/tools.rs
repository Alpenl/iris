//! Window-local presentation choices. Discovery and the picker use package data only.
use super::*;
use crate::ui::kit::{ellipsis_text_lines, form::toggle, hstack, tip_in, vstack};
use gpui::{AppContext, MouseButton};
use iris_api::TextSpec;
use iris_api::v2::{ComponentOutcome, ComponentRejection, ComponentValue};
use iris_core::locale::UiLocale;
use iris_plugin_host::{ComponentKey, ComponentStatus, ComponentView, ValidatedWorkbenchBundle};
use std::collections::{BTreeMap, BTreeSet};

// Placement follows an installation across reviewed updates. Execution
// consent below deliberately binds both packages' actual bytes instead.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct LayoutId {
    installation: String,
    node: String,
}

impl From<&ComponentKey> for LayoutId {
    fn from(key: &ComponentKey) -> Self {
        Self {
            installation: key.installation.clone(),
            node: key.contribution.clone(),
        }
    }
}

// Static views need no execution grant. Dynamic tools start off and can only
// mount after an explicit choice for this slot and both reviewed packages.
type Consent = (LayoutId, [u8; 32], ComponentKey);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activation {
    Selected,
    Failed,
}

#[derive(Default)]
pub(in crate::ui::workbench_view) struct ToolChoices {
    dynamic: BTreeMap<Consent, Activation>,
    hidden_static: BTreeSet<(LayoutId, LayoutId)>,
    order: BTreeMap<LayoutId, Vec<LayoutId>>,
    picker: Option<(LayoutId, gpui::WeakFocusHandle)>,
    picker_session: u64,
}
impl ToolChoices {
    pub(in crate::ui::workbench_view) fn close_picker(&mut self) {
        self.picker = None;
    }
}

impl WindowShell {
    pub(in crate::ui) fn dismiss_tool_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, origin)) = self.workbench_ui.tools.picker.take() else {
            return false;
        };
        if let Some(focus) = origin.upgrade() {
            focus.focus(window, cx);
        } else {
            self.focus_surface(window, cx);
        }
        self.notify_ui(cx);
        true
    }

    pub(in crate::ui) fn reconcile_tool_choices(&mut self) {
        let plugins = self.app.plugins();
        let choices = &mut self.workbench_ui.tools;
        let available = |key: &ComponentKey| {
            plugins.plugin_identity(&key.plugin) == Some((key.installation.as_str(), key.digest))
                && plugins
                    .window()
                    .workbench_bundle(&key.plugin)
                    .is_some_and(|b| b.component_scopes.contains_key(&key.contribution))
        };
        choices.dynamic.retain(|(slot, digest, key), _| {
            available(key)
                && plugins.window().list().iter().any(|p| {
                    p.enabled
                        && !p.runtime_auto_paused
                        && p.installed.as_ref().is_some_and(|i| {
                            i.installation_id == slot.installation && i.digest == *digest
                        })
                })
        });
        let installed = |id: &LayoutId| {
            plugins.window().list().iter().find(|p| {
                p.installed
                    .as_ref()
                    .is_some_and(|i| i.installation_id == id.installation)
            })
        };
        let keep = |slot: &LayoutId, tool: &LayoutId| {
            installed(slot).is_some()
                && installed(tool)
                    .and_then(|p| p.manifest.as_ref())
                    .is_some_and(|m| m.component_slots.iter().any(|s| s.id == tool.node))
        };
        choices
            .hidden_static
            .retain(|(slot, tool)| keep(slot, tool));
        choices.order.retain(|slot, tools| {
            tools.retain(|tool| keep(slot, tool));
            !tools.is_empty()
        });
    }
}

struct Candidate {
    layout: LayoutId,
    key: ComponentKey,
    title: String,
    bundle: Arc<ValidatedWorkbenchBundle>,
    dynamic: bool,
}

fn view(ctx: &LayoutNodeCtx<'_>, cx: &App) -> Option<ComponentView> {
    let mount = ctx.rctx.pages.mount.as_ref()?;
    ctx.model
        .read(cx)
        .plugins()
        .window()
        .component_view(mount.generation, mount.component.as_ref()?)
}

fn duration(ms: u64) -> String {
    let total = ms / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        total / 60 % 60,
        total % 60
    )
}
pub(super) fn value(ctx: &LayoutNodeCtx<'_>, id: &str, field: &str, cx: &App) -> AnyElement {
    let text = match view(ctx, cx).and_then(|v| v.values.get(field).copied()) {
        Some(ComponentValue::DurationMs(v)) => duration(v.0),
        _ => "—".into(),
    };
    let t = ctx.rctx.tokens;
    div()
        .id(ctx.rctx.element_id("timer", id))
        .text_size(t.text_sm)
        .text_color(t.text)
        .role(Role::Timer)
        .aria_label(ctx.rctx.plugin_id.clone())
        .aria_value(text.clone())
        .child(text)
        .into_any_element()
}

pub(super) fn switch(
    ctx: &LayoutNodeCtx<'_>,
    id: &str,
    field: &str,
    target: &str,
    label: &TextSpec,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let state = view(ctx, cx);
    render_flow_button(
        ctx,
        &FlowButtonSpec {
            source: None,
            subtitle: None,
            badge: None,
            show_progress: false,
            node_id: id,
            toggled: state.as_ref().and_then(|v| match v.values.get(field) {
                Some(ComponentValue::Bool(value)) => Some(*value),
                _ => None,
            }),
            action: iris_api::ViewAction::InvokeComponentCommand,
            target: Some(target),
            label: Some(label),
            image: None,
            shape: None,
            fill: None,
            foreground: None,
            icon: None,
        },
        cx,
    )
}

const PICKER_WIDTH: f32 = 72.;
const TOOL_GAP: f32 = 6.;
// Leave room for the timer, reset and switch in three columns at a 960 px
// window. Long titles are elided and controls can wrap inside their column.
const COMPACT_TOOL_WIDTH: f32 = 274.;

fn inline_count(width: f32, available: usize) -> usize {
    (((width - PICKER_WIDTH) / (COMPACT_TOOL_WIDTH + TOOL_GAP)).floor() as usize)
        .max(1)
        .min(available)
}

#[derive(Clone, PartialEq, Eq)]
struct ToolList {
    session: u64,
    window: u64,
    instance: iris_api::v2::Id,
    slot: LayoutId,
    owner_digest: [u8; 32],
    accept: String,
    keys: Vec<ComponentKey>,
}

impl ToolList {
    fn live(&self, shell: &WindowShell) -> bool {
        if shell.has_blocking_overlay()
            || self.window != shell.window_id
            || self.session != shell.workbench_ui.tools.picker_session
            || shell.app.active_custom_workbench().is_none_or(|wb| {
                wb.workbench_instance_id != self.instance
                    || wb.installation_id != self.slot.installation
                    || wb.content_digest != self.owner_digest
            })
            || !shell
                .workbench_ui
                .tools
                .picker
                .as_ref()
                .is_some_and(|(slot, origin)| slot == &self.slot && origin.upgrade().is_some())
        {
            return false;
        }
        let candidates = candidates(shell, &self.slot, &self.accept);
        candidates.iter().map(|c| &c.key).eq(&self.keys)
    }

    fn reordered(&self, from: &ComponentKey, to: &ComponentKey) -> Option<Vec<LayoutId>> {
        let source = self.keys.iter().position(|k| k == from)?;
        let dest = self.keys.iter().position(|k| k == to)?;
        if source == dest {
            return None;
        }
        let mut order = self.keys.iter().map(LayoutId::from).collect::<Vec<_>>();
        let moved = order.remove(source);
        order.insert(dest, moved);
        Some(order)
    }
}

#[derive(Clone)]
struct ToolDrag {
    list: Rc<ToolList>,
    key: ComponentKey,
    title: String,
}

impl gpui::Render for ToolDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ThemeTokens::of(cx);
        div()
            .bg(t.panel)
            .text_color(t.text)
            .text_size(t.text_sm)
            .p(px(6.))
            .max_w(px(220.))
            .child(ellipsis_text_lines(self.title.clone(), 1))
    }
}

fn tool_hint(loc: UiLocale, view: &ComponentView, hidden: bool) -> Option<(&'static str, bool)> {
    use ComponentStatus as Status;
    if view.preset {
        return Some((
            loc.pick("由当前预设决定", "Controlled by this preset"),
            false,
        ));
    }
    let mut switches = view.values.values().filter_map(|v| match v {
        ComponentValue::Bool(on) => Some(*on),
        _ => None,
    });
    let requested = switches.next().filter(|_| switches.next().is_none());
    match view.status {
        Status::Loading => Some((loc.pick("正在打开", "Opening…"), false)),
        Status::Pending => Some((loc.pick("正在处理", "Working…"), false)),
        Status::Unknown => Some((
            loc.pick("结果未知，请先核对", "Check the result before trying again"),
            true,
        )),
        Status::Unavailable => Some((
            loc.pick("没打开，再试一次", "Couldn’t open. Try again."),
            true,
        )),
        Status::Confirmed(ComponentOutcome::Rejected {
            reason: ComponentRejection::Preset,
        }) => Some((
            loc.pick("由当前预设决定", "Controlled by this preset"),
            false,
        )),
        Status::Confirmed(ComponentOutcome::Rejected {
            reason: ComponentRejection::Unavailable,
        }) => Some((loc.pick("现在用不了", "Unavailable right now"), true)),
        Status::Cancelled
        | Status::Confirmed(ComponentOutcome::Rejected { .. } | ComponentOutcome::Failed { .. }) => {
            Some((
                loc.pick("没完成，请再试一次", "Couldn’t complete. Try again."),
                true,
            ))
        }
        _ if requested == Some(true) && !view.overlay_accepted => {
            Some((loc.pick("画面叠加没打开", "Overlay didn’t open"), true))
        }
        _ if requested == Some(false) && view.overlay_accepted => {
            Some((loc.pick("画面叠加还没关闭", "Overlay is still on"), true))
        }
        _ if hidden && view.overlay_accepted => {
            Some((loc.pick("回到画面后显示", "Visible in the player"), false))
        }
        _ if view.persistent => Some((
            loc.pick("离开后继续运行", "Keeps running after you leave"),
            false,
        )),
        _ => None,
    }
}

fn picker(
    ctx: &LayoutNodeCtx<'_>,
    list: Rc<ToolList>,
    all: &[Candidate],
    views: &BTreeMap<ComponentKey, (u64, ComponentView)>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let shell = ctx.model.read(cx);
    let loc = shell.ui_locale();
    let t = ctx.rctx.tokens;
    let choices = &shell.workbench_ui.tools;
    let viewport = window.viewport_size();
    let session = list.session;
    let mut panel = vstack(6.)
        .id(ctx.rctx.element_id("picker", &list.slot.node))
        .w(px(
            (276. * t.ui_scale).min((f32::from(viewport.width) - 12.).max(0.))
        ))
        .max_h(px(
            (300. * t.ui_scale).min((f32::from(viewport.height) - 12.).max(0.))
        ))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(model_listener(ctx.model, move |shell, _, _, cx| {
            let choices = &mut shell.workbench_ui.tools;
            if choices.picker_session == session && choices.picker.is_some() {
                choices.close_picker();
                shell.notify_ui(cx);
            }
        }))
        .flex_none()
        .overflow_y_scroll()
        .p(px(10.))
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong);
    for item in all {
        let key = &item.key;
        let current = views.get(key);
        let consent = (list.slot.clone(), list.owner_digest, key.clone());
        let failed = choices.dynamic.get(&consent) == Some(&Activation::Failed);
        let on = item.enabled(choices, &list.slot, list.owner_digest);
        let unavailable = current.is_some_and(|(_, v)| v.status == ComponentStatus::Unavailable);
        let checked = on && !unavailable;
        let preset = current.is_some_and(|(_, view)| view.preset);
        let hint = if failed {
            Some((
                loc.pick("没打开，再试一次", "Couldn’t open. Try again."),
                true,
            ))
        } else if let Some((_, v)) = current {
            tool_hint(loc, v, shell.active().is_hidden_for_workbench())
        } else if on && item.dynamic {
            Some((loc.pick("正在打开", "Opening…"), false))
        } else {
            None
        };
        let source = format!("{} · {} · {}", item.title, key.plugin, key.contribution);
        let title = if all
            .iter()
            .any(|other| other.key != *key && other.title == item.title)
        {
            source.clone()
        } else {
            item.title.clone()
        };
        let drag = ToolDrag {
            list: list.clone(),
            key: key.clone(),
            title: title.clone(),
        };
        let row_id = format!(
            "{}:{}:{}:{}",
            list.slot.node, key.plugin, key.installation, key.contribution
        );
        let target = key.clone();
        let dest = list.clone();
        let generation = current.map(|(g, _)| *g);
        let dynamic = item.dynamic;
        let origin = list.clone();
        let layout = item.layout.clone();
        let apply = move |shell: &mut WindowShell, next: bool, cx: &mut Context<WindowShell>| {
            if preset || next == checked || !origin.live(shell) {
                return;
            }
            if let Some(generation) = generation
                && shell
                    .plugins()
                    .window()
                    .component_view(generation, &consent.2)
                    .is_none_or(|v| {
                        v.preset || (v.status == ComponentStatus::Unavailable) != unavailable
                    })
            {
                return;
            }
            let choices = &mut shell.workbench_ui.tools;
            if dynamic {
                let selected = choices.dynamic.get(&consent) == Some(&Activation::Selected);
                if selected != on {
                    return;
                }
                if next {
                    choices
                        .dynamic
                        .insert(consent.clone(), Activation::Selected);
                } else {
                    choices.dynamic.remove(&consent);
                }
                if let Some(generation) = generation {
                    shell.app.plugins_mut().unmount_component(generation);
                }
            } else {
                let pair = (origin.slot.clone(), layout.clone());
                if choices.hidden_static.contains(&pair) == on {
                    return;
                }
                if next {
                    choices.hidden_static.remove(&pair);
                } else {
                    choices.hidden_static.insert(pair);
                }
            }
            shell.notify_ui(cx);
        };
        let click = apply.clone();
        let accessible = apply.clone();
        let weak = ctx.model.downgrade();
        let control = toggle(
            ctx.rctx.element_id("tool-toggle", &row_id),
            checked,
            t,
            None,
            model_listener(ctx.model, move |shell, &next, _, cx| click(shell, next, cx)),
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let control = control.relative().child(shell.workbench_ui.probes.button(
            &key.plugin,
            key.contribution.clone(),
            "toggle_component",
            true,
            false,
        ));
        let keyboard = list.clone();
        let from = key.clone();
        let row = hstack(10.)
            .id(ctx.rctx.element_id("tool", &row_id))
            .w_full()
            .min_w_0()
            .flex_none()
            .py(px(4.))
            .focusable()
            .tab_stop(true)
            .role(if preset { Role::Group } else { Role::Switch })
            .aria_label(source.clone())
            .when(!preset, |row| {
                row.aria_toggled(checked.into()).on_a11y_action(
                    AccessibleAction::Click,
                    move |_, _, cx| {
                        let _ = weak.update(cx, |shell, cx| accessible(shell, !checked, cx));
                    },
                )
            })
            .focus_visible(|s| s.border_1().border_color(t.accent))
            .on_key_down(model_listener(
                ctx.model,
                move |shell, event: &gpui::KeyDownEvent, _, cx| {
                    if event.is_held {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "enter" | "space" => apply(shell, !checked, cx),
                        "up" | "down" if keyboard.live(shell) => {
                            let Some(i) = keyboard.keys.iter().position(|k| *k == from) else {
                                return;
                            };
                            let dest = if event.keystroke.key == "up" {
                                i.saturating_sub(1)
                            } else {
                                i + 1
                            };
                            if let Some(to) = keyboard.keys.get(dest)
                                && let Some(order) = keyboard.reordered(&from, to)
                            {
                                shell
                                    .workbench_ui
                                    .tools
                                    .order
                                    .insert(keyboard.slot.clone(), order);
                                shell.notify_ui(cx);
                            }
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                },
            ))
            .drag_over::<ToolDrag>(move |s, _, _, _| s.bg(t.hover))
            .on_drop(model_listener(
                ctx.model,
                move |shell, drag: &ToolDrag, _, cx| {
                    cx.stop_propagation();
                    if drag.list == dest
                        && dest.live(shell)
                        && let Some(order) = dest.reordered(&drag.key, &target)
                    {
                        shell
                            .workbench_ui
                            .tools
                            .order
                            .insert(dest.slot.clone(), order);
                        shell.notify_ui(cx);
                    }
                },
            ))
            .child(
                vstack(2.)
                    .id("drag-tool")
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .tooltip(tip_in(t, source, None))
                    .on_drag(drag, |data, _, _, cx| cx.new(|_| data.clone()))
                    .child(ellipsis_text_lines(title, 1))
                    .when_some(hint, |row, (text, error)| {
                        row.child(text_label(
                            text,
                            t.text_xs,
                            if error { t.danger } else { t.text_muted },
                        ))
                    }),
            )
            .children((!preset).then_some(control));
        panel = panel.child(row);
    }
    panel.into_any_element()
}

impl Candidate {
    fn enabled(&self, choices: &ToolChoices, slot: &LayoutId, digest: [u8; 32]) -> bool {
        if self.dynamic {
            choices
                .dynamic
                .get(&(slot.clone(), digest, self.key.clone()))
                == Some(&Activation::Selected)
        } else {
            !choices
                .hidden_static
                .contains(&(slot.clone(), self.layout.clone()))
        }
    }
}

fn mount_slot(
    ctx: &LayoutNodeCtx<'_>,
    id: &str,
    item: &Candidate,
    root: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> Option<(WorkbenchRenderCtx, u64)> {
    let key = &item.key;
    let mut rctx = ctx.rctx.enter_slot(
        id,
        key.plugin.clone(),
        &key.contribution,
        crate::assets::format_digest_hex(&key.digest),
        item.bundle.clone(),
    )?;
    let scope = rctx.slot_scope.as_mut()?;
    scope.push_str(&format!(
        "/{}/{}/mount{}",
        key.installation, rctx.digest_hex, ctx.path
    ));
    let key = rctx.element_id("history", "pages");
    let state = window.use_keyed_state(key, cx, |_, cx| {
        let generation = cx.entity_id().as_u64();
        let weak = ctx.model.downgrade();
        cx.on_release(move |_, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.app.plugins_mut().unmount_component(generation);
                if let Some(wb) = shell.app.active_custom_workbench_mut()
                    && cancel_unmounted_range(&mut wb.range, generation)
                {
                    shell.notify_ui(cx);
                }
            });
        })
        .detach();
        Rc::new(RefCell::new(WorkbenchPages::from_view(root)))
    });
    let generation = state.entity_id().as_u64();
    rctx.pages.mount = Some(Rc::new(super::super::SlotMount {
        component: item.dynamic.then(|| item.key.clone()),
        generation,
        pages: Rc::downgrade(state.read(cx)),
        host_path: ctx.path.to_owned(),
    }));
    Some((rctx, generation))
}

fn candidates(shell: &WindowShell, slot: &LayoutId, accept: &str) -> Vec<Candidate> {
    let mut all = Vec::new();
    for (pid, spec, bundle) in shell.plugins().window().component_slots(Some(accept)) {
        if !shell.plugin_control_visible(pid) {
            continue;
        }
        let Some((owner, digest)) = shell.plugins().plugin_identity(pid) else {
            continue;
        };
        let key = ComponentKey {
            plugin: pid.into(),
            installation: owner.into(),
            digest,
            contribution: spec.id.clone(),
        };
        let dynamic = bundle
            .component_scopes
            .get(&spec.id)
            .is_some_and(|s| s.component.dynamic());
        let title = spec
            .title
            .clone()
            .unwrap_or_else(|| shell.plugins().display_name(pid));
        all.push(Candidate {
            layout: LayoutId::from(&key),
            key,
            title,
            bundle,
            dynamic,
        });
    }
    let order = shell.workbench_ui.tools.order.get(slot);
    all.sort_by(|a, b| {
        let position = |item: &Candidate| {
            order
                .and_then(|o| o.iter().position(|id| *id == item.layout))
                .unwrap_or(usize::MAX)
        };
        (position(a), &a.key).cmp(&(position(b), &b.key))
    });
    all
}

pub(super) fn render_slot(
    ctx: &LayoutNodeCtx<'_>,
    id: &str,
    accept: &str,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    if ctx.rctx.in_slot() {
        return div().into_any_element();
    }
    let shell = ctx.model.read(cx);
    let Some(wb) = shell.app.active_custom_workbench() else {
        return div().into_any_element();
    };
    let workbench = (wb.installation_id.clone(), wb.content_digest);
    let loc = shell.ui_locale();
    let slot = LayoutId {
        installation: workbench.0.clone(),
        node: format!("{}/{id}", ctx.path),
    };
    let t = ctx.rctx.tokens;
    let all = candidates(shell, &slot, accept);
    if all.is_empty() {
        return div().into_any_element();
    }
    let instance = wb.workbench_instance_id;
    let window_id = shell.window_id;
    let focus = window
        .use_keyed_state(ctx.rctx.element_id("tools-focus", id), cx, |_, cx| {
            cx.focus_handle()
        })
        .read(cx)
        .clone();
    let choices = &ctx.model.read(cx).workbench_ui.tools;
    let session = choices.picker_session;
    let open = !ctx.model.read(cx).has_blocking_overlay()
        && choices
            .picker
            .as_ref()
            .is_some_and(|(s, origin)| s == &slot && origin.upgrade().as_ref() == Some(&focus));
    let label = loc.pick("工具", "Tools");
    let origin = focus.clone();
    let toggle = slot.clone();
    let pages = ctx.rctx.pages.clone();
    let tools = host_button(
        ctx.model,
        t,
        ctx.rctx.element_id("tools", id),
        label,
        true,
        move |shell, window, cx| {
            if shell.has_blocking_overlay()
                || shell
                    .app
                    .active_custom_workbench()
                    .and_then(|wb| pages.read(wb, |_| ()))
                    .is_none()
            {
                return;
            }
            if open {
                shell.dismiss_tool_picker(window, cx);
            } else {
                let choices = &mut shell.workbench_ui.tools;
                choices.picker_session = choices.picker_session.wrapping_add(1);
                choices.picker = Some((toggle.clone(), origin.downgrade()));
                origin.focus(window, cx);
                shell.notify_ui(cx);
            }
        },
    )
    .track_focus(&focus)
    .aria_expanded(open)
    .when(open, |d| d.bg(t.selected))
    .flex_none();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let tools = tools
        .relative()
        .child(ctx.model.read(cx).workbench_ui.probes.button(
            "",
            id.to_owned(),
            if open { "close_picker" } else { "tools" },
            true,
            false,
        ));
    let visible = all
        .iter()
        .filter(|item| item.enabled(choices, &slot, workbench.1))
        .collect::<Vec<_>>();
    let count = inline_count(ctx.allocated_w, visible.len());
    let width = ((ctx.allocated_w - PICKER_WIDTH) / count.max(1) as f32 - TOOL_GAP)
        .max(128.)
        .min(ctx.allocated_w);
    let mut views = BTreeMap::new();
    let mut row = hstack(TOOL_GAP)
        .id(ctx.rctx.element_id("tool-strip", id))
        .min_w_0()
        .max_w(px((ctx.allocated_w - PICKER_WIDTH).max(0.)))
        .overflow_x_scroll();
    for item in visible {
        let key = &item.key;
        let Some(doc) = item.bundle.component_slot_views.get(&key.contribution) else {
            continue;
        };
        let Some((rctx, generation)) = mount_slot(ctx, id, item, &doc.root, window, cx) else {
            continue;
        };
        let provider_id = rctx.element_id("provider", id);
        let mut frame = div()
            .id(provider_id)
            .flex_none()
            .min_w(px(0.))
            .max_w(px(width))
            .overflow_hidden()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if item.dynamic {
            let page = rctx.pages.clone();
            let current = ctx
                .model
                .read(cx)
                .plugins()
                .window()
                .component_view(generation, key);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            if let Some(view) = current.as_ref() {
                let probes = ctx.model.read(cx).workbench_ui.probes.components.clone();
                let pair = (key.plugin.clone(), view.clone());
                frame = frame.relative().child(
                    gpui::canvas(
                        move |rect, window, _| {
                            if !rect.intersect(&window.content_mask().bounds).is_empty() {
                                probes.borrow_mut().push(pair);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                );
            }
            if let Some(current) = current {
                let unavailable = current.status == ComponentStatus::Unavailable;
                if !open
                    && let Some((status, error)) = tool_hint(
                        loc,
                        &current,
                        ctx.model.read(cx).active().is_hidden_for_workbench(),
                    )
                {
                    frame = frame.child(
                        ellipsis_text_lines(status, 1)
                            .max_w(px(width))
                            .text_size(t.text_xs)
                            .text_color(if error { t.danger } else { t.text_muted }),
                    );
                }
                views.insert(key.clone(), (generation, current));
                if unavailable {
                    row = row.child(frame);
                    continue;
                }
            } else {
                let consent = (slot.clone(), workbench.1, key.clone());
                let weak = ctx.model.downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        if shell
                            .app
                            .active_custom_workbench()
                            .and_then(|wb| page.read(wb, |_| ()))
                            .is_none()
                            || shell.workbench_ui.tools.dynamic.get(&consent)
                                != Some(&Activation::Selected)
                            || shell
                                .plugins()
                                .window()
                                .component_view(generation, &consent.2)
                                .is_some()
                        {
                            return;
                        }
                        if let Err(code) =
                            shell.app.mount_component(instance, generation, &consent.2)
                        {
                            shell
                                .workbench_ui
                                .tools
                                .dynamic
                                .insert(consent, Activation::Failed);
                            shell.show_error_toast(
                                iris_app::error_code_label(shell.ui_locale(), code).to_owned(),
                                cx,
                            );
                        }
                        shell.notify_ui(cx);
                    });
                });
                row = row.child(frame.child(loc.pick("正在打开", "Opening…")));
                continue;
            }
        }
        let child = render_view_node(
            &LayoutNodeCtx::root(ctx.model, &rctx, width, ctx.allocated_h),
            &doc.root,
            window,
            cx,
        );
        row = row.child(frame.child(child));
    }
    let mut area = vstack(4.)
        .id(ctx.rctx.element_id("slot", id))
        .max_w(px(ctx.allocated_w))
        .items_end()
        .text_color(t.text)
        .text_size(t.text_sm);
    if open {
        let list = Rc::new(ToolList {
            session,
            window: window_id,
            instance,
            slot,
            owner_digest: workbench.1,
            accept: accept.to_owned(),
            keys: all.iter().map(|c| c.key.clone()).collect(),
        });
        area = area.child(gpui::deferred(
            gpui::anchored()
                .anchor(gpui::Anchor::BottomRight)
                .offset(gpui::point(px(0.), px(-6.)))
                .snap_to_window()
                .child(picker(ctx, list, &all, &views, window, cx)),
        ));
    }
    area.child(
        hstack(TOOL_GAP)
            .max_w_full()
            .justify_end()
            .child(row)
            .child(tools),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_survives_an_update_but_consent_does_not() {
        let slot = LayoutId {
            installation: "cinema".into(),
            node: "top/tools".into(),
        };
        let mut key = ComponentKey {
            plugin: "clock".into(),
            installation: "first".into(),
            digest: [1; 32],
            contribution: "timer".into(),
        };
        let mut choices = ToolChoices::default();
        let consent = |key: &ComponentKey| (slot.clone(), [2; 32], key.clone());
        choices.dynamic.insert(consent(&key), Activation::Selected);
        choices
            .order
            .insert(slot.clone(), vec![LayoutId::from(&key)]);
        key.digest = [3; 32];
        assert!(!choices.dynamic.contains_key(&consent(&key)));
        assert_eq!(choices.order[&slot], [LayoutId::from(&key)]);
        key.installation = "reinstalled".into();
        assert_ne!(choices.order[&slot], [LayoutId::from(&key)]);
    }

    #[test]
    fn drop_moves_only_the_exact_contribution_in_both_directions() {
        let keys = ["one", "two", "three"].map(|id| ComponentKey {
            plugin: "addon".into(),
            installation: "instance".into(),
            digest: [8; 32],
            contribution: id.into(),
        });
        let list = ToolList {
            session: 1,
            window: 1,
            instance: iris_api::v2::Id(3),
            slot: LayoutId {
                installation: "host".into(),
                node: "slot".into(),
            },
            owner_digest: [1; 32],
            accept: "tools".into(),
            keys: keys.to_vec(),
        };
        let expected = |indices: [usize; 3]| indices.map(|i| LayoutId::from(&keys[i]));
        assert_eq!(
            list.reordered(&keys[0], &keys[2]).unwrap(),
            expected([1, 2, 0])
        );
        assert_eq!(
            list.reordered(&keys[2], &keys[0]).unwrap(),
            expected([2, 0, 1])
        );
        let replaced = ComponentKey {
            digest: [9; 32],
            ..keys[0].clone()
        };
        assert!(list.reordered(&replaced, &keys[1]).is_none());
        assert!(list.reordered(&keys[0], &keys[0]).is_none());
    }

    #[test]
    fn hints_avoid_redundant_success_and_keep_uncertain_results_explicit() {
        let mut view = ComponentView {
            status: ComponentStatus::Confirmed(ComponentOutcome::Applied),
            revision: 2,
            values: Default::default(),
            overlay_accepted: false,
            preset: false,
            persistent: false,
        };
        assert_eq!(tool_hint(UiLocale::En, &view, false), None);
        view.overlay_accepted = true;
        assert_eq!(
            tool_hint(UiLocale::ZhHans, &view, true),
            Some(("回到画面后显示", false))
        );
        view.values
            .insert("overlay".into(), ComponentValue::Bool(false));
        assert!(tool_hint(UiLocale::En, &view, true).unwrap().1);
        view.values
            .insert("overlay".into(), ComponentValue::Bool(true));
        assert_eq!(tool_hint(UiLocale::En, &view, false), None);
        view.overlay_accepted = false;
        assert!(tool_hint(UiLocale::En, &view, false).unwrap().1);
        view.status = ComponentStatus::Unknown;
        assert!(tool_hint(UiLocale::En, &view, true).unwrap().1);
        view.preset = true;
        assert_eq!(
            tool_hint(UiLocale::ZhHans, &view, true),
            Some(("由当前预设决定", false))
        );
    }

    #[test]
    fn time_does_not_wrap_and_inline_width_accounts_for_the_picker() {
        assert_eq!(duration(25 * 3600 * 1000 + 1234), "25:00:01");
        // Skyline reserves eight pixels at either edge.
        assert_eq!(inline_count(564. - 16., 6), 1);
        assert_eq!(inline_count(911., 6), 2);
        assert_eq!(inline_count(912., 6), 3);
        assert_eq!(inline_count(960. - 16., 6), 3);
        assert_eq!(inline_count(1180. - 16., 6), 3);
        assert_eq!(inline_count(1180. - 16., 2), 2);
        assert_eq!(inline_count(270., 6), 1);
        assert_eq!(inline_count(270., 0), 0);
    }
}
