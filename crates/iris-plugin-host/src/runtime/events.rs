//! One bounded playback subscription for this worker and view. The stored
//! projection is disposable; it is never the source of playback truth.
use super::{
    Binding, Call, Capability, ErrorCode, HostEvent, ManifestIndex, Requester, Runtime, Scope,
};
use iris_api::v2::{COMMAND_LIMIT, Generation, source::PlaybackSnapshot};
use std::{collections::VecDeque, time::Instant};

pub(super) struct Feed {
    lease: Call,
    binding: Binding,
    generation: Generation,
    snapshot: Option<PlaybackSnapshot>,
    queue: VecDeque<HostEvent<()>>,
    closed: bool,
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
            || index.get(&self.registration).is_none()
        {
            return Err(ErrorCode::StaleHandle);
        }
        if !self.session.is_active()
            || access.capability != Capability::ReadState
            || access.requester != Requester::User
        {
            return Err(ErrorCode::Denied);
        }
        if let Some(feed) = &self.feed {
            return if feed.binding.same_grant(binding) && feed.generation == generation {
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
            closed: false,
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

    /// Called with the current host-owned projection. Never forward a generic
    /// event wholesale; text payloads and command results have no broadcast route.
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
        if feed.closed {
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
            HostEvent::MediaClosed { generation } if opted_in("media_closed") => (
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
        // Only adjacent high-frequency signals may be replaced. Never
        // reorder across a discrete event or drop an unconsumed completion.
        if matches!(
            (&event, feed.queue.back()),
            (HostEvent::Tick { .. }, Some(HostEvent::Tick { .. }))
                | (
                    HostEvent::StateChanged { .. },
                    Some(HostEvent::StateChanged { .. })
                )
        ) {
            feed.queue.pop_back();
        } else if feed.queue.len() >= COMMAND_LIMIT {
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
            HostEvent::MediaClosed { .. } => {
                feed.closed = true;
                feed.snapshot = None;
            }
            _ => {}
        }
        feed.queue.push_back(event);
        Ok(())
    }

    /// Consume at the worker boundary. The caller must discard any staged
    /// bytes if the associated call or worker is cancelled before transfer.
    pub fn next_event(
        &mut self,
        index: &ManifestIndex,
        current: Scope,
        subscription: &Subscription,
    ) -> Result<Option<HostEvent<()>>, ErrorCode> {
        Ok(self
            .consumer(index, current, subscription)?
            .queue
            .pop_front())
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
