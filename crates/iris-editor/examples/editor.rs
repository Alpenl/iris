//! Try the editor on its own. Nothing is read from or written to disk.
//!
//! `cargo run -p iris-editor --example editor`
use gpui::{
    Application, Bounds, Context, Entity, Focusable, QuitMode, Render, Role, SharedString,
    Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use iris_editor::{Editor, EditorEvent, Labels, Link, Style};
use std::rc::Rc;

const SAMPLE: &str = include_str!("sample.txt");

struct Demo {
    editor: Entity<Editor>,
    style: Style,
    note: SharedString,
    _events: Subscription,
}

/// `[00:12:41]` or `[12:41]`, the way a host would point at a moment in a video.
fn times(line: &str) -> Vec<Link> {
    let mut found = Vec::new();
    for (open, _) in line.match_indices('[') {
        let Some(len) = line[open..].find(']') else {
            continue;
        };
        let inner = &line[open + 1..open + len];
        let parts: Vec<_> = inner.split(':').collect();
        let ok = |p: &&str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
        if (2..=3).contains(&parts.len()) && parts.iter().all(ok) {
            found.push(Link {
                range: open..open + len + 1,
                target: format!("time:{inner}"),
            });
        }
    }
    found
}

impl Demo {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let style = Style::default();
        let editor = cx.new(|cx| {
            let mut e = Editor::new(style.clone(), Labels::chinese(), cx);
            e.set_limit(256 * 1024);
            e.set_find_links(Rc::new(times), cx);
            e.set_text(SAMPLE, cx);
            e
        });
        window.focus(&editor.read(cx).focus_handle(cx), cx);
        let events = cx.subscribe(&editor, |demo, _, event, cx| {
            demo.note = match event {
                EditorEvent::Link(target) => format!("点了 {target}").into(),
                EditorEvent::Full => "超过 256 KB，没有写入".into(),
                _ => return,
            };
            cx.notify();
        });
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        Self {
            editor,
            style,
            note: "点时间、笔记名或图片试试".into(),
            _events: events,
        }
    }
}

impl Render for Demo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let e = self.editor.read(cx);
        let carets = e.selections().len();
        let count = e.text().chars().filter(|c| !c.is_whitespace()).count();
        let s = &self.style;
        let st = div().id("status").role(Role::Status).h(px(28.));
        let st = st.flex_none().px(px(16.)).flex();
        let st = st.items_center().justify_between().border_t_1();
        let st = st.border_color(s.border).child(self.note.clone());
        let st = st.child(format!("{carets} 个光标 · {count} 字"));
        let root = div().size_full().flex().flex_col();
        let root = root.bg(s.background).text_color(s.dim).text_size(px(12.));
        let body = div().flex_1().min_h_0().pt(px(36.));
        root.child(body.child(self.editor.clone())).child(st)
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
    let platform = gpui_platform_linux::current_platform(false);
    Ok(Application::with_platform(platform))
}

fn main() -> Result<(), &'static str> {
    application()?
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx| {
            let bounds = Bounds::centered(None, size(px(900.), px(680.)), cx);
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Iris Editor".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let opened = cx.open_window(opts, |w, cx| cx.new(|cx| Demo::new(w, cx)));
            cx.spawn(async move |cx| {
                if opened.await.is_err() {
                    eprintln!("could not open the window");
                    cx.update(|cx| cx.quit());
                } else {
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
    Ok(())
}
