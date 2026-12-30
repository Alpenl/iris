//! Pipi Gaoxiao's native request framing, reimplemented for the Iris Wasm guest.
//! The app creates a fresh AES-128 key per process, sends it as an RSA-OAEP
//! envelope, then frames each payload as IV || AES-128-CBC(random-prefix || payload).
//! The random prefix aligns plaintext to 16 bytes; native AES uses NoPadding.
use std::io::Read;

use aes::Aes128;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cbc::{
    Decryptor, Encryptor,
    cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::NoPadding},
};
use flate2::read::GzDecoder;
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
    pub fn protocol_header(&self, host: &mut impl Host) -> Result<&str, ErrorCode> {
        let now = unix_seconds(host)?;
        Ok(match (
            self.response_protocol_header.as_deref(),
            self.response_protocol_expires_at,
        ) {
            (Some(header), Some(expires_at)) if now <= expires_at => header,
            _ => &self.default_protocol_header,
        })
    }

    /// NetCrypto.setProtocolKey accepts response headers shaped like
    /// 1-duck-<unix-expiry>-<opaque-token>. The AES session key is unchanged;
    /// this value is used for subsequent X-Xc-Proto-Req headers.
    pub fn set_protocol_key(
        &mut self,
        host: &mut impl Host,
        header: &str,
    ) -> Result<(), ErrorCode> {
        let mut parts = header.splitn(4, '-');
        let version = parts.next().unwrap_or_default();
        let algorithm = parts.next().unwrap_or_default();
        let expires_at = parts.next().and_then(|value| value.parse::<u64>().ok());
        let token = parts.next().unwrap_or_default();

        let valid_shape = !version.is_empty() && !algorithm.is_empty() && !token.is_empty();
        if valid_shape
            && let Some(expires_at) = expires_at
            && unix_seconds(host)? <= expires_at
        {
            self.response_protocol_header = Some(
                header
                    .split_once('-')
                    .map(|(_, value)| value)
                    .unwrap_or(header)
                    .to_owned(),
            );
            self.response_protocol_expires_at = Some(expires_at);
        } else {
            self.response_protocol_header = None;
            self.response_protocol_expires_at = None;
        }
        Ok(())
    }

    /// Public Pipi API requests use v2- plus the app-specific MD5 variant
    /// of the AES-framed bytes. This matches NetCrypto.sign for guest/register
    /// and recommendation endpoints; URL-specific legacy marker paths are
    /// outside the plugin's public request flow.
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
        host: &mut impl Host,
        body: &[u8],
        response_protocol_header: Option<&str>,
        gzip: bool,
    ) -> Result<Vec<u8>, ErrorCode> {
        match response_protocol_header.filter(|header| !header.trim().is_empty()) {
            Some(header) => {
                self.set_protocol_key(host, header)?;
                self.decode_response(body, gzip)
            }
            None => Ok(body.to_vec()),
        }
    }
}

/// Iris host clock kind=0 is Unix milliseconds; SystemTime::now() panics in
/// wasm32-unknown-unknown, so time must always come through the host import.
fn unix_seconds(host: &mut impl Host) -> Result<u64, ErrorCode> {
    Ok(host.clock(false)?.0 / 1000)
}

// The Android libnet_crypto implementation uses the MD5 compression function and
// padding, but with an app-specific initial state instead of RFC 1321's IV.
// This vector was verified against NetCrypto.sign(url, body) in the ARM64 library.
const NATIVE_MD5_IV: [u32; 4] = [
    0x6755_2301,
    0xedcd_ab89,
    0x98ba_defe,
    0x1632_5476,
];

const MD5_SHIFTS: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
    0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
    0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
    0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
    0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
    0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
    0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
    0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
    0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
    0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
    0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
    0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
    0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
    0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
    0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
    0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
];

fn native_md5(input: &[u8]) -> [u8; 16] {
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let padded_len = (input.len() + 1 + 8 + 63) & !63;
    let mut padded = Vec::with_capacity(padded_len);
    padded.extend_from_slice(input);
    padded.push(0x80);
    padded.resize(padded_len - 8, 0);
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut state = NATIVE_MD5_IV;
    for block in padded.chunks_exact(64) {
        let mut words = [0u32; 16];
        for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }

        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(words[g]);
            let next_b = b.wrapping_add(sum.rotate_left(MD5_SHIFTS[i]));
            a = d;
            d = c;
            c = b;
            b = next_b;
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    for (chunk, word) in digest.chunks_exact_mut(4).zip(state) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    digest
}

fn native_v2_signature(encrypted_body: &[u8]) -> String {
    let digest = native_md5(encrypted_body);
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
    if framed.len() % 16 != 0 {
        return Err(ErrorCode::InvalidArgument);
    }

    // The native library's output length is exactly IV(16) + the aligned frame.
    // Do not add PKCS#7: that would append a spurious 16-byte block when aligned.
    let ciphertext = Encryptor::<Aes128>::new_from_slices(key, &iv)
        .map_err(|_| ErrorCode::InvalidArgument)?
        .encrypt_padded_vec_mut::<NoPadding>(&framed);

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
        .decrypt_padded_vec_mut::<NoPadding>(&body[16..])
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
        fn clock(&mut self, _monotonic: bool) -> Result<Id, ErrorCode> {
            Ok(Id(1_798_500_000_000))
        }
    }

    #[test]
    fn native_v2_signature_matches_arm64_library_vectors() {
        assert_eq!(
            super::native_v2_signature(b"pipi-signature-vector-2026"),
            "v2-b3fb312d48fb1e6e700885b93c15ef60"
        );
        assert_eq!(
            super::native_v2_signature(b"different-vector"),
            "v2-8db1eb6e377e4e2b46814502e78fd52f"
        );
    }

    #[test]
    fn native_framing_roundtrips_various_lengths() {
        let key = [0x42; 16];
        for len in [0, 1, 15, 16, 17, 31, 32, 127, 4096] {
            let plain: Vec<u8> = (0..len).map(|n| (n & 0xff) as u8).collect();
            let mut host = DeterministicHost(1);
            let encrypted = encode_aes128_cbc(&mut host, &key, &plain).unwrap();
            let prefix_len = 16 - (len % 16);
            assert_eq!(encrypted[1], prefix_len as u8);
            assert_eq!(encrypted.len(), 16 + prefix_len + len,
                "native NoPadding framing must not append an extra block");
            assert_eq!(decode_aes128_cbc(&key, &encrypted, false).unwrap(), plain);
        }
    }

    #[test]
    fn protocol_header_uses_cat_prefix_and_rsa_2048_envelope() {
        let mut host = DeterministicHost(31);
        let session = CryptoSession::new(&mut host).unwrap();
        assert!(session.protocol_header(&mut host).unwrap().starts_with("cat-"));
        let encrypted_key = STANDARD
            .decode(&session.protocol_header(&mut host).unwrap()[4..])
            .unwrap();
        assert_eq!(encrypted_key.len(), 256);
    }

    #[test]
    fn missing_response_protocol_header_means_plaintext() {
        let mut host = DeterministicHost(17);
        let mut session = CryptoSession::new(&mut host).unwrap();
        let plain = br#"{"ret":1}"#;
        assert_eq!(
            session.decode_api_response(&mut host, plain, None, true).unwrap(),
            plain
        );
    }

    #[test]
    fn response_protocol_header_updates_and_expires() {
        let mut host = DeterministicHost(21);
        let mut session = CryptoSession::new(&mut host).unwrap();
        let initial_header = session.protocol_header(&mut host).unwrap().to_owned();
        let response_header = format!(
            "1-duck-{}-opaque-token",
            super::unix_seconds(&mut host).unwrap() + 60
        );
        let plain = br#"{"ret":1}"#;
        let encrypted = encode_aes128_cbc(&mut host, &session.aes_key, plain).unwrap();

        assert_eq!(
            session
                .decode_api_response(&mut host, &encrypted, Some(&response_header), false)
                .unwrap(),
            plain
        );
        assert_eq!(
            session.protocol_header(&mut host).unwrap(),
            response_header.strip_prefix("1-").unwrap()
        );

        session
            .set_protocol_key(&mut host, "1-duck-1-expired-token")
            .unwrap();
        assert_eq!(session.protocol_header(&mut host).unwrap(), initial_header);
    }

    #[test]
    fn invalid_frames_are_rejected_and_cbc_tampering_is_not_mistaken_for_authentication() {
        let key = [0x7a; 16];
        assert_eq!(
            decode_aes128_cbc(&key, b"too short", false),
            Err(ErrorCode::InvalidArgument)
        );
        let mut host = DeterministicHost(9);
        let encrypted = encode_aes128_cbc(&mut host, &key, b"payload").unwrap();
        let clear = decode_aes128_cbc(&key, &encrypted, false).unwrap();
        assert_eq!(clear, b"payload");

        // Native AES-CBC/NoPadding has no authentication tag. A modified ciphertext
        // can decrypt to modified bytes; the protocol relies on its outer response
        // framing and upstream transport, not PKCS#7 padding failure as a MAC.
        let mut modified = encrypted;
        modified[16] ^= 0x80;
        let modified_clear = decode_aes128_cbc(&key, &modified, false).unwrap();
        assert_ne!(modified_clear, b"payload");
    }
}
