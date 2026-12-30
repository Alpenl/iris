//! Headless host. Static discovery never opens a module or creates a session.
//! The desktop supplies the current profile's decisions and available facilities.
pub mod catalog;
pub mod culling;
pub mod grants;
pub mod highlights;
pub mod install;
pub mod jobs;
pub mod manifest;
pub mod runner;
pub mod runtime;
pub mod script;
pub mod session;
pub mod wasm;
pub mod webdav;

pub use iris_api::v2::Capability;
pub use iris_api::{
    BUILTIN_THEME_IDS, FlowDirection, PresetThemeSpec, UiThemeSpec, ViewAction, ViewBinding,
    ViewNode, WorkbenchValidationContext, WorkbenchViewDoc,
};
use iris_api::{
    CommandSpec, PresetSpec, WorkbenchSpec,
    v2::{Manifest, source::SourceDescriptor},
};
pub use iris_core::ProfileMode;
use manifest::{ManifestError, ManifestIndex, Registration, ViewerSurface};
pub use manifest::{PackageEntry, SCRIPT_ENTRY, WASM_ENTRY};
use session::Session;

/// What the current host can provide, independently of what the user permits.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostSupport<'a> {
    pub wasm: bool,
    pub capabilities: &'a [Capability],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    Stale,
    Disabled,
    Missing,
    Runtime,
    Undeclared(Capability),
    Unsupported(Capability),
    NotGranted(Capability),
    SidebarInactive,
}

#[derive(Debug)]
pub struct ResolvedPreset {
    pub spec: PresetSpec,
    pub omitted: Vec<Unavailable>,
}

/// Read-only projection for a single registration in a specific session.
/// Availability here does not authorize execution. Dispatch and completion
/// must check the current scope, grants and operation through the session.
pub struct Contributions<'a> {
    registration: &'a Registration,
    manifest: &'a Manifest,
    session: &'a Session,
    host: HostSupport<'a>,
}

impl ManifestIndex {
    /// Index the same manifest the installer checked, without reopening a path.
    pub fn register_installed(
        &mut self,
        package: &install::InstalledPackage,
    ) -> Result<Registration, ManifestError> {
        self.insert(package.manifest().clone(), Some(package.installation()))
    }

    pub fn resolve<'a>(
        &'a self,
        registration: &'a Registration,
        session: &'a Session,
        host: HostSupport<'a>,
    ) -> Result<Contributions<'a>, Unavailable> {
        let manifest = self.get(registration).ok_or(Unavailable::Stale)?;
        if !session.is_enabled(registration) {
            return Err(Unavailable::Disabled);
        }
        Ok(Contributions {
            registration,
            manifest,
            session,
            host,
        })
    }
}

impl Contributions<'_> {
    fn require(&self, capability: Capability) -> Result<(), Unavailable> {
        if !self.manifest.permissions.contains(&capability) {
            Err(Unavailable::Undeclared(capability))
        } else if !self.host.capabilities.contains(&capability) {
            Err(Unavailable::Unsupported(capability))
        } else if !self.session.allows(self.registration, capability) {
            Err(Unavailable::NotGranted(capability))
        } else {
            Ok(())
        }
    }

    pub fn entry(&self) -> PackageEntry {
        PackageEntry::from_manifest(self.manifest).unwrap_or(PackageEntry::Declarative)
    }

    fn require_entry(&self) -> Result<(), Unavailable> {
        match PackageEntry::from_manifest(self.manifest) {
            Ok(PackageEntry::Declarative) | Err(_) => Err(Unavailable::Missing),
            Ok(PackageEntry::Wasm) => {
                if self.host.wasm {
                    Ok(())
                } else {
                    Err(Unavailable::Runtime)
                }
            }
            Ok(PackageEntry::Script) => Ok(()),
        }
    }

    fn require_wasm_entry(&self) -> Result<(), Unavailable> {
        match PackageEntry::from_manifest(self.manifest) {
            Ok(PackageEntry::Wasm) => {
                if self.host.wasm {
                    Ok(())
                } else {
                    Err(Unavailable::Runtime)
                }
            }
            Ok(PackageEntry::Declarative | PackageEntry::Script) | Err(_) => {
                Err(Unavailable::Missing)
            }
        }
    }

    /// Static layout, icons and auxiliary windows remain discoverable even if
    /// an optional executable contribution in the same package cannot start.
    pub fn workspace(&self) -> Result<&WorkbenchSpec, Unavailable> {
        self.manifest.workbench.as_ref().ok_or(Unavailable::Missing)
    }

    pub fn command(&self, id: &str) -> Result<&CommandSpec, Unavailable> {
        let command = self
            .manifest
            .commands
            .iter()
            .find(|command| command.id == id)
            .ok_or(Unavailable::Missing)?;
        self.require_entry()?;
        Ok(command)
    }

    pub fn source(&self, id: &str) -> Result<&SourceDescriptor, Unavailable> {
        let source = self
            .manifest
            .sources
            .iter()
            .find(|source| source.id == id)
            .ok_or(Unavailable::Missing)?;
        self.require_wasm_entry()?;
        self.require(Capability::MediaSource)?;
        Ok(source)
    }

    pub fn theme(&self) -> Result<&UiThemeSpec, Unavailable> {
        let theme = self.manifest.theme.as_ref().ok_or(Unavailable::Missing)?;
        self.require(Capability::UiTheme)?;
        Ok(theme)
    }

    pub fn viewer(&self, surface: ViewerSurface) -> Result<(), Unavailable> {
        if !surface.supports(self.manifest) {
            return Err(Unavailable::Missing);
        }
        self.require_entry()?;
        self.require(surface.capability())
    }

    /// Project a user-selected preset, preserving harmless layout preferences
    /// while reporting unavailable parts. An exclusive sidebar additionally
    /// needs a visible panel from this registration in the current window.
    pub fn preset(
        &self,
        visible_sidebar: Option<&Registration>,
    ) -> Result<ResolvedPreset, Unavailable> {
        let original = self.manifest.preset.as_ref().ok_or(Unavailable::Missing)?;
        let mut spec = original.clone();
        let mut omitted = Vec::new();
        if let Some(layout) = spec.layout.as_mut() {
            if layout.theme == Some(PresetThemeSpec::SelfTheme)
                && let Err(error) = self.theme()
            {
                layout.theme = None;
                omitted.push(error);
            }
            if layout.exclusive_sidebar == Some(true) {
                let active = self
                    .require_entry()
                    .and_then(|()| self.require(Capability::UiSidebar))
                    .and_then(|()| {
                        if visible_sidebar == Some(self.registration) {
                            Ok(())
                        } else {
                            Err(Unavailable::SidebarInactive)
                        }
                    });
                if let Err(error) = active {
                    layout.exclusive_sidebar = None;
                    omitted.push(error);
                }
            }
        }
        if let Some(id) = spec.open_source_id.as_deref()
            && let Err(error) = self.source(id)
        {
            spec.open_source_id = None;
            omitted.push(error);
        }
        if let Err(error) = self.require(Capability::ControlPlayback) {
            if let Some(layout) = spec.layout.as_mut() {
                layout.always_on_top = None;
            }
            if let Some(playback) = spec.playback.as_mut() {
                playback.speed = None;
                playback.aspect = None;
                playback.volume_boost = None;
                playback.audio_eq_preset = None;
                playback.audio_channels = None;
                playback.deinterlace = None;
                playback.sub_pos = None;
            }
            if original
                .layout
                .as_ref()
                .is_some_and(|layout| layout.always_on_top.is_some())
                || original.playback != spec.playback
            {
                omitted.push(error);
            }
        }
        Ok(ResolvedPreset { spec, omitted })
    }
}
