//! `devtools`-only deterministic mock scenario & state-injection inspector panel.
//!
//! Security & release-build guarantees:
//! - Strictly gated behind `#[cfg(feature = "devtools")]` (NEVER compiled into default
//!   or release builds).
//! - Strictly ephemeral in-memory window state: NEVER written to `settings.conf`,
//!   `presets.json`, or `locations.json`.
//! - NEVER bypasses plugin sandboxing, host consent dialogs, capability grants, or
//!   `is_bidi_control` string validation.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{LayoutDirection, is_reserved_scoped_font_family, validate_single_line};
use iris_app::debug_json_string;
use iris_core::locale::UiLocale;

use super::WindowShell;
use super::kit::{badge_pill, hstack, section_label, surface_card, vstack};
use super::views::model_listener;
use crate::theme::{BUILTIN_THEMES, ThemeFonts, ThemeTokens};

/// Built-in deterministic mock scenarios for plugin workbench authors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum MockScenarioPreset {
    #[default]
    Off,
    PlayingVideo,
    PausedAudio,
    LiveBuffering,
    RtlLongText,
    CompactLight,
}

impl MockScenarioPreset {
    pub(in crate::ui) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::PlayingVideo => "playing",
            Self::PausedAudio => "paused",
            Self::LiveBuffering => "live",
            Self::RtlLongText => "rtl",
            Self::CompactLight => "compact",
        }
    }

    pub(in crate::ui) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "reset" => Some(Self::Off),
            "playing" | "playing_video" | "video" => Some(Self::PlayingVideo),
            "paused" | "paused_audio" | "audio" => Some(Self::PausedAudio),
            "live" | "buffering" | "live_buffering" => Some(Self::LiveBuffering),
            "rtl" | "rtl_long" | "rtl_long_text" | "arabic" => Some(Self::RtlLongText),
            "compact" | "compact_light" | "light" => Some(Self::CompactLight),
            _ => None,
        }
    }

    const fn label(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Off => loc.pick("关闭", "Off"),
            Self::PlayingVideo => loc.pick("播放中", "Playing"),
            Self::PausedAudio => loc.pick("暂停音频", "Paused"),
            Self::LiveBuffering => loc.pick("直播缓冲", "Live/Buf"),
            Self::RtlLongText => loc.pick("RTL长文本", "RTL Long"),
            Self::CompactLight => loc.pick("紧凑浅色", "Compact"),
        }
    }
}

/// Deterministic mock playback snapshot injected solely into declarative workbench preview
/// rendering (never mutating real libmpv playback or plugin security boundaries).
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct MockPlaybackOverride {
    pub(in crate::ui) loaded: bool,
    pub(in crate::ui) title: String,
    pub(in crate::ui) subtitle_line: String,
    pub(in crate::ui) time_pos: f64,
    pub(in crate::ui) duration: f64,
    pub(in crate::ui) paused: bool,
    pub(in crate::ui) buffering: bool,
    pub(in crate::ui) is_live: bool,
    pub(in crate::ui) muted: bool,
    pub(in crate::ui) volume: f64,
    pub(in crate::ui) speed: f64,
}

impl MockPlaybackOverride {
    pub(in crate::ui) fn ratio(&self) -> f64 {
        if !self.loaded || self.is_live || !self.duration.is_finite() || self.duration <= 0.0 {
            return 0.0;
        }
        (self.time_pos / self.duration).clamp(0.0, 1.0)
    }

    pub(in crate::ui) fn clamped_pos(&self) -> f64 {
        if !self.loaded || !self.time_pos.is_finite() {
            return 0.0;
        }
        if self.duration.is_finite() && self.duration > 0.0 {
            self.time_pos.clamp(0.0, self.duration)
        } else {
            self.time_pos.max(0.0)
        }
    }
}

/// Ephemeral per-window devtools mock scenario & state-injection state.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::ui) struct MockScenarioState {
    pub(in crate::ui) panel_open: bool,
    pub(in crate::ui) active_preset: MockScenarioPreset,
    pub(in crate::ui) playback: Option<MockPlaybackOverride>,
    pub(in crate::ui) locale_override: Option<String>,
    pub(in crate::ui) direction_override: Option<LayoutDirection>,
    pub(in crate::ui) theme_override: Option<String>,
    pub(in crate::ui) viewport_size_override: Option<[f32; 2]>,
}

impl MockScenarioState {
    pub(in crate::ui) fn is_active(&self) -> bool {
        self.playback.is_some()
            || self.locale_override.is_some()
            || self.direction_override.is_some()
            || self.theme_override.is_some()
            || self.viewport_size_override.is_some()
    }

    pub(in crate::ui) fn reset_overrides(&mut self) {
        self.active_preset = MockScenarioPreset::Off;
        self.playback = None;
        self.locale_override = None;
        self.direction_override = None;
        self.theme_override = None;
        self.viewport_size_override = None;
    }

    pub(in crate::ui) fn apply_preset(&mut self, preset: MockScenarioPreset) {
        self.reset_overrides();
        self.active_preset = preset;
        match preset {
            MockScenarioPreset::Off => {}
            MockScenarioPreset::PlayingVideo => {
                self.playback = Some(MockPlaybackOverride {
                    loaded: true,
                    title: "Demo Feature Film · 2160p HDR10".into(),
                    subtitle_line: "The horizon opens over the canyon at dawn.".into(),
                    time_pos: 2535.0,
                    duration: 6480.0,
                    paused: false,
                    buffering: false,
                    is_live: false,
                    muted: false,
                    volume: 85.0,
                    speed: 1.0,
                });
            }
            MockScenarioPreset::PausedAudio => {
                self.playback = Some(MockPlaybackOverride {
                    loaded: true,
                    title: "Nocturne in E-flat Major (Op. 9 No. 2) · FLAC 24-bit".into(),
                    subtitle_line: String::new(),
                    time_pos: 83.0,
                    duration: 252.0,
                    paused: true,
                    buffering: false,
                    is_live: false,
                    muted: false,
                    volume: 70.0,
                    speed: 1.0,
                });
            }
            MockScenarioPreset::LiveBuffering => {
                self.playback = Some(MockPlaybackOverride {
                    loaded: true,
                    title: "Live Broadcast · Studio Feed A".into(),
                    subtitle_line: "[Buffering live captions...]".into(),
                    time_pos: 0.0,
                    duration: 0.0,
                    paused: false,
                    buffering: true,
                    is_live: true,
                    muted: false,
                    volume: 100.0,
                    speed: 1.0,
                });
            }
            MockScenarioPreset::RtlLongText => {
                self.locale_override = Some("ar".into());
                self.direction_override = Some(LayoutDirection::Rtl);
                self.playback = Some(MockPlaybackOverride {
                    loaded: true,
                    title: "تشغيل الفيديو بدقة عالية مع دعم كامل للتخطيط من اليمين إلى اليسار والعناوين المترجمة الطويلة".into(),
                    subtitle_line: "الترجمة المباشرة باللغة العربية لاختبار التفاف النصوص والاتجاه من اليمين إلى اليسار".into(),
                    time_pos: 185.0,
                    duration: 600.0,
                    paused: false,
                    buffering: false,
                    is_live: false,
                    muted: false,
                    volume: 80.0,
                    speed: 1.0,
                });
            }
            MockScenarioPreset::CompactLight => {
                self.theme_override = Some("daylight".into());
                self.viewport_size_override = Some([480.0, 620.0]);
                self.playback = Some(MockPlaybackOverride {
                    loaded: true,
                    title: "Compact Breakpoint Preview (< 560px)".into(),
                    subtitle_line: "Responsive Flow column layout active.".into(),
                    time_pos: 32.0,
                    duration: 120.0,
                    paused: false,
                    buffering: false,
                    is_live: false,
                    muted: false,
                    volume: 90.0,
                    speed: 1.25,
                });
            }
        }
    }

    /// Applies one deterministic `set <key> <value>` mutation, strictly preserving
    /// `validate_single_line` / `is_bidi_control` rejection on all injected strings.
    pub(in crate::ui) fn apply_set(
        &mut self,
        key: &str,
        raw_value: &str,
    ) -> Result<(), &'static str> {
        let value = raw_value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "direction" | "dir" => match value.to_ascii_lowercase().as_str() {
                "auto" | "none" | "off" => {
                    self.direction_override = None;
                    Ok(())
                }
                "ltr" => {
                    self.direction_override = Some(LayoutDirection::Ltr);
                    Ok(())
                }
                "rtl" => {
                    self.direction_override = Some(LayoutDirection::Rtl);
                    Ok(())
                }
                _ => Err("direction must be auto, ltr, or rtl"),
            },
            "locale" => {
                if matches!(
                    value.to_ascii_lowercase().as_str(),
                    "auto" | "none" | "off" | ""
                ) {
                    self.locale_override = None;
                    return Ok(());
                }
                if !iris_api::i18n::is_valid_locale_tag(value) {
                    return Err("invalid BCP-47 locale tag");
                }
                self.locale_override = Some(value.to_owned());
                Ok(())
            }
            "theme" => {
                if matches!(
                    value.to_ascii_lowercase().as_str(),
                    "auto" | "none" | "off" | ""
                ) {
                    self.theme_override = None;
                    return Ok(());
                }
                let matched = BUILTIN_THEMES
                    .iter()
                    .find(|t| t.id.eq_ignore_ascii_case(value))
                    .map(|t| t.id.to_owned())
                    .ok_or("theme must be auto or a built-in theme id")?;
                self.theme_override = Some(matched);
                Ok(())
            }
            "viewport" => {
                if matches!(
                    value.to_ascii_lowercase().as_str(),
                    "auto" | "none" | "off" | ""
                ) {
                    self.viewport_size_override = None;
                    return Ok(());
                }
                let (w_str, h_str) = value
                    .split_once('x')
                    .or_else(|| value.split_once('X'))
                    .ok_or("viewport must be WxH (e.g. 480x620) or auto")?;
                let w: f32 = w_str.parse().map_err(|_| "invalid viewport width")?;
                let h: f32 = h_str.parse().map_err(|_| "invalid viewport height")?;
                if !w.is_finite()
                    || !h.is_finite()
                    || w < 240.0
                    || h < 180.0
                    || w > 3840.0
                    || h > 2160.0
                {
                    return Err("viewport bounds must be within 240x180..=3840x2160");
                }
                self.viewport_size_override = Some([w, h]);
                Ok(())
            }
            "title" => {
                validate_single_line(value, 256)
                    .map_err(|_| "title rejected by single-line/bidi validator")?;
                let pb = self.ensure_playback();
                pb.title = value.to_owned();
                Ok(())
            }
            "subtitle" => {
                if !value.is_empty() {
                    validate_single_line(value, 512)
                        .map_err(|_| "subtitle rejected by single-line/bidi validator")?;
                }
                let pb = self.ensure_playback();
                pb.subtitle_line = value.to_owned();
                Ok(())
            }
            "position" | "time" => {
                let secs: f64 = value
                    .parse()
                    .map_err(|_| "position must be finite seconds")?;
                if !secs.is_finite() || secs < 0.0 || secs > 86_400.0 {
                    return Err("position out of range");
                }
                let pb = self.ensure_playback();
                pb.time_pos = secs;
                Ok(())
            }
            "duration" => {
                let secs: f64 = value
                    .parse()
                    .map_err(|_| "duration must be finite seconds")?;
                if !secs.is_finite() || secs < 0.0 || secs > 86_400.0 {
                    return Err("duration out of range");
                }
                let pb = self.ensure_playback();
                pb.duration = secs;
                pb.is_live = secs == 0.0;
                Ok(())
            }
            "paused" => {
                let b = parse_bool(value).ok_or("paused must be true or false")?;
                self.ensure_playback().paused = b;
                Ok(())
            }
            "buffering" => {
                let b = parse_bool(value).ok_or("buffering must be true or false")?;
                self.ensure_playback().buffering = b;
                Ok(())
            }
            "live" => {
                let b = parse_bool(value).ok_or("live must be true or false")?;
                self.ensure_playback().is_live = b;
                Ok(())
            }
            "volume" => {
                let vol: f64 = value.parse().map_err(|_| "volume must be a number")?;
                if !vol.is_finite() || !(0.0..=150.0).contains(&vol) {
                    return Err("volume must be 0..=150");
                }
                self.ensure_playback().volume = vol;
                Ok(())
            }
            _ => Err("unknown mock-panel field"),
        }
    }

    fn ensure_playback(&mut self) -> &mut MockPlaybackOverride {
        self.playback.get_or_insert_with(|| MockPlaybackOverride {
            loaded: true,
            title: "Mock Media".into(),
            subtitle_line: String::new(),
            time_pos: 30.0,
            duration: 180.0,
            paused: false,
            buffering: false,
            is_live: false,
            muted: false,
            volume: 80.0,
            speed: 1.0,
        })
    }

    pub(in crate::ui) fn to_json(&self, diag: &WorkbenchDiagSummary) -> String {
        let opt_str = |o: Option<&str>| o.map_or_else(|| "null".to_owned(), debug_json_string);
        let dir = self.direction_override.map(|d| d.as_str());
        let vp = self
            .viewport_size_override
            .map_or_else(|| "null".to_owned(), |[w, h]| format!("[{w},{h}]"));
        let pb = match &self.playback {
            Some(p) => format!(
                r#"{{"loaded":{},"title":{},"subtitle_line":{},"time_pos":{},"duration":{},"paused":{},"buffering":{},"is_live":{},"muted":{},"volume":{},"speed":{}}}"#,
                p.loaded,
                debug_json_string(&p.title),
                debug_json_string(&p.subtitle_line),
                p.time_pos,
                p.duration,
                p.paused,
                p.buffering,
                p.is_live,
                p.muted,
                p.volume,
                p.speed,
            ),
            None => "null".to_owned(),
        };
        format!(
            concat!(
                r#"{{"panel_open":{},"active":{},"preset":"{}","direction_override":{},"#,
                r#""locale_override":{},"theme_override":{},"viewport_override":{},"playback":{},"#,
                r#""diagnostics":{{"active_workbench":{},"effective_direction":"{}","effective_locale":{},"#,
                r#""ui_font":{},"ui_font_scoped":{},"mono_font":{},"mono_font_scoped":{},"#,
                r#""window_size":[{},{}],"has_consent_modal":{}}}}}"#
            ),
            self.panel_open,
            self.is_active(),
            self.active_preset.as_str(),
            opt_str(dir),
            opt_str(self.locale_override.as_deref()),
            opt_str(self.theme_override.as_deref()),
            vp,
            pb,
            opt_str(diag.active_workbench.as_deref()),
            diag.effective_direction.as_str(),
            debug_json_string(&diag.effective_locale),
            debug_json_string(&diag.ui_font),
            diag.ui_font_scoped,
            debug_json_string(&diag.mono_font),
            diag.mono_font_scoped,
            diag.window_size[0],
            diag.window_size[1],
            diag.has_consent_modal,
        )
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Read-only live diagnostic summary shown inside the devtools inspector panel and
/// emitted by `IRIS_CONTROL` `mock-panel state`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct WorkbenchDiagSummary {
    pub(in crate::ui) active_workbench: Option<String>,
    pub(in crate::ui) active_page: Option<String>,
    pub(in crate::ui) effective_direction: LayoutDirection,
    pub(in crate::ui) effective_locale: String,
    pub(in crate::ui) ui_font: String,
    pub(in crate::ui) ui_font_scoped: bool,
    pub(in crate::ui) mono_font: String,
    pub(in crate::ui) mono_font_scoped: bool,
    pub(in crate::ui) window_size: [f32; 2],
    pub(in crate::ui) has_consent_modal: bool,
}

impl WindowShell {
    /// Collects live workbench/font/direction diagnostics for the `devtools` mock panel.
    pub(in crate::ui) fn workbench_diag_summary(&self, window: &Window) -> WorkbenchDiagSummary {
        let fonts = self.effective_workbench_fonts();
        let vp = window.viewport_size();
        let active_wb = self.app.active_custom_workbench();
        let effective_locale = self
            .mock_scenario
            .locale_override
            .clone()
            .or_else(|| active_wb.map(|wb| wb.active_locale.clone()))
            .unwrap_or_else(|| match self.ui_locale() {
                UiLocale::ZhHans => "zh-Hans".to_owned(),
                UiLocale::En => "en".to_owned(),
            });
        let effective_direction = self
            .mock_scenario
            .direction_override
            .or_else(|| active_wb.and_then(|wb| wb.spec.direction))
            .or_else(|| self.app.active_plugin_theme_direction())
            .unwrap_or_else(|| LayoutDirection::from_locale_tag(&effective_locale));
        WorkbenchDiagSummary {
            active_workbench: active_wb.map(|wb| wb.plugin_id.clone()),
            active_page: active_wb.and_then(|wb| wb.pages.single_visible_page().map(str::to_owned)),
            effective_direction,
            effective_locale,
            ui_font_scoped: is_reserved_scoped_font_family(&fonts.ui),
            ui_font: fonts.ui.to_string(),
            mono_font_scoped: is_reserved_scoped_font_family(&fonts.mono),
            mono_font: fonts.mono.to_string(),
            window_size: [f32::from(vp.width), f32::from(vp.height)],
            has_consent_modal: self.has_trusted_modal(),
        }
    }

    pub(in crate::ui) fn toggle_devtools_mock_panel(&mut self, cx: &mut gpui::Context<Self>) {
        self.mock_scenario.panel_open = !self.mock_scenario.panel_open;
        self.notify_ui(cx);
    }
}

fn mock_chip(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    t: ThemeTokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id.into())
        .px(px(7.))
        .py(px(3.))
        .rounded(t.radius_sm)
        .border_1()
        .border_color(if selected { t.accent } else { t.line })
        .bg(if selected { t.selected } else { t.window_bg })
        .text_size(t.text_xs)
        .text_color(if selected { t.text } else { t.text_muted })
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

/// Renders the `devtools`-only floating Mock Scenario & Workbench Diagnostics overlay.
/// Always uses built-in Graphite tokens and built-in fonts so a plugin theme or RTL state
/// can never make the inspector unreadable.
pub(in crate::ui) fn render_devtools_mock_panel(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    if !m.mock_scenario.panel_open {
        return None;
    }
    let loc = m.ui_locale();
    let mock = m.mock_scenario.clone();
    let diag = m.workbench_diag_summary(window);
    let t = ThemeTokens::resolve_scaled("graphite", None, m.settings().ui_size);
    let builtin_fonts = ThemeFonts::builtin();

    let presets = [
        MockScenarioPreset::Off,
        MockScenarioPreset::PlayingVideo,
        MockScenarioPreset::PausedAudio,
        MockScenarioPreset::LiveBuffering,
        MockScenarioPreset::RtlLongText,
        MockScenarioPreset::CompactLight,
    ];
    let preset_row =
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .children(presets.into_iter().map(|preset| {
                mock_chip(
                    format!("devtools-mock-preset-{}", preset.as_str()),
                    preset.label(loc),
                    mock.active_preset == preset,
                    t,
                    model_listener(model, move |this, _, _, cx| {
                        this.mock_scenario.apply_preset(preset);
                        this.notify_ui(cx);
                    }),
                )
            }));

    let dir_row = hstack(4.)
        .child(mock_chip(
            "devtools-mock-dir-auto",
            "Auto",
            mock.direction_override.is_none(),
            t,
            model_listener(model, |this, _, _, cx| {
                this.mock_scenario.direction_override = None;
                this.notify_ui(cx);
            }),
        ))
        .child(mock_chip(
            "devtools-mock-dir-ltr",
            "LTR",
            mock.direction_override == Some(LayoutDirection::Ltr),
            t,
            model_listener(model, |this, _, _, cx| {
                this.mock_scenario.direction_override = Some(LayoutDirection::Ltr);
                this.notify_ui(cx);
            }),
        ))
        .child(mock_chip(
            "devtools-mock-dir-rtl",
            "RTL",
            mock.direction_override == Some(LayoutDirection::Rtl),
            t,
            model_listener(model, |this, _, _, cx| {
                this.mock_scenario.direction_override = Some(LayoutDirection::Rtl);
                this.notify_ui(cx);
            }),
        ));

    let locale_row = div().w_full().flex().flex_wrap().gap(px(4.)).children(
        [None, Some("en"), Some("zh-Hans"), Some("ar"), Some("he")]
            .into_iter()
            .map(|tag| {
                let active = mock.locale_override.as_deref() == tag;
                let id_str = format!("devtools-mock-loc-{}", tag.unwrap_or("auto"));
                let label = tag.unwrap_or("Auto");
                mock_chip(
                    id_str,
                    label,
                    active,
                    t,
                    model_listener(model, move |this, _, _, cx| {
                        this.mock_scenario.locale_override = tag.map(str::to_owned);
                        this.notify_ui(cx);
                    }),
                )
            }),
    );

    let theme_row = div().w_full().flex().flex_wrap().gap(px(4.)).children(
        [None, Some("graphite"), Some("daylight"), Some("oled")]
            .into_iter()
            .map(|theme_id| {
                let active = mock.theme_override.as_deref() == theme_id;
                mock_chip(
                    format!("devtools-mock-theme-{}", theme_id.unwrap_or("auto")),
                    theme_id.unwrap_or("Auto"),
                    active,
                    t,
                    model_listener(model, move |this, _, _, cx| {
                        this.mock_scenario.theme_override = theme_id.map(str::to_owned);
                        this.notify_ui(cx);
                    }),
                )
            }),
    );

    let viewport_presets: [(&str, Option<[f32; 2]>); 4] = [
        ("Window", None),
        ("1280×720", Some([1280.0, 720.0])),
        ("540×700", Some([540.0, 700.0])),
        ("360×240", Some([360.0, 240.0])),
    ];
    let viewport_row = div().w_full().flex().flex_wrap().gap(px(4.)).children(
        viewport_presets
            .into_iter()
            .enumerate()
            .map(|(i, (lbl, sz))| {
                mock_chip(
                    format!("devtools-mock-vp-{i}"),
                    lbl,
                    mock.viewport_size_override == sz,
                    t,
                    model_listener(model, move |this, _, _, cx| {
                        this.mock_scenario.viewport_size_override = sz;
                        this.notify_ui(cx);
                    }),
                )
            }),
    );

    let font_tag = |scoped: bool| if scoped { "scoped" } else { "host" };
    let diag_card = surface_card(4., t)
        .w_full()
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_muted)
                .child(format!(
                    "WB: {} · page: {}",
                    diag.active_workbench.as_deref().unwrap_or("none"),
                    diag.active_page.as_deref().unwrap_or("-")
                )),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_muted)
                .child(format!(
                    "Dir: {} · Locale: {} · VP: {:.0}×{:.0}",
                    diag.effective_direction.as_str().to_ascii_uppercase(),
                    diag.effective_locale,
                    diag.window_size[0],
                    diag.window_size[1],
                )),
        )
        .child(
            div()
                .font_family(builtin_fonts.mono.clone())
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(format!(
                    "UI[{}]: {}",
                    font_tag(diag.ui_font_scoped),
                    diag.ui_font
                )),
        )
        .child(
            div()
                .font_family(builtin_fonts.mono.clone())
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(format!(
                    "Mono[{}]: {}",
                    font_tag(diag.mono_font_scoped),
                    diag.mono_font
                )),
        );

    let panel = div()
        .id("devtools-mock-scenario-panel")
        .absolute()
        .top(px(42.))
        .right(px(12.))
        .w(px(336.))
        .max_h(px(540.))
        .overflow_y_scroll()
        .p(px(10.))
        .rounded(t.radius_md)
        .bg(t.overlay)
        .border_1()
        .border_color(t.line_strong)
        .font_family(builtin_fonts.ui)
        .text_color(t.text)
        .occlude()
        .child(
            vstack(8.)
                .w_full()
                .child(
                    hstack(6.)
                        .w_full()
                        .justify_between()
                        .child(
                            hstack(6.)
                                .child(
                                    div()
                                        .text_size(t.text_sm)
                                        .text_color(t.text)
                                        .child(loc.pick("模拟场景面板", "Mock Scenarios")),
                                )
                                .child(badge_pill(
                                    if mock.is_active() { "MOCK" } else { "LIVE" },
                                    mock.is_active(),
                                    t,
                                    cx,
                                )),
                        )
                        .child(
                            hstack(4.)
                                .child(mock_chip(
                                    "devtools-mock-reset",
                                    loc.pick("重置", "Reset"),
                                    false,
                                    t,
                                    model_listener(model, |this, _, _, cx| {
                                        this.mock_scenario.reset_overrides();
                                        this.notify_ui(cx);
                                    }),
                                ))
                                .child(mock_chip(
                                    "devtools-mock-close",
                                    "×",
                                    false,
                                    t,
                                    model_listener(model, |this, _, _, cx| {
                                        this.mock_scenario.panel_open = false;
                                        this.notify_ui(cx);
                                    }),
                                )),
                        ),
                )
                .child(section_label(loc.pick("预设场景", "Scenario Presets"), t))
                .child(preset_row)
                .child(section_label(loc.pick("布局方向", "Layout Direction"), t))
                .child(dir_row)
                .child(section_label(loc.pick("语言环境", "Locale Override"), t))
                .child(locale_row)
                .child(section_label(loc.pick("主题预览", "Theme Preview"), t))
                .child(theme_row)
                .child(section_label(loc.pick("视口尺寸", "Viewport Clamp"), t))
                .child(viewport_row)
                .when_some(mock.playback, |col, pb| {
                    let play_label = if pb.paused {
                        loc.pick("恢复模拟播放", "Resume Mock")
                    } else {
                        loc.pick("暂停模拟播放", "Pause Mock")
                    };
                    col.child(section_label(loc.pick("模拟播放状态", "Mock Playback"), t))
                        .child(
                            hstack(4.)
                                .child(mock_chip(
                                    "devtools-mock-pb-toggle",
                                    play_label,
                                    !pb.paused,
                                    t,
                                    model_listener(model, |this, _, _, cx| {
                                        if let Some(pb) = this.mock_scenario.playback.as_mut() {
                                            pb.paused = !pb.paused;
                                        }
                                        this.notify_ui(cx);
                                    }),
                                ))
                                .child(mock_chip(
                                    "devtools-mock-pb-buf",
                                    loc.pick("缓冲", "Buf"),
                                    pb.buffering,
                                    t,
                                    model_listener(model, |this, _, _, cx| {
                                        if let Some(pb) = this.mock_scenario.playback.as_mut() {
                                            pb.buffering = !pb.buffering;
                                        }
                                        this.notify_ui(cx);
                                    }),
                                ))
                                .child(mock_chip(
                                    "devtools-mock-pb-half",
                                    "50%",
                                    false,
                                    t,
                                    model_listener(model, |this, _, _, cx| {
                                        if let Some(pb) = this.mock_scenario.playback.as_mut()
                                            && pb.duration > 0.0
                                        {
                                            pb.time_pos = pb.duration * 0.5;
                                        }
                                        this.notify_ui(cx);
                                    }),
                                )),
                        )
                })
                .child(section_label(
                    loc.pick("实时工作台诊断", "Workbench Diagnostics"),
                    t,
                ))
                .child(diag_card),
        );

    Some(panel.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_presets_drive_deterministic_states_and_reset_cleanly() {
        let mut st = MockScenarioState::default();
        assert!(!st.is_active());

        st.apply_preset(MockScenarioPreset::RtlLongText);
        assert!(st.is_active());
        assert_eq!(st.direction_override, Some(LayoutDirection::Rtl));
        assert_eq!(st.locale_override.as_deref(), Some("ar"));
        let pb = st.playback.as_ref().expect("rtl preset populates playback");
        assert!(!pb.title.chars().any(iris_api::manifest::is_bidi_control));
        assert!((pb.ratio() - (185.0 / 600.0)).abs() < 1e-6);

        st.apply_preset(MockScenarioPreset::CompactLight);
        assert_eq!(st.direction_override, None);
        assert_eq!(st.theme_override.as_deref(), Some("daylight"));
        assert_eq!(st.viewport_size_override, Some([480.0, 620.0]));

        st.apply_preset(MockScenarioPreset::Off);
        assert!(!st.is_active());
        assert!(st.playback.is_none());
    }

    #[test]
    fn mock_set_preserves_bidi_control_red_line_and_bounds() {
        let mut st = MockScenarioState::default();
        // Bidi override spoof must still be rejected in devtools state injection!
        assert!(st.apply_set("title", "demo \u{202E}txt.exe").is_err());
        assert!(st.apply_set("subtitle", "bad \u{2066}iso\u{2069}").is_err());
        // Valid long Arabic title passes cleanly.
        assert!(
            st.apply_set("title", "عنوان تجريبي طويل باللغة العربية")
                .is_ok()
        );
        assert!(st.apply_set("direction", "rtl").is_ok());
        assert_eq!(st.direction_override, Some(LayoutDirection::Rtl));
        assert!(st.apply_set("locale", "he-IL").is_ok());
        assert!(st.apply_set("locale", "not a locale!!!").is_err());
        assert!(st.apply_set("viewport", "480x620").is_ok());
        assert_eq!(st.viewport_size_override, Some([480.0, 620.0]));
        assert!(st.apply_set("viewport", "10x10").is_err());
        assert!(st.apply_set("theme", "daylight").is_ok());
        assert!(st.apply_set("theme", "plugin:evil").is_err());
    }

    #[test]
    fn mock_state_json_is_single_line_and_includes_diagnostics() {
        let mut st = MockScenarioState {
            panel_open: true,
            ..Default::default()
        };
        st.apply_preset(MockScenarioPreset::PlayingVideo);
        let diag = WorkbenchDiagSummary {
            active_workbench: Some("demo.workbench".into()),
            active_page: Some("player".into()),
            effective_direction: LayoutDirection::Rtl,
            effective_locale: "ar".into(),
            ui_font: "irf-u-0123456789abcdef012345".into(),
            ui_font_scoped: true,
            mono_font: "IBM Plex Mono".into(),
            mono_font_scoped: false,
            window_size: [1280.0, 720.0],
            has_consent_modal: false,
        };
        let json = st.to_json(&diag);
        assert!(!json.contains('\n'));
        assert!(json.contains(r#""panel_open":true"#));
        assert!(json.contains(r#""preset":"playing""#));
        assert!(json.contains(r#""ui_font_scoped":true"#));
        assert!(json.contains(r#""effective_direction":"rtl""#));
    }
}
