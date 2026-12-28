//! Startup runs before reading user preferences and loading any plugins. These
//! windows use the built-in appearance and never need a player or a profile.
use futures::channel::oneshot;
use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, QuitMode, Render, Styled, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::FluentBuilder, px, size,
};
use iris_core::locale::UiLocale;
use iris_core::safe_mode::{LaunchMode, SafeModeReason};

use super::kit::{Button, ButtonSize, ButtonVariant};
use crate::{platform, theme::ThemeTokens};

#[derive(Clone, Copy)]
pub(crate) enum Notice {
    Recovery(u32),
    SafeModeConflict,
    ProfileBusy,
    ProfileNotWritable,
    ProfileUnreadable,
    RelaunchFailed,
}

impl Notice {
    fn title(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Recovery(_) => loc.pick("Iris 没能正常启动", "Iris couldn’t start"),
            Self::SafeModeConflict => {
                loc.pick("先退出正在运行的 Iris", "Quit the other copy of Iris first")
            }
            Self::ProfileBusy => loc.pick("Iris 已经开着", "Iris is already open"),
            Self::ProfileNotWritable => loc.pick(
                "Iris 不能写入配置文件夹",
                "Iris can’t write to the profile folder",
            ),
            Self::ProfileUnreadable => loc.pick(
                "Iris 读不出配置，没有启动",
                "Iris couldn’t read your profile",
            ),
            Self::RelaunchFailed => loc.pick("Iris 没能重新打开", "Iris couldn’t reopen"),
        }
    }

    fn body(self, loc: UiLocale) -> String {
        match self {
            Self::Recovery(count) => return match loc {
                UiLocale::ZhHans => format!("连着 {count} 次没打开，可能是某个插件的问题。先不加载插件，进去把它关掉。"),
                UiLocale::En => format!("Iris failed to open {count} times in a row. A plugin may be the cause. Open without plugins to turn it off."),
            },
            Self::SafeModeConflict if platform::IS_MACOS => loc.pick(
                "已经开着一个 Iris，退出它再试。没反应的话，在「活动监视器」里结束它。",
                "Quit Iris and try again. If it isn’t responding, use Activity Monitor to end it.",
            ),
            Self::SafeModeConflict => loc.pick(
                "已经开着一个 Iris，退出它再试。没反应的话，在「任务管理器」里结束它。",
                "Quit Iris and try again. If it isn’t responding, use Task Manager to end it.",
            ),
            Self::ProfileBusy => loc.pick("另一个 Iris 正在用这份配置，退出它再打开。", "Another copy of Iris is using this profile. Quit it and try again."),
            Self::ProfileNotWritable => loc.pick("检查这个文件夹的权限，再重新打开。", "Check the folder permissions and reopen Iris."),
            Self::ProfileUnreadable => loc.pick(
                "先关掉其他 Iris 再试。还不行的话，别删配置文件夹，里面有恢复记录。",
                "Quit any other copies of Iris and try again. Keep the profile folder and its recovery records intact.",
            ),
            Self::RelaunchFailed => loc.pick("再打开一次 Iris 就好。", "Open Iris again to continue."),
        }.to_owned()
    }

    fn hint(self, loc: UiLocale) -> Option<&'static str> {
        matches!(self, Self::Recovery(_)).then(|| loc.pick(
            "影片记录和设置都在。启动时按住 Shift 也能这样打开。",
            "Your history and settings are safe. You can also hold Shift at startup to skip plugins.",
        ))
    }

    fn primary(self, loc: UiLocale) -> &'static str {
        if matches!(self, Self::Recovery(_)) {
            loc.pick("不加载插件打开", "Open Without Plugins")
        } else {
            loc.pick("知道了", "OK")
        }
    }

    fn default_action(self) -> Option<LaunchMode> {
        matches!(self, Self::Recovery(_))
            .then_some(LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt))
    }
}

struct StartupWindow {
    notice: Notice,
    locale: UiLocale,
    focus: FocusHandle,
    result: Option<oneshot::Sender<Option<LaunchMode>>>,
}

impl StartupWindow {
    fn finish(&mut self, mode: Option<LaunchMode>, window: &mut Window) {
        if let Some(sender) = self.result.take() {
            let _ = sender.send(mode);
            window.remove_window();
        }
    }
}

impl Render for StartupWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ThemeTokens::default();
        let loc = self.locale;
        let notice = self.notice;
        div()
            .track_focus(&self.focus)
            .size_full()
            .bg(t.panel)
            .text_color(t.text)
            .text_size(t.text_md)
            .p(px(22.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = &ev.keystroke;
                match key.key.as_str() {
                    "enter" => this.finish(this.notice.default_action(), window),
                    "escape" => this.finish(None, window),
                    "q" if key.modifiers.platform => this.finish(None, window),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .text_size(t.text_lg)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(notice.title(loc)),
            )
            .child(div().text_color(t.text_muted).child(notice.body(loc)))
            .when_some(notice.hint(loc), |d, hint| {
                d.child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(hint),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .when(matches!(notice, Notice::Recovery(_)), |row| {
                        row.child(
                            Button::text(
                                "start-normally",
                                loc.pick("照常启动", "Start Normally"),
                                ButtonVariant::Secondary,
                                ButtonSize::Md,
                                t,
                            )
                            .on_click(cx.listener(
                                |this, _, window, _| this.finish(Some(LaunchMode::Normal), window),
                            )),
                        )
                    })
                    .child(
                        Button::text(
                            "startup-primary",
                            notice.primary(loc),
                            ButtonVariant::Primary,
                            ButtonSize::Md,
                            t,
                        )
                        .on_click(cx.listener(|this, _, window, _| {
                            this.finish(this.notice.default_action(), window)
                        })),
                    ),
            )
    }
}

/// Closing the native window drops the sender. Only an explicit choice can start a player.
pub(crate) fn show(
    notice: Notice,
    locale: UiLocale,
    cx: &mut App,
) -> impl Future<Output = Option<LaunchMode>> + use<> {
    let (tx, rx) = oneshot::channel();
    let height = if matches!(notice, Notice::Recovery(_)) {
        204.
    } else {
        168.
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(470.), px(height)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("Iris".into()),
            ..Default::default()
        }),
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        platform::sync_window_icon(window);
        platform::sync_window_appearance_for_tokens(window, &ThemeTokens::default(), &mut None, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.new(|_| StartupWindow {
            notice,
            locale,
            focus,
            result: Some(tx),
        })
    });
    cx.activate(true);
    async move {
        if let Err(err) = opening.await {
            log::error!("opening the Iris startup window failed: {err:#}");
            return None;
        }
        rx.await.ok().flatten()
    }
}

pub(crate) fn show_and_quit(notice: Notice, locale: UiLocale, cx: &mut App) {
    let alert = show(notice, locale, cx);
    cx.spawn(async move |cx| {
        alert.await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// These errors occur before the application event loop has started.
pub(crate) fn report(
    notice: Notice,
    locale: UiLocale,
    application: impl FnOnce() -> gpui::Application,
) {
    crate::attach_parent_console(true);
    use std::io::{self, Write as _};
    let _ = writeln!(
        io::stderr(),
        "{} — {}",
        notice.title(locale),
        notice.body(locale)
    );
    if platform::interactive_startup() {
        application()
            .with_assets(crate::assets::Assets)
            .with_quit_mode(QuitMode::Explicit)
            .run(move |cx| show_and_quit(notice, locale, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recovery_can_start_iris_and_defaults_to_skipping_plugins() {
        let recovery = Notice::Recovery(3);
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            assert!(recovery.body(loc).contains('3'));
            assert!(recovery.hint(loc).unwrap().contains("Shift"));
            assert_eq!(
                recovery.default_action(),
                Some(LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt))
            );
            let errors = [
                Notice::SafeModeConflict,
                Notice::ProfileBusy,
                Notice::ProfileNotWritable,
                Notice::ProfileUnreadable,
                Notice::RelaunchFailed,
            ];
            for (i, notice) in errors.iter().enumerate() {
                assert!(notice.default_action().is_none());
                assert!(!notice.body(loc).is_empty());
                assert!(
                    errors[..i]
                        .iter()
                        .all(|other| other.title(loc) != notice.title(loc))
                );
            }
        }
    }
}
