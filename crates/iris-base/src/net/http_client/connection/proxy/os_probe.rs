//! Best-effort OS desktop proxy configuration discovery (macOS `scutil`, Windows
//! `Internet Settings` registry, Linux KDE `kioslaverc`) cached with a 15s TTL.

use super::{OsProxySnapshot, parse_proxy_endpoint};

pub(super) fn probe_os_system_proxy() -> OsProxySnapshot {
    #[cfg(target_os = "macos")]
    {
        if let Some(snap) = probe_macos_scutil() {
            return snap;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(snap) = probe_windows_registry() {
            return snap;
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(snap) = probe_linux_kioslaverc() {
            return snap;
        }
    }
    OsProxySnapshot::default()
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn format_host_port_proxy(scheme: &str, host: &str, port: &str) -> String {
    let h = host.trim();
    let p = port.trim();
    if h.contains(':') && !h.starts_with('[') {
        format!("{scheme}://[{h}]:{p}")
    } else {
        format!("{scheme}://{h}:{p}")
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_macos_scutil_output(text: &str) -> OsProxySnapshot {
    let mut kv = std::collections::BTreeMap::new();
    let mut exceptions = Vec::new();
    let mut in_exceptions = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with("ExceptionsList :") {
            in_exceptions = true;
            continue;
        }
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
            } else if let Some((_, val)) = line.split_once(':') {
                exceptions.push(val.trim());
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            kv.insert(k.trim(), v.trim());
        }
    }
    let build = |en_key: &str, host_key: &str, port_key: &str, scheme: &str| {
        if kv.get(en_key).copied() != Some("1") {
            return None;
        }
        let h = *kv.get(host_key)?;
        let p = *kv.get(port_key)?;
        parse_proxy_endpoint(&format_host_port_proxy(scheme, h, p))
    };
    OsProxySnapshot {
        https: build("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http"),
        http: build("HTTPEnable", "HTTPProxy", "HTTPPort", "http"),
        socks: build("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5"),
        no_proxy: exceptions.join(","),
    }
}

#[cfg(target_os = "macos")]
fn probe_macos_scutil() -> Option<OsProxySnapshot> {
    let out = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(parse_macos_scutil_output(&text))
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn resolve_windows_reg_exe(
    system_root: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    let root = system_root.filter(|raw| !raw.is_empty())?;
    let root_path = std::path::Path::new(root);
    if !root_path.is_absolute() {
        return None;
    }
    let candidate = root_path.join("System32").join("reg.exe");
    candidate.is_file().then_some(candidate)
}

#[cfg(target_os = "windows")]
fn probe_windows_registry() -> Option<OsProxySnapshot> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let reg_exe = resolve_windows_reg_exe(std::env::var_os("SystemRoot").as_deref())?;
    let out = std::process::Command::new(reg_exe)
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut enabled = false;
    let mut server = String::new();
    let mut bypass = String::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            match parts[0] {
                "ProxyEnable" => enabled = parts[2] == "0x1" || parts[2] == "1",
                "ProxyServer" => server = parts[2..].join(" "),
                "ProxyOverride" => bypass = parts[2..].join(" "),
                _ => {}
            }
        }
    }
    if !enabled || server.is_empty() {
        return None;
    }
    let mut snap = OsProxySnapshot {
        no_proxy: bypass,
        ..OsProxySnapshot::default()
    };
    if server.contains('=') {
        for item in server.split(';') {
            if let Some((k, v)) = item.split_once('=') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "https" => snap.https = parse_proxy_endpoint(v),
                    "http" => snap.http = parse_proxy_endpoint(v),
                    "socks" | "socks5" => {
                        let raw = if v.contains("://") {
                            v.to_owned()
                        } else {
                            format!("socks5://{v}")
                        };
                        snap.socks = parse_proxy_endpoint(&raw);
                    }
                    _ => {}
                }
            }
        }
    } else if let Some(ep) = parse_proxy_endpoint(&server) {
        snap.https = Some(ep.clone());
        snap.http = Some(ep);
    }
    Some(snap)
}

#[cfg(target_os = "linux")]
fn probe_linux_kioslaverc() -> Option<OsProxySnapshot> {
    // KDE's proxy file is user-controlled configuration. Keep malformed or
    // unexpectedly large files from turning proxy discovery into an unbounded
    // allocation, while preserving the best-effort probe semantics.
    const MAX_KIOSLAVERC_BYTES: usize = 1024 * 1024;
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
        })?;
    let text = crate::fs_util::read_regular_utf8_bounded(
        &config_dir.join("kioslaverc"),
        MAX_KIOSLAVERC_BYTES,
    )
    .ok()??;
    let mut in_section = false;
    let mut proxy_type = 0u8;
    let mut https = None;
    let mut http = None;
    let mut socks = None;
    let mut no_proxy = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[Proxy Settings]");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let val = v.trim();
        match k.trim() {
            "ProxyType" => proxy_type = val.parse().unwrap_or(0),
            "httpsProxy" => https = parse_kde_proxy_entry(val, "http"),
            "httpProxy" => http = parse_kde_proxy_entry(val, "http"),
            "socksProxy" => socks = parse_kde_proxy_entry(val, "socks5"),
            "NoProxyFor" => no_proxy = val.to_owned(),
            _ => {}
        }
    }
    if proxy_type != 1 {
        return None;
    }
    Some(OsProxySnapshot {
        https,
        http,
        socks,
        no_proxy,
    })
}

#[cfg(target_os = "linux")]
fn parse_kde_proxy_entry(raw: &str, default_scheme: &str) -> Option<super::ProxyEndpoint> {
    let trimmed = raw.trim();
    if let Some((h, p)) = trimmed.split_once(' ') {
        if h.contains("://") {
            return parse_proxy_endpoint(&format!("{}:{}", h.trim(), p.trim()));
        }
        return parse_proxy_endpoint(&format_host_port_proxy(default_scheme, h, p));
    }
    if trimmed.contains("://") {
        parse_proxy_endpoint(trimmed)
    } else {
        parse_proxy_endpoint(&format!("{default_scheme}://{trimmed}"))
    }
}
