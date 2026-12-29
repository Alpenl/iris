//! Drafts belong to one window. Never pass them to another window or to a
//! replacement plugin, even if it chose exactly the same target identifiers.

use crate::ui::{draft::Dialog, strings::feedback};
use iris_core::locale::UiLocale;
use std::collections::BTreeSet;

use gpui::{App, ClipboardItem, Context, Window};

use super::{ManagedWindow, WindowManager, WindowShell};
use crate::platform::prompt_for_save_path;
use crate::ui::kit::text_buffer::TextInputBuffers;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Exit {
    Quit,
    RestartForUpdate(u64),
}

#[derive(Clone)]
pub(in crate::ui) enum Closing {
    Window,
    Application(Exit, BTreeSet<u64>),
}

impl Closing {
    fn labels(&self, loc: UiLocale) -> (&'static str, &'static str) {
        match self {
            Self::Window => (
                loc.pick("关窗前保存草稿", "Save drafts before closing"),
                loc.pick(
                    "这个窗口里有草稿没保存，关掉就没了。",
                    "Closing this window will discard its unsaved drafts.",
                ),
            ),
            Self::Application(Exit::Quit, _) => (
                loc.pick("退出前保存草稿", "Save drafts before quitting"),
                loc.pick(
                    "有草稿没保存，退出就没了。",
                    "Quitting Iris will discard unsaved drafts.",
                ),
            ),
            Self::Application(Exit::RestartForUpdate(_), _) => (
                loc.pick("更新前保存草稿", "Save drafts before updating"),
                loc.pick(
                    "有草稿没保存，重启就没了。",
                    "Restarting Iris will discard unsaved drafts.",
                ),
            ),
        }
    }

    /// Resume only the operation that asked. Re-enter all guards, including
    /// edits made in another window while the document save was in flight.
    pub(in crate::ui) fn resume(self, shell: &WindowShell, cx: &mut Context<WindowShell>) {
        match self {
            Self::Window => shell.defer_on_player_window(cx, |s, w, cx| s.close_window(w, cx)),
            Self::Application(exit, approved) => WindowManager::check_quit(exit, approved, cx),
        }
    }
}

fn revisions(buffers: &TextInputBuffers) -> BTreeSet<u64> {
    buffers
        .pending_drafts()
        .map(|(revision, _)| revision)
        .collect()
}

fn export_allowed(
    path: &std::path::Path,
    private: bool,
    opened_epoch: u64,
    current_epoch: u64,
    original: &BTreeSet<u64>,
    buffers: &TextInputBuffers,
) -> bool {
    !private
        && opened_epoch == current_epoch
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
        && !original.is_empty()
        && revisions(buffers) == *original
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
                    || shell.edited_plugin_form().is_some()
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
            let intent = Closing::Application(exit, approved.clone());
            for win in Self::live_windows(cx) {
                if let Some(shell) = win.shell.upgrade()
                    && shell.update(cx, |this, cx| this.guard_close(&intent, cx))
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
                        shell.update(cx, |this, cx| this.prompt_drafts(intent, None, cx));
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
    fn guard_close(&mut self, intent: &Closing, cx: &mut Context<Self>) -> bool {
        self.text_inputs.draft_prompt_pending
            || self.guard_documents(intent, cx)
            || self.guard_plugin_form_close(Some(intent), cx)
    }

    /// Both the native close callback and Iris' own close commands use this guard.
    pub(in crate::ui) fn defer_close_for_drafts(&mut self, cx: &mut Context<Self>) -> bool {
        if self.guard_close(&Closing::Window, cx) {
            return true;
        }
        if self.text_inputs.pending_drafts().next().is_none() {
            return false;
        }
        self.prompt_drafts(Closing::Window, None, cx);
        true
    }

    fn prompt_drafts(
        &mut self,
        intent: Closing,
        error: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let original = revisions(&self.text_inputs);
        let loc = self.ui_locale();
        let (title, message, save) = match error {
            Some(reason) => (
                loc.pick("草稿没存上", "Couldn’t save drafts"),
                reason,
                loc.pick("换个地方存", "Save elsewhere"),
            ),
            None => {
                let (title, message) = intent.labels(loc);
                (title, message, loc.pick("存成文本文件", "Save Text File"))
            }
        };
        let discard_intent = intent.clone();
        let discard_revisions = original.clone();
        let copy_revisions = original.clone();
        let mut dialog = Dialog::new(loc, title, message, save, move |s, w, cx| {
            s.on_player_window(Some(w), cx, move |s, w, cx| {
                if revisions(&s.text_inputs) != original {
                    s.show_toast(feedback::draft_changed_keep_open(loc), cx);
                } else if s.settings().privacy_mode {
                    s.show_error_toast(feedback::drafts_private(loc), cx);
                } else if !s.text_inputs.draft_prompt_pending && !s.has_document_confirmation() {
                    s.save_drafts(intent, original, w, cx);
                }
            });
        })
        .with_discard(loc, move |s, w, cx| {
            s.on_player_window(Some(w), cx, move |s, w, cx| {
                s.finish_draft_close(discard_intent, discard_revisions, w, cx);
            });
        });
        let visible = self
            .text_inputs
            .form_fields
            .iter()
            .filter_map(|(key, field)| {
                let revision = field.draft.as_ref()?.revision;
                (copy_revisions.contains(&revision) && self.is_form_key_visible(key))
                    .then_some(revision)
            })
            .count();
        if visible < copy_revisions.len() {
            dialog = dialog.with_recovery_copy(move |s, _, cx| {
                if revisions(&s.text_inputs) == copy_revisions {
                    cx.write_to_clipboard(ClipboardItem::new_string(export_text(&s.text_inputs)));
                    s.show_toast(feedback::copied(loc), cx);
                } else {
                    s.show_toast(feedback::draft_changed_keep_open(loc), cx);
                }
            });
        }
        self.show_draft_dialog(dialog, cx);
    }

    fn draft_save_error(
        &mut self,
        intent: Closing,
        original: &BTreeSet<u64>,
        reason: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.text_inputs.draft_prompt_pending = false;
        if revisions(&self.text_inputs) != *original {
            self.show_toast(feedback::draft_changed_keep_open(self.ui_locale()), cx);
        } else if self.prompt_covers_forms() {
            self.show_error_toast(reason, cx);
        } else {
            self.prompt_drafts(intent, Some(reason), cx);
        }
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
                        this.draft_save_error(
                            intent,
                            &original,
                            feedback::draft_dialog_failed(this.ui_locale()),
                            cx,
                        );
                    });
                    return;
                }
            };
            let Ok(Some(text)) = this.update(cx, |this, cx| {
                if !export_allowed(
                    &path,
                    this.settings().privacy_mode,
                    epoch,
                    this.app.privacy_epoch(),
                    &original,
                    &this.text_inputs,
                ) {
                    this.draft_save_error(
                        intent.clone(),
                        &original,
                        feedback::draft_save_restricted(this.ui_locale()),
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
                if result.is_err() {
                    this.draft_save_error(
                        intent,
                        &original,
                        feedback::draft_save_failed(this.ui_locale()),
                        cx,
                    );
                    return;
                }
                this.text_inputs.draft_prompt_pending = false;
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
        if revisions(&self.text_inputs) != original {
            self.show_toast(feedback::draft_changed_keep_open(self.ui_locale()), cx);
            return;
        }
        // A plugin document may have been edited during the file picker.
        if self.guard_close(&intent, cx) {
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
    fn close_quit_and_update_have_distinct_prompts_in_both_languages() {
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let titles = [
                Closing::Window,
                Closing::Application(Exit::Quit, BTreeSet::new()),
                Closing::Application(Exit::RestartForUpdate(7), BTreeSet::new()),
            ]
            .map(|intent| intent.labels(loc).0);
            assert_eq!(BTreeSet::from(titles).len(), 3);
        }
    }

    #[test]
    fn save_rechecks_privacy_extension_and_revision_without_mutating_the_draft() {
        let mut buffers = TextInputBuffers::default();
        let key = text_area_key("plugin", Some("form"), "reply", "a");
        buffers.bind_text_area_owner("plugin", "owner");
        buffers.ensure_text_area(&key, "");
        buffers
            .form_fields
            .get_mut(&key)
            .unwrap()
            .insert_paste("draft");
        let original = revisions(&buffers);
        let allowed = |name: &str, private, epoch, buffers: &TextInputBuffers| {
            export_allowed(
                std::path::Path::new(name),
                private,
                1,
                epoch,
                &original,
                buffers,
            )
        };
        assert!(allowed("note.TXT", false, 1, &buffers));
        assert!(!allowed("note.txt.exe", false, 1, &buffers));
        assert!(!allowed("note.txt", true, 1, &buffers));
        assert!(!allowed("note.txt", false, 2, &buffers));
        buffers
            .form_fields
            .get_mut(&key)
            .unwrap()
            .insert_paste(" two");
        assert!(!allowed("note.txt", false, 1, &buffers));
        assert_eq!(export_text(&buffers), "draft two");
    }

    #[test]
    fn approvals_do_not_cover_a_new_edit_or_a_sibling_window() {
        let key = text_area_key("p", None, "message", "a");
        let mut first = TextInputBuffers::default();
        let mut sibling = TextInputBuffers::default();
        for buffers in [&mut first, &mut sibling] {
            buffers.bind_text_area_owner("p", "owner");
            buffers.ensure_text_area(&key, "");
            buffers
                .form_fields
                .get_mut(&key)
                .unwrap()
                .insert_paste("same");
        }
        let approved = revisions(&first);
        assert_eq!(approved.len(), 1);
        assert!(approved.is_disjoint(&revisions(&sibling)));
        first
            .form_fields
            .get_mut(&key)
            .unwrap()
            .insert_paste(" edit");
        assert!(approved.is_disjoint(&revisions(&first)));
        assert_eq!(export_text(&first), "same edit");
    }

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
