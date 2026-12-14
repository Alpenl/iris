//! Iris Wasm plugin protocol 2. Use `v2` for the versioned wire contract;
//! common UI and native media value types remain available at the crate root.
pub mod i18n;
mod integer;
pub mod manifest;
pub mod overlay;
pub mod preset;
pub mod source;
pub mod v2;
pub mod version;
pub mod workbench;
pub mod workbench_view;
pub use i18n::{
    LocaleCatalog, PluginLocalesSpec, format_message, format_message_with_fallback,
    is_valid_locale_tag, resolve_locale_tag,
};
pub use manifest::{CommandSpec, SourceProviderSpec, is_safe_asset_path, is_valid_id};
pub use overlay::{OverlayNode, TextAlign};
pub use preset::{
    BUILTIN_THEME_IDS, PresetAssOverride, PresetDockStyle, PresetLayoutSpec, PresetOnEof,
    PresetOsdAnchor, PresetPhotoDefault, PresetPlaybackSpec, PresetSide, PresetSpec,
    PresetThemeSpec, PresetWindowFrame,
};
pub use source::{
    MediaKind, RemoteResource, SourceEntryKind, SourceErrorKind, SourceManageAction, StreamVariant,
};
pub use version::{ApiCompatibility, ApiVersion, check_api_compatibility};
pub use workbench::{
    AspectMode, AudioChannelsMode, AudioEqPreset, ButtonSpec, Color, DeinterlaceMode,
    FieldCondition, ModalAction, ModalStatus, PluginModal, QueueOrder, SelectOption, SidebarPanel,
    SidebarSection, SidebarTab, StatusBadge, ThemeMode, ToolbarButton, UiShellSpec, UiThemeSpec,
    ViewTimer, Widget, is_valid_hex_color,
};
pub use workbench_view::{
    ArcDragSample, ArcEdge, ArcSpec, AuxiliaryWindowSpec, ButtonShape, DecorClock, DecorNode,
    DerivedWorkbenchScope, FlowDirection, GridMetrics, ImageBindSpec, RangeShape, TextFormat,
    TextSpec, ViewAction, ViewBinding, ViewNode, WorkbenchDiagnostic, WorkbenchSpec,
    WorkbenchValidationContext, WorkbenchViewDoc, WorkbenchWindowSpec,
    is_valid_workbench_window_size, validate_decor_nodes, validate_workbench_view,
};
/// Canonical package/control protocol. ABI has its own versioned constant.
pub const PROTOCOL_VERSION: u32 = 2;
/// Canonical plugin interface version decoupled from host application version.
pub const PLUGIN_API_VERSION: &str = "0.0.3";

#[cfg(test)]
mod tests {
    #[test]
    fn plugin_api_version_matches_cargo_pkg_version() {
        assert_eq!(super::PLUGIN_API_VERSION, env!("CARGO_PKG_VERSION"));
    }
}
