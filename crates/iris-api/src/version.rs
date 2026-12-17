//! Plugin interface SemVer parsing and host/plugin compatibility evaluation.
//! Zero external dependencies so `iris-api` remains `serde`-only.

use std::fmt;

/// Parsed strict `major.minor.patch` plugin API version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl ApiVersion {
    /// Parses a strict ASCII `major.minor.patch` version (`<= 32` bytes, no leading zeros
    /// on multi-digit segments, no `+`, `-`, whitespace, or pre-release/build suffixes).
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.len() > 32 || !raw.is_ascii() {
            return None;
        }
        let mut parts = raw.split('.');
        let major = parse_segment(parts.next()?)?;
        let minor = parse_segment(parts.next()?)?;
        let patch = parse_segment(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

fn parse_segment(seg: &str) -> Option<u64> {
    if seg.is_empty()
        || !seg.bytes().all(|b| b.is_ascii_digit())
        || (seg.len() > 1 && seg.starts_with('0'))
    {
        return None;
    }
    seg.parse::<u64>().ok()
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Result of checking a plugin's declared `api_version` against the host's [`crate::PLUGIN_API_VERSION`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiCompatibility {
    Compatible,
    MissingApiVersion,
    InvalidApiVersion {
        raw: String,
    },
    PluginTooOld {
        plugin: ApiVersion,
        host: ApiVersion,
    },
    HostTooOld {
        plugin: ApiVersion,
        host: ApiVersion,
    },
}

impl ApiCompatibility {
    pub fn is_compatible(&self) -> bool {
        matches!(self, Self::Compatible)
    }
}

/// The first stable contract was shipped with Iris 0.0.43. The 0.1 series
/// freezes that exact wire format. Later minor/major lines start at patch zero.
fn contract_floor(host: ApiVersion) -> ApiVersion {
    match (host.major, host.minor) {
        (0, 0) => host,

        (0, _) => ApiVersion { patch: 0, ..host },
        _ => ApiVersion {
            minor: 0,
            patch: 0,
            ..host
        },
    }
}

/// A manifest declares the first API it requires. No conversion of the wire
/// format is performed. Only published versions within the contract may run.
pub fn check_api_compatibility(plugin_api: Option<&str>, host_api: &str) -> ApiCompatibility {
    let Some(host) = ApiVersion::parse(host_api) else {
        return ApiCompatibility::InvalidApiVersion {
            raw: host_api.to_owned(),
        };
    };
    let Some(raw) = plugin_api else {
        return ApiCompatibility::MissingApiVersion;
    };
    let Some(plugin) = ApiVersion::parse(raw) else {
        return ApiCompatibility::InvalidApiVersion {
            raw: raw.to_owned(),
        };
    };

    if plugin <= host
        && (plugin >= contract_floor(host)
            || matches!(
                (plugin, host),
                (
                    ApiVersion {
                        major: 0,
                        minor: 0,
                        patch: 3
                    },
                    ApiVersion {
                        major: 0,
                        minor: 1,
                        ..
                    }
                )
            ))
    {
        ApiCompatibility::Compatible
    } else if host < plugin {
        ApiCompatibility::HostTooOld { plugin, host }
    } else {
        ApiCompatibility::PluginTooOld { plugin, host }
    }
}

#[cfg(test)]
mod tests {
    use super::{ApiCompatibility, ApiVersion, check_api_compatibility};

    #[test]
    fn parse_enforces_strict_ascii_triplet() {
        assert_eq!(
            ApiVersion::parse("0.0.1"),
            Some(ApiVersion {
                major: 0,
                minor: 0,
                patch: 1
            })
        );
        assert_eq!(
            ApiVersion::parse("10.20.30"),
            Some(ApiVersion {
                major: 10,
                minor: 20,
                patch: 30
            })
        );
        assert_eq!(ApiVersion::parse("0.0.1").unwrap().to_string(), "0.0.1");

        for bad in [
            "",
            "0.0",
            "0.0.1.2",
            "v0.0.1",
            " 0.0.1",
            "0.0.1 ",
            "+0.0.1",
            "01.0.0",
            "0.00.1",
            "0.0.1-alpha",
            "0.0.1+build",
            "123456789012345678901234567890123",
        ] {
            assert_eq!(ApiVersion::parse(bad), None, "expected None for {bad:?}");
        }
    }

    #[test]
    fn compatibility_respects_contract_boundaries() {
        assert!(!check_api_compatibility(Some("0.0.4"), "0.1.0").is_compatible());
        for host in ["0.0.3", "0.1.0", "0.1.8"] {
            assert!(check_api_compatibility(Some("0.0.3"), host).is_compatible());
            assert!(!check_api_compatibility(Some("0.0.2"), host).is_compatible());
        }
        assert!(!check_api_compatibility(Some("0.0.3"), "0.2.0").is_compatible());
        assert_eq!(
            check_api_compatibility(None, "0.0.1"),
            ApiCompatibility::MissingApiVersion
        );
        assert_eq!(
            check_api_compatibility(Some("bad"), "0.0.1"),
            ApiCompatibility::InvalidApiVersion { raw: "bad".into() }
        );

        // 0.0.x: exact match required.
        assert!(check_api_compatibility(Some("0.0.1"), "0.0.1").is_compatible());
        assert_eq!(
            check_api_compatibility(Some("0.0.1"), "0.0.2"),
            ApiCompatibility::PluginTooOld {
                plugin: ApiVersion::parse("0.0.1").unwrap(),
                host: ApiVersion::parse("0.0.2").unwrap(),
            }
        );
        assert_eq!(
            check_api_compatibility(Some("0.0.2"), "0.0.1"),
            ApiCompatibility::HostTooOld {
                plugin: ApiVersion::parse("0.0.2").unwrap(),
                host: ApiVersion::parse("0.0.1").unwrap(),
            }
        );

        // 0.y.z (y > 0): same minor, host >= plugin.
        assert!(check_api_compatibility(Some("0.1.0"), "0.1.2").is_compatible());
        assert!(matches!(
            check_api_compatibility(Some("0.1.2"), "0.1.0"),
            ApiCompatibility::HostTooOld { .. }
        ));
        assert!(matches!(
            check_api_compatibility(Some("0.1.0"), "0.2.0"),
            ApiCompatibility::PluginTooOld { .. }
        ));
        assert!(matches!(
            check_api_compatibility(Some("0.2.0"), "0.1.5"),
            ApiCompatibility::HostTooOld { .. }
        ));

        // x.y.z (x >= 1): same major, host >= plugin.
        assert!(check_api_compatibility(Some("1.0.0"), "1.3.0").is_compatible());
        assert!(matches!(
            check_api_compatibility(Some("1.3.0"), "1.2.0"),
            ApiCompatibility::HostTooOld { .. }
        ));
        assert!(matches!(
            check_api_compatibility(Some("1.0.0"), "2.0.0"),
            ApiCompatibility::PluginTooOld { .. }
        ));
        assert!(matches!(
            check_api_compatibility(Some("2.0.0"), "1.9.0"),
            ApiCompatibility::HostTooOld { .. }
        ));
    }
}
