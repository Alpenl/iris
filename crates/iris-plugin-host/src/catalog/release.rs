//! Parse the selected author's SHA256SUMS locally. No filename is opened.
use iris_base::semver::{SemVer, parse_semver};

pub(super) const SUMS_LIMIT: usize = 64 * 1024;

pub(super) fn version(raw: &str) -> Option<SemVer> {
    parse_semver(raw).filter(|v| v.to_string() == raw)
}

/// The community directory advertises an unpinned GitHub owner/repository.
/// Installation pins refer to an inspected version, never an embedded URL.
pub(super) fn repository(spec: &str) -> bool {
    let Some((owner, repo)) = spec.split_once('/') else {
        return false;
    };
    (1..=39).contains(&owner.len())
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !owner.contains("--")
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && (1..=100).contains(&repo.len())
        && !matches!(repo, "." | "..")
        && !repo.to_ascii_lowercase().ends_with(".git")
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

pub(super) struct Asset {
    pub version: SemVer,
    pub sha256: [u8; 32],
}

pub(super) fn sha256(raw: &str) -> Option<[u8; 32]> {
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut output = [0; 32];
    for (i, byte) in output.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&raw[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(output)
}

/// Require exactly one versioned release. Its customary unversioned alias,
/// when present, must identify the same bytes.
pub(super) fn asset(id: &str, sums: &[u8]) -> Option<Asset> {
    if sums.len() > SUMS_LIMIT {
        return None;
    }
    let mut selected = None;
    let mut alias = None;
    for line in std::str::from_utf8(sums)
        .ok()?
        .lines()
        .filter(|line| !line.is_empty())
    {
        let (raw, name) = line.split_once([' ', '\t'])?;
        let name = name.trim_start_matches([' ', '\t']);
        let name = name.strip_prefix('*').unwrap_or(name);
        let Some(stem) = name.strip_suffix(".irisplugin") else {
            continue;
        };
        if stem == id {
            if alias.replace(sha256(raw)?).is_some() {
                return None;
            }
        } else if let Some((candidate, number)) = stem.rsplit_once("-v")
            && candidate == id
            && number.as_bytes().first().is_some_and(u8::is_ascii_digit)
        {
            if selected.is_some() {
                return None;
            }
            selected = Some(Asset {
                version: version(number)?,
                sha256: sha256(raw)?,
            });
        }
    }
    selected.filter(|asset| alias.is_none_or(|sha| sha == asset.sha256))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_versioned_asset_and_optional_matching_alias() {
        let hash = "a1".repeat(32);
        let release = format!("{hash} *demo-v0.0.10.irisplugin\r\n");
        let alias = format!("{hash}  demo.irisplugin\n");
        let other =
            format!("{hash}  demo-viewer-v0.0.1.irisplugin\n{hash}  demo-viewer.irisplugin\n");
        let sums = format!("{release}{alias}{other}{hash}  notes.txt\n");
        let found = asset("demo", sums.as_bytes()).unwrap();
        assert_eq!(found.sha256, [0xa1; 32]);
        assert!(found.version > version("0.0.9").unwrap());
        for bad in [
            alias,
            format!("{release}{release}"),
            format!("{release}{}  demo.irisplugin", "42".repeat(32)),
            format!("{release}{hash}  demo-v0.0.11.irisplugin"),
            format!("{hash}  demo-v0.0.01.irisplugin"),
            format!("{hash}  ../demo-v0.0.1.irisplugin"),
            format!("{hash}  demo-v0.0.1-rc.irisplugin"),
            format!("{hash}  demo-v0.0.1.irisplugin.exe"),
            format!("{}  demo-v0.0.1.irisplugin", "zz".repeat(32)),
            format!("{release}{}", " ".repeat(65_536)),
        ] {
            assert!(asset("demo", bad.as_bytes()).is_none());
        }
    }

    #[test]
    fn repository_name_cannot_embed_a_pin_or_redirect() {
        assert!(repository("iris-plugins/iris-plugin-slate"));
        for bad in [
            "owner/repo.git",
            "owner/repo@v0.0.1",
            "owner/..",
            "a/b/c",
            "a/b?x",
            "a/b#x",
            "a-/b",
            "//host",
        ] {
            assert!(!repository(bad));
        }
    }
}
