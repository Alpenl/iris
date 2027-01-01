//! An independently signed player release covers policy as well as bytes.
//! A package, checksum file, or writable catalog can never supply the issuer.
use super::{
    Approval, InstallError, LocalApproval, LocalTrust, SHA256, digest, hex_encode, release,
};
use iris_api::{PLUGIN_API_VERSION, v2::PluginDependency};
use iris_base::bounded_json;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Distribution {
    schema: String,
    publisher: String,
    repository: String,
    plugin_id: String,
    version: String,
    sha256: String,
    host_version: String,
    approved_at: u64,
    valid_until: u64,
    allow_rollback: bool,
    dependencies: Vec<PluginDependency>,
}

impl LocalTrust {
    /// Only the trusted application supplies the independent publisher key.
    /// The detached signature covers the exact UTF-8 release manifest,
    /// including its host restriction, expiry and dependency declarations.
    pub fn approve_distribution(
        &self,
        publisher_key: &[u8; 32],
        manifest: &[u8],
        signature: &[u8],
    ) -> Result<(), InstallError> {
        if manifest.len() > release::SUMS_LIMIT || signature.len() != 64 {
            return Err(InstallError::Untrusted);
        }
        UnparsedPublicKey::new(&ED25519, publisher_key)
            .verify(manifest, signature)
            .map_err(|_| InstallError::Untrusted)?;
        let data: Distribution = bounded_json::decode_exact(manifest, release::SUMS_LIMIT)
            .map_err(|_| InstallError::Untrusted)?;
        if data.schema != "iris-plugin-release/v1"
            || data.publisher != hex_encode(digest(&SHA256, publisher_key).as_ref())
            || !data.version.starts_with("0.0.")
            || data.sha256.bytes().any(|b| b.is_ascii_uppercase())
            || PluginDependency::validate_all(
                &data.plugin_id,
                &data.dependencies,
                Some(PLUGIN_API_VERSION),
            )
            .is_err()
        {
            return Err(InstallError::Untrusted);
        }
        let time = |seconds| {
            UNIX_EPOCH
                .checked_add(Duration::from_secs(seconds))
                .ok_or(InstallError::Expired)
        };
        let scope = LocalApproval {
            public_key: *publisher_key,
            repository: data.repository,
            plugin_id: data.plugin_id,
            version: data.version,
            sha256: release::sha256(&data.sha256).ok_or(InstallError::Untrusted)?,
            host_version: data.host_version,
            approved_at: time(data.approved_at)?,
            valid_until: time(data.valid_until)?,
            allow_rollback: data.allow_rollback,
        };
        self.publish(self.pending(scope, Approval::Distribution(data.dependencies))?)
    }
}
