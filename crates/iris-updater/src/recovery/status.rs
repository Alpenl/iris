//! Read-only diagnostics for Next. Nothing returned here grants a launch,
//! rollback, download or repair. In particular, the selector checksum only
//! detects local corruption and a build digest is not a publisher signature.
mod assembly;

use super::engine::{Failure, Mode, Pending, Policy, Result, State};
use super::journal::{Journal, checked_root};
use super::packages::{Target, hash_file, sha256};
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
    text::hex_encode,
};
use serde_json::{Value, json};
use std::{env::consts::OS, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Selected,
    Prepared(u64),
    Trial(u64),
}

/// Omit profile IDs, digests and paths. No observed state is a health check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    pub sequence: u64,
    pub data_format: u32,
    pub retained: bool,
    pub phase: Phase,
}

fn host_arch(mode: Mode) -> Result<&'static str> {
    if mode == Mode::Restricted {
        return Err(Failure::Disabled);
    }
    match (OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("arm64"),
        ("macos" | "windows" | "linux", "x86_64") => Ok("x86_64"),
        _ => Err(Failure::Disabled),
    }
}

/// Compare with a separately supplied expected scope. Never learn the
/// repository from a possibly damaged selector or persist it as an origin.
pub fn selector(
    root: &Path,
    channel: &str,
    install_type: &str,
    repository: &str,
    mode: Mode,
) -> Result<Selection> {
    let target = host_target(channel, install_type, repository, mode)?;
    Ok(selection(Journal::inspect(root, target)?.state()?))
}

pub(super) fn host_target(
    channel: &str,
    install_type: &str,
    repository: &str,
    mode: Mode,
) -> Result<Target> {
    let target = Target {
        platform: OS.into(),
        arch: host_arch(mode)?.into(),
        channel: channel.into(),
        app_id: format!("io.github.alpenl.iris-next.{channel}"),
        install_type: install_type.into(),
        repository: repository.into(),
    };
    target.check(mode)?;
    Ok(target)
}

pub(super) fn selection(state: State) -> Selection {
    Selection {
        sequence: state.active.program.sequence,
        data_format: state.active.data.format,
        retained: state.retained.is_some(),
        phase: match state.pending {
            None => Phase::Selected,
            Some(Pending::Prepared(next)) => Phase::Prepared(next.program.sequence),
            Some(Pending::Trial(next)) => Phase::Trial(next.program.sequence),
        },
    }
}

// The existing scripts/release/next_install_layout.py output is unsigned.
// Only fixed host paths are opened. No strings from a JSON inventory become
// file names, URLs or signing identities.
const INPUT_LIMIT: usize = 4 << 20;
const POLICY_LIMIT: usize = 64 << 10;

#[derive(Debug, Eq, PartialEq)]
pub struct Installation {
    pub channel: String,
    pub install_type: String,
    pub version: String,
    pub build: u16,
    pub commit: String,
    pub policy: Policy,
}

pub(super) struct Layout {
    pub(super) executable: &'static str,
    pub(super) compliance: &'static str,
    pub(super) suffix: &'static str,
}

pub(super) fn layout_for_platform(platform: &str) -> Result<Layout> {
    let (executable, compliance, suffix) = match platform {
        "windows" => ("iris.exe", "compliance", ""),
        "macos" => (
            "Contents/MacOS/iris",
            "Contents/Resources/compliance",
            ".app",
        ),
        "linux" => ("usr/bin/iris", "usr/share/iris/compliance", ".AppDir"),
        _ => return Err(Failure::Disabled),
    };
    Ok(Layout {
        executable,
        compliance,
        suffix,
    })
}

fn layout() -> Result<Layout> {
    layout_for_platform(OS)
}

const CHANNELS: [(&str, &str); 3] = [
    ("stable", "Iris Next"),
    ("preview", "Iris Next Preview"),
    ("dev", "Iris Next Dev"),
];
const OPEN_WITH: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "mp3", "wav", "jpg", "jpeg", "png", "gif",
];

pub(super) fn channel_name(channel: &str) -> Result<&'static str> {
    CHANNELS
        .iter()
        .find_map(|&(scope, name)| (scope == channel).then_some(name))
        .ok_or(Failure::Trust)
}

pub(super) fn root_name(channel: &str, layout: &Layout) -> Result<String> {
    Ok(format!("{}{}", channel_name(channel)?, layout.suffix))
}

/// Package container and archive root contract derived from a pinned [`Target`],
/// shared with `scripts/release/next_install_layout.py` and `redelivery.py`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TargetPackageFormat {
    /// Windows or macOS directory tree delivered via ZIP (`<root_dir>/...`) and
    /// optional `IRIS-DELTA v1` `.delta.zip` (`doc.root_dir == root_dir`,
    /// `doc.platform == platform_slug`).
    ZipTree {
        root_dir: String,
        platform_slug: String,
        compliance_rel: &'static str,
    },
    /// Linux Type-2 x86_64 `.AppImage` executable staged inside the program slot
    /// as `<channel_name>.AppImage`.
    LinuxAppImage { filename: String },
}

pub(super) fn target_package_format(target: &Target) -> Result<TargetPackageFormat> {
    target.check(Mode::Offline)?;
    let layout = layout_for_platform(&target.platform)?;
    match (target.platform.as_str(), target.install_type.as_str()) {
        ("windows", "windows-zip" | "windows-setup") | ("macos", "macos-app") => {
            Ok(TargetPackageFormat::ZipTree {
                root_dir: root_name(&target.channel, &layout)?,
                platform_slug: format!("{}-{}", target.platform, target.arch),
                compliance_rel: layout.compliance,
            })
        }
        ("linux", "linux-appimage") => Ok(TargetPackageFormat::LinuxAppImage {
            filename: format!("{}.AppImage", channel_name(&target.channel)?),
        }),
        _ => Err(Failure::Disabled),
    }
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate(document: &Value, layout: &Layout, arch: &str) -> Result<Installation> {
    let item = &document["identity"];
    let channel = item["channel"].as_str().ok_or(Failure::Trust)?;
    let install_type = item["install_type"].as_str().ok_or(Failure::Trust)?;
    let app = format!("io.github.alpenl.iris-next.{channel}");
    let name = channel_name(channel)?;
    let root = root_name(channel, layout)?;
    // Mirror the channel isolation contract of next_install_layout.identity.
    // All paths here are model identifiers, never host paths to open.
    let (install, profile, registration) = match (OS, install_type) {
        ("windows", "windows-setup" | "windows-zip") => (
            if install_type == "windows-setup" {
                format!("LOCALAPPDATA/Programs/{root}")
            } else {
                format!("EXTRACT/{root}")
            },
            format!("APPDATA/{name}"),
            format!("Iris.Next.{channel}.Media"),
        ),
        ("macos", "macos-app") => (
            format!("Applications/{root}"),
            format!("HOME/Library/Application Support/{name}"),
            app.clone(),
        ),
        ("linux", "linux-appimage" | "linux-extracted") => (
            if install_type == "linux-appimage" {
                format!("APPIMAGE_DIR/{name}.AppImage")
            } else {
                format!("EXTRACT/{root}")
            },
            format!("XDG_CONFIG_HOME/{app}"),
            format!("{app}.desktop"),
        ),
        _ => return Err(Failure::Trust),
    };
    let owner = if install_type == "linux-extracted" {
        "manual"
    } else {
        "unbound"
    };
    let mut expected = json!({
        "app_id":app, "channel":channel, "platform":OS, "arch":arch, "install_type":install_type,
        "name":name, "root":root, "executable":layout.executable, "compliance":layout.compliance,
        "install":install, "profile":profile, "registration":registration,
        "portable_profile":format!("BESIDE/iris-next-{channel}-data"),
        "portable_default":false, "portable_unwritable":"stop",
        "credential_prefix":format!("{app}.vault:"), "instance_lock":format!(".iris-next-{channel}.lock"),
        "ipc":format!("{app}.player"), "plugin_activation":format!("PROFILE/{app}/activations"),
        "update_namespace":format!("{app}.updates"),
        "system_integration":{"associations":false,"thumbnails":false,"login":false},
        "update_owner":owner, "auto_update":false, "manifest_url":null, "trusted_origin":null,
        "signing_identity":null, "legacy_notice":false, "replace_legacy":false,
        "migration":"explicit-separate-copy", "inherit_credentials":false, "inherit_permissions":false,
        "uninstall":"owned-program-files-only"
    });
    if let Some(types) = item.get("open_with") {
        let types = types.as_array().ok_or(Failure::Trust)?;
        if install_type == "windows-zip"
            || types.is_empty()
            || !types
                .iter()
                .all(|v| v.as_str().is_some_and(|s| OPEN_WITH.contains(&s)))
            || types.windows(2).any(|w| w[0].as_str() >= w[1].as_str())
        {
            return Err(Failure::Trust);
        }
        expected["open_with"] = Value::Array(types.clone());
    }
    if item != &expected {
        return Err(Failure::Trust);
    }
    let version = document["version"].as_str().ok_or(Failure::InvalidRecord)?;
    let patch = version
        .strip_prefix("0.0.")
        .and_then(|p| p.parse::<u16>().ok())
        .ok_or(Failure::InvalidRecord)?;
    let build = document["build"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .ok_or(Failure::InvalidRecord)?;
    let commit = document["commit"].as_str().ok_or(Failure::InvalidRecord)?;
    if document["schema"] != 1
        || version != format!("0.0.{patch}")
        || build == 0
        || !hex(commit, 40)
        || commit.bytes().all(|b| b == b'0')
    {
        return Err(Failure::InvalidRecord);
    }
    Ok(Installation {
        channel: channel.into(),
        install_type: install_type.into(),
        version: version.into(),
        build,
        commit: commit.into(),
        policy: Policy::Disabled,
    })
}

fn read(path: &Path, limit: usize) -> Result<(Vec<u8>, FileStamp)> {
    checked_root(path.parent().ok_or(Failure::InvalidRecord)?)?;
    fs_util::read_stamped_file_bounded(path, limit)?.ok_or(Failure::InvalidRecord)
}

fn binding(
    root: &Path,
    layout: &Layout,
    arch: &str,
    expected: Option<(&Value, &str)>,
) -> Result<Installation> {
    let directory = root.join(layout.compliance);
    let path = directory.join("next-install.json");
    let (bytes, stamp) = read(&path, POLICY_LIMIT)?;
    let data: Value =
        bounded_json::decode(&bytes, POLICY_LIMIT).map_err(|_| Failure::InvalidRecord)?;
    let mut info = validate(&data, layout, arch)?;
    let runtime = linux_runtime_root(root);
    if expected.is_none()
        && let Some(kind) = runtime
    {
        // AppImage mounts the image under .mount_* and --appimage-extract
        // copies the same embedded policy into squashfs-root. A loose copy
        // never acquires an AppImage update owner by retaining this record.
        if kind == "linux-appimage" && info.install_type != kind {
            return Err(Failure::Trust);
        }
        info.install_type = kind.to_owned();
    } else if root.file_name() != Some(std::ffi::OsStr::new(&root_name(&info.channel, layout)?)) {
        return Err(Failure::Trust);
    }
    if data.as_object().is_none_or(|o| o.len() != 8)
        || data["stage"] != "offline-unsigned"
        || data["release_eligible"] != false
        || !data["input_sha256"].as_str().is_some_and(|s| hex(s, 64))
        || expected.is_some_and(|(build, pin)| {
            data["input_sha256"] != pin
                || ["identity", "version", "build", "commit"]
                    .iter()
                    .any(|&k| data[k] != build[k])
        })
    {
        return Err(Failure::Trust);
    }
    checked_root(&directory)?;
    FileStamp::verify(&path, Some(&stamp))?;
    Ok(info)
}

fn linux_runtime_root(root: &Path) -> Option<&'static str> {
    if OS != "linux" {
        return None;
    }
    match root.file_name()?.to_str()? {
        "squashfs-root" => Some("linux-extracted"),
        s if s
            .strip_prefix(".mount_")
            .is_some_and(|suffix| !suffix.is_empty()) =>
        {
            Some("linux-appimage")
        }
        _ => None,
    }
}

/// Read the policy only in a recognized Next layout. Development binaries
/// never search the profile, legacy settings or nearby release manifests.
pub fn installed(executable: &Path, mode: Mode) -> Result<Option<Installation>> {
    let arch = host_arch(mode)?;
    let layout = layout()?;
    if !executable.ends_with(layout.executable) {
        return Ok(None);
    }
    let root = executable
        .ancestors()
        .nth(Path::new(layout.executable).components().count())
        .ok_or(Failure::InvalidRecord)?;
    if linux_runtime_root(root).is_none()
        && !CHANNELS.iter().any(|(_, name)| {
            root.file_name() == Some(std::ffi::OsStr::new(&format!("{name}{}", layout.suffix)))
        })
    {
        return Ok(None);
    }
    checked_root(executable.parent().ok_or(Failure::InvalidRecord)?)?;
    let stamp = FileStamp::read(executable)?.ok_or(Failure::DamagedPackage)?;
    let info = binding(root, &layout, arch, None)?;
    FileStamp::verify(executable, Some(&stamp))?;
    Ok(Some(info))
}

/// Verify all original inputs and the embedded policy against an independent
/// pin. The inventory does not attest to generated platform resource bytes,
/// native signing, release eligibility or provenance of the supplied digest.
pub fn staged_player(directory: &Path, build_sha256: &str, mode: Mode) -> Result<Installation> {
    let arch = host_arch(mode)?;
    let layout = layout()?;
    if !hex(build_sha256, 64) {
        return Err(Failure::Trust);
    }
    let input = directory.join("next-build.json");
    let (bytes, stamp) = read(&input, INPUT_LIMIT)?;
    if hex_encode(&sha256(&bytes)) != build_sha256 {
        return Err(Failure::Trust);
    }
    let build: Value =
        bounded_json::decode(&bytes, INPUT_LIMIT).map_err(|_| Failure::InvalidRecord)?;
    let info = validate(&build, &layout, arch)?;
    if build.as_object().is_none_or(|o| o.len() != 6) {
        return Err(Failure::InvalidRecord);
    }
    let root = directory
        .join("payload")
        .join(root_name(&info.channel, &layout)?);
    let result = assembly::verify(&root, &build, &layout, &info.channel, build_sha256, arch)?;
    FileStamp::verify(&input, Some(&stamp))?;
    Ok(result)
}
