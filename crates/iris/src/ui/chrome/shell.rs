//! Authoritative GPUI shell presentation predicates resolved from
//! [`iris_app::EffectiveShellConfig`]: titlebar visibility, dock geometry/modes,
//! Minimal-mode window controls & macOS traffic-light visibility, session sidebar
//! width hints, and dynamic Windows App Menu popup anchoring.

use gpui::{Bounds, Context, Pixels, Size};
use iris_api::{DockMode, TitlebarMode};
use iris_app::{
    EffectiveShellConfig, SidebarLayoutMode, SidebarWidthParams, compute_side_drawer_width,
    resolve_responsive_sidebar_width, resolve_sidebar_layout_mode, sidebar_is_narrow_at,
};
use iris_core::settings::DEFAULT_WINDOW_SIZE;

use crate::ui::WindowShell;
use crate::ui::controls::FLOATING_DOCK_MAX_W;

/// Resolved outer geometry of a floating / hover playback dock overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct FloatingDockGeometry {
    pub(in crate::ui) margin_bottom: f32,
    pub(in crate::ui) margin_x: f32,
    /// `None` means full viewport width (minus `2 * margin_x`).
    pub(in crate::ui) max_width: Option<f32>,
    /// True when the dock floats as a rounded inset capsule rather than an edge-flush bar.
    pub(in crate::ui) capsule: bool,
}

/// Orthogonal runtime presentation flags derived from [`EffectiveShellConfig`] plus
/// live window state (`fullscreen`, `has_media`, `directory_open`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct ShellPresentation {
    pub(in crate::ui) docked_titlebar: bool,
    pub(in crate::ui) overlay_titlebar_enabled: bool,
    pub(in crate::ui) windowed_titlebar_hidden: bool,
    pub(in crate::ui) dock_visible: bool,
    pub(in crate::ui) dock_floating: bool,
    pub(in crate::ui) dock_auto_hide: bool,
    pub(in crate::ui) floating_dock: FloatingDockGeometry,
    pub(in crate::ui) viewport_drag_window: bool,
    pub(in crate::ui) hide_dividers: bool,
}

impl ShellPresentation {
    /// Relative to the video. A docked titlebar has already moved the video down.
    /// Reserve the entire hover area so the inspector never moves under the pointer.
    pub(in crate::ui) fn inspector_top(
        self,
        fullscreen: bool,
        t: &crate::theme::ThemeTokens,
    ) -> f32 {
        if fullscreen {
            crate::theme::FLOAT_GAP + (f32::from(t.control_h_md) + 8.).max(36.)
        } else if self.windowed_titlebar_hidden || self.overlay_titlebar_enabled {
            f32::from(t.titlebar_h) + 12.
        } else {
            12.
        }
    }
}

/// Vertical anchor edge for the Windows in-window App Menu popup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) enum AppMenuVerticalAnchor {
    Top(f32),
    Bottom(f32),
}

/// Computed screen placement for the Windows App Menu popup relative to its trigger button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct AppMenuPlacement {
    pub(in crate::ui) left: f32,
    pub(in crate::ui) vertical: AppMenuVerticalAnchor,
    pub(in crate::ui) max_h: f32,
}

/// Resolves outer margin, max width, and capsule framing for floating/hover docks.
pub(in crate::ui) fn resolve_floating_dock_geometry(
    shell: EffectiveShellConfig,
) -> FloatingDockGeometry {
    let default_capsule = shell.dock == DockMode::FloatingAutoHide;
    let (margin_bottom, margin_x) = match shell.dock_margin {
        Some(m) if m.is_finite() => {
            let clamped = m.clamp(0.0, 48.0);
            (clamped, clamped)
        }
        _ if default_capsule => (8.0, 12.0),
        _ => (0.0, 0.0),
    };
    let max_width = match shell.floating_dock_max_width {
        Some(w) if w.is_finite() && w == 0.0 => None,
        Some(w) if w.is_finite() && w > 0.0 => Some(w.clamp(420.0, 1600.0)),
        _ if default_capsule => Some(FLOATING_DOCK_MAX_W),
        _ => None,
    };
    let capsule = margin_bottom > 0.0 || margin_x > 0.0 || max_width.is_some();
    FloatingDockGeometry {
        margin_bottom,
        margin_x,
        max_width,
        capsule,
    }
}

/// Resolves orthogonal titlebar, dock, divider, and drag-window presentation flags.
pub(in crate::ui) fn resolve_shell_presentation(
    shell: EffectiveShellConfig,
    fullscreen: bool,
    has_media: bool,
    directory_open: bool,
) -> ShellPresentation {
    let dock_visible = has_media && shell.dock != DockMode::Hidden;
    let dock_floating = dock_visible && (fullscreen || shell.dock_is_hover_overlay());
    let dock_auto_hide = fullscreen || (dock_visible && shell.dock_is_hover_overlay());
    let (docked_titlebar, overlay_titlebar_enabled, windowed_titlebar_hidden) = if fullscreen {
        (false, false, false)
    } else {
        match shell.titlebar {
            TitlebarMode::Docked => (true, false, false),
            TitlebarMode::OverlayHover => {
                let overlay = !directory_open && has_media;
                (!overlay, overlay, false)
            }
            TitlebarMode::Hidden => (false, false, true),
        }
    };
    ShellPresentation {
        docked_titlebar,
        overlay_titlebar_enabled,
        windowed_titlebar_hidden,
        dock_visible,
        dock_floating,
        dock_auto_hide,
        floating_dock: resolve_floating_dock_geometry(shell),
        viewport_drag_window: !fullscreen && shell.viewport_drag_window,
        hide_dividers: shell.hide_dividers,
    }
}

/// Shows media information on unobstructed top hover in windowed Minimal mode.
pub(in crate::ui) fn should_show_minimal_top_bar(
    presentation: ShellPresentation,
    fullscreen: bool,
    minimal_hover_shown: bool,
    has_title: bool,
) -> bool {
    !fullscreen && presentation.windowed_titlebar_hidden && minimal_hover_shown && has_title
}

/// Returns whether Minimal-mode (`TitlebarMode::Hidden`, windowed) frameless window controls
/// should be shown: on unobstructed top-hotzone hover OR whenever the docked sidebar is open
/// (regardless of whether the sidebar is docked on `Side::Left` or `Side::Right`).
///
/// Fullscreen is always excluded so native fullscreen presentation remains untouched.
pub(in crate::ui) fn should_show_minimal_window_controls(
    presentation: ShellPresentation,
    fullscreen: bool,
    minimal_hover_shown: bool,
    directory_open: bool,
) -> bool {
    !fullscreen && presentation.windowed_titlebar_hidden && (directory_open || minimal_hover_shown)
}

/// Returns whether native macOS traffic lights should be shown for the current presentation.
///
/// Native fullscreen always keeps AppKit's fullscreen traffic-light ownership intact.
/// Windowed `TitlebarMode::Hidden` (`Minimal`) keeps traffic lights hidden by default so the
/// window stays frameless, revealing them in the standard top-left position on top-hotzone hover
/// or whenever the docked sidebar is open (on either `Side::Left` or `Side::Right`).
pub(in crate::ui) fn should_show_macos_traffic_lights(
    presentation: ShellPresentation,
    fullscreen: bool,
    overlay_titlebar_shown: bool,
    minimal_hover_shown: bool,
    directory_open: bool,
) -> bool {
    if fullscreen {
        true
    } else if presentation.windowed_titlebar_hidden {
        should_show_minimal_window_controls(
            presentation,
            fullscreen,
            minimal_hover_shown,
            directory_open,
        )
    } else {
        presentation.docked_titlebar || overlay_titlebar_shown
    }
}

/// Returns whether `hide_check` needs to keep polling `platform::is_cursor_inside_window` while
/// `titlebar_hover` is active in an overlay or the macOS window control group:
/// - macOS: GPUI 0.2.2 normal `NSWindow` has no `NSTrackingArea` for `mouseExited:`.
/// - Windows: `WindowControlArea` caption buttons are Win32 non-client areas (`HTMINBUTTON` /
///   `HTMAXBUTTON` / `HTCLOSE`), and GPUI 0.2.2's single `hovered` flag flips on client↔NC
///   transitions without dispatching `MouseExitEvent`, so exiting through the top or right
///   window edge relies on polling live cursor bounds via `platform::is_cursor_inside_window`.
pub(super) fn should_poll_titlebar_hover(
    presentation: ShellPresentation,
    titlebar_hover: bool,
) -> bool {
    titlebar_hover
        && (presentation.windowed_titlebar_hidden
            || presentation.overlay_titlebar_enabled
            || (crate::platform::IS_MACOS && presentation.docked_titlebar))
}

/// Computes the usable horizontal width available to the dock controls row.
pub(in crate::ui) fn compute_dock_available_width(
    viewport_w: f32,
    fullscreen: bool,
    directory_open: bool,
    sidebar_w: f32,
    dock_is_floating: bool,
    floating_geom: FloatingDockGeometry,
) -> f32 {
    let base = if !fullscreen && directory_open {
        (viewport_w - sidebar_w).max(0.0)
    } else {
        viewport_w.max(0.0)
    };
    if dock_is_floating {
        let inner = (base - floating_geom.margin_x * 2.0).max(0.0);
        match floating_geom.max_width {
            Some(cap) => inner.min(cap),
            None => inner,
        }
    } else {
        base
    }
}

/// Computes dynamic placement for the Windows in-window App Menu popup anchored to
/// either the titlebar `☰` button or the sidebar fallback `☰` button.
pub(in crate::ui) fn compute_app_menu_placement(
    anchor: Option<Bounds<Pixels>>,
    viewport: Size<Pixels>,
    menu_w: f32,
    titlebar_h: f32,
    titlebar_hidden: bool,
) -> AppMenuPlacement {
    let vw = f32::from(viewport.width).max(180.0);
    let vh = f32::from(viewport.height).max(120.0);
    let max_left = (vw - menu_w - 6.0).max(6.0);

    let Some(bounds) = anchor else {
        let top = if titlebar_hidden {
            8.0
        } else {
            titlebar_h + 2.0
        };
        let max_h = (vh - top - 8.0).clamp(96.0, 420.0);
        return AppMenuPlacement {
            left: 6.0,
            vertical: AppMenuVerticalAnchor::Top(top),
            max_h,
        };
    };

    let ax = f32::from(bounds.origin.x);
    let ay = f32::from(bounds.origin.y);
    let ah = f32::from(bounds.size.height);
    let anchor_bottom = ay + ah;
    let space_below = (vh - anchor_bottom - 10.0).max(0.0);
    let space_above = (ay - 10.0).max(0.0);
    let left = ax.clamp(6.0, max_left);

    if space_below < 180.0 && space_above > space_below {
        let bottom = (vh - ay + 4.0).clamp(6.0, (vh - 104.0).max(6.0));
        let max_h = (vh - bottom - 8.0).clamp(96.0, 420.0);
        AppMenuPlacement {
            left,
            vertical: AppMenuVerticalAnchor::Bottom(bottom),
            max_h,
        }
    } else {
        let top = (anchor_bottom + 4.0).clamp(6.0, (vh - 104.0).max(6.0));
        let max_h = (vh - top - 8.0).clamp(96.0, 420.0);
        AppMenuPlacement {
            left,
            vertical: AppMenuVerticalAnchor::Top(top),
            max_h,
        }
    }
}

impl WindowShell {
    #[inline]
    pub(in crate::ui) fn effective_shell_config(&self) -> EffectiveShellConfig {
        self.chrome.cached_shell_config
    }

    pub(in crate::ui) fn refresh_cached_shell_config(&mut self) {
        self.chrome.cached_shell_config = self.app.effective_shell_config();
    }

    pub(in crate::ui) fn shell_presentation(&self) -> ShellPresentation {
        resolve_shell_presentation(
            self.effective_shell_config(),
            self.is_fullscreen(),
            self.playback_view().kind().is_some(),
            self.docked_sidebar_open(),
        )
    }

    /// Current responsive presentation mode of the sidebar (`Docked`, `SideDrawer`, or `BottomDrawer`).
    pub(in crate::ui) fn sidebar_layout_mode(&self) -> SidebarLayoutMode {
        resolve_sidebar_layout_mode(
            self.chrome.last_viewport_w,
            self.chrome.last_viewport_h,
            self.is_fullscreen(),
        )
    }

    /// The sidebar shows as an overlay drawer over the video: in fullscreen, narrow/medium
    /// windows (`vp_w < 824`), or portrait viewports (`vp_h > vp_w * 1.25`).
    pub(in crate::ui) fn sidebar_floats(&self) -> bool {
        self.sidebar_layout_mode().is_floating()
    }

    /// The sidebar renders as a full-width bottom drawer (`vp_w < 560` or portrait `vp_h > vp_w * 1.25`).
    pub(in crate::ui) fn sidebar_is_bottom_drawer(&self) -> bool {
        self.sidebar_layout_mode().is_bottom_drawer()
    }

    /// Dismisses an open floating / bottom drawer sidebar (e.g. on scrim click or starting playback).
    pub(in crate::ui) fn dismiss_floating_sidebar_if_open(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_floats() && self.overlays.dir_popup.is_open() {
            self.cancel_inline_plugin_form(None, cx);
            self.overlays.dir_popup = super::DirectoryPopup::Hidden;
            self.catalog_ui.sidebar_kb_active = false;
            self.catalog_ui.source_tab_dropdown_open = false;
            self.sync_view_timer(cx);
            self.notify_ui(cx);
        }
    }

    /// The sidebar is open and docked beside the video, taking layout width.
    pub(in crate::ui) fn docked_sidebar_open(&self) -> bool {
        !self.sidebar_floats() && self.settings().directory_open
    }

    /// Rendered logical width of the sidebar body (full viewport width for bottom drawer).
    pub(in crate::ui) fn effective_sidebar_content_width(&self, viewport_w: f32) -> f32 {
        let live_vw = if viewport_w.is_finite() && viewport_w > 0.0 {
            viewport_w
        } else {
            self.chrome.last_viewport_w
        };
        let mode =
            resolve_sidebar_layout_mode(live_vw, self.chrome.last_viewport_h, self.is_fullscreen());
        if mode.is_bottom_drawer() {
            live_vw
        } else {
            self.effective_sidebar_width_for(live_vw, mode.is_floating())
        }
    }

    /// True when the rendered sidebar body is narrower than `272px`.
    pub(in crate::ui) fn sidebar_is_narrow_for(&self, viewport_w: f32) -> bool {
        sidebar_is_narrow_at(self.effective_sidebar_content_width(viewport_w))
    }

    pub(in crate::ui) fn effective_sidebar_width(&self) -> f32 {
        self.effective_sidebar_width_for(self.chrome.last_viewport_w, self.sidebar_floats())
    }

    pub(in crate::ui) fn effective_sidebar_width_for(
        &self,
        viewport_w: f32,
        floating: bool,
    ) -> f32 {
        let s = self.settings();
        let shell = self.effective_shell_config();
        let live_vw = if viewport_w.is_finite() && viewport_w > 0.0 {
            viewport_w
        } else if self.chrome.last_viewport_w.is_finite() && self.chrome.last_viewport_w > 0.0 {
            self.chrome.last_viewport_w
        } else {
            0.0
        };
        let ref_width = if !floating && shell.fit_window_to_video {
            self.chrome
                .geometry
                .last_windowed_display_work_w()
                .filter(|w| w.is_finite() && *w > 0.0)
                .map_or(DEFAULT_WINDOW_SIZE.0, |w| w * 0.85)
        } else if live_vw > 0.0 {
            live_vw
        } else {
            DEFAULT_WINDOW_SIZE.0
        };
        let width = resolve_responsive_sidebar_width(SidebarWidthParams {
            custom_width: s.directory_width,
            auto_width: s.directory_width_auto,
            density: s.sidebar_row_density,
            ui_scale: s.ui_size.layout_scale(),
            ref_width,
            viewport_w: live_vw,
            floating,
        });
        if floating {
            compute_side_drawer_width(width, live_vw, self.is_fullscreen())
        } else {
            width
        }
    }

    pub(in crate::ui) fn effective_sidebar_width_for_fit(&self, ref_width: f32) -> f32 {
        let s = self.settings();
        resolve_responsive_sidebar_width(SidebarWidthParams {
            custom_width: s.directory_width,
            auto_width: s.directory_width_auto,
            density: s.sidebar_row_density,
            ui_scale: s.ui_size.layout_scale(),
            ref_width,
            viewport_w: 0.0,
            floating: false,
        })
    }

    #[inline]
    pub(in crate::ui) fn windowed_titlebar_hidden(&self) -> bool {
        self.shell_presentation().windowed_titlebar_hidden
    }

    #[inline]
    pub(in crate::ui) fn overlay_titlebar_enabled(&self) -> bool {
        self.shell_presentation().overlay_titlebar_enabled
    }

    #[inline]
    pub(in crate::ui) fn hide_shell_dividers(&self) -> bool {
        self.effective_shell_config().hide_dividers
    }

    #[inline]
    pub(in crate::ui) fn viewport_drag_window_active(&self) -> bool {
        self.shell_presentation().viewport_drag_window
    }

    pub(in crate::ui) fn show_minimal_top_bar(&self) -> bool {
        should_show_minimal_top_bar(
            self.shell_presentation(),
            self.is_fullscreen(),
            self.chrome.titlebar_hover && !self.has_blocking_overlay(),
            self.playback_view().current().is_some()
                || self.playback_view().current_title().is_some(),
        )
    }

    // A windowed side drawer reserves the same header as a docked sidebar.
    // Keep the macOS lights mounted when the pointer leaves that header.
    fn sidebar_holds_window_controls(&self) -> bool {
        if crate::platform::IS_MACOS {
            self.sidebar_is_visible() && !self.sidebar_is_bottom_drawer()
        } else {
            self.docked_sidebar_open()
        }
    }

    pub(in crate::ui) fn show_minimal_window_controls(&self) -> bool {
        should_show_minimal_window_controls(
            self.shell_presentation(),
            self.is_fullscreen(),
            self.chrome.titlebar_hover && !self.has_blocking_overlay(),
            self.sidebar_holds_window_controls(),
        )
    }

    pub(in crate::ui) fn should_show_macos_traffic_lights(&self) -> bool {
        should_show_macos_traffic_lights(
            self.shell_presentation(),
            self.is_fullscreen(),
            self.show_overlay_titlebar(),
            self.chrome.titlebar_hover && !self.has_blocking_overlay(),
            self.sidebar_holds_window_controls(),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};
    use iris_api::{DockMode, SidebarEntryPlacement, TitlebarMode, UiShellSpec, UiThemeSpec};
    use iris_app::{EffectiveShellConfig, SidebarWidthParams, resolve_responsive_sidebar_width};
    use iris_core::settings::{
        DockStyle, FitWindowToVideoPreference, Settings, SidebarRowDensity, WindowFrame,
    };

    use super::{
        AppMenuVerticalAnchor, FloatingDockGeometry, compute_app_menu_placement,
        compute_dock_available_width, resolve_floating_dock_geometry, resolve_shell_presentation,
        should_poll_titlebar_hover, should_show_macos_traffic_lights,
        should_show_minimal_window_controls,
    };
    use crate::ui::controls::FLOATING_DOCK_MAX_W;

    #[test]
    fn inspector_clears_the_caption_strip_at_double_display_scale() {
        use crate::theme::ThemeTokens;
        use iris_core::settings::UiSize;

        // #245: Windows 200% scale, Daylight, floating dock. The right-hand
        // caption strip is anchored at y=0, even with a docked sidebar.
        for size in UiSize::ALL {
            let tokens = ThemeTokens::resolve_scaled("daylight", None, size);
            let caption_bottom = f32::from(tokens.titlebar_h) * 2.;
            for open in [false, true] {
                for frame in [WindowFrame::Frameless, WindowFrame::Standard] {
                    let config = EffectiveShellConfig::preset(frame, DockStyle::Floating);
                    let pres = resolve_shell_presentation(config, false, true, open);
                    let video_y = if pres.docked_titlebar {
                        caption_bottom
                    } else {
                        0.
                    };
                    let top = video_y + pres.inspector_top(false, &tokens) * 2.;
                    assert_eq!(
                        top,
                        caption_bottom + 24.,
                        "{size:?} {frame:?} sidebar={open}"
                    );
                }
            }
        }
    }

    #[test]
    fn minimal_top_bar_requires_windowed_hidden_hover_and_title() {
        let minimal = EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Standard);
        let mut pres = resolve_shell_presentation(minimal, false, true, false);
        assert!(super::should_show_minimal_top_bar(pres, false, true, true));
        assert!(!super::should_show_minimal_top_bar(pres, true, true, true));
        assert!(!super::should_show_minimal_top_bar(
            pres, false, false, true
        ));
        assert!(!super::should_show_minimal_top_bar(
            pres, false, true, false
        ));
        pres.windowed_titlebar_hidden = false;
        assert!(!super::should_show_minimal_top_bar(pres, false, true, true));
    }

    #[test]
    fn minimal_shell_keeps_frameless_titlebar_and_reveals_window_controls_on_hover_or_any_sidebar()
    {
        let minimal = EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Standard);
        for (has_media, dir_open) in [(false, false), (false, true), (true, false), (true, true)] {
            let pres = resolve_shell_presentation(minimal, false, has_media, dir_open);
            assert!(!pres.docked_titlebar);
            assert!(!pres.overlay_titlebar_enabled);
            assert!(pres.windowed_titlebar_hidden);
            assert!(pres.hide_dividers);
            assert!(pres.viewport_drag_window);
            assert_eq!(pres.dock_visible, has_media);
            assert_eq!(pres.dock_floating, has_media);
            assert_eq!(pres.dock_auto_hide, has_media);
            assert!(!pres.floating_dock.capsule);
            assert_eq!(pres.floating_dock.margin_bottom, 0.0);
            assert_eq!(pres.floating_dock.max_width, None);

            // Option C default (pointer outside top hotzone, docked sidebar closed): hidden.
            assert!(!should_show_minimal_window_controls(
                pres, false, false, false
            ));
            assert!(!should_show_macos_traffic_lights(
                pres, false, false, false, false
            ));
            // External overlay_titlebar_shown flag alone does not unhide Minimal controls.
            assert!(!should_show_macos_traffic_lights(
                pres, false, true, false, false
            ));
            // Unobstructed top-hotzone hover reveals Minimal controls without adding a titlebar.
            assert!(should_show_minimal_window_controls(
                pres, false, true, false
            ));
            assert!(should_show_macos_traffic_lights(
                pres, false, false, true, false
            ));
            // Blocking overlay suppresses hover-only reveal (`minimal_hover_shown = false`).
            assert!(!should_show_minimal_window_controls(
                pres, false, false, false
            ));
            // Docked sidebar open (whether on Side::Left or Side::Right) reveals controls symmetrically.
            assert!(should_show_minimal_window_controls(
                pres, false, false, true
            ));
            assert!(should_show_minimal_window_controls(pres, false, true, true));
            assert!(should_show_macos_traffic_lights(
                pres, false, false, false, true
            ));
            assert!(should_show_macos_traffic_lights(
                pres, false, false, true, true
            ));
            // Cross-platform (macOS + Windows) pointer-exit polling is active whenever
            // `titlebar_hover` is true in Minimal mode (even when empty/dock hidden).
            assert!(!should_poll_titlebar_hover(pres, false));
            assert!(should_poll_titlebar_hover(pres, true));
        }

        // Entering fullscreen leaves native fullscreen untouched (no Minimal floating controls,
        // AppKit owns fullscreen traffic lights, and hover polling turns off).
        let fs_pres = resolve_shell_presentation(minimal, true, true, false);
        assert!(!fs_pres.docked_titlebar);
        assert!(!fs_pres.windowed_titlebar_hidden);
        assert!(!should_show_minimal_window_controls(
            fs_pres, true, true, true
        ));
        assert!(should_show_macos_traffic_lights(
            fs_pres, true, false, false, false
        ));
        assert!(!should_poll_titlebar_hover(fs_pres, true));

        // Even with a synthetic hidden-titlebar presentation, `fullscreen = true` suppresses
        // Minimal floating controls.
        let windowed_hidden = resolve_shell_presentation(minimal, false, true, true);
        assert!(!should_show_minimal_window_controls(
            windowed_hidden,
            true,
            true,
            true
        ));

        let exited = resolve_shell_presentation(minimal, false, true, false);
        assert!(exited.windowed_titlebar_hidden);
        assert!(!should_show_minimal_window_controls(
            exited, false, false, false
        ));
        assert!(should_show_minimal_window_controls(
            exited, false, true, false
        ));
        assert!(should_show_minimal_window_controls(
            exited, false, false, true
        ));
        assert!(!should_show_macos_traffic_lights(
            exited, false, false, false, false
        ));
        assert!(should_show_macos_traffic_lights(
            exited, false, false, true, false
        ));
        assert!(should_show_macos_traffic_lights(
            exited, false, false, false, true
        ));

        // Standard & DualRow resolve to edge-flush bottom-hover docks with docked titlebars;
        // Floating dock combines orthogonally with Standard or Frameless windows.
        let standard = EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::Standard);
        let std_pres = resolve_shell_presentation(standard, false, true, false);
        assert!(std_pres.dock_visible);
        assert!(std_pres.dock_floating);
        assert!(std_pres.dock_auto_hide);
        assert!(!std_pres.floating_dock.capsule);
        assert_eq!(std_pres.floating_dock.margin_bottom, 0.0);
        assert_eq!(std_pres.floating_dock.max_width, None);
        assert!(!standard.dock_is_dual_row());
        assert!(!should_show_minimal_window_controls(
            std_pres, false, true, true
        ));
        assert!(should_show_macos_traffic_lights(
            std_pres, false, false, false, false
        ));
        assert_eq!(
            should_poll_titlebar_hover(std_pres, true),
            crate::platform::IS_MACOS
        );

        let dual_row = EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::DualRow);
        let dual_pres = resolve_shell_presentation(dual_row, false, true, false);
        assert!(dual_row.dock_is_dual_row());
        assert!(dual_row.dock_is_hover_overlay());
        assert!(dual_pres.dock_visible);
        assert!(dual_pres.dock_floating);
        assert!(dual_pres.dock_auto_hide);
        assert!(!dual_pres.floating_dock.capsule);

        let frameless_floating =
            EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Floating);
        let flt_pres = resolve_shell_presentation(frameless_floating, false, true, false);
        assert!(flt_pres.windowed_titlebar_hidden);
        assert!(should_poll_titlebar_hover(flt_pres, true));
        assert!(!should_poll_titlebar_hover(flt_pres, false));

        let std_floating = EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::Floating);
        let std_flt_pres = resolve_shell_presentation(std_floating, false, true, false);
        assert!(std_flt_pres.docked_titlebar);
        assert!(!std_flt_pres.windowed_titlebar_hidden);
        assert_eq!(
            should_poll_titlebar_hover(std_flt_pres, true),
            crate::platform::IS_MACOS
        );
    }

    #[test]
    fn floating_and_dock_modes_respect_margins_max_width_and_hidden_dock() {
        let floating = EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Floating);
        let fg = resolve_floating_dock_geometry(floating);
        assert_eq!(
            fg,
            FloatingDockGeometry {
                margin_bottom: 8.0,
                margin_x: 12.0,
                max_width: Some(FLOATING_DOCK_MAX_W),
                capsule: true,
            }
        );
        assert_eq!(
            compute_dock_available_width(1440.0, false, false, 280.0, true, fg),
            FLOATING_DOCK_MAX_W
        );
        // Frameless + Floating keeps titlebar hidden in both empty and open-sidebar states.
        assert!(resolve_shell_presentation(floating, false, false, false).windowed_titlebar_hidden);
        assert!(resolve_shell_presentation(floating, false, true, true).windowed_titlebar_hidden);
        let std_floating = EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::Floating);
        assert!(resolve_shell_presentation(std_floating, false, true, false).docked_titlebar);

        // Edge-flush full-width appearance override (`floating_dock_max_width: 0`, `dock_margin: 0`).
        // Structure fields (`titlebar`, `dock`, `sidebar_entries`, `fit_window_to_video`, `sidebar_width`)
        // in `theme.shell` are ignored; appearance hints apply to user settings.
        let frameless_settings = Settings {
            window_frame: WindowFrame::Frameless,
            dock_style: DockStyle::Standard,
            fit_window_to_video: FitWindowToVideoPreference::Off,
            ..Settings::default()
        };
        let custom_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
                titlebar: Some(TitlebarMode::Docked),
                dock: Some(DockMode::Hidden),
                hide_dividers: Some(false),
                sidebar_entries: Some(SidebarEntryPlacement::Top),
                viewport_drag_window: Some(false),
                fit_window_to_video: Some(true),
                sidebar_width: Some(240.0),
                floating_dock_max_width: Some(0.0),
                dock_margin: Some(0.0),
            }),
            ..Default::default()
        };
        let custom = EffectiveShellConfig::resolve(&frameless_settings, Some(&custom_spec));
        assert_eq!(custom.titlebar, TitlebarMode::Hidden);
        assert_eq!(custom.dock, DockMode::BottomHover);
        assert!(!custom.fit_window_to_video);
        assert!(!custom.hide_dividers);
        assert!(custom.viewport_drag_window);
        let cg = resolve_floating_dock_geometry(custom);
        assert_eq!(
            cg,
            FloatingDockGeometry {
                margin_bottom: 0.0,
                margin_x: 0.0,
                max_width: None,
                capsule: false,
            }
        );
        assert_eq!(
            compute_dock_available_width(1200.0, false, true, 240.0, true, cg),
            960.0
        );

        // Custom wide capsule (`max_width = 1100`, `margin = 20`).
        let capsule_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
                dock: Some(DockMode::BottomHover),
                floating_dock_max_width: Some(1100.0),
                dock_margin: Some(20.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let std_settings = Settings::default();
        let cap_cfg = EffectiveShellConfig::resolve(&std_settings, Some(&capsule_spec));
        let cap_g = resolve_floating_dock_geometry(cap_cfg);
        assert_eq!(cap_g.margin_bottom, 20.0);
        assert_eq!(cap_g.margin_x, 20.0);
        assert_eq!(cap_g.max_width, Some(1100.0));
        assert!(cap_g.capsule);
        assert_eq!(
            compute_dock_available_width(1400.0, false, false, 280.0, true, cap_g),
            1100.0
        );

        // `DockMode::Hidden` suppresses dock cleanly in both windowed and fullscreen.
        let hidden_cfg = EffectiveShellConfig {
            dock: DockMode::Hidden,
            ..EffectiveShellConfig::preset(WindowFrame::Standard, DockStyle::Standard)
        };
        for fs in [false, true] {
            let p = resolve_shell_presentation(hidden_cfg, fs, true, false);
            assert!(!p.dock_visible);
            assert!(!p.dock_floating);
        }
    }

    #[test]
    fn responsive_sidebar_width_uses_auto_and_custom_widths() {
        let base = |custom: f32, auto: bool, vw: f32| {
            resolve_responsive_sidebar_width(SidebarWidthParams {
                custom_width: custom,
                auto_width: auto,
                density: SidebarRowDensity::Compact,
                ui_scale: iris_core::settings::UiSize::Standard.layout_scale(),
                ref_width: vw,
                viewport_w: vw,
                floating: false,
            })
        };
        assert_eq!(base(280.0, false, 1280.0), 280.0);
        assert_eq!(base(280.0, true, 1280.0), 301.0);
        assert_eq!(base(310.0, false, 1280.0), 310.0);
    }

    #[test]
    fn app_menu_placement_anchors_dynamically_for_titlebar_and_sidebar_edges() {
        let vp = size(px(1280.), px(800.));

        // Classic top-left titlebar button opens below (compact 30px Windows & 36px heights;
        // `ax = 4.0` clamps to the 6px viewport margin).
        let win_tb_btn = Bounds::new(point(px(4.), px(3.)), size(px(24.), px(24.)));
        let win_tb_place = compute_app_menu_placement(Some(win_tb_btn), vp, 264.0, 30.0, false);
        assert_eq!(win_tb_place.left, 6.0);
        assert_eq!(win_tb_place.vertical, AppMenuVerticalAnchor::Top(31.0));
        assert_eq!(win_tb_place.max_h, 420.0);

        let no_anchor_win_tb = compute_app_menu_placement(None, vp, 264.0, 30.0, false);
        assert_eq!(no_anchor_win_tb.left, 6.0);
        assert_eq!(no_anchor_win_tb.vertical, AppMenuVerticalAnchor::Top(32.0));

        let tb_btn = Bounds::new(point(px(6.), px(4.)), size(px(28.), px(28.)));
        let tb_place = compute_app_menu_placement(Some(tb_btn), vp, 264.0, 36.0, false);
        assert_eq!(tb_place.left, 6.0);
        assert_eq!(tb_place.vertical, AppMenuVerticalAnchor::Top(36.0));
        assert_eq!(tb_place.max_h, 420.0);

        // Bottom-left sidebar fallback button opens upwards above the button.
        let sb_bot_left = Bounds::new(point(px(6.), px(764.)), size(px(28.), px(28.)));
        let bot_place = compute_app_menu_placement(Some(sb_bot_left), vp, 264.0, 36.0, true);
        assert_eq!(bot_place.left, 6.0);
        assert_eq!(bot_place.vertical, AppMenuVerticalAnchor::Bottom(40.0));
        assert_eq!(bot_place.max_h, 420.0);

        // Bottom-right narrow sidebar button clamps horizontally inside viewport and opens upwards.
        let sb_bot_right = Bounds::new(point(px(1070.), px(764.)), size(px(28.), px(28.)));
        let right_place = compute_app_menu_placement(Some(sb_bot_right), vp, 264.0, 36.0, true);
        assert_eq!(right_place.left, 1280.0 - 264.0 - 6.0);
        assert_eq!(right_place.vertical, AppMenuVerticalAnchor::Bottom(40.0));

        // Top-right sidebar button opens below and clamps inside viewport.
        let sb_top_right = Bounds::new(point(px(1070.), px(4.)), size(px(28.), px(28.)));
        let top_right = compute_app_menu_placement(Some(sb_top_right), vp, 264.0, 36.0, true);
        assert_eq!(top_right.left, 1280.0 - 264.0 - 6.0);
        assert_eq!(top_right.vertical, AppMenuVerticalAnchor::Top(36.0));

        // Fallback without anchor respects hidden titlebar top inset.
        let no_anchor_hidden = compute_app_menu_placement(None, vp, 264.0, 36.0, true);
        assert_eq!(no_anchor_hidden.left, 6.0);
        assert_eq!(no_anchor_hidden.vertical, AppMenuVerticalAnchor::Top(8.0));
    }
}
