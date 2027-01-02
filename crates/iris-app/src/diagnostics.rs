//! Session-only diagnostics. Each window owns its counts. Private windows and
//! recovery sessions never share another window's events. Record accepted events
//! synchronously at their source, never by replaying logs or imported settings.
use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{Arc, Weak},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    Normal,
    Safe,
    Private,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
    Usage,
    Errors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Unavailable,
    Off,
    On,
}

/// No media attributes, exact timings, free text or caller-supplied labels.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Metric {
    Open,
    PlayPause,
    Seek,
    SwitchAudio,
    FirstFrameUnderOneSecond,
    FirstFrameOneToThreeSeconds,
    FirstFrameAtLeastThreeSeconds,
}

impl Metric {
    pub fn first_frame(duration: Duration) -> Self {
        match duration.as_secs() {
            0 => Self::FirstFrameUnderOneSecond,
            1..=2 => Self::FirstFrameOneToThreeSeconds,
            _ => Self::FirstFrameAtLeastThreeSeconds,
        }
    }
}

/// The desktop maps known failures to these codes. There is deliberately no
/// fallback carrying an OS error, a backend message or an arbitrary number.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Fault {
    Open,
    ImageLimit,
    Decoder,
    Audio,
    Render,
    Surface,
    Worker,
}

impl Fault {
    pub fn category(self) -> &'static str {
        match self {
            Self::Render | Self::Surface => "video",
            Self::ImageLimit => "image",
            Self::Open | Self::Decoder | Self::Audio | Self::Worker => "player",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ImageLimit => "image_limit",
            Self::Decoder => "decoder",
            Self::Audio => "audio",
            Self::Render => "render",
            Self::Surface => "surface",
            Self::Worker => "worker",
        }
    }
}

pub type ErrorCounts = BTreeMap<Fault, u16>;
pub type UsageCounts = BTreeMap<Metric, u16>;

/// The complete field allowlist seen by both preview and handoff. In particular
/// an error summary never carries a usage heartbeat or build metadata.
pub enum Report<'a> {
    Usage {
        version: &'static str,
        platform: &'static str,
        counts: &'a UsageCounts,
    },
    Errors {
        counts: &'a ErrorCounts,
    },
}

fn usage_report(counts: &UsageCounts) -> Report<'_> {
    Report::Usage {
        version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        counts,
    }
}

// Only the owner has a strong reference. Any edit via make_mut detaches
// outstanding weak previews. Clearing an interval drops its data immediately.
// Closed key sets bound cardinality, and large counts never wrap.
fn increment<K: Ord + Copy>(counts: &mut Arc<BTreeMap<K, u16>>, key: K) {
    let n = Arc::make_mut(counts).entry(key).or_default();
    *n = n.saturating_add(1);
}

#[derive(Clone, Debug)]
pub struct LocalPreview(Weak<ErrorCounts>);

impl PartialEq for LocalPreview {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Eq for LocalPreview {}

impl LocalPreview {
    /// Only Diagnostics owns the strong reference. A new error, a clear or
    /// dropping the window invalidates the ticket even on a background job.
    pub fn live(&self) -> bool {
        self.0.strong_count() > 0
    }
}

/// Window lifetime guard shared with feedback previews and background draft/export
/// jobs. Revoked immediately by [`Diagnostics::close`] in every scope (Normal,
/// Safe, Private).
#[derive(Clone, Debug, Default)]
pub struct WindowLive(Weak<Scope>);

impl WindowLive {
    pub fn live(&self) -> bool {
        self.0.strong_count() > 0
    }

    pub fn belongs_to(&self, owner: &Diagnostics) -> bool {
        owner
            .scope
            .as_ref()
            .is_some_and(|scope| Arc::downgrade(scope).ptr_eq(&self.0))
    }
}
pub struct Preview(Pending);

enum Pending {
    Usage(Weak<UsageCounts>),
    Errors(Weak<ErrorCounts>),
}

/// Display only. A count does not authorize export, clearing or delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalStatus {
    pub recording: bool,
    pub count: u32,
}

pub struct Diagnostics {
    scope: Option<Arc<Scope>>,
    recording: bool,
    status: [Status; 2],
    local: Arc<ErrorCounts>,
    usage: Arc<UsageCounts>,
    errors: Arc<ErrorCounts>,
}

impl Diagnostics {
    pub fn new(scope: Scope) -> Self {
        Self {
            scope: Some(Arc::new(scope)),
            recording: scope != Scope::Private,
            status: [Status::Unavailable; 2],
            local: Arc::default(),
            usage: Arc::default(),
            errors: Arc::default(),
        }
    }

    /// This window's bounded counters only. Even a mismatched view must not
    /// show the normal session's total in a private or recovery window.
    pub fn local_status(&self, scope: Scope) -> Option<LocalStatus> {
        (self.scope.as_deref() == Some(&scope) && scope != Scope::Private).then(|| LocalStatus {
            recording: self.recording,
            count: self.local.values().copied().map(u32::from).sum(),
        })
    }

    /// The window identity outlives each counter interval and is revoked
    /// on close. It is never serialized or handed to a receiver.
    pub(crate) fn normal_window(&self) -> Option<Weak<Scope>> {
        let scope = self.scope.as_ref()?;
        (*scope.as_ref() == Scope::Normal).then(|| Arc::downgrade(scope))
    }

    /// Window lifetime guard revoked immediately by [`Self::close`] across all
    /// scopes (Normal, Safe, Private) so plain-text feedback exports and drafts
    /// cannot outlive window close.
    pub fn window_live(&self) -> WindowLive {
        WindowLive(self.scope.as_ref().map_or_else(Weak::new, Arc::downgrade))
    }

    /// Pause future local counts without discarding an inspected summary.
    pub fn set_local_recording(&mut self, recording: bool) {
        if matches!(self.scope.as_deref(), Some(Scope::Normal | Scope::Safe)) {
            self.recording = recording;
        }
    }

    pub fn close(&mut self) {
        self.scope = None;
        self.recording = false;
        self.clear_local();
        for ch in [Channel::Usage, Channel::Errors] {
            self.set_status(ch, Status::Unavailable);
        }
    }

    pub fn status(&self, channel: Channel) -> Status {
        self.status[channel as usize]
    }

    pub fn set_available(&mut self, channel: Channel, available: bool) {
        if !available {
            self.set_status(channel, Status::Unavailable);
        } else if self.scope.as_deref() == Some(&Scope::Normal)
            && self.status(channel) == Status::Unavailable
        {
            self.set_status(channel, Status::Off);
        }
    }

    pub fn set_consent(&mut self, channel: Channel, granted: bool) {
        if self.status(channel) != Status::Unavailable {
            self.set_status(channel, if granted { Status::On } else { Status::Off });
        }
    }

    fn set_status(&mut self, channel: Channel, status: Status) {
        if self.status(channel) != status {
            self.status[channel as usize] = status;
            match channel {
                Channel::Usage => self.usage = Arc::default(),
                Channel::Errors => self.errors = Arc::default(),
            }
        }
    }

    pub fn record_open<T, E>(&mut self, result: &Result<T, E>) {
        if result.is_ok() {
            self.record_usage(Metric::Open);
        } else {
            self.record_error(Fault::Open);
        }
    }

    pub fn record_usage(&mut self, metric: Metric) {
        if self.status(Channel::Usage) == Status::On {
            increment(&mut self.usage, metric);
        }
    }

    pub fn record_error(&mut self, fault: Fault) {
        if self.recording {
            increment(&mut self.local, fault);
        }
        if self.status(Channel::Errors) == Status::On {
            increment(&mut self.errors, fault);
        }
    }

    pub fn clear_local(&mut self) {
        self.local = Arc::default();
    }

    // Sorted, bounded human-readable text. Never an input to automatic reports.
    fn local_text(&self) -> String {
        let mut text = String::new();
        for (fault, count) in self.local.iter() {
            let _ = writeln!(text, "{} {} {count}", fault.category(), fault.code());
        }
        text
    }

    pub fn current_local(&self, preview: &LocalPreview) -> bool {
        preview.0.ptr_eq(&Arc::downgrade(&self.local))
    }

    /// Render the same typed rows that produced the reviewed text. An old
    /// ticket must not reveal new events, even if the total stayed the same.
    pub fn reviewed_counts(&self, preview: &LocalPreview) -> Option<&ErrorCounts> {
        self.current_local(preview).then_some(&self.local)
    }

    /// Standalone, local-only export. An empty counter set still belongs to
    /// a particular window and revision. No paths, device IDs or logs.
    pub fn local_report(&self, scope: Scope) -> Option<(String, LocalPreview)> {
        self.local_status(scope)?;
        Some((
            format!(
                "Iris {}\n{}\n{}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                self.local_text()
            ),
            LocalPreview(Arc::downgrade(&self.local)),
        ))
    }

    pub fn preview_local(&self, show: impl FnOnce(&str)) -> Option<LocalPreview> {
        (!self.local.is_empty()).then(|| {
            show(&self.local_text());
            LocalPreview(Arc::downgrade(&self.local))
        })
    }

    /// A separate user-selected local export. It neither grants consent nor
    /// consumes either pending summary.
    pub fn export_local<R>(
        &self,
        preview: LocalPreview,
        save: impl FnOnce(&str) -> R,
    ) -> Option<R> {
        self.current_local(&preview)
            .then(|| save(&self.local_text()))
    }

    pub fn preview(&self, channel: Channel, show: impl FnOnce(Report<'_>)) -> Option<Preview> {
        if self.status(channel) != Status::On {
            return None;
        }
        match channel {
            Channel::Usage if !self.usage.is_empty() => {
                show(usage_report(&self.usage));
                Some(Preview(Pending::Usage(Arc::downgrade(&self.usage))))
            }
            Channel::Errors if !self.errors.is_empty() => {
                show(Report::Errors {
                    counts: &self.errors,
                });
                Some(Preview(Pending::Errors(Arc::downgrade(&self.errors))))
            }
            _ => None,
        }
    }

    /// Synchronously hand exactly the reviewed batch to an enabled adapter.
    /// None means stale, revoked or already consumed. Remove before calling
    /// out so a receiver failure, including an unknown result, is never retried.
    pub fn publish<R>(
        &mut self,
        preview: Preview,
        handoff: impl FnOnce(Report<'_>) -> R,
    ) -> Option<R> {
        match preview.0 {
            Pending::Usage(id)
                if self.status(Channel::Usage) == Status::On
                    && id.ptr_eq(&Arc::downgrade(&self.usage)) =>
            {
                let counts = std::mem::take(&mut self.usage);
                Some(handoff(usage_report(&counts)))
            }
            Pending::Errors(id)
                if self.status(Channel::Errors) == Status::On
                    && id.ptr_eq(&Arc::downgrade(&self.errors)) =>
            {
                let counts = std::mem::take(&mut self.errors);
                Some(handoff(Report::Errors { counts: &counts }))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Channel::{Errors, Usage};
    use Status::{Off, On, Unavailable};

    fn configured(scope: Scope) -> Diagnostics {
        let mut diagnostics = Diagnostics::new(scope);
        diagnostics.set_available(Usage, true);
        diagnostics.set_available(Errors, true);
        diagnostics
    }

    fn sample(d: &mut Diagnostics) {
        d.record_usage(Metric::Open);
        d.record_error(Fault::Decoder);
    }

    // Simulate separate receivers only here. Matching every field makes any
    // expansion of the outgoing data visible to the privacy tests.
    fn receive(report: Report<'_>) -> String {
        match report {
            Report::Usage {
                version,
                platform,
                counts,
            } => format!("{version} {platform} {counts:?}"),
            Report::Errors { counts } => counts
                .iter()
                .map(|(item, n)| format!("{} {} {n}", item.category(), item.code()))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    fn inspected(d: &Diagnostics, channel: Channel) -> Option<(Preview, String)> {
        let mut seen = String::new();
        Some((d.preview(channel, |r| seen = receive(r))?, seen))
    }

    #[test]
    fn fresh_install_and_unavailable_services_never_backfill() {
        let mut d = Diagnostics::new(Scope::Normal);
        for channel in [Usage, Errors] {
            d.set_consent(channel, true);
            assert_eq!(d.status(channel), Unavailable);
            sample(&mut d);
            d.set_available(channel, true);
            assert_eq!(d.status(channel), Off);
            d.set_consent(channel, true);
            assert!(inspected(&d, channel).is_none());
            d.set_available(channel, false);
        }
        let fresh = configured(Scope::Normal);
        assert_eq!(fresh.status(Usage), Off);
        assert_eq!(fresh.status(Errors), Off);
        assert!(fresh.preview_local(|_| panic!()).is_none());
    }

    #[test]
    fn disabled_counters_are_destroyed_before_another_opt_in_or_window_drop() {
        // preview() hides disabled channels. Checking only the next opt-in
        // would miss an implementation that kept the old batch until then.
        for revoked in [Usage, Errors] {
            for unavailable in [false, true] {
                let mut d = configured(Scope::Normal);
                for channel in [Usage, Errors] {
                    d.set_consent(channel, true);
                }
                sample(&mut d);
                let previous_usage = Arc::downgrade(&d.usage);
                let previous_errors = Arc::downgrade(&d.errors);
                let local = d.preview_local(|_| {}).unwrap();
                if unavailable {
                    d.set_available(revoked, false);
                } else {
                    d.set_consent(revoked, false);
                }
                assert_eq!(d.usage.is_empty(), revoked == Usage);
                assert_eq!(d.errors.is_empty(), revoked == Errors);
                assert_eq!(previous_usage.strong_count(), usize::from(revoked != Usage));
                assert_eq!(
                    previous_errors.strong_count(),
                    usize::from(revoked != Errors)
                );
                assert!(d.current_local(&local));
                sample(&mut d);
                assert_eq!(
                    d.usage.get(&Metric::Open).copied(),
                    (revoked != Usage).then_some(2)
                );
                assert_eq!(
                    d.errors.get(&Fault::Decoder).copied(),
                    (revoked != Errors).then_some(2)
                );
                let pending = d.preview_local(|_| {}).unwrap();
                d.close();
                assert!(!pending.live());
                assert!(d.usage.is_empty() && d.errors.is_empty() && d.local.is_empty());
                sample(&mut d);
                assert!(d.usage.is_empty() && d.errors.is_empty() && d.local.is_empty());
            }
        }
    }

    #[test]
    fn all_four_device_choices_are_independent_in_every_scope() {
        for scope in [Scope::Normal, Scope::Safe, Scope::Private] {
            for usage in [true, false] {
                for errors in [true, false] {
                    let mut d = configured(scope);
                    d.set_consent(Usage, usage);
                    d.set_consent(Errors, errors);
                    sample(&mut d);
                    assert_eq!(d.preview_local(|_| {}).is_some(), scope != Scope::Private);
                    for (channel, consent) in [(Usage, usage), (Errors, errors)] {
                        let allowed = consent && scope == Scope::Normal;
                        let preview = inspected(&d, channel);
                        assert_eq!(d.status(channel) == On, allowed);
                        assert_eq!(preview.is_some(), allowed);
                        if let Some((ticket, seen)) = preview {
                            assert_eq!(d.publish(ticket, receive), Some(seen));
                            assert!(inspected(&d, channel).is_none());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn consent_revocation_and_replacement_invalidate_reviews_without_affecting_the_other_channel() {
        for (revoked, remaining) in [(Usage, Errors), (Errors, Usage)] {
            let mut d = configured(Scope::Normal);
            d.set_consent(Usage, true);
            d.set_consent(Errors, true);
            sample(&mut d);
            let (old, _) = inspected(&d, revoked).unwrap();
            let (current, text) = inspected(&d, remaining).unwrap();
            d.set_consent(revoked, false);
            assert_eq!(d.publish(current, receive), Some(text));
            sample(&mut d);
            d.set_consent(revoked, true);
            assert!(inspected(&d, revoked).is_none());
            sample(&mut d);
            assert!(d.publish(old, |_| panic!()).is_none());
            let (replaced, _) = inspected(&d, revoked).unwrap();
            d.set_available(revoked, false);
            d.set_available(revoked, true);
            assert_eq!(d.status(revoked), Off);
            assert!(d.publish(replaced, |_| panic!()).is_none());
            assert_eq!(d.status(remaining), On);
        }
    }

    #[test]
    fn only_closed_fields_leave_the_host_and_exact_timings_are_bucketed() {
        let mut d = configured(Scope::Normal);
        d.set_consent(Usage, true);
        d.set_consent(Errors, true);
        let failed: Result<(), _> = Err(std::io::Error::other(
            "synthetic://user:secret@example.invalid/private.mov?token=synthetic",
        ));
        d.record_open(&failed);
        d.record_open(&failed);
        assert!(inspected(&d, Usage).is_none());
        let local = d
            .preview_local(|text| assert_eq!(text, "player open 2\n"))
            .unwrap();
        assert_eq!(
            d.export_local(local, str::to_owned).as_deref(),
            Some("player open 2\n")
        );
        d.record_usage(Metric::Seek);
        for millis in [137, 999, 1_000, 2_999, 3_000, 82_735] {
            d.record_usage(Metric::first_frame(Duration::from_millis(millis)));
        }
        let (errors, text) = inspected(&d, Errors).unwrap();
        assert_eq!(text, "player open 2");
        assert_eq!(d.publish(errors, receive), Some(text));
        let (usage, text) = inspected(&d, Usage).unwrap();
        let want = format!(
            "{} {} {{Seek: 1, FirstFrameUnderOneSecond: 2, FirstFrameOneToThreeSeconds: 2, FirstFrameAtLeastThreeSeconds: 2}}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
        );
        assert_eq!(text, want);
        assert_eq!(d.publish(usage, receive), Some(text));
    }

    #[test]
    fn local_previews_expire_on_edits_and_remain_separate_from_usage() {
        let mut d = configured(Scope::Normal);
        d.set_consent(Usage, true);
        d.set_consent(Errors, true);
        let opened = Ok::<_, ()>("/synthetic/private-user/private.mp4");
        d.record_open(&opened);
        assert!(inspected(&d, Errors).is_none());
        assert!(d.preview_local(|_| panic!()).is_none());
        let (usage, seen) = inspected(&d, Usage).unwrap();
        assert!(seen.ends_with("{Open: 1}"));
        assert!(!seen.contains("private"));
        d.record_error(Fault::Surface);
        let local = d.preview_local(|_| {}).unwrap();
        d.record_error(Fault::Open);
        assert!(d.export_local(local, |_| panic!()).is_none());
        let local = d.preview_local(|_| {}).unwrap();
        assert!(
            configured(Scope::Private)
                .export_local(local, |_| panic!())
                .is_none()
        );
        d.set_consent(Errors, false);
        let local = d
            .preview_local(|text| assert_eq!(text, "player open 1\nvideo surface 1\n"))
            .unwrap();
        assert_eq!(
            d.export_local(local, str::to_owned).as_deref(),
            Some("player open 1\nvideo surface 1\n")
        );
        assert_eq!(d.publish(usage, receive), Some(seen));
    }

    #[test]
    fn reviews_are_bound_to_one_owner_revision_and_purpose() {
        let mut d = configured(Scope::Normal);
        let mut other = configured(Scope::Normal);
        for target in [&mut d, &mut other] {
            target.set_consent(Errors, true);
            sample(target);
        }
        let (wrong, _) = inspected(&d, Errors).unwrap();
        assert!(other.publish(wrong, |_| panic!()).is_none());
        let (old, _) = inspected(&d, Errors).unwrap();
        sample(&mut d);
        assert!(d.publish(old, |_| panic!()).is_none());
        let (first, text) = inspected(&d, Errors).unwrap();
        let (replay, _) = inspected(&d, Errors).unwrap();
        assert_eq!(text, "player decoder 2");
        let mut receiver = vec![];
        assert_eq!(
            d.publish(first, |report| {
                receiver.push(receive(report));
                Err::<(), _>("unknown")
            }),
            Some(Err("unknown"))
        );
        assert_eq!(receiver, [text]);
        assert!(d.publish(replay, |_| panic!()).is_none());
        assert!(inspected(&d, Errors).is_none());
    }

    #[test]
    fn local_errors_are_bounded_and_never_borrow_an_automatic_permission() {
        let mut d = configured(Scope::Normal);
        for _ in 0..=u16::MAX {
            d.record_error(Fault::Audio);
        }
        let mut shown = String::new();
        let review = d.preview_local(|text| shown = text.to_owned()).unwrap();
        assert_eq!(shown, "player audio 65535\n");
        assert_eq!(d.export_local(review, str::to_owned), Some(shown));
        d.set_consent(Errors, true);
        assert!(inspected(&d, Errors).is_none());
        d.record_error(Fault::Surface);
        let review = d.preview_local(|_| {}).unwrap();
        d.clear_local();
        assert!(d.export_local(review, |_| panic!()).is_none());
        assert!(d.preview_local(|_| panic!()).is_none());
        assert_eq!(inspected(&d, Errors).unwrap().1, "video surface 1");
    }

    #[test]
    fn pausing_and_clearing_window_counts_leave_each_automatic_choice_alone() {
        for usage in [false, true] {
            for errors in [false, true] {
                let mut d = configured(Scope::Normal);
                d.set_consent(Usage, usage);
                d.set_consent(Errors, errors);
                sample(&mut d);
                let displayed = d.preview_local(|_| {}).unwrap();
                d.set_local_recording(false);
                sample(&mut d);
                assert!(d.current_local(&displayed));
                assert_eq!(
                    d.local_status(Scope::Normal),
                    Some(LocalStatus {
                        recording: false,
                        count: 1
                    })
                );
                let activity = inspected(&d, Usage);
                let automatic = inspected(&d, Errors);
                d.clear_local();
                assert!(!displayed.live());
                assert!(d.export_local(displayed, |_| panic!()).is_none());
                assert_eq!(d.local_status(Scope::Normal).unwrap().count, 0);
                assert_eq!(activity.is_some(), usage);
                assert_eq!(automatic.is_some(), errors);
                if let Some((ticket, text)) = activity {
                    assert!(text.ends_with("{Open: 2}"));
                    assert_eq!(d.publish(ticket, receive), Some(text));
                }
                if let Some((ticket, text)) = automatic {
                    assert_eq!(text, "player decoder 2");
                    assert_eq!(d.publish(ticket, receive), Some(text));
                }
                d.record_error(Fault::Audio);
                d.set_local_recording(true);
                assert!(d.preview_local(|_| panic!()).is_none());
                d.record_error(Fault::Surface);
                let local = d
                    .preview_local(|s| assert_eq!(s, "video surface 1\n"))
                    .unwrap();
                assert!(d.current_local(&local));
                assert_eq!(d.status(Usage) == On, usage);
                assert_eq!(d.status(Errors) == On, errors);
            }
        }
    }

    #[test]
    fn closing_invalidates_every_ticket_before_the_window_object_is_dropped() {
        let mut owner = configured(Scope::Normal);
        let mut peer = configured(Scope::Normal);
        for d in [&mut owner, &mut peer] {
            d.set_consent(Usage, true);
            d.set_consent(Errors, true);
            sample(d);
        }
        let displayed = owner.preview_local(|_| {}).unwrap();
        let peer_ticket = peer.preview_local(|_| {}).unwrap();
        assert!(!peer.current_local(&displayed));
        let old = [Usage, Errors].map(|channel| inspected(&owner, channel).unwrap().0);
        let stale = [Usage, Errors].map(|channel| inspected(&owner, channel).unwrap().0);
        owner.close();
        owner.close();
        assert!(!displayed.live());
        assert!(peer.current_local(&peer_ticket));
        owner.set_local_recording(true);
        for channel in [Usage, Errors] {
            owner.set_available(channel, true);
            owner.set_consent(channel, true);
            assert_eq!(owner.status(channel), Unavailable);
        }
        sample(&mut owner);
        assert!(owner.local_status(Scope::Normal).is_none());
        assert!(owner.preview_local(|_| panic!()).is_none());
        for ticket in old {
            assert!(owner.publish(ticket, |_| panic!()).is_none());
        }
        let mut reopened = configured(Scope::Normal);
        assert_eq!(reopened.local_status(Scope::Normal).unwrap().count, 0);
        for channel in [Usage, Errors] {
            assert_eq!(reopened.status(channel), Off);
            reopened.set_consent(channel, true);
        }
        sample(&mut reopened);
        assert!(!reopened.current_local(&displayed));
        for ticket in stale {
            assert!(reopened.publish(ticket, |_| panic!()).is_none());
        }
        for d in [&peer, &reopened] {
            assert_eq!(inspected(d, Errors).unwrap().1, "player decoder 1");
            assert!(inspected(d, Usage).unwrap().1.ends_with("{Open: 1}"));
        }
    }

    #[test]
    fn private_counts_stay_unavailable_and_safe_counts_cannot_cross_scopes() {
        let mut private = configured(Scope::Private);
        private.set_local_recording(true);
        sample(&mut private);
        assert!(private.preview_local(|_| panic!()).is_none());
        for scope in [Scope::Normal, Scope::Private, Scope::Safe] {
            assert!(private.local_status(scope).is_none());
        }
        let mut safe = configured(Scope::Safe);
        sample(&mut safe);
        assert!(safe.local_status(Scope::Normal).is_none());
        assert!(safe.local_status(Scope::Private).is_none());
        safe.set_local_recording(false);
        sample(&mut safe);
        assert_eq!(safe.local_status(Scope::Safe).unwrap().count, 1);
        safe.clear_local();
        safe.set_local_recording(true);
        assert_eq!(safe.local_status(Scope::Safe).unwrap().count, 0);
        assert_eq!(safe.status(Usage), Unavailable);
        assert_eq!(safe.status(Errors), Unavailable);
    }

    #[test]
    fn a_standalone_export_is_window_bound_even_when_the_counts_are_empty() {
        for scope in [Scope::Normal, Scope::Safe] {
            let mut owner = configured(scope);
            let mut peer = configured(scope);
            let (text, empty) = owner.local_report(scope).unwrap();
            let environment = format!(
                "Iris {}\n{}\n",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS
            );
            assert_eq!(text, environment);
            assert!(owner.current_local(&empty));
            assert!(!peer.current_local(&empty));
            assert!(owner.local_report(Scope::Private).is_none());
            owner.record_open(&Err::<(), _>(
                "synthetic://guest@example.invalid/movie?token=test",
            ));
            assert!(!empty.live());
            let (text, reviewed) = owner.local_report(scope).unwrap();
            assert_eq!(text, format!("{environment}player open 1\n"));
            assert_eq!(
                owner.reviewed_counts(&reviewed),
                Some(&[(Fault::Open, 1)].into())
            );
            peer.record_error(Fault::Open);
            assert!(peer.reviewed_counts(&reviewed).is_none());
            let copied = reviewed.clone();
            assert_eq!(copied, reviewed);
            owner.clear_local();
            owner.record_error(Fault::Open);
            assert!(!copied.live());
            assert!(owner.reviewed_counts(&reviewed).is_none());
            assert_ne!(owner.local_report(scope).unwrap().1, reviewed);
            owner.close();
            assert!(owner.local_report(scope).is_none());
        }
        let private = configured(Scope::Private);
        for scope in [Scope::Normal, Scope::Safe, Scope::Private] {
            assert!(private.local_report(scope).is_none());
        }
    }
}
