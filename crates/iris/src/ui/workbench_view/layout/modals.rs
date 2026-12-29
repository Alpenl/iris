//! Single-source-of-truth priority stack (`TrustedModalStack`) and `"graphite"`-themed
//! host-trusted modal renderers for custom workbenches and automation guards.
//!
//! Security invariant: trusted host consent modals ALWAYS resolve built-in `"graphite"`
//! tokens (NEVER the active plugin theme!), and visual rendering, `Esc` dismissal, and
//! `Enter` confirmation ALL dispatch strictly against `trusted_modals.top()`.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement, SharedString, Styled, Window,
    div, px,
};
use iris_api::v2::SubtitleTransferMode;
use iris_app::{PresetSwitchPrompt, PresetSwitchRequest};
use iris_core::locale::UiLocale;
use iris_core::ownership::{AutomationOwner, ControlledStateKey};

use super::super::super::kit::{
    Button,
    modal::{ModalCallback, ModalShellSpec, trusted_modal_shell},
    stable_ui_hash, surface_card, text_label, vstack,
};
use super::super::super::plugin_runtime::meta_field as meta_line;
use super::super::super::views::model_listener;
use super::super::super::{WindowShell, WorkbenchInput, state::ActiveOverlayLayer};
use super::super::{EntryPopup, SubtitlePicker, SubtitleTransferPromptState, TARGET_LANGUAGES};
use crate::theme::{ThemeFonts, ThemeTokens};
use gpui::{InteractiveElement, StatefulInteractiveElement, prelude::FluentBuilder};

/// Priority rank of a host-trusted workbench modal.
/// Ordering matches visual Z-order, `Esc`, and `Enter` in strict lockstep:
/// `AutomationConflict > SubtitleTransfer > WorkbenchConsent > PresetStreamGuard`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::ui) enum TrustedModalKind {
    PresetStreamGuard = 0,
    WorkbenchConsent = 1,
    SubtitleTransfer = 2,
    AutomationConflict = 3,
}

/// One pending host-trusted modal entry managed by [`TrustedModalStack`].
#[derive(Clone, Debug)]
pub(in crate::ui) enum TrustedModal {
    AutomationConflict {
        request: u64,
        key: ControlledStateKey,
        active_owner: AutomationOwner,
        challenger: AutomationOwner,
    },
    SubtitleTransfer(SubtitleTransferPromptState),
    WorkbenchConsent(Box<iris_app::WorkbenchConsentPrompt>),
    PresetStreamGuard(Arc<PresetSwitchPrompt>),
}

impl TrustedModal {
    #[cfg(test)]
    pub(in crate::ui) fn sample_preset_guard(plugins: &[&str]) -> Self {
        Self::PresetStreamGuard(Arc::new(PresetSwitchPrompt {
            request: PresetSwitchRequest::Activate("p1".into()),
            target_name: "P1".into(),
            changed: false,
            streams: plugins
                .iter()
                .enumerate()
                .map(|(i, pid)| (i as u64, (*pid).to_owned()))
                .collect(),
        }))
    }

    pub(in crate::ui) const fn kind(&self) -> TrustedModalKind {
        match self {
            Self::AutomationConflict { .. } => TrustedModalKind::AutomationConflict,
            Self::SubtitleTransfer(_) => TrustedModalKind::SubtitleTransfer,
            Self::WorkbenchConsent(_) => TrustedModalKind::WorkbenchConsent,
            Self::PresetStreamGuard(_) => TrustedModalKind::PresetStreamGuard,
        }
    }

    fn is_media_scoped(&self) -> bool {
        matches!(
            self,
            Self::AutomationConflict { .. } | Self::SubtitleTransfer(_)
        )
    }

    fn is_workbench_scoped(&self) -> bool {
        matches!(self, Self::WorkbenchConsent(_) | Self::SubtitleTransfer(_))
    }

    fn should_keep_for_plugin(&self, keep_plugin: &mut impl FnMut(&str) -> bool) -> bool {
        match self {
            Self::WorkbenchConsent(prompt) => keep_plugin(&prompt.plugin_id),
            Self::PresetStreamGuard(prompt) => {
                prompt.affected().iter().all(|(_, pid)| keep_plugin(pid))
            }
            Self::SubtitleTransfer(prompt) => !prompt.involves_any(|pid| !keep_plugin(pid)),
            Self::AutomationConflict {
                active_owner,
                challenger,
                ..
            } => keep_plugin(&active_owner.plugin_id) && keep_plugin(&challenger.plugin_id),
        }
    }
}

/// Prioritized, deduplicated stack of host-trusted workbench modals.
///
/// Entries are unique per kind (per control key for conflicts) and sorted by priority so
/// [`TrustedModalStack::top`] is ALWAYS the single visually topmost modal and the sole
/// target of `Esc` and `Enter` handling.
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct TrustedModalStack {
    // Replacing a request always creates a new input owner. Covering it
    // with another prompt leaves its identity and priority intact.
    entries: Vec<(u64, TrustedModal)>,
    last_session: u64,
}

impl TrustedModalStack {
    pub(in crate::ui) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(in crate::ui) fn top(&self) -> Option<&TrustedModal> {
        self.entries.last().map(|(_, modal)| modal)
    }

    pub(in crate::ui) fn top_kind(&self) -> Option<TrustedModalKind> {
        self.top().map(TrustedModal::kind)
    }

    #[cfg(any(debug_assertions, feature = "devtools", test))]
    pub(in crate::ui) fn has(&self, kind: TrustedModalKind) -> bool {
        self.entries.iter().any(|(_, entry)| entry.kind() == kind)
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn has_workbench_consent(&self) -> bool {
        self.has(TrustedModalKind::WorkbenchConsent)
    }

    /// Inserts or replaces the entry for `modal.kind()`, preserving strict priority order.
    pub(in crate::ui) fn push(&mut self, modal: TrustedModal) {
        let kind = modal.kind();
        self.entries.retain(|(_, entry)| match (entry, &modal) {
            (
                TrustedModal::AutomationConflict { key: a, .. },
                TrustedModal::AutomationConflict { key: b, .. },
            ) => a != b,
            _ => entry.kind() != kind,
        });
        let session = self.next_session();
        self.entries.push((session, modal));
        self.entries.sort_by_key(|(_, modal)| modal.kind());
    }

    pub(in crate::ui::workbench_view) fn next_session(&mut self) -> u64 {
        self.last_session = self.last_session.wrapping_add(1);
        self.last_session
    }

    pub(in crate::ui) fn remove_kind(&mut self, kind: TrustedModalKind) -> Option<TrustedModal> {
        let pos = self
            .entries
            .iter()
            .rposition(|(_, entry)| entry.kind() == kind)?;
        Some(self.entries.remove(pos).1)
    }

    pub(in crate::ui) fn subtitle_transfer(&self) -> Option<&SubtitleTransferPromptState> {
        self.entries.iter().find_map(|(_, entry)| match entry {
            TrustedModal::SubtitleTransfer(state) => Some(state),
            _ => None,
        })
    }

    pub(in crate::ui) fn subtitle_transfer_mut(
        &mut self,
    ) -> Option<&mut SubtitleTransferPromptState> {
        self.entries.iter_mut().find_map(|(_, entry)| match entry {
            TrustedModal::SubtitleTransfer(state) => Some(state),
            _ => None,
        })
    }

    fn take_matching<T>(
        &mut self,
        kind: TrustedModalKind,
        extract: impl FnOnce(TrustedModal) -> Option<T>,
    ) -> Option<T> {
        extract(self.remove_kind(kind)?)
    }

    pub(in crate::ui) fn take_subtitle_transfer(&mut self) -> Option<SubtitleTransferPromptState> {
        self.take_matching(TrustedModalKind::SubtitleTransfer, |m| match m {
            TrustedModal::SubtitleTransfer(state) => Some(state),
            _ => None,
        })
    }

    pub(in crate::ui) fn take_workbench_consent(
        &mut self,
    ) -> Option<Box<iris_app::WorkbenchConsentPrompt>> {
        self.take_matching(TrustedModalKind::WorkbenchConsent, |m| match m {
            TrustedModal::WorkbenchConsent(prompt) => Some(prompt),
            _ => None,
        })
    }

    fn displayed(&self) -> Option<WorkbenchInput> {
        let (session, prompt) = self.entries.last()?;
        let (route, language) = match prompt {
            TrustedModal::SubtitleTransfer(sub) => (sub.selected, sub.target_lang),
            _ => (None, None),
        };
        Some(WorkbenchInput::Prompt {
            session: *session,
            route,
            language,
        })
    }

    pub(in crate::ui) fn has_preset_stream_guard(&self, prompt: &Arc<PresetSwitchPrompt>) -> bool {
        self.entries.iter().any(|(_, entry)| {
            matches!(entry, TrustedModal::PresetStreamGuard(current) if Arc::ptr_eq(current, prompt))
        })
    }

    pub(in crate::ui) fn take_preset_stream_guard(&mut self) -> Option<Arc<PresetSwitchPrompt>> {
        if self.top_kind() != Some(TrustedModalKind::PresetStreamGuard) {
            return None;
        }
        self.take_matching(TrustedModalKind::PresetStreamGuard, |m| match m {
            TrustedModal::PresetStreamGuard(prompt) => Some(prompt),
            _ => None,
        })
    }

    pub(in crate::ui) fn take_automation_conflict(
        &mut self,
    ) -> Option<(ControlledStateKey, u64, AutomationOwner)> {
        self.take_matching(TrustedModalKind::AutomationConflict, |m| match m {
            TrustedModal::AutomationConflict {
                key,
                request,
                challenger,
                ..
            } => Some((key, request, challenger)),
            _ => None,
        })
    }

    pub(in crate::ui) fn retain_pending_conflicts(
        &mut self,
        pending: impl Fn(ControlledStateKey) -> Option<u64>,
    ) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(_, modal)| match modal {
            TrustedModal::AutomationConflict { key, request, .. } => {
                pending(*key) == Some(*request)
            }
            _ => true,
        });
        self.entries.len() != before
    }

    pub(in crate::ui) fn clear_all(&mut self) {
        self.entries.clear();
    }

    /// Removes media-scoped modals (`AutomationConflict`, `SubtitleTransfer`), returning
    /// `true` if any modal was dismissed.
    pub(in crate::ui) fn clear_media_scoped(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(_, entry)| !entry.is_media_scoped());
        self.entries.len() != before
    }

    /// Removes workbench-scoped modals (`WorkbenchConsent`, `SubtitleTransfer`).
    pub(in crate::ui) fn clear_workbench_scoped(&mut self) {
        self.entries
            .retain(|(_, entry)| !entry.is_workbench_scoped());
    }

    /// Drops any modal referencing a plugin for which `keep_plugin(pid)` returns `false`.
    pub(in crate::ui) fn prune_for_plugin(
        &mut self,
        mut keep_plugin: impl FnMut(&str) -> bool,
    ) -> Option<Arc<PresetSwitchPrompt>> {
        let mut dismissed = None;
        self.entries.retain(|(_, entry)| {
            let keep = entry.should_keep_for_plugin(&mut keep_plugin);
            if !keep && let TrustedModal::PresetStreamGuard(prompt) = entry {
                dismissed = Some(Arc::clone(prompt));
            }
            keep
        });
        dismissed
    }

    /// Drops prompts whose plugin digest or installation changed.
    pub(in crate::ui) fn retain_matching_identities(
        &mut self,
        mut has_workbench_digest: impl FnMut(&str, [u8; 32]) -> bool,
        mut has_plugin_identity: impl FnMut(&str, &str, [u8; 32]) -> bool,
    ) {
        self.entries.retain(|(_, entry)| match entry {
            TrustedModal::WorkbenchConsent(prompt) => {
                has_workbench_digest(&prompt.plugin_id, prompt.content_digest)
            }
            TrustedModal::SubtitleTransfer(prompt) => {
                prompt.all_routes_match(|pid, inst, dig| has_plugin_identity(pid, inst, dig))
            }
            TrustedModal::AutomationConflict {
                active_owner,
                challenger,
                ..
            } => [active_owner, challenger].into_iter().all(|owner| {
                owner
                    .installation
                    .as_deref()
                    .is_some_and(|(id, digest)| has_plugin_identity(&owner.plugin_id, id, *digest))
            }),
            TrustedModal::PresetStreamGuard(_) => true,
        });
    }
}

struct ModalChrome {
    owner: WorkbenchInput,
    loc: UiLocale,
    tokens: ThemeTokens,
    mono_font: SharedString,
    scrim_top: gpui::Pixels,
    width: f32,
    max_height: f32,
}

impl WindowShell {
    pub(in crate::ui) fn workbench_input(&self) -> Option<WorkbenchInput> {
        match self.top_overlay_layer()? {
            ActiveOverlayLayer::TrustedWorkbenchModal => self.trusted_modals.displayed(),
            ActiveOverlayLayer::WorkbenchEntryMenu => {
                let popup = self.workbench_ui.entry_menu.as_ref()?;
                Some(WorkbenchInput::Entry {
                    session: popup.session,
                    selected: popup.menu.selected,
                })
            }
            _ => None,
        }
    }
}

impl WorkbenchInput {
    fn bind(
        self,
        action: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
    ) -> ModalCallback<WindowShell> {
        Rc::new(move |this, window, cx| {
            if this.workbench_input() == Some(self) {
                action(this, window, cx);
            }
        })
    }
}

impl ModalChrome {
    fn dialog(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        labels: (impl Into<SharedString>, impl Into<SharedString>),
        body: impl IntoElement,
        cancel: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
        submit: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
    ) -> ModalShellSpec<WindowShell> {
        let session = match self.owner {
            WorkbenchInput::Prompt { session, .. } | WorkbenchInput::Entry { session, .. } => {
                session
            }
        };
        let mut spec = ModalShellSpec::dialog(
            id,
            title,
            self.scrim_top,
            self.width,
            self.max_height,
            labels.0,
            labels.1,
            body.into_any_element(),
            self.owner.bind(cancel),
            self.owner.bind(submit),
        )
        .with_session_key(session);
        // A new choice cancels an old submit press, not the body's scroll position.
        if let Some(footer) = &mut spec.footer {
            footer.submit_key = Some(stable_ui_hash(self.owner));
        }
        spec
    }
}

/// Renders ONLY the visually topmost host-trusted modal (`trusted_modals.top()`, falling back
/// to `workbench_ui.entry_menu` when the stack is empty) using built-in `"graphite"` tokens.
pub(in crate::ui) fn render_trusted_workbench_modals(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let vp = window.viewport_size();
    let scrim_top_px = m.modal_scrim_top(ThemeTokens::of(cx));
    let scrim_top = f32::from(scrim_top_px);
    let builtin_fonts = ThemeFonts::builtin();
    let chrome = ModalChrome {
        owner: m.workbench_input()?,
        loc: m.ui_locale(),
        // Security invariant: trusted host consent modals ALWAYS use built-in "graphite"
        // tokens and built-in fonts (never plugin themes or plugin bundled fonts).
        tokens: ThemeTokens::resolve_scaled("graphite", None, m.settings().ui_size),
        mono_font: builtin_fonts.mono,
        scrim_top: scrim_top_px,
        width: (f32::from(vp.width) - 24.).clamp(0., 600.),
        max_height: (f32::from(vp.height) - scrim_top - 24.).clamp(0., 580.),
    };

    let spec = match m.trusted_modals.top() {
        Some(TrustedModal::AutomationConflict {
            key,
            request,
            active_owner,
            challenger,
        }) => {
            render_automation_conflict_modal(m, *key, *request, active_owner, challenger, &chrome)
        }
        Some(TrustedModal::SubtitleTransfer(sub)) => {
            render_subtitle_transfer_modal(model, sub, &chrome, cx)
        }
        Some(TrustedModal::WorkbenchConsent(prompt)) => {
            render_workbench_consent_modal(prompt, &chrome)
        }
        Some(TrustedModal::PresetStreamGuard(prompt)) => {
            render_preset_stream_guard_modal(m, prompt, &chrome)
        }
        None => {
            return Some(render_entry_menu(
                model,
                m.workbench_ui.entry_menu.as_ref()?,
                &chrome,
                window,
                cx,
            ));
        }
    };
    Some(trusted_modal_shell(model, spec, chrome.tokens, cx))
}

fn preset_interruption(
    prompt: &PresetSwitchPrompt,
    current: u64,
    loc: UiLocale,
    display_name: impl Fn(&str) -> String,
) -> (String, String) {
    use PresetSwitchRequest as Request;
    let name = match &prompt.request {
        Request::Duplicate { name, .. } => name,
        _ => &prompt.target_name,
    };
    if prompt.affected().is_empty() {
        let title = match (&prompt.request, loc) {
            (Request::Delete(_), UiLocale::ZhHans) => format!("删除预设「{name}」"),
            (Request::Delete(_), UiLocale::En) => format!("Delete preset “{name}”"),
            (Request::Save { .. }, UiLocale::ZhHans) => format!("保存并换到「{name}」"),
            (Request::Save { .. }, UiLocale::En) => format!("Save and switch to “{name}”"),
            (Request::Duplicate { .. }, UiLocale::ZhHans) => format!("创建并换到副本「{name}」"),
            (Request::Duplicate { .. }, UiLocale::En) => format!("Create and switch to “{name}”"),
            (_, UiLocale::ZhHans) => format!("换到「{name}」"),
            (_, UiLocale::En) => format!("Switch to “{name}”"),
        };
        let description = if matches!(prompt.request, Request::Delete(_)) {
            loc.pick("删掉后不能恢复。", "You can’t undo this.")
        } else {
            loc.pick(
                "现在切换不会中断播放。",
                "Switching now won’t interrupt playback.",
            )
        };
        return (title, description.to_owned());
    }
    let title = match (&prompt.request, loc) {
        (Request::Delete(_), UiLocale::ZhHans) => format!("删除「{name}」"),
        (Request::Delete(_), UiLocale::En) => format!("Delete “{name}”"),
        (Request::Save { .. }, UiLocale::ZhHans) => format!("保存并换到「{name}」会停止播放"),
        (Request::Save { .. }, UiLocale::En) => {
            format!("Saving and switching to “{name}” will stop playback")
        }
        (Request::Duplicate { .. }, UiLocale::ZhHans) => {
            format!("创建并换到副本「{name}」会停止播放")
        }
        (Request::Duplicate { .. }, UiLocale::En) => {
            format!("Creating and switching to “{name}” will stop playback")
        }
        (_, UiLocale::ZhHans) => format!("换到「{name}」会停止播放"),
        (_, UiLocale::En) => format!("Switching to “{name}” will stop playback"),
    };
    let mut providers = Vec::new();
    let mut windows = std::collections::BTreeSet::new();
    for (window, pid) in prompt.affected() {
        windows.insert(*window);
        if !providers.contains(&pid) {
            providers.push(pid);
        }
    }
    let mut names = providers
        .iter()
        .map(|id| display_name(id))
        .collect::<Vec<_>>();
    for (i, pid) in providers.iter().enumerate() {
        if providers
            .iter()
            .any(|other| other != pid && display_name(other) == names[i])
        {
            names[i] = format!("{} ({pid})", names[i]);
        }
    }
    let names = names.join(if names.len() == 2 {
        loc.pick(" 和 ", " and ")
    } else {
        loc.pick("、", ", ")
    });
    let count = windows.len();
    let where_playing = match (loc, count, windows.contains(&current)) {
        (_, 1, true) => loc.pick("这个窗口", "this window").to_owned(),
        (_, 1, false) => loc.pick("另一个窗口", "another window").to_owned(),
        (UiLocale::ZhHans, _, _) => format!("{count} 个窗口"),
        (UiLocale::En, _, _) => format!("{count} windows"),
    };
    let description = match (&prompt.request, loc) {
        (Request::Delete(_), UiLocale::ZhHans) => {
            format!("预设删掉后不能恢复。{names} 会跟着停用，{where_playing}正在放的会停下。")
        }
        (Request::Delete(_), UiLocale::En) => {
            format!("You can’t undo this. Disabling {names} will stop playback in {where_playing}.")
        }
        (_, UiLocale::ZhHans) => format!("这个预设不开 {names}，{where_playing}正在放的会停下。"),
        (_, UiLocale::En) => {
            format!("This preset disables {names}, stopping playback in {where_playing}.")
        }
    };
    let description = if prompt.changed {
        format!(
            "{}{description}",
            loc.pick(
                "播放情况变了，请再确认。",
                "Playback changed. Please confirm again. "
            )
        )
    } else {
        description
    };
    (title, description)
}

fn render_preset_stream_guard_modal(
    m: &WindowShell,
    prompt: &PresetSwitchPrompt,
    chrome: &ModalChrome,
) -> ModalShellSpec<WindowShell> {
    let loc = chrome.loc;
    let t = chrome.tokens;
    let (title, description) =
        preset_interruption(prompt, m.plugins().window().window_id().0, loc, |pid| {
            m.plugins().display_name(pid)
        });
    let delete = matches!(prompt.request, PresetSwitchRequest::Delete(_));
    let labels = if delete {
        (loc.pick("取消", "Cancel"), loc.pick("删除", "Delete"))
    } else if prompt.affected().is_empty() {
        (loc.pick("取消", "Cancel"), loc.pick("切换", "Switch"))
    } else {
        (
            loc.pick("继续看", "Keep watching"),
            loc.pick("停止并切换", "Stop and switch"),
        )
    };
    chrome
        .dialog(
            "host-preset-stream-guard",
            title,
            labels,
            text_label(description, t.text_md, t.text),
            WindowShell::cancel_preset_stream_guard,
            WindowShell::confirm_preset_stream_guard,
        )
        .with_submit_danger(delete)
}

fn render_workbench_consent_modal(
    prompt: &iris_app::WorkbenchConsentPrompt,
    chrome: &ModalChrome,
) -> ModalShellSpec<WindowShell> {
    use iris_api::v2::Capability;
    let loc = chrome.loc;
    let t = chrome.tokens;
    let name = &prompt.plugin_name;
    let title = match loc {
        UiLocale::ZhHans => format!("换成「{name}」的界面"),
        UiLocale::En => format!("Switch to the “{name}” interface"),
    };
    let mut body = vstack(8.).w_full().min_w_0().child(text_label(
        loc.pick(
            "只换这个窗口，随时可以在标题栏换回来。",
            "Only this window changes. Switch back anytime from the title bar.",
        ),
        t.text_md,
        t.text,
    ));
    if !prompt.has_wasm_code && prompt.permissions.is_empty() {
        body = body.child(text_label(
            loc.pick(
                "它不能联网、读文件，也不会自己控制播放。",
                "It can’t access the network, read files or control playback on its own.",
            ),
            t.text_sm,
            t.text_dim,
        ));
    } else {
        body = body.child(text_label(
            loc.pick("它可以", "It can"),
            t.text_sm,
            t.text_dim,
        ));
        for &cap in &prompt.permissions {
            let label = match cap {
                Capability::ReadState => loc.pick("知道你在播放什么", "See what you’re playing"),
                Capability::ReadChapters => loc.pick("读取章节", "Read chapters"),
                _ => crate::ui::strings::chrome::capability_label(loc, cap),
            };
            body = body.child(text_label(format!("•  {label}"), t.text_md, t.text));
        }
        if !prompt.derived_scope.auxiliary_targets.is_empty() {
            body = body.child(text_label(
                loc.pick("•  打开单独的小窗口", "•  Open separate windows"),
                t.text_md,
                t.text,
            ));
        }
        if prompt.permissions.is_empty() && prompt.derived_scope.auxiliary_targets.is_empty() {
            body = body.child(text_label(
                loc.pick(
                    "•  运行沙箱代码，没有额外权限",
                    "•  Run sandboxed code without extra permissions",
                ),
                t.text_md,
                t.text,
            ));
        }
    }
    chrome.dialog(
        "host-workbench-consent",
        title,
        (
            loc.pick("不换", "Keep current"),
            loc.pick("换过去", "Switch"),
        ),
        body,
        WindowShell::cancel_custom_workbench_consent,
        WindowShell::confirm_custom_workbench_consent,
    )
}

fn render_entry_menu(
    model: &Entity<WindowShell>,
    popup: &EntryPopup,
    chrome: &ModalChrome,
    window: &Window,
    cx: &App,
) -> AnyElement {
    use crate::ui::kit::modal::{menu_backdrop, menu_panel, menu_row};
    let t = chrome.tokens;
    let owner = chrome.owner;
    let menu = &popup.menu;
    let vp = window.viewport_size();
    let width = (f32::from(vp.width) - 12.).clamp(0., 264. * t.ui_scale);
    let top = f32::from(chrome.scrim_top) + 6.;
    let height = (f32::from(vp.height) - top - 6.)
        .max(0.)
        .min((menu.choices.len() + 1) as f32 * f32::from(t.row_h) + 10.);
    let x = f32::from(popup.anchor.x).clamp(6., (f32::from(vp.width) - width - 6.).max(6.));
    let y = f32::from(popup.anchor.y).clamp(top, (f32::from(vp.height) - height - 6.).max(top));
    let mut panel = menu_panel("wb-actions", width, height, &popup.scroll, t)
        .left(px(x))
        .top(px(y))
        .track_focus(&popup.focus)
        .font_family(ThemeFonts::builtin().ui)
        .role(gpui::Role::Menu)
        .aria_label(menu.name.clone())
        .on_key_down(model_listener(
            model,
            move |shell, ev: &gpui::KeyDownEvent, _, cx| {
                if shell.workbench_input() != Some(owner) {
                    return;
                }
                let Some(popup) = shell.workbench_ui.entry_menu.as_mut() else {
                    return;
                };
                let menu = &mut popup.menu;
                let n = menu.choices.len();
                if n == 0 {
                    return;
                }
                let i = match ev.keystroke.key.as_str() {
                    "up" => menu.selected.map_or(n - 1, |i| (i + n - 1) % n),
                    "down" => menu.selected.map_or(0, |i| (i + 1) % n),
                    _ => return,
                };
                menu.selected = Some(i);
                popup.scroll.scroll_to_item(i + 1);
                shell.notify_ui(cx);
                cx.stop_propagation();
            },
        ))
        .child(
            div()
                .flex_none()
                .h(t.row_h)
                .px(px(8.))
                .flex()
                .items_center()
                .text_color(t.text_dim)
                .text_size(t.text_xs)
                .child(crate::ui::kit::ellipsis_text(menu.name.clone())),
        );
    for (i, choice) in menu.choices.iter().enumerate() {
        let glyph = choice
            .icon
            .as_deref()
            .and_then(crate::assets::Icon::from_name);
        let selected = menu.selected == Some(i);
        let choice = choice.clone();
        let activate =
            move |shell: &mut WindowShell, w: &mut Window, cx: &mut Context<WindowShell>| {
                if shell.workbench_input() == Some(owner)
                    && let Some(popup) = shell.workbench_ui.entry_menu.as_mut()
                    && popup.menu.choices.get(i) == Some(&choice)
                {
                    popup.menu.selected = Some(i);
                    shell.confirm_entry_menu(w, cx);
                }
            };
        let click = activate.clone();
        let weak = model.downgrade();
        let action = &menu.choices[i];
        panel = panel.child(
            menu_row(
                crate::ui::kit::stable_element_id("wb-entry-action", (popup.session, &action.id)),
                glyph,
                action.label.clone(),
                None,
                false,
                t,
                cx,
            )
            .role(gpui::Role::MenuItem)
            .aria_label(action.label.clone())
            .when(selected, |d| d.bg(t.hover))
            .on_click(model_listener(model, move |shell, _, w, cx| {
                click(shell, w, cx)
            }))
            .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                let _ = weak.update(cx, |shell, cx| activate(shell, w, cx));
            }),
        );
    }
    menu_backdrop("wb-entry-backdrop", model, move |shell, w, cx| {
        if shell.workbench_input() == Some(owner) {
            shell.close_entry_menu(w, cx);
        }
    })
    .occlude()
    .child(panel)
    .into_any_element()
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn probe_modal_chip<K: Copy + 'static>(
    chip: crate::ui::kit::Button,
    slot: Rc<std::cell::RefCell<Vec<super::super::ModalChipProbe<K>>>>,
    key: K,
    selected: bool,
) -> crate::ui::kit::Button {
    chip.relative().child(
        gpui::canvas(
            move |rect, window, _| {
                let bounds = rect.intersect(&window.content_mask().bounds);
                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                    slot.borrow_mut().push(super::super::ModalChipProbe {
                        key,
                        selected,
                        bounds,
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full(),
    )
}

fn render_subtitle_transfer_modal(
    model: &Entity<WindowShell>,
    sub: &SubtitleTransferPromptState,
    chrome: &ModalChrome,
    _cx: &App,
) -> ModalShellSpec<WindowShell> {
    let owner = chrome.owner;
    let loc = chrome.loc;
    let t = chrome.tokens;
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let probes = model.read(_cx).workbench_ui.probes.clone();
    let title = match loc {
        UiLocale::ZhHans => format!("翻译「{}」字幕", sub.track_label),
        UiLocale::En => format!("Translate “{}” subtitles", sub.track_label),
    };
    let mut body = vstack(6.).w_full().min_w_0();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    {
        let colors_slot = probes.modal_colors.clone();
        let window_bg_hex = crate::theme::rgba_to_hex(t.window_bg);
        let panel_hex = crate::theme::rgba_to_hex(t.panel);
        body = body.child(
            gpui::canvas(
                move |_, _, _| {
                    *colors_slot.borrow_mut() = Some((window_bg_hex.clone(), panel_hex.clone()));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size(px(0.)),
        );
    }
    let row = |id: &'static str, label: &'static str, value: String, picker| {
        let open = sub.picker == Some(picker);
        let button = Button::ghost(id, t)
            .w_full()
            .gap(px(8.))
            .justify_between()
            .border_t_1()
            .border_color(t.line)
            .aria_expanded(open)
            .aria_label(format!("{label} {value}"))
            .child(div().w(px(82.)).flex_none().child(label))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_color(t.text)
                    .child(crate::ui::kit::ellipsis_text(value)),
            )
            .child(if open { "▴" } else { "▾" });
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let button =
            button
                .relative()
                .child(probes.button("", id.into(), "subtitle_picker", false, false));
        button.on_click(model_listener(model, move |shell, _, _, cx| {
            if shell.workbench_input() == Some(owner)
                && let Some(prompt) = shell.trusted_modals.subtitle_transfer_mut()
            {
                prompt.picker = (prompt.picker != Some(picker)).then_some(picker);
                shell.notify_ui(cx);
            }
        }))
    };
    let choose = loc.pick("请选择", "Choose");
    let selected = sub.route().map_or_else(
        || choose.to_owned(),
        |route| {
            if sub
                .routes
                .iter()
                .any(|other| other.name == route.name && other.plugin_id != route.plugin_id)
            {
                format!("{} ({})", route.name, route.plugin_id)
            } else {
                route.name.clone()
            }
        },
    );
    body = body.child(row(
        "translator-picker",
        loc.pick("用哪个", "Translator"),
        selected,
        SubtitlePicker::Translator,
    ));
    let options = |id: &'static str| {
        vstack(2.)
            .id(id)
            .w_full()
            .max_h(px(200.))
            .overflow_y_scroll()
            .border_1()
            .border_color(t.line)
    };
    if sub.picker == Some(SubtitlePicker::Translator) {
        let mut list = options("translator-options");
        for (i, route) in sub.routes.iter().enumerate() {
            let selected = sub.selected == Some(i);
            let expected = route.clone();
            let destination = route
                .destination
                .as_deref()
                .unwrap_or(loc.pick("本机", "On device"));
            let label = format!("{} ({}) · {destination}", route.name, route.plugin_id);
            let button = Button::ghost(("translator", i), t)
                .w_full()
                .h(gpui::auto())
                .py(px(6.))
                .px(px(8.))
                .justify_between()
                .selected(selected)
                .child(div().flex_1().min_w_0().child(label))
                .child(if selected { "✓" } else { "" });
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let button = probe_modal_chip(button, probes.modal_routes.clone(), i, selected);
            list = list.child(
                button.on_click(model_listener(model, move |shell, _, _, cx| {
                    if shell.workbench_input() == Some(owner)
                        && let Some(prompt) = shell.trusted_modals.subtitle_transfer_mut()
                        && prompt.picker == Some(SubtitlePicker::Translator)
                        && prompt.routes.get(i) == Some(&expected)
                    {
                        prompt.selected = Some(i);
                        prompt.picker = None;
                        shell.notify_ui(cx);
                    }
                })),
            );
        }
        body = body.child(list);
    }
    let target = TARGET_LANGUAGES
        .iter()
        .find_map(|&(code, label)| (Some(code) == sub.target_lang).then_some(label))
        .unwrap_or(choose);
    body = body.child(row(
        "language-picker",
        loc.pick("翻成", "Translate to"),
        target.to_owned(),
        SubtitlePicker::Language,
    ));
    if sub.picker == Some(SubtitlePicker::Language) {
        let mut list = options("language-options");
        for (code, label) in TARGET_LANGUAGES {
            let selected = sub.target_lang == Some(code);
            let button = Button::ghost(SharedString::from(format!("translate-{code}")), t)
                .w_full()
                .px(px(8.))
                .justify_between()
                .selected(selected)
                .child(label)
                .child(if selected { "✓" } else { "" });
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let button = probe_modal_chip(button, probes.modal_languages.clone(), code, selected);
            list = list.child(
                button.on_click(model_listener(model, move |shell, _, _, cx| {
                    if shell.workbench_input() == Some(owner)
                        && let Some(prompt) = shell.trusted_modals.subtitle_transfer_mut()
                        && prompt.picker == Some(SubtitlePicker::Language)
                    {
                        prompt.target_lang = Some(code);
                        prompt.picker = None;
                        shell.notify_ui(cx);
                    }
                })),
            );
        }
        body = body.child(list);
    }
    let mut submit = loc.pick("翻译", "Translate");
    if let Some(route) = sub.route() {
        let message = match (&route.mode, &route.destination) {
            (SubtitleTransferMode::HostMediated, Some(url)) => {
                submit = loc.pick("发送并翻译", "Send and translate");
                match loc {
                    UiLocale::ZhHans => format!("整条字幕会发到 {url}，只发这一次。"),
                    UiLocale::En => {
                        format!("The entire subtitle track will be sent to {url} once.")
                    }
                }
            }
            (SubtitleTransferMode::LocalOnly, None) => loc
                .pick(
                    "在这台电脑上翻译，不联网。",
                    "Translate on this device without using the network.",
                )
                .to_owned(),
            _ => loc
                .pick("翻译地址不可用", "Translation destination unavailable")
                .to_owned(),
        };
        body = body.child(
            div()
                .border_t_1()
                .border_color(t.line)
                .pt(px(10.))
                .child(text_label(message, t.text_md, t.text)),
        );
        if let Some(note) = &route.disclosure {
            let label = loc.pick("插件说明", "Plugin disclosure");
            body = body.child(text_label(
                format!("{label} · {note}"),
                t.text_sm,
                t.text_dim,
            ));
        }
    }
    let spec = chrome
        .dialog(
            "host-subtitle-transfer-consent",
            title,
            (loc.pick("取消", "Cancel"), submit),
            body,
            WindowShell::cancel_subtitle_transfer_prompt,
            WindowShell::confirm_subtitle_transfer_prompt,
        )
        .with_submit_busy(!sub.can_submit());
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let spec = spec.with_footer_probes(probes.modal_cancel, probes.modal_submit);
    spec
}

fn render_automation_conflict_modal(
    shell: &WindowShell,
    conflict_key: ControlledStateKey,
    request: u64,
    active_owner: &AutomationOwner,
    challenger: &AutomationOwner,
    chrome: &ModalChrome,
) -> ModalShellSpec<WindowShell> {
    let loc = chrome.loc;
    let t = chrome.tokens;
    let subject = iris_app::i18n::controlled_state_key_label(loc, conflict_key);
    let title = match loc {
        UiLocale::ZhHans => format!("谁来控制{subject}"),
        UiLocale::En => format!("Who controls {subject}?"),
    };
    let active = shell.plugins().display_name(&active_owner.plugin_id);
    let next = shell.plugins().display_name(&challenger.plugin_id);
    let notice = match loc {
        UiLocale::ZhHans => format!("「{active}」正在控制{subject}，「{next}」也想控制。"),
        UiLocale::En => format!("{active} controls {subject}. {next} wants to take over."),
    };
    let identity = |owner: &AutomationOwner| match owner.rule_id.as_deref() {
        Some(id) => format!("{} / {id}", owner.plugin_id),
        None => owner.plugin_id.clone(),
    };
    let mut body = vstack(8.)
        .w_full()
        .min_w(px(0.))
        .child(text_label(notice, t.text_md, t.text));
    let (active, next) = if active == next {
        (identity(active_owner), identity(challenger))
    } else {
        (active, next)
    };
    let (keep, switch) = match loc {
        UiLocale::ZhHans => (format!("还用{active}"), format!("换成{next}")),
        UiLocale::En => (format!("Keep {active}"), format!("Switch to {next}")),
    };
    body = body.child(text_label(
        format!("{} → {}", identity(active_owner), identity(challenger)),
        t.text_sm,
        t.text_dim,
    ));
    let resolve = |owner: &AutomationOwner| {
        let owner = owner.clone();
        move |this: &mut WindowShell, window: &mut Window, cx: &mut Context<WindowShell>| {
            this.resolve_pending_automation_conflict(
                conflict_key,
                request,
                owner.clone(),
                window,
                cx,
            );
        }
    };
    chrome.dialog(
        "host-automation-conflict",
        title,
        (keep, switch),
        body,
        resolve(active_owner),
        resolve(challenger),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_counts_windows_and_distinguishes_same_named_providers() {
        let mut prompt = PresetSwitchPrompt {
            request: PresetSwitchRequest::Activate("cinema".into()),
            target_name: "Cinema".into(),
            streams: vec![(7, "a".into()), (9, "a".into()), (9, "b".into())],
            changed: false,
        };
        let (title, body) = preset_interruption(&prompt, 7, UiLocale::ZhHans, |_| "视频".into());
        assert!(title.contains("Cinema"));
        assert!(body.contains("视频 (a) 和 视频 (b)") && body.contains("2 个窗口"));
        assert_eq!(body.matches("视频 (a)").count(), 1);
        prompt.streams.truncate(1);
        prompt.request = PresetSwitchRequest::Delete("cinema".into());
        prompt.changed = true;
        let (title, body) = preset_interruption(&prompt, 9, UiLocale::En, str::to_owned);
        assert!(title.contains("Delete") && body.contains("another window"));
        assert!(body.contains("confirm again") && body.contains("undo"));
        prompt.request = PresetSwitchRequest::Duplicate {
            source_id: "cinema".into(),
            name: "Home".into(),
        };
        let (title, body) = preset_interruption(&prompt, 7, UiLocale::En, str::to_owned);
        assert!(title.contains("Home") && body.contains("this window"));
    }

    #[test]
    fn preset_guard_text_tracks_the_last_window_and_an_empty_impact() {
        let mut prompt = PresetSwitchPrompt {
            request: PresetSwitchRequest::Activate("night".into()),
            target_name: "夜间追番".into(),
            streams: vec![(7, "video".into())],
            changed: false,
        };
        let (title, body) = preset_interruption(&prompt, 7, UiLocale::ZhHans, |_| "Video".into());
        assert_eq!(title, "换到「夜间追番」会停止播放");
        assert_eq!(body, "这个预设不开 Video，这个窗口正在放的会停下。");

        prompt.streams.clear();
        let (title, body) = preset_interruption(&prompt, 7, UiLocale::ZhHans, str::to_owned);
        assert_eq!(title, "换到「夜间追番」");
        assert_eq!(body, "现在切换不会中断播放。");
        prompt.request = PresetSwitchRequest::Delete("night".into());
        let (title, body) = preset_interruption(&prompt, 7, UiLocale::En, str::to_owned);
        assert!(title.contains("Delete"));
        assert_eq!(body, "You can’t undo this.");
    }

    fn sample_consent(pid: &str) -> iris_app::WorkbenchConsentPrompt {
        iris_app::WorkbenchConsentPrompt {
            plugin_id: pid.to_owned(),
            plugin_name: pid.to_owned(),
            installation_id: format!("inst-{pid}"),
            content_digest: [3; 32],
            has_wasm_code: true,
            permissions: Default::default(),
            derived_scope: Default::default(),
            title: "Consent".into(),
            summary: String::new(),
            capabilities_lines: Vec::new(),
            boundary_guarantees: Vec::new(),
        }
    }

    fn sample_conflict(active: &str, challenger: &str) -> TrustedModal {
        TrustedModal::AutomationConflict {
            request: 1,
            key: ControlledStateKey::PlaybackSpeed,
            active_owner: AutomationOwner::new(active, "rule.1"),
            challenger: AutomationOwner::new(challenger, "rule.2"),
        }
    }

    #[test]
    fn conflicts_stack_by_control_and_only_replace_a_matching_key() {
        let mut stack = TrustedModalStack::default();
        let speed = ControlledStateKey::PlaybackSpeed;
        let aspect = ControlledStateKey::AspectRatio;
        for (key, request) in [(speed, 1), (aspect, 2), (speed, 3)] {
            stack.push(TrustedModal::AutomationConflict {
                key,
                request,
                active_owner: AutomationOwner::plugin("a"),
                challenger: AutomationOwner::plugin("b"),
            });
        }
        let mut changed = stack.clone();
        assert!(changed.retain_pending_conflicts(|key| (key == aspect).then_some(2)));
        assert_eq!(changed.take_automation_conflict().unwrap().0, aspect);
        assert!(changed.is_empty());
        let (key, id, _) = stack.take_automation_conflict().unwrap();
        assert_eq!((key, id), (speed, 3));
        let (key, id, _) = stack.take_automation_conflict().unwrap();
        assert_eq!((key, id), (aspect, 2));
        assert!(stack.is_empty());
    }

    #[test]
    fn replacing_either_package_dismisses_the_old_conflict() {
        for replaced in ["plugin.a", "plugin.b"] {
            let mut stack = TrustedModalStack::default();
            stack.push(TrustedModal::AutomationConflict {
                request: 1,
                key: ControlledStateKey::PlaybackSpeed,
                active_owner: AutomationOwner::plugin("plugin.a").for_installation("a", [1; 32]),
                challenger: AutomationOwner::new("plugin.b", "study")
                    .for_installation("b", [2; 32]),
            });
            stack.retain_matching_identities(
                |_, _| false,
                |pid, inst, digest| {
                    (pid, inst, digest) == ("plugin.a", "a", [1; 32])
                        || (pid, inst, digest) == ("plugin.b", "b", [2; 32])
                },
            );
            assert!(stack.has(TrustedModalKind::AutomationConflict));
            stack.retain_matching_identities(|_, _| false, |pid, _, _| pid != replaced);
            assert!(stack.is_empty());
        }
    }

    #[test]
    fn identical_replacement_prompts_never_inherit_a_pending_confirmation() {
        for modal in [
            sample_conflict("a", "b"),
            TrustedModal::WorkbenchConsent(Box::new(sample_consent("a"))),
            TrustedModal::SubtitleTransfer(SubtitleTransferPromptState::test_for_plugin("a")),
        ] {
            let mut stack = TrustedModalStack::default();
            stack.push(modal.clone());
            let pressed = stack.displayed().unwrap();
            stack.push(modal);
            assert_ne!(stack.displayed(), Some(pressed));
        }
    }

    #[test]
    fn preset_guard_buttons_and_keyboard_only_settle_the_displayed_request_once() {
        let mut stack = TrustedModalStack::default();
        let initial = TrustedModal::sample_preset_guard(&["a"]);
        stack.push(initial.clone());
        let TrustedModal::PresetStreamGuard(first) = initial else {
            unreachable!()
        };
        assert!(stack.has_preset_stream_guard(&first));
        let old = stack.displayed().expect("missing initial guard");
        assert_eq!(stack.displayed(), Some(old));
        stack.push(TrustedModal::sample_preset_guard(&["a", "b"]));
        assert!(!stack.has_preset_stream_guard(&first));
        let replacement = stack.displayed().expect("replacement");
        assert_ne!(old, replacement);
        stack.push(sample_conflict("a", "b"));
        assert!(stack.take_preset_stream_guard().is_none());
        assert_ne!(stack.displayed(), Some(replacement));
        stack.take_automation_conflict().unwrap();
        assert_eq!(stack.displayed(), Some(replacement));

        stack.push(sample_conflict("a", "b"));
        let covered = stack.displayed();
        // The peer reloaded the same item under a higher priority dialog.
        stack.push(TrustedModal::sample_preset_guard(&["a", "b"]));
        assert_eq!(stack.displayed(), covered);
        stack.take_automation_conflict().unwrap();
        assert_ne!(stack.displayed(), Some(replacement));
        let current = stack.take_preset_stream_guard().expect("replacement");
        assert_eq!(current.affected().len(), 2);
        assert!(!stack.has_preset_stream_guard(&current));
        assert_eq!(stack.displayed(), None);
        assert!(stack.take_preset_stream_guard().is_none());
    }

    #[test]
    fn stack_maintains_strict_priority_lockstep_for_render_escape_and_enter() {
        let mut stack = TrustedModalStack::default();
        assert_eq!(stack.top_kind(), None);

        // Push in scrambled order; `top_kind()` must strictly reflect
        // AutomationConflict > SubtitleTransfer > WorkbenchConsent > PresetStreamGuard.
        stack.push(TrustedModal::sample_preset_guard(&["plugin.p"]));
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::PresetStreamGuard));

        stack.push(TrustedModal::SubtitleTransfer(
            SubtitleTransferPromptState::test_for_plugin("plugin.sub"),
        ));
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::SubtitleTransfer));

        stack.push(TrustedModal::WorkbenchConsent(Box::new(sample_consent(
            "plugin.wb",
        ))));
        // WorkbenchConsent has lower priority than SubtitleTransfer.
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::SubtitleTransfer));

        stack.push(sample_conflict("plugin.a", "plugin.b"));
        // AutomationConflict sits visually on top; both Esc and Enter target it,
        // NEVER leaking through to SubtitleTransfer underneath.
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::AutomationConflict));

        assert!(stack.take_automation_conflict().is_some());
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::SubtitleTransfer));

        assert!(stack.take_subtitle_transfer().is_some());
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::WorkbenchConsent));

        assert!(stack.take_workbench_consent().is_some());
        assert_eq!(stack.top_kind(), Some(TrustedModalKind::PresetStreamGuard));

        assert!(stack.take_preset_stream_guard().is_some());
        assert!(stack.is_empty());
        assert_eq!(stack.top_kind(), None);
    }

    #[test]
    fn scoped_clears_only_drop_matching_modal_categories() {
        let mut stack = TrustedModalStack::default();
        stack.push(TrustedModal::sample_preset_guard(&["plugin.p"]));
        stack.push(TrustedModal::WorkbenchConsent(Box::new(sample_consent(
            "plugin.wb",
        ))));
        stack.push(TrustedModal::SubtitleTransfer(
            SubtitleTransferPromptState::test_for_plugin("plugin.sub"),
        ));
        stack.push(sample_conflict("plugin.a", "plugin.b"));

        assert!(stack.clear_media_scoped());
        assert!(!stack.has(TrustedModalKind::AutomationConflict));
        assert!(!stack.has(TrustedModalKind::SubtitleTransfer));
        assert!(stack.has(TrustedModalKind::WorkbenchConsent));
        assert!(stack.has(TrustedModalKind::PresetStreamGuard));
        assert!(!stack.clear_media_scoped());

        stack.clear_workbench_scoped();
        assert!(!stack.has(TrustedModalKind::WorkbenchConsent));
        assert!(stack.has(TrustedModalKind::PresetStreamGuard));

        stack.clear_all();
        assert!(stack.is_empty());
    }

    #[test]
    fn prune_for_plugin_clears_all_affected_modals_and_preserves_unrelated_ones() {
        let mut stack = TrustedModalStack::default();
        stack.push(TrustedModal::WorkbenchConsent(Box::new(sample_consent(
            "plugin.a",
        ))));
        stack.push(TrustedModal::sample_preset_guard(&["plugin.b", "plugin.c"]));
        stack.push(TrustedModal::SubtitleTransfer(
            SubtitleTransferPromptState::test_for_plugin("plugin.d"),
        ));
        stack.push(sample_conflict("plugin.a", "plugin.b"));

        stack.prune_for_plugin(|pid| pid != "plugin.other");
        assert!(stack.has(TrustedModalKind::WorkbenchConsent));
        assert!(stack.has(TrustedModalKind::PresetStreamGuard));
        assert!(stack.has(TrustedModalKind::SubtitleTransfer));
        assert!(stack.has(TrustedModalKind::AutomationConflict));

        stack.prune_for_plugin(|pid| pid != "plugin.b");
        assert!(stack.has(TrustedModalKind::WorkbenchConsent));
        assert!(!stack.has(TrustedModalKind::PresetStreamGuard));
        assert!(stack.has(TrustedModalKind::SubtitleTransfer));
        assert!(!stack.has(TrustedModalKind::AutomationConflict));

        stack.push(sample_conflict("plugin.a", "plugin.c"));
        stack.prune_for_plugin(|pid| pid == "plugin.c");
        assert!(stack.is_empty());
    }
}
