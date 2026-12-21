//! Window layout shared by rendering, pointer handling and video geometry.

use gpui::Context;
use iris_app::{
    EffectiveShellConfig, SidebarLayoutMode, SidebarWidthParams, compute_side_drawer_width,
    resolve_responsive_sidebar_width, resolve_sidebar_layout_mode, sidebar_is_narrow_at,
};
use iris_core::library::Kind;
use iris_core::settings::{DEFAULT_WINDOW_SIZE, DockStyle, WindowFrame};

use crate::ui::WindowShell;
use crate::ui::controls::FLOATING_DOCK_MAX_W;

/// Runtime titlebar presentation state derived from [`EffectiveShellConfig`] and live window state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum TitlebarState {
    Docked,
    OverlayHover,
    Hidden,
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

/// Orthogonal runtime presentation flags derived from [`EffectiveShellConfig`] plus
/// live window state (`fullscreen`, `has_media`, `sidebar_docked`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct ShellPresentation {
    pub(in crate::ui) titlebar: TitlebarState,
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

/// Resolves orthogonal titlebar, dock, divider, and drag-window presentation flags.
pub(in crate::ui) fn resolve_shell_presentation(
    shell: EffectiveShellConfig,
    fullscreen: bool,
    has_media: bool,
    sidebar_docked: bool,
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
    ShellPresentation {
        titlebar,
        has_media,
        floating_dock: resolve_floating_dock_geometry(shell),
        viewport_drag_window: !fullscreen && shell.frame == WindowFrame::Frameless,
        hide_dividers: shell.hide_dividers,
    }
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

impl WindowShell {
    pub(in crate::ui) fn dock_width_for(&self, viewport_w: f32) -> f32 {
        compute_dock_available_width(
            viewport_w,
            self.docked_sidebar_width(viewport_w),
            self.shell_presentation().floating_dock,
        )
    }

    pub(in crate::ui) fn visible_dock_kind(&self) -> Option<Kind> {
        self.playback_view().kind().filter(|_| {
            (self.chrome.dock_revealed
                || self.settings().timeline_visibility
                    == iris_core::settings::TimelineVisibility::Always)
                && !self.gallery_open()
                && !self.bottom_drawer_open()
        })
    }

    pub(in crate::ui) fn dock_is_visible(&self) -> bool {
        self.visible_dock_kind().is_some()
    }

    pub(in crate::ui) fn bottom_drawer_open(&self) -> bool {
        self.app.active_custom_workbench().is_none()
            && self.sidebar_is_bottom_drawer()
            && self.overlays.dir_popup.is_open()
    }

    pub(in crate::ui) fn sidebar_is_visible(&self) -> bool {
        if self.app.active_custom_workbench().is_some() {
            return false;
        }
        if self.sidebar_floats() {
            self.overlays.dir_popup.is_open()
        } else {
            self.settings().directory_open
        }
    }

    pub(in crate::ui) fn docked_sidebar_width(&self, viewport_w: f32) -> f32 {
        if self.docked_sidebar_open() {
            self.effective_sidebar_width_for(viewport_w, false)
        } else {
            0.
        }
    }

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
            self.clear_plugin_slider_drag();
            self.overlays.dir_popup = super::DirectoryPopup::Hidden;
            self.catalog_ui.sidebar_kb_active = false;
            self.catalog_ui.source_tab_dropdown_open = false;
            self.sync_view_timer(cx);
            self.notify_ui(cx);
        }
    }

    /// The sidebar is open and docked beside the video, taking layout width.
    pub(in crate::ui) fn docked_sidebar_open(&self) -> bool {
        self.app.active_custom_workbench().is_none()
            && !self.sidebar_floats()
            && self.settings().directory_open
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
        DockStyle, FitWindowToVideoPreference, Settings, SidebarRowDensity, WindowFrame,
    };

    use super::{
        FloatingDockGeometry, TitlebarState, compute_dock_available_width,
        resolve_floating_dock_geometry, resolve_shell_presentation, should_poll_titlebar_hover,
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
                    let fullscreen = resolve_shell_presentation(config, true, true, open);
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
                        let pres = resolve_shell_presentation(config, false, media, sidebar);
                        let overlay = frame == WindowFrame::Frameless && media && !sidebar;
                        assert_eq!(
                            pres.titlebar,
                            if overlay {
                                TitlebarState::OverlayHover
                            } else {
                                TitlebarState::Docked
                            }
                        );
                        assert_eq!(pres.viewport_drag_window, frame == WindowFrame::Frameless);
                        assert_eq!(pres.has_media, media);
                        assert_eq!(pres.floating_dock.capsule, dock == DockStyle::Floating);
                        assert_eq!(
                            should_poll_titlebar_hover(pres, true),
                            overlay || crate::platform::IS_MACOS
                        );
                        assert!(!should_poll_titlebar_hover(pres, false));
                        let fullscreen = resolve_shell_presentation(config, true, media, sidebar);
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
}
