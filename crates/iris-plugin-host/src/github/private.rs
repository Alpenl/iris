//! Read GitHub App-authorized personal and organization private releases. Only the asset ID
//! and digest from discovery can select bytes. No response URL is used as input.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use iris_base::bounded_json;
use iris_base::net::http_client::{
    NetworkScope, Request, open_stream, open_stream_once, read_bounded,
};
use iris_base::rt::CancelToken;
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;

use super::remote::{DOWNLOAD_TIMEOUT, normalize_sha256, read_verified_package};
use super::spec::{is_safe_irisplugin_filename, valid_github_segment, valid_release_tag};
use super::{DEFAULT_GITHUB_API_BASE, GithubPluginSpec, GithubPluginTarget};
use crate::package::PACKAGE_LIMIT;

const PAGE_SIZE: usize = 30;
const MAX_PAGES: usize = 4;
const MAX_PACKAGES: usize = 256;
const MAX_RESPONSE_BYTES: usize = 1 << 20;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivatePluginError {
    Unauthorized,
    Unavailable,
    Limit,
    Cancelled,
}

/// Session-local display data and immutable asset selection. Never holds a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivatePlugin {
    owner: String,
    repo: String,
    tag: String,
    filename: String,
    asset_id: u64,
    sha256: String,
    // Keep the loopback fixture local to the discovered asset across worker threads.
    #[cfg(test)]
    test_api_base: String,
}

impl PrivatePlugin {
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn tag(&self) -> &str {
        &self.tag
    }

    pub fn filename(&self) -> &str {
        &self.filename
    }

    pub(super) fn spec(&self) -> GithubPluginSpec {
        GithubPluginSpec {
            owner: self.owner.clone(),
            repo: self.repo.clone(),
            target: GithubPluginTarget::Tag(self.tag.clone()),
            asset_hint: Some(self.filename.clone()),
        }
    }

    pub(super) fn download(&self, token: &str, cancel: &CancelToken) -> Result<Vec<u8>, String> {
        let api = GithubApi::new(token, cancel);
        #[cfg(test)]
        let api = GithubApi {
            base: &self.test_api_base,
            ..api
        };
        api.download(self)
    }
}

#[derive(Deserialize)]
struct Repository {
    name: String,
    owner: Owner,
    private: bool,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    digest: Option<String>,
    size: u64,
    state: String,
}

/// Run off the UI thread. `login` comes from the signed-in GitHub profile.
pub fn list_private_plugins(
    token: &str,
    login: &str,
    cancel: &CancelToken,
) -> Result<Vec<PrivatePlugin>, PrivatePluginError> {
    GithubApi::new(token, cancel).list(login)
}

struct GithubApi<'a> {
    token: &'a str,
    cancel: &'a CancelToken,
    // Only tests inside this module can substitute loopback. In particular,
    // PluginUpdaterConfig and release documents cannot select the token origin.
    base: &'a str,
}

impl<'a> GithubApi<'a> {
    fn new(token: &'a str, cancel: &'a CancelToken) -> Self {
        Self {
            token,
            cancel,
            base: DEFAULT_GITHUB_API_BASE,
        }
    }

    fn headers(&self, accept: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("Authorization".into(), format!("Bearer {}", self.token)),
            ("Accept".into(), accept.into()),
            ("X-GitHub-Api-Version".into(), "2026-03-10".into()),
        ])
    }

    fn interrupted(&self) -> PrivatePluginError {
        if self.cancel.is_cancelled() {
            PrivatePluginError::Cancelled
        } else {
            PrivatePluginError::Unavailable
        }
    }

    fn metadata<T: DeserializeOwned>(
        &self,
        path: &str,
        deadline: Instant,
    ) -> Result<Option<T>, PrivatePluginError> {
        use PrivatePluginError::*;
        if self.cancel.is_cancelled() || Instant::now() >= deadline {
            return Err(self.interrupted());
        }
        let url = Url::parse(&format!("{}{path}", self.base)).map_err(|_| Unavailable)?;
        let scope = NetworkScope::new(url.clone());
        let mut stream = open_stream_once(
            Request {
                method: "GET",
                url,
                headers: &self.headers("application/vnd.github+json"),
                body: None,
                range: None,
            },
            &scope,
            self.cancel,
            deadline,
        )
        .map_err(|_| self.interrupted())?;
        match stream.status {
            200 => (),
            401 => return Err(Unauthorized),
            403 if stream
                .headers
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value == "0") =>
            {
                return Err(Limit);
            }
            404 => return Ok(None),
            429 => return Err(Limit),
            _ => return Err(Unavailable),
        }
        let bytes = read_bounded(
            &mut stream,
            MAX_RESPONSE_BYTES,
            false,
            self.cancel,
            deadline,
        )
        .map_err(|_| self.interrupted())?;
        bounded_json::decode(&bytes, MAX_RESPONSE_BYTES)
            .map(Some)
            .map_err(|_| Unavailable)
    }

    fn list(&self, login: &str) -> Result<Vec<PrivatePlugin>, PrivatePluginError> {
        use PrivatePluginError::*;
        if self.token.is_empty() || !valid_github_segment(login, 64) {
            return Err(Unauthorized);
        }
        let deadline = Instant::now() + DISCOVERY_TIMEOUT;
        let mut plugins = Vec::new();
        let mut seen = BTreeSet::new();
        // GitHub intersects the user's access with the App installation. Ask
        // for membership, not write access: Contents is intentionally read-only.
        // Exclude repositories accessible only through a collaborator invite.
        // An exactly full final page needs one empty-page probe. Never use a
        // Link header as the URL of an authenticated request.
        for page in 1..=MAX_PAGES + 1 {
            let path = format!(
                "/user/repos?visibility=private&affiliation=owner,organization_member&per_page={PAGE_SIZE}&page={page}"
            );
            let repos: Vec<Repository> = self.metadata(&path, deadline)?.ok_or(Unavailable)?;
            if repos.len() > PAGE_SIZE || (page > MAX_PAGES && !repos.is_empty()) {
                return Err(Limit);
            }
            let last_page = repos.len() < PAGE_SIZE;
            for repo in repos {
                let owner = match repo.owner.kind.as_str() {
                    "User" if repo.owner.login.eq_ignore_ascii_case(login) => login,
                    "Organization" if valid_github_segment(&repo.owner.login, 64) => {
                        repo.owner.login.as_str()
                    }
                    _ => continue,
                };
                if !repo.private
                    || !valid_github_segment(&repo.name, 100)
                    || !seen.insert((owner.to_ascii_lowercase(), repo.name.to_ascii_lowercase()))
                {
                    continue;
                }
                let path = format!("/repos/{owner}/{}/releases/latest", repo.name);
                let Some(release) = self.metadata::<Release>(&path, deadline)? else {
                    continue;
                };
                if release.draft || release.prerelease || !valid_release_tag(&release.tag_name) {
                    continue;
                }
                let mut digests = BTreeSet::new();
                for asset in release.assets {
                    if asset.state != "uploaded"
                        || asset.id == 0
                        || asset.size == 0
                        || asset.size > PACKAGE_LIMIT as u64
                        || !is_safe_irisplugin_filename(&asset.name)
                    {
                        continue;
                    }
                    let Some(sha256) = asset.digest.as_deref().and_then(normalize_sha256) else {
                        continue;
                    };
                    if !digests.insert(sha256.clone()) {
                        continue;
                    }
                    if plugins.len() >= MAX_PACKAGES {
                        return Err(Limit);
                    }
                    plugins.push(PrivatePlugin {
                        owner: owner.to_owned(),
                        repo: repo.name.clone(),
                        tag: release.tag_name.clone(),
                        filename: asset.name,
                        asset_id: asset.id,
                        sha256,
                        #[cfg(test)]
                        test_api_base: self.base.to_owned(),
                    });
                }
            }
            if self.cancel.is_cancelled() {
                return Err(Cancelled);
            }
            if last_page {
                return Ok(plugins);
            }
        }
        Err(Limit)
    }

    fn download(&self, plugin: &PrivatePlugin) -> Result<Vec<u8>, String> {
        let url = Url::parse(&format!(
            "{}/repos/{}/{}/releases/assets/{}",
            self.base, plugin.owner, plugin.repo, plugin.asset_id
        ))
        .map_err(|_| "Invalid GitHub asset")?;
        // The HTTP client drops all headers on origin changes. Only GitHub's
        // asset CDNs may receive a redirect, never another API path.
        let scope = NetworkScope::new(url.clone()).with_url_check({
            let initial = url.clone();
            move |next| {
                if next == &initial {
                    return Ok(());
                }
                super::parse_trusted_https_url(
                    next.as_str(),
                    &[
                        "objects.githubusercontent.com",
                        "release-assets.githubusercontent.com",
                    ],
                    false,
                )
                .map(|_| ())
                .map_err(|_| anyhow::anyhow!("Untrusted asset redirect"))
            }
        });
        let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
        let stream = open_stream(
            Request {
                method: "GET",
                url,
                headers: &self.headers("application/octet-stream"),
                body: None,
                range: None,
            },
            &scope,
            self.cancel,
            Some(deadline),
        )
        .map_err(|_| "Failed to fetch private GitHub release asset")?;
        read_verified_package(stream, &plugin.sha256, self.cancel, deadline)
    }
}

#[cfg(test)]
#[path = "tests/private.rs"]
mod tests;
