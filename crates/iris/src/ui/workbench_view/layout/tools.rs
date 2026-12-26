//! Window-local presentation choices. Discovery and the picker use package data only.
use super::super::resolve_localized_text;
use super::*;
use crate::ui::kit::ellipsis_text_lines;
use gpui::MouseButton;
use iris_api::TextSpec;
use iris_api::v2::{ComponentOutcome, ComponentRejection, ComponentValue};
use iris_plugin_host::{ComponentKey, ComponentStatus, ComponentView, ValidatedWorkbenchBundle};
use std::collections::{BTreeMap, BTreeSet};

// Placement follows an installation across reviewed updates. Execution
// consent below deliberately binds both packages' actual bytes instead.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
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

#[derive(Default)]
pub(in crate::ui::workbench_view) struct ToolChoices {
    selected: BTreeSet<(String, [u8; 32], ComponentKey)>,
    hidden: BTreeSet<(LayoutId, LayoutId)>,
    first: BTreeMap<LayoutId, LayoutId>,
    picker: Option<(LayoutId, gpui::WeakFocusHandle)>,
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
        choices.selected.retain(|(owner, digest, key)| {
            available(key)
                && plugins.window().list().iter().any(|p| {
                    p.enabled
                        && !p.runtime_auto_paused
                        && p.installed
                            .as_ref()
                            .is_some_and(|i| i.installation_id == *owner && i.digest == *digest)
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
        choices.hidden.retain(|(slot, tool)| keep(slot, tool));
        choices.first.retain(|slot, tool| keep(slot, tool));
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
    let mount = ctx.rctx.mount.as_ref()?;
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
    let shell = ctx.model.read(cx);
    let loc = shell.ui_locale();
    let base = resolve_localized_text(shell, ctx.rctx, label, None, None);
    let state = view(ctx, cx);
    let status = match state
        .as_ref()
        .and_then(|v| v.values.get(field).map(|val| (v, val)))
    {
        Some((v, _)) if v.preset => loc.pick("由预设控制", "Preset"),
        Some((v, ComponentValue::Bool(true))) if !v.overlay_accepted => {
            loc.pick("未接纳", "Not accepted")
        }
        Some((_, ComponentValue::Bool(true))) if shell.active().is_hidden_for_workbench() => {
            loc.pick("已启用，视口不可见", "On · viewport hidden")
        }
        Some((_, ComponentValue::Bool(true))) => loc.pick("已启用", "On"),
        Some((v, ComponentValue::Bool(false))) if v.overlay_accepted => {
            loc.pick("尚未清除", "Not cleared")
        }
        Some((_, ComponentValue::Bool(false))) => loc.pick("关闭", "Off"),
        _ => "—",
    };
    let label = TextSpec {
        value: Some(format!("{base} · {status}")),
        ..Default::default()
    };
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
            label: Some(&label),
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

fn tool_button(
    ctx: &LayoutNodeCtx<'_>,
    id: SharedString,
    label: impl Into<SharedString>,
    source: (&str, &str, &'static str),
    picker: Option<(bool, &gpui::FocusHandle)>,
    cx: &App,
    action: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + Clone + 'static,
) -> AnyElement {
    let label = label.into();
    let button = host_button(ctx.model, ctx.rctx.tokens, id, label.clone(), true, action);
    let button = if let Some((expanded, focus)) = picker {
        button.track_focus(focus).aria_expanded(expanded)
    } else {
        button.aria_label(format!("{label} · {} · {}", source.0, source.1))
    };
    #[cfg(not(any(debug_assertions, feature = "devtools")))]
    {
        let _ = cx;
        button.into_any_element()
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    {
        let probes = ctx.model.read(cx).workbench_ui.probes.buttons.clone();
        let plugin_id = source.0.to_owned();
        let node_id = source.1.to_owned();
        let intent = source.2;
        div()
            .min_w(px(0.))
            .max_w_full()
            .relative()
            .child(button)
            .child(
                gpui::canvas(
                    move |rect, window, _| {
                        let bounds = rect.intersect(&window.content_mask().bounds);
                        if !bounds.is_empty() {
                            probes
                                .borrow_mut()
                                .push(super::super::WorkbenchButtonProbe {
                                    plugin_id,
                                    node_id,
                                    action: intent,
                                    in_slot: true,
                                    disabled: false,
                                    bounds,
                                });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .into_any_element()
    }
}
fn picker(ctx: &LayoutNodeCtx<'_>, slot: &LayoutId, all: &[Candidate], cx: &App) -> AnyElement {
    let shell = ctx.model.read(cx);
    let loc = shell.ui_locale();
    // Use the space below the tools before scrolling the header. Each cell
    // holds an elided provider label and two independently focusable actions.
    let gap = 4.;
    let cell_w = if ctx.allocated_w >= 2. * 420. + gap {
        (ctx.allocated_w - gap) / 2.
    } else {
        ctx.allocated_w
    };
    let mut list = div()
        .id(ctx.rctx.element_id("picker", &slot.node))
        .w(px(ctx.allocated_w))
        .max_w_full()
        .max_h(px(ctx.allocated_h.clamp(64., 216.)))
        .overflow_y_scroll()
        .flex()
        .flex_wrap()
        .gap(px(gap));
    for item in all {
        let key = item.key.clone();
        let identity = (slot.clone(), item.layout.clone());
        let hidden = shell.workbench_ui.tools.hidden.contains(&identity);
        let label = if hidden {
            loc.pick("恢复", "Restore")
        } else {
            loc.pick("隐藏", "Hide")
        };
        let pin = identity.clone();
        let action = ctx.rctx.element_id(
            "first",
            &format!("{}:{}:{}", slot.node, key.plugin, key.contribution),
        );
        let toggle = ctx.rctx.element_id(
            "hide",
            &format!("{}:{}:{}", slot.node, key.plugin, key.contribution),
        );
        let row = div()
            .w(px(cell_w))
            .max_w_full()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap(px(gap))
            .child(
                ellipsis_text_lines(format!("{} · {}", key.plugin, item.title), 1)
                    .w(px((cell_w - 180.).clamp(96., 240.))),
            )
            .child(tool_button(
                ctx,
                action,
                loc.pick("优先显示", "Show first"),
                (&item.key.plugin, &item.key.contribution, "first_component"),
                None,
                cx,
                move |shell, window, cx| {
                    let choices = &mut shell.workbench_ui.tools;
                    choices.hidden.remove(&pin);
                    choices.first.insert(pin.0.clone(), pin.1.clone());
                    shell.dismiss_tool_picker(window, cx);
                },
            ))
            .child(tool_button(
                ctx,
                toggle,
                label,
                (
                    &item.key.plugin,
                    &item.key.contribution,
                    if hidden {
                        "restore_component"
                    } else {
                        "hide_component"
                    },
                ),
                None,
                cx,
                move |shell, _, cx| {
                    let choices = &mut shell.workbench_ui.tools;
                    if hidden {
                        choices.hidden.remove(&identity);
                    } else {
                        choices.hidden.insert(identity.clone());
                    }
                    shell.notify_ui(cx);
                },
            ));
        list = list.child(row);
    }
    list.into_any_element()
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
    if all.is_empty() {
        return div().into_any_element();
    }
    let focus = window
        .use_keyed_state(ctx.rctx.element_id("more-focus", id), cx, |_, cx| {
            cx.focus_handle()
        })
        .read(cx)
        .clone();
    let choices = &ctx.model.read(cx).workbench_ui.tools;
    let first = choices.first.get(&slot);
    all.sort_by(|a, b| (first != Some(&a.layout), &a.key).cmp(&(first != Some(&b.layout), &b.key)));
    let open = choices
        .picker
        .as_ref()
        .is_some_and(|(s, origin)| s == &slot && origin.upgrade().as_ref() == Some(&focus));
    let name = if open {
        loc.pick("收起", "Close")
    } else {
        loc.pick("更多", "More")
    };
    let toggle = slot.clone();
    let origin = focus.clone();
    let mut row = div()
        .id(ctx.rctx.element_id("slot", id))
        .max_w(px(ctx.allocated_w))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(TOOL_GAP))
        .text_size(t.text_sm)
        .text_color(t.text);
    let more = tool_button(
        ctx,
        ctx.rctx.element_id("more", id),
        name,
        (
            "",
            id,
            if open {
                "close_picker"
            } else {
                "more_components"
            },
        ),
        Some((open, &focus)),
        cx,
        move |shell, window, cx| {
            if open {
                shell.dismiss_tool_picker(window, cx);
            } else {
                shell.workbench_ui.tools.picker = Some((toggle.clone(), origin.downgrade()));
                origin.focus(window, cx);
                shell.notify_ui(cx);
            }
        },
    );
    let visible = all
        .iter()
        .filter(|c| !choices.hidden.contains(&(slot.clone(), c.layout.clone())))
        .collect::<Vec<_>>();
    let count = inline_count(ctx.allocated_w, visible.len());
    let width = ((ctx.allocated_w - PICKER_WIDTH) / count.max(1) as f32 - TOOL_GAP)
        .max(128.)
        .min(ctx.allocated_w);
    let selected = visible
        .into_iter()
        .take(count)
        .map(|item| {
            let consent = (workbench.0.clone(), workbench.1, item.key.clone());
            (item, choices.selected.contains(&consent), consent)
        })
        .collect::<Vec<_>>();
    for (item, approved, consent) in selected {
        let key = &item.key;
        let Some(doc) = item.bundle.component_slot_views.get(&key.contribution) else {
            continue;
        };
        let Some(mut rctx) = ctx.rctx.enter_slot(
            id,
            key.plugin.clone(),
            &key.contribution,
            crate::assets::format_digest_hex(&key.digest),
            item.bundle.clone(),
        ) else {
            continue;
        };
        let branch = format!("{}/{}/mount{}", key.installation, rctx.digest_hex, ctx.path);
        mount_history(ctx.model, &mut rctx, &branch, ctx.path, window, cx, || {
            WorkbenchPages::from_view(&doc.root)
        });
        let provider_id = rctx.element_id("provider", id);
        let Some(mount) = rctx.mount.as_mut() else {
            continue;
        };
        let generation = mount.generation;
        let mut frame = div()
            .id(provider_id)
            .min_w(px(0.))
            .max_w(px(width))
            .overflow_hidden()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if item.dynamic {
            mount.component = Some(key.clone());
            let page = rctx.page_target();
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
            let instance = rctx.workbench_instance_id;
            if current.is_none() && approved {
                let weak = ctx.model.downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        if shell
                            .app
                            .active_custom_workbench()
                            .and_then(|wb| page.read(wb, |_| ()))
                            .is_none()
                        {
                            return;
                        }
                        if let Err(code) =
                            shell.app.mount_component(instance, generation, &consent.2)
                        {
                            shell.workbench_ui.tools.selected.remove(&consent);
                            shell.show_error_toast(
                                iris_app::error_code_label(shell.ui_locale(), code).to_owned(),
                                cx,
                            );
                        }
                        shell.notify_ui(cx);
                    });
                });
                row = row.child(frame.child(loc.pick("接入中…", "Connecting…")));
                continue;
            }
            if current.is_none()
                || current
                    .as_ref()
                    .is_some_and(|v| v.status == ComponentStatus::Unavailable)
            {
                let label = format!("{} · {}", loc.pick("从现在启用", "Start now"), item.title);
                let scope = loc.pick(
                    "离开结束，独立功能可继续",
                    "Until exit · independent uses continue",
                );
                frame = frame.flex_col().child(
                    ellipsis_text_lines(format!("{} · {scope}", key.plugin), 1)
                        .max_w(px(width))
                        .text_size(t.text_xs)
                        .text_color(t.text_muted),
                );
                frame = frame.child(tool_button(
                    ctx,
                    rctx.element_id("enable", id),
                    label,
                    (&key.plugin, &key.contribution, "enable_component"),
                    None,
                    cx,
                    move |shell, _, cx| {
                        if shell.has_active_modal()
                            || shell
                                .app
                                .active_custom_workbench()
                                .and_then(|wb| page.read(wb, |_| ()))
                                .is_none()
                        {
                            return;
                        }
                        shell.app.plugins_mut().unmount_component(generation);
                        match shell.app.mount_component(instance, generation, &consent.2) {
                            Ok(()) => {
                                shell.workbench_ui.tools.selected.insert(consent.clone());
                            }
                            Err(code) => shell.show_error_toast(
                                iris_app::error_code_label(shell.ui_locale(), code).to_owned(),
                                cx,
                            ),
                        }
                        shell.notify_ui(cx);
                    },
                ));
                row = row.child(frame);
                continue;
            }
            let mode = if current.as_ref().is_some_and(|v| v.persistent) {
                loc.pick("本窗口持续使用", "Running in this window")
            } else {
                ""
            };
            let status = match current.map(|v| v.status) {
                Some(ComponentStatus::Loading) => loc.pick("加载中", "Loading"),
                Some(ComponentStatus::Pending) => loc.pick("处理中", "Pending"),
                Some(ComponentStatus::Unknown) => loc.pick("结果未知", "Unknown result"),
                Some(ComponentStatus::Cancelled) => loc.pick("已取消", "Cancelled"),
                Some(ComponentStatus::Confirmed(ComponentOutcome::Applied)) => {
                    loc.pick("已确认", "Confirmed")
                }
                Some(ComponentStatus::Confirmed(ComponentOutcome::Rejected { reason })) => {
                    match reason {
                        ComponentRejection::Conflict => {
                            loc.pick("状态已变，请重新选择", "State changed · choose again")
                        }
                        ComponentRejection::Preset => {
                            loc.pick("由预设控制", "Controlled by preset")
                        }
                        ComponentRejection::Unavailable => loc.pick("暂不可用", "Unavailable"),
                        ComponentRejection::Denied => loc.pick("已拒绝", "Denied"),
                    }
                }
                Some(ComponentStatus::Confirmed(ComponentOutcome::Failed { .. })) => {
                    loc.pick("操作失败", "Failed")
                }
                _ => "",
            };
            frame = frame.child(
                ellipsis_text_lines(
                    format!("{status} {mode} {} · {}", key.plugin, item.title),
                    1,
                )
                .max_w(px(width))
                .text_size(t.text_xs)
                .text_color(t.text_muted),
            );
        }
        let child = render_view_node(
            &LayoutNodeCtx::slot(ctx.model, &rctx, width, ctx.allocated_h),
            &doc.root,
            window,
            cx,
        );
        row = row.child(frame.child(child));
    }
    row = row.child(more);
    if open {
        row = row.child(picker(ctx, &slot, &all, cx));
    }
    row.into_any_element()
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
        let consent = |key: &ComponentKey| (slot.installation.clone(), [2; 32], key.clone());
        choices.selected.insert(consent(&key));
        choices.hidden.insert((slot.clone(), LayoutId::from(&key)));
        choices.first.insert(slot.clone(), LayoutId::from(&key));
        key.digest = [3; 32];
        assert!(!choices.selected.contains(&consent(&key)));
        assert!(
            choices
                .hidden
                .contains(&(slot.clone(), LayoutId::from(&key)))
        );
        assert!(choices.first.get(&slot) == Some(&LayoutId::from(&key)));
        key.installation = "reinstalled".into();
        assert!(
            !choices
                .hidden
                .contains(&(slot.clone(), LayoutId::from(&key)))
        );
        assert!(choices.first.get(&slot) != Some(&LayoutId::from(&key)));
    }

    #[test]
    fn time_does_not_wrap_and_only_full_tools_are_mounted() {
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
