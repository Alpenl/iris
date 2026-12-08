use super::{NetworkGrant, Origin};
use crate::ledger::{Ledger, Reservation, Resource};
use crate::network::raw::{Cookies, Headers};
use iris_api::v2::ErrorCode;
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CookieScope {
    /// Host-only / exact-origin cookie (`ConfirmedOrigin` private-LAN jars ONLY use this).
    Exact(Origin),
    /// RFC 6265 `Domain=` cookie on the public `NetworkExecutor` jar: matches `domain` and `*.{domain}`.
    Domain(String),
}

impl CookieScope {
    fn cost(&self) -> usize {
        match self {
            Self::Exact(origin) => origin.host.len() + origin.scheme.len(),
            Self::Domain(domain) => domain.len(),
        }
    }

    fn matches(&self, origin: &Origin) -> bool {
        match self {
            Self::Exact(scope) => scope == origin,
            Self::Domain(domain) => {
                !is_ip_literal(&origin.host) && domain_matches(&origin.host, domain)
            }
        }
    }

    /// Sorting key so exact-origin cookies precede broader domain cookies of the same path length.
    fn specificity(&self) -> (u8, usize) {
        match self {
            Self::Exact(_) => (0, 0),
            Self::Domain(domain) => (1, usize::MAX - domain.len()),
        }
    }
}

enum CookiePolicy {
    /// Strictly exact-origin-only (`ConfirmedOrigin` private-LAN jars, stream jars).
    ExactOrigin,
    /// RFC 6265 subdomain cookies bounded to public hosts covered by `NetworkGrant`.
    PublicSubdomain(NetworkGrant),
}

#[derive(Clone)]
struct Cookie {
    value: String,
    expires: Option<SystemTime>,
    secure: bool,
}
type Jar = BTreeMap<(CookieScope, String, String), Cookie>;
pub(crate) struct CookieJar {
    policy: CookiePolicy,
    jar: Mutex<Jar>,
    _memory: Reservation,
}
impl CookieJar {
    pub(crate) fn new(owner: &str, ledger: &Ledger) -> Result<Self, ErrorCode> {
        Ok(Self {
            policy: CookiePolicy::ExactOrigin,
            jar: Mutex::new(BTreeMap::new()),
            _memory: ledger.reserve(owner, &[(Resource::HostBytes, 128 << 10)])?,
        })
    }

    pub(crate) fn new_public(grant: NetworkGrant, ledger: &Ledger) -> Result<Self, ErrorCode> {
        let memory = ledger.reserve(grant.owner(), &[(Resource::HostBytes, 128 << 10)])?;
        Ok(Self {
            policy: CookiePolicy::PublicSubdomain(grant),
            jar: Mutex::new(BTreeMap::new()),
            _memory: memory,
        })
    }
}
impl Cookies for CookieJar {
    fn header(&self, url: &Url) -> Option<String> {
        if let CookiePolicy::PublicSubdomain(grant) = &self.policy
            && !grant.allows_public_url(url)
        {
            return None;
        }
        let origin = Origin::of(url).ok()?.http_equivalent();
        let mut jar = self.jar.lock().unwrap_or_else(|e| e.into_inner());
        if jar.is_empty() {
            return None;
        }
        let now = SystemTime::now();
        jar.retain(|_, cookie| cookie.expires.is_none_or(|time| time > now));
        let mut matches: Vec<_> = jar
            .iter()
            .filter(|((scope, _, path), cookie)| {
                scope.matches(&origin)
                    && (!cookie.secure || matches!(url.scheme(), "https" | "wss"))
                    && path_matches(url.path(), path)
            })
            .collect();
        if matches.is_empty() {
            return None;
        }
        matches.sort_by_key(|((scope, name, path), _)| {
            (
                std::cmp::Reverse(path.len()),
                scope.specificity(),
                name.as_str(),
            )
        });
        let cap: usize = matches
            .iter()
            .map(|((_, name, _), cookie)| name.len() + cookie.value.len() + 3)
            .sum();
        let mut out = String::with_capacity(cap);
        for (idx, ((_, name, _), cookie)) in matches.into_iter().enumerate() {
            if idx > 0 {
                out.push_str("; ");
            }
            out.push_str(name);
            out.push('=');
            out.push_str(&cookie.value);
        }
        Some(out)
    }
    fn receive(&self, url: &Url, headers: &Headers) -> Result<(), ErrorCode> {
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        {
            return Ok(());
        }
        if let CookiePolicy::PublicSubdomain(grant) = &self.policy
            && !grant.allows_public_url(url)
        {
            return Ok(());
        }
        let origin = Origin::of(url)?.http_equivalent();
        let now = SystemTime::now();
        let mut jar = self.jar.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = jar.clone();
        next.retain(|_, cookie| cookie.expires.is_none_or(|time| time > now));
        let mut total_bytes: usize = next.iter().map(|(k, c)| cost(k, c)).sum();
        for (_, field) in headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        {
            if field.len() > 4096 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let Some((scope, name, path, cookie)) = parse(url, &origin, &self.policy, field, now)
            else {
                continue;
            };
            let key = (scope, name, path);
            // RFC 6265bis §5.6: non-secure origins must never overwrite, evict, or shadow
            // an existing `Secure` cookie with the same name over overlapping domain/path.
            if !matches!(url.scheme(), "https" | "wss")
                && (next.get(&key).is_some_and(|existing| existing.secure)
                    || next.iter().any(|((ex_scope, ex_name, ex_path), existing)| {
                        existing.secure
                            && ex_name == &key.1
                            && scopes_overlap_for_https(ex_scope, &key.0)
                            && paths_overlap(ex_path, &key.2)
                    }))
            {
                continue;
            }
            if cookie.expires.is_some_and(|time| time <= now) {
                if let Some(removed) = next.remove(&key) {
                    total_bytes -= cost(&key, &removed);
                }
            } else {
                let old = next.get(&key).map_or(0, |old| cost(&key, old));
                let added = cost(&key, &cookie);
                let updated = total_bytes - old + added;
                if (!next.contains_key(&key) && next.len() >= 128) || updated > 65536 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                total_bytes = updated;
                next.insert(key, cookie);
            }
        }
        *jar = next;
        Ok(())
    }
}

fn cost((scope, name, path): &(CookieScope, String, String), cookie: &Cookie) -> usize {
    scope.cost() + name.len() + path.len() + cookie.value.len()
}

fn is_ip_literal(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    request_path == cookie_path
        || request_path
            .strip_prefix(cookie_path)
            .is_some_and(|rest| cookie_path.ends_with('/') || rest.starts_with('/'))
}

fn paths_overlap(a: &str, b: &str) -> bool {
    path_matches(a, b) || path_matches(b, a)
}

fn scopes_overlap_for_https(existing: &CookieScope, incoming: &CookieScope) -> bool {
    match (existing, incoming) {
        (CookieScope::Domain(a), CookieScope::Domain(b)) => {
            domain_matches(a, b) || domain_matches(b, a)
        }
        (CookieScope::Exact(orig), CookieScope::Domain(dom)) => {
            orig.scheme == "https" && !is_ip_literal(&orig.host) && domain_matches(&orig.host, dom)
        }
        (CookieScope::Exact(a), CookieScope::Exact(b)) => a == b,
        (CookieScope::Domain(_), CookieScope::Exact(orig)) => orig.scheme == "https",
    }
}

fn is_valid_hostname_labels(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    let mut labels = 0usize;
    for label in domain.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
        labels += 1;
    }
    labels >= 2
}

/// Built-in conservative public suffix check rejecting single-label TLDs, local/reserved
/// namespaces, and common multi-label public/shared suffixes (RFC 6265 §5.3 step 5).
fn is_public_suffix(domain: &str) -> bool {
    if !domain.contains('.') {
        return true;
    }
    if domain == "localhost"
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
        || domain.ends_with(".internal")
        || domain.ends_with(".arpa")
        || domain.ends_with(".invalid")
        || domain.ends_with(".test")
        || domain.ends_with(".example")
    {
        return true;
    }
    if let Some(prefix) = domain.strip_suffix(".amazonaws.com")
        && let Some(region) = prefix
            .strip_prefix("s3.dualstack.")
            .or_else(|| prefix.strip_prefix("s3-website."))
            .or_else(|| prefix.strip_prefix("s3-website-"))
            .or_else(|| prefix.strip_prefix("s3."))
            .or_else(|| prefix.strip_prefix("s3-"))
        && !region.is_empty()
        && !region.contains('.')
    {
        return true;
    }
    matches!(
        domain,
        "co.uk"
            | "org.uk"
            | "ac.uk"
            | "gov.uk"
            | "me.uk"
            | "net.uk"
            | "ltd.uk"
            | "plc.uk"
            | "sch.uk"
            | "com.cn"
            | "net.cn"
            | "org.cn"
            | "gov.cn"
            | "edu.cn"
            | "ac.cn"
            | "mil.cn"
            | "com.hk"
            | "net.hk"
            | "org.hk"
            | "gov.hk"
            | "edu.hk"
            | "idv.hk"
            | "com.tw"
            | "net.tw"
            | "org.tw"
            | "gov.tw"
            | "edu.tw"
            | "idv.tw"
            | "co.jp"
            | "ne.jp"
            | "or.jp"
            | "ac.jp"
            | "go.jp"
            | "ed.jp"
            | "gr.jp"
            | "ad.jp"
            | "lg.jp"
            | "co.kr"
            | "or.kr"
            | "ne.kr"
            | "re.kr"
            | "pe.kr"
            | "go.kr"
            | "ac.kr"
            | "com.au"
            | "net.au"
            | "org.au"
            | "edu.au"
            | "gov.au"
            | "asn.au"
            | "id.au"
            | "co.nz"
            | "net.nz"
            | "org.nz"
            | "govt.nz"
            | "ac.nz"
            | "edu.nz"
            | "com.sg"
            | "net.sg"
            | "org.sg"
            | "gov.sg"
            | "edu.sg"
            | "com.my"
            | "net.my"
            | "org.my"
            | "gov.my"
            | "edu.my"
            | "com.br"
            | "net.br"
            | "org.br"
            | "gov.br"
            | "edu.br"
            | "com.mx"
            | "org.mx"
            | "gob.mx"
            | "edu.mx"
            | "com.ar"
            | "org.ar"
            | "gov.ar"
            | "edu.ar"
            | "co.in"
            | "net.in"
            | "org.in"
            | "gov.in"
            | "ac.in"
            | "edu.in"
            | "nic.in"
            | "co.za"
            | "org.za"
            | "gov.za"
            | "ac.za"
            | "net.za"
            | "co.il"
            | "org.il"
            | "ac.il"
            | "gov.il"
            | "co.id"
            | "or.id"
            | "ac.id"
            | "go.id"
            | "web.id"
            | "co.th"
            | "or.th"
            | "ac.th"
            | "go.th"
            | "in.th"
            | "com.vn"
            | "net.vn"
            | "org.vn"
            | "gov.vn"
            | "edu.vn"
            | "com.ph"
            | "net.ph"
            | "org.ph"
            | "gov.ph"
            | "edu.ph"
            | "com.tr"
            | "net.tr"
            | "org.tr"
            | "gov.tr"
            | "edu.tr"
            | "com.ua"
            | "net.ua"
            | "org.ua"
            | "gov.ua"
            | "edu.ua"
            | "com.ru"
            | "net.ru"
            | "org.ru"
            | "pp.ru"
            | "com.pl"
            | "net.pl"
            | "org.pl"
            | "gov.pl"
            | "edu.pl"
            | "com.es"
            | "nom.es"
            | "org.es"
            | "gob.es"
            | "edu.es"
            | "com.fr"
            | "asso.fr"
            | "gouv.fr"
            | "co.de"
            | "com.de"
            | "com.it"
            | "gov.it"
            | "edu.it"
            | "github.io"
            | "gitlab.io"
            | "pages.dev"
            | "workers.dev"
            | "vercel.app"
            | "netlify.app"
            | "herokuapp.com"
            | "appspot.com"
            | "cloudfront.net"
            | "amazonaws.com"
            | "s3.amazonaws.com"
            | "blob.core.windows.net"
            | "storage.googleapis.com"
            | "synology.me"
            | "myqnapcloud.com"
            | "quickconnect.to"
            | "azurewebsites.net"
            | "firebaseapp.com"
            | "web.app"
            | "fly.dev"
            | "onrender.com"
            | "railway.app"
            | "deno.dev"
    )
}

fn is_valid_public_cookie_domain(domain: &str) -> bool {
    !is_ip_literal(domain) && is_valid_hostname_labels(domain) && !is_public_suffix(domain)
}

fn resolve_scope(
    origin: &Origin,
    policy: &CookiePolicy,
    domain_attr: Option<&str>,
) -> Option<CookieScope> {
    let Some(raw_domain) = domain_attr else {
        return Some(CookieScope::Exact(origin.clone()));
    };
    let trimmed = raw_domain.trim();
    let stripped = trimmed.strip_prefix('.').unwrap_or(trimmed);
    if stripped.is_empty() || stripped.starts_with('.') || stripped.ends_with('.') {
        return None;
    }
    let domain = stripped.to_ascii_lowercase();
    match policy {
        CookiePolicy::ExactOrigin => {
            if domain == origin.host {
                Some(CookieScope::Exact(origin.clone()))
            } else {
                None
            }
        }
        CookiePolicy::PublicSubdomain(grant) => {
            if is_ip_literal(&origin.host) || !domain_matches(&origin.host, &domain) {
                return None;
            }
            if is_valid_public_cookie_domain(&domain) && grant.allows_public_cookie_domain(&domain)
            {
                Some(CookieScope::Domain(domain))
            } else if domain == origin.host {
                Some(CookieScope::Exact(origin.clone()))
            } else {
                None
            }
        }
    }
}

fn parse(
    url: &Url,
    origin: &Origin,
    policy: &CookiePolicy,
    field: &str,
    now: SystemTime,
) -> Option<(CookieScope, String, String, Cookie)> {
    let mut parts = field.split(';');
    let (name, value) = parts.next()?.trim().split_once('=')?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        || !value.bytes().all(|b| {
            b == 0x21
                || (0x23..=0x2b).contains(&b)
                || (0x2d..=0x3a).contains(&b)
                || (0x3c..=0x5b).contains(&b)
                || (0x5d..=0x7e).contains(&b)
        })
    {
        return None;
    }
    let mut cookie = Cookie {
        value: value.into(),
        expires: None,
        secure: false,
    };
    let mut path_override: Option<&str> = None;
    let mut max_age = None;
    let mut samesite_none = false;
    let mut domain_attr: Option<&str> = None;
    let mut saw_domain_attr = false;
    for attribute in parts {
        let trimmed = attribute.trim();
        let (key, value) = trimmed.split_once('=').unwrap_or((trimmed, ""));
        if key.eq_ignore_ascii_case("domain") {
            saw_domain_attr = true;
            domain_attr = Some(value.trim());
        } else if key.eq_ignore_ascii_case("path") {
            if value.starts_with('/') {
                path_override = Some(value);
            }
        } else if key.eq_ignore_ascii_case("secure") {
            cookie.secure = true;
        } else if key.eq_ignore_ascii_case("samesite") {
            if value.trim().eq_ignore_ascii_case("none") {
                samesite_none = true;
            }
        } else if key.eq_ignore_ascii_case("max-age") {
            max_age = value.parse::<i64>().ok();
        } else if key.eq_ignore_ascii_case("expires") {
            cookie.expires = httpdate::parse_http_date(value).ok();
        }
    }
    if samesite_none && !cookie.secure {
        return None;
    }
    if let Some(age) = max_age {
        cookie.expires = Some(if age <= 0 {
            UNIX_EPOCH
        } else {
            now.checked_add(Duration::from_secs(age as u64))?
        });
    }
    if cookie.secure && !matches!(url.scheme(), "https" | "wss") {
        return None;
    }
    let path_str = path_override.unwrap_or_else(|| {
        url.path()
            .rsplit_once('/')
            .map(|(p, _)| if p.is_empty() { "/" } else { p })
            .unwrap_or("/")
    });
    if name.starts_with("__Secure-") && !cookie.secure {
        return None;
    }
    if name.starts_with("__Host-") && (!cookie.secure || path_str != "/" || saw_domain_attr) {
        return None;
    }
    let scope = resolve_scope(origin, policy, domain_attr)?;
    Some((scope, name.into(), path_str.to_owned(), cookie))
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::v2::{Capability, HostRule, NetworkDeclaration};
    use std::collections::BTreeSet;

    fn grant_with(decl: NetworkDeclaration) -> (Ledger, NetworkGrant) {
        let ledger = Ledger::default();
        let grant = NetworkGrant::new(
            "0123456789abcdef0123456789abcdef".into(),
            BTreeSet::from([Capability::NetHttp]),
            decl,
            &ledger,
        )
        .unwrap();
        (ledger, grant)
    }

    fn set_cookie(val: &str) -> Headers {
        vec![("set-cookie".into(), val.into())]
    }

    #[test]
    fn public_jar_supports_rfc6265_subdomain_cookies_within_network_grant() {
        let (ledger, grant) = grant_with(NetworkDeclaration {
            net_public: false,
            net_hosts: vec![HostRule {
                host: "*.bilibili.com".into(),
                schemes: vec!["https".into()],
                ports: vec![443],
            }],
            ..Default::default()
        });
        let jar = CookieJar::new_public(grant, &ledger).unwrap();
        let passport = Url::parse("https://passport.bilibili.com/login").unwrap();
        let api = Url::parse("https://api.bilibili.com/x/web-interface/nav").unwrap();
        let other = Url::parse("https://evil.example.com/").unwrap();
        let private_lan = Url::parse("http://192.168.1.10/dav").unwrap();

        jar.receive(
            &passport,
            &set_cookie("SESSDATA=abc123; Domain=.bilibili.com; Path=/; Secure"),
        )
        .unwrap();
        // Host-only cookie (no Domain=) stays pinned to passport.bilibili.com.
        jar.receive(&passport, &set_cookie("HOSTONLY=xyz; Path=/; Secure"))
            .unwrap();

        assert_eq!(
            jar.header(&api).as_deref(),
            Some("SESSDATA=abc123"),
            "Domain=.bilibili.com must flow from passport to api subdomain"
        );
        let passport_hdr = jar.header(&passport).unwrap();
        assert!(passport_hdr.contains("HOSTONLY=xyz"));
        assert!(passport_hdr.contains("SESSDATA=abc123"));
        assert!(jar.header(&other).is_none());
        assert!(jar.header(&private_lan).is_none());
        // Secure cookie never sent over plaintext HTTP, even when HTTP is allowed by grant.
        let (ledger_dual, dual_grant) = grant_with(NetworkDeclaration {
            net_public: false,
            net_hosts: vec![HostRule {
                host: "*.bilibili.com".into(),
                schemes: vec!["http".into(), "https".into()],
                ports: vec![80, 443],
            }],
            ..Default::default()
        });
        let dual_jar = CookieJar::new_public(dual_grant, &ledger_dual).unwrap();
        dual_jar
            .receive(
                &passport,
                &set_cookie("SESSDATA=sec; Domain=.bilibili.com; Path=/; Secure"),
            )
            .unwrap();
        let http_api = Url::parse("http://api.bilibili.com/x").unwrap();
        assert_eq!(dual_jar.header(&api).as_deref(), Some("SESSDATA=sec"));
        assert!(dual_jar.header(&http_api).is_none());
    }

    #[test]
    fn public_jar_blocks_public_suffix_ungranted_widening_and_host_prefix_violations() {
        let (ledger, grant) = grant_with(NetworkDeclaration {
            net_public: true,
            ..Default::default()
        });
        let jar = CookieJar::new_public(grant, &ledger).unwrap();
        let origin = Url::parse("https://app.example.co.uk/").unwrap();
        let peer_uk = Url::parse("https://other.co.uk/").unwrap();
        let peer_sub = Url::parse("https://cdn.example.co.uk/").unwrap();

        // Public suffixes (`co.uk`, `com`, `github.io`) must be rejected.
        jar.receive(&origin, &set_cookie("bad1=1; Domain=co.uk; Path=/; Secure"))
            .unwrap();
        jar.receive(&origin, &set_cookie("bad2=1; Domain=uk; Path=/; Secure"))
            .unwrap();
        let gh = Url::parse("https://a.github.io/").unwrap();
        let gh_other = Url::parse("https://b.github.io/").unwrap();
        jar.receive(&gh, &set_cookie("bad3=1; Domain=github.io; Path=/; Secure"))
            .unwrap();
        assert!(jar.header(&peer_uk).is_none());
        assert!(jar.header(&gh_other).is_none());

        // Non-public-suffix domain (`example.co.uk`) succeeds and shares across subdomains.
        jar.receive(
            &origin,
            &set_cookie("ok=1; Domain=.example.co.uk; Path=/; Secure"),
        )
        .unwrap();
        assert_eq!(jar.header(&peer_sub).as_deref(), Some("ok=1"));

        // __Host- rejects any Domain= attribute; __Secure- requires Secure.
        jar.receive(
            &origin,
            &set_cookie("__Host-sid=1; Domain=app.example.co.uk; Path=/; Secure"),
        )
        .unwrap();
        jar.receive(&origin, &set_cookie("__Secure-bad=1; Path=/"))
            .unwrap();
        let hdr = jar.header(&origin).unwrap();
        assert!(!hdr.contains("__Host-sid"));
        assert!(!hdr.contains("__Secure-bad"));

        // Narrow net_hosts rule cannot widen cookie to parent domain.
        let (ledger2, narrow_grant) = grant_with(NetworkDeclaration {
            net_public: false,
            net_hosts: vec![HostRule {
                host: "api.example.com".into(),
                schemes: vec!["https".into()],
                ports: vec![443],
            }],
            ..Default::default()
        });
        let narrow_jar = CookieJar::new_public(narrow_grant, &ledger2).unwrap();
        let narrow_url = Url::parse("https://api.example.com/").unwrap();
        narrow_jar
            .receive(
                &narrow_url,
                &set_cookie("wide=1; Domain=.example.com; Path=/; Secure"),
            )
            .unwrap();
        assert!(narrow_jar.header(&narrow_url).is_none());
        // Exact-host Domain= falls back to exact-origin scope without leaking to subdomains.
        narrow_jar
            .receive(
                &narrow_url,
                &set_cookie("exact=1; Domain=api.example.com; Path=/; Secure"),
            )
            .unwrap();
        assert_eq!(narrow_jar.header(&narrow_url).as_deref(), Some("exact=1"));
        let sub_narrow = Url::parse("https://sub.api.example.com/").unwrap();
        assert!(narrow_jar.header(&sub_narrow).is_none());
    }

    #[test]
    fn exact_origin_jar_never_shares_cookies_across_subdomains() {
        let ledger = Ledger::default();
        let jar = CookieJar::new("exact-owner", &ledger).unwrap();
        let passport = Url::parse("https://passport.example.com/").unwrap();
        let api = Url::parse("https://api.example.com/").unwrap();

        jar.receive(
            &passport,
            &set_cookie("sid=1; Domain=.example.com; Path=/; Secure"),
        )
        .unwrap();
        assert!(jar.header(&passport).is_none());
        assert!(jar.header(&api).is_none());

        jar.receive(
            &passport,
            &set_cookie("exact=2; Domain=passport.example.com; Path=/; Secure"),
        )
        .unwrap();
        assert_eq!(jar.header(&passport).as_deref(), Some("exact=2"));
        assert!(jar.header(&api).is_none());
    }

    #[test]
    fn plaintext_http_cannot_overwrite_evict_or_shadow_https_secure_cookies() {
        let (ledger, grant) = grant_with(NetworkDeclaration {
            net_public: false,
            net_hosts: vec![HostRule {
                host: "*.bilibili.com".into(),
                schemes: vec!["http".into(), "https".into()],
                ports: vec![80, 443],
            }],
            ..Default::default()
        });
        let jar = CookieJar::new_public(grant, &ledger).unwrap();
        let https_passport = Url::parse("https://passport.bilibili.com/login").unwrap();
        let https_api = Url::parse("https://api.bilibili.com/x/nav").unwrap();
        let http_api = Url::parse("http://api.bilibili.com/x/nav").unwrap();
        let http_passport = Url::parse("http://passport.bilibili.com/").unwrap();

        jar.receive(
            &https_passport,
            &set_cookie("SESSDATA=legit; Domain=.bilibili.com; Path=/; Secure"),
        )
        .unwrap();
        jar.receive(
            &https_passport,
            &set_cookie("HOSTSEC=pinned; Path=/; Secure"),
        )
        .unwrap();

        // Plaintext overwrite attempt -> ignored.
        jar.receive(
            &http_api,
            &set_cookie("SESSDATA=attacker; Domain=.bilibili.com; Path=/"),
        )
        .unwrap();
        assert_eq!(jar.header(&https_api).as_deref(), Some("SESSDATA=legit"));

        // Plaintext Max-Age=0 eviction attempt -> ignored.
        jar.receive(
            &http_api,
            &set_cookie("SESSDATA=; Domain=.bilibili.com; Path=/; Max-Age=0"),
        )
        .unwrap();
        assert_eq!(jar.header(&https_api).as_deref(), Some("SESSDATA=legit"));

        // Plaintext more-specific path shadow attempt -> ignored.
        jar.receive(
            &http_api,
            &set_cookie("SESSDATA=shadow; Domain=.bilibili.com; Path=/x"),
        )
        .unwrap();
        assert_eq!(jar.header(&https_api).as_deref(), Some("SESSDATA=legit"));

        // Plaintext Domain= attempting to shadow HTTPS host-only Secure cookie -> ignored.
        jar.receive(
            &http_passport,
            &set_cookie("HOSTSEC=evil; Domain=.bilibili.com; Path=/"),
        )
        .unwrap();
        let passport_hdr = jar.header(&https_passport).unwrap();
        assert!(passport_hdr.contains("HOSTSEC=pinned"));
        assert!(!passport_hdr.contains("HOSTSEC=evil"));

        // Unrelated non-Secure cookie over HTTP still succeeds.
        jar.receive(
            &http_api,
            &set_cookie("PREF=dark; Domain=.bilibili.com; Path=/"),
        )
        .unwrap();
        assert_eq!(jar.header(&http_api).as_deref(), Some("PREF=dark"));

        // Legitimate HTTPS rotation still overwrites and evicts Secure cookie.
        jar.receive(
            &https_api,
            &set_cookie("SESSDATA=rotated; Domain=.bilibili.com; Path=/; Secure"),
        )
        .unwrap();
        let rotated_hdr = jar.header(&https_api).unwrap();
        assert!(rotated_hdr.contains("SESSDATA=rotated"));
        assert!(!rotated_hdr.contains("SESSDATA=legit"));
    }

    #[test]
    fn public_suffix_blocks_cloud_and_nas_shared_domains() {
        let (ledger, grant) = grant_with(NetworkDeclaration {
            net_public: true,
            ..Default::default()
        });
        let jar = CookieJar::new_public(grant, &ledger).unwrap();

        let shared_suffixes = [
            "s3.amazonaws.com",
            "s3.us-east-1.amazonaws.com",
            "s3.ap-northeast-1.amazonaws.com",
            "s3.dualstack.us-east-1.amazonaws.com",
            "s3-us-west-2.amazonaws.com",
            "s3-website-us-east-1.amazonaws.com",
            "s3-website.ap-northeast-1.amazonaws.com",
            "blob.core.windows.net",
            "storage.googleapis.com",
            "synology.me",
            "myqnapcloud.com",
            "quickconnect.to",
        ];
        for suffix in shared_suffixes {
            let tenant_a = Url::parse(&format!("https://tenant-a.{suffix}/")).unwrap();
            let tenant_b = Url::parse(&format!("https://tenant-b.{suffix}/")).unwrap();
            jar.receive(
                &tenant_a,
                &set_cookie(&format!("sid=leak; Domain=.{suffix}; Path=/; Secure")),
            )
            .unwrap();
            assert!(
                jar.header(&tenant_b).is_none(),
                "cookie leaked across tenants on shared suffix {suffix}"
            );
            assert!(
                jar.header(&tenant_a).is_none(),
                "Domain=.{suffix} must be rejected as a public suffix"
            );
            // Host-only cookie on tenant-a remains scoped solely to tenant-a.
            jar.receive(&tenant_a, &set_cookie("hostonly=ok; Path=/; Secure"))
                .unwrap();
            assert_eq!(jar.header(&tenant_a).as_deref(), Some("hostonly=ok"));
            assert!(jar.header(&tenant_b).is_none());
        }
    }
}
