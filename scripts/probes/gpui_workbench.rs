//! Standalone GPUI 0.3 experiment. See docs/plugin-workbench/07-feasibility.md.
//! Two simultaneous native windows, synthetic GPUI events, no player or plugin.
use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc, time::Duration};

// Fixed clip from the contract. Recording an intent never seeks real media.
const CURRENT: f32 = 80.;
const END: f32 = 240.;
const STEP: f32 = 5.;

struct Dial {
    focus: FocusHandle,
    preview: Option<f32>,
    seeks: Vec<f32>,
    painted: Rc<Cell<Option<f32>>>,
}

impl Dial {
    fn adjust(&mut self, steps: f32) {
        let target = (CURRENT + steps * STEP).clamp(0., END);
        if target != CURRENT {
            self.seeks.push(target);
        }
    }
}

fn hit(p: Point<Pixels>) -> Option<f32> {
    let (x, y) = (f32::from(p.x) - 120., f32::from(p.y) - 120.);
    let offset = (y.atan2(x).to_degrees() - 135.).rem_euclid(360.);
    ((82.0..=110.0).contains(&x.hypot(y)) && offset <= 270.).then_some(offset * END / 270.0)
}

fn arc(origin: Point<Pixels>, seconds: f32) -> Path {
    let mut b = PathBuilder::stroke(px(6.));
    let at = |a: f32| {
        let (y, x) = a.to_radians().sin_cos();
        origin + point(px(120. + 96. * x), px(120. + 96. * y))
    };
    b.move_to(at(135.));
    let degrees = seconds * 270. / END;
    b.arc_to(
        point(px(96.), px(96.)),
        px(0.),
        degrees > 180.,
        true,
        at(135. + degrees),
    );
    b.build().expect("arc")
}

impl Render for Dial {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let painted = self.painted.clone();
        let seconds = self.preview.unwrap_or(CURRENT);
        let adjust = |steps| {
            let dial = cx.entity().downgrade();
            move |cx: &mut App| {
                let _ = dial.update(cx, |dial, _| dial.adjust(steps));
            }
        };
        let inc = adjust(1.);
        let dec = adjust(-1.);
        div()
            .id("position")
            .size(px(240.))
            .bg(rgb(0x15191d))
            .track_focus(&self.focus)
            .role(Role::Slider)
            .aria_label("Position")
            .aria_numeric_value(seconds as f64)
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(END as f64)
            .aria_numeric_value_step(STEP as f64)
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| inc(cx))
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| dec(cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|dial, e: &MouseDownEvent, _, cx| {
                    dial.preview = hit(e.position);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|dial, e: &MouseMoveEvent, _, cx| {
                if dial.preview.is_some()
                    && e.pressed_button == Some(MouseButton::Left)
                    && let Some(v) = hit(e.position)
                {
                    dial.preview = Some(v);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|dial, _: &MouseUpEvent, _, cx| {
                    if let Some(v) = dial.preview.take() {
                        dial.seeks.push(v);
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(
                |dial, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                    "escape" => {
                        dial.preview = None;
                        cx.notify();
                    }
                    "right" => dial.adjust(1.),
                    _ => {}
                },
            ))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, w, _| {
                        w.paint_path(arc(bounds.origin, END), rgb(0x374049));
                        if seconds > 0. {
                            w.paint_path(arc(bounds.origin, seconds), rgb(0xf3b85f));
                        }
                        painted.set(Some(seconds));
                    },
                )
                .size_full(),
            )
    }
}

fn main() {
    let passed = Rc::new(Cell::new(false));
    let ok = passed.clone();
    gpui_platform::application().run(move |cx| {
        let mut open = |offset| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(offset), px(120.)),
                        size(px(280.), px(300.)),
                    ))),
                    ..Default::default()
                },
                |w, cx| {
                    cx.new(|cx| {
                        let focus = cx.focus_handle();
                        focus.focus(w, cx);
                        Dial {
                            focus,
                            preview: None,
                            seeks: vec![],
                            painted: Rc::default(),
                        }
                    })
                },
            )
        };
        let first = open(80.);
        let second = open(400.);
        cx.spawn(async move |cx| {
            let wa = first.await.unwrap();
            let wb = second.await.unwrap();
            assert_ne!(wa.window_id(), wb.window_id());
            let a = wa.read_with(cx, |d, _| d.painted.clone()).unwrap();
            let b = wb.read_with(cx, |d, _| d.painted.clone()).unwrap();
            for _ in 0..100 {
                if a.get().is_some() && b.get().is_some() {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
            }
            assert_eq!((a.get(), b.get()), (Some(CURRENT), Some(CURRENT)));
            let win: AnyWindowHandle = wa.into();
            let top = point(px(120.), px(24.));
            let right = point(px(216.), px(120.));
            let gap = point(px(120.), px(216.));
            let down = |position| {
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                })
            };
            let drag = |position| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                })
            };
            let up = |position| {
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                })
            };
            win.update(cx, |root, w, cx| {
                let entity = root.downcast::<Dial>().ok().unwrap();
                for e in [down(right), drag(top)] {
                    w.dispatch_event(e, cx);
                }
                assert!(entity.read(cx).seeks.is_empty());
            })
            .unwrap();
            for _ in 0..100 {
                if a.get() == Some(120.) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
            }
            assert_eq!((a.get(), b.get()), (Some(120.), Some(CURRENT)));
            win.update(cx, |root, w, cx| {
                let entity = root.downcast::<Dial>().ok().unwrap();
                for e in [
                    up(top),
                    up(top),
                    down(right),
                    up(right),
                    down(gap),
                    up(gap),
                    down(top),
                ] {
                    w.dispatch_event(e, cx);
                }
                let dial = entity.read(cx);
                assert_eq!(dial.seeks, [120., 200.]);
                assert_eq!(dial.preview, Some(120.));
                w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
                w.dispatch_event(up(top), cx);
                w.dispatch_keystroke(Keystroke::parse("right").unwrap(), cx);
                let dial = entity.read(cx);
                let other = wb.read(cx).unwrap();
                assert_eq!(dial.seeks, [120., 200., 85.]);
                assert!(
                    dial.preview.is_none() && other.seeks.is_empty() && other.preview.is_none()
                );
                println!(
                    "preview A/B=120/80 seeks A={:?} B={:?} a11y enabled={} active={}",
                    dial.seeks,
                    other.seeks,
                    w.is_a11y_enabled(),
                    w.is_a11y_active()
                );
            })
            .unwrap();
            ok.set(true);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    assert!(passed.get());
}
