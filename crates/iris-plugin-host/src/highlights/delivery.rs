//! Window-local, single-flight use of the published notes.append v1 contract.
//! Approval and dispatch are separate steps. Never retry an uncertain result.
use super::{Highlights, Host, Invocation, Origin, Scene, same_window};
use crate::{
    grants::{Binding, Requester, Scope},
    install::{InstallStore, ReleaseVerifier, SelectedRelease},
    manifest::Registration,
};
use iris_api::{
    ApiVersion, PLUGIN_API_VERSION,
    v2::{
        Capability, DeliveryContract, DeliveryOutcome as Outcome, ErrorCode, HostCommand,
        HostEvent, Id, MESSAGE_LIMIT, Manifest,
    },
};
use iris_core::annotations::{Addition, AppendTarget, MINUTES_BYTES};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const UI: &[Capability] = &[
    Capability::UiSidebar,
    Capability::UiDockPanel,
    Capability::UiModal,
    Capability::UiToolbar,
];
const NOTES: &str = "iris.notes";

pub(super) fn ticket() -> Result<Id, ErrorCode> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
        (id <= i64::MAX as u64).then_some(id + 1)
    })
    .map(Id)
    .map_err(|_| ErrorCode::QuotaExceeded)
}

fn contract() -> DeliveryContract {
    DeliveryContract {
        id: "notes.append".into(),
        version: 1,
    }
}

fn supports_delivery(manifest: &Manifest) -> bool {
    manifest
        .api_version
        .as_deref()
        .and_then(ApiVersion::parse)
        .is_some_and(|api| api.supports(iris_api::CATALOG_API))
}

struct Recipient {
    origin: Origin,
    selection: SelectedRelease,
    version: ApiVersion,
}

/// The host chooses one exact registration or saved note before displaying
/// the review. No target, title, body or path is obtained from the sender.
pub struct Destination(Target);

enum Target {
    General(AppendTarget),
    Guest(Box<Recipient>),
}

impl Destination {
    pub fn general(target: AppendTarget) -> Result<Self, ErrorCode> {
        if target.media.is_some() || target.draft.is_some() || target.caret.is_some() {
            return Err(ErrorCode::Denied);
        }
        Ok(Self(Target::General(target)))
    }

    /// A delegate has its own scoped grant. No user-click authority crosses
    /// the boundary, so a ReceiveText event cannot forward the request.
    pub fn plugin(
        host: &Host<'_>,
        registered: &SelectedRelease,
        store: &InstallStore,
        trust: &impl ReleaseVerifier,
        binding: &Binding,
    ) -> Result<Self, ErrorCode> {
        let manifest = host
            .index
            .get(host.registration)
            .ok_or(ErrorCode::StaleHandle)?;
        let package = store
            .current(host.registration.id(), trust)
            .map_err(|_| ErrorCode::Denied)?
            .ok_or(ErrorCode::StaleHandle)?;
        let bytes = |m: &Manifest| {
            iris_base::bounded_json::encode(m, MESSAGE_LIMIT).map_err(|_| ErrorCode::Denied)
        };
        if host.instance == 0
            || !package.matches_selection(registered)
            || bytes(manifest)? != bytes(package.manifest())?
            || !supports_delivery(manifest)
            || manifest.entry.is_none()
            || !manifest.delivery_contracts.contains(&contract())
            || !matches!(host.access.requester, Requester::Plugin(1..))
            || host.access != binding.access()
            || !UI.contains(&host.access.capability)
        {
            return Err(ErrorCode::Denied);
        }
        let origin = Origin {
            registration: host.registration.clone(),
            instance: host.instance,
            scope: host.scope,
            binding: binding.clone(),
        };
        if !origin.valid(host) {
            return Err(ErrorCode::Denied);
        }
        Ok(Self(Target::Guest(Box::new(Recipient {
            origin,
            selection: registered.clone(),
            version: ApiVersion::parse(&manifest.version).ok_or(ErrorCode::Unsupported)?,
        }))))
    }

    fn accepts(&self, host: &Host<'_>, dependency: &str) -> Result<(), ErrorCode> {
        let sender = host
            .index
            .get(host.registration)
            .ok_or(ErrorCode::StaleHandle)?;
        if !supports_delivery(sender) {
            return Err(ErrorCode::Unsupported);
        }
        let dep = sender
            .dependencies
            .iter()
            .find(|d| d.id == dependency && d.contract.as_ref() == Some(&contract()))
            .ok_or(ErrorCode::Denied)?;
        let required = ApiVersion::parse(&dep.min_version).ok_or(ErrorCode::Unsupported)?;
        let valid = match &self.0 {
            Target::General(target) => {
                dependency == NOTES
                    && dep.github_spec.is_none()
                    && ApiVersion::parse(PLUGIN_API_VERSION)
                        .is_some_and(|api| api.supports(required))
                    && matches!(host.scope, Scope::Normal { profile, .. } if profile == target.profile.0)
            }
            Target::Guest(target) => {
                dependency == target.origin.registration.id()
                    && dependency != NOTES
                    && host.registration != &target.origin.registration
                    && host.index.get(&target.origin.registration).is_some()
                    && target.version >= required
                    && dep
                        .github_spec
                        .as_ref()
                        .map_or(target.selection.source().official, |repo| {
                            repo.eq_ignore_ascii_case(&target.selection.source().repository)
                        })
                    && target.origin.binding.access().requester == Requester::Plugin(host.instance)
                    && same_window(host.scope, target.origin.scope)
            }
        };
        valid.then_some(()).ok_or(ErrorCode::Denied)
    }
}

/// Only trusted native confirmation UI sees this metadata. Do not expose a
/// note handle to Wasm or store this summary as a reusable authorization.
pub struct Review {
    pub id: Id,
    pub sender: Registration,
    /// None for the native, structured insertion from note_highlight.
    pub recipient: Option<String>,
    pub note: Option<AppendTarget>,
    pub contract: Option<DeliveryContract>,
    pub bytes: usize,
    /// Display the exact staged payload. An editor may receive a late IME
    /// update after focus leaves it, and the playback clock keeps moving.
    pub preview: String,
}

pub struct Receipt {
    pub id: Id,
    pub outcome: Outcome,
    origin: Origin,
    request: Option<Id>,
}

impl Receipt {
    /// Move, never clone the receipt. Replacement sessions cannot receive it.
    pub fn into_event(self, sender: &Host<'_>) -> Option<HostEvent<()>> {
        if sender.registration != &self.origin.registration || !self.origin.valid(sender) {
            return None;
        }
        Some(HostEvent::DeliveryResult {
            request_id: self.request?,
            outcome: self.outcome,
        })
    }
}

enum Payload {
    Note {
        target: AppendTarget,
        item: Addition,
        point: Option<Box<(Scene, Origin)>>,
    },
    Guest {
        target: Box<Recipient>,
        text: String,
    },
}

struct Pending {
    id: Id,
    request: Option<Id>,
    event: Invocation,
    payload: Payload,
}

struct Sent {
    id: Id,
    request: Option<Id>,
    sender: Origin,
    receiver: Invocation,
}

#[derive(Default)]
pub struct Deliveries {
    review: Option<Pending>,
    sent: Option<Sent>,
}

pub enum Dispatch {
    /// The reviewed receiver took the message. Await its final storage receipt.
    Sent,
    Done(Receipt),
}

impl Deliveries {
    /// Explicit text entered in the native control of the selected sender.
    /// The window owns the request ID. No guest receives the input, target
    /// or receipt of this local action.
    pub fn review_minutes(
        &mut self,
        host: &Host<'_>,
        event: Invocation,
        target: AppendTarget,
        text: String,
    ) -> Result<Review, ErrorCode> {
        let command = HostCommand::DeliverText {
            request_id: ticket()?,
            dependency: NOTES.to_owned(),
            text,
        };
        self.request(host, event, command, Destination::general(target)?)
    }

    /// Read-only query for the notes.append path. The caller supplies the
    /// currently resolvable target, without starting its worker.
    pub fn availability(
        host: &mut Host<'_>,
        event: Invocation,
        command: &HostCommand,
        destination: Option<&Destination>,
    ) -> Result<HostEvent<()>, ErrorCode> {
        let HostCommand::CheckDependency {
            request_id,
            dependency,
        } = command
        else {
            return Err(ErrorCode::InvalidArgument);
        };
        if request_id.0 == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        if !host
            .index
            .get(host.registration)
            .is_some_and(supports_delivery)
        {
            return Err(ErrorCode::Unsupported);
        }
        let available = destination.is_some_and(|d| d.accepts(host, dependency).is_ok());
        event.finish(host, UI, || HostEvent::DependencyAvailability {
            request_id: *request_id,
            available,
        })
    }

    fn prepare(
        &mut self,
        event: Invocation,
        request: Option<Id>,
        payload: Payload,
        bytes: usize,
    ) -> Result<Review, ErrorCode> {
        if self.review.is_some() || self.sent.is_some() {
            return Err(ErrorCode::Backpressure);
        }
        let id = ticket()?;
        let (recipient, note) = match &payload {
            Payload::Note { target, .. } => (NOTES.to_owned(), Some(*target)),
            Payload::Guest { target, .. } => (target.origin.registration.id().to_owned(), None),
        };
        let preview = match &payload {
            Payload::Note {
                item: Addition::Minutes(text),
                ..
            }
            | Payload::Guest { text, .. } => text.clone(),
            Payload::Note {
                item: Addition::Highlight(at),
                ..
            } => {
                let ms = at.position_ms;
                format!(
                    "高能点  {:02}:{:02}:{:02}.{:03}",
                    ms / 3_600_000,
                    ms / 60_000 % 60,
                    ms / 1000 % 60,
                    ms % 1000
                )
            }
            _ => return Err(ErrorCode::InvalidArgument),
        };
        let sender = event.origin.registration.clone();
        self.review = Some(Pending {
            id,
            request,
            event,
            payload,
        });
        Ok(Review {
            id,
            sender,
            recipient: request.map(|_| recipient),
            note,
            contract: request.map(|_| contract()),
            bytes,
            preview,
        })
    }

    /// Only the originating user's panel command can enter this branch.
    pub fn request(
        &mut self,
        host: &Host<'_>,
        event: Invocation,
        command: HostCommand,
        destination: Destination,
    ) -> Result<Review, ErrorCode> {
        if !event.matches(host, UI) {
            return Err(ErrorCode::Denied);
        }
        let HostCommand::DeliverText {
            request_id,
            dependency,
            text,
        } = command
        else {
            return Err(ErrorCode::InvalidArgument);
        };
        if request_id.0 == 0
            || text.trim().is_empty()
            || text.len() > MINUTES_BYTES
            || iris_base::text::has_disallowed_multiline_char(&text)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        destination.accepts(host, &dependency)?;
        let bytes = text.len();
        let payload = match destination.0 {
            Target::General(target) => Payload::Note {
                target,
                item: Addition::Minutes(text),
                point: None,
            },
            Target::Guest(target) => Payload::Guest { target, text },
        };
        self.prepare(event, Some(request_id), payload, bytes)
    }

    pub fn highlight(
        &mut self,
        host: &Host<'_>,
        event: Invocation,
        analysis: &Highlights,
        selected: AppendTarget,
        position: Position<'_>,
    ) -> Result<Review, ErrorCode> {
        if !event.matches(host, &[Capability::ReadState])
            || selected.media != Some(position.scene.key)
            || selected.profile != position.scene.key.profile
        {
            return Err(ErrorCode::Denied);
        }
        let (source, at) = analysis.nearest(host, position.scene, position.ms, position.digest)?;
        let item = Addition::Highlight(at);
        let bytes = item
            .fragment(selected, None)
            .ok_or(ErrorCode::InvalidArgument)?
            .len();
        self.prepare(
            event,
            None,
            Payload::Note {
                target: selected,
                item,
                point: Some(Box::new((position.scene, source))),
            },
            bytes,
        )
    }

    fn take(&mut self, id: Id, guest: bool) -> Result<Pending, ErrorCode> {
        self.review
            .take_if(|p| p.id == id && matches!(p.payload, Payload::Guest { .. }) == guest)
            .ok_or(ErrorCode::StaleHandle)
    }

    pub fn reject(&mut self, id: Id) -> Result<Receipt, ErrorCode> {
        let p = self
            .review
            .take_if(|p| p.id == id)
            .ok_or(ErrorCode::StaleHandle)?;
        Ok(Receipt {
            id,
            origin: p.event.origin.clone(),
            request: p.request,
            outcome: Outcome::Rejected,
        })
    }

    /// Invoke only after explicit user confirmation. Supply the current
    /// selection again, or None when the target was closed or became busy.
    pub fn confirm_note(
        &mut self,
        id: Id,
        host: &mut Host<'_>,
        current: Option<AppendTarget>,
        scene: Option<Scene>,
        append: impl FnOnce(AppendTarget, Addition) -> Outcome,
    ) -> Result<Receipt, ErrorCode> {
        let p = self.take(id, false)?;
        let Payload::Note {
            target,
            item,
            point,
        } = p.payload
        else {
            return Err(ErrorCode::BadState);
        };
        let origin = p.event.origin.clone();
        let caps: &[Capability] = if point.is_some() {
            &[Capability::ReadState]
        } else {
            UI
        };
        let outcome = if Some(target) != current
            || point.is_some_and(|point| Some(point.0) != scene || !point.1.valid(host))
        {
            Outcome::Rejected
        } else {
            p.event
                .finish(host, caps, || append(target, item))
                .unwrap_or(Outcome::Rejected)
        };
        Ok(Receipt {
            id,
            origin,
            request: p.request,
            outcome,
        })
    }

    pub fn dispatch(
        &mut self,
        id: Id,
        sender: &mut Host<'_>,
        receiver: &mut Host<'_>,
        store: &InstallStore,
        trust: &impl ReleaseVerifier,
        post: impl FnOnce(&Registration, &crate::session::Call, HostEvent<()>) -> bool,
    ) -> Result<Dispatch, ErrorCode> {
        let p = self.take(id, true)?;
        let Payload::Guest { target, text } = p.payload else {
            return Err(ErrorCode::BadState);
        };
        let origin = p.event.origin.clone();
        let fail = || {
            Dispatch::Done(Receipt {
                id,
                request: p.request,
                origin: origin.clone(),
                outcome: Outcome::Failed,
            })
        };
        if receiver.registration != &target.origin.registration
            || !target.origin.valid(receiver)
            || receiver.access != target.origin.binding.access()
            || !same_window(sender.scope, receiver.scope)
            || !matches!(
                store.current(receiver.registration.id(), trust),
                Ok(Some(pkg)) if pkg.matches_selection(&target.selection)
            )
            || p.event.finish(sender, UI, || ()).is_err()
        {
            return Ok(fail());
        }
        let until = Instant::now() + Duration::from_secs(15);
        let Ok(call) = receiver.session.begin(
            receiver.index,
            &target.origin.binding,
            receiver.scope,
            receiver.access,
            until,
        ) else {
            return Ok(fail());
        };
        let sender_id = origin.registration.id().to_owned();
        let sent = Sent {
            id,
            request: p.request,
            sender: origin,
            receiver: Invocation {
                origin: target.origin,
                call,
            },
        };
        let event = HostEvent::ReceiveText {
            delivery_id: id,
            sender: sender_id,
            contract: contract(),
            text,
        };
        // A failure after the handoff can mean the write already happened.
        if !post(
            &sent.receiver.origin.registration,
            &sent.receiver.call,
            event,
        ) {
            return Ok(Dispatch::Done(Receipt {
                id,
                request: sent.request,
                origin: sent.sender,
                outcome: Outcome::Unknown,
            }));
        }
        self.sent = Some(sent);
        Ok(Dispatch::Sent)
    }

    pub fn resolve(
        &mut self,
        receiver: &mut Host<'_>,
        reply: &HostCommand,
    ) -> Result<Receipt, ErrorCode> {
        let HostCommand::ResolveDelivery {
            delivery_id,
            outcome,
        } = reply
        else {
            return Err(ErrorCode::InvalidArgument);
        };
        let p = self
            .sent
            .take_if(|p| {
                p.id == *delivery_id
                    && p.receiver.origin.registration == *receiver.registration
                    && p.receiver.origin.instance == receiver.instance
                    && p.receiver.origin.scope == receiver.scope
                    && p.receiver.origin.binding.access() == receiver.access
            })
            .ok_or(ErrorCode::StaleHandle)?;
        let cap = p.receiver.origin.binding.access().capability;
        let outcome = p
            .receiver
            .finish(receiver, &[cap], || *outcome)
            .unwrap_or(Outcome::Unknown);
        Ok(Receipt {
            id: p.id,
            request: p.request,
            origin: p.sender,
            outcome,
        })
    }

    /// Run on a timer and whenever a source is detached, revoked or exits.
    pub fn reconcile(&mut self, sender: &Host<'_>, receiver: Option<&Host<'_>>) -> Option<Receipt> {
        if let Some(p) = self.review.take_if(|p| {
            !p.event.origin.valid(sender)
                || p.event.call.deadline().is_expired()
                || p.event.call.cancel_token().is_cancelled()
                || match &p.payload {
                    Payload::Guest { target, .. } => {
                        receiver.is_none_or(|h| !target.origin.valid(h))
                    }
                    Payload::Note { point, .. } => {
                        point.as_ref().is_some_and(|p| !p.1.valid(sender))
                    }
                }
        }) {
            return Some(Receipt {
                id: p.id,
                request: p.request,
                origin: p.event.origin.clone(),
                outcome: Outcome::Rejected,
            });
        }
        let p = self.sent.take_if(|p| {
            !p.sender.valid(sender)
                || receiver.is_none_or(|host| {
                    !p.receiver
                        .matches(host, &[p.receiver.origin.binding.access().capability])
                })
        })?;
        Some(Receipt {
            id: p.id,
            request: p.request,
            origin: p.sender,
            outcome: Outcome::Unknown,
        })
    }
}

/// Verified playback position and the canonical URI digest, never a URI.
#[derive(Clone, Copy)]
pub struct Position<'a> {
    pub scene: Scene,
    pub ms: u64,
    pub digest: &'a str,
}
