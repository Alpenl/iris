//! One-time test authority, created in memory and never written to a profile.
use super::{InstallError, LocalTrust, Package};
use iris_base::text::hex_encode;
use ring::rand::SystemRandom;
use ring::{
    digest::{SHA256, digest},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

pub(crate) struct Issuer(pub(crate) Ed25519KeyPair);

impl Issuer {
    pub(crate) fn new() -> Self {
        let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Self(Ed25519KeyPair::from_pkcs8(secret.as_ref()).unwrap())
    }

    pub(crate) fn key(&self) -> &[u8; 32] {
        self.0.public_key().as_ref().try_into().unwrap()
    }

    pub(crate) fn claim(&self, package: &Package) -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        json!({
            "schema":"iris-plugin-release/v1",
            "publisher": hex_encode(digest(&SHA256, self.key()).as_ref()),
            "repository":"isolated/player",
            "plugin_id":package.manifest().id,
            "version":package.manifest().version,
            "sha256":hex_encode(&package.sha256()),
            "host_version":env!("CARGO_PKG_VERSION"),
            "approved_at":now - 30,
            "valid_until":now + 300,
            "allow_rollback":false,
            "dependencies":package.manifest().dependencies,
        })
    }

    pub(crate) fn approve(&self, trust: &LocalTrust, claim: &Value) -> Result<(), InstallError> {
        let text = serde_json::to_vec(claim).unwrap();
        trust.approve_distribution(self.key(), &text, self.0.sign(&text).as_ref())
    }
}
