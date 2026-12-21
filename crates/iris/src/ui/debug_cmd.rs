//! Handler for the local `IRIS_CONTROL` debug / devtools pipe commands,
//! delegating headless diagnostic snapshots & debug commands to [`iris_app::AppModel`].

use std::path::{Path, PathBuf};

use gpui::{Bounds, Context, Pixels, Window, px, size};
use iris_app::{
    DebugBoundsJson, DebugColorsJson, DebugPluginsJson, DebugRect, DebugShellJson, DebugSizesJson,
    DebugToolbarButtonJson, DebugUiJson, DebugWindowSize, EffectiveShellConfig, debug_json_rect,
    debug_json_string,
};
use iris_core::catalog::SidebarMode;
use iris_core::settings::{DockStyle, WindowFrame};

use super::WindowShell;
use super::chrome::{PluginButtonProbe, TitlebarState};
use crate::platform;
use crate::theme::{BUILTIN_THEMES, ThemeTokens, rgba_to_hex};

/// Per-window dispatch counts. Preview requests may be served from cache.
#[derive(Default)]
pub(super) struct TimelineActivity {
    pub(super) exact: u64,
    pub(super) fast: u64,
    pub(super) drag_moves: u64,
    pub(super) previews: u64,
}

/// A bounded render workload started explicitly via IRIS_CONTROL. Intervals
/// measure GPUI's window renders, not monitor presentation or video decoding.
#[derive(Default)]
pub(super) struct RenderProbe {
    previous: Option<std::time::Instant>,
    intervals_us: Vec<u64>,
    live: usize,
    peak: usize,
    retired: usize,
    dropped: usize,
    errors: usize,
}

impl RenderProbe {
    pub(super) fn sample(
        &mut self,
        now: std::time::Instant,
        images: usize,
        retired: usize,
    ) -> bool {
        self.live = images;
        self.peak = self.peak.max(images);
        self.retired += retired;
        if self.intervals_us.len() == 180 {
            return false;
        }
        if let Some(previous) = self.previous.replace(now) {
            self.intervals_us
                .push(now.duration_since(previous).as_micros() as u64);
        }
        self.intervals_us.len() < 180
    }

    pub(super) fn drop_result(&mut self, success: bool) {
        if success {
            self.dropped += 1;
        } else {
            self.errors += 1;
        }
    }

    fn json(&self) -> String {
        format!(
            concat!(
                "{{\"render_intervals_us\":{:?},\"live_images\":{},\"peak_images\":{},",
                "\"retired_images\":{},\"dropped_images\":{},\"drop_errors\":{}}}"
            ),
            self.intervals_us, self.live, self.peak, self.retired, self.dropped, self.errors,
        )
    }
}

pub(super) fn parse_mouse_command(line: &str) -> Option<(platform::SyntheticMouse, f32, f32)> {
    use platform::SyntheticMouse;
    let (cmd, arg) = line.split_once(' ')?;
    let mut it = arg.split_whitespace();
    let action = match cmd {
        "move" => SyntheticMouse::Move,
        "wheel" => {
            let ticks = it.next_back()?.parse::<i16>().ok()?;
            // WM_MOUSEWHEEL represents the delta in a signed 16-bit word.
            if !matches!(ticks, -200..=-1 | 1..=200) {
                return None;
            }
            SyntheticMouse::Wheel(ticks)
        }
        "click" => SyntheticMouse::Click,
        "double-click" => SyntheticMouse::DoubleClick,
        "right-click" => SyntheticMouse::RightClick,
        "drag-start" => SyntheticMouse::DragStart,
        "drag-move" => SyntheticMouse::DragMove,
        "drag-end" => SyntheticMouse::DragEnd,
        _ => return None,
    };
    let x = it.next()?.parse::<f32>().ok()?;
    let y = it.next()?.parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && it.next().is_none()).then_some((action, x, y))
}

fn parse_window_frame(raw: &str) -> Option<WindowFrame> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" => Some(WindowFrame::Standard),
        "frameless" => Some(WindowFrame::Frameless),
        _ => None,
    }
}

fn parse_dock_style(raw: &str) -> Option<DockStyle> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" => Some(DockStyle::Standard),
        "floating" => Some(DockStyle::Floating),
        _ => None,
    }
}

fn window_frame_str(frame: WindowFrame) -> &'static str {
    match frame {
        WindowFrame::Standard => "standard",
        WindowFrame::Frameless => "frameless",
    }
}

fn dock_style_str(style: DockStyle) -> &'static str {
    match style {
        DockStyle::Standard => "standard",
        DockStyle::Floating => "floating",
    }
}

fn titlebar_mode_str(mode: TitlebarState) -> &'static str {
    match mode {
        TitlebarState::Docked => "docked",
        TitlebarState::OverlayHover => "overlay_hover",
        TitlebarState::Hidden => "hidden",
    }
}

fn normalize_debug_theme_arg(arg: &str) -> Option<String> {
    let clean = arg.trim();
    if clean.is_empty() {
        return None;
    }
    if clean.starts_with("plugin:")
        || BUILTIN_THEMES
            .iter()
            .any(|th| th.id.eq_ignore_ascii_case(clean))
    {
        return Some(clean.to_owned());
    }
    Some(format!("plugin:{clean}"))
}

fn to_debug_rect(rect: Option<Bounds<Pixels>>) -> Option<DebugRect> {
    let b = rect?;
    DebugRect::new(
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
    )
}

pub(super) fn json_bounds(rect: Option<Bounds<Pixels>>) -> String {
    debug_json_rect(to_debug_rect(rect))
}

fn to_plugin_buttons<'a>(buttons: &'a [PluginButtonProbe]) -> Vec<DebugToolbarButtonJson<'a>> {
    buttons
        .iter()
        .map(|button| DebugToolbarButtonJson {
            plugin_id: &button.plugin_id,
            id: &button.id,
            action_id: &button.action_id,
            bounds: to_debug_rect(Some(button.bounds)),
        })
        .collect()
}

struct UiJsonInput<'a> {
    theme_id: &'a str,
    ui_size: iris_core::settings::UiSize,
    active_plugin_theme_loaded: bool,
    shell: EffectiveShellConfig,
    titlebar_mode: TitlebarState,
    titlebar_visible: bool,
    viewport_drag_window: bool,
    effective_sidebar_width: f32,
    directory_open: bool,
    dock_visible: bool,
    chrome_visible: bool,
    consent_open: bool,
    installed_plugins: &'a [String],
    renders: u64,
    window_w: f32,
    window_h: f32,
    tokens: ThemeTokens,
    bounds_settings: Option<Bounds<Pixels>>,
    bounds_frame_toggle: Option<Bounds<Pixels>>,
    bounds_presets: Option<Bounds<Pixels>>,
    bounds_sidebar_toggle: Option<Bounds<Pixels>>,
    bounds_dock: Option<Bounds<Pixels>>,
    bounds_more_menu: Option<Bounds<Pixels>>,
    bounds_plugin_overflow: Option<Bounds<Pixels>>,
    bounds_info: Option<Bounds<Pixels>>,
    bounds_app_menu: Option<Bounds<Pixels>>,
    toolbar_total: usize,
    toolbar_visible: usize,
    toolbar_inline: bool,
    toolbar_buttons: &'a [PluginButtonProbe],
    toolbar_overflow_buttons: &'a [PluginButtonProbe],
    status_total: usize,
    status_visible: usize,
    status_buttons: &'a [PluginButtonProbe],
    overlay_nodes: usize,
    timed_cues: usize,
}

fn format_ui_json(input: &UiJsonInput<'_>) -> String {
    let public_theme_id = input
        .theme_id
        .strip_prefix("plugin:")
        .unwrap_or(input.theme_id);
    let t = input.tokens;
    let s = input.shell;
    DebugUiJson {
        theme_id: public_theme_id,
        active_plugin_theme_loaded: input.active_plugin_theme_loaded,
        window_frame: window_frame_str(s.frame),
        dock_style: dock_style_str(s.dock_style),
        directory_open: input.directory_open,
        dock_visible: input.dock_visible,
        chrome_visible: input.chrome_visible,
        consent_open: input.consent_open,
        installed_plugins: input.installed_plugins,
        renders: input.renders,
        window: DebugWindowSize {
            w: input.window_w,
            h: input.window_h,
        },
        shell: DebugShellJson {
            frameless: s.frame == WindowFrame::Frameless,
            titlebar_mode: titlebar_mode_str(input.titlebar_mode),
            titlebar_visible: input.titlebar_visible,
            hide_dividers: s.hide_dividers,
            viewport_drag_window: input.viewport_drag_window,
            fit_window_to_video: s.fit_window_to_video,
            effective_sidebar_width: input.effective_sidebar_width,
            floating_dock_max_width: s.floating_dock_max_width.filter(|v| v.is_finite()),
            dock_margin: s.dock_margin.filter(|v| v.is_finite()),
        },
        colors: DebugColorsJson {
            window_bg: rgba_to_hex(t.window_bg),
            dock_bg: rgba_to_hex(t.dock_bg),
            text: rgba_to_hex(t.text),
            text_muted: rgba_to_hex(t.text_muted),
            text_dim: rgba_to_hex(t.text_dim),
            text_faint: rgba_to_hex(t.text_faint),
            accent: rgba_to_hex(t.accent),
            accent_text: rgba_to_hex(t.accent_text),
            danger: rgba_to_hex(t.danger),
            line: rgba_to_hex(t.line),
            line_strong: rgba_to_hex(t.line_strong),
        },
        bounds: DebugBoundsJson {
            settings: to_debug_rect(input.bounds_settings),
            frame_toggle: to_debug_rect(input.bounds_frame_toggle),
            presets: to_debug_rect(input.bounds_presets),
            sidebar_toggle: to_debug_rect(input.bounds_sidebar_toggle),
            dock: to_debug_rect(input.bounds_dock),
            more_menu: to_debug_rect(input.bounds_more_menu),
            plugin_overflow: to_debug_rect(input.bounds_plugin_overflow),
            info: to_debug_rect(input.bounds_info),
            app_menu: to_debug_rect(input.bounds_app_menu),
        },
        plugins: DebugPluginsJson {
            toolbar_total: input.toolbar_total,
            toolbar_visible: input.toolbar_visible,
            toolbar_inline: input.toolbar_inline,
            toolbar_buttons: to_plugin_buttons(input.toolbar_buttons),
            toolbar_overflow_buttons: to_plugin_buttons(input.toolbar_overflow_buttons),
            status_total: input.status_total,
            status_visible: input.status_visible,
            status_buttons: to_plugin_buttons(input.status_buttons),
            overlay_nodes: input.overlay_nodes,
            timed_cues: input.timed_cues,
        },
        ui_size: input.ui_size.as_str(),
        layout_scale: input.ui_size.layout_scale(),
        sizes: DebugSizesJson {
            text_xs: f32::from(t.text_xs),
            text_sm: f32::from(t.text_sm),
            text_md: f32::from(t.text_md),
            text_lg: f32::from(t.text_lg),
            icon_sm: f32::from(t.icon_sm),
            icon_md: f32::from(t.icon_md),
            icon_lg: f32::from(t.icon_lg),
            control_h_sm: f32::from(t.control_h_sm),
            control_h_md: f32::from(t.control_h_md),
            row_h: f32::from(t.row_h),
            dock_h: f32::from(t.dock_h),
            titlebar_h: f32::from(t.titlebar_h),
        },
    }
    .to_json_string()
}

impl WindowShell {
    pub(super) fn debug_command(
        &mut self,
        line: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut parts = line.splitn(2, ' ');
        let disposable_profile =
            || platform::is_disposable_devtools_profile(|key| std::env::var_os(key).is_some());
        let (cmd, arg) = (
            parts.next().unwrap_or(""),
            parts.next().unwrap_or("").trim(),
        );
        match cmd {
            "preview" => {
                let state = self.preview_command(arg, window, cx);
                eprintln!("[iris/control] preview {state}");
            }
            // Exercise our release handler directly without synthesizing OS input
            // (avoiding re-entrant `window.dispatch_event` while `WindowShell` is borrowed).
            "key-up" => match gpui::Keystroke::parse_with_os(arg, cx.platform_info().os) {
                Ok(keystroke) => {
                    self.handle_root_key_up(&gpui::KeyUpEvent { keystroke }, window, cx);
                    eprintln!("[iris/control] key-up ok");
                }
                Err(_) => eprintln!("[iris/control] key-up invalid"),
            },
            "perf-start" => {
                self.render_probe = Some(Default::default());
                cx.notify();
                eprintln!("[iris/control] perf-start ok");
            }
            "perf-json" => match &self.render_probe {
                Some(probe) => eprintln!("[iris/control] perf {}", probe.borrow().json()),
                None => eprintln!("[iris/control] perf null"),
            },
            "window-visibility" => {
                eprintln!(
                    "[iris/control] window-visibility {}",
                    platform::window_visibility(window)
                );
            }
            "close-window" => {
                self.close_window(window, cx);
                eprintln!("[iris/control] close-window ok");
            }
            "snap" => {
                platform::snapshot_window(window, Path::new(arg), |path, result| match result {
                    Ok(()) => eprintln!("[iris/control] snap {} ok", path.display()),
                    Err(e) => eprintln!("[iris/control] snap failed: {e:#}"),
                })
            }
            "resize" => {
                let mut it = arg.split_whitespace().filter_map(|s| s.parse::<f32>().ok());
                if let (Some(w), Some(h)) = (it.next(), it.next()) {
                    window.resize(size(px(w), px(h)));
                    eprintln!("[iris/control] resize {w}x{h}");
                }
            }
            "open" => self.open_path(Path::new(arg), cx),
            "scroll-info-end" => {
                if self.overlays.info_open {
                    let scroll = &self.overlays.info_scroll;
                    scroll.set_offset(gpui::point(px(0.), -scroll.max_offset().y));
                    self.notify_ui(cx);
                }
                eprintln!("[iris/control] scroll-info-end {}", self.overlays.info_open);
            }
            "sidebar" => {
                let (mode, page) = match arg {
                    "playlist" => (SidebarMode::Playlist, None),
                    "browse" => (SidebarMode::Browse, None),
                    "home" => (SidebarMode::Browse, Some(super::state::BrowsePage::Home)),
                    _ => {
                        eprintln!("[iris/control] sidebar: expected playlist|browse|home");
                        return;
                    }
                };
                match page {
                    Some(page) => self.show_browse_page(page, cx),
                    None => self.set_sidebar_mode(mode, cx),
                }
                eprintln!("[iris/control] sidebar {arg}");
            }
            "filter" => {
                let applied = self.app.debug_apply_filter(arg);
                self.sync_favorite_scan_handle();
                self.scan_visible_favorites(cx);
                eprintln!("[iris/control] filter {:?}", applied);
                self.notify_ui(cx);
            }
            "state" => {
                let snap = self.app.debug_state_snapshot();
                let vp_size = window.viewport_size();
                eprintln!(
                    "[iris/control] state pos={:.2} dur={:.2} paused={} vol={} muted={} speed={:.2} loop={} on_eof={} aspect={:?} sub_delay={:.1} video={:?} hwdec={} dir={} dir_w={:.0} side={:?} popup={} settings={} info={} popover={:?} chrome={} fullscreen={} video_rect={:?} dock={:?} filter={:?} favorite={} renders={} win=({:.1},{:.1}) capture={} visibility={}",
                    snap.time_pos,
                    snap.duration,
                    snap.paused,
                    snap.volume,
                    snap.muted,
                    snap.speed,
                    snap.loop_file,
                    snap.on_eof.wire_name(),
                    snap.aspect,
                    snap.sub_delay,
                    snap.video_size,
                    snap.hwdec,
                    snap.directory_open,
                    snap.directory_width,
                    snap.directory_side,
                    self.overlays.dir_popup.is_open(),
                    self.overlays.settings_open,
                    self.overlays.info_open,
                    self.overlays.popover,
                    self.chrome.dock_revealed,
                    window.is_fullscreen(),
                    self.active().probe.get().rect.map(|r| r.0),
                    self.chrome.probes.dock_bounds.get().map(|b| (
                        b.origin.x,
                        b.origin.y,
                        b.size.width,
                        b.size.height
                    )),
                    snap.filter,
                    snap.favorite,
                    self.chrome.render.render_count(),
                    f32::from(vp_size.width),
                    f32::from(vp_size.height),
                    platform::snapshot_backend(),
                    platform::window_visibility(window),
                );
            }
            "gallery" => {
                eprintln!("[iris/control] gallery {}", self.gallery_debug());
            }
            "ui" => {
                let snap = self.app.debug_ui_snapshot();
                let shell = self.effective_shell_config();
                eprintln!(
                    "[iris/control] ui frame={:?} dock_style={:?} tb_mode={:?} hide_div={} dir_open={} seek_step={:.1} top={} filmstrip={} thumbs={} sb_mode={:?} rows={} queue={} search_open={} search_q={:?} palette={} palette_q={:?} scheme={:?} theme={} tb_hover={} ctx_menu={} modal={} consent={} sources={} osd={:?} toast={:?}",
                    snap.window_frame,
                    snap.dock_style,
                    self.shell_presentation().titlebar,
                    shell.hide_dividers,
                    snap.directory_open,
                    snap.seek_step,
                    snap.always_on_top,
                    snap.photo_filmstrip,
                    self.catalog_ui.thumbs.len(),
                    snap.sidebar_mode,
                    snap.rows_len,
                    snap.queue_len,
                    self.text_inputs.search_open,
                    self.text_inputs.search_input.text(),
                    self.overlays.palette_open,
                    self.text_inputs.palette_input.text(),
                    snap.keymap_scheme,
                    snap.theme_id,
                    self.chrome.titlebar_hover,
                    self.overlays.context_menu.is_some(),
                    snap.modal_open,
                    snap.consent_open,
                    snap.sources_len,
                    self.chrome.feedback.osd(),
                    self.chrome.feedback.toast(),
                );
            }
            #[cfg(feature = "devtools")]
            "photo-transfer" => {
                use crate::platform::photo_transfer::Target;
                if !matches!(Target::resolve(), Some(Target::Isolated { .. })) {
                    eprintln!("[iris/control] photo-transfer null");
                    return;
                }
                eprintln!(
                    r#"[iris/control] photo-transfer {{"debug":{},"active":{},"focus":"{}","rendered_menu":{},"copy":{},"export":{}}}"#,
                    cfg!(debug_assertions),
                    window.is_window_active(),
                    self.focused_transfer_action(window, cx),
                    self.chrome.render.context_menu_scene.get(),
                    self.can_copy_photo(),
                    self.can_export_photos()
                );
            }
            "photo-background" => {
                use iris_core::photo::PhotoBackground;
                let mode = match arg {
                    "dark" => PhotoBackground::Dark,
                    "light" => PhotoBackground::Light,
                    "checker" => PhotoBackground::Checker,
                    _ => {
                        eprintln!("[iris/control] photo-background invalid");
                        return;
                    }
                };
                if self.set_photo_background(mode, cx) {
                    eprintln!("[iris/control] photo-background ok");
                } else {
                    eprintln!("[iris/control] photo-background unavailable");
                }
            }
            "photo-path-matches" => {
                let path = Path::new(arg);
                if !path.is_absolute() || self.settings().privacy_mode || !self.photo_ready() {
                    eprintln!("[iris/control] photo-path-matches false");
                    return;
                }
                let current = self.playback_view().current_media_uri();
                let expected = iris_core::media_uri::MediaUri::from(path);
                if current.as_ref() == Some(&expected) {
                    eprintln!("[iris/control] photo-path-matches true");
                    return;
                }
                // Match the identity committed by prepare(), including a
                // required Windows verbatim prefix for long paths. Compare
                // the snapshot at command time, without I/O on the UI thread.
                let path = path.to_owned();
                cx.background_executor()
                    .spawn(async move {
                        let resolved = iris_core::library::safe_resolve_path(&path);
                        let matches =
                            current == Some(iris_core::media_uri::MediaUri::from(resolved));
                        eprintln!("[iris/control] photo-path-matches {matches}");
                    })
                    .detach();
            }
            "interaction" => {
                // Do not dump media paths, clipboard data or user-entered text.
                let (epoch, buckets, thumbnails) = self.video_preview.debug_cache_state();
                let image = self.active().image;
                let width_index = self
                    .photo_width_menu_index()
                    .map_or_else(|| "null".into(), |n| n.to_string());
                let scroll_y = if image.fits_width()
                    && self.photo_ready()
                    && !self.settings().privacy_mode
                    && self.playback_view().may_share_current_identity()
                {
                    let (viewport, media) = self.image_geometry();
                    let height = image.displayed(viewport, media)[1];
                    let extent = (height - viewport[1]).max(0.);
                    let offset = (extent * 0.5 - image.pan[1] * height).clamp(0., extent);
                    format!("[{offset:.3},{extent:.3}]")
                } else {
                    "null".into()
                };
                let zoom_label =
                    if self.playback_view().kind() == Some(iris_core::library::Kind::Photo) {
                        debug_json_string(&self.photo_zoom_label(f64::from(window.scale_factor())))
                    } else {
                        "null".to_owned()
                    };
                let painted = self
                    .chrome
                    .probes
                    .preview_painted
                    .get()
                    .map(|(id, sec)| format!("{{\"bucket\":{sec},\"id\":{}}}", id.0));
                let wb = self.app.workbench();
                let sort = self
                    .catalog()
                    .active_sort()
                    .map_or_else(String::new, |(by, order)| format!("{by:?}-{order:?}"));
                let culling = if self.app.can_cull_photos() && !self.media_load_pending() {
                    let controls = self
                        .chrome
                        .probes
                        .photo_buttons
                        .borrow()
                        .iter()
                        .map(|(kind, index, rect)| {
                            format!(r#""{kind}-{index}":{}"#, json_bounds(Some(*rect)))
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    format!(
                        r#"{{"busy":{},"auto":{},"filter":{},"matches":{},"undo":{},"redo":{},"controls":{{{controls}}}}}"#,
                        self.plugins().host_annotation_in_flight(),
                        self.app.photo_auto_advance(),
                        self.catalog().photo_filter().active(),
                        self.app.matching_photo_count(),
                        self.app
                            .can_replay_photo_edit(iris_app::PhotoHistoryAction::Undo),
                        self.app
                            .can_replay_photo_edit(iris_app::PhotoHistoryAction::Redo),
                    )
                } else {
                    "null".to_owned()
                };
                let covers = self
                    .chrome
                    .probes
                    .directory_covers
                    .borrow()
                    .iter()
                    .map(|(row, id)| format!("[{row},{id}]"))
                    .collect::<Vec<_>>()
                    .join(",");
                eprintln!(
                    concat!(
                        "[iris/control] interaction {{\"window_id\":{},\"viewport_focus\":{},",
                        "\"search_focus\":{},\"overlay_focus\":{},\"form_focus\":{},",
                        "\"add_source\":{},\"focused_form\":{},",
                        "\"dialog_open\":{},\"context_menu_scene\":{},",
                        "\"palette_open\":{},\"palette_focus\":{},\"query_chars\":{},",
                        "\"pause_dispatches\":{},\"privacy\":{},\"save_pending\":{},",
                        "\"timeline_activity\":{{\"held\":{},\"drag_moves\":{},",
                        "\"exact\":{},\"fast\":{},\"previews\":{}}},",
                        "\"write_blocked\":{},\"preview_epoch\":{},\"hover_buckets\":{:?},",
                        "\"video_thumbnails\":{},\"photo_thumbnails\":{},\"media_ready\":{},{}, ",
                        "\"photo_zoom\":{},\"photo_zoom_label\":{},\"filmstrip\":{},\"slideshow\":{},\"photo_shuffled\":{},",
                        "\"photo_width_index\":{},\"photo_fit_width\":{},\"photo_scroll_y\":{},",
                        "\"photo_sort_button\":{},\"photo_sort\":\"{}\",\"photo_sorting\":{},",
                        "\"directory_covers\":[{}],\"photo_culling\":{},\"retry_settings\":{},",
                        "\"painted_preview\":{},\"timeline\":{}}}"
                    ),
                    self.window_id,
                    self.focus.is_focused(window),
                    self.text_inputs.search_focus.is_focused(window),
                    self.text_inputs.overlay_focus.is_focused(window),
                    self.text_inputs.form_focus.is_focused(window),
                    json_bounds(self.chrome.probes.add_source.get()),
                    json_bounds(self.text_inputs.focused_form_bounds(window)),
                    self.overlays.dialog.is_some(),
                    self.chrome.render.context_menu_scene.get(),
                    self.overlays.palette_open,
                    self.text_inputs.palette_focus.is_focused(window),
                    self.text_inputs.palette_input.text().chars().count(),
                    self.pause_dispatches,
                    self.settings().privacy_mode,
                    wb.settings_save_pending(),
                    self.chrome.scrub.seeking,
                    self.timeline_activity.drag_moves,
                    self.timeline_activity.exact,
                    self.timeline_activity.fast,
                    self.timeline_activity.previews,
                    wb.is_settings_write_blocked(),
                    epoch,
                    buckets,
                    thumbnails,
                    self.catalog_ui.thumbs.len(),
                    if self.photo_open_failed() {
                        false
                    } else if self.playback_view().kind() == Some(iris_core::library::Kind::Photo) {
                        self.photo_ready()
                    } else {
                        !self.media_load_pending()
                            && self.playback_view().state().loaded
                            && !self.playback_view().is_failed()
                    },
                    self.photo_debug_fields(),
                    json_bounds(self.chrome.probes.anchor_photo_zoom.get()),
                    zoom_label,
                    json_bounds(self.chrome.probes.filmstrip_bounds.get()),
                    self.catalog_ui.slideshow.is_active(),
                    self.catalog_ui.slideshow.shuffled(),
                    width_index,
                    image.fits_width(),
                    scroll_y,
                    json_bounds(self.chrome.probes.photo_sort.get()),
                    sort,
                    self.catalog_ui.capture_sort.is_some(),
                    covers,
                    culling,
                    json_bounds(self.chrome.probes.retry_settings.get()),
                    painted.as_deref().unwrap_or("null"),
                    json_bounds(self.chrome.probes.progress_bounds.get()),
                );
            }
            "ui_json" => {
                let snap = self.app.debug_ui_snapshot();
                let shell = self.effective_shell_config();
                let pres = self.shell_presentation();
                let vp_size = window.viewport_size();
                let tokens = ThemeTokens::of(cx);
                let probes = &self.chrome.probes;
                let toolbar_total = self.visible_toolbar_buttons().len();
                let status_total = self.visible_status_badges().len();
                let overlay_nodes = self.plugins().overlay_nodes().count();
                let timed_cues = self.plugins().overlay_frame().map_or(0, |f| f.cues.len());
                let dock_visible = self.dock_is_visible();
                let layout = self
                    .current_dock_visibility(window)
                    .filter(|_| dock_visible);
                let toolbar_inline = layout.and_then(|v| v.toolbar_inline);
                let json = format_ui_json(&UiJsonInput {
                    theme_id: snap.theme_id,
                    ui_size: self.settings().ui_size,
                    active_plugin_theme_loaded: snap.active_plugin_theme_loaded,
                    shell,
                    titlebar_mode: pres.titlebar,
                    titlebar_visible: self.titlebar_visible(),
                    viewport_drag_window: pres.viewport_drag_window,
                    effective_sidebar_width: self
                        .effective_sidebar_content_width(f32::from(vp_size.width)),
                    directory_open: snap.directory_open,
                    dock_visible,
                    chrome_visible: self.chrome.dock_revealed,
                    consent_open: snap.consent_open,
                    installed_plugins: &snap.installed_plugins,
                    renders: self.chrome.render.render_count(),
                    window_w: f32::from(vp_size.width),
                    window_h: f32::from(vp_size.height),
                    tokens,
                    bounds_settings: probes.anchor_settings.get(),
                    bounds_sidebar_toggle: probes.anchor_sidebar_toggle.get(),
                    bounds_dock: probes.dock_bounds.get(),
                    bounds_more_menu: probes.anchor_more.get(),
                    bounds_plugin_overflow: probes.anchor_plugin_overflow.get(),
                    bounds_info: probes.info_bounds.get(),
                    bounds_app_menu: probes.anchor_titlebar_app_menu.get(),
                    bounds_frame_toggle: probes.anchor_frame_toggle.get(),
                    bounds_presets: probes.anchor_presets.get(),
                    toolbar_total,
                    toolbar_inline: toolbar_inline.is_some(),
                    toolbar_visible: toolbar_inline.unwrap_or_default(),
                    status_visible: layout.and_then(|v| v.status_inline).unwrap_or_default(),
                    toolbar_buttons: &probes.toolbar_buttons.borrow(),
                    toolbar_overflow_buttons: &probes.toolbar_overflow_buttons.borrow(),
                    status_total,
                    status_buttons: &probes.status_buttons.borrow(),
                    overlay_nodes,
                    timed_cues,
                });
                eprintln!("[iris/control] ui_json {json}");
            }
            "set_theme" => {
                let Some(target) = normalize_debug_theme_arg(arg) else {
                    eprintln!("[iris/control] set_theme failed: missing theme id");
                    return;
                };
                match self.app.set_theme_id(&target) {
                    Ok(wb) => {
                        self.apply_workbench_changes(wb, Some(window), cx);
                        eprintln!("[iris/control] set_theme {arg} ok");
                    }
                    Err(err) => {
                        eprintln!(
                            "[iris/control] set_theme {arg} failed: {:?} {}",
                            err.code, err.message
                        );
                    }
                }
            }
            "set_window_frame" => match parse_window_frame(arg) {
                Some(frame) => {
                    self.set_window_frame_pref(frame, Some(window), cx);
                    eprintln!("[iris/control] set_window_frame {arg} ok");
                }
                None => {
                    eprintln!("[iris/control] set_window_frame {arg} failed: invalid frame");
                }
            },
            "set_dock_style" => match parse_dock_style(arg) {
                Some(style) => {
                    self.set_dock_style_pref(style, Some(window), cx);
                    eprintln!("[iris/control] set_dock_style {arg} ok");
                }
                None => {
                    eprintln!("[iris/control] set_dock_style {arg} failed: invalid dock style");
                }
            },
            "get" => match self.app.debug_mpv_property(arg) {
                Ok(v) => eprintln!("[iris/control] get {arg} = {v}"),
                Err(e) => eprintln!("[iris/control] get {arg} failed: {e}"),
            },
            "mpv" => {
                let args: Vec<&str> = arg.split_whitespace().collect();
                match self.app.debug_mpv_command(&args) {
                    Ok(()) => eprintln!("[iris/control] mpv {arg} ok"),
                    Err(e) => eprintln!("[iris/control] mpv {arg} failed: {e}"),
                }
            }
            "sim_device_reset" => {
                if let Some(v) = self.active().video.borrow().as_ref() {
                    if v.debug_force_device_reset() {
                        eprintln!("[iris/control] sim_device_reset ok");
                    } else {
                        eprintln!("[iris/control] sim_device_reset unsupported");
                    }
                }
            }
            "refresh-plugin-modal" => {
                // Replay the modal invalidation delivered by plugin discovery
                // through the same focus and input reconciliation as a poll.
                self.app.mark_plugin_modal_focus_pending();
                let mut out = iris_app::PluginBatchOutcome::default();
                out.dirty_slots.modal = true;
                out.domain.modal_changed = true;
                self.apply_plugin_outcome(out, Some(window), cx);
                let consumed = !self.plugins().modal().focus_pending();
                eprintln!("[iris/control] refresh-plugin-modal {consumed}");
            }
            "safe-disable-plugin" if disposable_profile() && self.app.is_safe_mode() => {
                let installed = self
                    .app
                    .safe_mode_inventory()
                    .plugins
                    .iter()
                    .any(|p| p.plugin_id == arg);
                let ok = installed && self.app.safe_mode_disable_plugin(arg).is_ok();
                eprintln!("[iris/control] safe-disable-plugin {ok}");
            }
            "plugin-photo-trigger" if disposable_profile() => {
                // Exercise the same session-scoped opt-in as the settings chip.
                let session = self.plugins().window();
                let ok = session
                    .list()
                    .iter()
                    .find(|info| info.id == arg && info.allows_media_trigger())
                    .and_then(|info| info.installed.as_ref())
                    .is_some_and(|installed| {
                        session
                            .set_media_trigger(
                                arg,
                                &installed.installation_id,
                                installed.digest,
                                Some(iris_api::MediaKind::Photo),
                            )
                            .is_ok()
                    });
                eprintln!("[iris/control] plugin-photo-trigger {ok}");
            }
            "plugin-lifecycle" => {
                let counts = self.app.plugin_lifecycle_telemetry();
                let reason = self.app.launch_mode().safe_mode_reason();
                eprintln!(
                    "[iris/control] plugin-lifecycle {reason:?} {} {} {} {} {} {} {}",
                    counts.safe_mode_active,
                    counts.discovered_count,
                    counts.wasm_compiles,
                    counts.wasm_instantiations,
                    counts.guest_entry_calls,
                    counts.active_control_instances,
                    counts.standby_instances,
                );
            }
            "workbench-dial" => {
                let wb = self.app.active_custom_workbench();
                let preview = wb
                    .and_then(|wb| wb.dial.dragging())
                    .map_or(-1.0, |d| d.preview_ratio);
                let [x, y, r, start, sweep] = wb
                    .and_then(|_| self.workbench_ui.arc_geometry.get())
                    .unwrap_or_default();
                eprintln!(
                    "[iris/control] workbench-dial {} {preview} {x} {y} {r} {start} {sweep}",
                    self.workbench_ui.seek_dispatches
                );
            }
            "workbench" => {
                // Route through the real modal and action checks. The harness must
                // approve a new installation using a separate interactive key event.
                match arg.split_once(' ') {
                    Some(("open", id)) if !self.has_active_modal() => {
                        self.open_custom_workbench_from_ui(id, window, cx);
                    }
                    Some(("aux", target)) => {
                        if let Some(wb) = self.app.active_custom_workbench() {
                            self.execute_workbench_action(
                                wb.workbench_instance_id,
                                iris_api::ViewAction::OpenAuxiliary,
                                Some(target),
                                None,
                                window,
                                cx,
                            );
                        }
                    }
                    None if arg == "exit" => {
                        self.dispatch_action_id("exit_custom_workbench", window, cx);
                    }
                    _ => {}
                }
                let active = self
                    .app
                    .active_custom_workbench()
                    .map_or("-", |wb| wb.plugin_id.as_str());
                let consent = self.pending_workbench_consent.is_some();
                let windows = cx.windows().len();
                eprintln!("[iris/control] workbench {active} {consent} {windows}");
            }
            "plugin-start" => {
                // Exercise the same explicit per-window activation as plugin details.
                let result = self.app.activate_plugin(arg.trim());
                eprintln!("[iris/control] plugin-start {}", result.is_ok());
            }
            "plugin_dev_open" => {
                if arg.is_empty() {
                    eprintln!("[iris/control] plugin_dev_open failed: missing path");
                } else {
                    let (res, out) = self.app.plugin_dev_review_path(PathBuf::from(arg));
                    self.apply_plugin_outcome(out, None, cx);
                    match res {
                        Ok(id) => {
                            eprintln!("[iris/control] plugin_dev_open {arg} ok review={}", id.0)
                        }
                        Err(e) => eprintln!("[iris/control] plugin_dev_open {arg} failed: {e:?}"),
                    }
                }
            }
            "plugin_reload" => {
                let mut it = arg.splitn(2, char::is_whitespace);
                let plugin_id = it.next().unwrap_or("").trim();
                let path = it
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                if plugin_id.is_empty() {
                    eprintln!("[iris/control] plugin_reload failed: missing plugin_id");
                } else {
                    self.plugin_ui.inline_svgs.evict_owner(plugin_id);
                    let (res, out) = self.app.plugin_dev_reload(plugin_id, path);
                    self.apply_plugin_outcome(out, Some(window), cx);
                    match res {
                        Ok(()) => eprintln!("[iris/control] plugin_reload {plugin_id} ok"),
                        Err(e) => {
                            eprintln!("[iris/control] plugin_reload {plugin_id} failed: {e:?}")
                        }
                    }
                }
            }
            "quit" => cx.quit(),
            _ => eprintln!("[iris/control] unknown command: {line}"),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pointer_gestures_require_exactly_two_finite_coordinates() {
        use super::parse_mouse_command;
        use crate::platform::SyntheticMouse;
        for (name, action) in [
            ("move", SyntheticMouse::Move),
            ("click", SyntheticMouse::Click),
            ("double-click", SyntheticMouse::DoubleClick),
            ("right-click", SyntheticMouse::RightClick),
            ("drag-start", SyntheticMouse::DragStart),
            ("drag-move", SyntheticMouse::DragMove),
            ("drag-end", SyntheticMouse::DragEnd),
        ] {
            let input = format!("{name} 1.25 -2");
            assert_eq!(parse_mouse_command(&input), Some((action, 1.25, -2.)));
        }
        for n in [-200, -1, 1, 200] {
            let input = format!("wheel 150.5 280 {n}");
            assert_eq!(
                parse_mouse_command(&input),
                Some((SyntheticMouse::Wheel(n), 150.5, 280.))
            );
        }
        for invalid in [
            "wheel 12 20",
            "wheel nan 20 1",
            "wheel 12 20 1.5",
            "wheel 12 20 -201",
            "wheel 12 20 201",
            "wheel 12 20 0",
            "wheel 12 20 1 extra",
            "click NaN 1",
            "move 2 inf",
            "double-click 5",
            "click x 1 2",
            "right-click 1 2 3",
            "drag-start -inf 1",
            "drag-move 1",
            "drag-end 0 0 extra",
            "bogus 0 1",
        ] {
            assert!(parse_mouse_command(invalid).is_none());
        }
    }

    use gpui::{Bounds, point, px, size};
    use iris_app::EffectiveShellConfig;
    use iris_core::settings::{DockStyle, WindowFrame};

    use super::super::chrome::TitlebarState;
    use super::{
        UiJsonInput, format_ui_json, normalize_debug_theme_arg, parse_dock_style,
        parse_window_frame,
    };
    use crate::theme::ThemeTokens;

    #[test]
    fn render_probe_stops_requesting_frames_but_tracks_texture_retirement() {
        let mut probe = super::RenderProbe::default();
        let start = std::time::Instant::now();
        for index in 0..=180 {
            let now = start + std::time::Duration::from_millis(index * 16);
            assert_eq!(probe.sample(now, 3, 0), index < 180);
        }
        assert!(!probe.sample(start + std::time::Duration::from_secs(4), 1, 2));
        probe.drop_result(true);
        probe.drop_result(false);
        assert_eq!(probe.intervals_us, vec![16000; 180]);
        assert_eq!((probe.live, probe.peak), (1, 3));
        assert_eq!((probe.retired, probe.dropped, probe.errors), (2, 1, 1));
    }

    #[test]
    fn debug_theme_and_style_parsers_normalize_harness_arguments() {
        assert_eq!(
            normalize_debug_theme_arg("graphite").as_deref(),
            Some("graphite")
        );
        assert_eq!(
            normalize_debug_theme_arg("example.cinema-ui").as_deref(),
            Some("plugin:example.cinema-ui")
        );
        assert_eq!(
            normalize_debug_theme_arg("plugin:example.cinema-ui").as_deref(),
            Some("plugin:example.cinema-ui")
        );
        assert_eq!(normalize_debug_theme_arg("  "), None);
        assert_eq!(parse_window_frame("standard"), Some(WindowFrame::Standard));
        assert_eq!(
            parse_window_frame("frameless"),
            Some(WindowFrame::Frameless)
        );
        assert_eq!(parse_window_frame("bogus"), None);
        assert_eq!(parse_dock_style("standard"), Some(DockStyle::Standard));
        assert_eq!(parse_dock_style("floating"), Some(DockStyle::Floating));
        assert_eq!(parse_dock_style("dual_row"), None);
        assert_eq!(parse_dock_style("dual-row"), None);
        assert_eq!(parse_dock_style("bogus"), None);
    }

    #[test]
    fn toolbar_probes_keep_exact_width_and_expire_before_the_next_frame() {
        use super::super::chrome::{LayoutProbes, PluginButtonProbe};

        let probes = LayoutProbes::default();
        let bounds = Bounds::new(point(px(20.), px(32.)), size(px(1119.9999), px(28.)));
        assert!(super::json_bounds(Some(bounds)).contains("\"w\":1119.9999"));
        let invalid = Bounds::new(point(px(0.), px(0.)), size(px(f32::NAN), px(1.)));
        assert_eq!(super::json_bounds(Some(invalid)), "null");
        probes.anchor_plugin_overflow.set(Some(bounds));
        for group in [
            &probes.toolbar_buttons,
            &probes.toolbar_overflow_buttons,
            &probes.status_buttons,
        ] {
            group.borrow_mut().push(PluginButtonProbe {
                plugin_id: "example.test".into(),
                id: "button\"1".into(),
                action_id: "action\n1".into(),
                bounds,
            });
            let json = format_ui_json(&UiJsonInput {
                theme_id: "graphite",
                ui_size: iris_core::settings::UiSize::Standard,
                active_plugin_theme_loaded: false,
                shell: EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::Standard),
                titlebar_mode: TitlebarState::Docked,
                titlebar_visible: true,
                viewport_drag_window: false,
                effective_sidebar_width: 280.0,
                directory_open: false,
                dock_visible: true,
                chrome_visible: true,
                consent_open: false,
                installed_plugins: &[],
                renders: 1,
                window_w: 1280.0,
                window_h: 800.0,
                tokens: ThemeTokens::default(),
                bounds_settings: None,
                bounds_frame_toggle: None,
                bounds_presets: None,
                bounds_sidebar_toggle: None,
                bounds_dock: None,
                bounds_more_menu: None,
                bounds_plugin_overflow: None,
                bounds_info: None,
                bounds_app_menu: None,
                toolbar_total: 1,
                toolbar_visible: 1,
                toolbar_inline: true,
                toolbar_buttons: &group.borrow(),
                toolbar_overflow_buttons: &[],
                status_total: 0,
                status_visible: 0,
                status_buttons: &[],
                overlay_nodes: 0,
                timed_cues: 0,
            });
            assert!(json.contains(r#""id":"button\"1","action_id":"action\n1""#));
            assert!(json.contains("\"w\":1119.9999"));
            assert!(!json.contains('\n'));
        }
        probes.reset_frame_anchors();
        assert!(probes.anchor_plugin_overflow.get().is_none());
        assert!(probes.toolbar_buttons.borrow().is_empty());
        assert!(probes.toolbar_overflow_buttons.borrow().is_empty());
        assert!(probes.status_buttons.borrow().is_empty());
    }

    #[test]
    fn format_ui_json_emits_single_line_contract_payload_including_shell_state() {
        let json = format_ui_json(&UiJsonInput {
            theme_id: "plugin:example.cinema-ui",
            ui_size: iris_core::settings::UiSize::Standard,
            active_plugin_theme_loaded: true,
            shell: EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::Floating),
            titlebar_mode: TitlebarState::Docked,
            titlebar_visible: true,
            viewport_drag_window: false,
            bounds_frame_toggle: Some(Bounds::new(
                point(px(1368.), px(4.)),
                size(px(28.), px(28.)),
            )),
            bounds_presets: None,
            effective_sidebar_width: 280.0,
            directory_open: false,
            dock_visible: false,
            chrome_visible: true,
            consent_open: true,
            installed_plugins: &["example.cinema-ui".to_owned(), "iris.guides".to_owned()],
            renders: 7,
            window_w: 1440.0,
            window_h: 900.0,
            tokens: ThemeTokens::default(),
            bounds_settings: Some(Bounds::new(
                point(px(1400.), px(4.)),
                size(px(28.), px(28.)),
            )),
            bounds_sidebar_toggle: Some(Bounds::new(
                point(px(80.), px(4.)),
                size(px(28.), px(28.)),
            )),
            bounds_dock: None,
            bounds_more_menu: None,
            bounds_plugin_overflow: None,
            bounds_info: None,
            bounds_app_menu: None,
            toolbar_total: 6,
            toolbar_visible: 0,
            toolbar_inline: false,
            toolbar_buttons: &[],
            toolbar_overflow_buttons: &[],
            status_total: 2,
            status_visible: 0,
            status_buttons: &[],
            overlay_nodes: 3,
            timed_cues: 1,
        });
        assert!(!json.contains('\n'));
        assert!(!json.contains("\"sidebar_tabs\""));
        assert!(!json.contains("\"titlebar_hidden\""));
        assert!(!json.contains("\"dock_mode\""));
        assert!(json.contains("\"ui_size\":\"standard\""));
        assert!(json.contains("\"text_md\":13.0"));
        assert!(json.contains("\"icon_sm\":14.0"));
        assert!(json.contains("\"theme_id\":\"example.cinema-ui\""));
        assert!(json.contains("\"active_plugin_theme_loaded\":true"));
        assert!(json.contains("\"window_frame\":\"standard\""));
        assert!(json.contains("\"dock_style\":\"floating\""));
        assert!(json.contains("\"consent_open\":true"));
        assert!(json.contains("\"installed_plugins\":[\"example.cinema-ui\",\"iris.guides\"]"));
        assert!(json.contains("\"dock\":null"));
        assert!(
            json.contains("\"toolbar_total\":6,\"toolbar_visible\":0,\"toolbar_inline\":false")
        );
        assert!(json.contains("\"toolbar_buttons\":[],\"toolbar_overflow_buttons\":[]"));
        assert!(json.contains("\"layout_scale\":1.08333"));
        assert!(json.contains("\"frameless\":false"));
        assert!(json.contains("\"titlebar_mode\":\"docked\""));
        assert!(json.contains("\"titlebar_visible\":true"));
        assert!(json.contains("\"viewport_drag_window\":false"));

        let min_json = format_ui_json(&UiJsonInput {
            theme_id: "graphite",
            ui_size: iris_core::settings::UiSize::Standard,
            active_plugin_theme_loaded: false,
            shell: EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Standard),
            titlebar_mode: TitlebarState::OverlayHover,
            titlebar_visible: false,
            viewport_drag_window: true,
            bounds_frame_toggle: None,
            bounds_presets: None,
            effective_sidebar_width: 240.0,
            directory_open: false,
            dock_visible: false,
            chrome_visible: false,
            consent_open: false,
            installed_plugins: &[],
            renders: 9,
            window_w: 1280.0,
            window_h: 800.0,
            tokens: ThemeTokens::default(),
            bounds_settings: None,
            bounds_sidebar_toggle: None,
            bounds_dock: None,
            bounds_more_menu: None,
            bounds_plugin_overflow: None,
            bounds_info: None,
            bounds_app_menu: None,
            toolbar_total: 0,
            toolbar_visible: 0,
            toolbar_inline: false,
            toolbar_buttons: &[],
            toolbar_overflow_buttons: &[],
            status_total: 0,
            status_visible: 0,
            status_buttons: &[],
            overlay_nodes: 0,
            timed_cues: 0,
        });
        assert!(!min_json.contains('\n'));
        assert!(!min_json.contains("\"sidebar_tabs\""));
        assert!(!min_json.contains("\"titlebar_hidden\""));
        assert!(!min_json.contains("\"dock_mode\""));
        assert!(min_json.contains("\"active_plugin_theme_loaded\":false"));
        assert!(min_json.contains("\"consent_open\":false"));
        assert!(min_json.contains("\"installed_plugins\":[]"));
        assert!(min_json.contains("\"window_frame\":\"frameless\""));
        assert!(min_json.contains("\"dock_style\":\"standard\""));
        assert!(min_json.contains("\"frameless\":true"));
        assert!(min_json.contains("\"titlebar_mode\":\"overlay_hover\""));
        assert!(min_json.contains("\"titlebar_visible\":false"));
        assert!(min_json.contains("\"viewport_drag_window\":true"));
        assert!(min_json.contains("\"hide_dividers\":true"));
        assert!(min_json.contains("\"fit_window_to_video\":false"));
        assert!(min_json.contains("\"frame_toggle\":null"));
        assert!(min_json.contains("\"effective_sidebar_width\":240.0"));
        assert!(min_json.contains("\"app_menu\":null"));
    }
}
