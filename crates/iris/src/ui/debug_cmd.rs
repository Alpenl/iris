//! Handler for the local `IRIS_CONTROL` debug / devtools pipe commands,
//! delegating headless diagnostic snapshots & debug commands to [`iris_app::AppModel`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use gpui::{Bounds, Context, Pixels, Window, px, size};
use iris_core::catalog::SidebarMode;
use iris_core::settings::{ChromeStylePreference, ResolvedChromeStyle};

use super::WindowShell;
use super::controls::visible_toolbar_count;
use crate::platform;
use crate::theme::{BUILTIN_THEMES, ThemeTokens, rgba_to_hex};

pub(super) fn parse_mouse_command(line: &str) -> Option<(&str, f32, f32)> {
    let (cmd, arg) = line.split_once(' ')?;
    if cmd != "move" && cmd != "click" {
        return None;
    }
    let mut it = arg.split_whitespace().filter_map(|s| s.parse::<f32>().ok());
    Some((cmd, it.next()?, it.next()?))
}

fn parse_chrome_style_pref(raw: &str) -> Option<ChromeStylePreference> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" | "follow_theme" => Some(ChromeStylePreference::Auto),
        "standard" => Some(ChromeStylePreference::Standard),
        "floating" => Some(ChromeStylePreference::Floating),
        "dual_row" | "dual-row" => Some(ChromeStylePreference::DualRow),
        "minimal" => Some(ChromeStylePreference::Minimal),
        _ => None,
    }
}

fn chrome_style_pref_str(pref: ChromeStylePreference) -> &'static str {
    match pref {
        ChromeStylePreference::Auto => "auto",
        ChromeStylePreference::Standard => "standard",
        ChromeStylePreference::Floating => "floating",
        ChromeStylePreference::DualRow => "dual_row",
        ChromeStylePreference::Minimal => "minimal",
    }
}

fn resolved_chrome_style_str(style: ResolvedChromeStyle) -> &'static str {
    match style {
        ResolvedChromeStyle::Standard => "standard",
        ResolvedChromeStyle::Floating => "floating",
        ResolvedChromeStyle::DualRow => "dual_row",
        ResolvedChromeStyle::Minimal => "minimal",
    }
}

fn sidebar_mode_str(mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Files => "files",
        SidebarMode::Sources => "sources",
        SidebarMode::Queue => "queue",
        SidebarMode::Plugins => "plugins",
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

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_bounds(rect: Option<Bounds<Pixels>>) -> String {
    match rect {
        Some(b) => format!(
            "{{\"x\":{:.2},\"y\":{:.2},\"w\":{:.2},\"h\":{:.2}}}",
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
        ),
        None => "null".to_owned(),
    }
}

struct UiJsonInput<'a> {
    theme_id: &'a str,
    chrome_style_pref: ChromeStylePreference,
    effective_chrome_style: ResolvedChromeStyle,
    directory_open: bool,
    sidebar_tabs: &'a [SidebarMode],
    dock_visible: bool,
    chrome_visible: bool,
    renders: u64,
    window_w: f32,
    window_h: f32,
    tokens: ThemeTokens,
    bounds_settings: Option<Bounds<Pixels>>,
    bounds_sidebar_toggle: Option<Bounds<Pixels>>,
    bounds_dock: Option<Bounds<Pixels>>,
    bounds_more_menu: Option<Bounds<Pixels>>,
    toolbar_total: usize,
    toolbar_visible: usize,
    status_total: usize,
    overlay_nodes: usize,
    timed_cues: usize,
}

fn format_ui_json(input: &UiJsonInput<'_>) -> String {
    let public_theme_id = input
        .theme_id
        .strip_prefix("plugin:")
        .unwrap_or(input.theme_id);
    let tabs_json = input
        .sidebar_tabs
        .iter()
        .map(|tab| json_escape(sidebar_mode_str(*tab)))
        .collect::<Vec<_>>()
        .join(",");
    let t = input.tokens;
    format!(
        "{{\"theme_id\":{},\"chrome_style_pref\":{},\"effective_chrome_style\":{},\"directory_open\":{},\"sidebar_tabs\":[{}],\"dock_visible\":{},\"chrome_visible\":{},\"renders\":{},\"window\":{{\"w\":{:.2},\"h\":{:.2}}},\"colors\":{{\"window_bg\":{},\"dock_bg\":{},\"text\":{},\"text_muted\":{},\"text_dim\":{},\"text_faint\":{},\"accent\":{},\"danger\":{}}},\"bounds\":{{\"settings\":{},\"sidebar_toggle\":{},\"dock\":{},\"more_menu\":{}}},\"plugins\":{{\"toolbar_total\":{},\"toolbar_visible\":{},\"status_total\":{},\"overlay_nodes\":{},\"timed_cues\":{}}}}}",
        json_escape(public_theme_id),
        json_escape(chrome_style_pref_str(input.chrome_style_pref)),
        json_escape(resolved_chrome_style_str(input.effective_chrome_style)),
        input.directory_open,
        tabs_json,
        input.dock_visible,
        input.chrome_visible,
        input.renders,
        input.window_w,
        input.window_h,
        json_escape(&rgba_to_hex(t.window_bg)),
        json_escape(&rgba_to_hex(t.dock_bg)),
        json_escape(&rgba_to_hex(t.text)),
        json_escape(&rgba_to_hex(t.text_muted)),
        json_escape(&rgba_to_hex(t.text_dim)),
        json_escape(&rgba_to_hex(t.text_faint)),
        json_escape(&rgba_to_hex(t.accent)),
        json_escape(&rgba_to_hex(t.danger)),
        json_bounds(input.bounds_settings),
        json_bounds(input.bounds_sidebar_toggle),
        json_bounds(input.bounds_dock),
        json_bounds(input.bounds_more_menu),
        input.toolbar_total,
        input.toolbar_visible,
        input.status_total,
        input.overlay_nodes,
        input.timed_cues,
    )
}

impl WindowShell {
    pub(super) fn debug_command(
        &mut self,
        line: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut parts = line.splitn(2, ' ');
        let (cmd, arg) = (
            parts.next().unwrap_or(""),
            parts.next().unwrap_or("").trim(),
        );
        match cmd {
            "snap" => match platform::snapshot_window(window, Path::new(arg)) {
                Ok(()) => eprintln!("[iris/control] snap {arg} ok"),
                Err(e) => eprintln!("[iris/control] snap failed: {e:#}"),
            },
            "resize" => {
                let mut it = arg.split_whitespace().filter_map(|s| s.parse::<f32>().ok());
                if let (Some(w), Some(h)) = (it.next(), it.next()) {
                    window.resize(size(px(w), px(h)));
                    eprintln!("[iris/control] resize {w}x{h}");
                }
            }
            "open" => self.open_path(Path::new(arg), cx),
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
                    "[iris/control] state pos={:.2} dur={:.2} paused={} vol={} muted={} speed={:.2} loop={} aspect={:?} sub_delay={:.1} video={:?} hwdec={} dir={} dir_w={:.0} side={:?} popup={} settings={} info={} popover={:?} chrome={} fullscreen={} video_rect={:?} dock={:?} filter={:?} favorite={} renders={} win=({:.1},{:.1})",
                    snap.time_pos,
                    snap.duration,
                    snap.paused,
                    snap.volume,
                    snap.muted,
                    snap.speed,
                    snap.loop_file,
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
                    self.chrome.chrome_visible,
                    window.is_fullscreen(),
                    self.active().rect.get().map(|r| r.0),
                    self.chrome.probes.dock_bounds.get().map(|b| (
                        b.origin.x,
                        b.origin.y,
                        b.size.width,
                        b.size.height
                    )),
                    snap.filter,
                    snap.favorite,
                    self.chrome.render_count.get(),
                    f32::from(vp_size.width),
                    f32::from(vp_size.height),
                );
            }
            "ui" => {
                let snap = self.app.debug_ui_snapshot();
                eprintln!(
                    "[iris/control] ui style_pref={:?} style={:?} dir_open={} seek_step={:.1} top={} filmstrip={} thumbs={} sb_mode={:?} rows={} queue={} search_open={} search_q={:?} palette={} palette_q={:?} scheme={:?} theme={} tb_hover={} ctx_menu={} modal={} sources={} osd={:?} toast={:?}",
                    snap.chrome_style_pref,
                    snap.effective_chrome_style,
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
                    snap.sources_len,
                    self.chrome.osd,
                    self.chrome.toast,
                );
            }
            "ui_json" => {
                let snap = self.app.debug_ui_snapshot();
                let vp_size = window.viewport_size();
                let tokens = ThemeTokens::of(cx);
                let probes = &self.chrome.probes;
                let toolbar_total = self.plugins().toolbar_buttons().len();
                let status_total = self.plugins().status_badges().len();
                let overlay_nodes = self.plugins().overlay_nodes().count();
                let timed_cues = self.plugins().overlay_frame().map_or(0, |f| f.cues.len());
                let dock_visible =
                    self.dock_is_visible() && (!self.floating_dock_active() || self.chrome_shown());
                let json = format_ui_json(&UiJsonInput {
                    theme_id: snap.theme_id,
                    chrome_style_pref: snap.chrome_style_pref,
                    effective_chrome_style: snap.effective_chrome_style,
                    directory_open: snap.directory_open,
                    sidebar_tabs: &snap.sidebar_tabs,
                    dock_visible,
                    chrome_visible: self.chrome_shown(),
                    renders: self.chrome.render_count.get(),
                    window_w: f32::from(vp_size.width),
                    window_h: f32::from(vp_size.height),
                    tokens,
                    bounds_settings: probes.anchor_settings.get(),
                    bounds_sidebar_toggle: probes.anchor_sidebar_toggle.get(),
                    bounds_dock: probes.dock_bounds.get(),
                    bounds_more_menu: probes.anchor_more.get(),
                    toolbar_total,
                    toolbar_visible: visible_toolbar_count(toolbar_total),
                    status_total,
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
            "set_chrome_style" => match parse_chrome_style_pref(arg) {
                Some(pref) => {
                    self.set_chrome_style_pref(pref, Some(window), cx);
                    eprintln!("[iris/control] set_chrome_style {arg} ok");
                }
                None => {
                    eprintln!("[iris/control] set_chrome_style {arg} failed: invalid style");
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
            "plugin_dev_open" => {
                if arg.is_empty() {
                    eprintln!("[iris/control] plugin_dev_open failed: missing path");
                } else {
                    let (res, out) = self.app.debug_dev_review_path(PathBuf::from(arg));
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
                    let (res, out) = self.app.debug_dev_reload_plugin(plugin_id, path);
                    self.apply_plugin_outcome(out, None, cx);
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
    use gpui::{Bounds, point, px, size};
    use iris_core::catalog::SidebarMode;
    use iris_core::settings::{ChromeStylePreference, ResolvedChromeStyle};

    use super::{UiJsonInput, format_ui_json, normalize_debug_theme_arg, parse_chrome_style_pref};
    use crate::theme::ThemeTokens;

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
        assert_eq!(
            parse_chrome_style_pref("auto"),
            Some(ChromeStylePreference::Auto)
        );
        assert_eq!(
            parse_chrome_style_pref("dual_row"),
            Some(ChromeStylePreference::DualRow)
        );
        assert_eq!(parse_chrome_style_pref("bogus"), None);
    }

    #[test]
    fn format_ui_json_emits_single_line_contract_payload() {
        let json = format_ui_json(&UiJsonInput {
            theme_id: "plugin:example.cinema-ui",
            chrome_style_pref: ChromeStylePreference::Auto,
            effective_chrome_style: ResolvedChromeStyle::Floating,
            directory_open: false,
            sidebar_tabs: &[SidebarMode::Files, SidebarMode::Sources, SidebarMode::Queue],
            dock_visible: false,
            chrome_visible: true,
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
            toolbar_total: 6,
            toolbar_visible: 4,
            status_total: 2,
            overlay_nodes: 3,
            timed_cues: 1,
        });
        assert!(!json.contains('\n'));
        assert!(json.contains("\"theme_id\":\"example.cinema-ui\""));
        assert!(json.contains("\"chrome_style_pref\":\"auto\""));
        assert!(json.contains("\"effective_chrome_style\":\"floating\""));
        assert!(json.contains("\"sidebar_tabs\":[\"files\",\"sources\",\"queue\"]"));
        assert!(json.contains("\"dock\":null"));
        assert!(json.contains("\"toolbar_total\":6,\"toolbar_visible\":4"));
    }
}
