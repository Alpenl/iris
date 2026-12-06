//! Iris Wasm plugin protocol 2. Use `v2` for the versioned wire contract;
//! common UI and native media value types remain available at the crate root.
mod integer;
pub mod manifest;
pub mod overlay;
pub mod source;
pub mod v2;
pub mod workbench;
pub use manifest::{CommandSpec, SourceProviderSpec, is_valid_id};
pub use overlay::{OverlayNode, TextAlign};
pub use source::{MediaKind, RemoteResource, SourceEntryKind, SourceManageAction, StreamVariant};
pub use workbench::{
    ButtonSpec, ChromeStyle, Color, ControlDensity, DockMode, PluginModal, SelectOption,
    SidebarEntryPlacement, SidebarPanel, SidebarSection, StatusBadge, ThemeMode, TitlebarMode,
    ToolbarButton, UiShellSpec, UiThemeSpec, ViewTimer, Widget, is_valid_hex_color,
};
/// Canonical package/control protocol. ABI has its own versioned constant.
pub const PROTOCOL_VERSION: u32 = 2;
