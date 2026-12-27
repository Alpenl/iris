//! Semantic appearance, chrome style, playback, subtitle/audio, and view settings
//! mutations on [`super::WorkbenchController`].

use iris_core::library::{SortBy, SortOrder};
use iris_core::settings::{
    AlwaysOnTopMode, AutoUpdateMode, DEFAULT_DIRECTORY_WIDTH, DEFAULT_SUB_SCALE,
    DEFAULT_WINDOW_SIZE, DockStyle, FitWindowToVideoPreference, HoldSpeedBoostRate, Hwdec,
    MAX_DIRECTORY_WIDTH, MAX_FULLSCREEN_HIDE_MS, MAX_SUB_SCALE, MIN_DIRECTORY_WIDTH,
    MIN_FULLSCREEN_HIDE_MS, MIN_SUB_SCALE, MouseAction, OnEof, OpenWindowSize, OsdAnchor,
    PhotoDefault, ScreenshotFormat, Settings, Side, SideButtonsMode, SidebarRowDensity,
    SlideshowInterval, SpeedStep, SubLang, UiSize, VideoWheel, WheelAction, WindowFrame,
};

use super::{WorkbenchController, WorkbenchDomainChanges};

/// Minimum logical sidebar width preserved even on narrow viewports.
const HARD_MIN_SIDEBAR_W: f32 = 180.0;
/// Minimum horizontal viewport span preserved for the media canvas when a docked sidebar is open.
const MIN_DOCKED_MEDIA_W: f32 = 480.0;
/// Maximum share of viewport width a docked sidebar may occupy.
const MAX_DOCKED_SIDEBAR_RATIO: f32 = 0.33;
/// Horizontal margin left uncovered beside a floating (overlay) sidebar.
const FLOATING_SIDEBAR_MARGIN_W: f32 = 64.0;
/// Below this window width the sidebar floats over the video instead of docking beside it:
/// docking would squeeze the video under [`MIN_DOCKED_MEDIA_W`] or the sidebar under its floor.
pub const MIN_DOCKED_SIDEBAR_WINDOW_W: f32 = 824.0;
/// Below this window width (or in portrait orientation) the sidebar becomes a bottom drawer.
pub const MIN_SIDE_DRAWER_WINDOW_W: f32 = 560.0;
/// Portrait aspect ratio threshold (`viewport_h > viewport_w * 1.25`) triggering the bottom drawer.
pub const PORTRAIT_ASPECT_RATIO: f32 = 1.25;
/// Below this window height the sidebar uses compact header / tab / playlist row heights.
pub const COMPACT_SIDEBAR_WINDOW_H: f32 = 480.0;
/// Below this sidebar width multi-source plugin tabs collapse into a dropdown and cards adapt.
pub const NARROW_SIDEBAR_LAYOUT_W: f32 = 272.0;
/// Maximum logical width of a windowed side overlay drawer (`560 <= vp_w < 824`).
pub const SIDE_DRAWER_MAX_W: f32 = 300.0;
/// Default share of viewport height occupied by the responsive bottom drawer.
pub const BOTTOM_DRAWER_HEIGHT_RATIO: f32 = 0.62;
/// Minimum logical height of the bottom drawer when viewport height allows it.
pub const BOTTOM_DRAWER_MIN_H: f32 = 220.0;
/// Minimum top backdrop clearance above the bottom drawer so users can always click the scrim.
pub const BOTTOM_DRAWER_TOP_CLEARANCE: f32 = 64.0;
/// Responsive sidebar width floor at `1.0x` scale.
const AUTO_SIDEBAR_BASE_FLOOR_W: f32 = 272.0;

/// Responsive presentation mode of the sidebar for the active viewport geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarLayoutMode {
    /// Docked beside the video canvas, taking layout width (`vp_w >= 824`, non-portrait, windowed).
    Docked,
    /// Side overlay drawer over the video (`560 <= vp_w < 824` or fullscreen non-portrait).
    SideDrawer,
    /// Full-width bottom overlay drawer (`vp_w < 560` or portrait `vp_h > vp_w * 1.25`).
    BottomDrawer,
}

impl SidebarLayoutMode {
    pub const fn is_floating(self) -> bool {
        !matches!(self, Self::Docked)
    }

    pub const fn is_bottom_drawer(self) -> bool {
        matches!(self, Self::BottomDrawer)
    }
}
/// Base responsive sidebar width ceiling at `1.0x` scale in compact mode.
const AUTO_SIDEBAR_BASE_CEIL_W: f32 = 360.0;
/// Extra responsive width ceiling in 2x Comfortable cover-row mode (scaled by `ui_scale`).
const AUTO_SIDEBAR_COMFORTABLE_BONUS_W: f32 = 24.0;
/// Proportional auto-width ratio (`23.5%` of `ref_width`, CSS `clamp(floor, 23.5vw, ceil)`).
const AUTO_SIDEBAR_RATIO: f32 = 0.235;

/// Inputs for resolving the active sidebar width in logical pixels via
/// [`resolve_responsive_sidebar_width`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SidebarWidthParams {
    /// Persisted manual custom width (`settings.directory_width`).
    pub custom_width: f32,
    /// When `true`, derive base width proportionally via [`compute_auto_sidebar_width`].
    pub auto_width: bool,
    /// Active sidebar list density (adds width headroom in 2x Comfortable cover mode).
    pub density: SidebarRowDensity,
    /// `UiSize::layout_scale()` of the active size.
    pub ui_scale: f32,
    /// Reference width for proportional auto sizing (live `viewport_w` normally, or a stable
    /// screen work-area width such as `work_w * 0.85` under Fit-to-Video to avoid resize loops).
    pub ref_width: f32,
    /// Live window viewport width for hard safety clamping (`<= 0` skips viewport cap).
    pub viewport_w: f32,
    /// `true` for fullscreen floating overlay sidebar, `false` for docked sidebar.
    pub floating: bool,
}

/// Returns the hard runtime maximum sidebar width for `viewport_w` in logical pixels.
///
/// - `floating`: `(viewport_w - 64.0).max(180.0)`
/// - docked: `(viewport_w * 0.33).min(viewport_w - 480.0).max(180.0)`
/// - non-finite or `<= 0.0` `viewport_w`: [`MAX_DIRECTORY_WIDTH`]
pub fn max_sidebar_width(viewport_w: f32, floating: bool) -> f32 {
    if !viewport_w.is_finite() || viewport_w <= 0.0 {
        return MAX_DIRECTORY_WIDTH;
    }
    if floating {
        (viewport_w - FLOATING_SIDEBAR_MARGIN_W).max(HARD_MIN_SIDEBAR_W)
    } else {
        (viewport_w * MAX_DOCKED_SIDEBAR_RATIO)
            .min(viewport_w - MIN_DOCKED_MEDIA_W)
            .max(HARD_MIN_SIDEBAR_W)
    }
}

/// Resolves the responsive sidebar presentation mode for `(viewport_w, viewport_h, fullscreen)`:
/// - Narrow (`vp_w < 560`) or portrait (`vp_h > vp_w * 1.25`): [`SidebarLayoutMode::BottomDrawer`]
/// - Fullscreen or medium-narrow (`560 <= vp_w < 824`): [`SidebarLayoutMode::SideDrawer`]
/// - Wide landscape windowed (`vp_w >= 824`): [`SidebarLayoutMode::Docked`]
pub fn resolve_sidebar_layout_mode(
    viewport_w: f32,
    viewport_h: f32,
    fullscreen: bool,
) -> SidebarLayoutMode {
    if viewport_w.is_finite() && viewport_w > 0.0 {
        let narrow = viewport_w < MIN_SIDE_DRAWER_WINDOW_W;
        let portrait = viewport_h.is_finite()
            && viewport_h > 0.0
            && viewport_h > viewport_w * PORTRAIT_ASPECT_RATIO;
        if narrow || portrait {
            return SidebarLayoutMode::BottomDrawer;
        }
        if fullscreen || viewport_w < MIN_DOCKED_SIDEBAR_WINDOW_W {
            return SidebarLayoutMode::SideDrawer;
        }
        return SidebarLayoutMode::Docked;
    }
    if fullscreen {
        SidebarLayoutMode::SideDrawer
    } else {
        SidebarLayoutMode::Docked
    }
}

/// Computes the responsive bottom drawer height `(vp_h * 0.62).clamp(min_h, max_h)` rounded to
/// logical pixels, preserving at least [`BOTTOM_DRAWER_TOP_CLEARANCE`] above it for scrim clicks.
pub fn compute_bottom_drawer_height(viewport_h: f32) -> f32 {
    if !viewport_h.is_finite() || viewport_h <= 0.0 {
        return 320.0;
    }
    let max_h = (viewport_h - BOTTOM_DRAWER_TOP_CLEARANCE)
        .max(120.0)
        .min(viewport_h);
    let min_h = BOTTOM_DRAWER_MIN_H.min(max_h);
    (viewport_h * BOTTOM_DRAWER_HEIGHT_RATIO)
        .clamp(min_h, max_h)
        .round()
}

/// Caps a side overlay drawer width: in windowed side-drawer mode (`560 <= vp_w < 824`) caps at
/// `min(300, vp_w - 64)` while respecting the hard `180px` floor.
pub fn compute_side_drawer_width(base_width: f32, viewport_w: f32, fullscreen: bool) -> f32 {
    let base = if base_width.is_finite() && base_width > 0.0 {
        base_width
    } else {
        DEFAULT_DIRECTORY_WIDTH
    };
    if !viewport_w.is_finite() || viewport_w <= 0.0 {
        return base;
    }
    let max_w = max_sidebar_width(viewport_w, true);
    if fullscreen || viewport_w >= MIN_DOCKED_SIDEBAR_WINDOW_W {
        base.min(max_w)
    } else {
        base.min(SIDE_DRAWER_MAX_W.min(max_w))
    }
}

/// Returns `true` when the window height is short enough (`vp_h < 480`) to use compact sidebar
/// header / tab strip / playlist row sizing (28px rows).
pub fn sidebar_compact_height_at(viewport_h: f32) -> bool {
    viewport_h.is_finite() && viewport_h > 0.0 && viewport_h < COMPACT_SIDEBAR_WINDOW_H
}

/// Returns `true` when the sidebar width is narrow enough (`sidebar_w < 272`) to collapse
/// multi-source plugin tab rows into a compact dropdown and adapt plugin cards/posters.
pub fn sidebar_is_narrow_at(sidebar_w: f32) -> bool {
    sidebar_w.is_finite() && sidebar_w > 0.0 && sidebar_w < NARROW_SIDEBAR_LAYOUT_W
}

/// Computes the CSS `clamp(floor, 23.5vw, ceil)` automatic sidebar width for `ref_width`,
/// `ui_scale`, and `density`, rounded to whole logical pixels.
pub fn compute_auto_sidebar_width(
    ref_width: f32,
    ui_scale: f32,
    density: SidebarRowDensity,
) -> f32 {
    let ref_w = if ref_width.is_finite() && ref_width > 0.0 {
        ref_width
    } else {
        DEFAULT_WINDOW_SIZE.0
    };
    let s = if ui_scale.is_finite() && ui_scale > 0. {
        ui_scale
    } else {
        UiSize::Standard.layout_scale()
    };
    let density_bonus = if density.is_comfortable() {
        AUTO_SIDEBAR_COMFORTABLE_BONUS_W * s
    } else {
        0.0
    };
    let floor = (AUTO_SIDEBAR_BASE_FLOOR_W * s.max(1.0)).round();
    let ceil = (AUTO_SIDEBAR_BASE_CEIL_W * s.max(1.0) + density_bonus).round();
    (ref_w * AUTO_SIDEBAR_RATIO).clamp(floor, ceil).round()
}

/// Resolves the final logical sidebar width with strict precedence:
/// `responsive auto width > manual custom width`,
/// then clamps to [`max_sidebar_width`] whenever `viewport_w > 0.0`.
///
/// Keeping `ref_width` separate from `viewport_w` lets Fit-to-Video pass a stable screen
/// work-area reference width (e.g. `work_w * 0.85`) without creating a window-resize loop.
pub fn resolve_responsive_sidebar_width(params: SidebarWidthParams) -> f32 {
    let base = if params.auto_width {
        compute_auto_sidebar_width(params.ref_width, params.ui_scale, params.density)
    } else if params.custom_width.is_finite() {
        params
            .custom_width
            .clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
    } else {
        DEFAULT_DIRECTORY_WIDTH
    };
    if params.viewport_w.is_finite() && params.viewport_w > 0.0 {
        base.min(max_sidebar_width(params.viewport_w, params.floating))
    } else {
        base
    }
}

/// Matches `field!(ui_font/mono_font: opt_text max 128)` byte limit in `settings.conf`.
const MAX_FONT_NAME_BYTES: usize = 128;

fn sanitize_font_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_FONT_NAME_BYTES));
    let mut started = false;
    for ch in raw.chars() {
        if ch.is_control() || (!started && ch.is_whitespace()) {
            continue;
        }
        started = true;
        if out.len() + ch.len_utf8() > MAX_FONT_NAME_BYTES {
            break;
        }
        out.push(ch);
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out
}

/// Resets appearance and chrome fields on `settings` back to the safe built-in Graphite defaults.
pub fn apply_appearance_reset_defaults(settings: &mut Settings) {
    settings.theme_id = "graphite".into();
    settings.window_frame = WindowFrame::Standard;
    settings.dock_style = DockStyle::Standard;
    settings.timeline_visibility = iris_core::settings::TimelineVisibility::Auto;
    settings.timeline_curve = true;
    settings.fullscreen_clock = iris_core::settings::FullscreenClock::Off;
    settings.dock_precision_controls = false;
    settings.fit_window_to_video = FitWindowToVideoPreference::Off;
    settings.music_fit_window = false;
    settings.osd_anchor = OsdAnchor::TopCenter;
    settings.always_on_top_mode = AlwaysOnTopMode::Never;
    settings.ui_size = UiSize::Standard;
    settings.ui_font.clear();
    settings.mono_font.clear();
}

macro_rules! workbench_field_setters {
    ($(
        $(#[$meta:meta])*
        $vis:vis set $fn_name:ident($val:ident : $ty:ty) => $field:ident = $expr:expr, $changes:ident;
    )*) => {
        $(
            $(#[$meta])*
            $vis fn $fn_name(&mut self, $val: $ty) -> WorkbenchDomainChanges {
                self.commit_field(|s| &mut s.$field, $expr, WorkbenchDomainChanges::$changes())
            }
        )*
    };
}

macro_rules! workbench_bool_toggles {
    ($($vis:vis toggle $fn_name:ident => $field:ident, $changes:ident;)*) => {
        $(
            $vis fn $fn_name(&mut self) -> WorkbenchDomainChanges {
                self.toggle_field(|s| &mut s.$field, WorkbenchDomainChanges::$changes()).1
            }
        )*
    };
}

impl WorkbenchController {
    pub(crate) fn commit_field<T: PartialEq>(
        &mut self,
        project: impl FnOnce(&mut Settings) -> &mut T,
        next: T,
        changes: WorkbenchDomainChanges,
    ) -> WorkbenchDomainChanges {
        let slot = project(&mut self.settings);
        if *slot == next {
            return WorkbenchDomainChanges::empty();
        }
        *slot = next;
        self.save_settings();
        changes
    }

    fn commit_field_opt<T: PartialEq>(
        &mut self,
        project: impl FnOnce(&mut Settings) -> &mut T,
        next: T,
        changes: WorkbenchDomainChanges,
    ) -> Option<WorkbenchDomainChanges> {
        let slot = project(&mut self.settings);
        if *slot == next {
            return None;
        }
        *slot = next;
        self.save_settings();
        Some(changes)
    }

    fn toggle_field(
        &mut self,
        project: impl FnOnce(&mut Settings) -> &mut bool,
        changes: WorkbenchDomainChanges,
    ) -> (bool, WorkbenchDomainChanges) {
        let slot = project(&mut self.settings);
        *slot = !*slot;
        let next = *slot;
        self.save_settings();
        (next, changes)
    }

    pub(crate) fn set_theme_id(&mut self, theme_id: &str) -> WorkbenchDomainChanges {
        let clean = theme_id.trim();
        let next = if clean.is_empty() { "graphite" } else { clean };
        self.settings.theme_id = next.to_owned();
        self.save_settings();
        WorkbenchDomainChanges::theme()
    }

    workbench_field_setters! {
        pub set set_window_frame(frame: WindowFrame) => window_frame = frame, layout;
        pub set set_dock_style(style: DockStyle) => dock_style = style, layout;
        pub set set_timeline_visibility(visibility: iris_core::settings::TimelineVisibility) => timeline_visibility = visibility, layout;
        pub set set_timeline_curve(enabled: bool) => timeline_curve = enabled, layout;
        pub set set_fullscreen_clock(clock: iris_core::settings::FullscreenClock) => fullscreen_clock = clock, layout;
        pub set set_dock_precision_controls(enabled: bool) => dock_precision_controls = enabled, layout;
        pub set set_fit_window_to_video(pref: FitWindowToVideoPreference) => fit_window_to_video = pref, layout;
        pub set set_open_window_size(size: OpenWindowSize) => open_window_size = size, changed;
        pub set set_music_fit_window(enabled: bool) => music_fit_window = enabled, layout;
        pub set set_ui_size(size: UiSize) => ui_size = size, theme;
        pub set set_sidebar_row_density(density: SidebarRowDensity) => sidebar_row_density = density, layout;
        pub set set_windowed_edge_hover_sidebar(enabled: bool) => windowed_edge_hover_sidebar = enabled, layout;
        pub set set_remember_window_size(remember: bool) => remember_window_size = remember, changed;
        pub set set_privacy_mode(enabled: bool) => privacy_mode = enabled, changed;
        pub set set_osd_anchor(anchor: OsdAnchor) => osd_anchor = anchor, layout;
        pub(crate) set set_on_eof(val: OnEof) => on_eof = val, changed;
        pub set set_seek_step(secs: f64) => seek_step = secs.clamp(1.0, 60.0), changed;
        pub set set_speed_step(step: SpeedStep) => speed_step = step, changed;
        pub(crate) set set_hwdec(val: Hwdec) => hwdec = val, changed;
        pub set set_hold_speed_boost_rate(rate: HoldSpeedBoostRate) => hold_speed_boost_rate = rate, changed;
        pub set set_screenshot_copy_clipboard(enabled: bool) => screenshot_copy_clipboard = enabled, changed;
        pub(crate) set set_sub_lang(val: SubLang) => sub_lang = val, changed;
        pub set set_video_wheel(val: VideoWheel) => video_wheel = val, changed;
        pub set set_ctrl_wheel(val: WheelAction) => ctrl_wheel = val, changed;
        pub set set_shift_wheel(val: WheelAction) => shift_wheel = val, changed;
        pub set set_middle_click(val: MouseAction) => middle_click = val, changed;
        pub set set_video_double_click(val: MouseAction) => video_double_click = val, changed;
        pub set set_side_buttons(val: SideButtonsMode) => side_buttons = val, changed;
        pub set set_ui_font(font: &str) => ui_font = sanitize_font_name(font), theme;
        pub set set_mono_font(font: &str) => mono_font = sanitize_font_name(font), theme;
        pub(crate) set set_audio_device(dev_name: String) => audio_device = dev_name, changed;
        pub set set_fullscreen_hide_ms(ms: u64) => fullscreen_hide_ms = ms.clamp(MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS), changed;
        pub set set_photo_default(val: PhotoDefault) => photo_default = val, changed;
        pub set set_photo_double_click_actual(val: bool) => photo_double_click_actual = val, changed;
        pub set set_photo_keep_view(keep_view: bool) => photo_keep_view = keep_view, changed;
        pub set set_slideshow_interval(interval: SlideshowInterval) => slideshow_interval = interval, changed;
        pub set set_slideshow_shuffle(shuffle: bool) => slideshow_shuffle = shuffle, changed;
        pub set set_screenshot_format(format: ScreenshotFormat) => screenshot_format = format, changed;
        pub set set_telemetry_enabled(enabled: bool) => telemetry_enabled = enabled, changed;
        pub set set_telemetry_errors(enabled: bool) => telemetry_errors = enabled, changed;
    }

    workbench_bool_toggles! {
        pub toggle toggle_single_window => single_window, changed;
        pub toggle toggle_single_click_pause => single_click_pause, changed;
        pub toggle toggle_resume_playback => resume_playback, changed;
        pub toggle toggle_simultaneous_playback => simultaneous_playback, changed;
        pub toggle toggle_hold_right_speed_boost => hold_right_speed_boost, changed;
        pub toggle toggle_plugin_developer_mode => plugin_developer_mode, changed;
        pub toggle toggle_screenshot_subs => screenshot_subs, changed;
        pub toggle toggle_plugin_gestures => plugin_gestures, changed;
    }

    /// Atomically updates persisted `settings.window_frame` and `settings.dock_style`.
    pub fn set_window_layout(
        &mut self,
        frame: WindowFrame,
        style: DockStyle,
    ) -> WorkbenchDomainChanges {
        if self.settings.window_frame == frame && self.settings.dock_style == style {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.window_frame = frame;
        self.settings.dock_style = style;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    /// Resets all appearance fields back to Graphite defaults, resets `active_preset` to `"default"`,
    /// and persists `settings.conf`.
    pub fn reset_appearance(&mut self) -> WorkbenchDomainChanges {
        self.finish_appearance_reset(None)
    }

    pub fn step_ui_size(&mut self, delta: i32) -> WorkbenchDomainChanges {
        self.set_ui_size(self.settings.ui_size.step(delta))
    }

    pub fn reset_ui_size(&mut self) -> WorkbenchDomainChanges {
        self.set_ui_size(UiSize::Standard)
    }

    pub fn set_directory_side(&mut self, side: Side) -> Option<WorkbenchDomainChanges> {
        self.commit_field_opt(
            |s| &mut s.directory_side,
            side,
            WorkbenchDomainChanges::layout(),
        )
    }

    /// Toggles sidebar list density between 2x `Comfortable` and 1x `Compact` and persists.
    pub fn toggle_sidebar_row_density(&mut self) -> (SidebarRowDensity, WorkbenchDomainChanges) {
        let next = self.settings.sidebar_row_density.toggle();
        (next, self.set_sidebar_row_density(next))
    }

    /// Sets a manual custom `directory_width`, disabling automatic responsive width, and persists.
    pub fn set_directory_width(&mut self, width: f32) -> WorkbenchDomainChanges {
        let clamped = if width.is_finite() {
            width.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
        } else {
            DEFAULT_DIRECTORY_WIDTH
        };
        if !self.settings.directory_width_auto
            && (self.settings.directory_width - clamped).abs() <= 0.01
        {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.directory_width = clamped;
        self.settings.directory_width_auto = false;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    /// Steps `directory_width` by `delta` starting from `base_width` (e.g. live responsive width),
    /// disables automatic width, and persists.
    pub fn step_directory_width_from(
        &mut self,
        base_width: f32,
        delta: f32,
    ) -> WorkbenchDomainChanges {
        let base = if base_width.is_finite() {
            base_width
        } else {
            self.settings.directory_width
        };
        let next = if delta.is_finite() {
            (base + delta).clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
        } else {
            base.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
        };
        self.set_directory_width(next)
    }

    /// Resets `directory_width` to default and re-enables automatic responsive sidebar width.
    pub fn reset_directory_width(&mut self) -> WorkbenchDomainChanges {
        if self.settings.directory_width_auto
            && (self.settings.directory_width - DEFAULT_DIRECTORY_WIDTH).abs() <= 0.01
        {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.directory_width = DEFAULT_DIRECTORY_WIDTH;
        self.settings.directory_width_auto = true;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    /// Re-enables automatic responsive sidebar width and persists `settings.conf`.
    pub fn reset_directory_width_auto(&mut self) -> WorkbenchDomainChanges {
        self.commit_field(
            |s| &mut s.directory_width_auto,
            true,
            WorkbenchDomainChanges::layout(),
        )
    }

    pub fn set_docked_directory_open(&mut self, open: bool) -> Option<WorkbenchDomainChanges> {
        self.commit_field_opt(
            |s| &mut s.directory_open,
            open,
            WorkbenchDomainChanges::layout(),
        )
    }

    pub fn toggle_privacy_mode(&mut self) -> (bool, WorkbenchDomainChanges) {
        let next = !self.settings.privacy_mode;
        (next, self.set_privacy_mode(next))
    }

    pub(crate) fn set_auto_update_mode(
        &mut self,
        mode: AutoUpdateMode,
    ) -> Option<WorkbenchDomainChanges> {
        self.commit_field_opt(
            |s| &mut s.auto_update,
            mode,
            WorkbenchDomainChanges::changed(),
        )
    }

    pub fn toggle_always_on_top(&mut self) -> (bool, WorkbenchDomainChanges) {
        let next = self.settings.always_on_top_mode != AlwaysOnTopMode::Always;
        let changes = self
            .set_always_on_top(next)
            .unwrap_or_else(WorkbenchDomainChanges::empty);
        (next, changes)
    }

    pub fn set_always_on_top(&mut self, pinned: bool) -> Option<WorkbenchDomainChanges> {
        let mode = if pinned {
            AlwaysOnTopMode::Always
        } else {
            AlwaysOnTopMode::Never
        };
        self.commit_field_opt(
            |s| &mut s.always_on_top_mode,
            mode,
            WorkbenchDomainChanges {
                changed: true,
                always_on_top_changed: Some(pinned),
                ..WorkbenchDomainChanges::empty()
            },
        )
    }

    pub fn set_always_on_top_mode(&mut self, mode: AlwaysOnTopMode) -> WorkbenchDomainChanges {
        self.commit_field(
            |s| &mut s.always_on_top_mode,
            mode,
            WorkbenchDomainChanges {
                changed: true,
                always_on_top_changed: Some(mode.should_pin(false)),
                ..WorkbenchDomainChanges::empty()
            },
        )
    }

    pub fn always_on_top_for_playback(&self, actively_playing: bool) -> bool {
        self.settings
            .always_on_top_mode
            .should_pin(actively_playing)
    }

    pub fn toggle_screenshot_copy_clipboard(&mut self) -> WorkbenchDomainChanges {
        self.set_screenshot_copy_clipboard(!self.settings.screenshot_copy_clipboard)
    }

    pub(crate) fn step_sub_scale(&mut self, delta: f64) -> (f64, WorkbenchDomainChanges) {
        let scale = (((self.settings.sub_scale + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_SCALE, MAX_SUB_SCALE);
        let changes = self.commit_field(
            |s| &mut s.sub_scale,
            scale,
            WorkbenchDomainChanges::changed(),
        );
        (scale, changes)
    }

    pub(crate) fn reset_sub_scale(&mut self) -> (f64, WorkbenchDomainChanges) {
        let changes = self.commit_field(
            |s| &mut s.sub_scale,
            DEFAULT_SUB_SCALE,
            WorkbenchDomainChanges::changed(),
        );
        (DEFAULT_SUB_SCALE, changes)
    }

    pub fn toggle_photo_filmstrip(&mut self) -> (bool, WorkbenchDomainChanges) {
        self.toggle_field(|s| &mut s.photo_filmstrip, WorkbenchDomainChanges::layout())
    }

    pub(crate) fn set_sort_preference(
        &mut self,
        sort_by: SortBy,
        sort_order: SortOrder,
    ) -> WorkbenchDomainChanges {
        if (self.settings.sort_by, self.settings.sort_order) == (sort_by, sort_order) {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.sort_by = sort_by;
        self.settings.sort_order = sort_order;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    pub(crate) fn set_plugin_enabled_preference(&mut self, id: &str, enabled: bool) {
        let changed = if enabled {
            let before = self.settings.disabled_plugins.len();
            self.settings.disabled_plugins.retain(|d| d != id);
            self.settings.disabled_plugins.len() != before
        } else if !self.settings.disabled_plugins.iter().any(|d| d == id) {
            self.settings.disabled_plugins.push(id.to_owned());
            true
        } else {
            false
        };
        if changed {
            self.save_settings_with_forced_plugin(id);
        }
    }

    fn fallback_plugin_theme_preserving_baseline(
        &mut self,
        is_valid_plugin: impl Fn(&str) -> bool,
    ) -> bool {
        let Some(pid) = self.settings.theme_id.strip_prefix("plugin:") else {
            return false;
        };
        if is_valid_plugin(pid) {
            return false;
        }
        if self.preset_rt.owns_theme(&self.settings) {
            let base_theme = self.preset_rt.baseline().theme_id.clone();
            let base_valid = base_theme
                .strip_prefix("plugin:")
                .is_none_or(&is_valid_plugin);
            let target = if base_valid {
                base_theme
            } else {
                "graphite".to_owned()
            };
            self.preset_rt
                .fallback_rejected_theme(&mut self.settings, &target);
        } else {
            self.settings.theme_id = "graphite".into();
            self.save_settings();
        }
        true
    }

    /// Clears a plugin's disabled entry and falls back if that plugin owned `theme_id`.
    /// When the active preset owned `theme_id`, avoids clobbering `baseline.theme_id`.
    pub(crate) fn on_plugin_uninstalled(&mut self, id: &str) -> WorkbenchDomainChanges {
        self.set_plugin_enabled_preference(id, true);
        if self.fallback_plugin_theme_preserving_baseline(|pid| pid != id) {
            return WorkbenchDomainChanges::theme();
        }
        WorkbenchDomainChanges::changed()
    }

    /// Ensures `settings.theme_id` falls back if its backing `plugin:<id>` is missing.
    /// Preserves `baseline.theme_id` when the missing theme came from an active preset overlay.
    pub(crate) fn ensure_valid_plugin_theme(&mut self, has_plugin: impl Fn(&str) -> bool) -> bool {
        self.fallback_plugin_theme_preserving_baseline(has_plugin)
    }
}
