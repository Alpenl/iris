//! Signed inputs and immutable staged programs. No network or executable launch.
use super::engine::*;
use crate::{is_safe_single_filename, manifest::parse_trusted_update_url};
use iris_base::fs_util::FileStamp;
use ring::digest::{Context, SHA256, digest};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek};

/// Pinned by the installer, never inferred from legacy update metadata.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub app_id: String,
    pub channel: String,
    pub platform: String,
    pub arch: String,
    pub install_type: String,
    /// Approved independent owner/repository pair.
    pub repository: String,
}

fn segment(value: &str) -> bool {
    is_safe_single_filename(value)
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

impl Target {
    pub(super) fn check(&self, mode: Mode) -> Result<()> {
        if mode == Mode::Restricted
            || !matches!(
                (
                    self.platform.as_str(),
                    self.arch.as_str(),
                    self.install_type.as_str()
                ),
                ("windows", "x86_64", "windows-setup" | "windows-zip")
                    | ("macos", "arm64" | "x86_64", "macos-app")
                    | ("linux", "x86_64", "linux-appimage")
            )
        {
            return Err(Failure::Disabled);
        }
        if !matches!(self.channel.as_str(), "stable" | "preview" | "dev")
            || self.app_id != format!("io.github.alpenl.iris-next.{}", self.channel)
            || self.repository.eq_ignore_ascii_case("Alpenl/iris")
            || !self
                .repository
                .split_once('/')
                .is_some_and(|(a, b)| segment(a) && segment(b))
        {
            return Err(Failure::Trust);
        }
        Ok(())
    }

    fn allows(&self, raw: &str) -> bool {
        let prefix = format!("https://github.com/{}/releases/download/", self.repository);
        raw.len() <= 1024
            && raw
                .strip_prefix(&prefix)
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(tag, name)| {
                    segment(tag) && segment(name) && !tag.eq_ignore_ascii_case("latest")
                })
            && parse_trusted_update_url(raw, false).is_ok_and(|url| url.as_str() == raw)
    }
}

/// Host configuration, not downloaded values. There is no fallback endpoint.
pub struct Feed<'a> {
    pub policy: Policy,
    pub pinned_url: &'a str,
    pub next_keys: &'a [Digest],
}

pub struct Signed<'a> {
    pub source_url: &'a str,
    pub bytes: &'a [u8],
    pub signature: &'a [u8],
}

/// An in-memory projection of the host's verified release. These types do not
/// define a second JSON schema or reinterpret missing legacy fields.
pub struct Release {
    pub target: Target,
    pub program: Program,
    pub data_format: u32,
    pub full: Package,
    pub delta: Option<Delta>,
}

pub struct Offer {
    release: Release,
    action: Action,
    pub(super) baseline: Pair,
    pub(super) manifest: Digest,
}

pub struct Staged {
    offer: Offer,
    pub(super) source: Source,
}

impl Staged {
    pub(super) fn offer(&self) -> &Offer {
        &self.offer
    }
}

pub(super) fn sha256(bytes: &[u8]) -> Digest {
    let mut out = [0; 32];
    out.copy_from_slice(digest(&SHA256, bytes).as_ref());
    out
}

impl Feed<'_> {
    pub(super) fn configured(&self, target: &Target) -> Result<()> {
        if self.next_keys.is_empty() || self.next_keys.len() > 32 || !target.allows(self.pinned_url)
        {
            return Err(Failure::Trust);
        }
        let legacy = crate::embedded_manifest_keys();
        if self.next_keys.iter().any(|key| legacy.contains(key)) {
            return Err(Failure::Trust);
        }
        Ok(())
    }

    pub(super) fn verify(
        &self,
        target: &Target,
        signed: Signed<'_>,
        decode: impl FnOnce(&[u8]) -> Result<Release>,
        baseline: Pair,
        action: Action,
    ) -> Result<Offer> {
        if signed.bytes.is_empty() || signed.bytes.len() > crate::manifest::MANIFEST_MAX_BYTES {
            return Err(Failure::Trust);
        }
        crate::verify_manifest_signature(self.next_keys, signed.bytes, signed.signature)
            .map_err(|_| Failure::Trust)?;
        if signed.source_url != self.pinned_url || !target.allows(signed.source_url) {
            return Err(Failure::Trust);
        }
        let release = decode(signed.bytes)?;
        let valid = |p: &Package| {
            (1..=crate::apply::MAX_ARCHIVE_BYTES).contains(&p.size)
                && target.allows(&p.url)
                && p.url != self.pinned_url
        };
        if &release.target != target
            || !valid(&release.full)
            || release
                .delta
                .as_ref()
                .is_some_and(|d| !valid(&d.package) || d.package.url == release.full.url)
        {
            return Err(Failure::Trust);
        }
        if release.program.sequence <= baseline.program.sequence
            || release.data_format < baseline.data.format
        {
            return Err(Failure::Replay);
        }
        Ok(Offer {
            release,
            action,
            baseline,
            manifest: sha256(signed.bytes),
        })
    }
}

/// Only a trusted packaging adapter may supply artifacts. These calls cannot
/// replace a running install. Use private immutable files and isolated slots.
pub trait Artifacts: Authorization {
    /// Reserve space for the input, rebuilt program and any profile migration.
    fn reserve(&mut self, target: Program, format: u32, package_bytes: u64) -> Result<()>;
    /// Check the installed tree and signature. A signature error is Trust,
    /// never ChangedBase. A changed baseline can only trigger a full package.
    fn check_base(&mut self, expected: Program) -> Result<()>;
    /// Supply the exact approved URL's bounded artifact via a private,
    /// read-only regular file opened without following links. Reject
    /// unapproved redirects. Never construct an installation path from a URL.
    fn package(&mut self, package: &Package) -> Result<File>;
    /// Rebuild in a new slot and return the measured canonical tree digest.
    fn rebuild(
        &mut self,
        input: &mut File,
        base: Option<Program>,
        target: Program,
    ) -> Result<Digest>;
    fn verify_platform(&mut self, target: Program) -> Result<()>;
}

impl Offer {
    pub fn program(&self) -> Program {
        self.release.program
    }
    pub fn action(&self) -> Action {
        self.action
    }
    pub(super) fn format(&self) -> u32 {
        self.release.data_format
    }
    pub(super) fn target(&self) -> &Target {
        &self.release.target
    }

    pub(super) fn stage(self, store: &mut impl Artifacts, source: Source) -> Result<Staged> {
        let program = self.program();
        store.authorize(program)?;
        let delta = match source {
            Source::Current => self.release.delta.as_ref(),
            Source::Withdrawn(_) => None,
        };
        transfer(
            self.baseline.program,
            &self.release.full,
            delta,
            |package, base| {
                // A withdrawal during a failed delta must also block the
                // ordinary full-package fallback.
                source.check(self.baseline, program, store)?;
                if let Some(expected) = base {
                    store.check_base(expected)?;
                }
                self.build(store, package, base)
            },
        )?;
        store.authorize(program)?;
        store.verify_platform(program)?;
        source.check(self.baseline, program, store)?;
        store.authorize(program)?;
        Ok(Staged {
            offer: self,
            source,
        })
    }

    fn build(
        &self,
        store: &mut impl Artifacts,
        package: &Package,
        base: Option<Program>,
    ) -> Result<()> {
        let target = self.program();
        store.authorize(target)?;
        store.reserve(target, self.format(), package.size)?;
        let mut file = store.package(package)?;
        let (stamp, digest) = hash_file(&mut file, package.size, || store.authorize(target))?;
        if digest != package.sha256 {
            return Err(Failure::DamagedPackage);
        }
        store.authorize(target)?;
        if stamp != FileStamp::from_file(&file, &file.metadata()?)? {
            return Err(Failure::Trust);
        }
        file.rewind()?;
        if let Some(expected) = base {
            store.authorize(expected)?;
        }
        let actual = store.rebuild(&mut file, base, target)?;
        if stamp != FileStamp::from_file(&file, &file.metadata()?)? {
            return Err(Failure::Trust);
        }
        if actual != target.tree {
            return Err(Failure::DamagedPackage);
        }
        Ok(())
    }
}

/// Only reads the supplied handle. The caller checks the digest and the
/// captured revision before using the result.
pub(super) fn hash_file(
    file: &mut File,
    size: u64,
    mut before_chunk: impl FnMut() -> Result<()>,
) -> Result<(FileStamp, Digest)> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != size {
        return Err(Failure::DamagedPackage);
    }
    let stamp = FileStamp::from_file(file, &meta)?;
    file.rewind()?;
    let mut remaining = size;
    let mut buffer = [0; 32 * 1024];
    let mut hash = Context::new(&SHA256);
    while remaining > 0 {
        before_chunk()?;
        let limit = remaining.min(buffer.len() as u64) as usize;
        let n = loop {
            match file.read(&mut buffer[..limit]) {
                Ok(n) => break n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        };
        if n == 0 {
            return Err(Failure::DamagedPackage);
        }
        hash.update(&buffer[..n]);
        remaining -= n as u64;
    }
    let mut digest = [0; 32];
    digest.copy_from_slice(hash.finish().as_ref());
    Ok((stamp, digest))
}
