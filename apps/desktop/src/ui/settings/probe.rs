//! Real settings window, GPUI keyboard events and an isolated dev profile.
//! No direct focus changes, draft writes or persisted preference changes.
use super::{Category, SettingId, SettingsWindow, catalog};
use crate::platform;
use futures::{channel::oneshot, future};
use gpui::{AnyWindowHandle, App, AsyncApp, Window, WindowHandle};
use std::time::Duration;

type Handle = WindowHandle<SettingsWindow>;
type Result<T> = std::result::Result<T, &'static str>;
const CLOSED: &str = "settings closed during keyboard trial";

async fn step(
    handle: Handle,
    cx: &AsyncApp,
    keys: &[&str],
    expected: &'static str,
    check: impl FnOnce(&SettingsWindow, &Window, &App) -> bool,
) -> Result<()> {
    // Full dispatch needs the view to be free to receive its own listeners.
    // Wait for a paint to install the next tab map and input handler.
    let (sent, painted) = oneshot::channel();
    cx.update(|cx| {
        AnyWindowHandle::from(handle)
            .update(cx, |_, window, cx| -> Result<()> {
                for name in keys {
                    platform::probe_key(name, window, cx)?;
                }
                window.refresh();
                window.on_next_frame(move |window, _| {
                    window.on_next_frame(move |_, _| {
                        let _ = sent.send(());
                    });
                });
                Ok(())
            })
            .map_err(|_| CLOSED)?
    })?;
    let timeout = cx.background_executor().timer(Duration::from_secs(4));
    if !matches!(
        future::select(painted, timeout).await,
        future::Either::Left((Ok(()), _))
    ) {
        return Err("settings did not repaint during keyboard trial");
    }
    let matched = cx
        .update(|cx| handle.update(cx, |view, window, cx| check(view, window, cx)))
        .map_err(|_| CLOSED)?;
    matched.then_some(()).ok_or(expected)
}

impl SettingsWindow {
    pub(in crate::ui) async fn probe_navigation(handle: Handle, cx: &AsyncApp) -> Result<()> {
        let in_search =
            |view: &Self, window: &Window, cx: &App| view.search.read(cx).focus.is_focused(window);
        let in_results = |index: usize| {
            move |view: &Self, window: &Window, cx: &App| {
                view.query == "font"
                    && view
                        .row_focus
                        .get(index + usize::from(view.has_notice()))
                        .is_some_and(|row| row.contains_focused(window, cx))
            }
        };
        step(
            handle,
            cx,
            &[],
            "settings root not focused",
            |view, window, cx| {
                view.focus.is_focused(window) && view.search.read(cx).focus.is_rendered(window)
            },
        )
        .await?;
        step(
            handle,
            cx,
            &["tab"],
            "Tab missed settings search",
            in_search,
        )
        .await?;
        step(
            handle,
            cx,
            &["f", "o", "n", "t"],
            "search text was not delivered",
            |view, _, _| view.query == "font",
        )
        .await?;
        step(handle, cx, &["f6"], "F6 missed first result", in_results(0)).await?;
        step(
            handle,
            cx,
            &["tab"],
            "Tab missed second result",
            in_results(1),
        )
        .await?;
        step(
            handle,
            cx,
            &["shift-tab"],
            "reverse Tab missed first result",
            in_results(0),
        )
        .await?;
        step(
            handle,
            cx,
            &["tab"],
            "second result lost focus",
            in_results(1),
        )
        .await?;
        step(
            handle,
            cx,
            &["enter"],
            "Enter did not reveal the second font setting",
            |view, window, cx| {
                let slot = catalog::scroll_slot_for(SettingId::MonoFont, Category::Appearance)
                    + usize::from(view.has_notice());
                view.query.is_empty()
                    && view.nav.category == Category::Appearance
                    && view.nav.advanced_open[Category::Appearance.index()]
                    && view
                        .row_focus
                        .get(slot)
                        .is_some_and(|row| row.contains_focused(window, cx))
                    && view.scroll.top_item() <= slot
                    && slot <= view.scroll.bottom_item()
            },
        )
        .await?;
        // Verify a specific, independently named field after the row lookup.
        // The system preset is disabled when no alternate face is available.
        let alternate = cx
            .update(|cx| {
                handle
                    .read(cx)
                    .map(|view| view.appearance.has_alternate_mono())
            })
            .map_err(|_| CLOSED)?;
        let to_font: &[&str] = if alternate { &["tab", "tab"] } else { &["tab"] };
        step(
            handle,
            cx,
            to_font,
            "Tab missed the monospace font editor",
            |view, window, cx| view.mono_font_input.read(cx).focus.is_focused(window),
        )
        .await?;
        println!("iris-probe: settings selected and revealed second font result");

        let in_categories = |view: &Self, window: &Window, cx: &App| {
            view.categories_focus.contains_focused(window, cx)
        };
        step(
            handle,
            cx,
            &["shift-f6"],
            "reverse F6 missed categories",
            in_categories,
        )
        .await?;
        step(
            handle,
            cx,
            &["shift-f6"],
            "reverse F6 missed search",
            in_search,
        )
        .await?;
        step(handle, cx, &["f6"], "F6 missed categories", in_categories).await?;
        step(
            handle,
            cx,
            &["tab", "tab", "tab", "tab"],
            "category traversal left the sidebar",
            in_categories,
        )
        .await?;
        step(
            handle,
            cx,
            &["enter"],
            "category activation missed shortcuts",
            |view, _, _| view.nav.category == Category::Shortcuts && !view.shortcuts_only_modified,
        )
        .await?;
        let in_shortcuts = |view: &Self, window: &Window, cx: &App| {
            view.shortcut_search.read(cx).focus.is_focused(window)
        };
        step(
            handle,
            cx,
            &["f6"],
            "F6 missed shortcut search",
            in_shortcuts,
        )
        .await?;
        step(
            handle,
            cx,
            &["tab"],
            "Tab missed shortcut filter",
            |view, window, cx| {
                view.page_focus.contains_focused(window, cx) && !in_shortcuts(view, window, cx)
            },
        )
        .await?;
        step(
            handle,
            cx,
            &["space"],
            "Space did not toggle the filter once",
            |view, _, _| view.shortcuts_only_modified,
        )
        .await?;
        step(
            handle,
            cx,
            &["shift-tab"],
            "reverse Tab missed shortcut search",
            in_shortcuts,
        )
        .await?;
        step(
            handle,
            cx,
            &["x"],
            "shortcut search lost typed text",
            |view, _, _| view.shortcut_query == "x",
        )
        .await?;
        step(
            handle,
            cx,
            &["escape"],
            "Esc failed to clear local search",
            |view, window, cx| in_shortcuts(view, window, cx) && view.shortcut_query.is_empty(),
        )
        .await?;
        println!("iris-probe: settings regions switched and shortcut filter toggled");
        Ok(())
    }
}
