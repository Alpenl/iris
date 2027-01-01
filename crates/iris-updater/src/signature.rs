//! Ed25519 verification of the `latest.json` release manifest.
//!
//! The release workflow signs `MANIFEST_SIGNATURE_CONTEXT || latest.json` and
//! uploads the base64 signature as `latest.json.sig`. Only a manifest verified
//! against a key embedded in this build may drive automatic download and install.

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::signature::{ED25519, UnparsedPublicKey};

/// Domain-separation prefix prepended to the manifest bytes before signing.
pub const MANIFEST_SIGNATURE_CONTEXT: &[u8] = b"iris-update-manifest-v1\0";

const EMBEDDED_PUBLIC_KEYS: &str = include_str!("../update-signing.pub");
const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;
pub(super) const MAX_SIGNATURE_FILE_BYTES: usize = 1024;

/// Manifest signing public keys compiled into this build (empty until configured).
pub fn embedded_manifest_keys() -> Vec<[u8; ED25519_PUBLIC_KEY_LEN]> {
    match parse_public_keys(EMBEDDED_PUBLIC_KEYS) {
        Ok(keys) => keys,
        Err(err) => {
            log::error!("embedded update signing keys are invalid: {err:#}");
            Vec::new()
        }
    }
}

/// Parses one base64 raw Ed25519 public key per line, ignoring blank and `#` lines.
pub fn parse_public_keys(text: &str) -> Result<Vec<[u8; ED25519_PUBLIC_KEY_LEN]>> {
    let mut keys = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let raw = STANDARD
            .decode(line)
            .with_context(|| format!("public key on line {} is not valid base64", idx + 1))?;
        let key: [u8; ED25519_PUBLIC_KEY_LEN] = raw.try_into().map_err(|raw: Vec<u8>| {
            anyhow::anyhow!(
                "public key on line {} has length {} bytes (expected 32 bytes)",
                idx + 1,
                raw.len()
            )
        })?;
        keys.push(key);
    }
    Ok(keys)
}

/// Verifies a base64 `latest.json.sig` body against `manifest` with any trusted key.
pub fn verify_manifest_signature(
    keys: &[[u8; ED25519_PUBLIC_KEY_LEN]],
    manifest: &[u8],
    signature_file: &[u8],
) -> Result<()> {
    if keys.is_empty() {
        bail!("no update signing public key configured in this build");
    }
    if signature_file.len() > MAX_SIGNATURE_FILE_BYTES {
        bail!("latest.json.sig exceeds maximum size");
    }
    let trimmed = std::str::from_utf8(signature_file)
        .context("latest.json.sig is not valid UTF-8")?
        .trim();
    let mut sig_buf = [0u8; 72];
    let sig_len = if trimmed.len() <= 96
        && let Ok(n) = STANDARD.decode_slice(trimmed, &mut sig_buf)
    {
        n
    } else {
        let decoded = STANDARD
            .decode(trimmed)
            .context("latest.json.sig is not valid base64")?;
        if decoded.len() != ED25519_SIGNATURE_LEN {
            bail!("latest.json.sig has invalid signature length");
        }
        sig_buf[..ED25519_SIGNATURE_LEN].copy_from_slice(&decoded);
        ED25519_SIGNATURE_LEN
    };
    if sig_len != ED25519_SIGNATURE_LEN {
        bail!("latest.json.sig has invalid signature length");
    }
    let signature = &sig_buf[..ED25519_SIGNATURE_LEN];
    let mut message = Vec::with_capacity(MANIFEST_SIGNATURE_CONTEXT.len() + manifest.len());
    message.extend_from_slice(MANIFEST_SIGNATURE_CONTEXT);
    message.extend_from_slice(manifest);
    if !keys.iter().any(|key| {
        UnparsedPublicKey::new(&ED25519, key)
            .verify(&message, signature)
            .is_ok()
    }) {
        bail!("latest.json signature verification failed");
    }
    Ok(())
}
