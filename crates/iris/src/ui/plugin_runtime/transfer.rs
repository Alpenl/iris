//! One pending, host-painted decision per player. The payload stays with its owner:
//! text lives in the delivery controller, file bytes in the selected snapshot.
use gpui::{Context, Window};
use iris_api::v2::{Id, PluginDependency};
use iris_app::{DependencyStatus, PluginController, dependency_status};
use iris_core::locale::UiLocale;
use iris_plugin_host::Activation;

use super::WindowShell;
use crate::ui::plugin_ui::content::PendingUpload;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum CompanionAction {
    Install,
    Enable,
    Update,
}

impl CompanionAction {
    pub(in crate::ui) fn current(
        plugins: &PluginController,
        dep: &PluginDependency,
    ) -> Option<Self> {
        let info = plugins.list().iter().find(|i| i.id == dep.id);
        match dependency_status(dep, info) {
            DependencyStatus::Missing if dep.github_spec.is_some() => Some(Self::Install),
            DependencyStatus::Outdated { pinned: false } if dep.github_spec.is_some() => {
                Some(Self::Update)
            }
            DependencyStatus::Disabled => Some(Self::Enable),
            _ => None,
        }
    }

    pub(super) fn label(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Install => loc.pick("安装", "Install"),
            Self::Enable => loc.pick("启用", "Enable"),
            Self::Update => loc.pick("更新", "Update"),
        }
    }
}

struct Peer {
    id: String,
    name: String,
    installation: String,
    digest: [u8; 32],
    activation: Activation,
}

impl Peer {
    fn capture(plugins: &PluginController, id: &str) -> Option<Self> {
        let info = plugins.list().iter().find(|i| i.id == id)?;
        let package = info
            .binding
            .as_ref()
            .filter(|b| b.is_live())
            .map(|b| &b.installed)
            .or(info.installed.as_ref())?;
        Some(Self {
            id: id.to_owned(),
            name: plugins.display_name(id),
            installation: package.installation_id.clone(),
            digest: package.digest,
            activation: info.activation.clone(),
        })
    }

    fn same_package(&self, other: &Self) -> bool {
        self.id == other.id
            && self.installation == other.installation
            && self.digest == other.digest
            && self.activation.matches(&other.activation)
    }

    fn live(&self, shell: &WindowShell) -> bool {
        shell.is_plugin_enabled_live(&self.id)
            && shell.plugins().plugin_identity(&self.id)
                == Some((self.installation.as_str(), self.digest))
            && shell
                .plugins()
                .list()
                .iter()
                .any(|p| p.id == self.id && self.activation.matches(&p.activation))
    }
}

enum Transfer {
    Upload(Box<PendingUpload>),
    Text {
        id: Id,
        receiver: Option<Peer>,
        contract: String,
        bytes: usize,
    },
    Companion {
        dep: Box<PluginDependency>,
        action: CompanionAction,
        installed: Option<Peer>,
    },
}

pub(super) struct TransferPrompt {
    sender: Option<Peer>,
    context: Id,
    request: Transfer,
}

pub(super) struct TransferCopy {
    pub title: String,
    pub detail: String,
    pub identity: String,
    pub cancel: &'static str,
    pub submit: &'static str,
}

impl TransferPrompt {
    fn current(&self, shell: &WindowShell) -> bool {
        let plugins = shell.plugins();
        if plugins.is_safe_mode()
            || plugins.has_host_consent()
            || plugins.generation().context != self.context
            || self.sender.as_ref().is_some_and(|p| !p.live(shell))
        {
            return false;
        }
        match &self.request {
            Transfer::Upload(upload) => {
                self.sender.is_some() && plugins.window().selection_is_current(&upload.file)
            }
            Transfer::Text { receiver, .. } => {
                self.sender.is_some() && receiver.as_ref().is_none_or(|p| p.live(shell))
            }
            Transfer::Companion {
                dep,
                action,
                installed,
            } => {
                if CompanionAction::current(plugins, dep) != Some(*action) {
                    return false;
                }
                match (installed, Peer::capture(plugins, &dep.id)) {
                    (None, None) => *action == CompanionAction::Install,
                    (Some(a), Some(b)) => a.same_package(&b),
                    _ => false,
                }
            }
        }
    }

    pub(super) fn copy(&self, loc: UiLocale) -> TransferCopy {
        let cancel = loc.pick("取消", "Cancel");
        let deny = loc.pick("不允许", "Don’t allow");
        let sender = self.sender.as_ref().map_or("Iris", |p| p.name.as_str());
        let pid = self.sender.as_ref().map_or("Iris", |p| p.id.as_str());
        match &self.request {
            Transfer::Upload(upload) => {
                let file = &upload.file;
                let name = file.name();
                let size = file.bytes();
                let destination = file.destination();
                TransferCopy {
                    title: match loc {
                        UiLocale::ZhHans => format!("上传「{name}」"),
                        UiLocale::En => format!("Upload “{name}”"),
                    },
                    detail: match loc {
                        UiLocale::ZhHans => format!(
                            "提交时，「{sender}」会把这个文件（{size} 字节）发到 {destination}。"
                        ),
                        UiLocale::En => format!(
                            "When you submit, {sender} will send this file ({size} bytes) to {destination}."
                        ),
                    },
                    identity: format!("{pid} · {name}"),
                    cancel,
                    submit: loc.pick("上传", "Upload"),
                }
            }
            Transfer::Text {
                receiver,
                contract,
                bytes,
                ..
            } => {
                let (title, detail, identity, submit) = if let Some(to) = receiver {
                    let name = &to.name;
                    (
                        match loc {
                            UiLocale::ZhHans => format!("让「{sender}」把文字交给「{name}」"),
                            UiLocale::En => format!("Allow {sender} to send text to {name}"),
                        },
                        match loc {
                            UiLocale::ZhHans => format!(
                                "这次是 {bytes} 字节。允许后，这两个插件在本窗口按同一约定传送文字时不会再问。"
                            ),
                            UiLocale::En => format!(
                                "{bytes} bytes this time. Further transfers under this contract between these plugins in this window won’t prompt again."
                            ),
                        },
                        format!("{pid} → {} · {contract} · UTF-8", to.id),
                        loc.pick("允许", "Allow"),
                    )
                } else {
                    (
                        match loc {
                            UiLocale::ZhHans => format!("让「{sender}」写进通用笔记"),
                            UiLocale::En => format!("Let {sender} write to General Notes"),
                        },
                        match loc {
                            UiLocale::ZhHans => format!("只允许这次追加 {bytes} 字节的文字。"),
                            UiLocale::En => format!("Append {bytes} bytes of text this time only."),
                        },
                        format!("{pid} · {contract} · UTF-8"),
                        loc.pick("写入", "Write"),
                    )
                };
                TransferCopy {
                    title,
                    detail,
                    identity,
                    cancel: deny,
                    submit,
                }
            }
            Transfer::Companion {
                dep,
                action,
                installed,
            } => {
                let name = installed
                    .as_ref()
                    .map_or(dep.id.as_str(), |p| p.name.as_str());
                let verb = action.label(loc);
                let feature = dep.display_feature(loc == UiLocale::En);
                let title = match loc {
                    UiLocale::ZhHans => format!("{verb}配套插件「{name}」"),
                    UiLocale::En => format!("{verb} companion “{name}”"),
                };
                let mut detail = match (loc, self.sender.is_some()) {
                    (UiLocale::ZhHans, true) => format!("「{sender}」要用它来提供「{feature}」。"),
                    (UiLocale::En, true) => format!("{sender} needs it for “{feature}”."),
                    (UiLocale::ZhHans, false) => format!("启用后可以使用「{feature}」。"),
                    (UiLocale::En, false) => format!("Enable this plugin to use “{feature}”."),
                };
                if *action != CompanionAction::Enable {
                    detail.push_str(loc.pick(
                        "安装前会单独询问权限。",
                        " You’ll review its permissions before installing.",
                    ));
                }
                if self.sender.is_some() {
                    detail.push_str(loc.pick(
                        "完成后请再点一次，刚才的内容不会重发。",
                        " Repeat your action afterwards. Your text won’t be resent.",
                    ));
                }
                let mut identity = if self.sender.is_some() {
                    format!("{pid} → {} ≥ {}", dep.id, dep.min_version)
                } else {
                    format!("{} ≥ {}", dep.id, dep.min_version)
                };
                if let Some(repo) = &dep.github_spec {
                    identity.push_str(&format!(" · {repo}"));
                }
                TransferCopy {
                    title,
                    detail,
                    identity,
                    cancel,
                    submit: if *action == CompanionAction::Enable {
                        verb
                    } else {
                        loc.pick("查看插件", "Review plugin")
                    },
                }
            }
        }
    }
}

impl WindowShell {
    fn present_transfer(
        &mut self,
        sender: Option<Peer>,
        request: Transfer,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let prompt = TransferPrompt {
            sender,
            context: self.plugins().generation().context,
            request,
        };
        if self.has_trusted_modal() || self.has_document_confirmation() || !prompt.current(self) {
            self.reject_transfer(prompt);
            return;
        }
        self.plugin_ui.transfer_session = self.plugin_ui.transfer_session.wrapping_add(1);
        let serial = self.plugin_ui.transfer_session;
        self.plugin_ui.transfer = Some(prompt);
        self.overlays.close_app_menu();
        self.sync_view_timer(cx);
        self.on_player_window(window, cx, move |this, window, cx| {
            if this.plugin_ui.transfer_session == serial && this.plugin_ui.transfer.is_some() {
                window.activate_window();
                this.reconcile_input_focus(window, cx);
                this.notify_ui(cx);
            }
        });
    }

    pub(in crate::ui) fn request_upload(
        &mut self,
        upload: PendingUpload,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sender = Peer::capture(self.plugins(), upload.file.plugin());
        self.present_transfer(sender, Transfer::Upload(Box::new(upload)), Some(window), cx);
    }

    pub(in crate::ui) fn request_delivery_approval(
        &mut self,
        id: Id,
        sender: &str,
        receiver: Option<&str>,
        contract: String,
        bytes: usize,
        cx: &mut Context<Self>,
    ) {
        let peer = receiver.and_then(|pid| Peer::capture(self.plugins(), pid));
        if receiver.is_some() && peer.is_none() {
            let _ = self
                .app
                .plugins_mut()
                .confirm_delivery(id, false, Self::append_general_note);
            return;
        }
        self.present_transfer(
            Peer::capture(self.plugins(), sender),
            Transfer::Text {
                id,
                receiver: peer,
                contract,
                bytes,
            },
            None,
            cx,
        );
    }

    pub(in crate::ui) fn request_companion(
        &mut self,
        sender: Option<(&str, &str, [u8; 32])>,
        dep: Box<PluginDependency>,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = CompanionAction::current(self.plugins(), &dep) else {
            return;
        };
        let sender = if let Some((pid, installation, digest)) = sender {
            let Some(peer) = Peer::capture(self.plugins(), pid) else {
                return;
            };
            if peer.installation != installation || peer.digest != digest {
                return;
            }
            Some(peer)
        } else {
            None
        };
        let installed = Peer::capture(self.plugins(), &dep.id);
        self.present_transfer(
            sender,
            Transfer::Companion {
                dep,
                action,
                installed,
            },
            None,
            cx,
        );
    }

    fn reject_transfer(&mut self, prompt: TransferPrompt) {
        match prompt.request {
            Transfer::Text { id, .. } => {
                let _ =
                    self.app
                        .plugins_mut()
                        .confirm_delivery(id, false, Self::append_general_note);
            }
            Transfer::Upload(upload) => upload.file.cancel(),
            Transfer::Companion { .. } => {}
        }
    }

    pub(in crate::ui) fn prune_stale_transfer(&mut self) -> bool {
        if let Some(prompt) = self.plugin_ui.transfer.as_ref()
            && !prompt.current(self)
            && let Some(stale) = self.plugin_ui.transfer.take()
        {
            self.reject_transfer(stale);
            return true;
        }
        false
    }

    pub(super) fn resolve_transfer(
        &mut self,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_player_window(window) || self.plugins().has_host_consent() {
            return;
        }
        let Some(prompt) = self.plugin_ui.transfer.take() else {
            return;
        };
        if !allow || !prompt.current(self) {
            self.reject_transfer(prompt);
        } else {
            match prompt.request {
                Transfer::Upload(upload) => upload.attach(self, cx),
                Transfer::Text { id, .. } => {
                    let out = self.app.plugins_mut().confirm_delivery(
                        id,
                        true,
                        Self::append_general_note,
                    );
                    self.apply_plugin_outcome(out, Some(window), cx);
                }
                Transfer::Companion {
                    dep,
                    action: CompanionAction::Enable,
                    ..
                } => self.toggle_plugin_enabled(&dep.id, true, cx),
                Transfer::Companion { dep, .. } => self.process_dependency(*dep, cx),
            }
        }
        self.schedule_next_dependency(cx);
        self.sync_view_timer(cx);
        self.sync_plugin_modal_focus(window, cx);
        self.reconcile_input_focus(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str) -> Peer {
        Peer {
            id: id.into(),
            name: format!("Name of {id}"),
            installation: "install".into(),
            digest: [3; 32],
            activation: Activation::default(),
        }
    }

    #[test]
    fn a_companion_decision_is_bound_to_the_exact_activation_and_package() {
        let original = peer("example.receiver");
        let mut current = peer("example.receiver");
        assert!(!original.same_package(&current));
        current.activation = original.activation.clone();
        assert!(original.same_package(&current));
        current.digest[0] ^= 1;
        assert!(!original.same_package(&current));
        current.digest = original.digest;
        current.installation.push('2');
        assert!(!original.same_package(&current));
    }

    #[test]
    fn notes_are_one_shot_but_plugin_delivery_names_its_window_and_contract() {
        let request = |receiver| TransferPrompt {
            sender: Some(peer("example.sender")),
            context: Id(2),
            request: Transfer::Text {
                id: Id(8),
                receiver,
                contract: "example.write v1".into(),
                bytes: 101,
            },
        };
        let note = request(None).copy(UiLocale::ZhHans);
        assert_eq!(note.submit, "写入");
        assert!(note.detail.contains("只允许这次") && note.detail.contains("101 字节"));
        let delivery = request(Some(peer("example.receiver"))).copy(UiLocale::En);
        assert!(delivery.detail.contains("this window"));
        assert!(
            delivery
                .identity
                .contains("example.sender → example.receiver")
        );
        assert!(delivery.identity.contains("example.write v1"));
        assert_eq!(delivery.cancel, "Don’t allow");
    }
}
