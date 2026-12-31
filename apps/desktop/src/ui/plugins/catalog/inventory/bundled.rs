//! Match only the exact embedded archive to the current profile's records.
//! A listing, a matching ID, or a digest supplied by a selection grants nothing.
use super::{InstallError, PluginCenter};
use iris_plugin_host::catalog::bundled::Package;
use std::time::SystemTime;

impl PluginCenter {
    /// Called after finish_offline has revalidated the window, profile and
    /// snapshot. Hand the page only a description of the state at inspection.
    pub(in crate::ui::plugins) fn bundled_status(
        &self,
        package: &Package,
    ) -> (String, Result<SystemTime, InstallError>) {
        let release = package.check_release(&self.installed.trust);
        let manifest = package.manifest();
        let record = self
            .installed
            .records
            .get(&manifest.id.to_ascii_lowercase());
        let state = match record {
            None => "未安装此包，未授权，未运行".to_owned(),
            Some(row)
                if row.selection.id() != manifest.id
                    || row.selection.version() != manifest.version
                    || row.selection.sha256() != package.sha256() =>
            {
                "同名安装记录对应其他包，未授权，未运行".to_owned()
            }
            Some(row) => {
                if let Some(owner) = &row.owner
                    && self.index.get(owner).is_some()
                {
                    let installation = if release
                        .as_ref()
                        .is_ok_and(|r| &r.source == row.selection.source())
                    {
                        "已安装"
                    } else {
                        "安装记录未通过核验"
                    };
                    let granted = manifest
                        .permissions
                        .iter()
                        .filter(|&&permission| self.grant(owner, permission).granted())
                        .count();
                    let access = if granted == 0 {
                        "未授权".to_owned()
                    } else {
                        format!("已授权 {granted} 项")
                    };
                    format!("{installation}，{access}，{}", self.status(owner).label())
                } else {
                    "安装记录未通过核验，未授权，未运行".to_owned()
                }
            }
        };
        (state, release.map(|r| r.valid_until))
    }

    pub(in crate::ui::plugins) fn has_installed_bundle(&self, package: &Package) -> bool {
        let manifest = package.manifest();
        self.installed
            .records
            .get(&manifest.id.to_ascii_lowercase())
            .is_some_and(|row| {
                row.selection.id() == manifest.id
                    && row.selection.version() == manifest.version
                    && row.selection.sha256() == package.sha256()
            })
    }
}

#[cfg(test)]
mod tests;
