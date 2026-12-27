//! npm-style GitHub plugin specifier parser and persisted GitHub provenance record.

use iris_core::locale::UiLocale;
use iris_core::semver::parse_semver;
use serde::{Deserialize, Serialize};
use url::Url;

const fn default_true() -> bool {
    true
}

/// Target release selector parsed from an npm-style GitHub plugin specifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GithubPluginTarget {
    /// Follow the repository's latest stable GitHub Release (`auto_update = true`).
    Latest,
    /// Pin to a specific release tag (`#v0.0.2` / `@v0.0.2`, `auto_update = false`).
    Tag(String),
}

/// Validated npm-style GitHub plugin specifier (`owner/repo`, `github:owner/repo#tag`, URL, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubPluginSpec {
    pub owner: String,
    pub repo: String,
    pub target: GithubPluginTarget,
    pub asset_hint: Option<String>,
}

impl GithubPluginSpec {
    pub fn display_spec(&self) -> String {
        match &self.target {
            GithubPluginTarget::Latest => format!("github:{}/{}", self.owner, self.repo),
            GithubPluginTarget::Tag(tag) => format!("github:{}/{}#{tag}", self.owner, self.repo),
        }
    }

    /// Returns `true` when two specs address the same GitHub repository, release target,
    /// and optional release asset (ignoring ASCII case on `owner`/`repo`).
    pub fn matches_same_package(&self, other: &Self) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner)
            && self.repo.eq_ignore_ascii_case(&other.repo)
            && self.target == other.target
            && self.asset_hint == other.asset_hint
    }

    /// Parses an npm-style GitHub plugin specifier with user-facing errors localized for `locale`.
    pub fn parse_for(raw: &str, locale: UiLocale) -> Result<Self, String> {
        parse_github_plugin_spec_localized(raw, locale)
    }
}

/// Persisted GitHub origin and auto-update policy stored in `installed/<plugin_id>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubSourceRecord {
    pub owner: String,
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// In-flight comparison against the installed archive. Never authorize a
    /// second update from a stored record or after another install intervenes.
    #[serde(skip)]
    pub published_after_archive: Option<String>,
}

impl GithubSourceRecord {
    pub(crate) fn is_update_for(&self, prior: &Self, candidate: &str, current: &str) -> bool {
        is_strictly_newer_version(candidate, current)
            || self.published_after_archive.as_ref().is_some_and(|sha| {
                prior.archive_sha256.as_ref() == Some(sha)
                    && self.archive_sha256.as_ref() != Some(sha)
            })
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned_tag.is_some()
    }

    pub fn spec_label(&self) -> String {
        if let Some(pin) = &self.pinned_tag {
            format!("github:{}/{}#{pin}", self.owner, self.repo)
        } else {
            format!("github:{}/{}", self.owner, self.repo)
        }
    }

    pub fn repo_html_url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.repo)
    }

    pub(crate) fn validate(&self) -> bool {
        valid_github_segment(&self.owner, 64)
            && valid_github_segment(&self.repo, 100)
            && self.pinned_tag.as_deref().is_none_or(valid_release_tag)
            && self.release_tag.as_deref().is_none_or(valid_release_tag)
            && self
                .archive_sha256
                .as_deref()
                .is_none_or(crate::is_valid_sha256_hex)
    }
}

/// Parses npm-style GitHub plugin specifiers:
/// - `owner/repo` / `github:owner/repo`
/// - `owner/repo#v0.0.2` / `owner/repo@v0.0.2` / `github:owner/repo#v0.0.2`
/// - `https://github.com/owner/repo` (`.git`, `/releases`, `/releases/tag/v0.0.2`)
/// - Direct `.irisplugin` release asset URLs on `github.com`.
pub fn parse_github_plugin_spec(raw: &str) -> Result<GithubPluginSpec, String> {
    parse_github_plugin_spec_localized(raw, UiLocale::En)
}

fn parse_github_plugin_spec_localized(
    raw: &str,
    locale: UiLocale,
) -> Result<GithubPluginSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(locale
            .pick(
                "请输入 GitHub 插件地址（例如 iris-plugins/iris-plugin-youtube）",
                "Enter a GitHub plugin specifier (e.g. iris-plugins/iris-plugin-youtube)",
            )
            .into());
    }
    if trimmed.len() > 512 {
        return Err(locale
            .pick("GitHub 插件地址过长", "GitHub plugin specifier is too long")
            .into());
    }

    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return parse_full_github_url(trimmed, locale);
    }

    let body = trimmed
        .strip_prefix("github:")
        .or_else(|| trimmed.strip_prefix("gh:"))
        .unwrap_or(trimmed)
        .trim();

    if body.contains("://") {
        return Err(locale
            .pick(
                "仅支持 GitHub 仓库简写（owner/repo）或 https://github.com/... 链接",
                "Only GitHub shorthand (owner/repo) or https://github.com/... URLs are supported",
            )
            .into());
    }

    let (repo_part, raw_ref) = if let Some((lhs, rhs)) = body.split_once('#') {
        (lhs, Some(rhs))
    } else if let Some((lhs, rhs)) = body.split_once('@') {
        (lhs, Some(rhs))
    } else {
        (body, None)
    };

    let mut segments = repo_part.trim_matches('/').split('/');
    let Some(owner_raw) = segments.next() else {
        return Err(locale
            .pick(
                "格式应为 owner/repo（例如 iris-plugins/iris-plugin-youtube）",
                "Expected owner/repo format (e.g. iris-plugins/iris-plugin-youtube)",
            )
            .into());
    };
    let Some(repo_raw) = segments.next() else {
        return Err(locale
            .pick(
                "缺少仓库名，格式应为 owner/repo（例如 iris-plugins/iris-plugin-youtube）",
                "Missing repository name; expected owner/repo (e.g. iris-plugins/iris-plugin-youtube)",
            )
            .into());
    };
    if segments.next().is_some() {
        return Err(locale
            .pick(
                "仓库简写仅包含 owner/repo 两段（如需子路径请粘贴完整 GitHub 链接）",
                "Shorthand must only contain owner/repo (paste the full GitHub URL for subpaths)",
            )
            .into());
    }

    let owner = sanitize_owner(owner_raw, locale)?;
    let repo = sanitize_repo(repo_raw, locale)?;
    let target = parse_target_ref(raw_ref, locale)?;

    Ok(GithubPluginSpec {
        owner,
        repo,
        target,
        asset_hint: None,
    })
}

fn parse_full_github_url(raw: &str, locale: UiLocale) -> Result<GithubPluginSpec, String> {
    let parsed = Url::parse(raw).map_err(|_| {
        locale
            .pick("无效的 GitHub URL", "Invalid GitHub URL")
            .to_owned()
    })?;
    if parsed.scheme() != "https" {
        return Err(locale
            .pick(
                "GitHub 插件链接必须使用 HTTPS",
                "GitHub plugin URL must use HTTPS",
            )
            .into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(locale
            .pick(
                "GitHub 插件链接不允许包含凭据信息",
                "GitHub plugin URL must not contain credentials",
            )
            .into());
    }
    let host = parsed.host_str().unwrap_or("");
    if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com") {
        return Err(match locale {
            UiLocale::ZhHans => format!("仅支持 github.com 仓库链接（当前域名：{host}）"),
            UiLocale::En => format!("Only github.com repository URLs are supported (got: {host})"),
        });
    }

    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 2 {
        return Err(locale
            .pick(
                "GitHub 链接缺少 owner/repo 路径",
                "GitHub URL is missing the owner/repo path",
            )
            .into());
    }

    let owner = sanitize_owner(segs[0], locale)?;
    let repo = sanitize_repo(segs[1], locale)?;
    let mut target = parse_target_ref(parsed.fragment(), locale)?;
    let mut asset_hint = None;

    let tail = &segs[2..];
    match tail {
        [] | ["releases"] | ["releases", "latest"] => {}
        ["releases", "tag", tag] => {
            target = parse_target_ref(Some(tag), locale)?;
        }
        ["releases", "latest", "download", filename] => {
            asset_hint = Some(validate_asset_hint(filename, locale)?);
        }
        ["releases", "download", tag, filename] => {
            target = parse_target_ref(Some(tag), locale)?;
            asset_hint = Some(validate_asset_hint(filename, locale)?);
        }
        ["tree", tag] => {
            target = parse_target_ref(Some(tag), locale)?;
        }
        _ => {
            return Err(locale
                .pick(
                    "不支持的 GitHub 子路径，请使用仓库主页或 Releases 链接",
                    "Unsupported GitHub subpath; use a repository or Releases URL",
                )
                .into());
        }
    }

    Ok(GithubPluginSpec {
        owner,
        repo,
        target,
        asset_hint,
    })
}

fn parse_target_ref(raw_ref: Option<&str>, locale: UiLocale) -> Result<GithubPluginTarget, String> {
    let Some(r) = raw_ref.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(GithubPluginTarget::Latest);
    };
    if r.eq_ignore_ascii_case("latest") {
        return Ok(GithubPluginTarget::Latest);
    }
    if !valid_release_tag(r) {
        return Err(match locale {
            UiLocale::ZhHans => format!("无效的版本标签：{r}"),
            UiLocale::En => format!("Invalid release tag: {r}"),
        });
    }
    Ok(GithubPluginTarget::Tag(r.to_owned()))
}

fn sanitize_owner(raw: &str, locale: UiLocale) -> Result<String, String> {
    if !valid_github_segment(raw, 64) {
        return Err(match locale {
            UiLocale::ZhHans => format!("无效的 GitHub 用户名或组织名：{raw}"),
            UiLocale::En => format!("Invalid GitHub owner or organization: {raw}"),
        });
    }
    Ok(raw.to_owned())
}

fn sanitize_repo(raw: &str, locale: UiLocale) -> Result<String, String> {
    let stripped = raw.strip_suffix(".git").unwrap_or(raw);
    if !valid_github_segment(stripped, 100) {
        return Err(match locale {
            UiLocale::ZhHans => format!("无效的 GitHub 仓库名：{raw}"),
            UiLocale::En => format!("Invalid GitHub repository name: {raw}"),
        });
    }
    Ok(stripped.to_owned())
}

fn validate_asset_hint(filename: &str, locale: UiLocale) -> Result<String, String> {
    if !is_safe_irisplugin_filename(filename) {
        return Err(match locale {
            UiLocale::ZhHans => format!("仅支持 .irisplugin 插件包资产（当前：{filename}）"),
            UiLocale::En => {
                format!("Only .irisplugin package assets are supported (got: {filename})")
            }
        });
    }
    Ok(filename.to_owned())
}

pub(crate) fn valid_github_segment(seg: &str, max_len: usize) -> bool {
    !seg.is_empty()
        && seg.len() <= max_len
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn valid_release_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 80
        && tag != "."
        && tag != ".."
        && !tag.contains("..")
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

pub(crate) fn is_safe_irisplugin_filename(name: &str) -> bool {
    name.len() > ".irisplugin".len()
        && name.len() <= 160
        && name.ends_with(".irisplugin")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

/// Extracts `(plugin_id_prefix, semver_string)` from `<plugin_id>-v<X.Y.Z>.irisplugin` if present.
pub(crate) fn infer_version_from_asset_name(asset_name: &str) -> Option<(String, String)> {
    let lower = asset_name.to_ascii_lowercase();
    let stem_lower = lower.strip_suffix(".irisplugin")?;
    let (prefix_lower, ver_part) = stem_lower.rsplit_once("-v")?;
    if prefix_lower.is_empty() || !ver_part.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        return None;
    }
    let semver = parse_semver(ver_part)?;
    Some((
        asset_name[..prefix_lower.len()].to_owned(),
        format!("{}.{}.{}", semver.major, semver.minor, semver.patch),
    ))
}

/// Compares two version strings (`X.Y.Z` / `vX.Y.Z`), returning `true` only when `candidate > current`.
pub(crate) fn is_strictly_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(cand), Some(cur)) => cand > cur,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;

    use super::GithubPluginSpec;

    #[test]
    fn parse_for_localizes_validation_errors() {
        let has_cjk = |s: &str| s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
        for bad in [
            "",
            "http://github.com/a/b",
            "https://example.com/a/b",
            "onlyone",
        ] {
            let en = GithubPluginSpec::parse_for(bad, UiLocale::En).unwrap_err();
            let zh = GithubPluginSpec::parse_for(bad, UiLocale::ZhHans).unwrap_err();
            assert!(
                !en.is_empty() && !has_cjk(&en),
                "CJK leaked into English error: {en}"
            );
            assert!(
                has_cjk(&zh),
                "expected Chinese error for `{bad}`, got: {zh}"
            );
        }
    }
}
