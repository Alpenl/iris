//! Only the selected, exact byte representation can satisfy a read.
use std::collections::BTreeMap;

use iris_base::net::range::{HttpRange, parse_decimal_u64};
use iris_core::resource::ReadError;

pub(super) fn strong_tag(tag: &str) -> bool {
    tag.strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .is_some_and(|opaque| {
            opaque
                .bytes()
                .all(|b| b == b'!' || (b'#'..=b'~').contains(&b))
        })
}

pub(super) fn may_store(headers: &BTreeMap<String, String>) -> bool {
    // This reader has no variant cache. Never make a Vary response resumable.
    !headers.contains_key("vary")
        && !headers.get("cache-control").is_some_and(|value| {
            value.split(',').any(|directive| {
                directive
                    .split('=')
                    .next()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case("no-store"))
            })
        })
}

pub(super) fn verify(
    status: u16,
    headers: &BTreeMap<String, String>,
    requested: HttpRange,
    etag: &str,
) -> Result<(), ReadError> {
    match status {
        206 => {}
        401 | 403 | 300..=399 => return Err(ReadError::Denied),
        404 | 410 | 412 | 416 => return Err(ReadError::Changed),
        _ => return Err(ReadError::InvalidResponse),
    }
    if headers.get("etag").ok_or(ReadError::InvalidResponse)? != etag {
        return Err(ReadError::Changed);
    }
    let content_range = requested.content_range().ok_or(ReadError::InvalidRange)?;
    if headers.get("content-range") != Some(&content_range)
        || headers
            .get("content-encoding")
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        || headers
            .get("content-length")
            .is_some_and(|v| parse_decimal_u64(v).ok() != requested.len)
    {
        return Err(ReadError::InvalidResponse);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_length_full_bodies_and_wrong_offsets_never_resume() {
        let range = HttpRange::parse(Some("bytes=2-4"), Some(10)).unwrap();
        let headers = BTreeMap::from([
            ("etag".into(), "\"selected\"".into()),
            ("content-range".into(), "bytes 2-4/10".into()),
            ("content-length".into(), "3".into()),
        ]);
        let check = |status, headers: &BTreeMap<String, String>| {
            verify(status, headers, range, "\"selected\"")
        };
        assert_eq!(check(206, &headers), Ok(()));
        assert_eq!(check(200, &headers), Err(ReadError::InvalidResponse));
        assert_eq!(check(307, &headers), Err(ReadError::Denied));
        for status in [412, 416] {
            assert_eq!(check(status, &headers), Err(ReadError::Changed));
        }
        for (name, value) in [
            ("content-range", "bytes 1-3/10"),
            ("content-range", "bytes 2-4/11"),
            ("content-range", "bytes 2-3/10"),
            ("content-length", "4"),
            ("content-length", "+3"),
            ("content-encoding", "gzip"),
            ("etag", "\"replaced\""),
            ("etag", "W/\"selected\""),
        ] {
            let mut changed = headers.clone();
            changed.insert(name.into(), value.into());
            assert!(check(206, &changed).is_err());
        }
        let mut missing = headers;
        missing.remove("etag");
        assert_eq!(check(206, &missing), Err(ReadError::InvalidResponse));
    }

    #[test]
    fn only_one_strong_validator_and_reusable_responses_are_accepted() {
        assert!(strong_tag("\"v1\""));
        for bad in [
            "*",
            "v1",
            "W/\"v1\"",
            "\"one\", \"two\"",
            "\"line\r\nbreak\"",
        ] {
            assert!(!strong_tag(bad));
        }
        let mut headers = BTreeMap::new();
        assert!(may_store(&headers));
        headers.insert("cache-control".into(), "private, No-Store".into());
        assert!(!may_store(&headers));
        headers.clear();
        headers.insert("vary".into(), "Authorization".into());
        assert!(!may_store(&headers));
    }
}
