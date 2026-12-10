//! Iris Wasm plugin protocol 2. Use `v2` for the versioned wire contract;
//! common UI and native media value types remain available at the crate root.
mod integer;
pub mod manifest;
pub mod overlay;
pub mod preset;
pub mod source;
pub mod v2;
pub mod version;
pub mod workbench;
pub use manifest::{CommandSpec, SourceProviderSpec, is_valid_id};
pub use overlay::{OverlayNode, TextAlign};
pub use preset::{
    BUILTIN_THEME_IDS, PresetAssOverride, PresetChromeStyle, PresetFitWindow, PresetLayoutSpec,
    PresetOnEof, PresetOsdAnchor, PresetPhotoDefault, PresetPlaybackSpec, PresetSide, PresetSpec,
    PresetThemeSpec,
};
pub use source::{MediaKind, RemoteResource, SourceEntryKind, SourceManageAction, StreamVariant};
pub use version::{ApiCompatibility, ApiVersion, check_api_compatibility};
pub use workbench::{
    AspectMode, AudioChannelsMode, AudioEqPreset, ButtonSpec, ChromeStyle, Color, ControlDensity,
    DeinterlaceMode, DockMode, PluginModal, QueueOrder, SelectOption, SidebarEntryPlacement,
    SidebarPanel, SidebarSection, SidebarTab, StatusBadge, ThemeMode, TitlebarMode, ToolbarButton,
    UiShellSpec, UiThemeSpec, ViewTimer, Widget, is_valid_hex_color,
};
/// Canonical package/control protocol. ABI has its own versioned constant.
pub const PROTOCOL_VERSION: u32 = 2;
/// Canonical plugin interface version decoupled from host application version.
pub const PLUGIN_API_VERSION: &str = "0.0.1";

#[cfg(test)]
mod tests {
    #[test]
    fn plugin_api_version_matches_cargo_pkg_version() {
        assert_eq!(super::PLUGIN_API_VERSION, env!("CARGO_PKG_VERSION"));
    }
}
