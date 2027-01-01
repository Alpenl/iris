//! Match all original build inputs. Generated platform files have fixed
//! locations but no digest in next-build.json. They are never executed here.
use super::{Failure, Layout, Result, checked_root, hash_file, hex, hex_encode, sha256};
use iris_base::fs_util::{self, FileStamp};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const TOTAL_LIMIT: u64 = 512 << 20;
const WORKER_LIMIT: u64 = 64 << 20;

struct Entry<'a> {
    executable: bool,
    input: Option<(u64, &'a str)>,
}

type Entries<'a> = BTreeMap<String, Entry<'a>>;
type Seen = BTreeMap<String, (PathBuf, FileStamp)>;

fn entries<'a>(build: &'a Value, layout: &Layout, channel: &str) -> Result<Entries<'a>> {
    let files = build["files"]
        .as_object()
        .filter(|items| (1..=8192).contains(&items.len()))
        .ok_or(Failure::InvalidRecord)?;
    let mut expected = Entries::new();
    let mut left = TOTAL_LIMIT;
    for (name, row) in files {
        let size = row["size"].as_u64().ok_or(Failure::InvalidRecord)?;
        left = left.checked_sub(size).ok_or(Failure::InvalidRecord)?;
        let digest = row["sha256"]
            .as_str()
            .filter(|s| hex(s, 64))
            .ok_or(Failure::InvalidRecord)?;
        let executable = row["executable"].as_bool().ok_or(Failure::InvalidRecord)?;
        if row.as_object().is_none_or(|o| o.len() != 3)
            || name.len() > 1024
            || name.split('/').count() > 24
            || name.contains(['\\', ':'])
            || name.split('/').any(|s| s.is_empty() || s.starts_with('.'))
        {
            return Err(Failure::InvalidRecord);
        }
        expected.insert(
            name.clone(),
            Entry {
                executable,
                input: Some((size, digest)),
            },
        );
    }
    let binary = |name: &str, limit| {
        expected
            .get(name)
            .filter(|e| e.executable)
            .and_then(|e| e.input)
            .filter(|(size, _)| (1..=limit).contains(size))
            .map(|(_, digest)| digest)
            .ok_or(Failure::InvalidRecord)
    };
    binary(layout.executable, TOTAL_LIMIT)?;
    let (worker, seal) = match std::env::consts::OS {
        "macos" => (
            "Contents/MacOS/iris-pdf-worker",
            "Contents/Resources/iris-pdf-worker.sha256",
        ),
        "windows" => ("iris-pdf-worker.exe", "iris-pdf-worker.sha256"),
        "linux" => ("usr/bin/iris-pdf-worker", "usr/bin/iris-pdf-worker.sha256"),
        _ => return Err(Failure::Disabled),
    };
    let worker_digest = binary(worker, WORKER_LIMIT)?;
    let seal_digest = hex_encode(&sha256(format!("{worker_digest}\n").as_bytes()));
    if expected
        .get(seal)
        .is_none_or(|e| e.executable || e.input != Some((65, seal_digest.as_str())))
    {
        return Err(Failure::InvalidRecord);
    }
    // Same list as next_install_layout.generated. Never let an input stand
    // in for a generated policy, launcher or platform resource.
    let mut generated = |name: &str, executable| {
        if expected
            .insert(
                name.to_owned(),
                Entry {
                    executable,
                    input: None,
                },
            )
            .is_some()
        {
            return Err(Failure::InvalidRecord);
        }
        Ok(())
    };
    generated(&format!("{}/next-install.json", layout.compliance), false)?;
    if cfg!(target_os = "macos") {
        generated("Contents/Info.plist", false)?;
        generated("Contents/Resources/AppIcon.icns", false)?;
    } else if cfg!(target_os = "linux") {
        generated("AppRun", true)?;
        generated(".DirIcon", false)?;
        for extension in ["svg", "desktop"] {
            generated(
                &format!("io.github.alpenl.iris-next.{channel}.{extension}"),
                false,
            )?;
        }
    }
    Ok(expected)
}

// Walk only actual children of verified directories. No input string ever
// becomes a path to open. The second walk catches a late addition or swap.
fn inventory(root: &Path, expected: &Entries<'_>) -> Result<Seen> {
    // The payload boundary holds exactly one channel. Do not verify a
    // selected subdirectory while ignoring a second program next to it.
    let payload = root.parent().ok_or(Failure::DamagedPackage)?;
    checked_root(payload)?;
    let mut children = fs::read_dir(payload)?;
    let child = children
        .next()
        .transpose()?
        .ok_or(Failure::DamagedPackage)?;
    if child.path() != root || children.next().transpose()?.is_some() {
        return Err(Failure::DamagedPackage);
    }
    let mut directories = BTreeSet::new();
    for name in expected.keys() {
        for (n, _) in name.match_indices('/') {
            directories.insert(&name[..n]);
        }
    }
    let mut pending = vec![(root.to_owned(), String::new())];
    let mut seen = Seen::new();
    while let Some((directory, prefix)) = pending.pop() {
        checked_root(&directory)?;
        let owner = fs_util::hold_directory(&directory)?;
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let leaf = entry
                .file_name()
                .into_string()
                .map_err(|_| Failure::DamagedPackage)?;
            let name = format!("{prefix}{leaf}");
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if fs_util::is_symlink_or_reparse(&meta) {
                return Err(Failure::DamagedPackage);
            }
            if meta.is_dir() && directories.remove(name.as_str()) {
                pending.push((path, format!("{name}/")));
                continue;
            }
            let row = expected.get(&name).ok_or(Failure::DamagedPackage)?;
            if !meta.is_file() || (row.input.is_none() && meta.len() == 0) {
                return Err(Failure::DamagedPackage);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if row.executable { 0o755 } else { 0o644 };
                if meta.permissions().mode() & 0o7777 != mode {
                    return Err(Failure::DamagedPackage);
                }
            }
            let (file, stamp) =
                fs_util::open_stamped_file(&path)?.ok_or(Failure::DamagedPackage)?;
            if !fs_util::has_single_link(&file)? || seen.insert(name, (path, stamp)).is_some() {
                return Err(Failure::DamagedPackage);
            }
        }
        if !fs_util::same_directory(&owner, &fs_util::open_directory(&directory)?)? {
            return Err(Failure::DamagedPackage);
        }
    }
    if seen.len() != expected.len() || !directories.is_empty() {
        return Err(Failure::DamagedPackage);
    }
    Ok(seen)
}

pub(super) fn verify(
    root: &Path,
    build: &Value,
    layout: &Layout,
    channel: &str,
    pin: &str,
    arch: &str,
) -> Result<super::Installation> {
    let expected = entries(build, layout, channel)?;
    let seen = inventory(root, &expected)?;
    for (name, (path, stamp)) in &seen {
        let Some((size, digest)) = expected[name].input else {
            continue;
        };
        checked_root(path.parent().ok_or(Failure::DamagedPackage)?)?;
        let mut file = fs_util::open_regular_file(path)?.ok_or(Failure::DamagedPackage)?;
        let (revision, hash) = hash_file(&mut file, size, || Ok(()))?;
        if revision != *stamp || hex_encode(&hash) != digest {
            return Err(Failure::DamagedPackage);
        }
    }
    let result = super::binding(root, layout, arch, Some((build, pin)))?;
    if seen != inventory(root, &expected)? {
        return Err(Failure::DamagedPackage);
    }
    Ok(result)
}
