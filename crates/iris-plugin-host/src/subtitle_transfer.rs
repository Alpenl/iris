//! Host-mediated scoped subtitle translation grants, exfiltration firewall,
//! single-use pinned HTTPS delivery, and binding re-verification (Issue #269).
//!
//! Security invariants:
//! - Plugins with `Capability::SubtitleTranslate` NEVER hold raw network
//!   capabilities (`NetHttp`/`NetWs`/`NetTcp`).
//! - In `HostMediated` mode, subtitle plaintext NEVER enters Wasm memory; the
//!   host holds it under an opaque `transfer_ref`, substitutes `{{subtitle}}`
//!   in host memory, and executes AT MOST ONE non-redirecting bounded HTTP
//!   request strictly pinned to `approved_destination`.
//! - Submission re-verifies every binding (`session_id`, `media_generation`,
//!   `track_id`, `track_revision`, `installation_id`, `content_digest`,
//!   `workbench_instance_id`, non-revoked, non-expired, single-use). Ordinary
//!   seek does NOT invalidate a grant.
//! - Zero subtitle plaintext is ever emitted to logs or diagnostics.

use crate::{
    diagnostics::{DiagnosticSource, DiagnosticsStore},
    instance::{Blob, next_id},
    ledger::{Ledger, Reservation, Resource},
    url_resolver::{
        canonicalize_subtitle_transfer_spec, has_forbidden_encoded_path_chars, http_wire_bytes,
        is_non_public_transfer_host, normalize_subtitle_transfer_url, validate_headers,
    },
    validation::is_valid_lang_tag,
};
use iris_api::v2::{
    Capability, ErrorCode, Generation, HostEvent, Id, SubtitleTransferMode, SubtitleTransferSpec,
    enhance::SubtitleFormat,
};
use iris_base::net::http_client::{
    AddressKind, ChunkedReader, ConnectionPolicy, HttpCancel, HttpClientError, HttpProxyMode,
    NetworkScope, ParsedResponseHead, address_kind, connect_http_transport, http_request_target,
    is_public_or_tun_domain_ip, parse_response_head,
};
use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io::{Read, Write},
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::{Host, Url};

pub const SUBTITLE_TRANSFER_MAX_BYTES: usize = 1024 * 1024;
const SUBTITLE_TEMPLATE_MAX_BYTES: usize = 64 * 1024;
const SUBTITLE_RESPONSE_HEADER_LIMIT: usize = 64 * 1024;
pub const SUBTITLE_GRANT_TTL: Duration = Duration::from_secs(120);
const SUBTITLE_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ACTIVE_SUBTITLE_GRANTS: usize = 16;

/// Lifecycle phase of a single-use [`SubtitleTransferGrant`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleTransferGrantState {
    Issued,
    TransferExecuted,
    Completed,
    Revoked,
}

impl SubtitleTransferGrantState {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Issued | Self::TransferExecuted)
    }
}

/// Live single-use authorization grant for a subtitle translation request.
#[derive(Clone, Debug)]
pub struct SubtitleTransferGrant {
    pub grant_id: Id,
    pub request_id: Id,
    pub transfer_ref: Option<Id>,
    pub session_id: Id,
    pub media_generation: Id,
    pub track_id: i64,
    pub track_revision: u64,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub workbench_instance_id: Option<Id>,
    pub mode: SubtitleTransferMode,
    pub approved_destination: Option<String>,
    pub expires_at: Instant,
    pub state: SubtitleTransferGrantState,
}

/// Caller parameters for starting a host-mediated or local-only subtitle
/// translation request from a window session.
#[derive(Clone, Debug)]
pub struct BeginSubtitleTranslationParams {
    pub plugin_id: String,
    pub session_id: Id,
    pub media_id: Id,
    pub generation: Generation,
    pub track_id: i64,
    pub track_revision: u64,
    pub source_lang: Option<String>,
    pub target_lang: String,
    pub format: SubtitleFormat,
    pub source_text: String,
    pub approved_destination: Option<String>,
    pub workbench_instance_id: Option<Id>,
}

/// Snapshot of live window/media/track state used to re-verify grant bindings.
#[derive(Clone, Debug)]
pub(crate) struct SubtitleBindingContext {
    pub session_id: Id,
    pub media_id: Id,
    pub media_generation: Id,
    pub track_id: i64,
    pub track_revision: u64,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub workbench_alive: bool,
}

impl SubtitleBindingContext {
    /// Assembles a live binding context for `grant` against window subtitle state.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_window_grant(
        grant: Option<&SubtitleTransferGrant>,
        session_id: Id,
        media_id: Id,
        media_generation: Id,
        active_track_id: Option<i64>,
        track_revisions: &BTreeMap<i64, u64>,
        alive_workbenches: &BTreeSet<Id>,
        installation_id: String,
        content_digest: [u8; 32],
    ) -> Self {
        let (track_id, workbench_alive) = match grant {
            Some(g) => (
                g.track_id,
                g.workbench_instance_id
                    .is_none_or(|wb| alive_workbenches.contains(&wb)),
            ),
            None => (active_track_id.unwrap_or(0), true),
        };
        let track_revision = track_revisions.get(&track_id).copied().unwrap_or(0);
        Self {
            session_id,
            media_id,
            media_generation,
            track_id,
            track_revision,
            installation_id,
            content_digest,
            workbench_alive,
        }
    }
}

/// Plugin installation identity and capability metadata for issuing a grant.
pub(crate) struct SubtitlePluginIdentity<'a> {
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub grants: &'a BTreeSet<Capability>,
    pub transfer_spec: Option<&'a SubtitleTransferSpec>,
}

/// Request arguments for preparing a host-mediated scoped HTTP subtitle transfer.
pub(crate) struct ScopedTransferRequest<'a> {
    pub plugin_id: &'a str,
    pub request_id: Id,
    pub transfer_id: Id,
    pub endpoint: &'a str,
    pub content_type: Option<&'a str>,
    pub headers: &'a [(String, String)],
    pub payload_template: &'a [u8],
}

/// Submission payload verified when consuming a single-use subtitle translation grant.
pub(crate) struct SubtitleSubmission<'a> {
    pub plugin_id: &'a str,
    pub request_id: Id,
    pub media: Id,
    pub generation: Generation,
    pub format: SubtitleFormat,
    pub subtitle_bytes: &'a [u8],
}

pub(crate) struct IssuedSubtitleTranslation {
    pub grant: SubtitleTransferGrant,
    pub event: HostEvent<serde_json::Value>,
    pub attachment: Option<(Id, Arc<Blob>)>,
}

pub(crate) struct PreparedSubtitleTransfer {
    pub request_id: Id,
    pub transfer_id: Id,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub cancel: HttpCancel,
    pub ledger: Ledger,
    pub owner: String,
    pub _memory: Reservation,
    #[cfg(test)]
    pub test_loopback_port: Option<u16>,
}

pub(crate) struct ExecutedSubtitleTransfer {
    pub request_id: Id,
    pub transfer_id: Id,
    pub status: Option<u16>,
    pub response_body: Option<Vec<u8>>,
    pub error_code: Option<ErrorCode>,
    pub _memory: Option<Reservation>,
}

struct HostedSourceText {
    text: Arc<str>,
    _memory: Reservation,
}

struct GrantEntry {
    grant: SubtitleTransferGrant,
    media_id: Id,
    max_payload_bytes: usize,
    source_text: Option<HostedSourceText>,
    cancel: HttpCancel,
    ledger: Ledger,
}

#[derive(Default)]
struct RegistryInner {
    grants: BTreeMap<Id, GrantEntry>,
    #[cfg(test)]
    test_loopback_ports: BTreeMap<String, u16>,
}

#[derive(Clone, Default)]
pub(crate) struct SubtitleTransferRegistry {
    inner: Arc<Mutex<RegistryInner>>,
}

impl SubtitleTransferRegistry {
    #[cfg(test)]
    pub(crate) fn set_test_loopback_target(&self, approved_endpoint: &str, loopback_port: u16) {
        if let Ok(url) = normalize_subtitle_transfer_url(approved_endpoint)
            && let Some(host) = url.host_str()
            && let Some(port) = url.port_or_known_default()
        {
            let key = format!("{}:{port}", host.to_ascii_lowercase());
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .test_loopback_ports
                .insert(key, loopback_port);
        }
    }

    /// Validates all preconditions and issues a single-use [`SubtitleTransferGrant`]
    /// plus the typed [`HostEvent::SubtitleTranslateRequest`] for dispatch.
    pub(crate) fn begin(
        &self,
        params: BeginSubtitleTranslationParams,
        plugin: SubtitlePluginIdentity<'_>,
        ledger: &Ledger,
        diagnostics: Option<&DiagnosticsStore>,
    ) -> Result<IssuedSubtitleTranslation, ErrorCode> {
        let SubtitlePluginIdentity {
            installation_id,
            content_digest,
            grants,
            transfer_spec,
        } = plugin;
        let reject = |code: ErrorCode, reason: &'static str| -> ErrorCode {
            record_transfer_diag(diagnostics, &params.plugin_id, code, reason);
            code
        };

        if !grants.contains(&Capability::SubtitleTranslate) {
            return Err(reject(
                ErrorCode::Denied,
                "subtitle_translate_missing_capability",
            ));
        }
        if has_raw_network_capability(grants) {
            return Err(reject(
                ErrorCode::Denied,
                "subtitle_translate_networked_plugin_blocked",
            ));
        }
        let Some(spec) = transfer_spec else {
            return Err(reject(ErrorCode::Denied, "subtitle_transfer_spec_missing"));
        };
        let spec = canonicalize_subtitle_transfer_spec(spec)
            .map_err(|_| reject(ErrorCode::InvalidArgument, "subtitle_transfer_spec_invalid"))?;
        if !is_valid_lang_tag(&params.target_lang)
            || params
                .source_lang
                .as_deref()
                .is_some_and(|l| !is_valid_lang_tag(l))
        {
            return Err(reject(
                ErrorCode::InvalidArgument,
                "subtitle_translate_invalid_lang",
            ));
        }

        let max_payload_bytes = spec
            .max_payload_bytes
            .map(|n| n as usize)
            .unwrap_or(SUBTITLE_TRANSFER_MAX_BYTES)
            .min(SUBTITLE_TRANSFER_MAX_BYTES);
        validate_subtitle_text(
            params.format,
            params.source_text.as_bytes(),
            max_payload_bytes,
        )
        .map_err(|code| reject(code, "subtitle_source_validation_failed"))?;

        let (approved_destination, endpoint_index) = match spec.mode {
            SubtitleTransferMode::LocalOnly => {
                if !spec.endpoints.is_empty() || params.approved_destination.is_some() {
                    return Err(reject(
                        ErrorCode::Denied,
                        "subtitle_local_only_destination_forbidden",
                    ));
                }
                (None, None)
            }
            SubtitleTransferMode::HostMediated => {
                let Some(dest) = params.approved_destination.as_deref() else {
                    return Err(reject(
                        ErrorCode::Denied,
                        "subtitle_host_mediated_destination_required",
                    ));
                };
                let normalized_dest = normalize_subtitle_transfer_url(dest)
                    .map_err(|code| reject(code, "subtitle_destination_invalid"))?;
                let normalized_dest_str = normalized_dest.to_string();
                let index = spec
                    .endpoints
                    .iter()
                    .position(|ep| ep == &normalized_dest_str)
                    .and_then(|i| u8::try_from(i).ok())
                    .ok_or_else(|| {
                        reject(ErrorCode::Denied, "subtitle_destination_not_declared")
                    })?;
                (Some(normalized_dest_str), Some(index))
            }
        };

        let grant_id = Id(next_id()?);
        let request_id = Id(next_id()?);
        let (source_blob_id, transfer_ref, attachment, hosted_source) = match spec.mode {
            SubtitleTransferMode::LocalOnly => {
                let blob_id = Id(next_id()?);
                let blob = Arc::new(Blob::new(
                    ledger,
                    &installation_id,
                    params.source_text.as_bytes().to_vec(),
                )?);
                (blob_id, None, Some((blob_id, blob)), None)
            }
            SubtitleTransferMode::HostMediated => {
                // Plaintext NEVER enters Wasm memory; pass an opaque transfer reference
                // and account the retained host buffer against the plugin's Ledger quota.
                let opaque_ref = Id(next_id()?);
                let mem = ledger
                    .reserve(
                        &installation_id,
                        &[(Resource::HostBytes, (params.source_text.len() + 256) as u64)],
                    )
                    .map_err(|code| reject(code, "subtitle_transfer_host_bytes_quota"))?;
                let hosted = HostedSourceText {
                    text: Arc::from(params.source_text),
                    _memory: mem,
                };
                (opaque_ref, Some(opaque_ref), None, Some(hosted))
            }
        };

        let now = Instant::now();
        let grant = SubtitleTransferGrant {
            grant_id,
            request_id,
            transfer_ref,
            session_id: params.session_id,
            media_generation: params.generation.media,
            track_id: params.track_id,
            track_revision: params.track_revision,
            installation_id,
            content_digest,
            workbench_instance_id: params.workbench_instance_id,
            mode: spec.mode,
            approved_destination,
            expires_at: now + SUBTITLE_GRANT_TTL,
            state: SubtitleTransferGrantState::Issued,
        };

        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            sweep_expired(&mut inner.grants, now);
            let active_count = inner
                .grants
                .values()
                .filter(|e| e.grant.state.is_active() && now <= e.grant.expires_at)
                .count();
            if active_count >= MAX_ACTIVE_SUBTITLE_GRANTS {
                return Err(reject(
                    ErrorCode::QuotaExceeded,
                    "subtitle_transfer_active_grant_limit",
                ));
            }
            inner.grants.insert(
                request_id,
                GrantEntry {
                    grant: grant.clone(),
                    media_id: params.media_id,
                    max_payload_bytes,
                    source_text: hosted_source,
                    cancel: HttpCancel::default(),
                    ledger: ledger.clone(),
                },
            );
        }

        let event = HostEvent::SubtitleTranslateRequest {
            request_id,
            media: params.media_id,
            generation: params.generation,
            track_id: params.track_id,
            source_lang: params.source_lang,
            target_lang: params.target_lang,
            format: params.format,
            source_blob: source_blob_id,
            endpoint_index,
        };
        Ok(IssuedSubtitleTranslation {
            grant,
            event,
            attachment,
        })
    }

    /// Validates a `HostCommand::ExecuteScopedSubtitleTransfer`, marks the grant
    /// atomically consumed for transfer (single-use), substitutes `{{subtitle}}`
    /// in host memory, and returns a pinned HTTP transfer plan.
    pub(crate) fn prepare_scoped_transfer(
        &self,
        request: ScopedTransferRequest<'_>,
        ctx: &SubtitleBindingContext,
        diagnostics: Option<&DiagnosticsStore>,
    ) -> Result<PreparedSubtitleTransfer, ErrorCode> {
        let ScopedTransferRequest {
            plugin_id,
            request_id,
            transfer_id,
            endpoint,
            content_type,
            headers,
            payload_template,
        } = request;
        let reject = |code: ErrorCode, reason: &'static str| -> ErrorCode {
            record_transfer_diag(diagnostics, plugin_id, code, reason);
            code
        };

        if payload_template.len() > SUBTITLE_TEMPLATE_MAX_BYTES {
            return Err(reject(
                ErrorCode::QuotaExceeded,
                "subtitle_transfer_template_too_large",
            ));
        }
        let template_str = std::str::from_utf8(payload_template).map_err(|_| {
            reject(
                ErrorCode::InvalidArgument,
                "subtitle_transfer_template_utf8",
            )
        })?;
        validate_headers(headers)
            .map_err(|code| reject(code, "subtitle_transfer_invalid_headers"))?;

        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        let loopback_ports = inner.test_loopback_ports.clone();
        let Some(entry) = inner.grants.get_mut(&request_id) else {
            return Err(reject(
                ErrorCode::Denied,
                "subtitle_transfer_unknown_request",
            ));
        };
        verify_live_binding(&entry.grant, ctx, now)
            .map_err(|(code, reason)| reject(code, reason))?;

        if entry.grant.mode != SubtitleTransferMode::HostMediated {
            return Err(reject(
                ErrorCode::Denied,
                "subtitle_transfer_mode_not_host_mediated",
            ));
        }
        if entry.grant.transfer_ref != Some(transfer_id) {
            return Err(reject(ErrorCode::Denied, "subtitle_transfer_ref_mismatch"));
        }
        if entry.grant.state == SubtitleTransferGrantState::TransferExecuted {
            return Err(reject(ErrorCode::Denied, "subtitle_transfer_replay_denied"));
        }
        let Some(approved_raw) = entry.grant.approved_destination.as_deref() else {
            return Err(reject(
                ErrorCode::Denied,
                "subtitle_transfer_missing_destination",
            ));
        };
        let pinned_url = resolve_pinned_endpoint(approved_raw, endpoint)
            .map_err(|code| reject(code, "subtitle_transfer_destination_mismatch"))?;

        let effective_content_type = resolve_content_type(content_type, headers)
            .map_err(|code| reject(code, "subtitle_transfer_invalid_content_type"))?;

        let Some(source_text) = entry.source_text.as_ref().map(|s| s.text.as_ref()) else {
            return Err(reject(ErrorCode::Denied, "subtitle_transfer_replay_denied"));
        };
        let body = render_transfer_body(
            template_str,
            source_text,
            effective_content_type.as_deref(),
            entry.max_payload_bytes,
        )
        .map_err(|code| reject(code, "subtitle_transfer_body_limit"))?;

        let mut merged_headers: Vec<(String, String)> = headers
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("content-type"))
            .cloned()
            .collect();
        if let Some(ct) = effective_content_type {
            merged_headers.push(("Content-Type".to_owned(), ct));
        }
        validate_headers(&merged_headers)
            .map_err(|code| reject(code, "subtitle_transfer_invalid_headers"))?;

        let header_bytes: usize = merged_headers
            .iter()
            .map(|(k, v)| k.len().saturating_add(v.len()).saturating_add(16))
            .sum();
        let plan_bytes = body.len().saturating_add(header_bytes).saturating_add(512) as u64;
        let plan_memory = entry
            .ledger
            .reserve(
                &entry.grant.installation_id,
                &[(Resource::HostBytes, plan_bytes)],
            )
            .map_err(|code| reject(code, "subtitle_transfer_host_bytes_quota"))?;

        // Single-use lock-in before releasing mutex and starting network I/O.
        let cancel = entry.cancel.child().map_err(|_| ErrorCode::Cancelled)?;
        entry.grant.state = SubtitleTransferGrantState::TransferExecuted;
        #[cfg(test)]
        let test_loopback_port = pinned_url.host_str().and_then(|host| {
            let port = pinned_url.port_or_known_default()?;
            loopback_ports
                .get(&format!("{}:{port}", host.to_ascii_lowercase()))
                .copied()
        });
        Ok(PreparedSubtitleTransfer {
            request_id,
            transfer_id,
            url: pinned_url,
            headers: merged_headers,
            body,
            cancel,
            ledger: entry.ledger.clone(),
            owner: entry.grant.installation_id.clone(),
            _memory: plan_memory,
            #[cfg(test)]
            test_loopback_port,
        })
    }

    /// Releases the retained plaintext buffer once a single-use `HostMediated`
    /// transfer has been irreversibly queued on `IoPool`.
    pub(crate) fn clear_dispatched_source_text(&self, request_id: Id, transfer_id: Id) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner.grants.get_mut(&request_id)
            && entry.grant.transfer_ref == Some(transfer_id)
            && entry.grant.state == SubtitleTransferGrantState::TransferExecuted
        {
            entry.source_text = None;
        }
    }

    /// Rolls back `TransferExecuted` to `Issued` when background submission fails
    /// (e.g. `IoPool` backpressure) before any network I/O has started.
    pub(crate) fn release_unstarted_transfer(&self, request_id: Id, transfer_id: Id) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner.grants.get_mut(&request_id)
            && entry.grant.transfer_ref == Some(transfer_id)
            && entry.grant.state == SubtitleTransferGrantState::TransferExecuted
        {
            entry.grant.state = SubtitleTransferGrantState::Issued;
        }
    }

    /// Rolls back `Completed` to its prior active state when submitting the
    /// background attachment job fails (e.g. `Backpressure`/`QuotaExceeded`).
    pub(crate) fn release_unstarted_submission(
        &self,
        request_id: Id,
        previous_state: SubtitleTransferGrantState,
    ) {
        debug_assert!(previous_state.is_active());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner.grants.get_mut(&request_id)
            && entry.grant.state == SubtitleTransferGrantState::Completed
            && previous_state.is_active()
        {
            entry.grant.state = previous_state;
        }
    }

    /// Re-verifies every binding on `HostCommand::SubmitTranslatedSubtitle` and
    /// atomically marks the grant completed (single-use).
    /// Ordinary seek does NOT invalidate; media change, track revision bump,
    /// revocation, workbench closure, digest change, or replay all return `Err`.
    #[cfg(test)]
    pub(crate) fn verify_and_consume_submission(
        &self,
        submission: SubtitleSubmission<'_>,
        ctx: &SubtitleBindingContext,
        diagnostics: Option<&DiagnosticsStore>,
    ) -> Result<SubtitleTransferGrant, ErrorCode> {
        self.verify_and_consume_submission_with_cancel(submission, ctx, diagnostics)
            .map(|(grant, _, _)| grant)
    }

    pub(crate) fn verify_and_consume_submission_with_cancel(
        &self,
        submission: SubtitleSubmission<'_>,
        ctx: &SubtitleBindingContext,
        diagnostics: Option<&DiagnosticsStore>,
    ) -> Result<
        (
            SubtitleTransferGrant,
            HttpCancel,
            SubtitleTransferGrantState,
        ),
        ErrorCode,
    > {
        let SubtitleSubmission {
            plugin_id,
            request_id,
            media,
            generation,
            format,
            subtitle_bytes,
        } = submission;
        let reject = |code: ErrorCode, reason: &'static str| -> ErrorCode {
            record_transfer_diag(diagnostics, plugin_id, code, reason);
            code
        };

        validate_subtitle_text(format, subtitle_bytes, SUBTITLE_TRANSFER_MAX_BYTES)
            .map_err(|code| reject(code, "subtitle_translated_payload_invalid"))?;

        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = inner.grants.get_mut(&request_id) else {
            return Err(reject(ErrorCode::Denied, "subtitle_submit_unknown_request"));
        };
        if entry.media_id != media || ctx.media_id != media {
            return Err(reject(ErrorCode::Denied, "subtitle_submit_media_mismatch"));
        }
        if generation.media != entry.grant.media_generation {
            return Err(reject(
                ErrorCode::Denied,
                "subtitle_submit_generation_mismatch",
            ));
        }
        verify_live_binding(&entry.grant, ctx, now)
            .map_err(|(code, reason)| reject(code, reason))?;

        let prev_state = entry.grant.state;
        entry.grant.state = SubtitleTransferGrantState::Completed;
        entry.source_text = None;
        Ok((entry.grant.clone(), entry.cancel.clone(), prev_state))
    }

    pub(crate) fn get_grant(&self, request_id: Id) -> Option<SubtitleTransferGrant> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .grants
            .get(&request_id)
            .map(|e| e.grant.clone())
    }

    fn revoke_where(&self, mut predicate: impl FnMut(&SubtitleTransferGrant) -> bool) -> usize {
        let cancels: Vec<HttpCancel> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            for entry in inner.grants.values_mut() {
                if entry.grant.state != SubtitleTransferGrantState::Revoked
                    && predicate(&entry.grant)
                {
                    entry.grant.state = SubtitleTransferGrantState::Revoked;
                    entry.source_text = None;
                    out.push(entry.cancel.clone());
                }
            }
            out
        };
        let count = cancels.len();
        for cancel in cancels {
            cancel.cancel();
        }
        count
    }

    pub(crate) fn revoke_grant(&self, grant_id: Id) -> bool {
        self.revoke_where(|g| g.grant_id == grant_id) > 0
    }

    pub(crate) fn revoke_request(&self, request_id: Id) -> bool {
        self.revoke_where(|g| g.request_id == request_id) > 0
    }

    pub(crate) fn revoke_installation(&self, installation_id: &str) {
        self.revoke_where(|g| g.installation_id == installation_id);
    }

    pub(crate) fn revoke_session(&self, session_id: Id) {
        self.revoke_where(|g| g.session_id == session_id);
    }

    pub(crate) fn revoke_workbench(&self, workbench_instance_id: Id) {
        self.revoke_where(|g| g.workbench_instance_id == Some(workbench_instance_id));
    }

    pub(crate) fn on_media_changed(&self, session_id: Id, new_media_generation: Id) {
        self.revoke_where(|g| {
            g.session_id == session_id && g.media_generation != new_media_generation
        });
    }

    pub(crate) fn on_track_revision_changed(
        &self,
        session_id: Id,
        track_id: i64,
        new_revision: u64,
    ) {
        self.revoke_where(|g| {
            g.session_id == session_id && g.track_id == track_id && g.track_revision != new_revision
        });
    }

    pub(crate) fn active_grant_count_for(&self, installation_id: &str) -> usize {
        let now = Instant::now();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .grants
            .values()
            .filter(|e| {
                e.grant.installation_id == installation_id
                    && e.grant.state.is_active()
                    && now <= e.grant.expires_at
            })
            .count()
    }
}

/// Executes ONE strictly pinned, non-redirecting bounded HTTP POST request on
/// an `IoPool` worker. Never logs request/response body contents.
pub(crate) fn execute_scoped_transfer_http(
    plan: PreparedSubtitleTransfer,
) -> ExecutedSubtitleTransfer {
    let request_id = plan.request_id;
    let transfer_id = plan.transfer_id;
    match run_pinned_post(&plan) {
        Ok((status, body, resp_memory)) => {
            drop(plan);
            ExecutedSubtitleTransfer {
                request_id,
                transfer_id,
                status: Some(status),
                response_body: Some(body),
                error_code: None,
                _memory: Some(resp_memory),
            }
        }
        Err(code) => {
            drop(plan);
            ExecutedSubtitleTransfer {
                request_id,
                transfer_id,
                status: None,
                response_body: None,
                error_code: Some(code),
                _memory: None,
            }
        }
    }
}

struct PinnedPublicPolicy {
    pinned_scheme: String,
    pinned_host: String,
    pinned_port: u16,
    cancel: HttpCancel,
    ledger: Ledger,
    owner: String,
}

impl PinnedPublicPolicy {
    fn for_url(
        url: &Url,
        cancel: HttpCancel,
        ledger: Ledger,
        owner: String,
    ) -> Result<Self, ErrorCode> {
        let host = url.host_str().ok_or(ErrorCode::Denied)?;
        let port = url.port_or_known_default().ok_or(ErrorCode::Denied)?;
        Ok(Self {
            pinned_scheme: url.scheme().to_owned(),
            pinned_host: host.to_owned(),
            pinned_port: port,
            cancel,
            ledger,
            owner,
        })
    }
}

impl ConnectionPolicy for PinnedPublicPolicy {
    fn check_url(&self, url: &Url) -> anyhow::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(HttpClientError::Cancelled.into());
        }
        if url.scheme() != "https" || url.scheme() != self.pinned_scheme {
            return Err(HttpClientError::Denied.into());
        }
        let host = url.host_str().ok_or(HttpClientError::Denied)?;
        let port = url.port_or_known_default().ok_or(HttpClientError::Denied)?;
        if !host.eq_ignore_ascii_case(&self.pinned_host) || port != self.pinned_port {
            return Err(HttpClientError::Denied.into());
        }
        if is_non_public_transfer_host(url) {
            return Err(HttpClientError::Denied.into());
        }
        Ok(())
    }

    fn check_address(&self, url: &Url, addr: SocketAddr) -> anyhow::Result<()> {
        self.check_url(url)?;
        if addr.port() != self.pinned_port {
            return Err(HttpClientError::Denied.into());
        }
        let ip = addr.ip().to_canonical();
        let is_domain = matches!(url.host(), Some(Host::Domain(_)));
        let allowed = address_kind(ip) == AddressKind::Public
            || (is_domain && is_public_or_tun_domain_ip(ip));
        if allowed {
            Ok(())
        } else {
            Err(HttpClientError::Denied.into())
        }
    }

    fn cancel(&self) -> &HttpCancel {
        &self.cancel
    }

    fn reserve_dns(&self) -> anyhow::Result<Box<dyn Any + Send + Sync>> {
        let lease = self
            .ledger
            .reserve(
                &self.owner,
                &[(Resource::Dns, 1), (Resource::HostBytes, 8192)],
            )
            .map_err(|_| anyhow::anyhow!("subtitle transfer DNS quota exceeded"))?;
        Ok(Box::new(lease))
    }
}

fn map_transport_error(err: &anyhow::Error, cancel: &HttpCancel) -> ErrorCode {
    if cancel.is_cancelled() {
        return ErrorCode::Cancelled;
    }
    for cause in err.chain() {
        if let Some(http_err) = cause.downcast_ref::<HttpClientError>() {
            return match http_err {
                HttpClientError::Cancelled => ErrorCode::Cancelled,
                HttpClientError::Timeout => ErrorCode::Timeout,
                HttpClientError::Denied => ErrorCode::Denied,
            };
        }
    }
    if err.to_string().contains("timeout") {
        ErrorCode::Timeout
    } else {
        ErrorCode::IoError
    }
}

fn run_pinned_post(
    plan: &PreparedSubtitleTransfer,
) -> Result<(u16, Vec<u8>, Reservation), ErrorCode> {
    if plan.cancel.is_cancelled() {
        return Err(ErrorCode::Cancelled);
    }
    let _http_lease = plan.ledger.reserve(
        &plan.owner,
        &[
            (Resource::Http, 1),
            (
                Resource::HostBytes,
                (SUBTITLE_RESPONSE_HEADER_LIMIT + 16_384) as u64,
            ),
        ],
    )?;
    let deadline = Instant::now() + SUBTITLE_HTTP_TIMEOUT;
    #[cfg(test)]
    let (connect_url, scope) = if let Some(port) = plan.test_loopback_port {
        let mut url = Url::parse(&format!("http://127.0.0.1:{port}"))
            .map_err(|_| ErrorCode::InvalidArgument)?;
        url.set_path(plan.url.path());
        url.set_query(plan.url.query());
        let scope = NetworkScope::new(url.clone());
        (url, scope)
    } else {
        let connect_url = plan.url.clone();
        if connect_url.scheme() != "https" {
            return Err(ErrorCode::Denied);
        }
        let policy = Arc::new(PinnedPublicPolicy::for_url(
            &connect_url,
            plan.cancel.clone(),
            plan.ledger.clone(),
            plan.owner.clone(),
        )?);
        let scope = NetworkScope::authorized(connect_url.clone(), policy)
            .map_err(|err| map_transport_error(&err, &plan.cancel))?;
        (connect_url, scope)
    };
    #[cfg(not(test))]
    let (connect_url, scope) = {
        let connect_url = plan.url.clone();
        if connect_url.scheme() != "https" {
            return Err(ErrorCode::Denied);
        }
        let policy = Arc::new(PinnedPublicPolicy::for_url(
            &connect_url,
            plan.cancel.clone(),
            plan.ledger.clone(),
            plan.owner.clone(),
        )?);
        let scope = NetworkScope::authorized(connect_url.clone(), policy)
            .map_err(|err| map_transport_error(&err, &plan.cancel))?;
        (connect_url, scope)
    };
    let (mut transport, _registration, proxy_mode) =
        connect_http_transport(&connect_url, &scope, &plan.cancel, Some(deadline))
            .map_err(|err| map_transport_error(&err, &plan.cancel))?;
    let target = http_request_target(&connect_url, &proxy_mode);
    let host = connect_url.host_str().ok_or(ErrorCode::InvalidArgument)?;
    let mut wire = String::with_capacity(256 + target.len());
    let _ = write!(wire, "POST {target} HTTP/1.1\r\nHost: {host}");
    match (connect_url.scheme(), connect_url.port()) {
        ("http", Some(80)) | ("https", Some(443)) | (_, None) => wire.push_str("\r\n"),
        (_, Some(p)) => {
            let _ = write!(wire, ":{p}\r\n");
        }
    }
    if let HttpProxyMode::ForwardProxy { proxy_auth } = &proxy_mode {
        wire.push_str("Proxy-Connection: close\r\n");
        if let Some(auth) = proxy_auth {
            let _ = write!(wire, "Proxy-Authorization: {auth}\r\n");
        }
    }
    wire.push_str(concat!(
        "User-Agent: Iris/",
        env!("CARGO_PKG_VERSION"),
        "\r\nAccept-Encoding: identity\r\n"
    ));
    for (name, value) in &plan.headers {
        if !name.eq_ignore_ascii_case("host")
            && !name.eq_ignore_ascii_case("connection")
            && !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("accept-encoding")
            && !name.eq_ignore_ascii_case("transfer-encoding")
        {
            let _ = write!(wire, "{name}: {value}\r\n");
        }
    }
    let _ = write!(
        wire,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        plan.body.len()
    );
    let wire_bytes = http_wire_bytes(&wire);
    transport
        .write_all(&wire_bytes)
        .and_then(|()| transport.write_all(&plan.body))
        .and_then(|()| transport.flush())
        .map_err(|_| {
            if plan.cancel.is_cancelled() {
                ErrorCode::Cancelled
            } else {
                ErrorCode::IoError
            }
        })?;

    read_pinned_http_response(transport, &plan.cancel, deadline, &plan.ledger, &plan.owner)
}

fn read_pinned_http_response<R: Read>(
    mut transport: R,
    cancel: &HttpCancel,
    deadline: Instant,
    ledger: &Ledger,
    owner: &str,
) -> Result<(u16, Vec<u8>, Reservation), ErrorCode> {
    // Read response head + bounded body (NO redirect following — 3xx is returned raw).
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let ParsedResponseHead {
        status,
        header_end,
        headers: resp_headers,
        ..
    } = loop {
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(ErrorCode::Timeout);
        }
        if !raw.is_empty() {
            match parse_response_head(&raw) {
                Ok(Some(parsed)) => break parsed,
                Ok(None) => {}
                Err(_) => return Err(ErrorCode::IoError),
            }
        }
        if raw.len() >= SUBTITLE_RESPONSE_HEADER_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let max_read = (SUBTITLE_RESPONSE_HEADER_LIMIT - raw.len()).min(buf.len());
        let n = transport.read(&mut buf[..max_read]).map_err(|_| {
            if cancel.is_cancelled() {
                ErrorCode::Cancelled
            } else if Instant::now() >= deadline {
                ErrorCode::Timeout
            } else {
                ErrorCode::IoError
            }
        })?;
        if n == 0 {
            return Err(ErrorCode::IoError);
        }
        raw.extend_from_slice(&buf[..n]);
    };

    if let Some(ce) = resp_headers.get("content-encoding")
        && !ce.trim().is_empty()
        && !ce.trim().eq_ignore_ascii_case("identity")
    {
        return Err(ErrorCode::Unsupported);
    }

    let is_chunked = match resp_headers.get("transfer-encoding").map(|s| s.trim()) {
        Some(te) if te.eq_ignore_ascii_case("chunked") => true,
        Some(_) => return Err(ErrorCode::IoError),
        None => false,
    };
    if is_chunked && resp_headers.contains_key("content-length") {
        return Err(ErrorCode::IoError);
    }
    let content_length = match resp_headers.get("content-length").map(|s| s.trim()) {
        Some(val) => {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ErrorCode::IoError);
            }
            Some(val.parse::<u64>().map_err(|_| ErrorCode::IoError)?)
        }
        None => None,
    };

    let mut resp_memory = ledger.reserve(owner, &[])?;
    if matches!(status, 204 | 304) {
        return Ok((status, Vec::new(), resp_memory));
    }

    let prefix = raw.split_off(header_end);
    let reader = std::io::Cursor::new(prefix).chain(transport);
    enum TransferBody<R: Read> {
        Chunked(Box<ChunkedReader<R>>),
        Fixed(std::io::Take<R>),
        CloseDelimited(R),
    }
    impl<R: Read> Read for TransferBody<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self {
                Self::Chunked(r) => r.read(buf),
                Self::Fixed(r) => r.read(buf),
                Self::CloseDelimited(r) => r.read(buf),
            }
        }
    }
    let mut body_stream = if is_chunked {
        TransferBody::Chunked(Box::new(ChunkedReader::new(reader)))
    } else if let Some(len) = content_length {
        if len > SUBTITLE_TRANSFER_MAX_BYTES as u64 {
            return Err(ErrorCode::QuotaExceeded);
        }
        resp_memory.replace(&[(Resource::HostBytes, len)])?;
        TransferBody::Fixed(reader.take(len))
    } else {
        TransferBody::CloseDelimited(reader)
    };
    let mut body = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(ErrorCode::Timeout);
        }
        let n = body_stream.read(&mut chunk).map_err(|_| {
            if cancel.is_cancelled() {
                ErrorCode::Cancelled
            } else if Instant::now() >= deadline {
                ErrorCode::Timeout
            } else {
                ErrorCode::IoError
            }
        })?;
        if n == 0 {
            break;
        }
        if body.len().saturating_add(n) > SUBTITLE_TRANSFER_MAX_BYTES {
            return Err(ErrorCode::QuotaExceeded);
        }
        if content_length.is_none() {
            resp_memory.extend(&[(Resource::HostBytes, n as u64)])?;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    if !is_chunked
        && let Some(expected_len) = content_length
        && (body.len() as u64) < expected_len
    {
        return Err(ErrorCode::IoError);
    }
    body.shrink_to_fit();
    resp_memory.replace(&[(Resource::HostBytes, body.len() as u64)])?;
    Ok((status, body, resp_memory))
}

fn verify_live_binding(
    grant: &SubtitleTransferGrant,
    ctx: &SubtitleBindingContext,
    now: Instant,
) -> Result<(), (ErrorCode, &'static str)> {
    match grant.state {
        SubtitleTransferGrantState::Revoked => {
            return Err((ErrorCode::Denied, "subtitle_grant_revoked"));
        }
        SubtitleTransferGrantState::Completed => {
            return Err((ErrorCode::Denied, "subtitle_grant_already_completed"));
        }
        SubtitleTransferGrantState::Issued | SubtitleTransferGrantState::TransferExecuted => {}
    }
    if now > grant.expires_at {
        return Err((ErrorCode::Timeout, "subtitle_grant_expired"));
    }
    if grant.installation_id != ctx.installation_id {
        return Err((ErrorCode::Denied, "subtitle_grant_installation_mismatch"));
    }
    if grant.content_digest != ctx.content_digest {
        return Err((ErrorCode::Denied, "subtitle_grant_digest_mismatch"));
    }
    if grant.session_id != ctx.session_id {
        return Err((ErrorCode::Denied, "subtitle_grant_session_mismatch"));
    }
    if grant.media_generation != ctx.media_generation {
        return Err((
            ErrorCode::Denied,
            "subtitle_grant_media_generation_mismatch",
        ));
    }
    if grant.track_id != ctx.track_id || grant.track_revision != ctx.track_revision {
        return Err((ErrorCode::Denied, "subtitle_grant_track_revision_mismatch"));
    }
    if grant.workbench_instance_id.is_some() && !ctx.workbench_alive {
        return Err((ErrorCode::Denied, "subtitle_grant_workbench_closed"));
    }
    Ok(())
}

/// Validates a readable text subtitle payload (`WebVtt` or `SubRip`) and size.
pub(crate) fn validate_subtitle_text(
    format: SubtitleFormat,
    bytes: &[u8],
    max_bytes: usize,
) -> Result<(), ErrorCode> {
    if bytes.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    if bytes.len() > max_bytes.min(SUBTITLE_TRANSFER_MAX_BYTES) {
        return Err(ErrorCode::QuotaExceeded);
    }
    if bytes.contains(&0) {
        return Err(ErrorCode::InvalidArgument);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument)?;
    let trimmed = text.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    match format {
        SubtitleFormat::WebVtt => {
            if !trimmed.starts_with("WEBVTT") {
                return Err(ErrorCode::InvalidArgument);
            }
            Ok(())
        }
        SubtitleFormat::SubRip => {
            if !trimmed.contains("-->") {
                return Err(ErrorCode::InvalidArgument);
            }
            Ok(())
        }
        SubtitleFormat::Ass => Err(ErrorCode::Unsupported),
    }
}

fn has_raw_network_capability(grants: &BTreeSet<Capability>) -> bool {
    grants.contains(&Capability::NetHttp)
        || grants.contains(&Capability::NetWs)
        || grants.contains(&Capability::NetTcp)
}

fn resolve_content_type(
    content_type: Option<&str>,
    headers: &[(String, String)],
) -> Result<Option<String>, ErrorCode> {
    let mut resolved: Option<String> = None;
    if let Some(ct) = content_type {
        let trimmed = ct.trim();
        if trimmed.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        resolved = Some(trimmed.to_owned());
    }
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-type") {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            if let Some(existing) = &resolved {
                if !existing.eq_ignore_ascii_case(trimmed) {
                    return Err(ErrorCode::InvalidArgument);
                }
            } else {
                resolved = Some(trimmed.to_owned());
            }
        }
    }
    Ok(resolved)
}

/// Strictly pins `requested_endpoint` to `approved_destination`'s exact
/// `(scheme, host, port)` and approved path prefix. Structurally impossible to
/// target any host other than `approved_destination`.
fn resolve_pinned_endpoint(
    approved_destination: &str,
    requested_endpoint: &str,
) -> Result<Url, ErrorCode> {
    let approved = normalize_subtitle_transfer_url(approved_destination)?;
    if requested_endpoint.is_empty()
        || requested_endpoint.len() > 2048
        || requested_endpoint
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'@' | b'\\' | b'#'))
    {
        return Err(ErrorCode::Denied);
    }

    let (path, query) = if requested_endpoint.starts_with('/') {
        if requested_endpoint.starts_with("//") {
            return Err(ErrorCode::Denied);
        }
        let raw_path = requested_endpoint.split(['?', '#']).next().unwrap_or("");
        if has_forbidden_encoded_path_chars(raw_path) {
            return Err(ErrorCode::Denied);
        }
        let joined = approved
            .join(requested_endpoint)
            .map_err(|_| ErrorCode::Denied)?;
        if joined.scheme() != approved.scheme()
            || joined.host_str() != approved.host_str()
            || joined.port_or_known_default() != approved.port_or_known_default()
        {
            return Err(ErrorCode::Denied);
        }
        (joined.path().to_owned(), joined.query().map(str::to_owned))
    } else {
        let requested = normalize_subtitle_transfer_url(requested_endpoint)?;
        if requested.scheme() != approved.scheme()
            || requested.host_str() != approved.host_str()
            || requested.port_or_known_default() != approved.port_or_known_default()
        {
            return Err(ErrorCode::Denied);
        }
        (
            requested.path().to_owned(),
            requested.query().map(str::to_owned),
        )
    };
    if has_forbidden_encoded_path_chars(&path) {
        return Err(ErrorCode::Denied);
    }

    // Require path to stay within the approved destination path boundary.
    let approved_path = approved.path();
    let path_allowed = approved_path == "/"
        || path == approved_path
        || path
            .strip_prefix(approved_path.trim_end_matches('/'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    if !path_allowed {
        return Err(ErrorCode::Denied);
    }
    if approved.query().is_some() && query.as_deref() != approved.query() {
        return Err(ErrorCode::Denied);
    }

    // Reconstruct strictly from `approved` origin + validated path/query.
    let mut final_url = approved.clone();
    final_url.set_path(&path);
    final_url.set_query(query.as_deref());
    final_url.set_fragment(None);
    Ok(final_url)
}

fn render_transfer_body(
    template: &str,
    source_text: &str,
    content_type: Option<&str>,
    max_payload_bytes: usize,
) -> Result<Vec<u8>, ErrorCode> {
    let max_body = max_payload_bytes.saturating_add(SUBTITLE_TEMPLATE_MAX_BYTES);
    if template.is_empty() {
        let bytes = source_text.as_bytes();
        if bytes.len() > max_body {
            return Err(ErrorCode::QuotaExceeded);
        }
        return Ok(bytes.to_vec());
    }
    let is_json = content_type.is_some_and(|ct| {
        let lower = ct.to_ascii_lowercase();
        lower.contains("application/json") || lower.contains("+json")
    });
    let replacement = if is_json {
        let quoted = serde_json::to_string(source_text).map_err(|_| ErrorCode::Internal)?;
        quoted[1..quoted.len() - 1].to_owned()
    } else {
        source_text.to_owned()
    };
    const PLACEHOLDER: &str = "{{subtitle}}";
    let mut out = String::with_capacity(template.len().min(max_body));
    let mut rest = template;
    while let Some(idx) = rest.find(PLACEHOLDER) {
        let prefix = &rest[..idx];
        if out
            .len()
            .saturating_add(prefix.len())
            .saturating_add(replacement.len())
            > max_body
        {
            return Err(ErrorCode::QuotaExceeded);
        }
        out.push_str(prefix);
        out.push_str(&replacement);
        rest = &rest[idx + PLACEHOLDER.len()..];
    }
    if out.len().saturating_add(rest.len()) > max_body {
        return Err(ErrorCode::QuotaExceeded);
    }
    out.push_str(rest);
    Ok(out.into_bytes())
}

fn sweep_expired(grants: &mut BTreeMap<Id, GrantEntry>, now: Instant) {
    grants.retain(|_, entry| {
        entry.grant.state != SubtitleTransferGrantState::Revoked && now <= entry.grant.expires_at
    });
    // Keep recently-completed grants (bounded) so post-consumption revocation or
    // track revision bumps can still cancel in-flight attachment preparation.
    const MAX_RETAINED_GRANTS: usize = MAX_ACTIVE_SUBTITLE_GRANTS * 4;
    if grants.len() > MAX_RETAINED_GRANTS {
        let excess = grants.len() - MAX_RETAINED_GRANTS;
        let removable: Vec<Id> = grants
            .iter()
            .filter(|(_, e)| e.grant.state == SubtitleTransferGrantState::Completed)
            .take(excess)
            .map(|(id, _)| *id)
            .collect();
        for id in removable {
            grants.remove(&id);
        }
    }
}

fn record_transfer_diag(
    diagnostics: Option<&DiagnosticsStore>,
    plugin_id: &str,
    code: ErrorCode,
    reason_code: &'static str,
) {
    // Strictly logs ONLY codes and static reason tags — NEVER subtitle plaintext!
    if let Some(store) = diagnostics {
        store.record_error(
            plugin_id,
            DiagnosticSource::HostError,
            code,
            &format!("subtitle_transfer rejected ({reason_code})"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn pinned_public_policy_blocks_rfc1918_and_loopback_dns_rebinding() {
        let url = Url::parse("https://translate.example.com/v1/translate").unwrap();
        let policy = PinnedPublicPolicy::for_url(
            &url,
            HttpCancel::default(),
            Ledger::default(),
            "inst-test".into(),
        )
        .unwrap();

        assert!(policy.check_url(&url).is_ok());
        // Public IPv4 allowed
        assert!(
            policy
                .check_address(
                    &url,
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443)
                )
                .is_ok()
        );
        // RFC 1918 private LAN, link-local metadata, and loopback blocked!
        for forbidden in [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 5)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 8443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 443),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443),
        ] {
            assert!(
                policy.check_address(&url, forbidden).is_err(),
                "must reject private/loopback DNS rebind target {forbidden}"
            );
        }
        // Private literal URLs rejected upfront when loopback test mode is off
        for raw in [
            "https://192.168.1.5/v1/translate",
            "https://10.0.0.1/v1/translate",
            "https://127.0.0.1:8443/v1/translate",
            "https://[::1]:8443/v1/translate",
            "https://localhost:8443/v1/translate",
            "https://router.local/v1/translate",
        ] {
            assert_eq!(
                normalize_subtitle_transfer_url(raw),
                Err(ErrorCode::Denied),
                "must reject non-public transfer endpoint {raw}"
            );
        }
    }

    #[test]
    fn encoded_path_traversal_and_header_content_type_conflicts_are_rejected() {
        let approved = "https://translate.example.com/v1/translate";
        for bad in [
            "/v1/translate/%2e%2e/admin",
            "/v1/translate/%2E%2E/admin",
            "/v1/translate/%2fadmin",
            "/v1/translate/%2Fadmin",
            "/v1/translate/%5cadmin",
            "/v1/translate/%5Cadmin",
            "https://translate.example.com/v1/translate/%2e%2e/admin",
            "/v1/translate/%2",
            "/v1/translate/%zz",
        ] {
            assert_eq!(
                resolve_pinned_endpoint(approved, bad),
                Err(ErrorCode::Denied),
                "must reject encoded traversal endpoint {bad}"
            );
        }
        // Legitimate sub-path with encoded query param stays allowed.
        assert!(resolve_pinned_endpoint(approved, "/v1/translate/batch?next=%2fok").is_ok());

        // Content-Type resolution from headers + conflict rejection.
        let reg = SubtitleTransferRegistry::default();
        let ledger = Ledger::default();
        let spec = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec![approved.into()],
            max_payload_bytes: None,
            disclosure: None,
        };
        let issue_one = || {
            let grants = BTreeSet::from([Capability::SubtitleTranslate]);
            reg.begin(
                BeginSubtitleTranslationParams {
                    plugin_id: "vendor.tr".into(),
                    session_id: Id(1),
                    media_id: Id(1),
                    generation: Generation {
                        media: Id(1),
                        seek: Id(0),
                        context: Id(0),
                    },
                    track_id: 1,
                    track_revision: 1,
                    source_lang: Some("en".into()),
                    target_lang: "zh-Hans".into(),
                    format: SubtitleFormat::WebVtt,
                    source_text: "WEBVTT\n\n00:00.000 --> 00:01.000\nLine \"quoted\"\n".into(),
                    approved_destination: Some(approved.into()),
                    workbench_instance_id: None,
                },
                SubtitlePluginIdentity {
                    installation_id: "inst-ct".into(),
                    content_digest: [7u8; 32],
                    grants: &grants,
                    transfer_spec: Some(&spec),
                },
                &ledger,
                None,
            )
            .unwrap()
        };
        let ctx = SubtitleBindingContext {
            session_id: Id(1),
            media_id: Id(1),
            media_generation: Id(1),
            track_id: 1,
            track_revision: 1,
            installation_id: "inst-ct".into(),
            content_digest: [7u8; 32],
            workbench_alive: true,
        };

        // Case 1: content_type: None + Content-Type header application/json -> MUST JSON-escape!
        let issued1 = issue_one();
        let headers_json = [(
            "Content-Type".into(),
            "application/json; charset=utf-8".into(),
        )];
        let plan = reg
            .prepare_scoped_transfer(
                ScopedTransferRequest {
                    plugin_id: "vendor.tr",
                    request_id: issued1.grant.request_id,
                    transfer_id: issued1.grant.transfer_ref.unwrap(),
                    endpoint: approved,
                    content_type: None,
                    headers: &headers_json,
                    payload_template: br#"{"text":"{{subtitle}}"}"#,
                },
                &ctx,
                None,
            )
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&plan.body)
            .expect("header-supplied application/json must JSON-escape substituted subtitle");
        assert!(parsed["text"].as_str().unwrap().contains("\"quoted\""));

        // Case 2: conflicting content_type vs header -> InvalidArgument!
        let issued2 = issue_one();
        let headers_conflict = [("Content-Type".into(), "application/json".into())];
        assert_eq!(
            reg.prepare_scoped_transfer(
                ScopedTransferRequest {
                    plugin_id: "vendor.tr",
                    request_id: issued2.grant.request_id,
                    transfer_id: issued2.grant.transfer_ref.unwrap(),
                    endpoint: approved,
                    content_type: Some("text/plain"),
                    headers: &headers_conflict,
                    payload_template: br#"{"text":"{{subtitle}}"}"#,
                },
                &ctx,
                None,
            )
            .err(),
            Some(ErrorCode::InvalidArgument)
        );

        // Case 3: conflicting duplicate Content-Type headers -> InvalidArgument!
        let headers_dup = [
            ("Content-Type".into(), "text/plain".into()),
            ("content-type".into(), "application/json".into()),
        ];
        assert_eq!(
            reg.prepare_scoped_transfer(
                ScopedTransferRequest {
                    plugin_id: "vendor.tr",
                    request_id: issued2.grant.request_id,
                    transfer_id: issued2.grant.transfer_ref.unwrap(),
                    endpoint: approved,
                    content_type: None,
                    headers: &headers_dup,
                    payload_template: br#"{"text":"{{subtitle}}"}"#,
                },
                &ctx,
                None,
            )
            .err(),
            Some(ErrorCode::InvalidArgument)
        );

        // Case 4: revoke_session cancels grants and post-consumption revocation cancels grant_cancel!
        let (grant, cancel, _prev_state) = reg
            .verify_and_consume_submission_with_cancel(
                SubtitleSubmission {
                    plugin_id: "vendor.tr",
                    request_id: issued2.grant.request_id,
                    media: Id(1),
                    generation: Generation {
                        media: Id(1),
                        seek: Id(0),
                        context: Id(0),
                    },
                    format: SubtitleFormat::WebVtt,
                    subtitle_bytes: b"WEBVTT\n\n00:00.000 --> 00:01.000\nTranslated\n",
                },
                &ctx,
                None,
            )
            .unwrap();
        assert!(!cancel.is_cancelled());
        reg.revoke_session(grant.session_id);
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn read_pinned_http_response_handles_100_204_304_strict_framing_and_many_headers() {
        let cancel = HttpCancel::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        let ledger = Ledger::default();
        let read_raw = |wire: &[u8]| {
            read_pinned_http_response(
                std::io::Cursor::new(wire.to_vec()),
                &cancel,
                deadline,
                &ledger,
                "inst-resp-test",
            )
            .map(|(status, body, _mem)| (status, body))
        };

        // 100 Continue followed by 200 OK succeeds and yields final body.
        let (status, body) = read_raw(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");

        // 204 No Content and 304 Not Modified return empty body immediately without hanging on body.
        assert_eq!(
            read_raw(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap(),
            (204, Vec::new())
        );
        assert_eq!(
            read_raw(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 99\r\n\r\n").unwrap(),
            (304, Vec::new())
        );

        // Chunked transfer encoding decodes cleanly.
        let (status, body) = read_raw(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"hello world");

        // More than 64 response headers (up to 128) accepted by canonical parse_response_head.
        let mut many_headers = String::from("HTTP/1.1 200 OK\r\n");
        for i in 0..80 {
            let _ = write!(many_headers, "X-Test-{i}: v{i}\r\n");
        }
        many_headers.push_str("Content-Length: 2\r\n\r\nok");
        assert_eq!(
            read_raw(many_headers.as_bytes()).unwrap(),
            (200, b"ok".to_vec())
        );

        // Strict framing rejections:
        // - 101 Switching Protocols rejected
        assert_eq!(
            read_raw(b"HTTP/1.1 101 Switching Protocols\r\n\r\n"),
            Err(ErrorCode::IoError)
        );
        // - Duplicate Content-Length rejected
        assert_eq!(
            read_raw(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\nok"),
            Err(ErrorCode::IoError)
        );
        // - Transfer-Encoding: gzip, chunked rejected
        assert_eq!(
            read_raw(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n"),
            Err(ErrorCode::IoError)
        );
        // - Transfer-Encoding: chunked + Content-Length smuggling rejected
        assert_eq!(
            read_raw(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n2\r\nok\r\n0\r\n\r\n"
            ),
            Err(ErrorCode::IoError)
        );
        // - Non-identity Content-Encoding rejected with Unsupported
        assert_eq!(
            read_raw(b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 2\r\n\r\nok"),
            Err(ErrorCode::Unsupported)
        );
        // - Truncated Content-Length body rejected
        assert_eq!(
            read_raw(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort"),
            Err(ErrorCode::IoError)
        );
    }

    #[test]
    fn release_unstarted_transfer_restores_single_use_grant_only_before_completion() {
        let approved = "https://translate.example.com/v1/translate";
        let reg = SubtitleTransferRegistry::default();
        let ledger = Ledger::default();
        let spec = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec![approved.into()],
            max_payload_bytes: None,
            disclosure: None,
        };
        let grants = BTreeSet::from([Capability::SubtitleTranslate]);
        let issued = reg
            .begin(
                BeginSubtitleTranslationParams {
                    plugin_id: "vendor.tr".into(),
                    session_id: Id(1),
                    media_id: Id(1),
                    generation: Generation {
                        media: Id(1),
                        seek: Id(0),
                        context: Id(0),
                    },
                    track_id: 1,
                    track_revision: 1,
                    source_lang: Some("en".into()),
                    target_lang: "zh".into(),
                    format: SubtitleFormat::WebVtt,
                    source_text: "WEBVTT\n\n00:00.000 --> 00:01.000\nHello\n".into(),
                    approved_destination: Some(approved.into()),
                    workbench_instance_id: None,
                },
                SubtitlePluginIdentity {
                    installation_id: "inst-rollback".into(),
                    content_digest: [2u8; 32],
                    grants: &grants,
                    transfer_spec: Some(&spec),
                },
                &ledger,
                None,
            )
            .unwrap();
        let ctx = SubtitleBindingContext {
            session_id: Id(1),
            media_id: Id(1),
            media_generation: Id(1),
            track_id: 1,
            track_revision: 1,
            installation_id: "inst-rollback".into(),
            content_digest: [2u8; 32],
            workbench_alive: true,
        };
        let transfer_ref = issued.grant.transfer_ref.unwrap();
        let make_req = || ScopedTransferRequest {
            plugin_id: "vendor.tr",
            request_id: issued.grant.request_id,
            transfer_id: transfer_ref,
            endpoint: approved,
            content_type: Some("text/plain"),
            headers: &[],
            payload_template: b"{{subtitle}}",
        };
        let _plan = reg.prepare_scoped_transfer(make_req(), &ctx, None).unwrap();
        // Second prepare while in-flight is rejected (single-use).
        assert_eq!(
            reg.prepare_scoped_transfer(make_req(), &ctx, None).err(),
            Some(ErrorCode::Denied)
        );
        // Rolling back an unstarted transfer (e.g. io.submit failure) re-enables the single-use grant.
        reg.release_unstarted_transfer(issued.grant.request_id, transfer_ref);
        assert!(reg.prepare_scoped_transfer(make_req(), &ctx, None).is_ok());

        // Rolling back an unstarted submission restores pre-completion state so the user can retry.
        let sub = || SubtitleSubmission {
            plugin_id: "vendor.tr",
            request_id: issued.grant.request_id,
            media: Id(1),
            generation: Generation {
                media: Id(1),
                seek: Id(0),
                context: Id(0),
            },
            format: SubtitleFormat::WebVtt,
            subtitle_bytes: b"WEBVTT\n\n00:00.000 --> 00:01.000\nTranslated\n",
        };
        let (grant, _cancel, prev_state) = reg
            .verify_and_consume_submission_with_cancel(sub(), &ctx, None)
            .unwrap();
        assert_eq!(grant.state, SubtitleTransferGrantState::Completed);
        assert_eq!(prev_state, SubtitleTransferGrantState::TransferExecuted);
        // Immediate duplicate submission is rejected while Completed.
        assert_eq!(
            reg.verify_and_consume_submission_with_cancel(sub(), &ctx, None)
                .err(),
            Some(ErrorCode::Denied)
        );
        // Rollback restores TransferExecuted so retry succeeds.
        reg.release_unstarted_submission(issued.grant.request_id, prev_state);
        let (grant_retry, _, _) = reg
            .verify_and_consume_submission_with_cancel(sub(), &ctx, None)
            .unwrap();
        assert_eq!(grant_retry.state, SubtitleTransferGrantState::Completed);
        // Completed grant immediately drops cached source_text from memory.
        let inner = reg.inner.lock().unwrap();
        assert!(
            inner
                .grants
                .get(&issued.grant.request_id)
                .is_some_and(|e| e.source_text.is_none())
        );
    }
    #[test]
    fn selected_route_is_identifiable_without_disclosing_url_or_changing_authority() {
        let a = "https://translate-a.example.invalid/v1/translate";
        let b = "https://translate-b.example.invalid/v2/text";
        let reg = SubtitleTransferRegistry::default();
        let ledger = Ledger::default();
        let spec = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec![a.into(), b.into()],
            max_payload_bytes: None,
            disclosure: None,
        };
        let issue_one = |approved: Option<&str>| {
            let grants = BTreeSet::from([Capability::SubtitleTranslate]);
            reg.begin(
                BeginSubtitleTranslationParams {
                    plugin_id: "vendor.tr".into(),
                    session_id: Id(1),
                    media_id: Id(1),
                    generation: Generation {
                        media: Id(1),
                        seek: Id(0),
                        context: Id(0),
                    },
                    track_id: 1,
                    track_revision: 1,
                    source_lang: Some("en".into()),
                    target_lang: "zh-Hans".into(),
                    format: SubtitleFormat::WebVtt,
                    source_text: "WEBVTT\n\n00:00.000 --> 00:01.000\nLine \"quoted\"\n".into(),
                    approved_destination: approved.map(str::to_owned),
                    workbench_instance_id: None,
                },
                SubtitlePluginIdentity {
                    installation_id: "inst-ct".into(),
                    content_digest: [7u8; 32],
                    grants: &grants,
                    transfer_spec: Some(&spec),
                },
                &ledger,
                None,
            )
        };
        let ctx = SubtitleBindingContext {
            session_id: Id(1),
            media_id: Id(1),
            media_generation: Id(1),
            track_id: 1,
            track_revision: 1,
            installation_id: "inst-ct".into(),
            content_digest: [7u8; 32],
            workbench_alive: true,
        };

        // Model a recipient that stores the approved selection but loses the reply.
        // An identical track key in another installation must confer no authority.
        assert_eq!(issue_one(None).err(), Some(ErrorCode::Denied));
        assert_eq!(reg.active_grant_count_for("inst-ct"), 0);
        let issued = issue_one(Some(a)).unwrap();
        let mut received = Vec::new();
        let mut deliver = |binding: &SubtitleBindingContext| -> Result<(), ErrorCode> {
            let plan = reg.prepare_scoped_transfer(
                ScopedTransferRequest {
                    plugin_id: "vendor.tr",
                    request_id: issued.grant.request_id,
                    transfer_id: issued.grant.transfer_ref.unwrap(),
                    endpoint: a,
                    content_type: Some("text/plain"),
                    headers: &[],
                    payload_template: b"{{subtitle}}",
                },
                binding,
                None,
            )?;
            received.push((plan.owner, plan.body));
            // The operation started. A lost reply cannot restore its single-use grant.
            Err(ErrorCode::Timeout)
        };
        for changed in [
            SubtitleBindingContext {
                installation_id: "other".into(),
                ..ctx.clone()
            },
            SubtitleBindingContext {
                content_digest: [0; 32],
                ..ctx.clone()
            },
            SubtitleBindingContext {
                track_revision: 2,
                ..ctx.clone()
            },
        ] {
            assert_eq!(deliver(&changed), Err(ErrorCode::Denied));
        }
        assert_eq!(deliver(&ctx), Err(ErrorCode::Timeout));
        assert_eq!(deliver(&ctx), Err(ErrorCode::Denied));
        assert_eq!(
            reg.get_grant(issued.grant.request_id).unwrap().state,
            SubtitleTransferGrantState::TransferExecuted
        );
        reg.revoke_installation("inst-ct");
        assert_eq!(deliver(&ctx), Err(ErrorCode::Denied));
        assert_eq!(
            received,
            [(
                "inst-ct".into(),
                b"WEBVTT\n\n00:00.000 --> 00:01.000\nLine \"quoted\"\n".to_vec()
            )]
        );

        let mut events = Vec::new();
        for (dest, submitted) in [(a, a), (b, a), (b, b)] {
            let issued = issue_one(Some(dest)).unwrap();
            let mut ev = serde_json::to_value(&issued.event).unwrap();
            ev.as_object_mut().unwrap().remove("request_id");
            ev.as_object_mut().unwrap().remove("source_blob");
            events.push(ev);
            let plan = reg.prepare_scoped_transfer(
                ScopedTransferRequest {
                    plugin_id: "vendor.tr",
                    request_id: issued.grant.request_id,
                    transfer_id: issued.grant.transfer_ref.unwrap(),
                    endpoint: submitted,
                    content_type: Some("text/plain"),
                    headers: &[],
                    payload_template: b"{{subtitle}}",
                },
                &ctx,
                None,
            );

            assert_eq!(plan.is_ok(), dest == submitted);
        }
        assert_eq!(events[0]["endpoint_index"], 0);
        assert_eq!(events[1]["endpoint_index"], 1);
        assert_eq!(events[1], events[2]);
        assert!(!events.iter().any(|e| e.to_string().contains("https://")));
    }

    #[test]
    fn pinned_query_integrity_ledger_accounting_and_latin1_obs_text_wire_encoding() {
        // 1. Pinned query integrity: approved endpoint with query parameters rejects
        //    any guest endpoint override that strips or mutates the pinned query.
        let approved_q =
            "https://translate.example.com/v1/translate?api-version=2024-10&tenant=prod";
        for rejected in [
            "https://translate.example.com/v1/translate",
            "/v1/translate",
            "/v1/translate/batch",
            "https://translate.example.com/v1/translate?api-version=2024-10",
            "https://translate.example.com/v1/translate?api-version=2024-10&tenant=evil",
            "/v1/translate?tenant=prod&api-version=2024-10",
        ] {
            assert_eq!(
                resolve_pinned_endpoint(approved_q, rejected),
                Err(ErrorCode::Denied),
                "must reject query strip/mutation `{rejected}` against `{approved_q}`"
            );
        }
        assert_eq!(
            resolve_pinned_endpoint(approved_q, approved_q)
                .unwrap()
                .as_str(),
            approved_q
        );
        assert_eq!(
            resolve_pinned_endpoint(
                approved_q,
                "/v1/translate/batch?api-version=2024-10&tenant=prod"
            )
            .unwrap()
            .as_str(),
            "https://translate.example.com/v1/translate/batch?api-version=2024-10&tenant=prod"
        );

        // 2. Ledger HostBytes accounting across begin -> prepare_scoped_transfer -> drop.
        let reg = SubtitleTransferRegistry::default();
        let ledger = Ledger::default();
        let owner = "0123456789abcdef0123456789abcdef";
        let spec = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec![approved_q.into()],
            max_payload_bytes: None,
            disclosure: None,
        };
        let grants = BTreeSet::from([Capability::SubtitleTranslate]);
        let make_params = || BeginSubtitleTranslationParams {
            plugin_id: "vendor.tr".into(),
            session_id: Id(1),
            media_id: Id(1),
            generation: Generation {
                media: Id(1),
                seek: Id(0),
                context: Id(0),
            },
            track_id: 1,
            track_revision: 1,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: "WEBVTT\n\n00:00.000 --> 00:02.000\nHello world\n".repeat(64),
            approved_destination: Some(approved_q.into()),
            workbench_instance_id: None,
        };

        // Exhausted owner HostBytes blocks `begin` before retaining unbounded source_text.
        let drain = ledger
            .reserve(owner, &[(Resource::HostBytes, 128 << 20)])
            .unwrap();
        assert_eq!(
            reg.begin(
                make_params(),
                SubtitlePluginIdentity {
                    installation_id: owner.into(),
                    content_digest: [9u8; 32],
                    grants: &grants,
                    transfer_spec: Some(&spec),
                },
                &ledger,
                None,
            )
            .err(),
            Some(ErrorCode::QuotaExceeded)
        );
        drop(drain);

        let issued = reg
            .begin(
                make_params(),
                SubtitlePluginIdentity {
                    installation_id: owner.into(),
                    content_digest: [9u8; 32],
                    grants: &grants,
                    transfer_spec: Some(&spec),
                },
                &ledger,
                None,
            )
            .unwrap();
        assert!(
            ledger.used(Some(owner), Resource::HostBytes) >= 2048,
            "retained GrantEntry.source_text + source_blob must be accounted under owner"
        );
        // Drop event's source_blob lease; GrantEntry.source_text lease must still remain accounted.
        let req_id = issued.grant.request_id;
        let xfer_id = issued.grant.transfer_ref.unwrap();
        drop(issued);
        assert!(
            ledger.used(Some(owner), Resource::HostBytes) >= 2048,
            "GrantEntry.source_text must stay accounted in Ledger until consumed or revoked"
        );

        let ctx = SubtitleBindingContext {
            session_id: Id(1),
            media_id: Id(1),
            media_generation: Id(1),
            track_id: 1,
            track_revision: 1,
            installation_id: owner.into(),
            content_digest: [9u8; 32],
            workbench_alive: true,
        };
        let prepared = reg
            .prepare_scoped_transfer(
                ScopedTransferRequest {
                    plugin_id: "vendor.tr",
                    request_id: req_id,
                    transfer_id: xfer_id,
                    endpoint: approved_q,
                    content_type: Some("application/json"),
                    headers: &[],
                    payload_template: br#"{"subtitle":"{{subtitle}}"}"#,
                },
                &ctx,
                None,
            )
            .unwrap();
        assert!(
            ledger.used(Some(owner), Resource::HostBytes) >= prepared.body.len() as u64,
            "PreparedSubtitleTransfer must hold HostBytes lease while in flight"
        );
        reg.clear_dispatched_source_text(req_id, xfer_id);
        drop(prepared);
        assert_eq!(
            ledger.used(None, Resource::HostBytes),
            0,
            "dropping PreparedSubtitleTransfer after source_text consumption must release all HostBytes"
        );

        // 3. HTTP/1.1 header wire serialization encodes ASCII zero-copy and obs-text (U+0080..=U+00FF) as single Latin-1 bytes.
        let ascii_wire = crate::url_resolver::http_wire_bytes("X-Test: plain-ascii\r\n");
        assert!(matches!(ascii_wire, std::borrow::Cow::Borrowed(_)));
        let obs_wire =
            crate::url_resolver::http_wire_bytes("X-Meta: caf\u{00E9}\u{00A0}\u{00FF}\r\n");
        assert_eq!(
            obs_wire.as_ref(),
            b"X-Meta: caf\xE9\xA0\xFF\r\n",
            "obs-text characters must serialize as single Latin-1 octets rather than multi-byte UTF-8"
        );
    }
}
