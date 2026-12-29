//! A local package consists of a single, bounded numeric tensor. The host
//! supplies the independently reviewed identity. No package-provided path,
//! operator, entry point or additional file can enter this service.

use super::{Bytes, Error, Host, Jobs, Visibility, sha256};
use crate::{
    install::{ReleaseVerifier, SelectedRelease},
    manifest::Registration,
};
use iris_api::{is_valid_id, v2::COMMAND_LIMIT, validate_single_line};
use iris_base::{bounded_json, semver::parse_semver};
use iris_core::resource::ResourceId;
use std::sync::Arc;

/// This variant fixes the service, algorithm, feature dimensions, precision,
/// execution device, frame size and sample format. Any change needs a new id.
pub const PCM_LINEAR: &str = "pcm16-16khz-linear-i32-cpu-v1";

/// A decision from trusted local UI or storage, never from the requesting
/// plugin. Source identities include the profile, account and trust scope.
#[derive(Clone, Eq, PartialEq)]
pub struct Approval {
    pub id: String,
    pub version: String,
    pub variant: String,
    pub license: String,
    pub source: ResourceId,
    pub visibility: Visibility,
    pub bytes: usize,
    pub sha256: [u8; 32],
}

pub(super) struct Model {
    pub approval: Approval,
    pub weights: [i32; 3],
    file: Box<[u8]>,
}

impl Model {
    fn bytes(&self) -> usize {
        self.file.len() + size_of_val(&self.weights)
    }
}

#[derive(Clone)]
pub(super) struct Selection {
    pub owner: Registration,
    pub release: SelectedRelease,
    pub model: Arc<Model>,
}

impl Jobs {
    /// Bind to a verified plugin registration. Check the peak memory budget
    /// before staging. A failed update never mutates the prior selection.
    pub fn install(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        owner: &Registration,
        approved: Approval,
        accepted_license: &str,
        file: Bytes<'_>,
    ) -> Result<(), Error> {
        let release = host.current(owner)?;
        if approved.license.trim().is_empty()
            || approved.license.trim() != approved.license
            || validate_single_line(&approved.license, 256).is_err()
            || accepted_license != approved.license
        {
            return Err(Error::License);
        }
        if approved.source != file.id
            || file.id.profile != self.profile
            || approved.visibility != file.visibility
        {
            return Err(Error::Denied);
        }
        let version = parse_semver(&approved.version).ok_or(Error::Incompatible)?;
        if approved.variant != PCM_LINEAR
            || !is_valid_id(&approved.id)
            || version.to_string() != approved.version
        {
            return Err(Error::Incompatible);
        }
        file.check(256)?;
        if file.data.len() != approved.bytes || sha256(file.data) != approved.sha256 {
            return Err(Error::Digest);
        }
        self.reap_stopped();
        let previous = self
            .selected
            .iter()
            .position(|s| s.owner.id() == owner.id());
        if let Some(index) = previous {
            let old = &self.selected[index];
            let prior = &old.model.approval;
            if old.owner != *owner
                || !old.release.same_selection(&release)
                || approved.id != prior.id
                || approved.visibility != prior.visibility
                || approved.source.source != prior.source.source
                || approved.source.account != prior.source.account
                || (approved != *prior && Some(version) <= parse_semver(&prior.version))
            {
                return Err(Error::Changed);
            }
            if approved == *prior {
                return Ok(());
            }
        } else if self.selected.len() >= COMMAND_LIMIT {
            return Err(Error::Budget);
        }
        let shared = self
            .models()
            .find(|m| approved.visibility == Visibility::PublicReadOnly && m.approval == approved);
        let model = if let Some(existing) = shared {
            Arc::clone(existing)
        } else {
            let peak = approved.bytes * 2 + size_of::<[i32; 3]>();
            self.reserve(peak)?;
            let weights =
                bounded_json::decode_exact(file.data, 256).map_err(|_| Error::Incompatible)?;
            Arc::new(Model {
                approval: approved,
                weights,
                file: file.data.into(),
            })
        };
        let next = Selection {
            owner: owner.clone(),
            release,
            model,
        };
        if let Some(index) = previous {
            self.selected[index] = next;
        } else {
            self.selected.push(next);
        }
        Ok(())
    }

    fn models(&self) -> impl Iterator<Item = &Arc<Model>> {
        self.selected
            .iter()
            .map(|s| &s.model)
            .chain(self.work.iter().map(|w| &w.selection.model))
    }

    /// Payload budget, including old versions still in use and per-job PCM.
    /// Shared immutable allocations are counted once by identity.
    fn retained(&self, excluding: Option<&Registration>) -> usize {
        let mut observed = Vec::new();
        let weights = self
            .selected
            .iter()
            .chain(self.work.iter().map(|w| &w.selection))
            .filter(|s| Some(&s.owner) != excluding)
            .map(|s| &s.model)
            .filter(|model| {
                let ptr = Arc::as_ptr(model);
                if observed.contains(&ptr) {
                    return false;
                }
                observed.push(ptr);
                true
            })
            .map(|model| model.bytes())
            .sum::<usize>();
        weights
            + self
                .work
                .iter()
                .filter(|w| Some(&w.selection.owner) != excluding)
                .map(|w| w.pcm.len())
                .sum::<usize>()
    }

    pub fn bytes_in_use(&self) -> usize {
        self.retained(None)
    }

    pub fn reclaimable(&self, owner: &Registration) -> usize {
        self.bytes_in_use() - self.retained(Some(owner))
    }

    /// Call on uninstall or withdrawal of this owner's model entitlement.
    pub fn uninstall(&mut self, owner: &Registration) -> usize {
        let before = self.bytes_in_use();
        self.work.retain(|w| w.selection.owner != *owner);
        self.selected.retain(|s| s.owner != *owner);
        before - self.bytes_in_use()
    }
}
