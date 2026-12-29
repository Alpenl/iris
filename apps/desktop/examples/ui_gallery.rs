//! Isolated development preview. The devtools-only Cargo example mounts the
//! same button, command row, slider track and appearance as the desktop.
#[path = "ui_gallery/check.rs"]
mod check;
#[path = "../src/ui/kit/mod.rs"]
mod kit;
#[cfg(target_os = "macos")]
#[path = "../src/platform/macos_probe.rs"]
mod macos_probe;
#[path = "ui_gallery/model.rs"]
mod model;

use accesskit::ActionData;
use gpui::{
    AccessibleAction, Application, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton,
    Orientation, Pixels, QuitMode, Role, ScrollHandle, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, rgba, size,
};
use kit::{Appearance, Change, command_button};
use model::{Control, Key, LENGTH, STEP, Sample};
use std::{cell::Cell, rc::Rc};

const RESET: &[u8] = include_bytes!("../../../Resources/Icons/refresh.svg");
const SOUND: &[u8] = include_bytes!("../../../Resources/Icons/volume.svg");
const MUTED: &[u8] = include_bytes!("../../../Resources/Icons/volume-mute.svg");

struct Gallery {
    sample: Sample,
    root: FocusHandle,
    controls: Vec<(Control, FocusHandle)>,
    scroll: ScrollHandle,
    unnamed_submit: bool,
}

impl Gallery {
    fn new(a: Appearance, cx: &Context<Self>) -> Self {
        let controls = Control::all()
            .into_iter()
            .map(|id| (id, cx.focus_handle()))
            .collect();
        Self {
            sample: Sample::new(a),
            root: cx.focus_handle(),
            controls,
            scroll: ScrollHandle::new(),
            unnamed_submit: false,
        }
    }
    fn handle(&self, control: Control) -> &FocusHandle {
        &self
            .controls
            .iter()
            .find(|(id, _)| *id == control)
            .expect("registered gallery control")
            .1
    }
    fn focused(&self, window: &Window) -> Option<Control> {
        self.controls
            .iter()
            .find(|(_, f)| f.is_focused(window))
            .map(|(c, _)| *c)
    }

    fn focus(&self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.rows().position(|(id, _)| *id == control) {
            self.scroll.scroll_to_item(index);
        }
        window.focus(self.handle(control), cx);
        cx.notify();
    }

    fn rows(&self) -> impl Iterator<Item = &(Control, FocusHandle)> {
        self.controls.iter().filter(|(control, _)| {
            !matches!(control, Control::Reset | Control::Position | Control::Mute)
        })
    }

    fn action(
        &self,
        control: Control,
    ) -> impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + use<> {
        let origin = self.handle(control).downgrade();
        move |view, window, cx| {
            if origin.upgrade().as_ref() != Some(view.handle(control))
                || !view.sample.activate(control)
            {
                return;
            }
            if matches!(control, Control::Width | Control::Reset) {
                window.resize(size(
                    px(view.sample.width().into()),
                    window.viewport_size().height,
                ));
            }
            if control == Control::Reset {
                *view = Self::new(view.sample.appearance, cx);
                view.focus(Control::Setting(Change::Theme), window, cx);
            } else if let Some(active) = view.focused(window) {
                if !view.sample.state(active).enabled() {
                    view.focus(control, window, cx);
                } else if let Some(index) = view.rows().position(|(id, _)| *id == active) {
                    view.scroll.scroll_to_item(index);
                }
            }
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let name = stroke.key.as_str();
        let mods = stroke.modifiers;
        if mods == gpui::Modifiers::secondary_key(cx) && matches!(name, "-" | "=" | "0") {
            if !event.is_held {
                self.sample.appearance.scale(match name {
                    "-" => -1,
                    "=" => 1,
                    _ => 0,
                });
                cx.notify();
            }
        } else {
            if mods.platform || mods.control || mods.alt {
                return;
            }
            let active = self.focused(window).unwrap_or(Control::Reset);
            match self.sample.key(active, name, mods.shift) {
                Some(Key::Focus(control)) => self.focus(control, window, cx),
                Some(Key::Position(seconds)) => {
                    self.sample.set_seconds(seconds.into());
                    cx.notify();
                }
                Some(Key::Close) => window.remove_window(),
                None => return,
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn option(
        &self,
        control: Control,
        focus: &FocusHandle,
        width: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use Control::*;
        let a = self.sample.appearance;
        let state = self.sample.state(control);
        let toggle = if state.selected == Some(true) {
            a.label("开启", "On")
        } else {
            a.label("关闭", "Off")
        };
        let (name, hint) = match control {
            Setting(change) => (a.title(change), a.value(change).to_owned()),
            Width => (
                a.label("窗口宽度", "Window width"),
                format!("{width:.0} px"),
            ),
            Floating => (a.label("悬浮控制栏", "Floating controls"), toggle.into()),
            Account => (a.label("模拟账号", "Mock sign-in"), toggle.into()),
            Granted => (a.label("模拟授权", "Mock permission"), toggle.into()),
            Busy => (a.label("模拟忙碌", "Mock busy state"), toggle.into()),
            Submit => (
                a.label("提交样例", "Submit sample"),
                a.label("仅计数", "Count only").into(),
            ),
            _ => unreachable!("toolbar controls have separate slots"),
        };
        kit::row(
            a,
            kit::Row {
                id: control.id().into(),
                name: name.into(),
                hint: hint.into(),
                state,
            },
            focus,
            cx,
            self.action(control),
        )
        .when(self.unnamed_submit && control == Submit, |v| {
            v.aria_label("")
        })
        .when(control == Control::Width, |v| {
            v.border_t_1().border_color(rgb(a.colors().line))
        })
    }

    fn slider(&self, clock: String, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.sample.appearance;
        let focus = self.handle(Control::Position);
        let id = Control::Position.id();
        let measured = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let hit = measured.clone();
        let origin = focus.clone();
        let mut element = div()
            .on_children_prepainted(move |children, _, _| {
                if let Some(bounds) = children.first() {
                    measured.set(*bounds);
                }
            })
            .id(focus)
            .group(id)
            .accessibility_id(id)
            .track_focus(focus)
            .role(Role::Slider)
            .aria_label(a.label("样例时间轴", "Sample timeline"))
            .aria_description(clock)
            .aria_numeric_value(self.sample.seconds.into())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(LENGTH.into())
            .aria_numeric_value_step(STEP.into())
            .aria_orientation(Orientation::Horizontal)
            .flex_1()
            .min_w(px(64.))
            .h(px(18.))
            .flex()
            .items_center()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(0))
            .focus_visible(|v| v.border_color(rgb(a.colors().accent)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    let bounds = hit.get();
                    let width = f32::from(bounds.size.width);
                    if origin != *view.handle(Control::Position)
                        || !width.is_finite()
                        || width <= 0.
                    {
                        return;
                    }
                    let offset = f32::from(event.position.x - bounds.origin.x);
                    view.sample
                        .set_seconds(f64::from(offset / width) * f64::from(LENGTH));
                    view.focus(Control::Position, window, cx);
                }),
            )
            .child(kit::track(
                a,
                id,
                f32::from(self.sample.seconds) / f32::from(LENGTH),
                true,
            ));
        for action in [
            AccessibleAction::SetValue,
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
        ] {
            let weak = cx.weak_entity();
            let origin = focus.clone();
            element = element.on_a11y_action(action, move |data, _, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if origin != *view.handle(Control::Position) {
                        return;
                    }
                    let current = f64::from(view.sample.seconds);
                    let seconds = match (action, data) {
                        (AccessibleAction::SetValue, Some(ActionData::NumericValue(value))) => {
                            *value
                        }
                        (AccessibleAction::Increment, _) => current + f64::from(STEP),
                        (AccessibleAction::Decrement, _) => current - f64::from(STEP),
                        _ => return,
                    };
                    view.sample.set_seconds(seconds);
                    cx.notify();
                });
            });
        }
        element
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.sample.appearance;
        let m = a.metrics();
        let p = a.colors();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let bounds = kit::panel_bounds(width, height);
        let narrow = kit::compact(width, a);
        let reset = a.label("重置样例", "Reset demo");
        let reset = kit::icon(
            a,
            command_button(
                Control::Reset.id(),
                reset,
                self.handle(Control::Reset),
                cx,
                self.action(Control::Reset),
            ),
            RESET,
            if narrow {
                kit::Icon::Named(reset)
            } else {
                kit::Icon::Open(reset)
            },
        );
        let (mute, asset) = if self.sample.muted {
            (a.label("取消静音", "Unmute"), MUTED)
        } else {
            (a.label("静音", "Mute"), SOUND)
        };
        let mute = kit::icon(
            a,
            command_button(
                Control::Mute.id(),
                mute,
                self.handle(Control::Mute),
                cx,
                self.action(Control::Mute),
            ),
            asset,
            kit::Icon::Plain,
        );
        let count = self.sample.submissions;
        let status = if a.english() {
            format!("Submissions  {count}")
        } else {
            format!("已提交 {count} 次")
        };
        let time = self.sample.seconds;
        let clock = format!("{:02}:{:02} / 05:00", time / 60, time % 60);
        let dock = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .px(px(12.))
            .h(px(m.dock))
            .bg(rgb(p.panel))
            .when(self.sample.floating, |v| {
                v.mx(px(16.))
                    .mb(px(16.))
                    .rounded(px(m.dock / 2.))
                    .border_1()
                    .border_color(rgb(p.line))
            })
            .child(
                div()
                    .font_family(a.mono())
                    .text_size(px(m.small))
                    .child(clock.clone()),
            )
            .child(self.slider(clock, cx))
            .child(mute);

        div()
            .id(&self.root)
            .track_focus(&self.root)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(a.font())
            .text_size(px(m.text))
            .bg(rgb(p.window))
            .text_color(rgb(p.text))
            .on_key_down(cx.listener(Self::key))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .px(px(12.))
                    .py(px(4.))
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(rgb(p.line))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child("IRIS   /   UI Gallery"),
                    )
                    .when(!narrow, |v| {
                        v.child(
                            div()
                                .font_family(a.mono())
                                .text_size(px(m.small))
                                .text_color(rgb(p.muted))
                                .child(format!("{width:.0} × {height:.0}")),
                        )
                    })
                    .child(reset),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .pt(px(bounds.top.min(12.)))
                    .gap(px(8.))
                    .child(
                        div()
                            .w(px(bounds.width))
                            .truncate()
                            .text_size(px(m.small))
                            .text_color(rgb(p.muted))
                            .child(a.label(
                                "Tab 遍历控件   F6 切换区域   Esc 关闭",
                                "Tab moves focus    F6 changes regions    Esc closes",
                            )),
                    )
                    .child(
                        div()
                            .id("gallery-rows")
                            .role(Role::Group)
                            .aria_label(a.label("外观与操作样例", "Appearance and sample actions"))
                            .w(px(bounds.width))
                            .max_h(px(bounds.height))
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .bg(rgb(p.panel))
                            .border_1()
                            .border_color(rgb(p.line))
                            .children(
                                self.rows().map(|(control, handle)| {
                                    self.option(*control, handle, width, cx)
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("gallery-status")
                            .accessibility_id("gallery-status")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .w(px(bounds.width))
                            .pb(px(12.))
                            .text_color(rgb(p.muted))
                            .child(status),
                    ),
            )
            .child(dock)
    }
}

fn application() -> Result<Application, &'static str> {
    #[cfg(target_os = "macos")]
    let platform = Rc::new(gpui_platform_macos::MacPlatform::new(false));
    #[cfg(target_os = "windows")]
    let platform = Rc::new(
        gpui_platform_windows::WindowsPlatform::new(false)
            .map_err(|_| "could not start Windows graphics")?,
    );
    #[cfg(target_os = "linux")]
    let platform = {
        use std::env::var_os;
        if var_os("GPUI_HEADLESS").is_some()
            || ["WAYLAND_DISPLAY", "DISPLAY"]
                .iter()
                .all(|k| var_os(k).is_none_or(|v| v.is_empty()))
        {
            return Err("UI Gallery needs a Wayland or X11 display");
        }
        gpui_platform_linux::current_platform(false)
    };
    Ok(Application::with_platform(platform))
}

fn main() -> Result<(), &'static str> {
    const USAGE: &str = "usage: ui_gallery [--check | --check-a11y | --check-faults | --help]";
    let (check, require_tree) = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => (false, false),
        [v] if v == "--check" => (true, false),
        [v] if v == "--check-a11y" => (true, true),
        [v] if v == "--check-faults" => return check::faults::run(),
        [v] if v == "--help" || v == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => return Err(USAGE),
    };
    let complete = Rc::new(Cell::new(false));
    let finished = complete.clone();
    application()?
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let a = kit::install_fonts(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(824.), px(650.)), cx)),
                app_id: Some("io.github.alpenl.iris.next.gallery".into()),
                window_min_size: Some(size(px(430.), px(320.))),
                ..Default::default()
            };
            let opened = cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| Gallery::new(a, cx));
                let first = view
                    .read(cx)
                    .handle(Control::Setting(Change::Theme))
                    .clone();
                window.focus(&first, cx);
                if check {
                    check::run(view.clone(), finished, require_tree, window);
                } else {
                    finished.set(true);
                }
                view
            });
            cx.spawn(async move |cx| {
                if opened.await.is_err() {
                    if check {
                        eprintln!("iris-ui-gallery failed: window could not open");
                    }
                    cx.update(|cx| cx.quit());
                } else {
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
    if complete.get() {
        Ok(())
    } else {
        Err("UI Gallery did not finish")
    }
}
