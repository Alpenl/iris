//! One bounded playback subscription for this worker and view. The stored
//! projection is disposable; it is never the source of playback truth.
use super::{
    Binding, Call, Capability, ErrorCode, HostEvent, ManifestIndex, Requester, Runtime, Scope,
};
use iris_api::v2::{COMMAND_LIMIT, Generation, source::PlaybackSnapshot};
use iris_base::rt::CancelToken;
use std::{collections::VecDeque, time::Instant};

pub(super) struct Feed {
    lease: Call,
    binding: Binding,
    generation: Generation,
    snapshot: Option<PlaybackSnapshot>,
    queue: VecDeque<HostEvent<()>>,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    // The media is already gone. The producer must retry the exact close
    // after the consumer makes room, without losing earlier discrete events.
    Closing,
    Closed,
}

fn signal(event: &HostEvent<()>) -> Option<Generation> {
    match event {
        HostEvent::Tick { generation, .. } | HostEvent::StateChanged { generation, .. } => {
            Some(*generation)
        }
        _ => None,
    }
}

/// Issued to one consumer. Reopening an identical scope creates a new lease,
/// so old callbacks cannot consume or cancel a replacement queue.
#[derive(Clone)]
pub struct Subscription(Call);

impl Subscription {
    pub fn same_subscription(&self, other: &Self) -> bool {
        self.0.cancel_token().same_token(other.0.cancel_token())
    }

    pub fn cancel(&self) {
        self.0.cancel_token().cancel();
    }

    pub fn check(&self) -> Result<(), ErrorCode> {
        if self.0.worker().is_cancelled() || self.0.cancel_token().is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if self.0.deadline().is_expired() {
            return Err(ErrorCode::Timeout);
        }
        Ok(())
    }
}

impl Feed {
    /// Within one uninterrupted generation, retain the last timing and state
    /// in arrival order. Never replace a seek, a close, or an earlier segment.
    fn coalesce(&mut self, event: &HostEvent<()>) {
        let Some(generation) = signal(event) else {
            return;
        };
        let replaced = self
            .queue
            .iter()
            .rev()
            .take_while(|old| signal(old) == Some(generation))
            .position(|old| std::mem::discriminant(old) == std::mem::discriminant(event));
        if let Some(distance) = replaced {
            self.queue.remove(self.queue.len() - 1 - distance);
        }
    }

    pub(super) fn live(&self) -> bool {
        !self.lease.worker().is_cancelled()
            && !self.lease.cancel_token().is_cancelled()
            && !self.lease.deadline().is_expired()
    }
}

impl Runtime {
    /// Only a live worker with an explicit ReadState decision can subscribe.
    /// A duplicate neither allocates a second queue nor extends the first lease.
    pub fn subscribe(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        binding: &Binding,
        access: super::Access,
        generation: Generation,
        deadline: Instant,
    ) -> Result<Subscription, ErrorCode> {
        self.expire(index);
        if self.scope != current
            || binding.access() != access
            || matches!(current, Scope::Normal { media, .. } if media != generation.media.0)
            || index.get(&self.registration).is_none()
        {
            return Err(ErrorCode::StaleHandle);
        }
        if !self.session.is_active()
            || access.capability != Capability::ReadState
            || access.requester != Requester::User
            || !matches!(current, Scope::Normal {profile, window, view, media}
                if profile != 0 && window != 0 && view != 0 && media != 0)
        {
            return Err(ErrorCode::Denied);
        }
        if let Some(feed) = &self.feed {
            return if feed.phase == Phase::Open
                && feed.binding.same_grant(binding)
                && feed.generation == generation
            {
                Ok(Subscription(feed.lease.clone()))
            } else {
                Err(ErrorCode::StaleHandle)
            };
        }
        let lease = self
            .session
            .begin(index, binding, current, access, deadline)?;
        let ticket = Subscription(lease.clone());
        self.feed = Some(Feed {
            lease,
            binding: binding.clone(),
            generation,
            snapshot: None,
            queue: VecDeque::new(),
            phase: Phase::Open,
        });
        Ok(ticket)
    }

    fn playback(&mut self, index: &ManifestIndex, current: Scope) -> Result<&mut Feed, ErrorCode> {
        self.expire(index);
        if index.get(&self.registration).is_none() {
            return Err(ErrorCode::StaleHandle);
        }
        if self.scope != current {
            return Err(ErrorCode::StaleHandle);
        }
        self.feed.as_mut().ok_or(ErrorCode::Denied)
    }

    fn consumer(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
    ) -> Result<&mut Feed, ErrorCode> {
        let feed = self.playback(index, current)?;
        if !feed
            .lease
            .cancel_token()
            .same_token(subscription.0.cancel_token())
        {
            return Err(ErrorCode::StaleHandle);
        }
        subscription.check()?;
        Ok(feed)
    }

    /// Delayed callbacks must retain the subscription they observed. A new
    /// subscription can use the identical scope, grant and media generation.
    pub fn publish_to(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
        event: &HostEvent<()>,
    ) -> Result<(), ErrorCode> {
        self.consumer(index, current, subscription)?;
        self.publish(index, current, event)
    }

    /// Called synchronously with the current host-owned projection.
    /// Text payloads and command results have no broadcast route.
    pub fn publish(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        event: &HostEvent<()>,
    ) -> Result<(), ErrorCode> {
        let registration = self.registration.clone();
        let feed = self.playback(index, current)?;
        let manifest = index.get(&registration).ok_or(ErrorCode::StaleHandle)?;
        let opted_in = |name: &str| manifest.subscribe_events.iter().any(|kind| kind == name);
        let retry_close = feed.phase == Phase::Closing
            && matches!(event, HostEvent::MediaClosed { generation } if *generation == feed.generation);
        if feed.phase != Phase::Open && !retry_close {
            return Err(ErrorCode::StaleHandle);
        }
        let (generation, event) = match event {
            HostEvent::Tick {
                generation,
                position,
                duration,
                paused,
            } => {
                timing(*position, *duration)?;
                (
                    *generation,
                    HostEvent::Tick {
                        generation: *generation,
                        position: *position,
                        duration: *duration,
                        paused: *paused,
                    },
                )
            }
            HostEvent::StateChanged {
                generation,
                snapshot,
            } => {
                if snapshot.media.is_some_and(|id| id != generation.media) {
                    return Err(ErrorCode::StaleHandle);
                }
                timing(snapshot.position, snapshot.duration)?;
                // Never clone the supplied object: title, URL, tracks and
                // chapters may contain private contents of unbounded size.
                let projection = PlaybackSnapshot {
                    media: snapshot.media,
                    position: snapshot.position,
                    duration: snapshot.duration,
                    paused: snapshot.paused,
                    is_live: snapshot.is_live,
                    buffering: snapshot.buffering,
                    ..PlaybackSnapshot::default()
                };
                (
                    *generation,
                    HostEvent::StateChanged {
                        generation: *generation,
                        snapshot: projection,
                    },
                )
            }
            HostEvent::Seeked {
                generation,
                position,
            } if opted_in("seeked") => {
                timing(*position, 0.0)?;
                (
                    *generation,
                    HostEvent::Seeked {
                        generation: *generation,
                        position: *position,
                    },
                )
            }
            HostEvent::MediaEnded { generation } if opted_in("media_ended") => (
                *generation,
                HostEvent::MediaEnded {
                    generation: *generation,
                },
            ),
            HostEvent::QueueChanged {
                len,
                current_index,
                order,
            } if opted_in("queue_changed") => {
                if current_index.is_some_and(|index| index >= *len) {
                    return Err(ErrorCode::InvalidArgument);
                }
                (
                    feed.generation,
                    HostEvent::QueueChanged {
                        len: *len,
                        current_index: *current_index,
                        order: *order,
                    },
                )
            }
            HostEvent::MediaClosed { generation } => (
                *generation,
                HostEvent::MediaClosed {
                    generation: *generation,
                },
            ),
            _ => return Err(ErrorCode::Denied),
        };
        if generation.media != feed.generation.media
            || generation.context != feed.generation.context
            || generation.seek < feed.generation.seek
        {
            return Err(ErrorCode::StaleHandle);
        }
        if matches!(event, HostEvent::MediaClosed { .. }) {
            // A subscription controls notification delivery only. It cannot
            // keep a snapshot alive after this exact media has closed.
            feed.snapshot = None;
            if !opted_in("media_closed") {
                feed.lease.cancel_token().cancel();
                self.prune();
                return Err(ErrorCode::Denied);
            }
            feed.generation = generation;
            feed.phase = Phase::Closing;
        }
        feed.coalesce(&event);
        if feed.queue.len() >= COMMAND_LIMIT {
            return Err(ErrorCode::Backpressure);
        }
        feed.generation = generation;
        match &event {
            HostEvent::StateChanged { snapshot, .. } => feed.snapshot = Some(snapshot.clone()),
            HostEvent::Tick {
                position,
                duration,
                paused,
                ..
            } => {
                if let Some(snapshot) = &mut feed.snapshot {
                    snapshot.position = *position;
                    snapshot.duration = *duration;
                    snapshot.paused = *paused;
                }
            }
            HostEvent::Seeked { position, .. } => {
                if let Some(snapshot) = &mut feed.snapshot {
                    snapshot.position = *position;
                }
            }
            HostEvent::MediaClosed { .. } => feed.phase = Phase::Closed,
            _ => {}
        }
        feed.queue.push_back(event);
        Ok(())
    }

    /// One synchronous turn on the existing worker. The feed already owns
    /// one pending Call. Do not reserve another command or extend its lease.
    pub(crate) fn deliver_playback(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
        binding: &Binding,
        worker: &CancelToken,
        send: impl FnOnce(&Call, Generation, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Result<bool, ErrorCode> {
        let feed = self.consumer(index, current, subscription)?;
        if !feed.binding.same_grant(binding) || !feed.lease.worker().same_token(worker) {
            return Err(ErrorCode::StaleHandle);
        }
        let Some(event) = feed.queue.pop_front() else {
            if feed.phase == Phase::Closed {
                subscription.cancel();
                self.prune();
            }
            return Ok(false);
        };
        let generation = feed.generation;
        let close = matches!(event, HostEvent::MediaClosed { .. });
        let response = send(&feed.lease, generation, event);
        let fault = matches!(
            response,
            Err(ErrorCode::Timeout
                | ErrorCode::IoError
                | ErrorCode::Internal
                | ErrorCode::QuotaExceeded)
        );
        let result = subscription.check().and(response).and_then(|bytes| {
            let commands = super::decode(&bytes, Capability::ReadState, None)?;
            if !commands.is_empty() {
                return Err(ErrorCode::Denied);
            }
            Ok(true)
        });
        // A guest-reported error is not transport fault evidence. Never
        // retry a callback after control has reached guest code.
        if fault {
            self.fault(worker);
        } else if close || result.is_err() {
            subscription.cancel();
            self.prune();
        }
        result
    }

    /// Consume at the worker boundary. The caller must discard any staged
    /// bytes if the associated call or worker is cancelled before transfer.
    pub fn next_event(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
    ) -> Result<Option<HostEvent<()>>, ErrorCode> {
        let feed = self.consumer(index, current, subscription)?;
        let event = feed.queue.pop_front();
        // The consumer may still be validating the final event. Only retire
        // when it asks for the next one, or on an explicit cancellation.
        if event.is_none() && feed.phase == Phase::Closed {
            feed.lease.cancel_token().cancel();
            self.prune();
        }
        Ok(event)
    }

    pub fn snapshot(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
    ) -> Result<Option<PlaybackSnapshot>, ErrorCode> {
        Ok(self
            .consumer(index, current, subscription)?
            .snapshot
            .clone())
    }
}

fn timing(position: f64, duration: f64) -> Result<(), ErrorCode> {
    if !position.is_finite() || !duration.is_finite() || position < 0.0 || duration < 0.0 {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
