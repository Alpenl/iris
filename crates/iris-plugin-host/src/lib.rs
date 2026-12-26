//! Sandboxed protocol-2 runtime, installation, capabilities and presentation.
#![deny(unreachable_pub, unnameable_types, private_interfaces, private_bounds)]

mod actor;
mod auth;
mod crypto;
mod diagnostics;
mod engine;
mod enhancement;
mod files;
mod github;
mod hub;
mod imports;
mod installation;
mod instance;
mod ledger;
mod lut;
mod network;
mod official;
mod overlay;
mod package;
mod pool;
mod product;
mod requests;
mod runtime;
mod scope;
mod selection;
mod services;
pub mod speech;
mod storage;
mod stream;
mod subtitle_transfer;
#[cfg(feature = "test-support")]
mod test_support;
mod ui;
mod url_resolver;
mod validation;

pub use diagnostics::{
    DiagnosticSource, MAX_DIAGNOSTIC_LOGS_PER_PLUGIN, MAX_DIAGNOSTIC_PLUGINS,
    PluginDiagnosticsSnapshot, PluginLifecycleSnapshot, PluginLifecycleTelemetry, PluginLogEntry,
    QuotaItem,
};
pub use github::{
    DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_WEB_BASE, DEFAULT_PLUGIN_REGISTRY_URL,
    GithubCheckTarget, GithubDownload, GithubInstall, GithubPluginSpec, GithubPluginTarget,
    GithubSourceRecord, MAX_REGISTRY_BYTES, MAX_REGISTRY_ENTRIES, PluginRegistry,
    PluginUpdaterConfig, PluginUpdaterEvent, PluginUpdaterHandle, PrivatePlugin,
    PrivatePluginError, RegistryEntry, RegistryKind, list_private_plugins,
    parse_github_plugin_spec, parse_registry_json,
};
pub use hub::{
    Binding, Commands, Notice, OriginSummary, PluginInfo, PluginStatus, ResolvedTimelineMeta,
    ReviewSummary, RuntimeDependency, RuntimeReason, RuntimeState, STANDBY_TTL, SourceError,
    SourceSnapshot,
};
pub use installation::{
    ArchivedIdentity, FaultIsolationRecord, FaultVersionRecord, Installed, PreviousGoodRecord,
    SafeModeInventory, SafeModePluginRecord, UpdateCommitState,
};
pub use network::consent::SavedOrigin;
pub use official::smoke::check as check_embedded_runtime;
pub use overlay::{OverlayFrame, OverlayGlyphLease, PaintCue, SharedStr};
pub use package::{
    ArchiveCheckReport, ValidatedWorkbenchBundle, check_archive_bytes,
    check_archive_bytes_with_options, check_archive_path, check_archive_path_with_options,
};
pub use product::{PluginHost, plugins_dir};
pub use subtitle_transfer::{
    BeginSubtitleTranslationParams, SUBTITLE_GRANT_TTL, SUBTITLE_TRANSFER_MAX_BYTES,
    SubtitleTransferGrant, SubtitleTransferGrantState,
};

/// Maximum number of concurrent host windows attached to a shared [`PluginHost`],
/// aligned with `iris_plugin_sdk::window::MAX_WINDOWS` for zero-change ABI v2 compatibility.
/// Native playback windows beyond this cap still open cleanly in degraded native-only mode.
pub const MAX_PLUGIN_WINDOWS: usize = 4;
pub use actor::component::ComponentStatus;
pub use requests::{
    AcceptedPage, BrowseTarget, MAX_SOURCE_VIEWS, PlaylistBudget, RequestTarget, RequestTicket,
    SourcePageLease,
};
pub use runtime::BackgroundResult;
pub use selection::{
    HostAnnotationJob, HostAnnotationLease, SelectedFile, SelectionPicker, annotation_error_code,
};
pub use stream::prepare::{AttachmentView, Playback};
#[cfg(feature = "test-support")]
pub use test_support::{StreamReadMemoryProbe, open_host_with_bundled_package};
pub use ui::collections::CollectionView;
pub use ui::{
    ActionKind, ActivePluginTheme, ComponentKey, ComponentView, ContentReceipt, DirtySlots,
    EnhancementOutcome, EnhancementRequest, Event, OverlayStep, POLL_ACTION_LIMIT,
    POLL_EFFECT_LIMIT, POLL_NOTICE_LIMIT, PanelMount, PanelUpdate, PollReport,
    REMOTE_THUMB_LEASE_BYTES, REMOTE_THUMB_SCRATCH_BYTES, ReadyAnnotations, ReadyAttachment,
    ReadyEffect, ReadyMonitorLut, ReadyOverlayUpdate, ReadyStreamUpdate, RetainedThumbnail,
    RevokedEnhancements, TextSession, ThumbnailReceiver, TimedTextFrame, TimelineLease,
    WindowAction, WindowSession, snapshot_from_input,
};

/// Formats a localized user-facing diagnostic when a plugin's declared `api_version`
/// is incompatible with the host's [`iris_api::PLUGIN_API_VERSION`], returning `None` when compatible.
pub fn format_api_incompatibility(
    compat: &iris_api::ApiCompatibility,
    locale: iris_core::locale::UiLocale,
) -> Option<String> {
    use iris_api::ApiCompatibility;
    match compat {
        ApiCompatibility::Compatible => None,
        ApiCompatibility::MissingApiVersion => Some(match locale {
            iris_core::locale::UiLocale::ZhHans => format!(
                "插件未声明接口版本 api_version（当前宿主接口版本 {}），请更新插件或重新打包",
                iris_api::PLUGIN_API_VERSION
            ),
            iris_core::locale::UiLocale::En => format!(
                "plugin does not declare api_version (host expects {}); please update or repackage the plugin",
                iris_api::PLUGIN_API_VERSION
            ),
        }),
        ApiCompatibility::InvalidApiVersion { raw } => Some(match locale {
            iris_core::locale::UiLocale::ZhHans => {
                format!("插件声明的接口版本 api_version 无效：`{raw}`")
            }
            iris_core::locale::UiLocale::En => {
                format!("plugin declares invalid api_version `{raw}`")
            }
        }),
        ApiCompatibility::PluginTooOld { plugin, host } => Some(match locale {
            iris_core::locale::UiLocale::ZhHans => {
                format!("插件接口版本过旧（插件 {plugin}，宿主 {host}），请更新该插件")
            }
            iris_core::locale::UiLocale::En => {
                format!(
                    "plugin API version is too old (plugin {plugin}, host {host}); please update the plugin"
                )
            }
        }),
        ApiCompatibility::HostTooOld { plugin, host } => Some(match locale {
            iris_core::locale::UiLocale::ZhHans => {
                format!(
                    "当前 Iris 宿主接口版本过旧（插件要求 {plugin}，宿主为 {host}），请更新 Iris"
                )
            }
            iris_core::locale::UiLocale::En => {
                format!(
                    "Iris host plugin API is too old (plugin requires {plugin}, host is {host}); please update Iris"
                )
            }
        }),
    }
}

/// Maps a [`iris_core::bounded_json::BoundedJsonError`] to a protocol-2 [`iris_api::v2::ErrorCode`].
pub(crate) const fn json_error(
    err: iris_core::bounded_json::BoundedJsonError,
) -> iris_api::v2::ErrorCode {
    match err {
        iris_core::bounded_json::BoundedJsonError::QuotaExceeded => {
            iris_api::v2::ErrorCode::QuotaExceeded
        }
        iris_core::bounded_json::BoundedJsonError::Invalid => {
            iris_api::v2::ErrorCode::InvalidArgument
        }
    }
}

/// Checks whether serializing `value` to compact JSON fits within `limit` bytes
/// without allocating an output buffer.
pub(crate) fn json_fits<T: serde::Serialize + ?Sized>(
    value: &T,
    limit: usize,
) -> Result<(), iris_api::v2::ErrorCode> {
    json_len(value, limit).map(|_| ())
}

/// Counts serialized bytes without allocating or writing an output buffer.
pub(crate) fn json_len<T: serde::Serialize + ?Sized>(
    value: &T,
    limit: usize,
) -> Result<usize, iris_api::v2::ErrorCode> {
    struct CountingWriter {
        len: usize,
        limit: usize,
        exceeded: bool,
    }
    impl std::io::Write for CountingWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.len) {
                self.exceeded = true;
                return Err(std::io::ErrorKind::OutOfMemory.into());
            }
            self.len += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = CountingWriter {
        len: 0,
        limit,
        exceeded: false,
    };
    if serde_json::to_writer(&mut writer, value).is_err() {
        return Err(if writer.exceeded {
            iris_api::v2::ErrorCode::QuotaExceeded
        } else {
            iris_api::v2::ErrorCode::InvalidArgument
        });
    }
    Ok(writer.len)
}

/// Encodes `bytes` as lowercase hexadecimal in a single allocation.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes a strict 64-character lowercase hexadecimal SHA-256 digest.
pub(crate) fn decode_sha256_hex(value: &str) -> Result<[u8; 32], iris_api::v2::ErrorCode> {
    const fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        }
    }
    let raw = value.as_bytes();
    if raw.len() != 64 {
        return Err(iris_api::v2::ErrorCode::InvalidArgument);
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = nibble(raw[i * 2]).ok_or(iris_api::v2::ErrorCode::InvalidArgument)?;
        let lo = nibble(raw[i * 2 + 1]).ok_or(iris_api::v2::ErrorCode::InvalidArgument)?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

/// Returns `true` when `value` is a strict 64-character lowercase hexadecimal SHA-256 digest.
pub(crate) fn is_valid_sha256_hex(value: &str) -> bool {
    decode_sha256_hex(value).is_ok()
}

/// Converts a protocol-2 plugin `SourceEntry` into a core [`iris_core::catalog::CatalogItem`].
pub fn catalog_item_from_source_entry(
    plugin_id: &str,
    source_id: &str,
    entry: &iris_api::v2::source::SourceEntry,
) -> iris_core::catalog::CatalogItem {
    use iris_api::SourceEntryKind;
    use iris_core::catalog::{CatalogItem, CatalogItemKind, CatalogVariant};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;

    let (kind, is_live) = match entry.kind {
        SourceEntryKind::Folder => (
            CatalogItemKind::Folder {
                folder_id: Some(entry.id.clone()),
            },
            false,
        ),
        SourceEntryKind::Video => (CatalogItemKind::Media(Kind::Video), false),
        SourceEntryKind::Photo => (CatalogItemKind::Media(Kind::Photo), false),
        SourceEntryKind::Audio => (CatalogItemKind::Media(Kind::Audio), false),
        SourceEntryKind::Live => (CatalogItemKind::Media(Kind::Video), true),
    };
    let uri = |id: &str| MediaUri::Plugin {
        plugin_id: plugin_id.to_owned(),
        source_id: source_id.to_owned(),
        entry_id: id.to_owned(),
    };
    CatalogItem {
        uri: uri(entry.playback_id()),
        source_row: (entry.playback_id() != entry.id).then(|| Box::new(uri(&entry.id))),
        unavailable: entry
            .details
            .as_ref()
            .is_some_and(|d| d.unavailable_reason.is_some()),
        name: entry.name.clone(),
        kind,
        size: entry.size.map_or(0, |v| v.0),
        modified_secs: entry.modified_secs.map_or(0, |v| v.0),
        duration: entry.duration,
        subtitle: entry.subtitle.clone(),
        is_live,
        variants: entry
            .variants
            .iter()
            .map(|v| CatalogVariant {
                id: v.id.clone(),
                label: v.label.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests;
