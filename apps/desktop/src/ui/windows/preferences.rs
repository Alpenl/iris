//! Preference edits share one serial queue per normal profile session.
//! Updates apply optimistically across regular windows and roll back on failure.
//! Private, safe and diagnostic windows stay strictly window-local.
use super::{Desktop, Playback, ProfileClient, Windows};
use crate::{
    platform::photo_actions::capture::Format,
    profile::{Pending, PreferenceEdit, SubmitError},
    startup::Mode,
    ui::{
        kit::{Appearance, UiSize},
        window_placement::Policy,
    },
};
use gpui::{App, Context, WeakEntity, Window};
use iris_app::{
    PlaybackMode,
    audio_output::{
        AudioEffects, Channels, Downmix, Equalizer, MixLevel, OutputPolicy, Passthrough,
    },
    locale::{AppLocale, detect_env_locale_tag},
};
use iris_data::config::{Change, Preferences, Revision};
use iris_media::{SubtitleAssOverride, SubtitleLang, SubtitleStyle};
use std::{collections::VecDeque, io::ErrorKind};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum TimelineVisibility {
    #[default]
    Always,
    Hover,
    Hidden,
}

pub(in crate::ui) fn ui_size_from_str(value: &str) -> UiSize {
    match value {
        "small" => UiSize::Small,
        "large" => UiSize::Large,
        "xlarge" => UiSize::XLarge,
        _ => UiSize::Standard,
    }
}

pub(in crate::ui) fn ui_size_to_str(size: UiSize) -> &'static str {
    match size {
        UiSize::Small => "small",
        UiSize::Standard => "standard",
        UiSize::Large => "large",
        UiSize::XLarge => "xlarge",
    }
}

pub(in crate::ui) fn timeline_visibility_from_str(value: &str) -> TimelineVisibility {
    match value {
        "hover" => TimelineVisibility::Hover,
        "hidden" => TimelineVisibility::Hidden,
        _ => TimelineVisibility::Always,
    }
}

pub(in crate::ui) fn playback_mode_from_str(value: &str) -> PlaybackMode {
    match value {
        "next" => PlaybackMode::Next,
        "repeat_all" => PlaybackMode::RepeatAll,
        "loop" => PlaybackMode::Loop,
        "shuffle" => PlaybackMode::Shuffle,
        _ => PlaybackMode::Pause,
    }
}

pub(in crate::ui) fn playback_mode_to_str(mode: PlaybackMode) -> &'static str {
    match mode {
        PlaybackMode::Pause => "pause",
        PlaybackMode::Next => "next",
        PlaybackMode::RepeatAll => "repeat_all",
        PlaybackMode::Loop => "loop",
        PlaybackMode::Shuffle => "shuffle",
    }
}

pub(in crate::ui) fn capture_format_from_str(value: &str) -> Format {
    match value {
        "jpeg" => Format::Jpeg,
        "webp" => Format::Webp,
        _ => Format::Png,
    }
}

pub(in crate::ui) fn capture_format_to_str(format: Format) -> &'static str {
    match format {
        Format::Png => "png",
        Format::Jpeg => "jpeg",
        Format::Webp => "webp",
    }
}

pub(in crate::ui) fn resolved_english(language: &str) -> bool {
    let pref = AppLocale::parse(language).unwrap_or(AppLocale::ZhHans);
    let env_tag = (pref == AppLocale::System)
        .then(detect_env_locale_tag)
        .flatten();
    !pref.resolve(env_tag.as_deref()).is_zh()
}

pub(in crate::ui) fn subtitle_style_from_preferences(prefs: &Preferences) -> SubtitleStyle {
    SubtitleStyle {
        lang: SubtitleLang::parse(&prefs.sub_lang).unwrap_or_default(),
        font: prefs.sub_font.clone(),
        border_size: prefs.sub_border,
        shadow_offset: prefs.sub_shadow,
        background_opacity: prefs.sub_bg_opacity.min(100) as u8,
        ass_override: SubtitleAssOverride::parse(&prefs.ass_override).unwrap_or_default(),
    }
}

pub(in crate::ui) fn passthrough_from_str(value: &str) -> Passthrough {
    match value {
        "ac3_dts" => Passthrough::Ac3Dts,
        "all" => Passthrough::All,
        _ => Passthrough::Off,
    }
}

pub(in crate::ui) fn output_policy_from_preferences(
    prefs: &Preferences,
    channels: Channels,
) -> OutputPolicy {
    OutputPolicy {
        channels,
        passthrough: passthrough_from_str(&prefs.audio_passthrough),
        downmix: Downmix {
            normalize: prefs.downmix_normalize,
            center: MixLevel::new(prefs.downmix_center),
            surround: MixLevel::new(prefs.downmix_surround),
            lfe: prefs.downmix_lfe,
        },
    }
}

pub(in crate::ui) fn audio_effects_from_preferences(
    prefs: &Preferences,
    equalizer: Equalizer,
) -> AudioEffects {
    AudioEffects {
        equalizer,
        gain: MixLevel::new(prefs.audio_gain),
    }
}

pub(in crate::ui) fn apply_change(prefs: &mut Preferences, change: &Change) {
    match change {
        Change::SeekStep(v) => prefs.seek_step = *v,
        Change::ResumePlayback(v) => prefs.resume_playback = *v,
        Change::SimultaneousPlayback(v) => prefs.simultaneous_playback = *v,
        Change::RememberWindowSize(v) => prefs.remember_window_size = *v,
        Change::AlwaysOnTopMode(v) => prefs.always_on_top_mode = v.clone(),
        Change::OpenWindowSize(v) => prefs.open_window_size = v.clone(),
        Change::FitWindowToVideo(v) => prefs.fit_window_to_video = *v,
        Change::FramelessWindow(v) => prefs.frameless_window = *v,
        Change::FullscreenHideMs(v) => prefs.fullscreen_hide_ms = *v,
        Change::Theme(v) => prefs.theme = v.clone(),
        Change::UiSize(v) => prefs.ui_size = v.clone(),
        Change::Language(v) => prefs.language = v.clone(),
        Change::UiFont(v) => prefs.ui_font = v.clone(),
        Change::MonoFont(v) => prefs.mono_font = v.clone(),
        Change::TimelineStyle(v) => prefs.timeline_style = v.clone(),
        Change::TimelineVisibility(v) => prefs.timeline_visibility = v.clone(),
        Change::DockStyle(v) => prefs.dock_style = v.clone(),
        Change::SidebarSide(v) => prefs.sidebar_side = v.clone(),
        Change::SidebarEdgeReveal(v) => prefs.sidebar_edge_reveal = *v,
        Change::EndBehavior(v) => prefs.end_behavior = v.clone(),
        Change::HoldSpeed(v) => prefs.hold_speed = *v,
        Change::SpeedStep(v) => prefs.speed_step = *v,
        Change::SingleWindow(v) => prefs.single_window = *v,
        Change::HardwareDecoding(v) => prefs.hardware_decoding = *v,
        Change::ScreenshotFormat(v) => prefs.screenshot_format = v.clone(),
        Change::ScreenshotSubtitles(v) => prefs.screenshot_subtitles = *v,
        Change::StartWindow(v) => prefs.start_window = v.clone(),
        Change::MusicModeFit(v) => prefs.music_mode_fit = *v,
        Change::FineTools(v) => prefs.fine_tools = *v,
        Change::OsdPosition(v) => prefs.osd_position = v.clone(),
        Change::FullscreenClock(v) => prefs.fullscreen_clock = v.clone(),
        Change::ScreenshotDir(v) => prefs.screenshot_dir = v.clone(),
        Change::ScreenshotClipboard(v) => prefs.screenshot_clipboard = *v,
        Change::PhotoDefaultView(v) => prefs.photo_default_view = v.clone(),
        Change::PhotoDblclick(v) => prefs.photo_dblclick = v.clone(),
        Change::PhotoFilmstrip(v) => prefs.photo_filmstrip = *v,
        Change::SubLang(v) => prefs.sub_lang = v.clone(),
        Change::SubFont(v) => prefs.sub_font = v.clone(),
        Change::SubBorder(v) => prefs.sub_border = *v,
        Change::SubShadow(v) => prefs.sub_shadow = *v,
        Change::SubBgOpacity(v) => prefs.sub_bg_opacity = *v,
        Change::SecondarySubPos(v) => prefs.secondary_sub_pos = *v,
        Change::AssOverride(v) => prefs.ass_override = v.clone(),
        Change::AudioPitch(v) => prefs.audio_pitch = *v,
        Change::AudioPassthrough(v) => prefs.audio_passthrough = v.clone(),
        Change::AudioGain(v) => prefs.audio_gain = *v,
        Change::DownmixNormalize(v) => prefs.downmix_normalize = *v,
        Change::DownmixLfe(v) => prefs.downmix_lfe = *v,
        Change::DownmixCenter(v) => prefs.downmix_center = *v,
        Change::DownmixSurround(v) => prefs.downmix_surround = *v,
    }
}

pub(in crate::ui) fn apply_changes(prefs: &mut Preferences, changes: &[Change]) {
    for change in changes {
        apply_change(prefs, change);
    }
}

pub(in crate::ui) fn apply_appearance(base: Appearance, prefs: &Preferences) -> Appearance {
    let themed = base.with_theme(&prefs.theme).unwrap_or(base);
    themed
        .with_size(ui_size_from_str(&prefs.ui_size))
        .with_english(resolved_english(&prefs.language))
        .with_ui_font(Some(&prefs.ui_font))
        .with_mono_font(Some(&prefs.mono_font))
        .with_timeline_curve(prefs.timeline_style == "energy")
}

pub(in crate::ui) fn appearance_reset_changes() -> Vec<Change> {
    let defaults = Preferences::default();
    vec![
        Change::Theme(defaults.theme),
        Change::UiSize(defaults.ui_size),
        Change::Language(defaults.language),
        Change::UiFont(defaults.ui_font),
        Change::MonoFont(defaults.mono_font),
        Change::TimelineStyle(defaults.timeline_style),
    ]
}

fn error_notice(english: bool, kind: Option<ErrorKind>) -> &'static str {
    match kind {
        Some(ErrorKind::AlreadyExists) => {
            if english {
                "Settings file changed externally. Reverted to last saved values."
            } else {
                "配置文件已在外部更改，已恢复上次保存的设置"
            }
        }
        Some(ErrorKind::PermissionDenied) => {
            if english {
                "Profile is unavailable for writing. Reverted to last saved values."
            } else {
                "资料暂时不可写，已恢复上次保存的设置"
            }
        }
        _ => {
            if english {
                "Could not save settings. Reverted to last saved values."
            } else {
                "设置未能保存，已恢复上次保存的设置"
            }
        }
    }
}

pub(super) struct Writes {
    revision: Revision,
    persisted: Preferences,
    submitted: u64,
    applied: u64,
    in_flight: bool,
    queued: VecDeque<(u64, u64, Vec<Change>)>,
}

impl Writes {
    pub(super) fn new(revision: Revision, preferences: Preferences) -> Self {
        Self {
            revision,
            persisted: preferences,
            submitted: 0,
            applied: 0,
            in_flight: false,
            queued: VecDeque::new(),
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
struct Edit {
    session: u64,
    base: Revision,
    change: Change,
}

#[cfg(test)]
impl Edit {
    fn new(session: u64, base: Revision, change: Change) -> Self {
        Self {
            session,
            base,
            change,
        }
    }
}

impl Windows {
    fn edit_session(&self, mode: Mode, client: Option<&ProfileClient>) -> Option<u64> {
        let active = self.normal(mode)?.profile.as_ref()?;
        let source = client?;
        (source.session_id() == active.session_id() && source.profile_id() == active.profile_id())
            .then_some(active.session_id())
    }

    #[cfg(test)]
    fn submit_edit(
        &mut self,
        mode: Mode,
        client: Option<&ProfileClient>,
        edit: Edit,
    ) -> Result<(u64, Pending<PreferenceEdit>), SubmitError> {
        if self.edit_session(mode, client) != Some(edit.session) {
            return Err(SubmitError::Disabled);
        }
        let writes = self.edits.as_mut().ok_or(SubmitError::Disabled)?;
        let order = writes.submitted.checked_add(1).ok_or(SubmitError::Closed)?;
        let pending = client
            .ok_or(SubmitError::Disabled)?
            .edit_preferences(edit.base, vec![edit.change])?;
        writes.submitted = order;
        Ok((order, pending))
    }

    fn enqueue_changes(
        &mut self,
        mode: Mode,
        client: Option<&ProfileClient>,
        changes: Vec<Change>,
    ) -> Result<Option<(u64, u64, Pending<PreferenceEdit>)>, SubmitError> {
        if changes.is_empty() {
            return Ok(None);
        }
        let session = self
            .edit_session(mode, client)
            .ok_or(SubmitError::Disabled)?;
        let writes = self.edits.as_mut().ok_or(SubmitError::Disabled)?;
        let order = writes.submitted.checked_add(1).ok_or(SubmitError::Closed)?;
        if writes.in_flight {
            writes.submitted = order;
            writes.queued.push_back((session, order, changes));
            return Ok(None);
        }
        let pending = client
            .ok_or(SubmitError::Disabled)?
            .edit_preferences(writes.revision, changes)?;
        writes.submitted = order;
        writes.in_flight = true;
        Ok(Some((session, order, pending)))
    }

    fn complete_queued(
        &mut self,
        session: u64,
        order: u64,
        result: (Revision, Preferences),
        client: Option<&ProfileClient>,
    ) -> Result<Option<(u64, Pending<PreferenceEdit>)>, SubmitError> {
        if self.quitting
            || self
                .profile
                .as_ref()
                .is_none_or(|p| p.session_id() != session)
        {
            return Ok(None);
        }
        let Some(writes) = self.edits.as_mut() else {
            return Ok(None);
        };
        writes.in_flight = false;
        if order > writes.applied && order <= writes.submitted {
            writes.applied = order;
            writes.revision = result.0;
            writes.persisted = result.1;
        }
        while let Some((q_session, q_order, q_changes)) = writes.queued.pop_front() {
            if q_session != session {
                continue;
            }
            let Some(client) = client.filter(|p| p.session_id() == session) else {
                writes.queued.clear();
                return Err(SubmitError::Disabled);
            };
            let pending = client.edit_preferences(writes.revision, q_changes)?;
            writes.in_flight = true;
            return Ok(Some((q_order, pending)));
        }
        let persisted = writes.persisted.clone();
        self.apply_global_snapshot(persisted);
        Ok(None)
    }

    fn rollback_queued(&mut self, session: u64) -> Option<Preferences> {
        if self.quitting
            || self
                .profile
                .as_ref()
                .is_none_or(|p| p.session_id() != session)
        {
            return None;
        }
        let writes = self.edits.as_mut()?;
        writes.in_flight = false;
        writes.queued.clear();
        let persisted = writes.persisted.clone();
        self.apply_global_snapshot(persisted.clone());
        Some(persisted)
    }

    fn apply_global_snapshot(&mut self, prefs: Preferences) {
        if self.playback.simultaneous != prefs.simultaneous_playback {
            self.latest_playing = None;
        }
        self.playback = Playback::from(&prefs);
        self.preferences = prefs;
    }

    // Config is serialized on the writer, but foreground tasks may wake in
    // reverse order. A later successful snapshot includes every prior commit.
    #[cfg(test)]
    fn publish_edit(&mut self, session: u64, order: u64, result: (Revision, Preferences)) -> bool {
        if self.quitting
            || self
                .profile
                .as_ref()
                .is_none_or(|p| p.session_id() != session)
        {
            return false;
        }
        let Some(writes) = &mut self.edits else {
            return false;
        };
        if order <= writes.applied || order > writes.submitted {
            return false;
        }
        writes.applied = order;
        writes.revision = result.0;
        writes.persisted = result.1.clone();
        self.apply_global_snapshot(result.1);
        true
    }

    pub(super) fn save_changes(
        mode: Mode,
        origin: Option<WeakEntity<Desktop>>,
        changes: Vec<Change>,
        cx: &mut App,
    ) {
        if changes.is_empty() {
            return;
        }
        if mode != Mode::Normal {
            if let Some(origin) = origin.as_ref() {
                let target_id = origin.entity_id();
                let handle = cx.windows().into_iter().find_map(|h| {
                    let h = h.downcast::<Desktop>()?;
                    h.read(cx)
                        .ok()
                        .filter(|_| {
                            cx.global::<Self>()
                                .owners
                                .get(&h.window_id())
                                .is_some_and(|e| e.entity_id() == target_id)
                        })
                        .map(|_| h)
                });
                if let Some(handle) = handle {
                    let _ = handle.update(cx, |view, window, cx| {
                        let mut prefs = view.local_preferences.clone();
                        apply_changes(&mut prefs, &changes);
                        view.apply_preferences(&prefs, Some(window), cx);
                        view.local_preferences = prefs;
                        cx.notify();
                    });
                } else {
                    let _ = origin.update(cx, |view, cx| {
                        let mut prefs = view.local_preferences.clone();
                        apply_changes(&mut prefs, &changes);
                        view.apply_preferences(&prefs, None, cx);
                        view.local_preferences = prefs;
                        cx.notify();
                    });
                }
            }
            Self::sync_settings_for(mode, origin, None, cx);
            return;
        }

        let (snapshot, policy, client, should_persist, queued_start) = {
            let windows = cx.global_mut::<Self>();
            if windows.quitting {
                return;
            }
            let mut next = windows.preferences.clone();
            apply_changes(&mut next, &changes);
            windows.apply_global_snapshot(next.clone());
            let policy = Policy::from(&next);
            let editable = windows.edits.is_some();
            let client = windows.profile.clone();
            let start = if editable {
                Some(windows.enqueue_changes(Mode::Normal, client.as_ref(), changes))
            } else {
                None
            };
            (next, policy, client, editable, start)
        };

        cx.global_mut::<super::LayoutState>().policy = policy;
        Self::broadcast_normal_preferences(&snapshot, policy, None, cx);
        Self::sync_settings_for(Mode::Normal, None, None, cx);

        if !should_persist {
            return;
        }
        match queued_start {
            Some(Ok(Some((session, order, pending)))) => {
                Self::pump_preference_queue(session, order, pending, client, cx);
            }
            Some(Ok(None)) => {}
            Some(Err(_)) | None => {
                let session = client.as_ref().map(ProfileClient::session_id);
                if let Some(session) = session {
                    Self::rollback_and_broadcast(session, Some(ErrorKind::PermissionDenied), cx);
                }
            }
        }
    }

    fn pump_preference_queue(
        session: u64,
        mut order: u64,
        mut pending: Pending<PreferenceEdit>,
        client: Option<ProfileClient>,
        cx: &mut App,
    ) {
        cx.spawn(async move |cx| {
            loop {
                let result = pending.recv().await;
                let step = cx.update(|cx| match result {
                    Ok(Ok(snapshot)) => {
                        let next = cx.global_mut::<Self>().complete_queued(
                            session,
                            order,
                            snapshot,
                            client.as_ref(),
                        );
                        match next {
                            Ok(Some(item)) => Some(Ok(item)),
                            Ok(None) => {
                                let persisted = cx.global::<Self>().preferences.clone();
                                let policy = Policy::from(&persisted);
                                cx.global_mut::<super::LayoutState>().policy = policy;
                                Self::broadcast_normal_preferences(&persisted, policy, None, cx);
                                Self::sync_settings_for(Mode::Normal, None, None, cx);
                                None
                            }
                            Err(_) => Some(Err(Some(ErrorKind::PermissionDenied))),
                        }
                    }
                    Ok(Err(error)) => Some(Err(Some(error.kind()))),
                    Err(_) => Some(Err(None)),
                });
                match step {
                    Some(Ok((next_order, next_pending))) => {
                        order = next_order;
                        pending = next_pending;
                    }
                    Some(Err(kind)) => {
                        cx.update(|cx| Self::rollback_and_broadcast(session, kind, cx));
                        break;
                    }
                    None => break,
                }
            }
        })
        .detach();
    }

    fn rollback_and_broadcast(session: u64, kind: Option<ErrorKind>, cx: &mut App) {
        let Some(persisted) = cx.global_mut::<Self>().rollback_queued(session) else {
            return;
        };
        let policy = Policy::from(&persisted);
        cx.global_mut::<super::LayoutState>().policy = policy;
        let notice = error_notice(resolved_english(&persisted.language), kind);
        Self::broadcast_normal_preferences(&persisted, policy, Some(notice), cx);
        Self::sync_settings_for(Mode::Normal, None, Some(notice.into()), cx);
    }

    fn broadcast_normal_preferences(
        prefs: &Preferences,
        policy: Policy,
        notice: Option<&'static str>,
        cx: &mut App,
    ) {
        let targets: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|handle| handle.downcast::<Desktop>())
            .collect();
        Self::restyle_notes(prefs, cx);
        for handle in targets {
            let _ = handle.update(cx, |view, window, cx| {
                if view.mode != Mode::Normal {
                    return;
                }
                view.apply_preferences(prefs, Some(window), cx);
                view.apply_policy(policy, window, cx);
                if let Some(notice) = notice {
                    view.message = Some(notice);
                }
                cx.notify();
            });
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn save_preference(&mut self, change: Change, cx: &mut Context<Self>) {
        self.save_preferences(vec![change], cx);
    }

    pub(in crate::ui) fn save_preferences(&mut self, changes: Vec<Change>, cx: &mut Context<Self>) {
        if self.player.phase() == iris_app::Phase::Closed || changes.is_empty() {
            return;
        }
        let mode = self.mode;
        let origin = Some(cx.weak_entity());
        cx.defer(move |cx| Windows::save_changes(mode, origin, changes, cx));
    }

    pub(in crate::ui) fn reset_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_preview(cx);
        self.restore_workspace(window, cx);
        self.save_preferences(appearance_reset_changes(), cx);
    }

    pub(in crate::ui) fn scale_ui(
        &mut self,
        direction: std::cmp::Ordering,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_preview(cx);
        let next = self.appearance.ui_size().scaled(direction);
        let value = ui_size_to_str(next).to_owned();
        if self.mode != Mode::Normal {
            let mut prefs = self.local_preferences.clone();
            prefs.ui_size = value;
            self.apply_preferences(&prefs, Some(window), cx);
            self.local_preferences = prefs;
            cx.notify();
            return;
        }
        self.save_preference(Change::UiSize(value), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Location, ProfileWorker};
    use futures::executor::block_on;
    use iris_data::ProfileMode;
    use std::{fs, path::Path, time::Duration};

    fn open(parent: &Path, existing: Option<u64>) -> (ProfileWorker, Windows) {
        let location = match existing {
            None => Location::Create {
                parent: parent.to_owned(),
                portable: false,
            },
            Some(id) => Location::Reopen {
                parent: parent.to_owned(),
                expected: Some(id),
                portable: false,
                inspect: false,
            },
        };
        let (worker, (revision, preferences)) = block_on(ProfileWorker::start_with(
            location,
            ProfileMode::Normal,
            |_, config| {
                let c = config.unwrap();
                ((c.revision(), c.preferences().clone()), None)
            },
        ))
        .unwrap();
        let playback = Playback::from(&preferences);
        let windows = Windows {
            profile: Some(worker.client()),
            playback,
            edits: Some(Writes::new(revision, preferences.clone())),
            preferences,
            ..Windows::default()
        };
        (worker, windows)
    }

    #[test]
    fn apply_change_and_appearance_cover_preference_values() {
        let mut prefs = Preferences::default();
        assert_eq!(prefs.seek_step, 5.0);
        assert!(prefs.simultaneous_playback);
        apply_change(&mut prefs, &Change::Theme("oled".into()));
        apply_change(&mut prefs, &Change::UiSize("large".into()));
        apply_change(&mut prefs, &Change::Language("en".into()));
        apply_change(&mut prefs, &Change::UiFont("system".into()));
        apply_change(&mut prefs, &Change::MonoFont("system".into()));
        apply_change(&mut prefs, &Change::TimelineStyle("standard".into()));
        let base = Appearance::new(Some("Test Mono"));
        let updated = apply_appearance(base, &prefs);
        assert_eq!(updated.theme_id(), "oled");
        assert_eq!(updated.ui_size(), UiSize::Large);
        assert!(updated.english());
        assert!(updated.system_ui());
        assert!(updated.alternate_mono());
        assert!(!updated.timeline_curve());
    }

    #[test]
    fn private_actions_cannot_borrow_a_live_writers_settings_or_history() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let first = writer.client();
        let second = writer.client();
        let id = first.profile_id();
        let session = first.session_id();
        let settings = parent.join("iris-next/settings.toml");
        windows.history = Some(std::rc::Rc::new(std::cell::RefCell::new(
            crate::progress::History::new(first.clone()),
        )));
        let base = windows.edits.as_ref().unwrap().revision;
        let seek = Edit::new(session, base, Change::SeekStep(10.0));
        let simultaneous = Edit::new(session, base, Change::SimultaneousPlayback(false));
        assert!(windows.normal(Mode::Normal).unwrap().history.is_some());
        assert!(windows.edit_session(Mode::Normal, None).is_none());
        for (mode, edit) in [
            (Mode::Private, seek.clone()),
            (Mode::Private, simultaneous.clone()),
            (Mode::Safe, seek.clone()),
            #[cfg(feature = "devtools")]
            (Mode::Probe, simultaneous.clone()),
        ] {
            assert!(windows.normal(mode).is_none());
            assert!(matches!(
                windows.submit_edit(mode, Some(&first), edit),
                Err(SubmitError::Disabled)
            ));
        }
        assert!(!settings.exists());
        let (a, one) = windows
            .submit_edit(Mode::Normal, Some(&first), seek.clone())
            .unwrap();
        let (b, both) = windows
            .submit_edit(Mode::Normal, Some(&second), simultaneous)
            .unwrap();
        let (_, stale) = windows
            .submit_edit(Mode::Normal, Some(&second), seek.clone())
            .unwrap();
        let both = block_on(both.recv()).unwrap().unwrap();
        let first_only = block_on(one.recv()).unwrap().unwrap();
        assert_eq!(
            block_on(stale.recv()).unwrap().unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert!(windows.publish_edit(session, b, both.clone()));
        assert!(!windows.publish_edit(session, a, first_only));
        assert!(!windows.publish_edit(session, b, both.clone()));
        assert_eq!(windows.playback.step, Duration::from_secs(10));
        assert!(!windows.playback.simultaneous);
        let saved = fs::read(&settings).unwrap();
        assert!(windows.edit_session(Mode::Private, None).is_none());
        windows.quitting = true;
        assert!(windows.edit_session(Mode::Normal, Some(&second)).is_none());
        writer.shutdown().unwrap();

        let (reopened, mut current) = open(&parent, Some(id));
        let client = reopened.client();
        assert_ne!(client.session_id(), session);
        assert_eq!(current.playback.step, Duration::from_secs(10));
        assert!(!current.playback.simultaneous);
        assert!(matches!(
            current.submit_edit(Mode::Normal, Some(&client), seek),
            Err(SubmitError::Disabled)
        ));
        assert!(!current.publish_edit(session, b, both));
        reopened.shutdown().unwrap();
        assert_eq!(fs::read(settings).unwrap(), saved);
    }

    #[test]
    fn matching_values_after_two_peer_edits_do_not_restore_the_old_revision() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let first = writer.client();
        let peer = writer.client();
        let base = windows.edits.as_ref().unwrap().revision;
        let session = first.session_id();
        let seek = Edit::new(session, base, Change::SeekStep(10.0));
        let stale = Edit::new(session, base, Change::SimultaneousPlayback(false));
        for expected in [false, true] {
            let cur_base = windows.edits.as_ref().unwrap().revision;
            let choice = Edit::new(session, cur_base, Change::SimultaneousPlayback(expected));
            let (order, reply) = windows
                .submit_edit(Mode::Normal, Some(&peer), choice)
                .unwrap();
            let snapshot = block_on(reply.recv()).unwrap().unwrap();
            assert!(windows.publish_edit(session, order, snapshot));
            assert_eq!(windows.playback.simultaneous, expected);
        }
        let current_base = windows.edits.as_ref().unwrap().revision;
        assert_ne!(current_base, stale.base);
        let settings = parent.join("iris-next/settings.toml");
        let saved = fs::read(&settings).unwrap();
        let (_, rejected) = windows
            .submit_edit(Mode::Normal, Some(&first), stale)
            .unwrap();
        assert_eq!(
            block_on(rejected.recv()).unwrap().unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&settings).unwrap(), saved);
        // The unchanged field from that same base can still be rebased.
        let (order, reply) = windows
            .submit_edit(Mode::Normal, Some(&first), seek)
            .unwrap();
        let snapshot = block_on(reply.recv()).unwrap().unwrap();
        assert!(windows.publish_edit(session, order, snapshot));
        writer.shutdown().unwrap();
        let (reopened, current) = open(&parent, Some(first.profile_id()));
        assert!(current.playback.simultaneous);
        assert_eq!(current.playback.step, Duration::from_secs(10));
        reopened.shutdown().unwrap();
    }

    #[test]
    fn a_replaced_configuration_is_never_overwritten_by_a_mounted_choice() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let client = writer.client();
        let base = windows.edits.as_ref().unwrap().revision;
        let seek = Edit::new(client.session_id(), base, Change::SeekStep(10.0));
        let path = parent.join("iris-next/settings.toml");
        fs::write(&path, b"unknown = 7\nseek_step = 2.5\n").unwrap();
        let (_, pending) = windows
            .submit_edit(Mode::Normal, Some(&client), seek)
            .unwrap();
        assert!(block_on(pending.recv()).unwrap().is_err());
        assert_eq!(windows.playback.step, Duration::from_secs(5));
        writer.shutdown().unwrap();
        assert_eq!(fs::read(path).unwrap(), b"unknown = 7\nseek_step = 2.5\n");
    }

    #[test]
    fn serial_queue_coerces_rapid_edits_and_rolls_back_on_external_replace() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let client = writer.client();
        let session = client.session_id();
        let (s1, o1, p1) = windows
            .enqueue_changes(
                Mode::Normal,
                Some(&client),
                vec![Change::Theme("oled".into())],
            )
            .unwrap()
            .unwrap();
        assert_eq!(s1, session);
        assert!(
            windows
                .enqueue_changes(
                    Mode::Normal,
                    Some(&client),
                    vec![Change::Theme("studio".into())]
                )
                .unwrap()
                .is_none()
        );
        let snap1 = block_on(p1.recv()).unwrap().unwrap();
        let (o2, p2) = windows
            .complete_queued(session, o1, snap1, Some(&client))
            .unwrap()
            .unwrap();
        let snap2 = block_on(p2.recv()).unwrap().unwrap();
        assert!(
            windows
                .complete_queued(session, o2, snap2, Some(&client))
                .unwrap()
                .is_none()
        );
        assert_eq!(windows.preferences.theme, "studio");

        let path = parent.join("iris-next/settings.toml");
        fs::write(&path, b"theme = \"daylight\"\n").unwrap();
        let (_, _o3, p3) = windows
            .enqueue_changes(
                Mode::Normal,
                Some(&client),
                vec![Change::Theme("glacier".into())],
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            block_on(p3.recv()).unwrap().unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        let rolled = windows.rollback_queued(session).unwrap();
        assert_eq!(rolled.theme, "studio");
        assert_eq!(windows.preferences.theme, "studio");
        assert_eq!(fs::read(&path).unwrap(), b"theme = \"daylight\"\n");
        writer.shutdown().unwrap();
    }
}
