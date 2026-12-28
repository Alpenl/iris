//! Window layout shared by rendering, pointer handling and video geometry.

use gpui::Context;
use iris_app::{
    EffectiveShellConfig, SidebarLayoutMode, SidebarWidthParams, compute_side_drawer_width,
    resolve_responsive_sidebar_width, resolve_sidebar_layout_mode, sidebar_is_narrow_at,
};
use iris_core::library::Kind;
use iris_core::settings::{DEFAULT_WINDOW_SIZE, DockStyle, TimelineVisibility, WindowFrame};

use crate::ui::WindowShell;
use crate::ui::controls::FLOATING_DOCK_MAX_W;

/// Runtime titlebar presentation state derived from [`EffectiveShellConfig`] and live window state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum TitlebarState {
    Docked,
    OverlayHover,
    Hidden,
}

/// Runtime bottom playback dock placement derived from [`EffectiveShellConfig`]
/// and live media / overlay suppression state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum DockState {
    /// No active media (or suppressed by custom workbench, photo gallery, or bottom drawer).
    Hidden,
    /// Flex-docked sibling below `#video` (`DockStyle::Standard` + `TimelineVisibility::Always`
    /// while windowed), reserving layout height so media scales above the bar with zero overlap.
    /// In fullscreen, the dock switches to [`DockState::Overlay`] so video fills the screen.
    Docked,
    /// Overlaid on top of `#video` (fullscreen, `DockStyle::Floating`, or `TimelineVisibility::Auto`/`Never`).
    Overlay,
}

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

impl FloatingDockGeometry {
    /// Edge-flush full-width geometry used when the Standard bar is flow-docked below `#video`.
    pub(in crate::ui) const EDGE_FLUSH: Self = Self {
        margin_bottom: 0.0,
        margin_x: 0.0,
        max_width: None,
        capsule: false,
    };
}

/// Orthogonal runtime presentation flags derived from [`EffectiveShellConfig`] plus
/// live window state (`fullscreen`, `has_media`, `sidebar_docked`, `dock_suppressed`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct ShellPresentation {
    pub(in crate::ui) titlebar: TitlebarState,
    pub(in crate::ui) dock: DockState,
    pub(in crate::ui) has_media: bool,
    pub(in crate::ui) floating_dock: FloatingDockGeometry,
    pub(in crate::ui) viewport_drag_window: bool,
    pub(in crate::ui) hide_dividers: bool,
}

impl ShellPresentation {
    /// The hidden macOS fullscreen header reveals the filename chip instead.
    pub(super) fn top_hover_height(self, t: &crate::theme::ThemeTokens) -> gpui::Pixels {
        if self.titlebar == TitlebarState::Hidden {
            t.control_h_md + gpui::px(crate::theme::FLOAT_GAP + 12.)
        } else {
            t.titlebar_h + gpui::px(8.)
        }
    }

    /// The viewer starts inside the viewport. Docked headers have already reserved their space.
    pub(in crate::ui) fn document_controls_top(
        self,
        fullscreen: bool,
        t: &crate::theme::ThemeTokens,
    ) -> f32 {
        if fullscreen || self.titlebar == TitlebarState::OverlayHover {
            self.inspector_top(fullscreen, t)
        } else {
            0.
        }
    }

    /// Relative to the video. A docked titlebar has already moved the video down.
    /// Reserve the entire hover area so the inspector never moves under the pointer.
    pub(in crate::ui) fn inspector_top(
        self,
        fullscreen: bool,
        t: &crate::theme::ThemeTokens,
    ) -> f32 {
        let top = if self.titlebar == TitlebarState::OverlayHover {
            f32::from(t.titlebar_h) + 12.
        } else {
            12.
        };
        if fullscreen {
            top.max(crate::theme::FLOAT_GAP + (f32::from(t.control_h_md) + 8.).max(36.))
        } else {
            top
        }
    }
}

/// Resolves outer margin, max width, and capsule framing for floating/hover docks.
pub(in crate::ui) fn resolve_floating_dock_geometry(
    shell: EffectiveShellConfig,
) -> FloatingDockGeometry {
    let default_capsule = shell.dock_style == DockStyle::Floating;
    // EffectiveShellConfig validates plugin hints before they reach the view.
    let (margin_bottom, margin_x) = match shell.dock_margin {
        Some(m) => (m, m),
        None if default_capsule => (8., 12.),
        None => (0., 0.),
    };
    let max_width = match shell.floating_dock_max_width {
        Some(0.) => None,
        Some(width) => Some(width),
        None => default_capsule.then_some(FLOATING_DOCK_MAX_W),
    };
    let capsule = margin_bottom > 0.0 || margin_x > 0.0 || max_width.is_some();
    FloatingDockGeometry {
        margin_bottom,
        margin_x,
        max_width,
        capsule,
    }
}

/// Single-source-of-truth placement rule for the bottom playback bar:
/// - Hidden on empty home state or when suppressed by a custom plugin workbench, photo gallery,
///   or bottom sidebar drawer.
/// - Flex-docked below `#video` iff windowed AND `DockStyle::Standard` AND
///   `TimelineVisibility::Always`.
/// - Overlaid on `#video` in fullscreen (auto-hide on bottom-edge hover), for
///   `DockStyle::Floating` (any visibility), and for `TimelineVisibility::Auto`/`Never`.
pub(in crate::ui) const fn resolve_dock_state(
    shell: EffectiveShellConfig,
    fullscreen: bool,
    has_media: bool,
    dock_suppressed: bool,
) -> DockState {
    if !has_media || dock_suppressed {
        DockState::Hidden
    } else if !fullscreen
        && matches!(shell.dock_style, DockStyle::Standard)
        && matches!(shell.timeline_visibility, TimelineVisibility::Always)
    {
        DockState::Docked
    } else {
        DockState::Overlay
    }
}

/// Resolves orthogonal titlebar, dock, divider, and drag-window presentation flags.
pub(in crate::ui) fn resolve_shell_presentation(
    shell: EffectiveShellConfig,
    fullscreen: bool,
    has_media: bool,
    sidebar_docked: bool,
    dock_suppressed: bool,
) -> ShellPresentation {
    // While browsing, the same header spans the sidebar and the player. Over media
    // alone it is an overlay, so revealing it never changes the video surface.
    // macOS provides its own fullscreen controls. Windows needs the Iris header
    // even for the standard frame, without reserving any video layout height.
    let titlebar = if fullscreen && !crate::platform::IS_WINDOWS {
        TitlebarState::Hidden
    } else if fullscreen || (shell.frame == WindowFrame::Frameless && has_media && !sidebar_docked)
    {
        TitlebarState::OverlayHover
    } else {
        TitlebarState::Docked
    };
    let dock = resolve_dock_state(shell, fullscreen, has_media, dock_suppressed);
    let floating_dock = if dock == DockState::Docked {
        FloatingDockGeometry::EDGE_FLUSH
    } else {
        resolve_floating_dock_geometry(shell)
    };
    ShellPresentation {
        titlebar,
        dock,
        has_media,
        floating_dock,
        viewport_drag_window: !fullscreen,
        hide_dividers: shell.hide_dividers,
    }
}

/// Computes `(chrome_w, chrome_h)` consumed by docked host chrome (docked sidebar,
/// docked titlebar, and flow-docked bottom bar) for Fit-to-Video window sizing.
pub(in crate::ui) fn compute_fit_chrome_insets(
    pres: ShellPresentation,
    docked_sidebar: bool,
    sidebar_w: f32,
    titlebar_h: f32,
    dock_h: f32,
) -> (f32, f32) {
    let width = if docked_sidebar { sidebar_w } else { 0. };
    let mut height = if pres.titlebar == TitlebarState::Docked {
        titlebar_h
    } else {
        0.
    };
    if pres.dock == DockState::Docked && dock_h.is_finite() && dock_h > 0. {
        height += dock_h;
    }
    (width, height)
}

/// Returns whether `hide_check` needs to keep polling `platform::is_cursor_inside_window` while
/// `titlebar_hover` is active in an overlay or the macOS window control group:
/// - macOS: GPUI 0.3.0 installs an `NSTrackingArea` on `contentView` for live `MouseExitEvent`,
///   while native screen coordinates also cover exits through the traffic-light/pin group
///   and a pointer on a different display when the fullscreen window remains active.
/// - Windows: `WindowControlArea` caption buttons are Win32 non-client areas (`HTMINBUTTON` /
///   `HTMAXBUTTON` / `HTCLOSE`), and GPUI 0.3.0's `WM_MOUSELEAVE` / `WM_NCMOUSELEAVE` handler
///   updates `hovered` without dispatching `MouseExitEvent`, so exiting through the top or right
///   window edge relies on polling live cursor bounds via `platform::is_cursor_inside_window`.
pub(super) fn should_poll_titlebar_hover(
    presentation: ShellPresentation,
    titlebar_hover: bool,
) -> bool {
    titlebar_hover
        && match presentation.titlebar {
            TitlebarState::Docked => crate::platform::IS_MACOS,
            TitlebarState::OverlayHover => true,
            TitlebarState::Hidden => false,
        }
}

/// Computes the usable horizontal width available to the dock controls row.
pub(in crate::ui) fn compute_dock_available_width(
    viewport_w: f32,
    docked_sidebar_width: f32,
    floating_geom: FloatingDockGeometry,
) -> f32 {
    let inner = (viewport_w - docked_sidebar_width - floating_geom.margin_x * 2.).max(0.);
    floating_geom.max_width.map_or(inner, |cap| inner.min(cap))
}

/// True when opening a currently collapsed sidebar should present it as a transient
/// floating drawer (`DirectoryPopup::Manual`) instead of persisting `directory_open = true`:
/// - Responsive floating layouts (fullscreen, narrow `< 824px`, or portrait);
/// - Windowed edge-hover auto-hide mode (`windowed_edge_hover_sidebar`), so opening Browse
///   from a shortcut or command never leaves the sidebar permanently docked;
/// - Window Fit-to-Video mode (`fit_window_to_video`), so opening Browse for WebDAV/plugin
///   sources never pauses fitting or persists `directory_open = true` into subsequent opens.
pub(in crate::ui) const fn sidebar_opens_as_overlay(
    sidebar_floats: bool,
    docked_sidebar_open: bool,
    windowed_edge_hover_sidebar: bool,
    fit_window_to_video: bool,
) -> bool {
    sidebar_floats || (!docked_sidebar_open && (windowed_edge_hover_sidebar || fit_window_to_video))
}

impl WindowShell {
    pub(in crate::ui) fn dock_width_for(&self, viewport_w: f32) -> f32 {
        compute_dock_available_width(
            viewport_w,
            self.docked_sidebar_width(viewport_w),
            self.shell_presentation().floating_dock,
        )
    }

    #[inline]
    fn dock_suppressed(&self) -> bool {
        self.app.active_custom_workbench().is_some()
            || self.gallery_open()
            || self.bottom_drawer_open()
    }

    /// True when the bottom control bar is mounted as a flex-docked sibling below `#video`
    /// (windowed `DockStyle::Standard` + `TimelineVisibility::Always` with active media, outside
    /// custom workbenches, photo gallery, and bottom drawer).
    pub(in crate::ui) fn dock_is_flow_docked(&self) -> bool {
        self.shell_presentation().dock == DockState::Docked
    }

    pub(in crate::ui) fn visible_dock_kind(&self) -> Option<Kind> {
        let pres = self.shell_presentation();
        match pres.dock {
            DockState::Hidden => None,
            DockState::Docked => self.playback_view().kind(),
            DockState::Overlay => self.playback_view().kind().filter(|_| {
                self.chrome.dock_revealed
                    || (!self.is_fullscreen()
                        && self.effective_shell_config().timeline_visibility
                            == TimelineVisibility::Always)
            }),
        }
    }

    /// Media kind rendered in the flex-docked bottom bar below `#video`.
    /// Strictly mutually exclusive with [`Self::overlay_dock_kind`].
    pub(in crate::ui) fn flow_docked_dock_kind(&self) -> Option<Kind> {
        (self.shell_presentation().dock == DockState::Docked)
            .then(|| self.playback_view().kind())
            .flatten()
    }

    /// Media kind rendered in the overlaid bottom bar inside `#video`.
    /// Strictly mutually exclusive with [`Self::flow_docked_dock_kind`].
    pub(in crate::ui) fn overlay_dock_kind(&self) -> Option<Kind> {
        (self.shell_presentation().dock == DockState::Overlay)
            .then(|| self.visible_dock_kind())
            .flatten()
    }

    pub(in crate::ui) fn dock_is_visible(&self) -> bool {
        self.visible_dock_kind().is_some()
    }

    pub(in crate::ui) fn bottom_drawer_open(&self) -> bool {
        self.app.active_custom_workbench().is_none()
            && self.sidebar_is_bottom_drawer()
            && self.overlays.dir_popup.is_open()
    }

    /// True when the sidebar is currently open as a floating overlay (`dir_popup`) rather than docked.
    pub(in crate::ui) fn floating_sidebar_open(&self) -> bool {
        self.app.active_custom_workbench().is_none()
            && !self.docked_sidebar_open()
            && !self.page_open()
            && self.overlays.dir_popup.is_open()
    }

    pub(in crate::ui) fn sidebar_is_visible(&self) -> bool {
        self.docked_sidebar_open() || self.floating_sidebar_open()
    }

    pub(in crate::ui) fn docked_sidebar_width(&self, viewport_w: f32) -> f32 {
        let insets = self.panel_insets(viewport_w, self.chrome.last_viewport_h);
        insets.left + insets.right
    }

    #[inline]
    pub(in crate::ui) fn effective_shell_config(&self) -> EffectiveShellConfig {
        let mut config = self.chrome.cached_shell_config;
        if self.is_portrait_window() {
            return EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Floating);
        }
        if self.page_open() {
            // The control bar serves the whole page and never fits inside the small picture.
            config.dock_style = DockStyle::Standard;
            config.timeline_visibility = TimelineVisibility::Always;
        }
        config
    }

    pub(in crate::ui) fn refresh_cached_shell_config(&mut self) {
        self.chrome.cached_shell_config = self.app.effective_shell_config();
    }

    pub(in crate::ui) fn shell_presentation(&self) -> ShellPresentation {
        resolve_shell_presentation(
            self.effective_shell_config(),
            self.is_fullscreen(),
            self.playback_view().kind().is_some(),
            self.panels_reserve_space(),
            self.dock_suppressed(),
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

    /// True when opening or switching sidebar focus should use a transient floating drawer
    /// (`DirectoryPopup::Manual`) instead of persisting `directory_open = true`.
    pub(in crate::ui) fn opens_sidebar_as_overlay(&self) -> bool {
        self.is_portrait_window()
            || sidebar_opens_as_overlay(
                self.sidebar_floats(),
                self.docked_sidebar_open(),
                self.settings().windowed_edge_hover_sidebar,
                self.effective_shell_config().fit_window_to_video,
            )
    }

    /// The sidebar renders as a full-width bottom drawer (`vp_w < 560` or portrait `vp_h > vp_w * 1.25`).
    pub(in crate::ui) fn sidebar_is_bottom_drawer(&self) -> bool {
        self.sidebar_layout_mode().is_bottom_drawer()
    }

    /// Dismisses an open floating / bottom drawer sidebar (e.g. on scrim click or starting playback).
    pub(in crate::ui) fn dismiss_floating_sidebar_if_open(&mut self, cx: &mut Context<Self>) {
        if self.floating_sidebar_open() {
            self.overlays.dir_popup = super::DirectoryPopup::Hidden;
            self.cancel_edge_hover_dwell();
            self.on_sidebar_hidden(None, cx);
            self.notify_ui(cx);
        }
    }

    /// The persistent native panel group is enabled in the player. Actual insets depend on placement.
    pub(in crate::ui) fn docked_sidebar_open(&self) -> bool {
        self.app.active_custom_workbench().is_none()
            && !self.is_fullscreen()
            && !self.page_open()
            && !self.is_portrait_window()
            && self.settings().directory_open
    }

    /// Rendered logical width of the sidebar body (full viewport width for bottom drawer).
    pub(in crate::ui) fn effective_sidebar_content_width(&self, viewport_w: f32) -> f32 {
        let live_vw = if viewport_w.is_finite() && viewport_w > 0.0 {
            viewport_w
        } else {
            self.chrome.last_viewport_w
        };
        if let Some(width) = self.browse_panel_width(live_vw) {
            return width;
        }
        let mode =
            resolve_sidebar_layout_mode(live_vw, self.chrome.last_viewport_h, self.is_fullscreen());
        if mode.is_bottom_drawer() {
            live_vw
        } else {
            self.effective_sidebar_width_for(
                live_vw,
                mode.is_floating() || self.floating_sidebar_open(),
            )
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
        let live_vw = if viewport_w.is_finite() && viewport_w > 0.0 {
            viewport_w
        } else {
            self.chrome.last_viewport_w
        };
        let width = self.sidebar_width_resolver(floating)(live_vw);
        if floating {
            compute_side_drawer_width(width, live_vw, self.is_fullscreen())
        } else {
            width
        }
    }

    /// Use the same viewport cap and auto sizing for rendering and for prospective window sizes.
    pub(super) fn sidebar_width_resolver(&self, floating: bool) -> impl Fn(f32) -> f32 + use<> {
        let s = self.settings();
        let (custom_width, auto_width, density, ui_scale) = (
            s.directory_width,
            s.directory_width_auto,
            s.sidebar_row_density,
            s.ui_size.layout_scale(),
        );
        let fixed_ref =
            (!floating && self.effective_shell_config().fit_window_to_video).then(|| {
                self.chrome
                    .geometry
                    .last_windowed_display_work_w()
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .map_or(DEFAULT_WINDOW_SIZE.0, |w| w * 0.85)
            });
        move |viewport_w| {
            let ref_width = fixed_ref.unwrap_or(if viewport_w > 0.0 {
                viewport_w
            } else {
                DEFAULT_WINDOW_SIZE.0
            });
            resolve_responsive_sidebar_width(SidebarWidthParams {
                custom_width,
                auto_width,
                density,
                ui_scale,
                ref_width,
                viewport_w,
                floating,
            })
        }
    }

    #[inline]
    pub(in crate::ui) fn hide_shell_dividers(&self) -> bool {
        self.effective_shell_config().hide_dividers
    }

    #[inline]
    pub(in crate::ui) fn viewport_drag_window_active(&self) -> bool {
        self.shell_presentation().viewport_drag_window
    }

    pub(in crate::ui) fn show_overlay_titlebar(&self) -> bool {
        self.shell_presentation().titlebar == TitlebarState::OverlayHover
            && !self.has_active_modal()
            && (self.app_menu_visible()
                || self.overlays.popover == Some(crate::ui::state::PopoverKind::Presets)
                || (self.overlays.dir_popup.is_open() && !self.sidebar_is_bottom_drawer())
                || (self.chrome.titlebar_hover && !self.has_blocking_overlay()))
    }

    pub(in crate::ui) fn titlebar_visible(&self) -> bool {
        self.shell_presentation().titlebar == TitlebarState::Docked || self.show_overlay_titlebar()
    }

    pub(in crate::ui) fn should_show_macos_traffic_lights(&self) -> bool {
        self.is_fullscreen() || self.titlebar_visible()
    }
}

#[cfg(test)]
mod tests {
    use iris_api::{UiShellSpec, UiThemeSpec};
    use iris_app::{EffectiveShellConfig, SidebarWidthParams, resolve_responsive_sidebar_width};
    use iris_core::settings::{
        DockStyle, FitWindowToVideoPreference, Settings, SidebarRowDensity, TimelineVisibility,
        WindowFrame,
    };

    use super::{
        DockState, FloatingDockGeometry, TitlebarState, compute_dock_available_width,
        compute_fit_chrome_insets, resolve_dock_state, resolve_floating_dock_geometry,
        resolve_shell_presentation, should_poll_titlebar_hover,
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
                    let pres = resolve_shell_presentation(config, false, true, open, false);
                    let video_y = if pres.titlebar == TitlebarState::Docked {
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
                    let document = resolve_shell_presentation(config, true, false, open, false);
                    let controls_top = document.document_controls_top(true, &tokens);
                    assert!(
                        controls_top >= crate::theme::FLOAT_GAP + f32::from(tokens.control_h_md)
                    );
                    if crate::platform::IS_WINDOWS {
                        assert!(controls_top >= f32::from(tokens.titlebar_h));
                    }
                    if pres.titlebar == TitlebarState::Docked {
                        assert_eq!(pres.document_controls_top(false, &tokens), 0.);
                    }
                    let fullscreen = resolve_shell_presentation(config, true, true, open, false);
                    if crate::platform::IS_WINDOWS {
                        assert!(
                            fullscreen.inspector_top(true, &tokens) * 2. >= caption_bottom + 24.
                        );
                        assert!(fullscreen.top_hover_height(&tokens) >= tokens.titlebar_h);
                    } else {
                        assert_eq!(
                            fullscreen.top_hover_height(&tokens),
                            tokens.control_h_md + gpui::px(crate::theme::FLOAT_GAP + 12.)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn titlebar_follows_window_and_content_independently_of_dock_style() {
        for frame in [WindowFrame::Standard, WindowFrame::Frameless] {
            for dock in [DockStyle::Standard, DockStyle::Floating] {
                let config = EffectiveShellConfig::preset(frame, dock);
                for media in [false, true] {
                    for sidebar in [false, true] {
                        let pres = resolve_shell_presentation(config, false, media, sidebar, false);
                        let overlay = frame == WindowFrame::Frameless && media && !sidebar;
                        assert_eq!(
                            pres.titlebar,
                            if overlay {
                                TitlebarState::OverlayHover
                            } else {
                                TitlebarState::Docked
                            }
                        );
                        assert!(pres.viewport_drag_window);
                        assert_eq!(pres.has_media, media);
                        assert_eq!(pres.floating_dock.capsule, dock == DockStyle::Floating);
                        assert_eq!(
                            should_poll_titlebar_hover(pres, true),
                            overlay || crate::platform::IS_MACOS
                        );
                        assert!(!should_poll_titlebar_hover(pres, false));
                        let fullscreen =
                            resolve_shell_presentation(config, true, media, sidebar, false);
                        assert_eq!(
                            fullscreen.titlebar,
                            if crate::platform::IS_WINDOWS {
                                TitlebarState::OverlayHover
                            } else {
                                TitlebarState::Hidden
                            }
                        );
                        assert!(!fullscreen.viewport_drag_window);
                        assert_eq!(
                            should_poll_titlebar_hover(fullscreen, true),
                            crate::platform::IS_WINDOWS
                        );
                        assert!(!should_poll_titlebar_hover(fullscreen, false));
                    }
                }
            }
        }
    }

    #[test]
    fn floating_and_dock_modes_respect_margins_and_max_width() {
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
            compute_dock_available_width(1440.0, 0.0, fg),
            FLOATING_DOCK_MAX_W
        );
        // Edge-flush full-width appearance override (`floating_dock_max_width: 0`, `dock_margin: 0`).
        let frameless_settings = Settings {
            window_frame: WindowFrame::Frameless,
            dock_style: DockStyle::Standard,
            fit_window_to_video: FitWindowToVideoPreference::Off,
            ..Settings::default()
        };
        let custom_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
                hide_dividers: Some(false),
                floating_dock_max_width: Some(0.0),
                dock_margin: Some(0.0),
            }),
            ..Default::default()
        };
        let custom = EffectiveShellConfig::resolve(&frameless_settings, Some(&custom_spec));
        assert_eq!(custom.frame, WindowFrame::Frameless);
        assert_eq!(custom.dock_style, DockStyle::Standard);
        assert!(!custom.fit_window_to_video);
        assert!(!custom.hide_dividers);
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
        assert_eq!(compute_dock_available_width(1200.0, 240.0, cg), 960.0);

        // Custom wide capsule (`max_width = 1100`, `margin = 20`).
        let capsule_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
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
        assert_eq!(compute_dock_available_width(1400.0, 0.0, cap_g), 1100.0);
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
    fn dock_flow_docks_only_for_standard_always_with_active_unsuppressed_media() {
        for frame in [WindowFrame::Standard, WindowFrame::Frameless] {
            for dock_style in [DockStyle::Standard, DockStyle::Floating] {
                for vis in [
                    TimelineVisibility::Auto,
                    TimelineVisibility::Always,
                    TimelineVisibility::Never,
                ] {
                    let mut config = EffectiveShellConfig::preset(frame, dock_style);
                    config.timeline_visibility = vis;
                    for fullscreen in [false, true] {
                        for has_media in [false, true] {
                            for sidebar_docked in [false, true] {
                                for dock_suppressed in [false, true] {
                                    let expected = if !has_media || dock_suppressed {
                                        DockState::Hidden
                                    } else if !fullscreen
                                        && dock_style == DockStyle::Standard
                                        && vis == TimelineVisibility::Always
                                    {
                                        DockState::Docked
                                    } else {
                                        DockState::Overlay
                                    };
                                    assert_eq!(
                                        resolve_dock_state(
                                            config,
                                            fullscreen,
                                            has_media,
                                            dock_suppressed
                                        ),
                                        expected,
                                        "frame={frame:?} dock={dock_style:?} vis={vis:?} fs={fullscreen} media={has_media} sup={dock_suppressed}"
                                    );
                                    let pres = resolve_shell_presentation(
                                        config,
                                        fullscreen,
                                        has_media,
                                        sidebar_docked,
                                        dock_suppressed,
                                    );
                                    assert_eq!(pres.dock, expected);
                                    if expected == DockState::Docked {
                                        assert_eq!(
                                            pres.floating_dock,
                                            FloatingDockGeometry::EDGE_FLUSH
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn flow_docked_bar_ignores_plugin_capsule_hints_and_uses_full_player_width() {
        let capsule_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
                floating_dock_max_width: Some(720.0),
                dock_margin: Some(16.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let always_std = Settings {
            dock_style: DockStyle::Standard,
            timeline_visibility: TimelineVisibility::Always,
            ..Settings::default()
        };
        let cfg = EffectiveShellConfig::resolve(&always_std, Some(&capsule_spec));
        let pres = resolve_shell_presentation(cfg, false, true, false, false);
        assert_eq!(pres.dock, DockState::Docked);
        assert_eq!(pres.floating_dock, FloatingDockGeometry::EDGE_FLUSH);
        assert_eq!(
            compute_dock_available_width(1400.0, 260.0, pres.floating_dock),
            1140.0
        );

        // Switching to `Auto` restores the theme's floating overlay capsule geometry.
        let auto_std = Settings {
            dock_style: DockStyle::Standard,
            timeline_visibility: TimelineVisibility::Auto,
            ..Settings::default()
        };
        let auto_cfg = EffectiveShellConfig::resolve(&auto_std, Some(&capsule_spec));
        let auto_pres = resolve_shell_presentation(auto_cfg, false, true, false, false);
        assert_eq!(auto_pres.dock, DockState::Overlay);
        assert!(auto_pres.floating_dock.capsule);
        assert_eq!(auto_pres.floating_dock.margin_bottom, 16.0);
        assert_eq!(auto_pres.floating_dock.max_width, Some(720.0));
    }

    #[test]
    fn fit_chrome_insets_include_flow_docked_bar_and_omit_overlaid_or_hidden_docks() {
        let titlebar_h = 32.0;
        let dock_h = 58.0;
        let sidebar_w = 260.0;

        let make_cfg = |frame, dock_style, vis| {
            let mut cfg = EffectiveShellConfig::preset(frame, dock_style);
            cfg.timeline_visibility = vis;
            cfg
        };

        // 1. Standard + Always + active media: adds docked bar height in both Standard & Frameless.
        let std_always = make_cfg(
            WindowFrame::Standard,
            DockStyle::Standard,
            TimelineVisibility::Always,
        );
        let pres = resolve_shell_presentation(std_always, false, true, false, false);
        assert_eq!(
            compute_fit_chrome_insets(pres, false, sidebar_w, titlebar_h, dock_h),
            (0.0, titlebar_h + dock_h)
        );
        let pres_sb = resolve_shell_presentation(std_always, false, true, true, false);
        assert_eq!(
            compute_fit_chrome_insets(pres_sb, true, sidebar_w, titlebar_h, dock_h),
            (sidebar_w, titlebar_h + dock_h)
        );

        let frameless_always = make_cfg(
            WindowFrame::Frameless,
            DockStyle::Standard,
            TimelineVisibility::Always,
        );
        let pres_fl = resolve_shell_presentation(frameless_always, false, true, false, false);
        assert_eq!(pres_fl.titlebar, TitlebarState::OverlayHover);
        assert_eq!(pres_fl.dock, DockState::Docked);
        assert_eq!(
            compute_fit_chrome_insets(pres_fl, false, sidebar_w, titlebar_h, dock_h),
            (0.0, dock_h)
        );

        // 2. Empty home state (`has_media = false`) or suppressed (custom workbench): omits dock_h.
        let pres_empty = resolve_shell_presentation(std_always, false, false, false, false);
        assert_eq!(
            compute_fit_chrome_insets(pres_empty, false, sidebar_w, titlebar_h, dock_h),
            (0.0, titlebar_h)
        );
        let pres_wb = resolve_shell_presentation(std_always, false, true, false, true);
        assert_eq!(
            compute_fit_chrome_insets(pres_wb, false, sidebar_w, titlebar_h, dock_h),
            (0.0, titlebar_h)
        );

        // 3. Overlaid configurations (`Standard + Auto`, `Standard + Never`, `Floating + Always/Auto`): omit dock_h.
        for (dock_style, vis) in [
            (DockStyle::Standard, TimelineVisibility::Auto),
            (DockStyle::Standard, TimelineVisibility::Never),
            (DockStyle::Floating, TimelineVisibility::Always),
            (DockStyle::Floating, TimelineVisibility::Auto),
        ] {
            let cfg = make_cfg(WindowFrame::Standard, dock_style, vis);
            let pres_ov = resolve_shell_presentation(cfg, false, true, false, false);
            assert_eq!(pres_ov.dock, DockState::Overlay);
            assert_eq!(
                compute_fit_chrome_insets(pres_ov, false, sidebar_w, titlebar_h, dock_h),
                (0.0, titlebar_h)
            );

            let fl_cfg = make_cfg(WindowFrame::Frameless, dock_style, vis);
            let pres_fl_ov = resolve_shell_presentation(fl_cfg, false, true, false, false);
            assert_eq!(
                compute_fit_chrome_insets(pres_fl_ov, false, sidebar_w, titlebar_h, dock_h),
                (0.0, 0.0)
            );
        }
    }

    #[test]
    fn sidebar_opens_as_overlay_protects_edge_hover_and_fit_to_video_without_breaking_docking() {
        // Wide window with neither auto-hide nor fit-to-video still docks normally.
        assert!(!super::sidebar_opens_as_overlay(false, false, false, false));

        // Responsive floating layouts (fullscreen, narrow, portrait) always open as overlay.
        assert!(super::sidebar_opens_as_overlay(true, false, false, false));
        assert!(super::sidebar_opens_as_overlay(true, true, false, false));

        // Collapsed sidebar under windowed edge-hover auto-hide (#394) or fit-to-video (#392)
        // opens as a transient overlay so picking WebDAV/media auto-hides and preserves fitting.
        assert!(super::sidebar_opens_as_overlay(false, false, true, false));
        assert!(super::sidebar_opens_as_overlay(false, false, false, true));
        assert!(super::sidebar_opens_as_overlay(false, false, true, true));

        // An already-docked sidebar on a wide window stays docked until explicitly collapsed.
        assert!(!super::sidebar_opens_as_overlay(false, true, true, false));
        assert!(!super::sidebar_opens_as_overlay(false, true, false, true));
    }
}
