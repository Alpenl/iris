//! Native acknowledgement owns attachment lifetimes; the guest never sends
//! mpv commands, options, filesystem paths or native track identifiers.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Result, ensure};
use iris_mpv::Mpv;

use super::{Chapter, Command, CommandReceipts, Session};

/// Externally managed subtitle/audio attachment bound to a host playback session.
pub trait ExternalTrack: Send + Sync {
    fn owner(&self) -> &str;
    fn id(&self) -> &str;
    fn label(&self) -> &str;
    fn lang(&self) -> Option<&str>;
    fn is_audio(&self) -> bool;
    fn url(&self) -> &str;
    fn is_live(&self) -> bool;
}

enum Pending {
    Add {
        track: Arc<dyn ExternalTrack>,
        entry_id: Option<i64>,
        wanted: bool,
        stopping: bool,
    },
    Remove {
        track: Arc<dyn ExternalTrack>,
        stopping: bool,
    },
    Stop,
}

pub(super) struct TrackState {
    receipts: CommandReceipts,
    active: BTreeMap<(String, String), Arc<dyn ExternalTrack>>,
    pending: BTreeMap<u64, Pending>,
    retired: Vec<Arc<dyn ExternalTrack>>,
}

impl TrackState {
    pub(super) fn new(receipts: CommandReceipts) -> Self {
        Self {
            receipts,
            active: BTreeMap::new(),
            pending: BTreeMap::new(),
            retired: Vec::new(),
        }
    }
}

fn parse_native_tracks(mpv: &Mpv) -> Vec<(String, bool, i64)> {
    let Ok(raw) = mpv.get_property_string("track-list") else {
        return Vec::new();
    };
    if raw.len() > 1 << 20 {
        return Vec::new();
    }
    let Ok(values) = crate::bounded_json::decode::<Vec<serde_json::Value>>(raw.as_bytes(), 1 << 20)
    else {
        return Vec::new();
    };
    values
        .iter()
        .take(1024)
        .filter_map(|v| {
            let url = v["external-filename"].as_str()?.to_owned();
            if url.is_empty()
                || url.len() > 4 * 1024
                || url.chars().any(|ch| {
                    ch == '\0'
                        || matches!(
                            ch,
                            '\u{061C}'
                                | '\u{200E}'
                                | '\u{200F}'
                                | '\u{202A}'..='\u{202E}'
                                | '\u{2066}'..='\u{2069}'
                                | '\u{FEFF}'
                        )
                })
            {
                return None;
            }
            let is_audio = match v["type"].as_str()? {
                "audio" => true,
                "sub" => false,
                _ => return None,
            };
            let id = v["id"].as_i64()?;
            if id <= 0 {
                return None;
            }
            Some((url, is_audio, id))
        })
        .collect()
}

fn native_track(mpv: &Mpv, track: &dyn ExternalTrack) -> Option<i64> {
    parse_native_tracks(mpv)
        .into_iter()
        .find(|(url, is_audio, _)| *is_audio == track.is_audio() && url == track.url())
        .map(|(_, _, id)| id)
}

fn is_forbidden_track_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

fn validate_external_track(track: &dyn ExternalTrack) -> Result<()> {
    ensure!(
        !track.owner().is_empty()
            && track.owner().len() <= 256
            && !track.owner().chars().any(is_forbidden_track_char),
        "invalid attachment owner"
    );
    ensure!(
        !track.id().is_empty()
            && track.id().len() <= 256
            && !track.id().chars().any(is_forbidden_track_char),
        "invalid attachment id"
    );
    ensure!(
        track.label().len() <= 256 && !track.label().chars().any(is_forbidden_track_char),
        "invalid attachment label"
    );
    if let Some(lang) = track.lang() {
        ensure!(
            lang.len() <= 48
                && lang
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "invalid attachment language"
        );
    }
    ensure!(
        !track.url().is_empty()
            && track.url().len() <= 16 * 1024
            && !track.url().chars().any(is_forbidden_track_char),
        "invalid attachment URL"
    );
    Ok(())
}

impl TrackState {
    fn has_sub_track(&self) -> bool {
        self.active.values().any(|t| !t.is_audio())
            || self.pending.values().any(|p| {
                matches!(
                    p,
                    Pending::Add {
                        track,
                        wanted: true,
                        ..
                    } if !track.is_audio()
                )
            })
    }
    fn has_pending_stop(&self) -> bool {
        self.pending.values().any(|p| matches!(p, Pending::Stop))
    }
    pub fn has_pending_adds(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p, Pending::Add { .. }))
    }
    pub fn has_any_tracks(&self) -> bool {
        !self.active.is_empty() || !self.pending.is_empty() || !self.retired.is_empty()
    }
    pub fn has_retired_or_pending(&self) -> bool {
        !self.retired.is_empty() || !self.pending.is_empty()
    }
    pub fn snapshot_wanted_live(&self) -> Vec<Arc<dyn ExternalTrack>> {
        let mut out: Vec<Arc<dyn ExternalTrack>> = self
            .active
            .values()
            .filter(|t| t.is_live())
            .cloned()
            .collect();
        for pending in self.pending.values() {
            if let Pending::Add {
                track,
                wanted: true,
                ..
            } = pending
                && track.is_live()
            {
                if let Some(pos) = out
                    .iter()
                    .position(|t| t.owner() == track.owner() && t.id() == track.id())
                {
                    out[pos] = Arc::clone(track);
                } else {
                    out.push(Arc::clone(track));
                }
            }
        }
        out
    }
    pub fn snapshot_wanted_weak(&self) -> Vec<std::sync::Weak<dyn ExternalTrack>> {
        self.snapshot_wanted_live()
            .iter()
            .map(Arc::downgrade)
            .collect()
    }
    fn remove(&mut self, mpv: &Mpv, track: Arc<dyn ExternalTrack>) -> Result<()> {
        if let Some(native) = native_track(mpv, track.as_ref()) {
            let receipt = self.receipts.next()?;
            mpv.command_with_reply(
                receipt,
                &[
                    if track.is_audio() {
                        "audio-remove"
                    } else {
                        "sub-remove"
                    },
                    &native.to_string(),
                ],
            )?;
            self.pending.insert(
                receipt,
                Pending::Remove {
                    track,
                    stopping: false,
                },
            );
        } else {
            self.retired.push(track);
        }
        Ok(())
    }
    pub fn reply(
        &mut self,
        mpv: &Mpv,
        current_entry: Option<i64>,
        current_loaded: bool,
        id: u64,
        error: i32,
    ) -> bool {
        let Some(pending) = self.pending.remove(&id) else {
            return false;
        };
        let mut current_entry_reply = true;
        match pending {
            Pending::Add {
                track,
                entry_id,
                wanted,
                stopping,
            } => {
                let same_entry = entry_id.is_some() && entry_id == current_entry;
                // The receipt remains globally scoped in the mpv event pump,
                // so an add from a previous media item can arrive after a
                // switch. It may still be retired below, but must not trigger
                // a track refresh on the newly loaded item.
                current_entry_reply = same_entry;
                if error >= 0
                    && wanted
                    && same_entry
                    && track.is_live()
                    && native_track(mpv, track.as_ref()).is_some()
                {
                    let key = (track.owner().to_string(), track.id().to_string());
                    if let Some(old) = self.active.insert(key, Arc::clone(&track)) {
                        if old.url() == track.url() {
                            self.retired.push(old);
                        } else {
                            let hold = old.clone();
                            if let Err(error) = self.remove(mpv, old) {
                                self.retired.push(hold);
                                log::warn!("removing replaced track failed: {error}");
                            }
                        }
                    }
                } else if stopping {
                    if self.has_pending_stop() {
                        self.retired.push(track);
                    } else if error >= 0
                        && same_entry
                        && native_track(mpv, track.as_ref()).is_some()
                    {
                        let hold = track.clone();
                        if let Err(error) = self.remove(mpv, track) {
                            self.retired.push(hold);
                            log::warn!("removing stopped track failed: {error}");
                        }
                    }
                } else if !same_entry {
                    if current_entry.is_some() && !current_loaded {
                        self.retired.push(track);
                    }
                } else if error >= 0 {
                    let url_in_use = self.active.values().any(|t| t.url() == track.url())
                        || self.pending.values().any(|p| {
                            matches!(
                                p,
                                Pending::Add {
                                    track: other,
                                    entry_id: e,
                                    wanted: true,
                                    ..
                                } if *e == current_entry && other.url() == track.url()
                            )
                        });
                    if url_in_use {
                        self.retired.push(track);
                    } else {
                        let hold = track.clone();
                        if let Err(error) = self.remove(mpv, track) {
                            self.retired.push(hold);
                            log::warn!("removing revoked track failed: {error}");
                        }
                    }
                }
            }
            Pending::Remove { track, stopping } if error < 0 => {
                // A native failure does not prove release unless a subsequent
                // `stop` barrier has already completed.
                if !stopping || self.has_pending_stop() {
                    self.retired.push(track);
                }
            }
            Pending::Stop => {
                if !self.has_pending_stop() {
                    self.retired.clear();
                }
                return false;
            }
            _ => {}
        }
        current_entry_reply
    }
    pub fn revoke(&mut self, mpv: &Mpv, owner: &str) {
        for pending in self.pending.values_mut() {
            if let Pending::Add { track, wanted, .. } = pending
                && track.owner() == owner
            {
                *wanted = false;
            }
        }
        let keys: Vec<_> = self
            .active
            .keys()
            .filter(|(p, _)| p == owner)
            .cloned()
            .collect();
        for key in keys {
            if let Some(track) = self.active.remove(&key) {
                let hold = track.clone();
                if self.remove(mpv, track).is_err() {
                    self.retired.push(hold);
                }
            }
        }
    }
    pub fn loading(&mut self) {
        self.retired
            .extend(std::mem::take(&mut self.active).into_values());
        for pending in self.pending.values_mut() {
            if let Pending::Add { wanted, .. } = pending {
                *wanted = false;
            }
        }
    }
    pub fn stopping(&mut self) {
        self.retired
            .extend(std::mem::take(&mut self.active).into_values());
        for pending in self.pending.values_mut() {
            match pending {
                Pending::Add {
                    wanted, stopping, ..
                } => {
                    *wanted = false;
                    *stopping = true;
                }
                Pending::Remove { stopping, .. } => {
                    *stopping = true;
                }
                Pending::Stop => {}
            }
        }
    }
    pub fn track_stop(&mut self, receipt: u64) {
        self.pending.insert(receipt, Pending::Stop);
    }
    pub fn on_end_file(&mut self) {
        self.active.clear();
        self.retired.clear();
        for pending in self.pending.values_mut() {
            if let Pending::Add { wanted, .. } = pending {
                *wanted = false;
            }
        }
    }
    pub fn loaded(&mut self) {
        self.retired.clear();
    }
    pub fn clear(&mut self) {
        self.active.clear();
        self.pending.clear();
        self.retired.clear();
    }
    pub fn reconcile_after_overflow(&mut self, mpv: &Mpv, current_entry: Option<i64>) {
        let old_pending = std::mem::take(&mut self.pending);
        let native_tracks = if current_entry.is_some()
            && old_pending
                .values()
                .any(|p| matches!(p, Pending::Add { .. }))
        {
            parse_native_tracks(mpv)
        } else {
            Vec::new()
        };
        let is_present = |track: &dyn ExternalTrack| -> bool {
            native_tracks
                .iter()
                .any(|(url, is_audio, _)| *is_audio == track.is_audio() && url == track.url())
        };
        let mut had_stop = false;
        let mut unwanted_present: Vec<Arc<dyn ExternalTrack>> = Vec::new();

        for (_, pending) in old_pending {
            match pending {
                Pending::Add {
                    track,
                    entry_id,
                    wanted,
                    stopping,
                } => {
                    let same_entry = current_entry.is_some() && entry_id == current_entry;
                    if !stopping
                        && wanted
                        && same_entry
                        && track.is_live()
                        && is_present(track.as_ref())
                    {
                        let key = (track.owner().to_string(), track.id().to_string());
                        if let Some(old) = self.active.insert(key, Arc::clone(&track)) {
                            if old.url() == track.url() {
                                self.retired.push(old);
                            } else {
                                unwanted_present.push(old);
                            }
                        }
                    } else if same_entry && is_present(track.as_ref()) {
                        unwanted_present.push(track);
                    } else {
                        self.retired.push(track);
                    }
                }
                Pending::Remove { track, .. } => {
                    self.retired.push(track);
                }
                Pending::Stop => {
                    had_stop = true;
                }
            }
        }

        for track in unwanted_present {
            let url_in_use = self.active.values().any(|t| t.url() == track.url());
            if url_in_use {
                self.retired.push(track);
            } else {
                let hold = track.clone();
                if let Err(err) = self.remove(mpv, track) {
                    self.retired.push(hold);
                    log::warn!("removing stale track after overflow failed: {err}");
                }
            }
        }

        if (had_stop || current_entry.is_none())
            && !self.retired.is_empty()
            && let Ok(barrier) = self.receipts.next()
            && mpv.command_with_reply(barrier, &["ignore"]).is_ok()
        {
            self.track_stop(barrier);
        }
    }
}

impl Session {
    pub fn attach_plugin_track(&mut self, track: Arc<dyn ExternalTrack>) -> Result<()> {
        validate_external_track(track.as_ref())?;
        ensure!(
            matches!(self.machine.source, super::MediaSourceState::Loaded { .. })
                && self.machine.state.loaded
                && track.is_live(),
            "attachment has no live media"
        );
        ensure!(
            self.enhancements.tracks.active.len()
                + self.enhancements.tracks.pending.len()
                + self.enhancements.tracks.retired.len()
                < 32,
            "too many native attachments"
        );
        let key = (track.owner().to_string(), track.id().to_string());
        for pending in self.enhancements.tracks.pending.values_mut() {
            if let Pending::Add {
                track: previous,
                wanted,
                ..
            } = pending
                && previous.owner() == track.owner()
                && previous.id() == track.id()
            {
                *wanted = false;
            }
        }
        let replacing_selected_sub = !track.is_audio()
            && self
                .enhancements
                .tracks
                .active
                .get(&key)
                .and_then(|old| native_track(&self.mpv, old.as_ref()))
                .is_some_and(|old_id| {
                    self.selected_track(super::TrackKind::Sub)
                        .is_some_and(|sel| sel.id == old_id)
                });
        let select_sub = !track.is_audio()
            && self.machine.state.subs_visible
            && (replacing_selected_sub
                || (self.selected_track(super::TrackKind::Sub).is_none()
                    && !self.enhancements.tracks.has_sub_track()
                    && !self.machine.source.has_deferred_local_subs()));
        let flag = if select_sub { "select" } else { "auto" };
        // Applies also to enhancements of ordinary local media; decoder policy
        // for the already-open primary stream has already been captured by mpv.
        super::scoped::restore_attachment_policy(&self.mpv)?;
        let receipt = self.receipts.next()?;
        self.mpv.command_with_reply(
            receipt,
            &[
                if track.is_audio() {
                    "audio-add"
                } else {
                    "sub-add"
                },
                track.url(),
                flag,
                track.label(),
                track.lang().unwrap_or(""),
            ],
        )?;
        if let Some(old) = self.enhancements.tracks.active.remove(&key) {
            let hold = old.clone();
            if self.enhancements.tracks.remove(&self.mpv, old).is_err() {
                self.enhancements.tracks.retired.push(hold);
            }
        }
        self.enhancements.tracks.pending.insert(
            receipt,
            Pending::Add {
                track,
                entry_id: self.machine.source.entry_id(),
                wanted: true,
                stopping: false,
            },
        );
        Ok(())
    }

    pub fn revoke_plugin_tracks(&mut self, owner: &str) {
        self.enhancements.tracks.revoke(&self.mpv, owner);
        match &mut self.machine.source {
            super::MediaSourceState::Opening {
                transport,
                reattach_on_load,
                ..
            } => {
                reattach_on_load.retain(|t| t.owner() != owner);
                if let super::machine::OpeningTransport::PluginScoped {
                    pending_chapters, ..
                } = transport
                    && pending_chapters.as_ref().is_some_and(|(o, _)| o == owner)
                {
                    *pending_chapters = None;
                }
            }
            super::MediaSourceState::Failed { enhancements, .. } => {
                enhancements
                    .tracks
                    .retain(|w| w.upgrade().is_some_and(|t| t.owner() != owner));
                if enhancements
                    .timeline
                    .as_ref()
                    .is_some_and(|(o, _)| o == owner)
                {
                    enhancements.timeline = None;
                }
            }
            _ => {}
        }
        if self.enhancements.timeline_owner.as_deref() == Some(owner) {
            self.enhancements.timeline_owner = None;
            self.machine.source.mark_chapters_dirty();
        }
    }

    pub fn set_plugin_timeline(&mut self, owner: String, chapters: &[Chapter]) -> Result<()> {
        ensure!(
            matches!(self.machine.source, super::MediaSourceState::Loaded { .. })
                && self.machine.state.loaded,
            "invalid timeline"
        );
        validate_plugin_chapters(chapters)?;
        self.enhancements.timeline_owner = Some(owner);
        self.machine.state.chapters = chapters.to_vec();
        self.update_plugin_chapter();
        Ok(())
    }

    pub(super) fn update_plugin_chapter(&mut self) {
        if self.enhancements.timeline_owner.is_some() {
            self.machine.state.current_chapter = self
                .machine
                .state
                .chapters
                .iter()
                .rposition(|c| c.time <= self.machine.state.time_pos)
                .map_or(-1, |v| v as i64);
        }
    }

    /// Resolves a chapter navigation command when a plugin owns the timeline.
    ///
    /// Returns `None` when no plugin owns the timeline or `command` is not a chapter
    /// navigation command. Returns `Some(Some(time))` to seek to a valid chapter, or
    /// `Some(None)` to consume an out-of-bounds / pre-chapter-0 command as a no-op.
    pub(super) fn plugin_chapter_seek(&self, command: &Command) -> Option<Option<f64>> {
        self.enhancements.timeline_owner.as_ref()?;
        let target_index: Option<usize> = match command {
            Command::SelectChapter(index) => Some(*index),
            Command::NextChapter => {
                usize::try_from(self.machine.state.current_chapter.saturating_add(1)).ok()
            }
            Command::PrevChapter => {
                if self.machine.state.current_chapter < 0 {
                    None
                } else {
                    Some(self.machine.state.current_chapter.saturating_sub(1) as usize)
                }
            }
            _ => return None,
        };
        Some(
            target_index
                .and_then(|index| self.machine.state.chapters.get(index))
                .map(|c| c.time),
        )
    }
}

pub(super) fn validate_plugin_chapters(chapters: &[Chapter]) -> Result<()> {
    ensure!(chapters.len() <= 1000, "invalid timeline");
    ensure!(
        chapters.iter().all(|c| c.time.is_finite() && c.time >= 0.)
            && chapters.windows(2).all(|w| w[0].time < w[1].time),
        "unordered timeline"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::library::Kind;
    use crate::player::machine::{MediaIdentity, OpeningTransport};
    use crate::player::{MonitorLutFilter, Session, SessionEvent};

    struct StubLut;

    impl MonitorLutFilter for StubLut {
        fn filter_spec(&self) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }

    #[test]
    fn lut_reply_does_not_mark_tracks_dirty() {
        let mut session = Session::new().unwrap();
        session.machine.begin_load(
            1,
            MediaIdentity {
                local_path: None,
                uri: "file:///video.mp4".into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        let _ = session.machine.promote_opening_to_loaded();
        let _ = session.machine.take_deferred_refresh_ops();
        session
            .enhancements
            .retired_luts
            .push((77, Arc::new(StubLut)));
        session
            .enhancements
            .retired_luts
            .push((78, Arc::new(StubLut)));

        session.apply(&SessionEvent::CommandReply { id: 77, error: 0 });
        assert_eq!(session.enhancements.retired_luts.len(), 1);
        assert_eq!(session.enhancements.retired_luts[0].0, 78);
        assert!(
            session.machine.take_deferred_refresh_ops().is_empty(),
            "LUT receipt must not trigger a redundant track-list IPC query"
        );

        session.apply(&SessionEvent::CommandReply { id: 78, error: 0 });
        assert!(session.enhancements.retired_luts.is_empty());

        session.apply(&SessionEvent::CommandReply { id: 999, error: 0 });
        assert!(session.machine.take_deferred_refresh_ops().is_empty());
        session.shutdown();
    }

    #[test]
    fn stale_track_add_reply_does_not_dirty_the_new_media() {
        let mut session = Session::new_headless(true).unwrap();
        session.machine.begin_load(
            1,
            MediaIdentity {
                local_path: None,
                uri: "file:///old.mp4".into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        let _ = session.machine.promote_opening_to_loaded();
        let track: Arc<dyn super::ExternalTrack> = Arc::new(StubTrack {
            owner: "plug",
            id: "stale",
            url: "memory://stale",
        });
        session.enhancements.tracks.pending.insert(
            700,
            super::Pending::Add {
                track,
                entry_id: Some(1),
                wanted: true,
                stopping: false,
            },
        );

        session.machine.begin_load(
            2,
            MediaIdentity {
                local_path: None,
                uri: "file:///new.mp4".into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        let _ = session.machine.promote_opening_to_loaded();
        let _ = session.machine.take_deferred_refresh_ops();
        session.apply(&SessionEvent::CommandReply { id: 700, error: 0 });
        assert!(session.machine.take_deferred_refresh_ops().is_empty());
        session.shutdown();
    }

    #[test]
    fn error_event_retires_active_lut_until_vf_clear_reply() {
        let mut session = Session::new_headless(true).unwrap();
        let lut: Arc<dyn MonitorLutFilter> = Arc::new(StubLut);
        session.machine.begin_load(
            1,
            MediaIdentity {
                local_path: None,
                uri: "file:///video.mp4".into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        session.machine.state.loaded = true;
        session.enhancements.monitor_lut = Some(Arc::clone(&lut));
        assert_eq!(Arc::strong_count(&lut), 2);

        session.apply(&SessionEvent::Error(-13));
        assert!(!session.state().loaded);
        assert!(session.enhancements.monitor_lut.is_none());
        assert_eq!(session.enhancements.retired_luts.len(), 1);
        assert_eq!(Arc::strong_count(&lut), 2);

        let receipt = session.enhancements.retired_luts[0].0;
        session.apply(&SessionEvent::CommandReply {
            id: receipt,
            error: 0,
        });
        assert!(session.enhancements.retired_luts.is_empty());
        assert_eq!(Arc::strong_count(&lut), 1);
        session.shutdown();
    }

    struct StubTrack {
        owner: &'static str,
        id: &'static str,
        url: &'static str,
    }

    #[test]
    fn external_track_metadata_rejects_controls_and_bidi_before_mpv_commands() {
        struct UnsafeTrack;
        impl super::ExternalTrack for UnsafeTrack {
            fn owner(&self) -> &str {
                "plugin"
            }
            fn id(&self) -> &str {
                "sub"
            }
            fn label(&self) -> &str {
                "bad\u{202e}label"
            }
            fn lang(&self) -> Option<&str> {
                Some("en")
            }
            fn is_audio(&self) -> bool {
                false
            }
            fn url(&self) -> &str {
                "memory://subtitle"
            }
            fn is_live(&self) -> bool {
                true
            }
        }

        assert!(super::validate_external_track(&UnsafeTrack).is_err());
    }

    impl super::ExternalTrack for StubTrack {
        fn owner(&self) -> &str {
            self.owner
        }
        fn id(&self) -> &str {
            self.id
        }
        fn label(&self) -> &str {
            "Stub"
        }
        fn lang(&self) -> Option<&str> {
            None
        }
        fn is_audio(&self) -> bool {
            false
        }
        fn url(&self) -> &str {
            self.url
        }
        fn is_live(&self) -> bool {
            true
        }
    }

    #[test]
    fn overflow_reconciles_pending_tracks_and_retired_luts_even_in_idle_and_failed() {
        use std::time::{Duration, Instant};

        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();

        let lut: Arc<dyn MonitorLutFilter> = Arc::new(StubLut);
        let track: Arc<dyn super::ExternalTrack> = Arc::new(StubTrack {
            owner: "plug",
            id: "sub1",
            url: "memory://sub1",
        });

        // Simulate orphaned CommandReply receipts lost before QueueOverflow while Idle.
        session
            .enhancements
            .retired_luts
            .push((9001, Arc::clone(&lut)));
        session.enhancements.tracks.pending.insert(
            9002,
            super::Pending::Add {
                track: Arc::clone(&track),
                entry_id: Some(42),
                wanted: true,
                stopping: true,
            },
        );
        session
            .enhancements
            .tracks
            .pending
            .insert(9003, super::Pending::Stop);
        assert!(session.enhancements.tracks.has_pending_adds());

        session.apply(&SessionEvent::QueueOverflow);

        // Pending::Add must be cleared immediately so deferred local subtitles are never trapped.
        assert!(!session.enhancements.tracks.has_pending_adds());
        assert_eq!(session.enhancements.retired_luts.len(), 1);
        assert_ne!(
            session.enhancements.retired_luts[0].0, 9001,
            "retired LUT must be folded onto a fresh FIFO barrier receipt"
        );

        // Wait for real libmpv to deliver the fresh `ignore` barrier CommandReply events.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && (!session.enhancements.retired_luts.is_empty()
                || session.enhancements.tracks.has_retired_or_pending())
        {
            if let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            session.enhancements.retired_luts.is_empty(),
            "retired LUT barrier never released"
        );
        assert!(
            !session.enhancements.tracks.has_retired_or_pending(),
            "retired track barrier never released"
        );
        assert_eq!(Arc::strong_count(&lut), 1);
        assert_eq!(Arc::strong_count(&track), 1);
        session.shutdown();
    }

    #[test]
    fn position_normalization_native_photo_guards_and_plugin_chapter_seek() {
        use super::{Chapter, Command};
        use crate::player::parse_jump_timestamp;

        let mut session = Session::new_headless(true).unwrap();

        // [CORE-27] Negative and non-finite positions normalize to 0.0 so Jump-to-Time works.
        for bad in [-0.04, -100.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            session.apply(&SessionEvent::Position(bad));
            assert_eq!(session.state().time_pos, 0.0, "input {bad:?}");
            assert_eq!(
                parse_jump_timestamp("01:30", session.state().time_pos, 180.0),
                Some(90.0)
            );
        }
        session.apply(&SessionEvent::Position(12.5));
        assert_eq!(session.state().time_pos, 12.5);

        // [CORE-28] NativePhoto must reject plugin tracks and timelines, and stop() clears stale owner/rotation.
        session.machine.show_native_photo(
            MediaIdentity {
                local_path: None,
                uri: "file:///photo.png".into(),
                title: None,
                private_identity: false,
                kind: Kind::Photo,
                photo: None,
            },
            (1200, 800),
        );
        assert!(session.is_native_photo());
        assert!(session.state().loaded);
        let track: Arc<dyn super::ExternalTrack> = Arc::new(StubTrack {
            owner: "plug",
            id: "sub1",
            url: "memory://sub1",
        });
        assert!(session.attach_plugin_track(track).is_err());
        assert!(
            session
                .set_plugin_timeline(
                    "plug".into(),
                    &[Chapter {
                        title: "Intro".into(),
                        time: 10.0,
                    }]
                )
                .is_err()
        );
        session.enhancements.timeline_owner = Some("stale".into());
        session.visual.source_rotation = 90;
        session.stop().unwrap();
        assert!(session.enhancements.timeline_owner.is_none());
        assert_eq!(session.visual.source_rotation, 0);

        // [CORE-30] Plugin chapter navigation: PrevChapter before chapter 0 and OOB commands are consumed no-ops.
        session.machine.begin_load(
            1,
            MediaIdentity {
                local_path: None,
                uri: "file:///video.mp4".into(),
                title: None,
                private_identity: false,
                kind: Kind::Video,
                photo: None,
            },
            false,
            OpeningTransport::Local,
            false,
        );
        let _ = session.machine.promote_opening_to_loaded();
        session
            .set_plugin_timeline(
                "plug".into(),
                &[
                    Chapter {
                        title: "C1".into(),
                        time: 10.0,
                    },
                    Chapter {
                        title: "C2".into(),
                        time: 60.0,
                    },
                ],
            )
            .unwrap();

        // t=5s -> current_chapter = -1: PrevChapter must NOT jump forward to 10s.
        session.apply(&SessionEvent::Position(5.0));
        assert_eq!(session.state().current_chapter, -1);
        assert_eq!(
            session.plugin_chapter_seek(&Command::PrevChapter),
            Some(None)
        );
        assert_eq!(
            session.plugin_chapter_seek(&Command::NextChapter),
            Some(Some(10.0))
        );
        assert_eq!(
            session.plugin_chapter_seek(&Command::SelectChapter(99)),
            Some(None)
        );
        session.execute(Command::PrevChapter).unwrap();
        assert_eq!(session.state().time_pos, 5.0);

        // t=65s -> current_chapter = 1: NextChapter past end is a no-op (no self-seek).
        session.apply(&SessionEvent::Position(65.0));
        assert_eq!(session.state().current_chapter, 1);
        assert_eq!(
            session.plugin_chapter_seek(&Command::NextChapter),
            Some(None)
        );
        assert_eq!(
            session.plugin_chapter_seek(&Command::PrevChapter),
            Some(Some(10.0))
        );

        // Empty plugin chapters consume all chapter commands as no-ops.
        session.set_plugin_timeline("plug".into(), &[]).unwrap();
        assert_eq!(
            session.plugin_chapter_seek(&Command::PrevChapter),
            Some(None)
        );
        assert_eq!(
            session.plugin_chapter_seek(&Command::NextChapter),
            Some(None)
        );
        assert_eq!(
            session.plugin_chapter_seek(&Command::SelectChapter(0)),
            Some(None)
        );
        session.shutdown();
    }
}
