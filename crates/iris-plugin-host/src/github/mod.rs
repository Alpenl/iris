//! npm-style GitHub plugin installation specifiers, dual-channel GitHub Release
//! resolution (`SHA256SUMS` CDN + REST API fallback), and background update checks.

mod registry;
mod remote;
mod spec;
mod updater;

pub use registry::{
    DEFAULT_PLUGIN_REGISTRY_URL, MAX_REGISTRY_BYTES, MAX_REGISTRY_ENTRIES, PLUGIN_REGISTRY_ORG,
    PluginRegistry, RegistryEntry, RegistryKind, parse_registry_json,
};
pub use spec::{
    GithubPluginSpec, GithubPluginTarget, GithubSourceRecord, parse_github_plugin_spec,
};
pub use updater::{
    DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_WEB_BASE, GithubCheckTarget, PluginUpdaterConfig,
    PluginUpdaterEvent, PluginUpdaterHandle,
};

pub(crate) use registry::error_locale;
pub(crate) use spec::is_strictly_newer_version;

#[cfg(test)]
mod tests;
