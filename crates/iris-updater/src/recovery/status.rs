//! Read-only diagnostics for Next. Nothing returned here grants a launch,
//! rollback, download or repair. In particular, the selector checksum only
//! detects local corruption and a build digest is not a publisher signature.
use super::engine::{Failure, Mode, Pending, Policy, Result};
use super::journal::{Journal, checked_root};
use super::packages::{Target, hash_file, sha256};
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
    text::hex_encode,
};
use serde_json::Value;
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
    let target = Target {
        platform: OS.into(),
        arch: host_arch(mode)?.into(),
        channel: channel.into(),
        app_id: format!("io.github.alpenl.iris-next.{channel}"),
        install_type: install_type.into(),
        repository: repository.into(),
    };
    target.check(mode)?;
    let state = Journal::inspect(root, target)?;
    Ok(Selection {
        sequence: state.active.program.sequence,
        data_format: state.active.data.format,
        retained: state.retained.is_some(),
        phase: match state.pending {
            None => Phase::Selected,
            Some(Pending::Prepared(next)) => Phase::Prepared(next.program.sequence),
            Some(Pending::Trial(next)) => Phase::Trial(next.program.sequence),
        },
    })
}

// The existing scripts/release/next_install_layout.py output is unsigned.
// Only fixed host paths are opened. No strings from a JSON inventory become
// file names, URLs or signing identities.
const INPUT_LIMIT: usize = 4 << 20;
const POLICY_LIMIT: usize = 64 << 10;
const PLAYER_LIMIT: u64 = 512 << 20;

#[derive(Debug, Eq, PartialEq)]
pub struct Installation {
    pub channel: String,
    pub install_type: String,
    pub version: String,
    pub build: u16,
    pub policy: Policy,
}

struct Layout {
    executable: &'static str,
    compliance: &'static str,
    suffix: &'static str,
}

fn layout() -> Result<Layout> {
    match OS {
        "windows" => Ok(Layout {
            executable: "iris.exe",
            compliance: "compliance",
            suffix: "",
        }),
        "macos" => Ok(Layout {
            executable: "Contents/MacOS/iris",
            compliance: "Contents/Resources/compliance",
            suffix: ".app",
        }),
        "linux" => Ok(Layout {
            executable: "usr/bin/iris",
            compliance: "usr/share/iris/compliance",
            suffix: ".AppDir",
        }),
        _ => Err(Failure::Disabled),
    }
}

const CHANNELS: [(&str, &str); 3] = [
    ("stable", "Iris Next"),
    ("preview", "Iris Next Preview"),
    ("dev", "Iris Next Dev"),
];

fn root_name(channel: &str, layout: &Layout) -> Result<String> {
    CHANNELS
        .iter()
        .find_map(|&(scope, name)| (scope == channel).then(|| format!("{name}{}", layout.suffix)))
        .ok_or(Failure::Trust)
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
    let owner = match (OS, install_type) {
        ("linux", "linux-extracted") => "manual",
        ("windows", "windows-setup" | "windows-zip")
        | ("linux", "linux-appimage")
        | ("macos", "macos-app") => "unbound",
        _ => return Err(Failure::Trust),
    };
    if item["platform"] != OS
        || item["arch"] != arch
        || item["app_id"] != app
        || item["update_namespace"] != format!("{app}.updates")
        || item["root"] != root_name(channel, layout)?
        || item["executable"] != layout.executable
        || item["compliance"] != layout.compliance
        || item["update_owner"] != owner
        || item["migration"] != "explicit-separate-copy"
        || ["manifest_url", "trusted_origin", "signing_identity"]
            .into_iter()
            .any(|key| !item.get(key).is_some_and(Value::is_null))
        || [
            "auto_update",
            "legacy_notice",
            "replace_legacy",
            "inherit_credentials",
            "inherit_permissions",
        ]
        .into_iter()
        .any(|key| item[key] != false)
    {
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
    if document["schema"] != 1
        || version != format!("0.0.{patch}")
        || build == 0
        || !document["commit"]
            .as_str()
            .is_some_and(|s| hex(s, 40) && s.bytes().any(|b| b != b'0'))
    {
        return Err(Failure::InvalidRecord);
    }
    Ok(Installation {
        channel: channel.into(),
        install_type: install_type.into(),
        version: version.into(),
        build,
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
    let info = validate(&data, layout, arch)?;
    if data.as_object().is_none_or(|o| o.len() != 8)
        || data["stage"] != "offline-unsigned"
        || data["release_eligible"] != false
        || !data["input_sha256"].as_str().is_some_and(|s| hex(s, 64))
        || root.file_name() != Some(std::ffi::OsStr::new(&root_name(&info.channel, layout)?))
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
    if !CHANNELS.iter().any(|(_, name)| {
        root.file_name() == Some(std::ffi::OsStr::new(&format!("{name}{}", layout.suffix)))
    }) {
        return Ok(None);
    }
    binding(root, &layout, arch, None).map(Some)
}

/// Check the host player and policy against a separately pinned next-build.json
/// in a local unsigned assembly. Does not claim to verify other payload files,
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
    let files = &build["files"];
    let player = &files[layout.executable];
    let size = player["size"].as_u64().ok_or(Failure::InvalidRecord)?;
    if build.as_object().is_none_or(|o| o.len() != 6)
        || files.as_object().is_none_or(|o| o.len() > 8192)
        || player.as_object().is_none_or(|o| o.len() != 3)
        || player["executable"] != true
        || !(1..=PLAYER_LIMIT).contains(&size)
    {
        return Err(Failure::InvalidRecord);
    }
    let root = directory
        .join("payload")
        .join(root_name(&info.channel, &layout)?);
    let path = root.join(layout.executable);
    let parent = path.parent().ok_or(Failure::InvalidRecord)?;
    checked_root(parent)?;
    let mut file = fs_util::open_regular_file(&path)?.ok_or(Failure::DamagedPackage)?;
    let (revision, hash) = hash_file(&mut file, size, || Ok(()))?;
    if player["sha256"] != hex_encode(&hash) {
        return Err(Failure::DamagedPackage);
    }
    let result = binding(&root, &layout, arch, Some((&build, build_sha256)))?;
    checked_root(parent)?;
    FileStamp::verify(&path, Some(&revision))?;
    FileStamp::verify(&input, Some(&stamp))?;
    Ok(result)
}
