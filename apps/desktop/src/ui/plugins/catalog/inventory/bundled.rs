//! Match only the exact embedded archive to the current profile's records.
//! A listing, a matching ID, or a digest supplied by a selection grants nothing.
use super::{InstallError, PluginCenter};
use iris_plugin_host::catalog::bundled::Package;
use std::time::SystemTime;

impl PluginCenter {
    /// Settings and the installer must agree on both the package and its source.
    pub(in crate::ui::plugins) fn bundled_status(
        &self,
        package: &Package,
    ) -> (String, Result<SystemTime, InstallError>, bool) {
        let release = package.check_release(&self.installed.trust);
        let manifest = package.manifest();
        let record = self
            .installed
            .records
            .get(&manifest.id.to_ascii_lowercase());
        let (state, installed) = match record {
            None => ("未安装此包，未授权，未运行".to_owned(), false),
            Some(row)
                if row.selection.id() != manifest.id
                    || row.selection.version() != manifest.version
                    || row.selection.sha256() != package.sha256() =>
            {
                ("同名安装记录对应其他包，未授权，未运行".to_owned(), false)
            }
            Some(row) => {
                if let Some(owner) = &row.owner
                    && self.index.get(owner).is_some()
                    && self.installed.authorized(owner)
                    && release
                        .as_ref()
                        .is_ok_and(|r| &r.source == row.selection.source())
                {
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
                    (
                        format!("已安装，{access}，{}", self.status(owner).label()),
                        true,
                    )
                } else {
                    ("安装记录未通过核验，未授权，未运行".to_owned(), false)
                }
            }
        };
        (state, release.map(|r| r.valid_until), installed)
    }
}

#[cfg(test)]
mod tests;
