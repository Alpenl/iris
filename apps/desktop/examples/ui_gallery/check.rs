//! Optional real-window exercise. The debug accessibility tree never leaves
//! the process and is not a substitute for listening with a screen reader.
#[path = "faults.rs"]
pub(super) mod faults;

#[cfg(target_os = "macos")]
use super::macos_probe as ax;
use super::{AppearanceSetting, Control, Gallery};
use gpui::{App, Entity, Window, px};
#[cfg(not(target_os = "macos"))]
use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput};
use std::{
    cell::Cell,
    io::Write,
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) fn run(
    view: Entity<Gallery>,
    done: Rc<Cell<bool>>,
    require_tree: bool,
    window: &mut Window,
) {
    Check {
        view,
        done,
        require_tree,
        step: 0,
        settle: true,
        deadline: Instant::now() + Duration::from_secs(15),
    }
    .schedule(window);
}

use Control::*;
const STEPS: &[(Control, &str)] = &[
    (Setting(AppearanceSetting::Theme), "space"),
    (Setting(AppearanceSetting::Theme), "tab"),
    (Setting(AppearanceSetting::Size), "space"),
    (Setting(AppearanceSetting::Size), "space"),
    (Setting(AppearanceSetting::Size), "tab"),
    (Setting(AppearanceSetting::Language), "enter"),
    (Setting(AppearanceSetting::Language), "f6"),
    (Width, "tab"),
    (Floating, "enter"),
    (Floating, "tab"),
    (Account, "space"),
    (Account, "tab"),
    (Granted, "enter"),
    (Granted, "tab"),
    (Busy, "tab"),
    (Submit, "space"),
    (Submit, "shift-tab"),
    (Busy, "enter"),
    (Busy, "tab"),
    (Position, "right"),
    (Position, "shift-f6"),
    (Width, "shift-f6"),
    (Setting(AppearanceSetting::Theme), ""),
];

struct Check {
    view: Entity<Gallery>,
    done: Rc<Cell<bool>>,
    require_tree: bool,
    step: usize,
    settle: bool,
    deadline: Instant,
}

impl Check {
    fn schedule(mut self, window: &mut Window) {
        window.on_next_frame(move |window, cx| match self.tick(window, cx) {
            Ok(false) => {
                self.schedule(window);
                window.refresh();
            }
            Ok(true) => {
                let id = window.window_handle().window_id();
                cx.on_window_closed(move |_, closed| {
                    if id == closed {
                        // AppKit can exit before Application::run returns. Emit
                        // the only completion marker here, after our window closed.
                        let message = if self.require_tree {
                            "iris-ui-gallery: checked keyboard geometry accessibility closed"
                        } else {
                            "iris-ui-gallery: checked keyboard geometry closed"
                        };
                        let mut out = std::io::stdout().lock();
                        if writeln!(out, "{message}").and_then(|_| out.flush()).is_ok() {
                            self.done.set(true);
                        } else {
                            eprintln!("iris-ui-gallery failed: could not report completion");
                        }
                    }
                })
                .detach();
                window.remove_window();
            }
            Err(error) => {
                eprintln!("iris-ui-gallery failed: step {}: {error}", self.step);
                window.remove_window();
            }
        });
    }

    fn tick(&mut self, window: &mut Window, cx: &mut App) -> Result<bool, &'static str> {
        if Instant::now() >= self.deadline {
            return Err("window or accessibility not ready");
        }
        if self.settle || !window.is_visible() || !window.is_window_active() {
            self.settle = false;
            return Ok(false);
        }
        if self.require_tree {
            #[cfg(target_os = "macos")]
            if self.step == 0 {
                // AppKit creates the tree lazily on the first native query.
                // Query this window's content view BEFORE waiting for GPUI.
                if !ax::inspect(window, AppearanceSetting::Theme.id(), Some("主题"))? {
                    return Ok(false);
                }
                if ax::input(window)? {
                    return Err("player input present in isolated gallery");
                }
            }
            if !window.is_a11y_active() {
                return Ok(false);
            }
            #[cfg(target_os = "macos")]
            if self.step == STEPS.len() {
                // Wait for both the live value and native title to reflect
                // the last AXPress. Never resend it while waiting.
                let sample = &self.view.read(cx).sample;
                return Ok(!sample.appearance.english()
                    && sample.submissions == 1
                    && ax::button_updated(window, AppearanceSetting::Language.id(), "语言")?);
            }
        }
        let (expected, name) = STEPS[self.step];
        let view = self.view.read(cx);
        if view.focused(window) != Some(expected) {
            return Err("incorrect focus order");
        }
        let viewport = window.viewport_size();
        let bounds = view.scroll.bounds();
        let expected_height = view.sample.appearance.metrics().row;
        let report_layout = |row: gpui::Bounds<gpui::Pixels>| {
            eprintln!(
                "iris-ui-gallery layout: viewport={:.1},{:.1} panel={:.1},{:.1},{:.1},{:.1} row={:.1},{:.1},{:.1},{:.1} offset={:.1} expected={:.1}",
                f32::from(viewport.width),
                f32::from(viewport.height),
                f32::from(bounds.left()),
                f32::from(bounds.top()),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                f32::from(row.left()),
                f32::from(row.top()),
                f32::from(row.size.width),
                f32::from(row.size.height),
                f32::from(view.scroll.offset().y),
                expected_height,
            );
        };
        if bounds.left() < px(0.)
            || bounds.right() > viewport.width + px(1.)
            || bounds.bottom() > viewport.height + px(1.)
            || bounds.size.height <= px(0.)
        {
            report_layout(Default::default());
            return Err("panel clipped by window");
        }
        if let Some(index) = view.rows().position(|(control, _)| *control == expected) {
            let row = view
                .scroll
                .bounds_for_item(index)
                .ok_or("missing row layout")?;
            let offset = view.scroll.offset().y;
            if row.top() + offset < bounds.top() - px(1.)
                || row.bottom() + offset > bounds.bottom() + px(1.)
                || (f32::from(row.size.height) - expected_height).abs() > 1.
                || row.left() < bounds.left() - px(1.)
                || row.right() > bounds.right() + px(1.)
                || row.size.width < px(64.)
            {
                report_layout(row);
                return Err("focused row is clipped or too small");
            }
        }
        if self.require_tree && matches!(self.step, 15 | 18 | 20) {
            check_tree(window, expected)?;
            #[cfg(target_os = "macos")]
            if !native_focus(window, expected)? {
                // AX can trail a GPUI frame. Do not send the next key yet.
                return Ok(false);
            }
        }
        let sample = &view.sample;
        if self.step >= 16 && sample.submissions != 1 {
            return Err("activation lost or duplicated");
        }
        if name.is_empty() {
            if sample
                .appearance
                .theme_info()
                .display_name(sample.appearance.english())
                != "OLED True Black"
                || sample
                    .appearance
                    .ui_size()
                    .display_name(sample.appearance.english())
                    != "Extra large"
                || !sample.busy
                || !sample.floating
                || sample.seconds != 80
                || sample.state(Submit).enabled()
            {
                return Err("wrong appearance, slider value or availability");
            }
            #[cfg(target_os = "macos")]
            if self.require_tree {
                if !ax::inspect(window, AppearanceSetting::Language.id(), Some("Language"))?
                    || !ax::press(window, AppearanceSetting::Language.id())?
                {
                    return Err("native language button unavailable");
                }
                self.step += 1;
                self.settle = true;
                return Ok(false);
            }
            return Ok(true);
        }
        #[cfg(target_os = "macos")]
        ax::send_key(name, window, cx)?;
        #[cfg(not(target_os = "macos"))]
        {
            let key = Keystroke::parse_with_os(name, cx.platform_info().os)
                .map_err(|_| "unsupported key")?;
            window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: key.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
        }
        self.step += 1;
        self.settle = true;
        Ok(false)
    }
}

#[cfg(target_os = "macos")]
fn native_focus(window: &Window, expected: Control) -> Result<bool, &'static str> {
    use objc::{
        msg_send,
        runtime::{BOOL, NO},
        sel, sel_impl,
    };
    let (role, title) = match expected {
        Submit => ("AXButton", "Submit sample"),
        Position => ("AXSlider", "Sample timeline"),
        _ => return Ok(true),
    };
    ax::with_control(window, expected.id(), role, Some(title), |control| {
        // SAFETY: with_control lends the requested live AX control of this
        // window on the AppKit thread. Both getters return Objective-C BOOL.
        let (focused, enabled): (BOOL, BOOL) = unsafe {
            (
                msg_send![control, isAccessibilityFocused],
                msg_send![control, isAccessibilityEnabled],
            )
        };
        if enabled == NO {
            return Err("native focus target disabled");
        }
        Ok(focused != NO)
    })
}

fn check_tree(window: &Window, expected: Control) -> Result<(), &'static str> {
    let raw = window
        .debug_a11y_tree_json()
        .ok_or("no accessibility update")?;
    let snapshot: serde_json::Value = iris_base::bounded_json::decode(raw.as_bytes(), 1024 * 1024)
        .map_err(|_| "invalid accessibility update")?;
    check_focus(&snapshot, expected)
}

const MISSING_NAME: &str = "submit has no accessible name";

fn check_focus(snapshot: &serde_json::Value, expected: Control) -> Result<(), &'static str> {
    let nodes = snapshot["nodes"]
        .as_object()
        .ok_or("no accessibility nodes")?;
    let focus = snapshot["gpui_focus"]
        .as_str()
        .ok_or("no accessibility focus")?;
    let node = &nodes.get(focus).ok_or("focused node missing")?["aria"];
    let actions = node["on_action"].as_array().ok_or("no available actions")?;
    let supports = |name: &str| actions.iter().any(|action| action.as_str() == Some(name));
    if expected == Submit {
        if node["role"] != "Button"
            || ["selected", "toggled", "expanded"]
                .iter()
                .any(|name| node.get(*name).is_some())
            || !supports("Click")
        {
            return Err("submit is not an invocable button");
        }
        match node.get("label") {
            Some(serde_json::Value::String(label)) if label == "Submit sample" => {}
            Some(serde_json::Value::String(label)) if label.trim().is_empty() => {
                return Err(MISSING_NAME);
            }
            None => return Err(MISSING_NAME),
            _ => return Err("incorrect submit name"),
        }
    } else if expected == Busy {
        if node["role"] != "Button"
            || node["label"] != "Mock busy state"
            || node["toggled"] != "True"
            || !supports("Click")
        {
            return Err("busy switch is missing its state or action");
        }
    } else if expected != Position
        || node["role"] != "Slider"
        || node["label"] != "Sample timeline"
        || node["numeric_value"].as_f64() != Some(80.)
        || node["max_numeric_value"].as_f64() != Some(300.)
        || node["min_numeric_value"].as_f64() != Some(0.)
        || node["numeric_value_step"].as_f64() != Some(5.)
        || !["Increment", "Decrement", "SetValue"]
            .iter()
            .all(|a| supports(a))
    {
        return Err("timeline range or actions missing");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn focused(aria: Value) -> Value {
        json!({"gpui_focus":"b","nodes":{"b":{"aria":aria}}})
    }

    #[test]
    fn only_an_invocable_unnamed_submit_is_the_missing_name_fault() {
        let mut aria = json!({"role":"Button","on_action":["Click"]});
        assert_eq!(
            check_focus(&focused(aria.clone()), Submit),
            Err(MISSING_NAME)
        );
        for label in ["", "  "] {
            aria["label"] = json!(label);
            assert_eq!(
                check_focus(&focused(aria.clone()), Submit),
                Err(MISSING_NAME)
            );
        }
        for label in [json!("Other"), json!(42)] {
            aria["label"] = label;
            assert_eq!(
                check_focus(&focused(aria.clone()), Submit),
                Err("incorrect submit name")
            );
        }
        aria["label"] = json!("");
        aria["on_action"] = json!(["Focus"]);
        assert_eq!(
            check_focus(&focused(aria), Submit),
            Err("submit is not an invocable button")
        );
    }

    #[test]
    fn even_false_selection_or_expansion_breaks_the_invoke_contract() {
        let mut aria = json!({"role":"Button","label":"Submit sample","on_action":["Click"]});
        assert!(check_focus(&focused(aria.clone()), Submit).is_ok());
        for flag in ["selected", "toggled", "expanded"] {
            let mut invalid = aria.clone();
            invalid[flag] = json!(false);
            assert!(check_focus(&focused(invalid), Submit).is_err());
        }
        let mut stale = focused(aria.clone());
        stale["gpui_focus"] = json!("a");
        assert!(check_focus(&stale, Submit).is_err());
        aria["on_action"] = json!(["Focus"]);
        assert!(check_focus(&focused(aria), Submit).is_err());
    }

    #[test]
    fn the_focused_switch_and_slider_must_report_the_live_values_and_actions() {
        let mut switch = json!({"role":"Button","label":"Mock busy state","toggled":"True","on_action":["Click"]});
        assert!(check_focus(&focused(switch.clone()), Busy).is_ok());
        switch["toggled"] = json!("False");
        assert!(check_focus(&focused(switch), Busy).is_err());
        let mut slider = json!({"role":"Slider","label":"Sample timeline","numeric_value":80,
            "min_numeric_value":0,"max_numeric_value":300,"numeric_value_step":5,
            "on_action":["Increment","Decrement","SetValue"]});
        assert!(check_focus(&focused(slider.clone()), Position).is_ok());
        for key in [
            "numeric_value",
            "min_numeric_value",
            "max_numeric_value",
            "numeric_value_step",
        ] {
            let mut wrong = slider.clone();
            wrong[key] = json!(75);
            assert!(check_focus(&focused(wrong), Position).is_err());
        }
        slider["on_action"] = json!(["Increment", "Decrement"]);
        assert!(check_focus(&focused(slider), Position).is_err());
    }
}
