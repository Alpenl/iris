//! Window-local, single-flight text delivery. A receipt is never an invitation to retry.
use super::directory::NOTES;
use super::{
    DependencyStatus, PluginBatchOutcome, PluginController, PluginSideEffect, dependency_status,
};
use iris_api::v2::{DeliveryContract, DeliveryOutcome as Outcome, HostEvent, Id};
use iris_base::rt::CancelToken;
use iris_plugin_host::{Binding, Installed};
use std::sync::Arc;

#[derive(PartialEq, Eq)]
struct Grant {
    from: (String, [u8; 32]),
    to: (String, [u8; 32]),
    contract: DeliveryContract,
}

enum Stage {
    Awaiting(String),
    Sent(CancelToken),
}

#[derive(PartialEq, Eq)]
enum Target {
    Notes(DeliveryContract),
    Plugin {
        recipient: Box<Installed>,
        grant: Grant,
    },
}

impl Target {
    fn id(&self) -> &str {
        match self {
            Self::Notes(_) => NOTES,
            Self::Plugin { recipient, .. } => &recipient.plugin_id,
        }
    }
}

struct Pending {
    id: Id,
    request: Id,
    sender: Arc<Binding>,
    target: Target,
    stage: Stage,
}

#[derive(Default)]
pub(super) struct Deliveries {
    next: u64,
    grants: Vec<Grant>,
    pending: Option<Pending>,
}

fn identity(pkg: &Installed) -> (String, [u8; 32]) {
    (pkg.installation_id.clone(), pkg.digest)
}

impl PluginController {
    pub(super) fn check_dependency(&self, sender: &Binding, request_id: Id, dependency: &str) {
        let available = !self.safe_mode
            && sender.is_live()
            && sender
                .manifest
                .dependencies
                .iter()
                .find(|dep| dep.id == dependency)
                .is_some_and(|dep| {
                    dependency_status(dep, self.list().iter().find(|p| p.id == dep.id))
                        == DependencyStatus::Available
                });
        let _ = self.window.send_delivery(
            sender,
            &sender.installed,
            HostEvent::DependencyAvailability {
                request_id,
                available,
            },
        );
    }

    fn reply_delivery(&self, sender: &Binding, request_id: Id, outcome: Outcome) {
        if sender.is_live() {
            let _ = self.window.send_delivery(
                sender,
                &sender.installed,
                HostEvent::DeliveryResult {
                    request_id,
                    outcome,
                },
            );
        }
    }

    fn delivery_target(&self, sender: &Binding, dependency: &str) -> Option<Target> {
        if self.safe_mode || !sender.is_live() {
            return None;
        }
        let dep = sender
            .manifest
            .dependencies
            .iter()
            .find(|d| d.id == dependency)?;
        let contract = dep.contract.clone()?;
        let info = self.list().iter().find(|p| p.id == dependency);
        if dependency_status(dep, info) != DependencyStatus::Available {
            return None;
        }
        if dependency == NOTES {
            return Some(Target::Notes(contract));
        }
        let info = info?;
        let recipient = info
            .binding
            .as_ref()
            .map(|b| &b.installed)
            .or(info.installed.as_ref())?;
        Some(Target::Plugin {
            recipient: Box::new(recipient.clone()),
            grant: Grant {
                from: identity(&sender.installed),
                to: identity(recipient),
                contract,
            },
        })
    }

    pub(super) fn request_delivery(
        &mut self,
        sender: Arc<Binding>,
        request: Id,
        dependency: &str,
        text: String,
        out: &mut PluginBatchOutcome,
    ) {
        let Some(target) = self.delivery_target(&sender, dependency) else {
            if !self.safe_mode
                && sender.is_live()
                && self.deliveries.pending.is_none()
                && let Some(dep) = sender.manifest.dependencies.iter().find(|dep| {
                    dep.id == dependency && dep.contract.is_some() && dep.github_spec.is_some()
                })
                && matches!(
                    dependency_status(dep, self.list().iter().find(|p| p.id == dependency)),
                    DependencyStatus::Missing
                        | DependencyStatus::Disabled
                        | DependencyStatus::Outdated { pinned: false }
                )
            {
                out.effects.push(PluginSideEffect::OfferDependency {
                    sender: sender.installed.plugin_id.clone(),
                    installation: sender.installed.installation_id.clone(),
                    digest: sender.installed.digest,
                    dep: Box::new(dep.clone()),
                });
            }
            self.reply_delivery(&sender, request, Outcome::Failed);
            return;
        };
        if self.deliveries.pending.is_some() {
            self.reply_delivery(&sender, request, Outcome::Rejected);
            return;
        }
        self.deliveries.next += 1;
        let id = Id(self.deliveries.next);
        let known = matches!(&target, Target::Plugin { grant, .. } if self.deliveries.grants.contains(grant));
        if !known {
            let (receiver, contract) = match &target {
                Target::Notes(c) => (None, c),
                Target::Plugin { recipient, grant } => {
                    (Some(recipient.plugin_id.clone()), &grant.contract)
                }
            };
            out.effects.push(PluginSideEffect::ConfirmDelivery {
                id,
                sender: sender.installed.plugin_id.clone(),
                receiver,
                contract: format!("{} v{}", contract.id, contract.version),
                bytes: text.len(),
            });
        }
        self.deliveries.pending = Some(Pending {
            id,
            request,
            sender,
            target,
            stage: Stage::Awaiting(text),
        });
        if known {
            out.merge(self.dispatch_plugin(id));
        }
    }

    pub(crate) fn confirm_delivery(
        &mut self,
        id: Id,
        approved: bool,
        append: impl FnOnce(&str) -> Outcome,
    ) -> PluginBatchOutcome {
        if approved
            && matches!(&self.deliveries.pending, Some(p) if p.id == id && matches!(p.target, Target::Plugin { .. }))
        {
            return self.dispatch_plugin(id);
        }
        if let Some(p) = self
            .deliveries
            .pending
            .take_if(|p| p.id == id && matches!(p.stage, Stage::Awaiting(_)))
            && let Stage::Awaiting(text) = p.stage
        {
            let result = if !approved {
                Outcome::Rejected
            } else if self.delivery_target(&p.sender, NOTES) == Some(p.target) {
                append(&text)
            } else {
                Outcome::Failed
            };
            self.reply_delivery(&p.sender, p.request, result);
        }
        PluginBatchOutcome::default()
    }

    fn dispatch_plugin(&mut self, id: Id) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let Some(mut p) = self
            .deliveries
            .pending
            .take_if(|p| p.id == id && matches!(p.stage, Stage::Awaiting(_)))
        else {
            return out;
        };
        let Stage::Awaiting(text) = p.stage else {
            unreachable!()
        };
        if let Some(Target::Plugin { recipient, grant }) =
            self.delivery_target(&p.sender, p.target.id())
            && matches!(&p.target, Target::Plugin { grant: original, .. } if *original == grant)
            && let Ok(cancel) = self.window.send_delivery(
                &p.sender,
                &recipient,
                HostEvent::ReceiveText {
                    delivery_id: id,
                    sender: p.sender.installed.plugin_id.clone(),
                    contract: grant.contract.clone(),
                    text,
                },
            )
        {
            if !self.deliveries.grants.contains(&grant) {
                if self.deliveries.grants.len() == 64 {
                    self.deliveries.grants.remove(0);
                }
                self.deliveries.grants.push(grant);
            }
            p.stage = Stage::Sent(cancel);
            self.deliveries.pending = Some(p);
            out.effects.push(PluginSideEffect::DeliveryTimeout(id));
        } else {
            self.reply_delivery(&p.sender, p.request, Outcome::Failed);
        }
        out
    }

    pub(super) fn resolve_delivery(&mut self, receiver: &Binding, id: Id, outcome: Outcome) {
        if let Some(p) = self.deliveries.pending.take_if(|p| {
            p.id == id
                && receiver.is_live()
                && matches!(&p.target, Target::Plugin { recipient, grant }
                    if recipient.plugin_id == receiver.installed.plugin_id && identity(&receiver.installed) == grant.to)
                && matches!(&p.stage,Stage::Sent(cancel) if !cancel.is_cancelled())
        }) {
            self.reply_delivery(&p.sender, p.request, outcome);
        }
    }

    pub(super) fn reconcile_delivery(&mut self) {
        if let Some(p) = &self.deliveries.pending
            && (matches!(&p.stage,Stage::Sent(cancel) if cancel.is_cancelled())
                || self.delivery_target(&p.sender, p.target.id()).as_ref() != Some(&p.target))
        {
            self.expire_delivery(p.id);
        }
    }

    pub(crate) fn expire_delivery(&mut self, id: Id) {
        if let Some(p) = self.deliveries.pending.take_if(|p| p.id == id) {
            let outcome = match p.stage {
                Stage::Awaiting(_) => Outcome::Failed,
                Stage::Sent(cancel) => {
                    cancel.cancel();
                    Outcome::Unknown
                }
            };
            self.reply_delivery(&p.sender, p.request, outcome);
        }
    }
}
