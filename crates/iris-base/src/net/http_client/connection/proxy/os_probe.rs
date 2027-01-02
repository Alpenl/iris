//! Best-effort OS desktop proxy configuration discovery (macOS `scutil`, Windows
//! `Internet Settings` registry, Linux KDE `kioslaverc`) cached with a 15s TTL.

use super::{HttpCancel, OsProxySnapshot, parse_proxy_endpoint};
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::time::Duration;
use std::time::Instant;

#[cfg(target_os = "macos")]
const MACOS_SCUTIL_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(target_os = "macos")]
const MAX_SCUTIL_OUTPUT_BYTES: usize = 64 * 1024;
#[cfg(target_os = "macos")]
const SCUTIL_POLL_SLICE: Duration = Duration::from_millis(25);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum OsProbeOutcome {
    Ready(Arc<OsProxySnapshot>),
    Cancelled,
    TimedOut,
}

pub(super) fn probe_os_system_proxy(
    cancel: &HttpCancel,
    deadline: Option<Instant>,
) -> OsProbeOutcome {
    if cancel.is_cancelled() {
        return OsProbeOutcome::Cancelled;
    }
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return OsProbeOutcome::TimedOut;
    }
    #[cfg(target_os = "macos")]
    {
        let timeout = deadline.map_or(MACOS_SCUTIL_TIMEOUT, |limit| {
            limit
                .saturating_duration_since(Instant::now())
                .min(MACOS_SCUTIL_TIMEOUT)
        });
        if timeout.is_zero() {
            return OsProbeOutcome::TimedOut;
        }
        probe_macos_scutil_command(
            std::ffi::OsStr::new("/usr/sbin/scutil"),
            &["--proxy"],
            cancel,
            timeout,
        )
    }
    #[cfg(target_os = "windows")]
    {
        OsProbeOutcome::Ready(Arc::new(probe_windows_registry().unwrap_or_default()))
    }
    #[cfg(target_os = "linux")]
    {
        OsProbeOutcome::Ready(Arc::new(probe_linux_kioslaverc().unwrap_or_default()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()))
    }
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
    let (mut kv, mut exceptions, mut in_exc) =
        (std::collections::BTreeMap::new(), Vec::new(), false);
    for line in text.lines().map(str::trim) {
        if line.starts_with("ExceptionsList :") {
            in_exc = true;
        } else if in_exc && line == "}" {
            in_exc = false;
        } else if let Some((k, v)) = line.split_once(':') {
            if in_exc {
                exceptions.push(v.trim());
            } else {
                kv.insert(k.trim(), v.trim());
            }
        }
    }
    let build = |en, host, port, scheme| {
        (kv.get(en) == Some(&"1"))
            .then(|| Some(format_host_port_proxy(scheme, kv.get(host)?, kv.get(port)?)))
            .flatten()
            .and_then(|s| parse_proxy_endpoint(&s))
    };
    OsProxySnapshot {
        https: build("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http"),
        http: build("HTTPEnable", "HTTPProxy", "HTTPPort", "http"),
        socks: build("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5"),
        no_proxy: exceptions.join(","),
    }
}

#[cfg(target_os = "macos")]
struct ChildGuard {
    child: std::process::Child,
    reaped: bool,
}

#[cfg(target_os = "macos")]
impl ChildGuard {
    fn kill_and_reap(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

#[cfg(target_os = "macos")]
pub(super) fn probe_macos_scutil_command(
    program: &std::ffi::OsStr,
    args: &[&str],
    cancel: &HttpCancel,
    timeout: Duration,
) -> OsProbeOutcome {
    use std::io::{self, Read};
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};

    if cancel.is_cancelled() {
        return OsProbeOutcome::Cancelled;
    }
    if timeout.is_zero() {
        return OsProbeOutcome::TimedOut;
    }
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
    };
    let mut guard = ChildGuard {
        child,
        reaped: false,
    };
    let fd = stdout.as_raw_fd();
    // SAFETY: `fd` is owned exclusively by `stdout` for the duration of this function.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        guard.kill_and_reap();
        return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
    }

    let probe_end = Instant::now() + timeout;
    let mut output = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut stdout_eof = false;

    let drain_stdout = |stdout: &mut std::process::ChildStdout,
                        output: &mut Vec<u8>,
                        chunk: &mut [u8; 4096],
                        stdout_eof: &mut bool|
     -> Result<(), ()> {
        while !*stdout_eof {
            match stdout.read(chunk) {
                Ok(0) => *stdout_eof = true,
                Ok(n) => {
                    if output.len().saturating_add(n) > MAX_SCUTIL_OUTPUT_BYTES {
                        return Err(());
                    }
                    output.extend_from_slice(&chunk[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    *stdout_eof = true;
                    break;
                }
            }
        }
        Ok(())
    };

    loop {
        if cancel.is_cancelled() {
            guard.kill_and_reap();
            return OsProbeOutcome::Cancelled;
        }
        if drain_stdout(&mut stdout, &mut output, &mut chunk, &mut stdout_eof).is_err() {
            guard.kill_and_reap();
            return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
        }
        match guard.child.try_wait() {
            Ok(Some(status)) => {
                guard.reaped = true;
                if drain_stdout(&mut stdout, &mut output, &mut chunk, &mut stdout_eof).is_err() {
                    return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
                }
                let snap = status
                    .success()
                    .then(|| String::from_utf8(output).ok())
                    .flatten()
                    .map(|t| parse_macos_scutil_output(&t))
                    .unwrap_or_default();
                return OsProbeOutcome::Ready(Arc::new(snap));
            }
            Ok(None) => {}
            Err(_) => {
                guard.kill_and_reap();
                return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
            }
        }
        let left = probe_end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            guard.kill_and_reap();
            return OsProbeOutcome::TimedOut;
        }
        let slice = left.min(SCUTIL_POLL_SLICE);
        if !stdout_eof {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout_ms = slice.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
            // SAFETY: `pfd` points to a valid stack `pollfd` for the open fd owned by `stdout`.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    guard.kill_and_reap();
                    return OsProbeOutcome::Ready(Arc::new(OsProxySnapshot::default()));
                }
            }
        } else {
            std::thread::sleep(slice);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn is_wininet_scheme_prefix(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

#[cfg(any(target_os = "windows", test))]
fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        .then(|| &s[prefix.len()..])
}

#[cfg(any(target_os = "windows", test))]
fn parse_wininet_socks_endpoint(raw: &str) -> Option<super::ProxyEndpoint> {
    let trimmed = raw.trim();
    let normalized = if let Some(rest) = strip_ascii_prefix(trimmed, "socks://") {
        format!("socks5://{rest}")
    } else if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("socks5://{trimmed}")
    };
    parse_proxy_endpoint(&normalized)
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn parse_wininet_proxy_settings(
    enabled: u32,
    server: &str,
    bypass: &str,
) -> Option<OsProxySnapshot> {
    let trimmed_server = server.trim();
    if enabled == 0 || trimmed_server.is_empty() {
        return None;
    }
    let mut snap = OsProxySnapshot {
        no_proxy: bypass.trim().to_owned(),
        ..OsProxySnapshot::default()
    };
    let mut saw_scheme_entry = false;
    for item in trimmed_server.split(|c: char| c == ';' || c.is_ascii_whitespace()) {
        if let Some((k, v)) = item.split_once('=')
            && is_wininet_scheme_prefix(k)
        {
            saw_scheme_entry = true;
            if k.eq_ignore_ascii_case("https") {
                snap.https = parse_proxy_endpoint(strip_ascii_prefix(v, "https://").unwrap_or(v));
            } else if k.eq_ignore_ascii_case("http") {
                snap.http = parse_proxy_endpoint(v);
            } else if k.eq_ignore_ascii_case("socks") || k.eq_ignore_ascii_case("socks5") {
                snap.socks = parse_wininet_socks_endpoint(v);
            }
        }
    }
    if !saw_scheme_entry {
        let ep = if strip_ascii_prefix(trimmed_server, "socks://").is_some() {
            parse_wininet_socks_endpoint(trimmed_server)
        } else {
            parse_proxy_endpoint(trimmed_server)
        };
        if let Some(ep) = ep {
            if ep.proto == super::ProxyProto::Socks5 {
                snap.socks = Some(ep);
            } else {
                snap.https = Some(ep.clone());
                snap.http = Some(ep);
            }
        }
    }
    Some(snap)
}

#[cfg(target_os = "windows")]
fn probe_windows_registry() -> Option<OsProxySnapshot> {
    use std::ptr;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };

    const INTERNET_SETTINGS_SUBKEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    struct OwnedRegKey(HKEY);
    impl Drop for OwnedRegKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned registry key opened via `RegOpenKeyExW`.
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query(hkey: HKEY, name_w: &[u16], out: Option<&mut [u8]>) -> Option<(u32, u32)> {
        let (mut value_type, mut byte_len, ptr) = match out {
            Some(buf) => (0u32, buf.len() as u32, buf.as_mut_ptr()),
            None => (0u32, 0u32, ptr::null_mut()),
        };
        // SAFETY: `name_w` is NUL-terminated UTF-16 and `ptr` has at least `byte_len` bytes (or is null).
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null(),
                &mut value_type,
                ptr,
                &mut byte_len,
            )
        };
        (status == ERROR_SUCCESS).then_some((value_type, byte_len))
    }

    fn read_reg_dword(hkey: HKEY, value_name: &str) -> Option<u32> {
        let name_w = to_wide_null(value_name);
        let mut data = [0u8; 4];
        match query(hkey, &name_w, Some(&mut data)) {
            Some((REG_DWORD, 4)) => Some(u32::from_le_bytes(data)),
            _ => None,
        }
    }

    fn read_reg_sz(hkey: HKEY, value_name: &str) -> Option<String> {
        let name_w = to_wide_null(value_name);
        let (value_type, byte_len) = query(hkey, &name_w, None)?;
        if !matches!(value_type, REG_SZ | REG_EXPAND_SZ) || byte_len > 65_536 {
            return None;
        }
        if byte_len < 2 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; byte_len as usize];
        let (value_type, byte_len) = query(hkey, &name_w, Some(&mut buf))?;
        if !matches!(value_type, REG_SZ | REG_EXPAND_SZ) || (byte_len as usize) > buf.len() {
            return None;
        }
        let utf16: Vec<u16> = buf[..byte_len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16(&utf16).ok()
    }

    let subkey_w = to_wide_null(INTERNET_SETTINGS_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: Read-only query on `HKCU\...\Internet Settings`.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }
    let guard = OwnedRegKey(hkey);
    let enabled = read_reg_dword(guard.0, "ProxyEnable")?;
    if enabled == 0 {
        return None;
    }
    let server = read_reg_sz(guard.0, "ProxyServer")?;
    let bypass = read_reg_sz(guard.0, "ProxyOverride").unwrap_or_default();
    parse_wininet_proxy_settings(enabled, &server, &bypass)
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
    let (mut in_section, mut proxy_type, mut snap) = (false, 0u8, OsProxySnapshot::default());
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[Proxy Settings]");
            continue;
        }
        let Some((k, v)) = in_section.then(|| line.split_once('=')).flatten() else {
            continue;
        };
        let val = v.trim();
        match k.trim() {
            "ProxyType" => proxy_type = val.parse().unwrap_or(0),
            "httpsProxy" => snap.https = parse_kde_proxy_entry(val, "http"),
            "httpProxy" => snap.http = parse_kde_proxy_entry(val, "http"),
            "socksProxy" => snap.socks = parse_kde_proxy_entry(val, "socks5"),
            "NoProxyFor" => snap.no_proxy = val.to_owned(),
            _ => {}
        }
    }
    (proxy_type == 1).then_some(snap)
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
