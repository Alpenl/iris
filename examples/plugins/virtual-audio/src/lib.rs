//! Three seconds of deterministic synthesized PCM supplied by an isolated
//! `StreamStore`, paired with a declarative sidebar demonstrating continuous
//! `Widget::Slider` controls, `Widget::ListItem` optional remote thumbnails,
//! `OpenSourceEntry`, `QueueAdd`, `SourceEntry.actions` / `badge`, inline
//! `EnhancementResource::Blob` WebVTT subtitle attachment, and deterministic
//! `MockHost` unit tests.
use iris_plugin_sdk::{
    api::{
        RemoteResource, SourceEntryKind, SourceErrorKind, StreamVariant,
        v2::{
            Capability, ErrorCode, Generation, HostCommand, HostEvent, Id, WireU64,
            enhance::{SubtitleFormat, TimedTextSegment},
            source::{MediaDetails, PlaybackStart, PlaylistEntry, SourceEntry},
            stream::StreamContext,
        },
    },
    client::{Host, Init},
    serde_json::Value,
    source::{PageBuilder, SourceEntryBuilder, StreamBuilder, source_error},
    ui::{SectionBuilder, SidebarBuilder, icon_button_spec, playback},
    window::WindowMap,
};

pub const SAMPLE_RATE: u32 = 8_000;
pub const DURATION_SECS: usize = 3;
pub const SIZE: usize = 44 + (SAMPLE_RATE as usize) * DURATION_SECS * 2;
pub const ENTRY_NAME: &str = "测试音频（3 秒）";

const MIN_FREQ_HZ: u16 = 110;
const MAX_FREQ_HZ: u16 = 1_760;
const MIN_GAIN_PCT: u8 = 10;
const MAX_GAIN_PCT: u8 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToneProfile {
    pub freq_hz: u16,
    pub gain_pct: u8,
}

impl Default for ToneProfile {
    fn default() -> Self {
        Self {
            freq_hz: 400,
            gain_pct: 50,
        }
    }
}

impl ToneProfile {
    pub fn clamped(freq_hz: u16, gain_pct: u8) -> Self {
        Self {
            freq_hz: freq_hz.clamp(MIN_FREQ_HZ, MAX_FREQ_HZ),
            gain_pct: gain_pct.clamp(MIN_GAIN_PCT, MAX_GAIN_PCT),
        }
    }

    pub fn amplitude(self) -> i16 {
        i16::from(self.gain_pct.clamp(MIN_GAIN_PCT, MAX_GAIN_PCT)) * 20
    }

    pub fn encode_context(self) -> Vec<u8> {
        format!("pcm-v2:{}:{}", self.freq_hz, self.gain_pct).into_bytes()
    }

    pub fn decode_context(bytes: &[u8]) -> Self {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Self::default();
        };
        let Some(rest) = text.trim().strip_prefix("pcm-v2:") else {
            return Self::default();
        };
        let Some((freq, gain)) = rest.split_once(':') else {
            return Self::default();
        };
        let (Ok(freq_hz), Ok(gain_pct)) = (freq.parse::<u16>(), gain.parse::<u8>()) else {
            return Self::default();
        };
        Self::clamped(freq_hz, gain_pct)
    }
}

struct TonePreset {
    entry_id: &'static str,
    action_id: &'static str,
    title: &'static str,
    badge: &'static str,
    profile: ToneProfile,
    /// Optional demo `RemoteResource` thumbnail URL illustrating the
    /// `Widget::ListItem` thumbnail field. Because this example intentionally
    /// requests zero network permissions (`net_http` is omitted), the host
    /// renders the framed thumbnail placeholder cleanly without making any
    /// outbound HTTP request.
    demo_thumbnail_url: Option<&'static str>,
}

const TONE_PRESETS: &[TonePreset] = &[
    TonePreset {
        entry_id: "tone",
        action_id: "preset_tone",
        title: ENTRY_NAME,
        badge: "PCM 400Hz",
        profile: ToneProfile {
            freq_hz: 400,
            gain_pct: 50,
        },
        demo_thumbnail_url: Some("https://example.invalid/iris-examples/tone-400hz.png"),
    },
    TonePreset {
        entry_id: "tone-a4",
        action_id: "preset_a4",
        title: "标准音 A4（440 Hz · 3 秒）",
        badge: "A4 440Hz",
        profile: ToneProfile {
            freq_hz: 440,
            gain_pct: 60,
        },
        demo_thumbnail_url: Some("https://example.invalid/iris-examples/tone-440hz.png"),
    },
    TonePreset {
        entry_id: "tone-low",
        action_id: "preset_low",
        title: "低频检测（220 Hz · 3 秒）",
        badge: "LOW 220Hz",
        profile: ToneProfile {
            freq_hz: 220,
            gain_pct: 70,
        },
        demo_thumbnail_url: None,
    },
];

// Four independent series. The episode id is stable across search, history
// and playlist re-resolution, even when two seasons use the same tone.
const SERIES: [std::ops::RangeInclusive<usize>; 4] = [1..=16, 17..=17, 18..=19, 20..=22];

fn season_id(id: &str) -> Option<usize> {
    let season = id.strip_prefix("season-")?.parse().ok()?;
    (SERIES.iter().any(|group| group.contains(&season)) && id == format!("season-{season}"))
        .then_some(season)
}

fn episode_id(id: &str) -> Option<(usize, usize)> {
    let (season, episode) = id.strip_prefix("season-")?.split_once('-')?;
    let season = season.parse::<usize>().ok()?;
    let episode = episode.parse::<usize>().ok()?;
    (SERIES.iter().any(|group| group.contains(&season))
        && (1..=season_count(season)).contains(&episode)
        && !(season == 1 && episode == 57)
        && id == format!("season-{season}-{episode}"))
    .then_some((season, episode))
}

fn find_preset_by_entry(entry_id: &str) -> Option<&'static TonePreset> {
    if let Some((_, episode)) = episode_id(entry_id) {
        return Some(&TONE_PRESETS[episode % TONE_PRESETS.len()]);
    }
    TONE_PRESETS.iter().find(|p| p.entry_id == entry_id)
}

fn find_preset_by_action(action_id: &str) -> Option<&'static TonePreset> {
    TONE_PRESETS.iter().find(|p| p.action_id == action_id)
}

pub fn matches_query(query: Option<&str>) -> bool {
    matches_entry_query(ENTRY_NAME, query)
}

fn matches_entry_query(name: &str, query: Option<&str>) -> bool {
    query
        .map(str::trim)
        .is_none_or(|q| q.is_empty() || name.contains(q))
}

pub fn resolve_error(
    source_id: &str,
    entry_id: &str,
    variant: Option<&str>,
) -> Option<&'static str> {
    if source_id != "audio" || find_preset_by_entry(entry_id).is_none() {
        Some("未找到请求的虚拟音频条目")
    } else if variant.is_some_and(|id| !matches!(id, "normal" | "quiet")) {
        Some("没有这个音量版本")
    } else {
        None
    }
}

pub fn render_tone_vtt(profile: ToneProfile) -> String {
    format!(
        "WEBVTT\n\n00:00.000 --> 00:01.500\n合成测试音 · {} Hz（增益 {}%）\n\n00:01.500 --> 00:03.000\n8 kHz 16-bit 单声道 PCM · 内联 Blob 字幕示例\n",
        profile.freq_hz, profile.gain_pct
    )
}

fn lesson_details() -> MediaDetails {
    MediaDetails {
        creator: Some("Iris 示例".into()),
        collection: Some("听辨练习".into()),
        ..Default::default()
    }
}

fn variants() -> Vec<StreamVariant> {
    [("normal", "原始增益"), ("quiet", "半增益")]
        .map(|(id, label)| StreamVariant {
            id: id.into(),
            label: label.into(),
        })
        .into()
}

fn lesson(preset: &TonePreset, custom: ToneProfile) -> SourceEntry {
    let effective = if preset.entry_id == "tone" {
        custom
    } else {
        preset.profile
    };
    let badge = if preset.entry_id == "tone" {
        format!("PCM {}Hz", effective.freq_hz)
    } else {
        preset.badge.to_string()
    };
    SourceEntryBuilder::media(preset.entry_id, preset.title, SourceEntryKind::Audio)
        .size(SIZE as u64)
        .duration(DURATION_SECS as f64)
        .details(lesson_details())
        .variants(variants())
        .subtitle(format!(
            "{} Hz · 增益 {}%",
            effective.freq_hz, effective.gain_pct
        ))
        .badge(badge)
        .description(format!(
            "确定性 3 秒 8 kHz 16-bit PCM 测试音（{} Hz，增益 {}%）",
            effective.freq_hz, effective.gain_pct
        ))
        .action("play_now", "立即播放", Some("play".into()))
        .action("queue_next", "下一首播放", Some("plus".into()))
        .build()
}

fn playlist_entry_for_preset(preset: &TonePreset, custom: ToneProfile) -> PlaylistEntry {
    lesson(preset, custom).as_playlist_entry("audio")
}

fn season_count(season: usize) -> usize {
    match season {
        1 => 398,
        2 => 1000,
        3 => 1,
        4 => 30,
        5 => 31,
        6 => 100,
        7 | 20 => 101,
        _ => 12,
    }
}

#[derive(Default)]
struct Practice {
    last: Option<usize>,
    watched: std::collections::BTreeMap<usize, usize>,
    favorites: std::collections::BTreeSet<usize>,
    related_ready: bool,
}

impl Practice {
    fn progress(&self, season: usize) -> usize {
        self.watched
            .get(&season)
            .copied()
            .unwrap_or(if season == 1 { 142 } else { 0 })
    }

    fn folder(&self, i: usize) -> SourceEntry {
        let count = season_count(i);
        let watched = self.progress(i);
        let favorite = self.favorites.contains(&i);
        SourceEntryBuilder::folder(format!("season-{i}"), format!("听辨练习 · 第 {i} 季"))
            .subtitle(format!("第 {i} 组 · 虚拟 PCM"))
            .description(format!("第 {i} 季 · {count} 集 · 已试听 {watched}"))
            .badge(format!("{count} 集"))
            .action("favorite", if favorite { "取消收藏" } else { "收藏" }, None)
            .playable_folder(true)
            .watched_ratio(watched as f32 / count as f32)
            .build()
    }
}

fn refresh() -> HostCommand {
    HostCommand::RefreshSource {
        source_id: "audio".into(),
    }
}

fn series_page(
    practice: &Practice,
    request: Id,
    folder: &str,
    cursor: Option<&str>,
    query: Option<&str>,
    length: Option<&str>,
) -> Result<HostCommand, ErrorCode> {
    use iris_plugin_sdk::api::{SelectOption, v2::source::SourceFilter};
    let seasons = SERIES
        .into_iter()
        .flatten()
        .map(|i| practice.folder(i))
        .collect::<Vec<_>>();
    let offset = cursor.and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    let page = PageBuilder::new("audio", "听辨练习").folder_id(Some(folder.into()));
    if folder == "continue" {
        return Ok(page
            .push_paged(practice.last.map(|i| practice.folder(i)), 0, |n| {
                n.to_string()
            })?
            .into_command(request));
    }
    if folder == "series" {
        if query == Some("error") {
            return Ok(source_error(
                request,
                "离线失败示例",
                SourceErrorKind::Network,
                None,
            ));
        }
        let filter = SourceFilter {
            id: "length".into(),
            label: "长度".into(),
            selected: length.map(str::to_owned),
            required: false,
            options: [("all", "全部"), ("short", "短篇"), ("long", "长篇")]
                .into_iter()
                .map(|(value, label)| SelectOption {
                    value: value.into(),
                    label: label.into(),
                })
                .collect(),
        };
        let rows = seasons
            .into_iter()
            .enumerate()
            .filter(|(i, entry)| {
                matches_entry_query(&entry.name, query)
                    && match length {
                        Some("short") => season_count(i + 1) <= 100,
                        Some("long") => season_count(i + 1) > 100,
                        _ => true,
                    }
            })
            .map(|(_, entry)| entry);
        return Ok(page
            .filter(filter)
            .max_entries(8)
            .push_paged(rows.skip(offset), offset, |n| n.to_string())?
            .into_command(request));
    }
    let Some(i) = seasons
        .iter()
        .position(|season| season.id == folder)
        .map(|n| n + 1)
    else {
        return Ok(source_error(
            request,
            "未找到练习目录",
            SourceErrorKind::NotFound,
            None,
        ));
    };
    let rows = (1..=season_count(i))
        .filter(|n| i != 1 || *n != 57)
        .map(|n| {
            SourceEntryBuilder::media(
                format!("{folder}-{n}"),
                format!("第 {n} 集"),
                SourceEntryKind::Audio,
            )
            .watched_ratio(if n == practice.progress(i) { 0.5 } else { 0.0 })
            .build()
        });
    let group = SERIES.into_iter().find(|group| group.contains(&i)).unwrap();
    // Season 20 lets the tester release the late metadata with a favorite
    // action, after scrolling or jumping, without sleeping in the Wasm guest.
    let siblings = if i == 20 && !practice.related_ready {
        vec![]
    } else {
        seasons[group.start() - 1..*group.end()].to_vec()
    };
    Ok(page
        .revision(folder)
        .siblings(siblings)
        .max_entries(100)
        .push_paged(rows.skip(offset), offset, |n| n.to_string())?
        .into_command(request))
}

fn lesson_page(
    profile: ToneProfile,
    request_id: Id,
    cursor: Option<String>,
    query: Option<&str>,
) -> Result<HostCommand, ErrorCode> {
    let revision = format!("lessons-{}-{}", profile.freq_hz, profile.gain_pct);
    let offset = match cursor {
        None => 0,
        Some(cursor) if cursor == format!("{revision}:{}", TONE_PRESETS.len()) => {
            TONE_PRESETS.len()
        }
        Some(_) => {
            return Ok(source_error(
                request_id,
                "练习参数已更改，请刷新目录",
                SourceErrorKind::NotFound,
                None,
            ));
        }
    };
    let mut review = lesson(&TONE_PRESETS[0], profile);
    review.id = "review".into();
    review.name = "复习 · 测试音频（3 秒）".into();
    review.playback_id = Some("tone".into());
    review.actions.clear();
    let rows = TONE_PRESETS
        .iter()
        .map(|preset| lesson(preset, profile))
        .chain([review])
        .filter(|row| matches_entry_query(&row.name, query))
        .skip(offset);
    let page = PageBuilder::new("audio", "听辨练习")
        .revision(&revision)
        .max_entries(TONE_PRESETS.len())
        .push_paged(rows, offset, |n| format!("{revision}:{n}"))?;
    Ok(page.into_command(request_id))
}

fn lesson_text(profile: ToneProfile) -> [TimedTextSegment; 2] {
    [
        TimedTextSegment {
            segment_id: "sample".into(),
            start_ms: WireU64(0),
            end_ms: WireU64(1500),
            text: format!("测试音 · {} Hz", profile.freq_hz),
            translation: Some(format!("Test tone · {} Hz", profile.freq_hz)),
        },
        TimedTextSegment {
            segment_id: "level".into(),
            start_ms: WireU64(1500),
            end_ms: WireU64(3000),
            text: format!("增益 {}% · 单声道", profile.gain_pct),
            translation: Some(format!("{}% gain · mono", profile.gain_pct)),
        },
    ]
}

fn wav_header() -> [u8; 44] {
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&((SIZE - 8) as u32).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&1u16.to_le_bytes());
    header[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    header[28..32].copy_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&((SIZE - 44) as u32).to_le_bytes());
    header
}

pub fn read_profile(profile: ToneProfile, offset: usize, len: usize) -> Option<Vec<u8>> {
    if offset > SIZE || len == 0 || len > iris_plugin_sdk::api::v2::CHUNK_LIMIT {
        return None;
    }
    let end = SIZE.min(offset.saturating_add(len));
    let mut out = Vec::with_capacity(end - offset);
    if offset < 44 {
        let header = wav_header();
        out.extend_from_slice(&header[offset..end.min(44)]);
    }
    let half_period = (SAMPLE_RATE as usize / (2 * usize::from(profile.freq_hz.max(1)))).max(1);
    let period = half_period * 2;
    let amp = profile.amplitude();
    for i in offset.max(44)..end {
        let n = (i - 44) / 2;
        let value = if n % period < half_period { amp } else { -amp };
        out.push(value.to_le_bytes()[(i - 44) % 2]);
    }
    Some(out)
}

pub fn read(offset: usize, len: usize) -> Option<Vec<u8>> {
    read_profile(ToneProfile::default(), offset, len)
}

pub fn read_at(offset: u64, len: u32) -> Option<Vec<u8>> {
    let start = usize::try_from(offset).ok()?;
    read(start, len as usize)
}

struct ResolvedTone {
    profile: ToneProfile,
    episode: Option<(usize, usize)>,
}

struct WindowState {
    practice: Practice,
    profile: ToneProfile,
    active_entry: &'static str,
    show_thumbnails: bool,
    current_media: Option<(Id, Generation)>,
    resolving: Option<(Id, ResolvedTone)>,
    admitted: Option<ResolvedTone>,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            profile: ToneProfile::default(),
            practice: Practice::default(),
            active_entry: "tone",
            show_thumbnails: true,
            current_media: None,
            resolving: None,
            admitted: None,
        }
    }
}

impl WindowState {
    fn build_sidebar(&self) -> HostCommand {
        let params_sec = SectionBuilder::new("波形参数（连续滑块）")
            .stat("当前频率", format!("{} Hz", self.profile.freq_hz), true)
            .stat("输出增益", format!("{}%", self.profile.gain_pct), false)
            .slider(
                "freq_hz",
                "合成频率",
                f64::from(self.profile.freq_hz),
                f64::from(MIN_FREQ_HZ),
                f64::from(MAX_FREQ_HZ),
                10.0,
                Some("Hz".into()),
                "set_freq",
            )
            .slider(
                "gain_pct",
                "输出音量",
                f64::from(self.profile.gain_pct),
                f64::from(MIN_GAIN_PCT),
                f64::from(MAX_GAIN_PCT),
                5.0,
                Some("%".into()),
                "set_gain",
            )
            .toggle(
                "show_thumbs",
                "展示列表项可选缩略图占位",
                self.show_thumbnails,
                Some("toggle_thumbs".into()),
            )
            .button_group(vec![
                icon_button_spec("立即试听", "play_active", "play", true),
                icon_button_spec("全部入队", "queue_all", "plus", false),
                icon_button_spec("内联字幕", "attach_caption", "subtitles", false),
            ]);

        let mut presets_sec = SectionBuilder::new("预设音色（ListItem）");
        for preset in TONE_PRESETS {
            let thumbnail = self
                .show_thumbnails
                .then_some(preset.demo_thumbnail_url)
                .flatten()
                .map(|url| RemoteResource {
                    url: url.into(),
                    headers: Vec::new(),
                    origin_grant: None,
                });
            let active = self.active_entry == preset.entry_id && self.profile == preset.profile;
            presets_sec = presets_sec.list_item_with_thumbnail(
                preset.entry_id,
                preset.title,
                Some(format!(
                    "{} Hz · 增益 {}% · 3s PCM",
                    preset.profile.freq_hz, preset.profile.gain_pct
                )),
                Some(format!("{} Hz", preset.profile.freq_hz)),
                active,
                preset.action_id,
                thumbnail,
            );
        }

        SidebarBuilder::new("虚拟音频合成器")
            .section(params_sec)
            .section(presets_sec)
            .into_command()
    }
}

#[derive(Default)]
pub struct VirtualAudio {
    init: Init,
    windows: WindowMap<WindowState>,
    stream_profile: ToneProfile,
}

impl VirtualAudio {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::WindowClosed { window } => {
                self.windows.remove(window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.windows.clear();
                self.stream_profile = ToneProfile::default();
                Ok(Vec::new())
            }
            HostEvent::Init { .. } => {
                if let Some(init) = Init::from_event(&event) {
                    self.init = init;
                }
                Ok(Vec::new())
            }
            HostEvent::StreamInit { context_blob, .. } => {
                let bytes = host.take_blob(context_blob)?;
                self.stream_profile = ToneProfile::decode_context(&bytes);
                Ok(Vec::new())
            }
            HostEvent::StreamRead {
                request_id,
                resource_id,
                offset,
                len,
                ..
            } => {
                if find_preset_by_entry(&resource_id).is_none() {
                    host.fail_stream(request_id, ErrorCode::Denied)?;
                    return Ok(Vec::new());
                }
                let Ok(start) = usize::try_from(offset.0) else {
                    host.fail_stream(request_id, ErrorCode::RangeInvalid)?;
                    return Ok(Vec::new());
                };
                match read_profile(self.stream_profile, start, len as usize) {
                    Some(bytes) => {
                        let eof = start + bytes.len() == SIZE;
                        host.reply_stream(request_id, &bytes, eof)?;
                    }
                    None => host.fail_stream(request_id, ErrorCode::RangeInvalid)?,
                }
                Ok(Vec::new())
            }
            HostEvent::Window {
                window,
                generation,
                body,
            } => {
                let init = &self.init;
                self.windows
                    .route(
                        window,
                        generation,
                        |state, old, new| {
                            state.current_media = None;
                            // A quality change resolves against the existing media.
                            // Its receipt arrives in the newly admitted generation.
                            if old.context != new.context {
                                state.resolving = None;
                            }
                            if old.media != new.media || old.context != new.context {
                                state.admitted = None;
                            }
                        },
                        |state| handle_window(state, generation, *body, init, host),
                    )
                    .unwrap_or_else(|| Ok(Vec::new()))
            }
            _ => Ok(Vec::new()),
        }
    }
}

fn handle_window(
    state: &mut WindowState,
    window_gen: Generation,
    event: HostEvent<Value>,
    init: &Init,
    host: &mut impl Host,
) -> Result<Vec<HostCommand>, ErrorCode> {
    match event {
        HostEvent::WindowOpened { snapshot } => {
            if let Some(media) = snapshot.and_then(|s| s.media) {
                state.current_media = Some((media, window_gen));
            }
            Ok(vec![state.build_sidebar()])
        }
        // A receipt ties the resolve request to an admitted stream in this
        // window. Only its first loaded event supplies the lesson transcript.
        HostEvent::StreamStatus {
            request_id: Some(request),
            generation,
            ..
        } => {
            if generation.media == window_gen.media
                && state
                    .resolving
                    .as_ref()
                    .is_some_and(|(id, _)| *id == request)
            {
                state.admitted = state.resolving.take().map(|(_, profile)| profile);
            }
            Ok(Vec::new())
        }
        HostEvent::MediaOpened {
            generation,
            snapshot,
        } => {
            state.current_media = snapshot.media.map(|media| (media, generation));
            if generation.media == window_gen.media
                && generation.context == window_gen.context
                && generation.seek <= window_gen.seek
                && snapshot.media == Some(generation.media)
                && init.supports("0.1.3", Capability::MediaSource)
                && let Some(tone) = state.admitted.take()
            {
                let text = playback::set_timed_text(
                    host,
                    generation.media,
                    generation,
                    "lesson",
                    Id(1),
                    &lesson_text(tone.profile),
                )?;
                if let Some((season, episode)) = tone.episode {
                    state.practice.last = Some(season);
                    state.practice.watched.insert(season, episode);
                    return Ok(vec![text, refresh()]);
                }
                return Ok(vec![text]);
            }
            Ok(Vec::new())
        }
        HostEvent::StateChanged {
            generation,
            snapshot,
        } => {
            state.current_media = snapshot.media.map(|media| (media, generation));
            Ok(Vec::new())
        }
        HostEvent::Action {
            id,
            value,
            snapshot,
        } => {
            if let Some(media) = snapshot.and_then(|s| s.media) {
                state.current_media = Some((media, window_gen));
            }
            handle_sidebar_action(state, &id, value.as_deref(), init, host)
        }
        HostEvent::SourceEntryAction {
            source_id,
            entry_id,
            action_id,
            ..
        } => handle_entry_action(state, &source_id, &entry_id, &action_id),
        HostEvent::SourceBrowse {
            request_id,
            source_id,
            folder_id,
            page,
            query,
            filters,
        } => {
            if source_id == "audio"
                && let Some(folder) = &folder_id
            {
                return Ok(vec![series_page(
                    &state.practice,
                    request_id,
                    folder,
                    page.as_deref(),
                    query.as_deref(),
                    filters.get("length").map(String::as_str),
                )?]);
            }
            if source_id != "audio" {
                return Ok(vec![source_error(
                    request_id,
                    "未找到练习目录",
                    SourceErrorKind::NotFound,
                    None,
                )]);
            }
            Ok(vec![lesson_page(
                state.profile,
                request_id,
                page,
                query.as_deref(),
            )?])
        }
        HostEvent::SourceResolve {
            request_id,
            source_id,
            entry_id,
            variant,
            ..
        } => {
            let resource = season_id(&entry_id).map_or_else(
                || entry_id.clone(),
                |season| format!("{entry_id}-{}", state.practice.progress(season).max(1)),
            );
            if let Some(message) = resolve_error(&source_id, &resource, variant.as_deref()) {
                let kind = if variant.is_some() {
                    SourceErrorKind::Config
                } else {
                    SourceErrorKind::NotFound
                };
                return Ok(vec![source_error(request_id, message, kind, None)]);
            }
            let preset = find_preset_by_entry(&resource).expect("validated by resolve_error");
            let mut profile = if entry_id == "tone" {
                state.profile
            } else {
                preset.profile
            };
            let variant = variant.unwrap_or_else(|| "normal".into());
            if variant == "quiet" {
                profile.gain_pct = (profile.gain_pct / 2).max(MIN_GAIN_PCT);
            }
            let start = match entry_id.as_str() {
                "tone-a4" => PlaybackStart::Resume,
                "tone-low" => PlaybackStart::At { seconds: 1.0 },
                _ => PlaybackStart::Beginning,
            };
            let context = host.scoped_blob(&profile.encode_context())?.transfer();
            state.resolving = Some((
                request_id,
                ResolvedTone {
                    profile,
                    episode: episode_id(&resource),
                },
            ));
            Ok(vec![
                StreamBuilder::random_access(
                    resource,
                    Some(SIZE as u64),
                    StreamContext {
                        version: Id(1),
                        blob: context,
                        origin_grants: Vec::new(),
                        transports: Vec::new(),
                        expires_unix_ms: None,
                    },
                )
                .source_entry("audio", entry_id)
                .title(preset.title)
                .kind(SourceEntryKind::Audio)
                .details(lesson_details())
                .variants(variants(), Some(variant))
                .default_start(start)
                .into_command(request_id),
            ])
        }
        _ => Ok(Vec::new()),
    }
}

fn handle_entry_action(
    state: &mut WindowState,
    source_id: &str,
    entry_id: &str,
    action_id: &str,
) -> Result<Vec<HostCommand>, ErrorCode> {
    if source_id != "audio" {
        return Ok(Vec::new());
    }
    if action_id == "favorite"
        && let Some(i) = season_id(entry_id)
    {
        if !state.practice.favorites.insert(i) {
            state.practice.favorites.remove(&i);
        }
        if i == 20 {
            state.practice.related_ready = true;
        }
        return Ok(vec![refresh()]);
    }
    let Some(preset) = find_preset_by_entry(entry_id) else {
        return Ok(Vec::new());
    };
    match action_id {
        "play_now" => {
            state.active_entry = preset.entry_id;
            if preset.entry_id != "tone" {
                state.profile = preset.profile;
            }
            Ok(vec![
                state.build_sidebar(),
                playback::open_source_entry(
                    "audio",
                    preset.entry_id,
                    None,
                    Some(preset.title.into()),
                ),
            ])
        }
        "queue_next" => {
            let item = playlist_entry_for_preset(preset, state.profile);
            Ok(vec![playback::queue_add(vec![item], true)])
        }
        _ => Ok(Vec::new()),
    }
}

fn handle_sidebar_action(
    state: &mut WindowState,
    action_id: &str,
    value: Option<&str>,
    init: &Init,
    host: &mut impl Host,
) -> Result<Vec<HostCommand>, ErrorCode> {
    match action_id {
        "set_freq" => {
            let Some(parsed) = value.and_then(|v| v.trim().parse::<f64>().ok()) else {
                return Ok(Vec::new());
            };
            if !parsed.is_finite() {
                return Ok(Vec::new());
            }
            let freq_hz = parsed
                .round()
                .clamp(f64::from(MIN_FREQ_HZ), f64::from(MAX_FREQ_HZ))
                as u16;
            state.profile = ToneProfile::clamped(freq_hz, state.profile.gain_pct);
            state.active_entry = "tone";
            Ok(vec![
                state.build_sidebar(),
                HostCommand::RefreshSource {
                    source_id: "audio".into(),
                },
            ])
        }
        "set_gain" => {
            let Some(parsed) = value.and_then(|v| v.trim().parse::<f64>().ok()) else {
                return Ok(Vec::new());
            };
            if !parsed.is_finite() {
                return Ok(Vec::new());
            }
            let gain_pct = parsed
                .round()
                .clamp(f64::from(MIN_GAIN_PCT), f64::from(MAX_GAIN_PCT))
                as u8;
            state.profile = ToneProfile::clamped(state.profile.freq_hz, gain_pct);
            state.active_entry = "tone";
            Ok(vec![
                state.build_sidebar(),
                HostCommand::RefreshSource {
                    source_id: "audio".into(),
                },
            ])
        }
        "toggle_thumbs" => {
            state.show_thumbnails = match value.map(str::trim) {
                Some("true") => true,
                Some("false") => false,
                _ => !state.show_thumbnails,
            };
            Ok(vec![state.build_sidebar()])
        }
        "play_active" => {
            let title = find_preset_by_entry(state.active_entry).map(|p| p.title.to_string());
            Ok(vec![playback::open_source_entry(
                "audio",
                state.active_entry,
                None,
                title,
            )])
        }
        "queue_all" => {
            let items = TONE_PRESETS
                .iter()
                .map(|preset| playlist_entry_for_preset(preset, state.profile))
                .collect();
            Ok(vec![playback::queue_add(items, false)])
        }
        "attach_caption" if init.has_capability(Capability::MediaEnhance) => {
            let Some((media, generation)) = state.current_media else {
                return Ok(Vec::new());
            };
            let vtt = render_tone_vtt(state.profile);
            let cmd = playback::attach_subtitle_text(
                host,
                media,
                generation,
                format!("tone-vtt-{}", state.profile.freq_hz),
                format!("合成音说明 ({} Hz)", state.profile.freq_hz),
                Some("zh".into()),
                SubtitleFormat::WebVtt,
                &vtt,
            )?;
            Ok(vec![cmd])
        }
        other => {
            let Some(preset) = find_preset_by_action(other) else {
                return Ok(Vec::new());
            };
            state.profile = preset.profile;
            state.active_entry = preset.entry_id;
            Ok(vec![
                state.build_sidebar(),
                HostCommand::RefreshSource {
                    source_id: "audio".into(),
                },
            ])
        }
    }
}

iris_plugin_sdk::export_typed_plugin!(VirtualAudio, |app, event| {
    app.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests {
    use super::{
        SIZE, ToneProfile, VirtualAudio, matches_query, read, read_at, read_profile,
        render_tone_vtt, resolve_error,
    };
    use iris_plugin_sdk::{
        api::{
            Widget,
            v2::{
                Capability, ErrorCode, Generation, HostCommand, HostEvent, Id, Role, WireU64,
                enhance::{EnhancementResource, SubtitleFormat},
                source::PlaybackSnapshot,
                stream::StreamSource,
                task::Task,
            },
        },
        client::Host,
        testing::{MockHost, init_event, scoped_event as scoped},
    };
    use std::collections::{BTreeMap, BTreeSet};

    #[derive(Default)]
    struct StreamTestHost {
        inner: MockHost,
        replied: Vec<(Id, Vec<u8>, bool)>,
        failed: Vec<(Id, ErrorCode)>,
    }

    impl Host for StreamTestHost {
        fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
            self.inner.submit(task)
        }
        fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
            self.inner.blob(bytes)
        }
        fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
            self.inner.take_blob(id)
        }
        fn close(&mut self, id: Id) {
            self.inner.close(id);
        }
        fn reply_stream(
            &mut self,
            request: Id,
            bytes: &[u8],
            eof: bool,
        ) -> Result<usize, ErrorCode> {
            self.replied.push((request, bytes.to_vec(), eof));
            Ok(bytes.len())
        }
        fn fail_stream(&mut self, request: Id, error: ErrorCode) -> Result<(), ErrorCode> {
            self.failed.push((request, error));
            Ok(())
        }
    }

    fn manifest_grants() -> BTreeSet<Capability> {
        BTreeSet::from([
            Capability::MediaSource,
            Capability::ControlPlayback,
            Capability::MediaEnhance,
            Capability::ReadState,
            Capability::UiSidebar,
        ])
    }

    fn init_with_grants() -> HostEvent<iris_plugin_sdk::serde_json::Value> {
        let mut ev = init_event(Role::Control);
        if let HostEvent::Init { capabilities, .. } = &mut ev {
            *capabilities = manifest_grants();
        }
        ev
    }

    #[test]
    fn unaligned_and_eof_reads_match_whole_pcm_file() {
        let full = read(0, SIZE).unwrap();
        assert_eq!(full.len(), SIZE);
        assert_eq!(&full[..4], b"RIFF");
        assert_eq!(&full[8..16], b"WAVEfmt ");
        assert_eq!(&full[36..40], b"data");
        for offset in [0, 1, 40, 43, 44, 45, 1000, SIZE - 1, SIZE] {
            assert_eq!(
                read(offset, 10).unwrap(),
                full[offset..full.len().min(offset + 10)]
            );
        }
        assert!(read(0, 0).is_none());
        assert!(read(SIZE + 1, 1).is_none());
        assert!(read(0, iris_plugin_sdk::api::v2::CHUNK_LIMIT + 1).is_none());
        assert_eq!(read_at(0, 4).as_deref(), Some(&b"RIFF"[..]));
        assert!(read_at(u64::from(u32::MAX) + 1, 16).is_none());
        assert!(read_at(u64::MAX, 16).is_none());

        // Custom tone profile preserves WAV framing and alters waveform amplitude/period.
        let custom = ToneProfile::clamped(880, 90);
        let custom_wav = read_profile(custom, 0, SIZE).unwrap();
        assert_eq!(custom_wav.len(), SIZE);
        assert_eq!(&custom_wav[..44], &full[..44]);
        assert_ne!(&custom_wav[44..84], &full[44..84]);
        assert!(render_tone_vtt(custom).starts_with("WEBVTT"));
    }

    #[test]
    fn query_matching_and_resolve_validation_cover_presets_and_errors() {
        assert!(matches_query(None));
        assert!(matches_query(Some("  ")));
        assert!(matches_query(Some("测试音频")));
        assert!(matches_query(Some("3 秒")));
        assert!(!matches_query(Some("不存在")));

        assert_eq!(resolve_error("audio", "tone", None), None);
        assert_eq!(resolve_error("audio", "tone-a4", None), None);
        assert_eq!(resolve_error("audio", "tone-low", None), None);
        assert!(resolve_error("audio", "unknown", None).is_some());
        assert!(resolve_error("other", "tone", None).is_some());
        assert!(resolve_error("audio", "tone", Some("1080p")).is_some());
    }

    #[test]
    fn lesson_cursor_is_snapshot_scoped_and_review_reuses_the_first_media() {
        let profile = ToneProfile::default();
        let HostCommand::ProvideSourcePage { page: first, .. } =
            super::lesson_page(profile, Id(1), None, None).unwrap()
        else {
            unreachable!()
        };
        let cursor = first.next_page.clone().unwrap();
        let HostCommand::ProvideSourcePage { page: last, .. } =
            super::lesson_page(profile, Id(2), Some(cursor.clone()), None).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(last.revision, first.revision);
        assert!(last.next_page.is_none());
        assert_eq!(last.entries.len(), 1);
        assert_eq!(last.entries[0].playback_id(), first.entries[0].id);
        assert_ne!(last.entries[0].id, first.entries[0].id);
        assert!(matches!(
            super::lesson_page(ToneProfile::clamped(660, 30), Id(3), Some(cursor), None).unwrap(),
            HostCommand::SourceError { .. }
        ));
        let HostCommand::ProvideSourcePage { page: filtered, .. } =
            super::lesson_page(profile, Id(4), None, Some("复习")).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(filtered.entries, last.entries);
    }

    #[test]
    fn lesson_text_requires_the_matching_admission_and_only_attaches_once() {
        use iris_plugin_sdk::api::v2::source::PlaybackStart;
        let mut guest = VirtualAudio::default();
        let mut host = MockHost::default();
        guest.event(init_with_grants(), &mut host).unwrap();
        let generation = Generation {
            media: Id(42),
            ..Default::default()
        };
        let mut send = |body| guest.event(scoped(1, generation, body), &mut host).unwrap();
        let opened = || HostEvent::MediaOpened {
            generation,
            snapshot: PlaybackSnapshot {
                media: Some(generation.media),
                ..Default::default()
            },
        };
        let status = |id| HostEvent::StreamStatus {
            request_id: Some(Id(id)),
            session: Id(100),
            generation,
            manifest_revision: Id(1),
            context_version: Id(1),
        };
        for (id, entry, start) in [
            (1, "tone", PlaybackStart::Beginning),
            (2, "tone-a4", PlaybackStart::Resume),
            (3, "tone-low", PlaybackStart::At { seconds: 1. }),
        ] {
            let commands = send(HostEvent::SourceResolve {
                request_id: Id(id),
                source_id: "audio".into(),
                folder_id: None,
                entry_id: entry.into(),
                variant: Some("quiet".into()),
            });
            let [HostCommand::ResolveStream { media, .. }] = commands.as_slice() else {
                unreachable!()
            };
            assert_eq!(media.default_start, Some(start));
            assert_eq!(media.stream.active_variant.as_deref(), Some("quiet"));
            assert_eq!(media.stream.variants.len(), 2);
        }
        assert!(send(status(2)).is_empty());
        assert!(send(opened()).is_empty());
        assert!(send(status(3)).is_empty());
        let commands = send(opened());
        assert!(send(opened()).is_empty());
        let [
            HostCommand::SetTimedText {
                media,
                revision,
                segments,
                ..
            },
        ] = commands.as_slice()
        else {
            unreachable!()
        };
        assert_eq!(*media, generation.media);
        assert_eq!(*revision, Id(1));
        let rows: Vec<super::TimedTextSegment> =
            iris_plugin_sdk::serde_json::from_slice(&host.blobs[segments]).unwrap();
        assert_eq!(rows, super::lesson_text(ToneProfile::clamped(220, 35)));
    }

    #[test]
    fn variant_receipt_attaches_text_to_the_new_media_only() {
        let mut guest = VirtualAudio::default();
        let mut host = MockHost::default();
        guest.event(init_with_grants(), &mut host).unwrap();
        let old = Generation {
            media: Id(42),
            ..Default::default()
        };
        let next = Generation {
            media: Id(43),
            ..Default::default()
        };
        let resolve = HostEvent::SourceResolve {
            request_id: Id(7),
            source_id: "audio".into(),
            folder_id: None,
            entry_id: "tone".into(),
            variant: Some("quiet".into()),
        };
        guest.event(scoped(1, old, resolve), &mut host).unwrap();
        let mut send = |body| guest.event(scoped(1, next, body), &mut host).unwrap();
        let status = |generation| HostEvent::StreamStatus {
            request_id: Some(Id(7)),
            session: Id(100),
            generation,
            manifest_revision: Id(1),
            context_version: Id(1),
        };
        let opened = || HostEvent::MediaOpened {
            generation: next,
            snapshot: PlaybackSnapshot {
                media: Some(next.media),
                ..Default::default()
            },
        };
        send(status(old));
        assert!(send(opened()).is_empty());
        send(status(next));
        assert!(
            matches!(send(opened()).as_slice(), [HostCommand::SetTimedText { media, .. }] if *media == next.media)
        );
        assert!(send(opened()).is_empty());
    }

    #[test]
    fn sidebar_sliders_source_actions_queue_inline_blob_subtitle_and_stream_context_work() {
        let manifest: iris_plugin_sdk::api::v2::Manifest =
            iris_plugin_sdk::serde_json::from_str(include_str!("../plugin.json")).unwrap();
        manifest.validate().unwrap();
        assert_eq!(manifest.api_version.as_deref(), Some("0.0.9"));
        assert!(
            manifest
                .check_api_compatibility(iris_plugin_sdk::api::PLUGIN_API_VERSION)
                .is_compatible()
        );

        let mut plugin = VirtualAudio::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();
        let grants = manifest_grants();

        assert!(
            plugin
                .event(init_with_grants(), &mut host)
                .unwrap()
                .is_empty()
        );

        let opened = plugin
            .event(
                scoped(1, gen0, HostEvent::WindowOpened { snapshot: None }),
                &mut host,
            )
            .unwrap();
        assert!(opened.iter().all(|c| c.authorized(&grants)));
        let panel = match opened.as_slice() {
            [HostCommand::SetSidebar { panel: Some(panel) }] => panel,
            other => panic!("expected SetSidebar on WindowOpened, got {other:?}"),
        };
        assert_eq!(panel.sections.len(), 2);
        assert!(panel.sections[0].widgets.iter().any(|w| matches!(
            w,
            Widget::Slider { id, value, min, max, step, .. }
                if id == "freq_hz" && *value == 400.0 && *min == 110.0 && *max == 1760.0 && *step == 10.0
        )));
        // Section 2 mixes `Some(RemoteResource)` and `None` optional thumbnails.
        let thumb_flags: Vec<bool> = panel.sections[1]
            .widgets
            .iter()
            .filter_map(|w| match w {
                Widget::ListItem { thumbnail, .. } => Some(thumbnail.is_some()),
                _ => None,
            })
            .collect();
        assert_eq!(thumb_flags, vec![true, true, false]);

        // Continuous slider updates frequency and triggers RefreshSource.
        let slid = plugin
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "set_freq".into(),
                        value: Some("660".into()),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(slid.iter().all(|c| c.authorized(&grants)));
        assert!(slid.iter().any(|c| matches!(
            c,
            HostCommand::RefreshSource { source_id } if source_id == "audio"
        )));

        // Toggle off demo thumbnails so all ListItems emit `thumbnail: None`.
        let toggled = plugin
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "toggle_thumbs".into(),
                        value: Some("false".into()),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        let panel = match toggled.as_slice() {
            [HostCommand::SetSidebar { panel: Some(panel) }] => panel,
            other => panic!("expected SetSidebar on toggle_thumbs, got {other:?}"),
        };
        assert!(panel.sections[1].widgets.iter().all(|w| !matches!(
            w,
            Widget::ListItem {
                thumbnail: Some(_),
                ..
            }
        )));

        // The first source page contains the three presets with their actions.
        let browsed = plugin
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::SourceBrowse {
                        request_id: Id(10),
                        source_id: "audio".into(),
                        folder_id: None,
                        page: None,
                        query: None,
                        filters: BTreeMap::new(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        match browsed.as_slice() {
            [HostCommand::ProvideSourcePage { page, .. }] => {
                assert_eq!(page.entries.len(), 3);
                assert!(
                    page.entries[0]
                        .subtitle
                        .as_deref()
                        .is_some_and(|s| s.contains("660 Hz"))
                );
                assert_eq!(page.entries[0].badge.as_deref(), Some("PCM 660Hz"));
                assert_eq!(page.entries[1].badge.as_deref(), Some("A4 440Hz"));
                assert_eq!(page.entries[0].actions.len(), 2);
                assert_eq!(page.entries[0].actions[0].id, "play_now");
                assert_eq!(page.entries[0].actions[1].id, "queue_next");
            }
            other => panic!("expected ProvideSourcePage, got {other:?}"),
        }

        // SourceEntryAction("play_now") emits OpenSourceEntry scoped to `audio`.
        let open_cmds = plugin
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::SourceEntryAction {
                        source_id: "audio".into(),
                        folder_id: None,
                        entry_id: "tone-a4".into(),
                        action_id: "play_now".into(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(open_cmds.iter().all(|c| c.authorized(&grants)));
        assert!(open_cmds.iter().any(|c| matches!(
            c,
            HostCommand::OpenSourceEntry { source_id, entry_id, .. }
                if source_id == "audio" && entry_id == "tone-a4"
        )));

        // SourceEntryAction("queue_next") emits QueueAdd(play_next: true); sidebar `queue_all` enqueues all 3.
        let queue_next = plugin
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::SourceEntryAction {
                        source_id: "audio".into(),
                        folder_id: None,
                        entry_id: "tone-low".into(),
                        action_id: "queue_next".into(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(queue_next.iter().all(|c| c.authorized(&grants)));
        assert!(queue_next.iter().any(|c| matches!(
            c,
            HostCommand::QueueAdd { items, play_next: true }
                if items.len() == 1 && items[0].entry_id == "tone-low"
        )));

        let queue_all = plugin
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "queue_all".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(queue_all.iter().all(|c| c.authorized(&grants)));
        assert!(queue_all.iter().any(|c| matches!(
            c,
            HostCommand::QueueAdd { items, play_next: false } if items.len() == 3
        )));

        // MediaOpened + attach_caption emits AttachSubtitle with inline EnhancementResource::Blob.
        let gen1 = Generation {
            media: Id(5),
            ..gen0
        };
        plugin
            .event(
                scoped(
                    1,
                    gen1,
                    HostEvent::MediaOpened {
                        generation: gen1,
                        snapshot: PlaybackSnapshot {
                            media: Some(Id(5)),
                            ..Default::default()
                        },
                    },
                ),
                &mut host,
            )
            .unwrap();
        let sub_cmds = plugin
            .event(
                scoped(
                    1,
                    gen1,
                    HostEvent::Action {
                        id: "attach_caption".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(sub_cmds.iter().all(|c| c.authorized(&grants)));
        match sub_cmds.as_slice() {
            [
                HostCommand::AttachSubtitle {
                    media,
                    generation,
                    format,
                    resource: EnhancementResource::Blob { blob },
                    ..
                },
            ] => {
                assert_eq!(*media, Id(5));
                assert_eq!(*generation, gen1);
                assert_eq!(*format, SubtitleFormat::WebVtt);
                let vtt_bytes = host.blobs.get(blob).expect("inline WebVTT blob");
                let vtt_text = std::str::from_utf8(vtt_bytes).unwrap();
                assert!(vtt_text.starts_with("WEBVTT"));
                assert!(vtt_text.contains("440 Hz"));
            }
            other => panic!("expected AttachSubtitle with Blob resource, got {other:?}"),
        }

        // SourceResolve transfers the active ToneProfile via ScopedBlob into StreamContext.
        let resolved = plugin
            .event(
                scoped(
                    1,
                    gen1,
                    HostEvent::SourceResolve {
                        request_id: Id(11),
                        source_id: "audio".into(),
                        folder_id: None,
                        entry_id: "tone".into(),
                        variant: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        let context_blob = match resolved.as_slice() {
            [HostCommand::ResolveStream { media, .. }] => match &media.stream.source {
                StreamSource::RandomAccess {
                    resource_id,
                    size,
                    context,
                } => {
                    assert_eq!(resource_id, "tone");
                    assert_eq!(*size, Some(WireU64(SIZE as u64)));
                    context.blob
                }
                other => panic!("expected RandomAccess stream, got {other:?}"),
            },
            other => panic!("expected ResolveStream, got {other:?}"),
        };
        let blob_bytes = host
            .blobs
            .get(&context_blob)
            .expect("transferred context blob");
        assert_eq!(
            ToneProfile::decode_context(blob_bytes),
            ToneProfile::clamped(440, 60)
        );

        // Isolated StreamStore instance consumes context_blob on StreamInit and replies on StreamRead.
        let mut stream_plugin = VirtualAudio::default();
        let mut stream_host = StreamTestHost::default();
        stream_plugin
            .event(init_event(Role::Stream), &mut stream_host)
            .unwrap();
        stream_host.inner.insert_blob(Id(99), blob_bytes.clone());
        stream_plugin
            .event(
                HostEvent::StreamInit {
                    session: Id(1),
                    generation: gen1,
                    context_blob: Id(99),
                },
                &mut stream_host,
            )
            .unwrap();
        stream_plugin
            .event(
                HostEvent::StreamRead {
                    request_id: Id(20),
                    generation: gen1,
                    resource_id: "tone".into(),
                    offset: WireU64(0),
                    len: SIZE as u32,
                },
                &mut stream_host,
            )
            .unwrap();
        assert_eq!(stream_host.replied.len(), 1);
        assert_eq!(stream_host.replied[0].0, Id(20));
        assert_eq!(stream_host.replied[0].1.len(), SIZE);
        assert!(stream_host.replied[0].2, "expected EOF on full read");
    }
}

#[cfg(test)]
mod series_tests {
    use super::*;
    fn page(state: &WindowState, folder: &str) -> iris_plugin_sdk::api::v2::source::SourcePage {
        let HostCommand::ProvideSourcePage { page, .. } =
            series_page(&state.practice, Id(1), folder, None, None, None).unwrap()
        else {
            panic!("missing page")
        };
        *page
    }

    #[test]
    fn related_seasons_arrive_after_the_first_page_without_changing_episodes() {
        let mut state = WindowState::default();
        assert!(page(&state, "continue").entries.is_empty());
        for (id, count) in [(1, 16), (17, 1), (18, 2), (21, 3)] {
            assert_eq!(page(&state, &format!("season-{id}")).siblings.len(), count);
        }
        let first = page(&state, "season-20");
        assert!(first.siblings.is_empty());
        assert_eq!(first.entries.len(), 100);
        assert!(matches!(
            handle_entry_action(&mut state, "audio", "season-20", "favorite")
                .unwrap()
                .as_slice(),
            [HostCommand::RefreshSource { .. }]
        ));
        let updated = page(&state, "season-20");
        assert_eq!(first.entries, updated.entries);
        assert_eq!(first.next_page, updated.next_page);
        assert_eq!(updated.siblings.len(), 3);
        assert_eq!(updated.siblings[0].actions[0].label, "取消收藏");
        assert_eq!(updated.siblings[1].actions[0].label, "收藏");
        assert!(
            handle_entry_action(&mut state, "audio", "season-23", "favorite")
                .unwrap()
                .is_empty()
        );
        state.practice.last = Some(20);
        state.practice.watched.insert(20, 101);
        assert_eq!(
            page(&state, "continue").entries,
            vec![state.practice.folder(20)]
        );
        assert_eq!(state.practice.progress(21), 0);
    }

    #[test]
    fn season_pages_preserve_episode_numbers_and_distinct_playback_targets() {
        for season in 1..=16 {
            let folder = format!("season-{season}");
            let mut cursor = None;
            let mut numbers = Vec::new();
            loop {
                let HostCommand::ProvideSourcePage { page, .. } = series_page(
                    &Practice::default(),
                    Id(1),
                    &folder,
                    cursor.as_deref(),
                    None,
                    None,
                )
                .unwrap() else {
                    panic!()
                };
                assert_eq!(page.siblings.len(), 16);
                assert_eq!(page.revision.as_deref(), Some(folder.as_str()));
                assert_eq!(page.folder_id.as_deref(), Some(folder.as_str()));
                for entry in &page.entries {
                    let n = entry
                        .id
                        .strip_prefix(&format!("{folder}-"))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    assert_eq!(entry.playback_id(), entry.id);
                    assert!(resolve_error("audio", entry.playback_id(), None).is_none());
                    numbers.push(n);
                }
                cursor = page.next_page;
                if cursor.is_none() {
                    break;
                }
                assert!(numbers.len() < 1000);
            }
            assert_eq!(
                numbers,
                (1..=season_count(season))
                    .filter(|n| season != 1 || *n != 57)
                    .collect::<Vec<_>>()
            );
        }
        assert!(resolve_error("audio", "season-1-57", None).is_some());
        assert!(resolve_error("audio", "season-2-1001", None).is_some());
        let HostCommand::ProvideSourcePage { page, .. } = series_page(
            &Practice::default(),
            Id(1),
            "series",
            None,
            Some("missing"),
            None,
        )
        .unwrap() else {
            panic!()
        };
        assert!(page.entries.is_empty());
    }
}
