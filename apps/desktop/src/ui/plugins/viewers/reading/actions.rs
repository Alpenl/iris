use super::super::{Action, CHANGED, Desktop, Profile, check_package, input::Local};
use super::{
    Bookmark, Chapter, Control, Passage,
    storage::{Operation, Reply},
};
use gpui::{Context, Window};
use iris_plugin_host::runner::ViewerResult;
use std::rc::Rc;

fn foreground(window: &Window) -> bool {
    window.is_window_active() && window.is_visible()
}

impl Desktop {
    // viewer_action has already matched the exact controls, window, profile,
    // installation and live grant. Only explicit local actions can retain text.
    pub(in crate::ui::plugins::viewers) fn viewer_reading_action(
        &mut self,
        control: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Control::*;
        let Some(picker) = &mut self.viewer_picker else {
            return;
        };
        if !foreground(window) || picker.reading.busy {
            return;
        }
        let a = self.appearance;
        match control {
            Find | FindNext | FindPrevious | CloseFind => {
                picker.find_action(control, a, window, cx);
                return;
            }
            Start | Full | Previous | Next | Smaller | Larger => {
                picker.reading.turn(control);
                if matches!(control, Smaller | Larger) {
                    let focus = if picker.document.is_focused(window) {
                        Action::Back
                    } else {
                        Action::Read(control)
                    };
                    picker.refocus(focus, window, cx);
                } else {
                    // After a passage change, keep arrow navigation and
                    // assistive reading on the newly selected document.
                    picker.mount(Action::Back, window, cx);
                }
                return;
            }
            Remember | Save | Locate | Forget | Annotate | ExportSummary | ExportSummaryText => {}
        }
        let Some(list) = picker.candidates.as_ref() else {
            return;
        };
        let (Some(local), Some(installation), Ok(stop)) = (
            list.selection.local(),
            list.current(self.plugin_center.read(cx), picker.target.profile),
            list.selection.input.token().child(),
        ) else {
            picker.stop(CHANGED, window, cx);
            return;
        };
        let operation = if let super::Bookmarks::Local(ref slot) = picker.reading.storage
            && matches!(control, Save | Locate | Forget)
        {
            let slot = **slot;
            let profile = picker.target.profile;
            let Some(client) = self.profile.clone().filter(|c| c.persistent()) else {
                return picker.stop(CHANGED, window, cx);
            };
            if !slot.owns(
                profile,
                local.reading_id(profile.0, &installation.1.sha256()),
            ) {
                return picker.stop(CHANGED, window, cx);
            }
            let op = match control {
                Save => {
                    let Some(ViewerResult::Display { text, locator, .. }) =
                        picker.active.as_ref().and_then(|a| a.page.as_ref())
                    else {
                        return;
                    };
                    let Some(mark) =
                        Passage::capture(local.revision(), &picker.reading.sections, text)
                    else {
                        return;
                    };
                    Operation::Replace(Some(slot.place(locator, mark)))
                }
                Forget => Operation::Replace(None),
                _ => Operation::Read,
            };
            Some((slot, client, op))
        } else {
            None
        };
        picker.reading.changed = false;
        picker.reading.busy = true;
        picker.reading.status = Some(a.label("正在核对本地原件…", "Checking the local original…"));
        picker.refocus(Action::Back, window, cx);
        let controls = picker.controls.clone();
        // A background verification may finish after blur and activation.
        // Remember both events so returning cannot revive the old click.
        let active = stop.clone();
        let visible = stop.clone();
        let watches = [
            cx.observe_window_activation(window, move |_, w, _| {
                if !w.is_window_active() {
                    active.cancel();
                }
            }),
            cx.observe_window_visibility(window, move |_, v, _, _| {
                if !v.is_visible() {
                    visible.cancel();
                }
            }),
        ];
        let guard = stop.clone();
        let job = cx.background_executor().spawn(async move {
            check_package(installation, Some(local.clone()), &guard)?;
            let stored = match operation {
                Some((slot, client, op)) => {
                    let reply = slot.submit(client, op, guard).await;
                    local.verify()?;
                    Some(reply)
                }
                None => None,
            };
            Ok::<_, &'static str>((local, stored))
        });
        cx.spawn_in(window, async move |weak, cx| {
            let _watches = watches;
            let checked = job.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(picker) = host.viewer_picker.as_ref().filter(|picker| {
                    picker.reading.busy && Rc::ptr_eq(&controls, &picker.controls)
                }) else {
                    return;
                };
                let current =
                    !stop.is_cancelled() && foreground(window) && host.viewer_current(picker, cx);
                let Some(picker) = &mut host.viewer_picker else {
                    return;
                };
                let Some((local, stored)) = checked.ok().filter(|_| current) else {
                    picker.stop(CHANGED, window, cx);
                    return;
                };
                if !host.apply_reading(control, local, stored, window, cx)
                    && let Some(picker) = &mut host.viewer_picker
                {
                    picker.stop(CHANGED, window, cx);
                }
            });
        })
        .detach();
    }

    fn apply_reading(
        &mut self,
        control: Control,
        local: Local,
        stored: Option<Reply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(picker) = &mut self.viewer_picker else {
            return false;
        };
        let profile = picker.target.profile;
        let Some(list) = picker.candidates.as_ref() else {
            return false;
        };
        let Some((_, package, _)) = list.current(self.plugin_center.read(cx), profile) else {
            return false;
        };
        let Some(ViewerResult::Display {
            title,
            text,
            locator,
            ..
        }) = picker
            .active
            .as_ref()
            .and_then(|active| active.page.as_ref())
        else {
            return false;
        };
        let chapter = Chapter {
            profile,
            revision: local.revision(),
            package: package.sha256(),
            locator: locator.clone(),
        };
        let a = self.appearance;
        picker.reading.busy = false;
        let previous = picker.reading.sections.index();
        if let Some(reply) = stored {
            picker.reading.complete(a, control, reply, &chapter, text);
            if previous == picker.reading.sections.index() {
                picker.refocus(Action::Back, window, cx);
            } else {
                picker.mount(Action::Back, window, cx);
            }
            return true;
        }
        let sections = &picker.reading.sections;
        match control {
            Control::Remember => {
                let Some(mark) = Bookmark::new(chapter, sections, text) else {
                    return false;
                };
                self.viewer_bookmark = Some(mark);
                picker.reading.remembered = true;
                picker.reading.status = Some(a.label(
                    "已记住本段位置与字号。关闭窗口将清除书签。",
                    "Passage and text size bookmarked until this window closes.",
                ));
            }
            Control::Locate => {
                let Some(mark) = self.viewer_bookmark.as_ref() else {
                    return false;
                };
                if let Some(target_locator) = mark.auto_locate_page(&chapter) {
                    let target_locator = target_locator.to_owned();
                    picker.pending_locate = Some(target_locator);
                    picker.auto_restore_bookmark = true;
                    self.request_viewer_page(Action::LocatePage, window, cx);
                    return true;
                }
                picker.reading.restore(a, mark, &chapter, text);
            }
            Control::Forget => {
                if !self
                    .viewer_bookmark
                    .as_ref()
                    .is_some_and(|b| b.belongs_to(&chapter))
                {
                    picker.reading.status = Some(a.label(
                        "这是其他原件或查看器的书签，已保留。",
                        "The bookmark belongs to another file or viewer and was kept.",
                    ));
                } else {
                    self.viewer_bookmark = None;
                    picker.reading.remembered = false;
                    picker.reading.status =
                        Some(a.label("已清除本窗口的书签。", "Window bookmark cleared."));
                }
            }
            Control::Annotate => {
                let Some(at) = sections.index() else {
                    return false;
                };
                let Some(quote) = sections.selected(text) else {
                    return false;
                };
                let excerpt = format!(
                    "{} {} · {} · {} {} / {}\n{}\n\n{}",
                    package.id(),
                    package.version(),
                    locator,
                    a.label("段落", "Passage"),
                    at + 1,
                    sections.count(),
                    title,
                    quote,
                );
                self.open_reading_note(profile, excerpt, window, cx);
                return true;
            }
            Control::ExportSummary | Control::ExportSummaryText => {
                let Some(quote) = sections.selected(text) else {
                    return false;
                };
                let format = if control == Control::ExportSummary {
                    super::export::ExportFormat::Markdown
                } else {
                    super::export::ExportFormat::PlainText
                };
                let entry = super::export::AnnotationEntry {
                    title: title.clone(),
                    locator: locator.clone(),
                    excerpt: quote.to_owned(),
                    note: a
                        .label(
                            "本机阅读摘录（未依赖插件，卸载查看器后仍可独立导出）。",
                            "Local reading excerpt (independent of viewer plugin; remains exportable after uninstall).",
                        )
                        .to_owned(),
                };
                match super::export::format_summary(&[entry], format, a.english()) {
                    Ok(summary) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(summary));
                        picker.reading.status =
                            Some(if format == super::export::ExportFormat::Markdown {
                                a.label(
                                    "已将批注摘要 (Markdown) 复制到剪贴板。",
                                    "Copied annotation summary (Markdown) to clipboard.",
                                )
                            } else {
                                a.label(
                                    "已将批注摘要 (纯文本) 复制到剪贴板。",
                                    "Copied annotation summary (Plain text) to clipboard.",
                                )
                            });
                    }
                    Err(err) => {
                        picker.reading.status = Some(err);
                    }
                }
            }
            _ => return false,
        }
        if previous == picker.reading.sections.index() {
            picker.refocus(Action::Back, window, cx);
        } else {
            picker.mount(Action::Back, window, cx);
        }
        true
    }

    fn open_reading_note(
        &mut self,
        profile: Profile,
        excerpt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prior = self.viewer_picker.as_ref().and_then(|p| p.prior.upgrade());
        self.release_viewer(cx);
        window.focus(prior.as_ref().unwrap_or(&self.focus), cx);
        self.begin_viewer_annotation(profile, excerpt, window, cx);
    }
}
