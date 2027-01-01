//! Preference edits share one serial queue per normal profile session.
//! Updates apply optimistically across regular windows and roll back on failure.
//! Private, safe and diagnostic windows stay strictly window-local.
use super::{Desktop, Playback, ProfileClient, Windows};
use crate::{
    platform::photo_actions::capture::Format,
    profile::{Pending, PreferenceEdit, PreferenceImport, SubmitError},
    startup::Mode,
    ui::{
        kit::{Appearance, UiSize},
        window_placement::Policy,
    },
};
use gpui::{App, Context, WeakEntity, Window};
use iris_app::{
    PlaybackMode,
    audio_output::{AudioEffects, Downmix, Equalizer, MixLevel, OutputPolicy},
    locale::{AppLocale, detect_env_locale_tag},
};
use iris_data::config::{Change, Preferences, Revision};
use iris_data::import::{self, ImportError};
use iris_media::{SubtitleAssOverride, SubtitleLang, SubtitleStyle};
use std::{collections::VecDeque, io::ErrorKind};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum TimelineVisibility {
    #[default]
    Always,
    Hover,
    Hidden,
}

macro_rules! str_enum {
    ($from:ident, $to:ident, $ty:ty, default: $def:ident => $def_s:literal, $($var:ident => $s:literal),+ $(,)?) => {
        pub(in crate::ui) fn $from(value: &str) -> $ty {
            match value { $($s => <$ty>::$var,)+ _ => <$ty>::$def }
        }
        pub(in crate::ui) fn $to(value: $ty) -> &'static str {
            match value { <$ty>::$def => $def_s, $(<$ty>::$var => $s,)+ }
        }
    };
}

str_enum!(ui_size_from_str, ui_size_to_str, UiSize,
    default: Standard => "standard", Small => "small", Large => "large", XLarge => "xlarge");
str_enum!(playback_mode_from_str, playback_mode_to_str, PlaybackMode,
    default: Pause => "pause", Next => "next", RepeatAll => "repeat_all", Loop => "loop", Shuffle => "shuffle");
str_enum!(capture_format_from_str, capture_format_to_str, Format,
    default: Png => "png", Jpeg => "jpeg", Webp => "webp");

pub(in crate::ui) fn timeline_visibility_from_str(value: &str) -> TimelineVisibility {
    match value {
        "hover" => TimelineVisibility::Hover,
        "hidden" => TimelineVisibility::Hidden,
        _ => TimelineVisibility::Always,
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

/// A portable profile may configure mixing. Only the live device panel
/// owns the format policy for a specific receiver.
pub(in crate::ui) fn output_policy_from_preferences(
    prefs: &Preferences,
    mut current: OutputPolicy,
    previous: Option<&Preferences>,
) -> OutputPolicy {
    if let Some(before) = previous {
        if before.downmix_normalize != prefs.downmix_normalize {
            current.downmix.normalize = prefs.downmix_normalize;
        }
        if before.downmix_center != prefs.downmix_center {
            current.downmix.center = MixLevel::new(prefs.downmix_center);
        }
        if before.downmix_surround != prefs.downmix_surround {
            current.downmix.surround = MixLevel::new(prefs.downmix_surround);
        }
        if before.downmix_lfe != prefs.downmix_lfe {
            current.downmix.lfe = prefs.downmix_lfe;
        }
    } else if current == OutputPolicy::default() {
        current.downmix = Downmix {
            normalize: prefs.downmix_normalize,
            center: MixLevel::new(prefs.downmix_center),
            surround: MixLevel::new(prefs.downmix_surround),
            lfe: prefs.downmix_lfe,
        };
    }
    current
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
    macro_rules! apply {
        (copy: [$($cv:ident => $cf:ident),* $(,)?], clone: [$($sv:ident => $sf:ident),* $(,)?]) => {
            match change {
                $(Change::$cv(v) => prefs.$cf = *v,)*
                $(Change::$sv(v) => prefs.$sf = v.clone(),)*
            }
        };
    }
    apply! {
        copy: [
            SeekStep => seek_step, ResumePlayback => resume_playback,
            SimultaneousPlayback => simultaneous_playback, RememberWindowSize => remember_window_size,
            FitWindowToVideo => fit_window_to_video, FramelessWindow => frameless_window,
            FullscreenHideMs => fullscreen_hide_ms,
            HoldSpeed => hold_speed, SpeedStep => speed_step, SingleWindow => single_window,
            HardwareDecoding => hardware_decoding, ScreenshotSubtitles => screenshot_subtitles,
            MusicModeFit => music_mode_fit, FineTools => fine_tools,
            ScreenshotClipboard => screenshot_clipboard, PhotoFilmstrip => photo_filmstrip,
            SubBorder => sub_border, SubShadow => sub_shadow, SubBgOpacity => sub_bg_opacity,
            SecondarySubPos => secondary_sub_pos, AudioPitch => audio_pitch, AudioGain => audio_gain,
            DownmixNormalize => downmix_normalize, DownmixLfe => downmix_lfe,
            DownmixCenter => downmix_center, DownmixSurround => downmix_surround,
        ],
        clone: [
            AlwaysOnTopMode => always_on_top_mode, OpenWindowSize => open_window_size,
            Theme => theme, UiSize => ui_size, Language => language, UiFont => ui_font,
            MonoFont => mono_font, TimelineStyle => timeline_style,
            TimelineVisibility => timeline_visibility, EndBehavior => end_behavior,
            ScreenshotFormat => screenshot_format, StartWindow => start_window,
            OsdPosition => osd_position, FullscreenClock => fullscreen_clock,
            ScreenshotDir => screenshot_dir, PhotoDefaultView => photo_default_view,
            PhotoDblclick => photo_dblclick, SubLang => sub_lang, SubFont => sub_font,
            AssOverride => ass_override,
        ]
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
    let (zh, en) = match kind {
        Some(ErrorKind::AlreadyExists) => (
            "配置文件已在外部更改，已恢复上次保存的设置",
            "Settings file changed externally. Reverted to last saved values.",
        ),
        Some(ErrorKind::PermissionDenied) => (
            "资料暂时不可写，已恢复上次保存的设置",
            "Profile is unavailable for writing. Reverted to last saved values.",
        ),
        _ => (
            "设置未能保存，已恢复上次保存的设置",
            "Could not save settings. Reverted to last saved values.",
        ),
    };
    if english { en } else { zh }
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
        let (active, source) = (self.normal(mode)?.profile.as_ref()?, client?);
        (source.session_id() == active.session_id() && source.profile_id() == active.profile_id())
            .then_some(active.session_id())
    }

    fn matches_session(&self, session: u64) -> bool {
        !self.quitting
            && self
                .profile
                .as_ref()
                .is_some_and(|p| p.session_id() == session)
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

    // A reviewed import cannot be rebased on an uncommitted edit. Reserve
    // the writer before dispatch so later edits queue behind it as usual.
    fn submit_import(
        &mut self,
        mode: Mode,
        client: &ProfileClient,
        review: import::Preview,
    ) -> Result<(u64, Pending<PreferenceImport>), SubmitError> {
        self.submit_review(mode, client, |base| client.import_preferences(base, review))
    }

    pub(super) fn submit_review<T>(
        &mut self,
        mode: Mode,
        client: &ProfileClient,
        submit: impl FnOnce(Revision) -> Result<Pending<T>, SubmitError>,
    ) -> Result<(u64, Pending<T>), SubmitError> {
        self.edit_session(mode, Some(client))
            .ok_or(SubmitError::Disabled)?;
        let writes = self.edits.as_mut().ok_or(SubmitError::Disabled)?;
        if writes.in_flight {
            return Err(SubmitError::Busy);
        }
        let order = writes.submitted.checked_add(1).ok_or(SubmitError::Closed)?;
        let pending = submit(writes.revision)?;
        writes.submitted = order;
        writes.in_flight = true;
        Ok((order, pending))
    }

    fn complete_queued(
        &mut self,
        session: u64,
        order: u64,
        result: (Revision, Preferences),
        client: Option<&ProfileClient>,
    ) -> Result<Option<(u64, Pending<PreferenceEdit>)>, SubmitError> {
        if !self.matches_session(session) {
            return Ok(None);
        }
        let Some(writes) = self.edits.as_mut() else {
            return Ok(None);
        };
        writes.in_flight = false;
        if order > writes.applied && order <= writes.submitted {
            (writes.applied, writes.revision, writes.persisted) = (order, result.0, result.1);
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
        if !self.matches_session(session) {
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
        if self.preferences.resume_playback
            && !prefs.resume_playback
            && let Some(history) = &self.history
        {
            history.borrow().clears.progress.clear();
        }
        self.playback = Playback::from(&prefs);
        self.preferences = prefs;
    }

    #[cfg(test)]
    fn publish_edit(&mut self, session: u64, order: u64, result: (Revision, Preferences)) -> bool {
        if !self.matches_session(session) {
            return false;
        }
        let Some(writes) = &mut self.edits else {
            return false;
        };
        if order <= writes.applied || order > writes.submitted {
            return false;
        }
        (writes.applied, writes.revision, writes.persisted) = (order, result.0, result.1.clone());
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
                    cx.global::<Self>()
                        .owners
                        .get(&h.window_id())
                        .is_some_and(|e| e.entity_id() == target_id)
                        .then_some(h)
                });
                let apply_local =
                    |view: &mut Desktop, win: Option<&mut Window>, cx: &mut Context<Desktop>| {
                        let mut prefs = view.local_preferences.clone();
                        apply_changes(&mut prefs, &changes);
                        view.apply_preferences(&prefs, win, cx);
                        view.local_preferences = prefs;
                        cx.notify();
                    };
                match handle {
                    Some(h) => _ = h.update(cx, |v, w, cx| apply_local(v, Some(w), cx)),
                    None => _ = origin.update(cx, |v, cx| apply_local(v, None, cx)),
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

    /// Always drain edits queued while a review was being confirmed.
    /// A rejected review leaves the last committed snapshot intact.
    pub(super) fn finish_review(
        order: u64,
        client: ProfileClient,
        snapshot: Option<(Revision, Preferences)>,
        cx: &mut App,
    ) -> bool {
        let session = client.session_id();
        let windows = cx.global::<Self>();
        let Some(writes) = windows
            .edits
            .as_ref()
            .filter(|_| windows.matches_session(session))
        else {
            return false;
        };
        let current = snapshot.unwrap_or_else(|| (writes.revision, writes.persisted.clone()));
        match Self::finish_preference_write(session, order, current, Some(&client), cx) {
            Ok(Some((next_order, next))) => {
                Self::pump_preference_queue(session, next_order, next, Some(client), cx)
            }
            Ok(None) => {}
            Err(_) => Self::rollback_and_broadcast(session, Some(ErrorKind::PermissionDenied), cx),
        }
        true
    }

    fn finish_preference_write(
        session: u64,
        order: u64,
        snapshot: (Revision, Preferences),
        client: Option<&ProfileClient>,
        cx: &mut App,
    ) -> Result<Option<(u64, Pending<PreferenceEdit>)>, SubmitError> {
        let windows = cx.global_mut::<Self>();
        if !windows.matches_session(session) {
            return Ok(None);
        }
        let next = windows.complete_queued(session, order, snapshot, client)?;
        if next.is_none() {
            let persisted = windows.preferences.clone();
            let policy = Policy::from(&persisted);
            cx.global_mut::<super::LayoutState>().policy = policy;
            Self::broadcast_normal_preferences(&persisted, policy, None, cx);
            Self::sync_settings_for(Mode::Normal, None, None, cx);
        }
        Ok(next)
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
                        let next = Self::finish_preference_write(
                            session,
                            order,
                            snapshot,
                            client.as_ref(),
                            cx,
                        );
                        match next {
                            Ok(Some(item)) => Some(Ok(item)),
                            Ok(None) => None,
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
    pub(in crate::ui) fn import_preferences(
        &self,
        review: import::Preview,
        cx: &mut App,
    ) -> Result<gpui::Task<Result<(), ImportError>>, SubmitError> {
        let client = self.profile.clone().ok_or(SubmitError::Disabled)?;
        let windows = cx.global_mut::<Windows>();
        let (order, pending) = windows.submit_import(self.mode, &client, review)?;
        Ok(cx.spawn(async move |cx| {
            let result = pending
                .recv()
                .await
                .unwrap_or(Err(ImportError::TargetChanged));
            cx.update(|cx| {
                let (snapshot, outcome) = match result {
                    Ok(current) => (Some(current), Ok(())),
                    Err(error) => (None, Err(error)),
                };
                if !Windows::finish_review(order, client, snapshot, cx) {
                    return Err(ImportError::TargetChanged);
                }
                outcome
            })
        }))
    }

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
        self.reset_plugin_overlay(cx);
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
        let windows = Windows {
            profile: Some(worker.client()),
            playback: Playback::from(&preferences),
            edits: Some(Writes::new(revision, preferences.clone())),
            preferences,
            ..Windows::default()
        };
        (worker, windows)
    }

    #[test]
    fn profile_loads_edits_and_rollbacks_preserve_each_receivers_format() {
        use iris_app::audio_output::{Channels, Passthrough};
        let preferences = Preferences::default();
        let automatic = iris_media::AudioRoute::default().for_next_load().policy;
        assert_eq!(
            output_policy_from_preferences(&preferences, automatic, None),
            automatic
        );
        let named = OutputPolicy {
            channels: Channels::Surround51,
            passthrough: Passthrough::Ac3Dts,
            downmix: Downmix {
                center: MixLevel::new(2.5),
                ..Downmix::default()
            },
        };
        assert_eq!(
            output_policy_from_preferences(&preferences, named, None),
            named
        );
        let mut mixing = preferences.clone();
        mixing.downmix_lfe = true;
        for receiver in [automatic, named] {
            let adjusted = output_policy_from_preferences(&mixing, receiver, Some(&preferences));
            assert_eq!(adjusted.passthrough, receiver.passthrough);
            assert_eq!(adjusted.downmix.center, receiver.downmix.center);
            assert!(adjusted.downmix.lfe);
            assert_eq!(
                output_policy_from_preferences(&preferences, adjusted, Some(&mixing)),
                receiver
            );
        }
    }

    #[test]
    fn apply_change_and_appearance_cover_preference_values() {
        let mut prefs = Preferences::default();
        assert!(prefs.seek_step == 5.0 && prefs.simultaneous_playback);
        for c in [
            Change::Theme("oled".into()),
            Change::UiSize("large".into()),
            Change::Language("en".into()),
            Change::UiFont("system".into()),
            Change::MonoFont("system".into()),
            Change::TimelineStyle("standard".into()),
        ] {
            apply_change(&mut prefs, &c);
        }
        let u = apply_appearance(Appearance::new(Some("Test Mono")), &prefs);
        assert_eq!((u.theme_id(), u.ui_size()), ("oled", UiSize::Large));
        assert!(u.english() && u.system_ui() && u.alternate_mono() && !u.timeline_curve());
    }

    #[test]
    fn reviewed_preferences_and_later_peer_edits_share_the_live_writer_queue() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let client = writer.client();
        let peer = writer.client();
        let session = client.session_id();
        let old = parent.join("selected");
        fs::create_dir(&old).unwrap();
        for name in [".iris-instance.lock", ".iris-profile-restore.lock"] {
            fs::write(old.join(name), []).unwrap();
        }
        fs::write(old.join("settings.conf"), "seek_step=2.5\n").unwrap();
        let preview = || {
            let folder = old.clone();
            let pending = client
                .submit(move |db| import::preview(&folder, db.profile()))
                .unwrap();
            block_on(pending.recv()).unwrap().unwrap()
        };
        for mode in [Mode::Private, Mode::Safe] {
            assert!(matches!(
                windows.submit_import(mode, &client, preview()),
                Err(SubmitError::Disabled)
            ));
        }
        let review = preview();
        let other = preview();
        let (order, pending) = windows
            .submit_import(Mode::Normal, &client, review)
            .unwrap();
        assert!(matches!(
            windows.submit_import(Mode::Normal, &peer, other),
            Err(SubmitError::Busy)
        ));
        assert!(
            windows
                .enqueue_changes(
                    Mode::Normal,
                    Some(&peer),
                    vec![Change::Theme("oled".into())]
                )
                .unwrap()
                .is_none()
        );
        let imported = block_on(pending.recv()).unwrap().unwrap();
        assert_eq!(imported.1.seek_step, 2.5);
        let (next_order, queued) = windows
            .complete_queued(session, order, imported, Some(&client))
            .unwrap()
            .unwrap();
        let result = block_on(queued.recv()).unwrap().unwrap();
        assert!(
            windows
                .complete_queued(session, next_order, result, Some(&client))
                .unwrap()
                .is_none()
        );
        assert_eq!(windows.preferences.seek_step, 2.5);
        assert_eq!(windows.preferences.theme, "oled");
        assert_eq!(preview().status(), import::Status::AlreadyMatches);
        writer.shutdown().unwrap();
    }

    #[test]
    fn selective_restore_and_waiting_peer_write_use_the_same_config_after_reopening() {
        use iris_data::backup::{
            BackupSections, SelectionChecks, SelectiveRestore, export_selective,
        };
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let client = writer.client();
        let peer = writer.client();
        let session = client.session_id();
        let profile = client.profile_id();
        let output = parent.join("backups");
        fs::create_dir(&output).unwrap();
        let file = output.join("iris-profile-backup.json");
        let sections = BackupSections {
            settings: true,
            shortcuts: false,
            presets: false,
            bookmarks: false,
        };
        let validators = SelectionChecks {
            shortcuts: |_| false,
            preset: |_| false,
        };
        let path = file.clone();
        let export = client
            .submit(move |db| export_selective(db, &path, sections, None, validators))
            .unwrap();
        assert!(block_on(export.recv()).unwrap().unwrap().settings);
        let review = || {
            let path = file.clone();
            let pending = client
                .submit(move |db| SelectiveRestore::review(db, &path, sections, validators))
                .unwrap();
            block_on(pending.recv()).unwrap().unwrap()
        };
        let stale = review();
        let (_, order, pending) = windows
            .enqueue_changes(Mode::Normal, Some(&client), vec![Change::SeekStep(17.)])
            .unwrap()
            .unwrap();
        assert!(matches!(
            windows.submit_review(Mode::Normal, &peer, |base| peer
                .restore_preferences(base, review())),
            Err(SubmitError::Busy)
        ));
        let changed = block_on(pending.recv()).unwrap().unwrap();
        windows
            .complete_queued(session, order, changed, Some(&client))
            .unwrap();
        let (order, pending) = windows
            .submit_review(Mode::Normal, &client, |base| {
                client.restore_preferences(base, stale)
            })
            .unwrap();
        assert_eq!(
            block_on(pending.recv()).unwrap(),
            Err(iris_data::db::DbError::Stale)
        );
        let writes = windows.edits.as_ref().unwrap();
        let actual = (writes.revision, writes.persisted.clone());
        windows
            .complete_queued(session, order, actual, Some(&client))
            .unwrap();
        assert_eq!(windows.preferences.seek_step, 17.);

        let restored = review();
        let (order, pending) = windows
            .submit_review(Mode::Normal, &client, |base| {
                client.restore_preferences(base, restored)
            })
            .unwrap();
        assert!(
            windows
                .enqueue_changes(
                    Mode::Normal,
                    Some(&peer),
                    vec![Change::Theme("oled".into())]
                )
                .unwrap()
                .is_none()
        );
        let snapshot = block_on(pending.recv()).unwrap().unwrap();
        assert_eq!(snapshot.1.seek_step, 5.);
        let (order, pending) = windows
            .complete_queued(session, order, snapshot, Some(&client))
            .unwrap()
            .unwrap();
        let snapshot = block_on(pending.recv()).unwrap().unwrap();
        assert!(
            windows
                .complete_queued(session, order, snapshot, Some(&client))
                .unwrap()
                .is_none()
        );
        assert_eq!(windows.preferences.seek_step, 5.);
        assert_eq!(windows.preferences.theme, "oled");
        writer.shutdown().unwrap();
        let (reopened, windows) = open(&parent, Some(profile));
        assert_eq!(windows.preferences.seek_step, 5.);
        assert_eq!(windows.preferences.theme, "oled");
        reopened.shutdown().unwrap();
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
    fn disabling_resume_revokes_old_opens_even_if_immediately_reenabled() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let history = crate::progress::History::new(writer.client());
        let cutoff = history.clears.progress.clone();
        windows.history = Some(std::rc::Rc::new(std::cell::RefCell::new(history)));
        let mut player = iris_app::Player::default();
        let old = player.open(parent.join("a.mkv")).unwrap();
        let previous = cutoff.recording(&old).unwrap();
        let saved = windows.preferences.clone();
        assert!(saved.resume_playback);
        let mut disabled = saved.clone();
        disabled.resume_playback = false;
        windows.apply_global_snapshot(disabled);
        windows.apply_global_snapshot(saved);
        assert!(!previous.current());
        assert!(cutoff.recording(&old).is_none());
        assert!(
            cutoff
                .recording(&player.open(parent.join("b.mkv")).unwrap())
                .is_some()
        );
        writer.shutdown().unwrap();
    }

    #[test]
    fn matching_values_after_two_peer_edits_do_not_restore_the_old_revision() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (writer, mut windows) = open(&parent, None);
        let (first, peer) = (writer.client(), writer.client());
        let base = windows.edits.as_ref().unwrap().revision;
        let session = first.session_id();
        let seek = Edit::new(session, base, Change::SeekStep(10.0));
        let stale = Edit::new(session, base, Change::SimultaneousPlayback(false));
        let commit = |win: &mut Windows, client: &ProfileClient, edit: Edit| {
            let (order, reply) = win.submit_edit(Mode::Normal, Some(client), edit).unwrap();
            assert!(win.publish_edit(session, order, block_on(reply.recv()).unwrap().unwrap()));
        };
        for expected in [false, true] {
            let cur_base = windows.edits.as_ref().unwrap().revision;
            commit(
                &mut windows,
                &peer,
                Edit::new(session, cur_base, Change::SimultaneousPlayback(expected)),
            );
            assert_eq!(windows.playback.simultaneous, expected);
        }
        assert_ne!(windows.edits.as_ref().unwrap().revision, stale.base);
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
        commit(&mut windows, &first, seek);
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
        let enqueue = |win: &mut Windows, theme: &str| {
            win.enqueue_changes(
                Mode::Normal,
                Some(&client),
                vec![Change::Theme(theme.into())],
            )
            .unwrap()
        };
        let (s1, o1, p1) = enqueue(&mut windows, "oled").unwrap();
        assert_eq!(s1, session);
        assert!(enqueue(&mut windows, "studio").is_none());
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
        let (_, _o3, p3) = enqueue(&mut windows, "glacier").unwrap();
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
