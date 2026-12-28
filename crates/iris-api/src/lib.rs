//! Iris Wasm plugin protocol 2. Use `v2` for the versioned wire contract;
//! common UI and native media value types remain available at the crate root.
pub mod content;
pub mod font;
pub mod i18n;
mod integer;
pub mod manifest;
pub mod overlay;
mod panel;
pub mod preset;
pub mod source;
pub mod svg;
pub mod v2;
pub mod version;
pub use panel::*;
pub mod workbench;
pub mod workbench_view;
pub use font::{
    MAX_FONT_BYTES, MAX_THEME_FONTS, RESERVED_SCOPED_FONT_PREFIX, ValidatedFontInfo,
    is_reserved_scoped_font_family, is_safe_font_asset_path, is_valid_font_slot,
    rewrite_sfnt_family_name, scoped_font_family_name, sfnt_table_checksum, validate_sfnt_font,
};
pub use i18n::{
    LocaleCatalog, PluginLocalesSpec, format_message, format_message_with_fallback,
    is_valid_locale_tag, resolve_locale_tag,
};
pub use manifest::{
    CommandSpec, SourceProviderSpec, is_bidi_control, is_reserved_official_id, is_safe_asset_path,
    is_valid_id, validate_package_path, validate_single_line, validate_text,
};
pub use overlay::{OverlayNode, TextAlign};
pub use preset::{
    BUILTIN_THEME_IDS, PresetAssOverride, PresetDockStyle, PresetLayoutSpec, PresetOnEof,
    PresetOsdAnchor, PresetPhotoDefault, PresetPlaybackSpec, PresetSide, PresetSpec,
    PresetThemeSpec, PresetWindowFrame, validate_preset_spec,
};
pub use source::{
    MediaKind, RemoteResource, SourceEntryKind, SourceErrorKind, SourceManageAction, StreamVariant,
};
pub use svg::{
    MAX_SVG_BYTES, ParsedSafeSvg, parse_safe_svg, parse_safe_svg_str, validate_safe_svg,
    validate_safe_svg_str,
};
pub use v2::enhance::has_forbidden_encoded_path_chars;
pub use v2::manifest::{validate_network_declaration, validate_url_pattern};
pub use version::{ApiCompatibility, ApiVersion, check_api_compatibility};
pub use workbench::{
    AspectMode, AudioChannelsMode, AudioEqPreset, ButtonSpec, Color, DeinterlaceMode,
    FieldCondition, LayoutDirection, MAX_THEME_ICONS, ModalAction, ModalStatus, PluginModal,
    QueueOrder, SelectOption, SidebarPanel, SidebarSection, SidebarTab, StatusBadge, ThemeMode,
    ToolbarButton, UiShellSpec, UiThemeSpec, ViewTimer, Widget, is_valid_hex_color,
    validate_theme_spec,
};
pub use workbench_view::{
    ArcDragSample, ArcEdge, ArcSpec, AuxiliaryWindowSpec, ButtonShape, CatalogSource,
    ComponentContract, ComponentField, ComponentFormat, ComponentOperation, ComponentPresentation,
    DecorClock, DecorNode, DerivedWorkbenchScope, FlowAlign, FlowDirection, GridMetrics,
    ImageBindSpec, RangeShape, TextFormat, TextSpec, ViewAction, ViewBinding, ViewNode,
    WorkbenchDiagnostic, WorkbenchRole, WorkbenchSpec, WorkbenchValidationContext,
    WorkbenchViewDoc, WorkbenchWindowSpec, is_valid_workbench_window_size, validate_decor_nodes,
    validate_workbench_view,
};
/// Canonical package/control protocol. ABI has its own versioned constant.
pub const PROTOCOL_VERSION: u32 = 2;
/// Canonical plugin interface version decoupled from host application version.
pub const PLUGIN_API_VERSION: &str = "0.0.10";

/// Portrait window, source actions, video read-ahead and swipe frames.
pub const PORTRAIT_PLAYBACK_API: ApiVersion = ApiVersion {
    major: 0,
    minor: 0,
    patch: 10,
};

pub const CATALOG_API: ApiVersion = ApiVersion {
    major: 0,
    minor: 1,
    patch: 8,
};
/// First manifest version supporting source playback extensions.
pub const PLAYBACK_API: ApiVersion = ApiVersion {
    major: 0,
    minor: 1,
    patch: 3,
};
/// First manifest version supporting isolated bundled fonts and RTL layout mirroring.
pub const WORKBENCH_EXT_API: ApiVersion = ApiVersion {
    major: 0,
    minor: 1,
    patch: 5,
};
/// Maximum byte size for a declarative workbench view JSON document (matches host `MESSAGE_LIMIT`).
pub const VIEW_JSON_LIMIT: usize = v2::MESSAGE_LIMIT;
/// Maximum byte size for a packaged locale catalog JSON document (matches host `MESSAGE_LIMIT`).
pub const LOCALE_JSON_LIMIT: usize = v2::MESSAGE_LIMIT;
/// Maximum byte size of a compressed/stored `.irisplugin` package archive (32 MiB).
pub const PACKAGE_LIMIT: usize = 32 << 20;
/// Maximum expanded total byte size of all files in a plugin package (64 MiB).
pub const EXPANDED_LIMIT: usize = 64 << 20;
/// Maximum byte size of `plugin.wasm` (16 MiB).
pub const WASM_LIMIT: usize = 16 << 20;
/// Maximum total entry count (files + directories) in a plugin package or dev directory.
pub const ENTRY_LIMIT: usize = 1024;

#[cfg(test)]
mod tests {
    #[test]
    fn wire_compatibility_is_independent_of_rust_source_breaks() {
        // Published SDK 0.1.x constructs SubtitleTranslateRequest without endpoint_index.
        // Its ^0.1 dependency must never select this Rust type.
        let rust = super::ApiVersion::parse(env!("CARGO_PKG_VERSION")).unwrap();
        assert_eq!((rust.major, rust.minor), (0, 0));
        assert!(rust.patch >= 9);
        for version in [
            "0.0.3", "0.1.0", "0.1.1", "0.1.2", "0.1.3", "0.1.4", "0.1.5",
        ] {
            assert!(
                super::check_api_compatibility(Some(version), super::PLUGIN_API_VERSION)
                    .is_compatible()
            );
        }
    }
}
