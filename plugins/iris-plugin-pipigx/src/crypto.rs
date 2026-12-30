//! Pipi Gaoxiao's native request framing, reimplemented for the Iris Wasm guest.
//! The app creates a fresh AES-128 key per process, sends it as an RSA-OAEP
//! envelope, then frames each payload as IV || AES-128-CBC(PKCS#7).
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

use aes::Aes128;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cbc::{
    Decryptor, Encryptor,
    cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7},
};
use flate2::read::GzDecoder;
use md5::{Digest, Md5};
use iris_plugin_sdk::{api::v2::ErrorCode, client::Host};
use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng;
use rsa::{Oaep, RsaPublicKey, pkcs8::DecodePublicKey};
use sha2::Sha256;

const PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAttNYYI22R9cqurWyWcJ6
h1R/fo/K17ekzuz5cHpR85qsMhVW7xIAcpuDzufTbE3/4cJO+r6XwZ8o3/e8mik2
PqUqG2GlpyHSfC1v1bcqvvjCKi5Gux5qvbPbP9kzSgOODh8Z+22Ai/NBTk8CWZIv
YWuFm0nHy5Hlhh3KzpWPKCWySsYpqXe0R2p0Q3ybFsl9EksZSnTzUcnjJXJe0PaQ
F1b77h8mzZKtRdW+U5h53Rfm7NwT07g3FFN6txuKeUE51TjhesQ9uA/wfXUJRY6s
c60XJZ/bGQMBpIv/qNydEpib7u5ONJ/UAlvTkuXaewSs1Pq9c/udWQzwdoff5D9X
eQIDAQAB
-----END PUBLIC KEY-----";

const MAX_PLAIN_BYTES: usize = 8 * 1024 * 1024;
const MAX_GZIP_BYTES: usize = 16 * 1024 * 1024;

pub struct CryptoSession {
    aes_key: [u8; 16],
    default_protocol_header: String,
    response_protocol_header: Option<String>,
    response_protocol_expires_at: Option<u64>,
}

impl CryptoSession {
    /// Create a fresh process-equivalent AES key and its cat-prefixed RSA-OAEP header.
    pub fn new(host: &mut impl Host) -> Result<Self, ErrorCode> {
        let mut aes_key = [0u8; 16];
        host.random(&mut aes_key)?;

        // Seed StdRng from the host entropy source. This keeps the RSA crate from
        // trying to access an OS RNG directly inside the Wasm sandbox.
        let mut seed = [0u8; 32];
        host.random(&mut seed)?;
        let mut rng = ChaCha20Rng::from_seed(seed);
        seed.fill(0);

        let public_key =
            RsaPublicKey::from_public_key_pem(PUBLIC_KEY_PEM).map_err(|_| ErrorCode::Internal)?;
        let encrypted_key = public_key
            .encrypt(&mut rng, Oaep::new::<Sha256>(), &aes_key)
            .map_err(|_| ErrorCode::Internal)?;
        let default_protocol_header = format!("cat-{}", STANDARD.encode(encrypted_key));

        Ok(Self {
            aes_key,
            default_protocol_header,
            response_protocol_header: None,
            response_protocol_expires_at: None,
        })
    }

    /// Return the server-provided protocol header while it is valid, then fall
    /// back to the original cat-prefixed key, matching NetCrypto.getProtocolKey.
    pub fn protocol_header(&self) -> &str {
        match (
            self.response_protocol_header.as_deref(),
            self.response_protocol_expires_at,
        ) {
            (Some(header), Some(expires_at)) if unix_seconds() <= expires_at => header,
            _ => &self.default_protocol_header,
        }
    }

    /// NetCrypto.setProtocolKey accepts response headers shaped like
    /// 1-duck-<unix-expiry>-<opaque-token>. The AES session key is unchanged;
    /// this value is used for subsequent X-Xc-Proto-Req headers.
    pub fn set_protocol_key(&mut self, header: &str) {
        let mut parts = header.splitn(4, '-');
        let version = parts.next().unwrap_or_default();
        let algorithm = parts.next().unwrap_or_default();
        let expires_at = parts.next().and_then(|value| value.parse::<u64>().ok());
        let token = parts.next().unwrap_or_default();

        match (version.is_empty(), algorithm.is_empty(), expires_at, token.is_empty()) {
            (false, false, Some(expires_at), false) if unix_seconds() <= expires_at => {
                self.response_protocol_header = Some(header.split_once('-').map(|(_, value)| value).unwrap_or(header).to_owned());
                self.response_protocol_expires_at = Some(expires_at);
            }
            _ => {
                self.response_protocol_header = None;
                self.response_protocol_expires_at = None;
            }
        }
    }

    /// The normal Pipi API signing mode is v2- followed by lowercase MD5
    /// of the already AES-framed request bytes. The URL is used by the native
    /// library only for a special internal marker path; public API endpoints
    /// use the plain v2 form.
    pub fn sign_request(&self, _url: &str, encrypted_body: &[u8]) -> String {
        native_v2_signature(encrypted_body)
    }

    /// Encrypt one JSON request body and prepend the 16-byte native IV header.
    pub fn encode_request(
        &self,
        host: &mut impl Host,
        plain: &[u8],
    ) -> Result<Vec<u8>, ErrorCode> {
        encode_aes128_cbc(host, &self.aes_key, plain)
    }

    /// Decrypt a response. gzip is true for application/xcp responses.
    pub fn decode_response(&self, body: &[u8], gzip: bool) -> Result<Vec<u8>, ErrorCode> {
        decode_aes128_cbc(&self.aes_key, body, gzip)
    }

    /// Match the Android response interceptor: a missing X-Xc-Proto-Res means
    /// the body is already plaintext; with the header, update protocol state
    /// and then AES-decrypt (and optionally GZIP-decompress) the body.
    pub fn decode_api_response(
        &mut self,
        body: &[u8],
        response_protocol_header: Option<&str>,
        gzip: bool,
    ) -> Result<Vec<u8>, ErrorCode> {
        match response_protocol_header.filter(|header| !header.trim().is_empty()) {
            Some(header) => {
                self.set_protocol_key(header);
                self.decode_response(body, gzip)
            }
            None => Ok(body.to_vec()),
        }
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn native_v2_signature(encrypted_body: &[u8]) -> String {
    let digest = Md5::digest(encrypted_body);
    let mut hex = String::with_capacity(32);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("v2-{hex}")
}

fn encode_aes128_cbc(
    host: &mut impl Host,
    key: &[u8; 16],
    plain: &[u8],
) -> Result<Vec<u8>, ErrorCode> {
    if plain.len() > MAX_PLAIN_BYTES {
        return Err(ErrorCode::QuotaExceeded);
    }

    // Native encodeAES prepends 1..=16 random bytes so the JSON ends on a
    // 16-byte boundary. The second IV byte carries that prefix length.
    let prefix_len = 16 - (plain.len() % 16);
    let mut prefix = vec![0u8; prefix_len];
    let mut iv = [0u8; 16];
    let mut native_iv_random = [0u8; 15];
    host.random(&mut prefix)?;
    host.random(&mut native_iv_random)?;
    iv[0] = native_iv_random[0];
    iv[1] = prefix_len as u8;
    iv[2..].copy_from_slice(&native_iv_random[1..]);

    let mut framed = Vec::with_capacity(prefix_len + plain.len());
    framed.extend_from_slice(&prefix);
    framed.extend_from_slice(plain);

    let ciphertext = Encryptor::<Aes128>::new_from_slices(key, &iv)
        .map_err(|_| ErrorCode::InvalidArgument)?
        .encrypt_padded_vec_mut::<Pkcs7>(&framed);

    let mut output = Vec::with_capacity(16 + ciphertext.len());
    output.extend_from_slice(&iv);
    output.extend_from_slice(&ciphertext);
    Ok(output)
}

fn decode_aes128_cbc(
    key: &[u8; 16],
    body: &[u8],
    gzip: bool,
) -> Result<Vec<u8>, ErrorCode> {
    if body.len() < 32 || (body.len() - 16) % 16 != 0 || body.len() > MAX_GZIP_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    let iv: [u8; 16] = body[..16]
        .try_into()
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let prefix_len = iv[1] as usize;
    if !(1..=16).contains(&prefix_len) {
        return Err(ErrorCode::InvalidArgument);
    }

    let decrypted = Decryptor::<Aes128>::new_from_slices(key, &iv)
        .map_err(|_| ErrorCode::InvalidArgument)?
        .decrypt_padded_vec_mut::<Pkcs7>(&body[16..])
        .map_err(|_| ErrorCode::AuthFailed)?;
    if prefix_len > decrypted.len() {
        return Err(ErrorCode::InvalidArgument);
    }
    let payload = &decrypted[prefix_len..];

    if !gzip {
        return Ok(payload.to_vec());
    }
    let decoder = GzDecoder::new(payload);
    let mut output = Vec::new();
    decoder
        .take(MAX_GZIP_BYTES as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|_| ErrorCode::InvalidArgument)?;
    if output.len() > MAX_GZIP_BYTES {
        return Err(ErrorCode::QuotaExceeded);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use super::{decode_aes128_cbc, encode_aes128_cbc, CryptoSession, STANDARD};
    use iris_plugin_sdk::{
        api::v2::{ErrorCode, Id, task::Task},
        client::Host,
    };

    struct DeterministicHost(u8);
    impl Host for DeterministicHost {
        fn submit(&mut self, _task: &Task) -> Result<Id, ErrorCode> {
            Err(ErrorCode::Unsupported)
        }
        fn blob(&mut self, _bytes: &[u8]) -> Result<Id, ErrorCode> {
            Err(ErrorCode::Unsupported)
        }
        fn take_blob(&mut self, _id: Id) -> Result<Vec<u8>, ErrorCode> {
            Err(ErrorCode::Unsupported)
        }
        fn close(&mut self, _id: Id) {}
        fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
            for byte in bytes {
                *byte = self.0;
                self.0 = self.0.wrapping_add(1);
            }
            Ok(())
        }
    }

    #[test]
    fn native_v2_signature_matches_md5_format() {
        assert_eq!(
            super::native_v2_signature(b"abc"),
            "v2-900150983cd24fb0d6963f7d28e17f72"
        );
    }

    #[test]
    fn native_framing_roundtrips_various_lengths() {
        let key = [0x42; 16];
        for len in [0, 1, 15, 16, 17, 31, 32, 127, 4096] {
            let plain: Vec<u8> = (0..len).map(|n| (n & 0xff) as u8).collect();
            let mut host = DeterministicHost(1);
            let encrypted = encode_aes128_cbc(&mut host, &key, &plain).unwrap();
            assert_eq!(encrypted[1], (16 - (len % 16)) as u8);
            assert_eq!(decode_aes128_cbc(&key, &encrypted, false).unwrap(), plain);
        }
    }

    #[test]
    fn protocol_header_uses_cat_prefix_and_rsa_2048_envelope() {
        let mut host = DeterministicHost(31);
        let session = CryptoSession::new(&mut host).unwrap();
        assert!(session.protocol_header().starts_with("cat-"));
        let encrypted_key = STANDARD
            .decode(&session.protocol_header()[4..])
            .unwrap();
        assert_eq!(encrypted_key.len(), 256);
    }

    #[test]
    fn missing_response_protocol_header_means_plaintext() {
        let mut host = DeterministicHost(17);
        let mut session = CryptoSession::new(&mut host).unwrap();
        let plain = br#"{"ret":1}"#;
        assert_eq!(
            session.decode_api_response(plain, None, true).unwrap(),
            plain
        );
    }

    #[test]
    fn response_protocol_header_updates_and_expires() {
        let mut host = DeterministicHost(21);
        let mut session = CryptoSession::new(&mut host).unwrap();
        let initial_header = session.protocol_header().to_owned();
        let response_header = format!(
            "1-duck-{}-opaque-token",
            super::unix_seconds() + 60
        );
        let plain = br#"{"ret":1}"#;
        let encrypted = encode_aes128_cbc(&mut host, &session.aes_key, plain).unwrap();

        assert_eq!(
            session
                .decode_api_response(&encrypted, Some(&response_header), false)
                .unwrap(),
            plain
        );
        assert_eq!(session.protocol_header(), response_header.strip_prefix("1-").unwrap());

        session.set_protocol_key("1-duck-1-expired-token");
        assert_eq!(session.protocol_header(), initial_header);
    }

    #[test]
    fn invalid_frames_and_modified_ciphertext_are_rejected() {
        let key = [0x7a; 16];
        assert_eq!(
            decode_aes128_cbc(&key, b"too short", false),
            Err(ErrorCode::InvalidArgument)
        );
        let mut host = DeterministicHost(9);
        let mut encrypted = encode_aes128_cbc(&mut host, &key, b"payload").unwrap();
        encrypted[16] ^= 0x80;
        assert!(decode_aes128_cbc(&key, &encrypted, false).is_err());
    }
}
