//! Window-only presets for host controls. They share the visible workspace
//! and its restore action with signed configurations, never their grants.
mod controls;
mod files;
mod model;
#[cfg(test)]
mod tests;

use super::{Active, Desktop, Origin, ThemeOverride};
use crate::{startup::Mode, ui::kit::Appearance};
use files::{Notice, Transfer};
use gpui::{Context, Window};
use iris_app::{LoadId, Phase, shortcuts::Command};
#[cfg(test)]
use model::LIMIT;
pub(in crate::ui) use model::Reference;
use model::{Edit, Layout, Slot, Source};
use std::rc::Rc;

type Scope = (u64, u64);

fn active_scope(mode: Mode, phase: Phase, profile: Option<Scope>, examples: bool) -> Option<Scope> {
    if mode != Mode::Normal || phase == Phase::Closed || examples {
        return None;
    }
    profile.filter(|&(id, session)| id != 0 && session != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveKind {
    None,
    Host {
        slot: Slot,
        editing: bool,
        transferring: bool,
    },
    Installed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresetGate {
    Allow,
    BlockedEditing,
    BlockedUnavailable,
}

fn preset_mutation_gate(
    scope: Option<Scope>,
    modal_open: bool,
    choosing: bool,
    active: ActiveKind,
) -> PresetGate {
    if scope.is_none() || modal_open || choosing {
        return PresetGate::BlockedUnavailable;
    }
    if matches!(active, ActiveKind::Host { editing: true, .. }) {
        return PresetGate::BlockedEditing;
    }
    PresetGate::Allow
}

fn should_restore_on_personal_delete(active: ActiveKind) -> bool {
    matches!(
        active,
        ActiveKind::Host {
            slot: Slot::Personal,
            ..
        }
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferGate {
    Allow,
    BlockedInstalledWorkbench,
    BlockedUnavailable,
}

fn preset_transfer_gate(
    scope: Option<Scope>,
    modal_open: bool,
    choosing: bool,
    active: ActiveKind,
) -> TransferGate {
    if scope.is_none() || modal_open || choosing {
        return TransferGate::BlockedUnavailable;
    }
    match active {
        ActiveKind::Installed => TransferGate::BlockedInstalledWorkbench,
        ActiveKind::Host {
            transferring: true, ..
        } => TransferGate::BlockedUnavailable,
        ActiveKind::None | ActiveKind::Host { .. } => TransferGate::Allow,
    }
}

#[derive(Clone)]
pub(super) struct Saved {
    profile: Scope,
    layout: Layout,
}

impl Saved {
    fn current(&self, profile: Option<Scope>) -> bool {
        profile == Some(self.profile)
    }

    fn next(
        slot: Option<Slot>,
        profile: Scope,
        personal: Option<&Self>,
    ) -> Result<Option<(Slot, Self)>, ()> {
        let saved = personal
            .filter(|saved| saved.current(Some(profile)))
            .map(|saved| &saved.layout);
        let Some(slot) = Slot::next(slot, saved.is_some()) else {
            return Ok(None);
        };
        let layout = slot.layout(saved)?;
        Ok(Some((slot, Self { profile, layout })))
    }
}

pub(super) struct Mounted {
    saved: Saved,
    slot: Slot,
    editor: Option<Editor>,
}

struct Editor {
    draft: Layout,
    notice: Option<Notice>,
    transfer: Option<Transfer>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Source,
    Reference,
    Edit,
    Change(Edit),
    Import,
    Export,
    Apply,
    Forget,
    Cancel,
    CancelTransfer,
    Next,
}

impl Mounted {
    pub(super) fn title(&self, a: Appearance) -> &'static str {
        if self.editing() {
            return a.label("调整预设", "Edit preset");
        }
        match self.slot {
            Slot::Browse => a.label("浏览", "Browse"),
            Slot::Compare => a.label("逐帧对照", "Compare frames"),
            Slot::Personal => a.label("我的预设", "My preset"),
        }
    }

    pub(super) fn current(&self, view: &Desktop) -> bool {
        self.saved.current(view.preset_profile())
    }

    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn is_personal(&self) -> bool {
        self.slot == Slot::Personal
    }

    pub(super) fn editor_banner_tone(&self) -> crate::ui::kit::BannerTone {
        use crate::ui::kit::BannerTone;
        match self.editor.as_ref().and_then(|editor| editor.notice) {
            Some(Notice::Picking | Notice::Exporting | Notice::Preview | Notice::Exported) => {
                BannerTone::Accent
            }
            Some(Notice::Exists | Notice::Read | Notice::Write | Notice::Changed) => {
                BannerTone::Danger
            }
            Some(Notice::Cancelled) | None => BannerTone::Info,
        }
    }

    pub(super) fn control_count(&self) -> usize {
        self.actions().len()
    }

    fn actions(&self) -> Vec<Action> {
        if let Some(editor) = &self.editor {
            if editor.transfer.is_some() {
                return vec![Action::CancelTransfer];
            }
            let mut actions = vec![
                Action::Change(Edit::Side),
                Action::Change(Edit::Clock),
                Action::Change(Edit::Buttons),
                Action::Change(Edit::Source),
                Action::Change(Edit::Reference),
                Action::Change(Edit::Theme),
                Action::Import,
                Action::Export,
                Action::Apply,
                Action::Cancel,
            ];
            if self.slot == Slot::Personal {
                actions.push(Action::Forget);
            }
            return actions;
        }
        let mut actions = Vec::new();
        if self.saved.layout.source != Source::Hidden {
            actions.push(Action::Source);
        }
        if self.saved.layout.reference != Reference::Hidden {
            actions.push(Action::Reference);
        }
        actions.extend([Action::Edit, Action::Next]);
        actions
    }
}

impl Desktop {
    fn preset_profile(&self) -> Option<Scope> {
        #[cfg(feature = "devtools")]
        let examples = self.plugin_examples.is_some();
        #[cfg(not(feature = "devtools"))]
        let examples = false;
        let profile = self
            .profile
            .as_ref()
            .map(|client| (client.profile_id(), client.session_id()));
        active_scope(self.mode, self.player.phase(), profile, examples)
    }

    pub(in crate::ui) fn validate_personal_preset(payload: &str) -> bool {
        Layout::read(payload.as_bytes()).is_ok()
    }

    pub(in crate::ui) fn personal_preset(&self) -> Result<Option<String>, ()> {
        let profile = self.preset_profile().ok_or(())?;
        let Some(saved) = self.workspace.personal.as_ref() else {
            return Ok(None);
        };
        if !saved.current(Some(profile)) {
            return Err(());
        }
        serde_json::to_string(&saved.layout)
            .map(Some)
            .map_err(|_| ())
    }

    pub(in crate::ui) fn accepts_personal_preset(&self, expected: Option<&str>) -> bool {
        !matches!(self.workspace.active.as_ref().map(|a| &a.origin),
            Some(Origin::Host(host)) if host.editing())
            && self
                .personal_preset()
                .is_ok_and(|current| current.as_deref() == expected)
    }

    /// A restored preset becomes available to this window. Neither mount
    /// it nor confer any authority belonging to an installed configuration.
    pub(in crate::ui) fn restore_personal_preset(
        &mut self,
        expected: Option<&str>,
        payload: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.accepts_personal_preset(expected) {
            return false;
        }
        let (Some(profile), Ok(layout)) = (self.preset_profile(), Layout::read(payload.as_bytes()))
        else {
            return false;
        };
        self.workspace.personal = Some(Saved { profile, layout });
        cx.notify();
        true
    }

    fn active_preset_slot(&self) -> Option<Slot> {
        self.workspace
            .active
            .as_ref()
            .and_then(|active| match &active.origin {
                Origin::Host(host) if host.current(self) => Some(host.slot),
                _ => None,
            })
    }

    /// Zero-allocation lookup for the titlebar pill on every render frame.
    pub(in crate::ui) fn active_preset_label(&self, a: Appearance) -> (&'static str, bool) {
        preset_slot_label(self.active_preset_slot(), a)
    }

    pub(in crate::ui) fn presets_snapshot(
        &self,
        a: Appearance,
    ) -> crate::ui::settings::PresetsSnapshot {
        use crate::ui::settings::{PresetEntry, PresetsSnapshot};
        let active_slot = self.active_preset_slot();
        let has_personal = self
            .workspace
            .personal
            .as_ref()
            .is_some_and(|saved| saved.current(self.preset_profile()));
        let mut items = vec![
            PresetEntry {
                id: "default".into(),
                label: a.label("默认", "Default").into(),
                desc: a
                    .label(
                        "使用当前外观与播放设置",
                        "Use current appearance and playback settings",
                    )
                    .into(),
                active: active_slot.is_none(),
                deletable: false,
            },
            PresetEntry {
                id: "browse".into(),
                label: a.label("浏览", "Browse").into(),
                desc: a
                    .label(
                        "显示文件列表与常用工具",
                        "Show the file list and browsing tools",
                    )
                    .into(),
                active: active_slot == Some(Slot::Browse),
                deletable: false,
            },
            PresetEntry {
                id: "compare".into(),
                label: a.label("逐帧对照", "Compare frames").into(),
                desc: a
                    .label(
                        "启用参考窗与精确控制",
                        "Reference window and precision controls",
                    )
                    .into(),
                active: active_slot == Some(Slot::Compare),
                deletable: false,
            },
        ];
        if has_personal {
            items.push(PresetEntry {
                id: "personal".into(),
                label: a.label("我的预设", "My preset").into(),
                desc: a
                    .label(
                        "当前窗口保存的个人预设",
                        "Personal preset saved for this window",
                    )
                    .into(),
                active: active_slot == Some(Slot::Personal),
                deletable: true,
            });
        }
        let active_name = items
            .iter()
            .find(|item| item.active)
            .map(|item| item.label.clone());
        PresetsSnapshot {
            active_name,
            has_personal,
            items,
        }
    }

    fn active_kind(&self) -> ActiveKind {
        match &self.workspace.active {
            None => ActiveKind::None,
            Some(Active {
                origin: Origin::Installed(_),
                ..
            }) => ActiveKind::Installed,
            Some(Active {
                origin: Origin::Host(host),
                ..
            }) => ActiveKind::Host {
                slot: host.slot,
                editing: host.editing(),
                transferring: host
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.transfer.is_some()),
            },
        }
    }

    pub(in crate::ui) fn select_preset_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.window != cx.entity_id() {
            return false;
        }
        let scope = self.preset_profile();
        match preset_mutation_gate(scope, self.modal_open(), self.choosing, self.active_kind()) {
            PresetGate::Allow => {}
            PresetGate::BlockedEditing => {
                self.message = Some(self.appearance.label(
                    "请先应用或取消正在编辑的预设。",
                    "Apply or cancel the edit before switching.",
                ));
                cx.notify();
                return false;
            }
            PresetGate::BlockedUnavailable => return false,
        }
        let Some(profile) = scope else {
            return false;
        };
        let slot = match id {
            "default" => {
                self.restore_workspace(window, cx);
                return true;
            }
            "browse" => Slot::Browse,
            "compare" => Slot::Compare,
            "personal" => Slot::Personal,
            _ => return false,
        };
        let personal = self
            .workspace
            .personal
            .as_ref()
            .filter(|saved| saved.current(Some(profile)))
            .map(|saved| &saved.layout);
        let Ok(layout) = slot.layout(personal) else {
            return false;
        };
        self.mount_preset(slot, Saved { profile, layout }, window, cx);
        true
    }

    pub(in crate::ui) fn save_current_preset(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.window != cx.entity_id() {
            return false;
        }
        let scope = self.preset_profile();
        match preset_mutation_gate(scope, self.modal_open(), self.choosing, self.active_kind()) {
            PresetGate::Allow => {}
            PresetGate::BlockedEditing => {
                self.message = Some(self.appearance.label(
                    "请先应用或取消正在编辑的预设。",
                    "Apply or cancel the edit before switching.",
                ));
                cx.notify();
                return false;
            }
            PresetGate::BlockedUnavailable => return false,
        }
        let Some(profile) = scope else {
            return false;
        };
        let layout = match &self.workspace.active {
            Some(Active {
                origin: Origin::Host(host),
                ..
            }) if host.current(self) => host.saved.layout.clone(),
            _ => {
                let Ok(default_browse) = Slot::Browse.layout(None) else {
                    return false;
                };
                default_browse
            }
        };
        let saved = Saved { profile, layout };
        self.workspace.personal = Some(saved.clone());
        self.mount_preset(Slot::Personal, saved, window, cx);
        true
    }

    pub(in crate::ui) fn delete_preset_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if id != "personal"
            || self.workspace.window != cx.entity_id()
            || self.workspace.personal.is_none()
        {
            return false;
        }
        let active = self.active_kind();
        match preset_mutation_gate(
            self.preset_profile(),
            self.modal_open(),
            self.choosing,
            active,
        ) {
            PresetGate::Allow => {}
            PresetGate::BlockedEditing => {
                self.message = Some(self.appearance.label(
                    "请先应用或取消正在编辑的预设。",
                    "Apply or cancel the edit before switching.",
                ));
                cx.notify();
                return false;
            }
            PresetGate::BlockedUnavailable => return false,
        }
        self.workspace.personal = None;
        if should_restore_on_personal_delete(active) {
            self.restore_workspace(window, cx);
        } else {
            cx.notify();
        }
        true
    }

    pub(in crate::ui) fn start_preset_transfer(
        &mut self,
        export: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.window != cx.entity_id() {
            return;
        }
        match preset_transfer_gate(
            self.preset_profile(),
            self.modal_open(),
            self.choosing,
            self.active_kind(),
        ) {
            TransferGate::Allow => {}
            TransferGate::BlockedInstalledWorkbench => {
                self.message = Some(self.appearance.label(
                    "当前正在使用插件工作台，请先切换回宿主预设后再导入或导出。",
                    "An installed plugin workbench is active. Switch to a host preset before importing or exporting.",
                ));
                cx.notify();
                return;
            }
            TransferGate::BlockedUnavailable => return,
        }
        if self.workspace.active.is_none() && !self.select_preset_id("browse", window, cx) {
            return;
        }
        if let Some(Active {
            origin: Origin::Host(host),
            ..
        }) = &mut self.workspace.active
            && host.editor.is_none()
        {
            host.editor = Some(Editor {
                draft: host.saved.layout.clone(),
                notice: None,
                transfer: None,
            });
        }
        let owner = self.command_owner();
        self.pick_preset(export, owner, window, cx);
    }

    pub(in crate::ui) fn can_cycle_preset(&self) -> bool {
        self.preset_profile().is_some() && !self.choosing
    }

    /// The normal shortcut dispatcher already handles key remapping, text
    /// fields, composition, repeats and modal focus. Never catch a raw key.
    pub(in crate::ui) fn cycle_preset(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(profile) = self.preset_profile() else {
            return false;
        };
        if self.modal_open() || self.choosing || self.workspace.window != cx.entity_id() {
            return false;
        }
        let current = match &self.workspace.active {
            Some(Active {
                origin: Origin::Host(host),
                ..
            }) if host.current(self) => {
                if host.editing() {
                    self.message = Some(self.appearance.label(
                        "请先应用或取消正在编辑的预设。",
                        "Apply or cancel the edit before switching.",
                    ));
                    cx.notify();
                    return true;
                }
                Some(host.slot)
            }
            Some(_) => {
                // Leaving an installed configuration never reactivates a
                // previous installation or carries its identity into a preset.
                self.restore_workspace(window, cx);
                return true;
            }
            None => None,
        };
        match Saved::next(current, profile, self.workspace.personal.as_ref()) {
            Ok(Some((slot, saved))) => self.mount_preset(slot, saved, window, cx),
            Ok(None) => self.restore_workspace(window, cx),
            Err(()) => {
                self.message = Some(self.appearance.label(
                    "无法读取预设，已保留原有设置。",
                    "Preset unavailable. The current workspace was kept.",
                ));
                cx.notify();
            }
        }
        true
    }

    fn mount_preset(
        &mut self,
        slot: Slot,
        saved: Saved,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let surface = saved.layout.surface();
        let theme = saved
            .layout
            .theme()
            .map(|themed| ThemeOverride::Builtin(themed.theme_id(), themed.colors()));
        self.restore_workspace(window, cx);
        let origin = Origin::Host(Mounted {
            slot,
            saved,
            editor: None,
        });
        let window_id = self.workspace.window_id();
        let generation = self.workspace.next_generation();
        let appearance = theme.map_or(self.appearance, |theme| theme.apply(self.appearance));
        let Ok(active) = Active::new(
            origin,
            Some(surface),
            theme,
            Rc::new(()),
            (window_id, generation),
            appearance,
            cx,
        ) else {
            self.message = Some(self.appearance.label(
                "预设控件校验失败，已保留原有设置。",
                "Preset control validation failed. The current workspace was kept.",
            ));
            cx.notify();
            return;
        };
        self.show_workspace(active, window, cx);
    }

    fn rebind_preset(&mut self, focus: Action, window: &mut Window, cx: &mut Context<Self>) {
        let take_focus = !self.modal_open() && !self.choosing;
        let appearance = self.workspace_appearance(cx);
        let window_id = self.workspace.window_id();
        let generation = self.workspace.next_generation();
        let Some(active) = &mut self.workspace.active else {
            return;
        };
        let Origin::Host(host) = &active.origin else {
            return;
        };
        let actions = host.actions();
        active.mount = Rc::new(());
        if active
            .rebind_controls(window_id, generation, appearance, cx)
            .is_err()
        {
            self.restore_workspace(window, cx);
            return;
        }
        let index = active.handles.len() - actions.len()
            + actions.iter().position(|a| *a == focus).unwrap_or(0);
        if take_focus {
            window.focus(&active.handles[index], cx);
        }
        cx.notify();
    }

    fn preset_action(
        &mut self,
        mount: &Rc<()>,
        owner: Option<LoadId>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.command_owner() != owner {
            return;
        }
        let Some(active) = self
            .workspace
            .active
            .as_ref()
            .filter(|a| Rc::ptr_eq(&a.mount, mount) && a.current(self, cx))
        else {
            return;
        };
        let Origin::Host(host) = &active.origin else {
            return;
        };
        if !host.actions().contains(&action) {
            return;
        }
        match action {
            Action::Next => {
                self.cycle_preset(window, cx);
            }
            Action::Source => match host.saved.layout.source {
                Source::Webdav => self.begin_sources(window, cx),
                Source::File | Source::Folder => {
                    let command = if host.saved.layout.source == Source::File {
                        Command::OpenFile
                    } else {
                        Command::OpenFolder
                    };
                    self.execute_command(command, owner, window, cx);
                }
                Source::Hidden => {}
            },
            Action::Reference => {
                if !self.open_preset_reference(host.saved.layout.reference, window, cx) {
                    self.message = Some(self.appearance.label(
                        "当前窗口无法打开参考窗。",
                        "A reference window is unavailable here.",
                    ));
                    cx.notify();
                }
            }
            Action::Import | Action::Export => {
                self.pick_preset(action == Action::Export, owner, window, cx)
            }
            Action::Apply => {
                let Some(editor) = &host.editor else { return };
                let saved = Saved {
                    profile: host.saved.profile,
                    layout: editor.draft.clone(),
                };
                self.workspace.personal = Some(saved.clone());
                self.mount_preset(Slot::Personal, saved, window, cx);
            }
            Action::Forget => {
                self.workspace.personal = None;
                self.restore_workspace(window, cx);
                self.message = Some(self.appearance.label(
                    "已移除本窗口的个人预设，导出文件不受影响。",
                    "Personal preset removed from this window. Exported files are unchanged.",
                ));
                cx.notify();
            }
            _ => self.edit_preset(action, window, cx),
        }
    }

    fn edit_preset(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Active {
            origin: Origin::Host(host),
            ..
        }) = &mut self.workspace.active
        else {
            return;
        };
        let focus = match action {
            Action::Edit => {
                host.editor = Some(Editor {
                    draft: host.saved.layout.clone(),
                    notice: None,
                    transfer: None,
                });
                Action::Change(Edit::Side)
            }
            Action::Change(edit) => {
                let Some(editor) = &mut host.editor else {
                    return;
                };
                editor.draft.change(edit);
                editor.notice = None;
                action
            }
            Action::CancelTransfer => {
                let Some(editor) = &mut host.editor else {
                    return;
                };
                editor.transfer = None;
                editor.notice = None;
                Action::Cancel
            }
            Action::Cancel => {
                host.editor = None;
                Action::Edit
            }
            _ => return,
        };
        self.rebind_preset(focus, window, cx);
    }
}

fn preset_slot_label(slot: Option<Slot>, a: Appearance) -> (&'static str, bool) {
    match slot {
        None => (a.label("默认", "Default"), false),
        Some(Slot::Browse) => (a.label("浏览", "Browse"), true),
        Some(Slot::Compare) => (a.label("逐帧对照", "Compare frames"), true),
        Some(Slot::Personal) => (a.label("我的预设", "My preset"), true),
    }
}
