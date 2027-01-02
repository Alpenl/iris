//! Bounded, zero-network parser entry points exercised by the deterministic
//! `fuzz/corpus/{chunked,hls,http_head,range}` replay and bounded PRNG mutation
//! tests in this module.

use std::io::{Cursor, Read};

use crate::net::hls::{
    AttributeOptions, HlsLine, HlsLineOptions, has_hls_magic, parse_attribute_map,
    parse_attributes, parse_byterange, parse_extinf, parse_hex_iv_128, parse_lines,
    parse_resolution, parse_version,
};
use crate::net::range::{ByteRangeSpec, HttpRange};

fn exercise_hls_value(value: &str) {
    for opts in [
        AttributeOptions::CORE_REWRITE,
        AttributeOptions::STRICT_REMOTE,
    ] {
        if let Ok(attrs) = parse_attributes(value, opts) {
            for attr in attrs {
                let _ = parse_byterange(attr.value);
                let _ = parse_hex_iv_128(attr.value, attr.quoted);
                let _ = parse_resolution(attr.value);
                let _ = crate::net::http_client::validate_stream_url(attr.value);
            }
        }
        let _ = parse_attribute_map(value, opts);
    }
    let _ = parse_extinf(value, Some(256));
    let _ = parse_byterange(value);
    let _ = parse_hex_iv_128(value, false);
    let _ = parse_hex_iv_128(value, true);
    let _ = parse_resolution(value);
    let _ = parse_version(value);
}

fn exercise_hls_document(text: &str, opts: HlsLineOptions) {
    if let Ok(lines) = parse_lines(text, opts) {
        let _ = lines.any_line_starts_with("#EXT-X-MAP:");
        for line in lines.flatten() {
            match line {
                HlsLine::Tag {
                    value: Some(val), ..
                } => exercise_hls_value(val),
                HlsLine::Uri(uri) => {
                    let _ = crate::net::http_client::validate_stream_url(uri);
                }
                HlsLine::Empty | HlsLine::Tag { value: None, .. } | HlsLine::Comment(_) => {}
            }
        }
    }
}

pub fn exercise(input: &[u8]) {
    let _ = has_hls_magic(input);
    let _ = crate::net::http_client::parse_response_head(input);
    let mut decoded = Vec::new();
    let _ = crate::net::http_client::ChunkedReader::new(Cursor::new(input))
        .take(64 * 1024)
        .read_to_end(&mut decoded);
    let _ = crate::net::loopback_http::parse_http_request(input, "127.0.0.1:18080");
    if let Ok(text) = std::str::from_utf8(input) {
        let trimmed = text.trim();
        let _ = ByteRangeSpec::parse(trimmed);
        for size in [None, Some(0), Some(1024), Some(u64::MAX)] {
            if let Ok(range) = HttpRange::parse(Some(trimmed), size) {
                if let Some(len) = range.len {
                    assert!(len > 0);
                    assert!(range.offset.checked_add(len - 1).is_some());
                    if let Some(size) = size {
                        assert!(range.offset + len - 1 < size);
                    }
                }
                let _ = range.content_range();
            }
        }
        exercise_hls_document(text, HlsLineOptions::CORE_REWRITE);
        exercise_hls_document(text, HlsLineOptions::strict_remote(4 << 20));
        exercise_hls_value(trimmed);
        let _ = crate::net::http_client::validate_stream_url(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    const DEFAULT_SEED: u64 = 0x4952_4953_5632;
    const DEFAULT_ITERATIONS: usize = 2_000;
    const MAX_ITERATIONS: usize = 20_000_000;
    const MAX_MUTATED_BYTES: usize = 16 * 1024;
    const CORPUS_GROUPS: [&str; 4] = ["chunked", "hls", "http_head", "range"];

    fn corpus_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus")
    }

    fn load_corpus() -> Vec<(String, Vec<u8>)> {
        let root = corpus_root();
        let mut seeds = Vec::new();
        for group in CORPUS_GROUPS {
            let dir = root.join(group);
            let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
                .unwrap_or_else(|err| panic!("missing corpus dir {}: {err}", dir.display()))
                .filter_map(|entry| {
                    let path = entry.ok()?.path();
                    let name = path.file_name()?.to_str()?;
                    (path.is_file() && !name.starts_with('.')).then_some(path)
                })
                .collect();
            entries.sort();
            assert!(
                !entries.is_empty(),
                "corpus dir {} must not be empty",
                dir.display()
            );
            for path in entries {
                let rel = format!(
                    "{group}/{}",
                    path.file_name().and_then(|n| n.to_str()).unwrap()
                );
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|err| panic!("failed reading corpus seed {rel}: {err}"));
                seeds.push((rel, bytes));
            }
        }
        assert!(
            seeds.len() >= 30,
            "expected at least 30 fuzz corpus seeds, found {}",
            seeds.len()
        );
        seeds
    }

    fn read_seed<'a>(seeds: &'a [(String, Vec<u8>)], name: &str) -> &'a [u8] {
        &seeds
            .iter()
            .find(|(rel, _)| rel == name)
            .unwrap_or_else(|| panic!("missing corpus seed {name}"))
            .1
    }

    #[test]
    fn replay_all_fuzz_corpus_seeds_through_exercise_and_verify_branches() {
        let seeds = load_corpus();
        for (_, bytes) in &seeds {
            exercise(bytes);
        }

        // Chunked: valid stream decodes cleanly; malformed hex/overflow seeds fail closed.
        let mut out = Vec::new();
        crate::net::http_client::ChunkedReader::new(Cursor::new(read_seed(
            &seeds,
            "chunked/valid_extensions_and_trailers.chunked",
        )))
        .read_to_end(&mut out)
        .expect("valid chunked seed must decode");
        assert_eq!(out, b"Wikipedia");
        for bad in [
            "chunked/malformed_bad_hex_lf_only.chunked",
            "chunked/malformed_u64_overflow.chunked",
            "chunked/truncated_body.chunked",
        ] {
            let mut sink = Vec::new();
            assert!(
                crate::net::http_client::ChunkedReader::new(Cursor::new(read_seed(&seeds, bad)))
                    .read_to_end(&mut sink)
                    .is_err(),
                "{bad} must fail chunked decoding"
            );
        }

        // HTTP head & loopback: valid succeeds; duplicate Content-Length and cross-origin smuggle fail.
        assert!(
            crate::net::http_client::parse_response_head(read_seed(
                &seeds,
                "http_head/valid_100_continue_206.http"
            ))
            .is_ok()
        );
        assert!(
            crate::net::http_client::parse_response_head(read_seed(
                &seeds,
                "http_head/malformed_duplicate_content_length.http"
            ))
            .is_err()
        );
        assert!(
            crate::net::loopback_http::parse_http_request(
                read_seed(&seeds, "http_head/valid_loopback_get_range.http"),
                "127.0.0.1:18080",
            )
            .is_ok()
        );
        assert!(
            crate::net::loopback_http::parse_http_request(
                read_seed(
                    &seeds,
                    "http_head/malformed_loopback_cross_origin_smuggle.http"
                ),
                "127.0.0.1:18080",
            )
            .is_err()
        );

        // Range: u64::MAX-1 single-byte boundary holds invariants; multi/reversed ranges reject.
        let boundary = std::str::from_utf8(read_seed(&seeds, "range/boundary_max_single_byte.txt"))
            .unwrap()
            .trim();
        let parsed = HttpRange::parse(Some(boundary), Some(u64::MAX)).unwrap();
        assert_eq!(parsed.offset, u64::MAX - 1);
        assert_eq!(parsed.len, Some(1));
        for bad in [
            "range/malformed_multi_range.txt",
            "range/malformed_reversed.txt",
        ] {
            let spec = std::str::from_utf8(read_seed(&seeds, bad)).unwrap().trim();
            assert!(HttpRange::parse(Some(spec), Some(1024)).is_err(), "{bad}");
        }

        // HLS: multi-line M3U8 feeds tag values & URIs into inner attribute/scalar/URL parsers.
        let fmp4 = std::str::from_utf8(read_seed(&seeds, "hls/valid_fmp4_aes128.m3u8")).unwrap();
        let mut saw_map = false;
        let mut saw_iv = false;
        let mut saw_extinf = false;
        for line in parse_lines(fmp4, HlsLineOptions::strict_remote(4 << 20)).unwrap() {
            if let HlsLine::Tag {
                name,
                value: Some(val),
                ..
            } = line.unwrap()
            {
                if name == "#EXT-X-MAP" {
                    let attrs = parse_attribute_map(val, AttributeOptions::STRICT_REMOTE).unwrap();
                    let (br, _) = attrs.get("BYTERANGE").unwrap();
                    assert_eq!(parse_byterange(br).unwrap(), (512, Some(0)));
                    saw_map = true;
                } else if name == "#EXT-X-KEY" {
                    let attrs = parse_attribute_map(val, AttributeOptions::STRICT_REMOTE).unwrap();
                    let (iv, quoted) = attrs.get("IV").unwrap();
                    assert!(parse_hex_iv_128(iv, *quoted).is_ok());
                    saw_iv = true;
                } else if name == "#EXTINF" {
                    assert_eq!(parse_extinf(val, Some(256)).unwrap().0, 3500);
                    saw_extinf = true;
                }
            }
        }
        assert!(saw_map && saw_iv && saw_extinf);

        // HLS SSRF & variable-indirection corpus seeds hit rejection branches.
        let file_uri =
            std::str::from_utf8(read_seed(&seeds, "hls/diff_file_scheme_uri.m3u8")).unwrap();
        let mut saw_rejected_file_uri = false;
        for line in parse_lines(file_uri, HlsLineOptions::CORE_REWRITE).unwrap() {
            if let HlsLine::Uri(uri) = line.unwrap() {
                assert!(crate::net::http_client::validate_stream_url(uri).is_err());
                saw_rejected_file_uri = true;
            }
        }
        assert!(saw_rejected_file_uri);

        let indirection =
            std::str::from_utf8(read_seed(&seeds, "hls/malformed_indirection_define.m3u8"))
                .unwrap();
        assert!(parse_lines(indirection, HlsLineOptions::CORE_REWRITE).is_err());
    }

    struct XorShift64(u64);

    impl XorShift64 {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    #[test]
    fn bounded_deterministic_mutation_over_fuzz_corpus() {
        let seeds = load_corpus();
        let seed = std::env::var("IRIS_FUZZ_SEED")
            .ok()
            .and_then(|v| {
                v.strip_prefix("0x")
                    .or_else(|| v.strip_prefix("0X"))
                    .map_or_else(|| v.parse::<u64>(), |hex| u64::from_str_radix(hex, 16))
                    .ok()
            })
            .filter(|&v| v != 0)
            .unwrap_or(DEFAULT_SEED);
        let iterations = std::env::var("IRIS_FUZZ_ITERATIONS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(DEFAULT_ITERATIONS)
            .clamp(1, MAX_ITERATIONS);

        let mut rng = XorShift64(seed);
        let mut buf = Vec::with_capacity(MAX_MUTATED_BYTES);
        for _ in 0..iterations {
            let (_, base) = &seeds[(rng.next() as usize) % seeds.len()];
            buf.clear();
            buf.extend_from_slice(&base[..base.len().min(MAX_MUTATED_BYTES)]);
            let ops = 1 + ((rng.next() as usize) % 4);
            for _ in 0..ops {
                match rng.next() % 5 {
                    0 if !buf.is_empty() => {
                        let idx = (rng.next() as usize) % buf.len();
                        buf[idx] ^= 1u8 << (rng.next() & 7);
                    }
                    1 if !buf.is_empty() => {
                        let idx = (rng.next() as usize) % buf.len();
                        buf[idx] = (rng.next() & 0xff) as u8;
                    }
                    2 if buf.len() < MAX_MUTATED_BYTES => {
                        let idx = (rng.next() as usize) % (buf.len() + 1);
                        let byte = match rng.next() % 6 {
                            0 => b'\r',
                            1 => b'\n',
                            2 => b'"',
                            3 => b',',
                            4 => b'=',
                            _ => (rng.next() & 0xff) as u8,
                        };
                        buf.insert(idx, byte);
                    }
                    3 if !buf.is_empty() => {
                        let new_len = (rng.next() as usize) % buf.len();
                        buf.truncate(new_len);
                    }
                    _ => {
                        let (_, other) = &seeds[(rng.next() as usize) % seeds.len()];
                        if !other.is_empty() && buf.len() < MAX_MUTATED_BYTES {
                            let take = other.len().min(MAX_MUTATED_BYTES - buf.len());
                            buf.extend_from_slice(&other[..take]);
                        }
                    }
                }
            }
            exercise(&buf);
        }
    }
}
