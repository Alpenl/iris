//! Drafts belong to one window. Never pass them to another window or to a
//! replacement plugin, even if it chose exactly the same target identifiers.

use std::collections::BTreeSet;

use gpui::{App, ClipboardItem, Context, PromptButton, PromptLevel, Window};

use super::{ManagedWindow, WindowManager, WindowShell};
use crate::platform::prompt_for_save_path;
use crate::ui::kit::text_buffer::TextInputBuffers;

enum Exit {
    Quit,
    RestartForUpdate(u64),
}

enum Closing {
    Window,
    Application(Exit, BTreeSet<u64>),
}

fn revisions(buffers: &TextInputBuffers) -> BTreeSet<u64> {
    buffers
        .pending_drafts()
        .map(|(revision, _)| revision)
        .collect()
}

fn export_text(buffers: &TextInputBuffers) -> String {
    let mut drafts = buffers.pending_drafts().collect::<Vec<_>>();
    drafts.sort_unstable_by_key(|(revision, _)| *revision);
    drafts
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

impl WindowManager {
    pub(crate) fn request_quit(cx: &mut App) {
        Self::check_quit(Exit::Quit, BTreeSet::new(), cx);
    }

    pub(super) fn request_update_restart(source_id: u64, approved: BTreeSet<u64>, cx: &mut App) {
        Self::check_quit(Exit::RestartForUpdate(source_id), approved, cx);
    }

    pub(super) fn unapproved_drafts(approved: &BTreeSet<u64>, cx: &App) -> Option<ManagedWindow> {
        Self::live_windows(cx).into_iter().find(|win| {
            win.shell.upgrade().is_some_and(|shell| {
                let shell = shell.read(cx);
                let inputs = &shell.text_inputs;
                shell.unsaved_document().is_some()
                    || inputs.draft_prompt_pending
                    || inputs
                        .pending_drafts()
                        .any(|(revision, _)| !approved.contains(&revision))
            })
        })
    }

    // A menu or shortcut may run inside a WindowShell update. Defer before
    // reading any entities, and never close a sibling if a later prompt cancels.
    fn check_quit(exit: Exit, approved: BTreeSet<u64>, cx: &mut App) {
        cx.defer(move |cx| {
            // Plugin documents keep their own per-document prompt.
            for win in Self::live_windows(cx) {
                if let Some(shell) = win.shell.upgrade()
                    && shell.update(cx, |this, cx| this.guard_documents(cx))
                {
                    let _ = win
                        .handle
                        .update(cx, |_, window, _| window.activate_window());
                    return;
                }
            }
            if let Some(win) = Self::unapproved_drafts(&approved, cx) {
                let Some(shell) = win.shell.upgrade() else {
                    return;
                };
                if !shell.read(cx).text_inputs.draft_prompt_pending {
                    let _ = win.handle.update(cx, |_, window, cx| {
                        window.activate_window();
                        shell.update(cx, |this, cx| {
                            this.prompt_drafts(Closing::Application(exit, approved), window, cx)
                        });
                    });
                }
                return;
            }
            match exit {
                Exit::Quit => cx.quit(),
                Exit::RestartForUpdate(source_id) => {
                    Self::apply_ready_update_and_restart(source_id, approved, cx)
                }
            }
        });
    }
}

impl WindowShell {
    /// Both the native close callback and Iris' own close commands use this guard.
    pub(in crate::ui) fn defer_close_for_drafts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.text_inputs.draft_prompt_pending || self.guard_documents(cx) {
            return true;
        }
        if self.text_inputs.pending_drafts().next().is_none() {
            return false;
        }
        self.prompt_drafts(Closing::Window, window, cx);
        true
    }

    fn prompt_drafts(&mut self, intent: Closing, window: &mut Window, cx: &mut Context<Self>) {
        self.text_inputs.draft_prompt_pending = true;
        let original = revisions(&self.text_inputs);
        let loc = self.ui_locale();
        let prompt = window.prompt(
            PromptLevel::Warning,
            loc.pick("此窗口还有未保存的草稿", "This window has unsaved drafts"),
            Some(loc.pick(
                "保存为本地纯文本，仅包含草稿正文。复制后窗口将保持打开。",
                "Save draft text locally without attachments. Copy keeps the window open.",
            )),
            &[
                PromptButton::ok(loc.pick("保存为…", "Save As…")),
                PromptButton::new(loc.pick("放弃", "Discard")),
                PromptButton::cancel(loc.pick("继续编辑", "Keep editing")),
                PromptButton::new(loc.pick("复制草稿", "Copy drafts")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let choice = prompt.await.ok();
            let _ = this.update_in(cx, |this, window, cx| {
                this.text_inputs.draft_prompt_pending = false;
                if revisions(&this.text_inputs) != original {
                    this.show_toast(
                        loc.pick(
                            "草稿已更改，窗口已保留",
                            "Drafts changed. Window kept open.",
                        ),
                        cx,
                    );
                    return;
                }
                match choice {
                    Some(0) if this.settings().privacy_mode => {
                        this.show_error_toast(
                            loc.pick(
                                "隐私模式无法写入草稿，可选择复制草稿",
                                "Saving is disabled in privacy mode. You can copy the drafts.",
                            ),
                            cx,
                        );
                    }
                    Some(0) => this.save_drafts(intent, original, window, cx),
                    Some(1) => this.finish_draft_close(intent, original, window, cx),
                    Some(3) => cx.write_to_clipboard(ClipboardItem::new_string(export_text(
                        &this.text_inputs,
                    ))),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn save_drafts(
        &mut self,
        intent: Closing,
        original: BTreeSet<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.text_inputs.draft_prompt_pending = true;
        let dir = self.app.default_playlist_export_dir();
        let rx = prompt_for_save_path(cx, &dir, "Iris-Drafts.txt");
        let epoch = self.app.privacy_epoch();
        cx.spawn_in(window, async move |this, cx| {
            let path = match super::super::await_save_dialog(&dir, rx, || {
                cx.update(|_, cx| {
                    prompt_for_save_path(cx, std::path::Path::new(""), "Iris-Drafts.txt")
                })
                .ok()
            })
            .await
            {
                Ok(Some(path)) => path,
                Ok(None) => {
                    let _ =
                        this.update(cx, |this, _| this.text_inputs.draft_prompt_pending = false);
                    return;
                }
                Err(_) => {
                    let _ = this.update(cx, |this, cx| {
                        this.text_inputs.draft_prompt_pending = false;
                        this.show_error_toast(
                            this.ui_locale().pick(
                                "无法打开保存文件对话框，草稿已保留",
                                "Could not open save dialog. Drafts kept.",
                            ),
                            cx,
                        );
                    });
                    return;
                }
            };
            let Ok(Some(text)) = this.update(cx, |this, cx| {
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
                    || this.settings().privacy_mode
                    || this.app.privacy_epoch() != epoch
                    || revisions(&this.text_inputs) != original
                {
                    this.text_inputs.draft_prompt_pending = false;
                    this.show_error_toast(
                        this.ui_locale().pick(
                            "未保存草稿，请检查隐私模式并使用 .txt 文件",
                            "Drafts kept. Check privacy mode and use a .txt file.",
                        ),
                        cx,
                    );
                    return None;
                }
                Some(export_text(&this.text_inputs))
            }) else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(
                    async move { iris_core::fs_util::atomic_write_private(&path, text.as_bytes()) },
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.text_inputs.draft_prompt_pending = false;
                if result.is_err() {
                    this.show_error_toast(
                        this.ui_locale().pick(
                            "保存失败，草稿已保留，可选择复制草稿",
                            "Save failed. Drafts kept. You can copy them.",
                        ),
                        cx,
                    );
                    return;
                }
                this.finish_draft_close(intent, original, window, cx);
            });
        })
        .detach();
    }

    fn finish_draft_close(
        &mut self,
        intent: Closing,
        original: BTreeSet<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A plugin document may have been edited while the prompt was open.
        if self.guard_documents(cx) {
            return;
        }
        if revisions(&self.text_inputs) != original {
            self.show_toast(
                self.ui_locale().pick(
                    "草稿已更改，窗口已保留",
                    "Drafts changed. Window kept open.",
                ),
                cx,
            );
            return;
        }
        match intent {
            Closing::Window => {
                self.prepare_window_close(window, cx);
                window.remove_window();
            }
            Closing::Application(exit, mut approved) => {
                approved.extend(original);
                WindowManager::check_quit(exit, approved, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kit::text_buffer::{TextInputState, text_area_key};

    #[test]
    fn multiline_close_retains_revoked_text_locally_and_rechecks_every_edit() {
        let mut buffers = TextInputBuffers::default();
        let key = text_area_key("plugin", None, "reply", "user");
        buffers.bind_text_area_owner("plugin", "install-a");
        buffers.ensure_text_area(&key, "");
        buffers
            .form_fields
            .insert("password".into(), TextInputState::with_text("secret"));
        buffers.ensure_text_area("devtools:control-preview:area", "");
        buffers
            .form_fields
            .get_mut("devtools:control-preview:area")
            .unwrap()
            .insert_paste("preview");
        assert!(revisions(&buffers).is_empty());
        buffers
            .form_fields
            .get_mut(&key)
            .unwrap()
            .insert_paste("draft\n一");
        let original = revisions(&buffers);
        buffers.retain_enabled_sidebar_fields(|_| false);
        assert_eq!(original, revisions(&buffers));
        assert!(!buffers.form_fields.contains_key(&key));
        buffers.bind_text_area_owner("plugin", "install-b");
        buffers.ensure_text_area(&key, "");
        assert!(buffers.form_fields[&key].is_empty());
        buffers
            .form_fields
            .get_mut(&key)
            .unwrap()
            .insert_paste("draft two");
        assert_ne!(original, revisions(&buffers));
        assert_eq!(export_text(&buffers), "draft\n一\n\n---\n\ndraft two");
    }
}
