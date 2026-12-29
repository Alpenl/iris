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

use super::super::super::kit::form::chip_button;
use super::super::super::kit::{
    hstack,
    modal::{ModalCallback, ModalShellSpec, trusted_modal_shell},
    section_label, stable_ui_hash, surface_card, text_label, vstack,
};
use super::super::super::plugin_runtime::{format_digest_chunks, meta_field as meta_line};
use super::super::super::views::model_listener;
use super::super::super::{WindowShell, WorkbenchInput, state::ActiveOverlayLayer};
use super::super::{EntryMenu, SubtitleTransferPromptState};
use crate::theme::{ThemeFonts, ThemeTokens};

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
        self.last_session = self.last_session.wrapping_add(1);
        self.entries.push((self.last_session, modal));
        self.entries.sort_by_key(|(_, modal)| modal.kind());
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
                let menu = self.workbench_ui.entry_menu.as_ref()?;
                let target = &menu.target;
                Some(WorkbenchInput::Entry {
                    session: stable_ui_hash((
                        menu.workbench_id,
                        target.visit_id,
                        target.page_generation,
                        &target.key,
                        menu.digest,
                    )),
                    selected: menu.selected,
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
        None => render_entry_menu_modal(model, m.workbench_ui.entry_menu.as_ref()?, &chrome),
    };
    Some(trusted_modal_shell(model, spec, chrome.tokens, cx))
}

fn render_preset_stream_guard_modal(
    m: &WindowShell,
    prompt: &PresetSwitchPrompt,
    chrome: &ModalChrome,
) -> ModalShellSpec<WindowShell> {
    use super::super::super::strings::presets as p_str;
    let loc = chrome.loc;
    let t = chrome.tokens;
    let count = prompt.affected().len();
    let description = match &prompt.request {
        PresetSwitchRequest::Save { .. } => {
            p_str::stream_guard_save(loc, &prompt.target_name, count)
        }
        PresetSwitchRequest::Duplicate { name, .. } => {
            p_str::stream_guard_duplicate(loc, name, count)
        }
        PresetSwitchRequest::Delete(_) => {
            p_str::stream_guard_delete(loc, &prompt.target_name, count)
        }
        PresetSwitchRequest::Activate(_) | PresetSwitchRequest::Reapply => {
            p_str::stream_guard_desc(loc, &prompt.target_name, count)
        }
    };
    let mut body = vstack(10.)
        .w_full()
        .min_w(px(0.))
        .children(prompt.changed.then(|| {
            text_label(
                loc.pick(
                    "播放来源已变化，请核对更新后的列表。",
                    "Playback sources changed. Review the updated list.",
                ),
                t.text_sm,
                t.danger,
            )
        }))
        .child(text_label(description, t.text_md, t.text))
        .child(section_label(p_str::stream_guard_plugins_heading(loc), t));
    let mut list_card = surface_card(6., t).min_w(px(0.)).border_color(t.danger);
    for (window_id, pid) in prompt.affected() {
        let label = if *window_id == m.plugins().window().window_id().0 {
            loc.pick("当前窗口", "This window").to_owned()
        } else {
            format!("{} {window_id}", loc.pick("窗口", "Window"))
        };
        let name = m.plugins().display_name(pid);
        let item = if name == *pid {
            pid.clone()
        } else {
            format!("{name} ({pid})")
        };
        list_card = list_card.child(text_label(format!("{label} · {item}"), t.text_sm, t.text));
    }
    body = body.child(list_card).child(text_label(
        loc.pick(
            "取消将保持当前窗口与其他窗口的流媒体播放不受影响。",
            "Cancelling keeps all active streams untouched across every window.",
        ),
        t.text_sm,
        t.text_dim,
    ));
    chrome
        .dialog(
            "host-preset-stream-guard",
            p_str::stream_guard_title(loc),
            (
                p_str::stream_guard_cancel_btn(loc),
                p_str::stream_guard_confirm_btn(loc),
            ),
            body,
            WindowShell::cancel_preset_stream_guard,
            WindowShell::confirm_preset_stream_guard,
        )
        .with_submit_danger(true)
}

fn render_workbench_consent_modal(
    prompt: &iris_app::WorkbenchConsentPrompt,
    chrome: &ModalChrome,
) -> ModalShellSpec<WindowShell> {
    use super::super::super::strings::settings::workspace;
    let loc = chrome.loc;
    let t = chrome.tokens;
    let mono_font = &chrome.mono_font;
    let digest_chunks = format_digest_chunks(&prompt.content_digest);
    let identity_card = surface_card(8., t)
        .min_w(px(0.))
        .child(meta_line(
            loc.pick("工作台插件", "Workbench Plugin"),
            format!("{} ({})", prompt.plugin_name, prompt.plugin_id),
            false,
            t,
            mono_font,
        ))
        .child(meta_line(
            loc.pick("执行模式", "Execution Mode"),
            if prompt.has_wasm_code {
                loc.pick(
                    "声明式布局 + 沙箱 Wasm",
                    "Declarative View + Sandboxed Wasm",
                )
                .to_owned()
            } else {
                loc.pick(
                    "纯声明式工作台（零 Wasm）",
                    "Pure Declarative Workbench (Zero Wasm)",
                )
                .to_owned()
            },
            false,
            t,
            mono_font,
        ))
        .child(meta_line(
            loc.pick("包摘要 (SHA-256)", "Package Digest (SHA-256)"),
            digest_chunks,
            true,
            t,
            mono_font,
        ));

    let mut scope_box = vstack(4.).w_full().min_w(px(0.)).child(section_label(
        loc.pick(
            "宿主派生的直接操作范围",
            "Host-Derived Direct Operation Scope",
        ),
        t,
    ));
    for line in &prompt.capabilities_lines {
        scope_box = scope_box.child(text_label(format!("• {line}"), t.text_md, t.text));
    }

    let mut bounds_box = vstack(4.)
        .w_full()
        .min_w(px(0.))
        .pt(px(6.))
        .border_t_1()
        .border_color(t.line)
        .child(section_label(
            loc.pick("宿主安全边界保证", "Host Security Guarantees"),
            t,
        ));
    for line in &prompt.boundary_guarantees {
        bounds_box = bounds_box.child(text_label(format!("✓ {line}"), t.text_sm, t.text_dim));
    }

    let body = vstack(10.)
        .w_full()
        .min_w(px(0.))
        .child(identity_card)
        .child(text_label(prompt.summary.clone(), t.text_md, t.text))
        .child(scope_box)
        .child(bounds_box);

    chrome.dialog(
        "host-workbench-consent",
        prompt.title.clone(),
        (
            workspace::workbench_consent_cancel_btn(loc),
            workspace::workbench_consent_confirm_btn(loc),
        ),
        body,
        WindowShell::cancel_custom_workbench_consent,
        WindowShell::confirm_custom_workbench_consent,
    )
}

fn render_entry_menu_modal(
    model: &Entity<WindowShell>,
    menu: &EntryMenu,
    chrome: &ModalChrome,
) -> ModalShellSpec<WindowShell> {
    let loc = chrome.loc;
    let t = chrome.tokens;
    let owner = chrome.owner;
    let mut body = vstack(8.).w_full().child(
        div()
            .text_color(t.text_dim)
            .child(format!("{} · {}", menu.name, menu.plugin_id)),
    );
    for (i, action) in menu.choices.iter().enumerate() {
        let choice = action.clone();
        body = body.child(
            chip_button(
                ("entry-choice", i),
                action.label.clone(),
                menu.selected == Some(i),
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if this.workbench_input() == Some(owner)
                    && let Some(menu) = this.workbench_ui.entry_menu.as_mut()
                    && menu.choices.get(i) == Some(&choice)
                {
                    menu.selected = Some(i);
                    this.notify_ui(cx);
                }
            })),
        );
    }
    chrome
        .dialog(
            "host-entry-menu",
            loc.pick("选择条目操作", "Choose an entry action"),
            (
                loc.pick("取消", "Cancel"),
                loc.pick("执行所选操作", "Run selected action"),
            ),
            body,
            WindowShell::close_entry_menu,
            WindowShell::confirm_entry_menu,
        )
        .with_submit_busy(menu.selected.is_none())
}

const TARGET_LANGUAGES: [(&str, &str); 15] = [
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁體中文"),
    ("en", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("pt", "Português"),
    ("it", "Italiano"),
    ("ru", "Русский"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
];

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
    use super::super::super::strings::settings::workspace;
    let owner = chrome.owner;
    let loc = chrome.loc;
    let t = chrome.tokens;
    let mono_font = &chrome.mono_font;
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let probes = model.read(_cx).workbench_ui.probes.clone();
    let mut body = vstack(10.)
        .w_full()
        .min_w(px(0.))
        .child(meta_line(
            loc.pick("完整字幕轨道", "Full subtitle track"),
            format!(
                "{} (#{}, rev {})",
                sub.track_label, sub.track.id, sub.track_revision
            ),
            false,
            t,
            mono_font,
        ))
        .child(section_label(
            loc.pick(
                "选择翻译提供者和目的地",
                "Choose a translator and destination",
            ),
            t,
        ));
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
    for (i, route) in sub.routes.iter().enumerate() {
        let selected = sub.selected == Some(i);
        let expected = route.clone();
        let destination = route
            .destination
            .clone()
            .unwrap_or_else(|| loc.pick("仅本地", "Local only").to_owned());
        let label = format!("{} ({})", route.name, route.plugin_id);
        let route_chip = chip_button(("translator", i), label, selected, t);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let route_chip = probe_modal_chip(route_chip, probes.modal_routes.clone(), i, selected);
        body = body.child(
            surface_card(5., t)
                .min_w(px(0.))
                .child(
                    route_chip.on_click(model_listener(model, move |this, _, _, cx| {
                        if this.workbench_input() == Some(owner)
                            && let Some(prompt) = this.trusted_modals.subtitle_transfer_mut()
                            && prompt.routes.get(i) == Some(&expected)
                        {
                            prompt.selected = Some(i);
                            this.notify_ui(cx);
                        }
                    })),
                )
                .child(text_label(destination, t.text_sm, t.text)),
        );
    }
    let mut languages = hstack(5.).flex_wrap().w_full();
    for (code, label) in TARGET_LANGUAGES {
        let lang_selected = sub.target_lang == Some(code);
        let lang_chip = chip_button(
            SharedString::from(format!("translate-{code}")),
            label,
            lang_selected,
            t,
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let lang_chip = probe_modal_chip(
            lang_chip,
            probes.modal_languages.clone(),
            code,
            lang_selected,
        );
        languages = languages.child(lang_chip.on_click(model_listener(
            model,
            move |this, _, _, cx| {
                if this.workbench_input() == Some(owner)
                    && let Some(prompt) = this.trusted_modals.subtitle_transfer_mut()
                {
                    prompt.target_lang = Some(code);
                    this.notify_ui(cx);
                }
            },
        )));
    }
    body = body
        .child(section_label(
            loc.pick("选择目标语言", "Choose a target language"),
            t,
        ))
        .child(languages);
    if let Some(route) = sub.route() {
        let explanation = match route.mode {
            SubtitleTransferMode::LocalOnly => loc.pick(
                "字幕仅交给所选本地插件翻译，不联网。",
                "Only the selected local translator receives the text. No network transfer.",
            ),
            SubtitleTransferMode::HostMediated => loc.pick(
                "Iris 仅向以下 HTTPS 地址提交一次字幕文本。",
                "Iris sends the subtitle text once to this HTTPS address.",
            ),
        };
        let mut summary = surface_card(7., t)
            .min_w(px(0.))
            .border_color(t.accent)
            .child(text_label(explanation, t.text_sm, t.text));
        if let Some(endpoint) = &route.destination {
            summary = summary.child(text_label(endpoint.clone(), t.text_sm, t.text));
        }
        summary = summary
            .child(meta_line(
                loc.pick("接收方与目标语言", "Recipient and language"),
                format!("{} · {}", route.plugin_id, sub.target_lang.unwrap_or("—")),
                false,
                t,
                mono_font,
            ))
            .child(meta_line(
                loc.pick("大小上限和有效期", "Size limit and lifetime"),
                format!(
                    "{} bytes · {} s",
                    route.max_bytes,
                    iris_plugin_host::SUBTITLE_GRANT_TTL.as_secs()
                ),
                false,
                t,
                mono_font,
            ));
        if let Some(note) = &route.disclosure {
            summary = summary.child(meta_line(
                loc.pick("插件声明", "Plugin disclosure"),
                note.clone(),
                false,
                t,
                mono_font,
            ));
        }
        body = body.child(summary);
    }

    let spec = chrome
        .dialog(
            "host-subtitle-transfer-consent",
            workspace::subtitle_transfer_consent_title(loc),
            (
                workspace::subtitle_transfer_cancel_btn(loc),
                workspace::subtitle_transfer_confirm_btn(loc),
            ),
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
        stack.push(TrustedModal::sample_preset_guard(&["a"]));
        let old = stack.displayed().expect("missing initial guard");
        assert_eq!(stack.displayed(), Some(old));
        stack.push(TrustedModal::sample_preset_guard(&["a", "b"]));
        let replacement = stack.displayed().expect("replacement");
        assert_ne!(old, replacement);
        stack.push(sample_conflict("a", "b"));
        assert!(stack.take_preset_stream_guard().is_none());
        assert_ne!(stack.displayed(), Some(replacement));
        stack.take_automation_conflict().unwrap();
        assert_eq!(stack.displayed(), Some(replacement));
        let current = stack.take_preset_stream_guard().expect("replacement");
        assert_eq!(current.affected().len(), 2);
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
