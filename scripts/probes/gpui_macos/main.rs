//! Desktop-only GPUI 0.3.0 experiment. No plugin or normal Iris profile. See 09-gpui-macos.md.
use gpui::{prelude::*, *};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::c_void,
    time::{Duration, Instant},
};
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
struct Counts {
    red: i32,
    blue: i32,
    green: i32,
    yellow: i32,
    x: i32,
    y: i32,
}
unsafe extern "C" {
    fn tick();
    fn click_local(x: f64, y: f64);
    fn native_clicks() -> i32;
    fn make_view(scale: f64) -> *mut c_void;
    fn release_view(view: *mut c_void);
    fn pump_video();
    fn video_loaded() -> i32;
    fn inspect_video() -> i32;
    fn stop_video();
    fn visible() -> i32;
    fn bind_window(view: *mut c_void);
    fn ax_probe(action: i32) -> i32;
    fn sample_window(out: *mut Counts) -> i32;
    fn cpu_ms() -> f64;
}

async fn wait(cx: &AsyncApp, ms: u64) {
    if unsafe { visible() } == 0 {
        unsafe { tick() }
    }
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
    if unsafe { visible() } == 0 {
        unsafe { tick() }
    }
}
fn sample() -> Counts {
    let mut c = Counts::default();
    // Only our own NSWindow, never the desktop. A failed capture is a failed test.
    assert_eq!(unsafe { sample_window(&mut c) }, 1, "window capture");
    c
}
#[derive(Copy, Clone, Debug, PartialEq)]
enum Mode {
    Video,
    Small,
    Clip,
    Ax,
    Removed,
    Static,
    Manual,
    Timed,
    Limited,
    Hidden,
}
struct Lab {
    native: Option<NativeView>,
    mode: Mode,
    focus: FocusHandle,
    position: i32,
    changes: Vec<i32>,
    origin: Instant,
    renders: usize,
    clicks: usize,
}
impl Lab {
    fn adjust(&mut self, step: i32, cx: &mut Context<Self>) {
        let next = (self.position + step).clamp(0, 240);
        if self.mode == Mode::Ax && self.position != next {
            self.position = next;
            self.changes.push(next);
            cx.notify();
        }
    }
}
const ARROW: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100"><path fill="white" d="M46 50 L46 21 L38 21 L50 4 L62 21 L54 21 L54 50 Z"/></svg>"#;
impl Render for Lab {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let root = div().size_full().bg(rgb(0x181818));
        match self.mode {
            Mode::Video | Mode::Small | Mode::Clip => {
                let (left, top, width, height) = if self.mode == Mode::Small {
                    (140., 88., 240., 135.)
                } else {
                    (24., 40., 320., 180.)
                };
                let clip = if self.mode == Mode::Clip { 160. } else { width };
                root.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(clip))
                        .h(px(height))
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .w(px(width))
                                .h(px(height))
                                .child(self.native.as_ref().unwrap().clone()),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(left + 16.))
                        .top(px(top + 16.))
                        .w(px(48.))
                        .h(px(32.))
                        .bg(rgb(0x00ff00))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, cx.listener(|v, _, _, _| v.clicks += 1)),
                )
            }
            Mode::Ax => {
                let inc = cx.entity().downgrade();
                let dec = inc.clone();
                root.child(
                    div()
                        .id("position")
                        .track_focus(&self.focus)
                        .tab_stop(true)
                        .role(Role::Slider)
                        .aria_label("播放位置")
                        .aria_numeric_value(self.position as f64)
                        .aria_min_numeric_value(0.)
                        .aria_max_numeric_value(240.)
                        .aria_numeric_value_step(5.)
                        .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                            let _ = inc.update(cx, |v, cx| v.adjust(5, cx));
                        })
                        .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                            let _ = dec.update(cx, |v, cx| v.adjust(-5, cx));
                        })
                        .on_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| {
                            if e.keystroke.key == "right" {
                                v.adjust(5, cx);
                            }
                        }))
                        .size_full()
                        .text_color(rgb(0xffffff))
                        .child(format!("{} / 240 s", self.position)),
                )
            }
            Mode::Removed | Mode::Hidden => root,
            mode => {
                let angle = self.origin.elapsed().as_secs_f32() * std::f32::consts::TAU;
                let timed = TimedTransformation::rotation(
                    Duration::from_secs(1),
                    Transformation::default(),
                );
                let icon = svg().data(ARROW).size(px(160.)).text_color(rgb(0xffff00));
                root.child(match mode {
                    Mode::Manual => {
                        w.request_animation_frame();
                        icon.with_transformation(Transformation::rotate(radians(angle)))
                    }
                    Mode::Timed => icon.with_timed_transformation(timed),
                    Mode::Limited => icon.with_timed_transformation(timed.with_max_fps(12.)),
                    _ => icon,
                })
            }
        }
    }
}
type Handle = WindowHandle<Lab>;
async fn access(h: Handle, cx: &mut AsyncApp) {
    for _ in 0..30 {
        if unsafe { ax_probe(0) } == 80 {
            break;
        }
        wait(cx, 100).await;
    }
    let active = h
        .update(cx, |_, w, _| {
            (
                w.is_a11y_enabled(),
                w.is_a11y_active(),
                w.debug_a11y_tree_json().is_some(),
            )
        })
        .unwrap();
    println!("accessibility enabled active tree={active:?}");
    assert_eq!(unsafe { ax_probe(0) }, 80);
    assert_eq!(active, (true, true, true));
    for (action, want) in [(1, 85), (-1, 80)] {
        let ok = unsafe { ax_probe(action) };
        assert_eq!(ok, 1);
        wait(cx, 150).await;
        println!("action {action} accepted={ok} expected={want}");
        assert_eq!(unsafe { ax_probe(0) }, want);
    }
    let win: AnyWindowHandle = h.into();
    win.update(cx, |_, w, cx| {
        w.dispatch_keystroke(Keystroke::parse("right").unwrap(), cx);
    })
    .unwrap();
    wait(cx, 150).await;
    assert_eq!(unsafe { ax_probe(0) }, 85);
    h.update(cx, |v, _, cx| {
        v.position = 240;
        cx.notify();
    })
    .unwrap();
    wait(cx, 150).await;
    assert_eq!(unsafe { ax_probe(2) }, 240);
    unsafe { ax_probe(1) };
    wait(cx, 150).await;
    assert_eq!(unsafe { ax_probe(0) }, 240);
    h.update(cx, |v, _, cx| {
        v.mode = Mode::Removed;
        v.position = 80;
        cx.notify();
    })
    .unwrap();
    wait(cx, 250).await;
    assert_eq!(unsafe { ax_probe(0) }, -1);
    let stale = unsafe { ax_probe(3) };
    println!("stale action={stale}");
    assert_eq!(stale, 0);
    wait(cx, 150).await;
    let changes = h.read_with(cx, |v, _| v.changes.clone()).unwrap();
    println!("intents={changes:?}");
    assert_eq!(changes, [85, 80, 85]);
}
async fn svg_test(h: Handle, cx: &mut AsyncApp) {
    for mode in [
        Mode::Static,
        Mode::Manual,
        Mode::Timed,
        Mode::Limited,
        Mode::Hidden,
    ] {
        h.update(cx, |v, _, cx| {
            v.mode = mode;
            cx.notify();
        })
        .unwrap();
        wait(cx, 380).await;
        let renders = || h.read_with(cx, |v, _| v.renders).unwrap();
        let before = renders();
        let natural = unsafe { visible() } != 0;
        let t = Instant::now();
        let start = unsafe { cpu_ms() };
        if natural {
            cx.background_executor().timer(Duration::from_secs(2)).await;
        } else {
            // Occluded runs exercise rendering only. Discard them for CPU comparisons.
            for _ in 0..90 {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                unsafe { tick() }
            }
        }
        let cpu = unsafe { cpu_ms() } - start;
        let elapsed = t.elapsed().as_secs_f64();
        let delta = renders() - before;
        let still_visible = unsafe { visible() } != 0;
        let mut samples = Vec::new();
        for _ in 0..4 {
            samples.push(sample());
            if samples.last().unwrap().yellow == 0 {
                break;
            }
            wait(cx, 150).await;
        }
        let motion = samples
            .iter()
            .any(|s| (s.x - samples[0].x).abs() + (s.y - samples[0].y).abs() > 12);
        println!(
            "{mode:?} visible={natural}/{still_visible} renders={delta} cpu_ms={cpu:.2} wall_s={elapsed:.3} motion={motion} yellow={:?}",
            samples
                .iter()
                .map(|s| (s.yellow, s.x, s.y))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            motion,
            matches!(mode, Mode::Timed | Mode::Manual | Mode::Limited)
        );
        assert!(samples.iter().all(|s| if mode == Mode::Hidden {
            s.yellow == 0
        } else {
            s.yellow > 100
        }));
    }
}
async fn video_test(h: Handle, cx: &mut AsyncApp) {
    let win: AnyWindowHandle = h.into();
    win.update(cx, |root, w, cx| {
        // SAFETY: The bridge returns a retained, unattached NSView. GPUI retains it on success.
        let ptr = unsafe { make_view(w.scale_factor() as f64) };
        let view = unsafe { NativeView::new(std::ptr::NonNull::new(ptr).unwrap(), w, cx) };
        unsafe { release_view(ptr) };
        root.downcast::<Lab>().ok().unwrap().update(cx, |v, cx| {
            v.native = Some(view.unwrap());
            cx.notify();
        });
    })
    .unwrap();
    let scale = h.update(cx, |_, w, _| w.scale_factor()).unwrap();
    let mut red = false;
    let mut blue = false;
    let mut started = false;
    for mode in [
        Mode::Video,
        Mode::Small,
        Mode::Clip,
        Mode::Hidden,
        Mode::Video,
    ] {
        h.update(cx, |v, _, cx| {
            v.mode = mode;
            cx.notify();
        })
        .unwrap();
        // A load event can precede the first composited frame. Wait once for
        // actual video pixels, then check every scheduled sample without retry.
        if !started {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(6) {
                wait(cx, 30).await;
                unsafe { pump_video() };
                if unsafe { video_loaded() } == 1 {
                    let c = sample();
                    if c.red + c.blue > 1000 {
                        started = true;
                        println!("first video pixels after {:?}", start.elapsed());
                        break;
                    }
                }
            }
            if !started {
                unsafe { inspect_video() };
                panic!("no decoded video pixels before deadline");
            }
        }
        for i in 1..=72 {
            wait(cx, 15).await;
            unsafe { pump_video() };
            if i % 24 == 0 {
                let c = sample();
                // The video rectangle includes the occluding overlay.
                let area = match mode {
                    Mode::Small => 240 * 135,
                    Mode::Clip => 160 * 180,
                    Mode::Hidden => 0,
                    _ => 320 * 180,
                };
                let total = (area as f32 * scale * scale) as i32;
                let overlay = if total > 0 {
                    (48. * 32. * scale * scale) as i32
                } else {
                    0
                };
                assert!(
                    (c.green - overlay).abs() < 120,
                    "{mode:?}: {c:?}, expected overlay {overlay}"
                );
                assert!(
                    (c.red + c.blue + c.green - total).abs() < 500,
                    "{mode:?}: {c:?}, expected area {total}"
                );
                red |= c.red > 1000;
                blue |= c.blue > 1000;
                println!("{mode:?} red={} blue={} overlay={}", c.red, c.blue, c.green);
            }
        }
        assert_eq!(unsafe { inspect_video() }, 1);
        let (x, y) = if mode == Mode::Small {
            (140., 88.)
        } else {
            (24., 40.)
        };
        let before = unsafe { native_clicks() };
        let overlay = h.read_with(cx, |v, _| v.clicks).unwrap();
        // Overlay, unoccluded body and a point in the clipped-away half.
        for dx in [36., 104., 200.] {
            unsafe { click_local(x + dx, y + 32.) };
        }
        let native_delta = unsafe { native_clicks() } - before;
        let overlay_delta = h.read_with(cx, |v, _| v.clicks).unwrap() - overlay;
        println!("{mode:?} native={native_delta} overlay={overlay_delta}");
        let expected = match mode {
            Mode::Clip => (1, 1),
            Mode::Hidden => (0, 0),
            _ => (2, 1),
        };
        assert_eq!((native_delta, overlay_delta), expected);
    }
    h.update(cx, |v, _, cx| {
        v.mode = Mode::Hidden;
        v.native.take();
        cx.notify();
    })
    .unwrap();
    wait(cx, 300).await;
    assert_eq!(unsafe { inspect_video() }, 0);
    assert!(red && blue);
    unsafe { stop_video() };
}

fn main() {
    let op = std::env::args().nth(1).expect("mode");
    gpui_platform::application().run(move |cx| {
        let task = cx.open_window(
            WindowOptions {
                // The layout under test changes inside a fixed-size measurement window.
                is_resizable: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(480.), px(320.)),
                    cx,
                ))),
                ..Default::default()
            },
            |w, cx| {
                cx.new(|cx| {
                    let RawWindowHandle::AppKit(raw) = w.window_handle().unwrap().as_raw() else {
                        panic!("macOS only")
                    };
                    unsafe { bind_window(raw.ns_view.as_ptr()) };
                    let focus = cx.focus_handle();
                    focus.focus(w, cx);
                    Lab {
                        native: None,
                        mode: Mode::Hidden,
                        focus,
                        position: 80,
                        changes: vec![],
                        origin: Instant::now(),
                        renders: 0,
                        clicks: 0,
                    }
                })
            },
        );
        cx.spawn(async move |cx| {
            let h = task.await.unwrap();
            h.update(cx, |v, w, cx| {
                w.activate_window();
                if op == "ax" {
                    v.mode = Mode::Ax;
                }
                cx.notify();
            })
            .unwrap();
            cx.update(|cx| cx.activate(true));
            wait(cx, 500).await;
            println!("visible={}", unsafe { visible() });
            match op.as_str() {
                "ax" => access(h, cx).await,
                "svg" => svg_test(h, cx).await,
                "video" => video_test(h, cx).await,
                _ => panic!("unknown mode"),
            }
            println!("complete {op}");
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
