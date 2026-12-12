// Appended to a temporary copy of the *previous release's* manifest.rs by verify_upgrade.py.
// No production visibility changes, network access, real profile or installer are needed.
#[cfg(test)]
mod release_compatibility {
    use super::*;
    use crate::delta::{DeltaReconstructExpectation, reconstruct_from_delta_zip};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::{env, fs};

    fn config(slug: &str, temp: &Path) -> UpdaterConfig {
        let app_dir = temp.join("base/Iris");
        let exe_path = app_dir.join("iris.exe");
        let (platform, target) = match slug {
            "macos-arm64" | "macos-x86_64" => (
                if slug == "macos-arm64" {
                    PlatformTarget::MacosArm64
                } else {
                    PlatformTarget::MacosX86_64
                },
                InstallTargetKind::MacAppBundle {
                    app_bundle: temp.join("base/Iris.app"),
                },
            ),
            "windows-x86_64" => (
                PlatformTarget::WindowsX86_64,
                InstallTargetKind::WindowsPortableDir { app_dir, exe_path },
            ),
            "inno" => (
                PlatformTarget::WindowsX86_64,
                InstallTargetKind::WindowsInnoInstaller { app_dir, exe_path },
            ),
            _ => panic!("unknown target"),
        };
        UpdaterConfig {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            latest_json_url: DEFAULT_LATEST_JSON_URL.to_owned(),
            github_api_latest_url: DEFAULT_GITHUB_API_LATEST_URL.to_owned(),
            updates_root: Some(temp.join("updates")),
            install_target: target,
            platform_target: Some(platform),
            allow_loopback_http: false,
            manifest_keys: crate::embedded_manifest_keys(),
        }
    }

    fn digest(path: &Path) -> Result<String> {
        let bytes = fs::read(path).with_context(|| path.display().to_string())?;
        Ok(crate::delta::hex_encode(
            ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref(),
        ))
    }

    fn manifest(cfg: &UpdaterConfig, dir: &Path, version: &str) -> Result<ReleaseUpdateInfo> {
        let raw = fs::read(dir.join("latest.json"))?;
        let sig = fs::read(dir.join("latest.json.sig"))?;
        verify_manifest_signature(&cfg.manifest_keys, &raw, &sig)?;
        let tampered = [raw.as_slice(), b" "].concat();
        assert!(verify_manifest_signature(&cfg.manifest_keys, &tampered, &sig).is_err());
        let unsigned = parse_manifest_release_info(cfg, &raw, false)?;
        assert!(unsigned.asset.is_none() && unsigned.delta.is_none());
        let info = parse_manifest_release_info(cfg, &raw, true)?;
        assert_eq!(info.version, version);
        assert_eq!(info.tag, format!("v{version}"));
        Ok(info)
    }

    fn full_asset(info: &ReleaseUpdateInfo, dir: &Path, slug: &str) -> Result<PathBuf> {
        let asset = info.asset.as_ref().context("no trusted full update")?;
        let suffix = if slug == "inno" {
            "windows-x86_64-setup.exe".to_owned()
        } else {
            format!("{slug}.zip")
        };
        assert_eq!(asset.name, format!("Iris-{}-{suffix}", info.version));
        // asset.signed denotes a legacy "-release" filename, not manifest trust.
        let expected = match slug {
            "inno" => TargetAssetKind::WindowsSetupExe,
            "windows-x86_64" => TargetAssetKind::WindowsPortableZip,
            _ => TargetAssetKind::MacAppZip,
        };
        assert_eq!(asset.kind, expected);
        let path = dir.join(&asset.name);
        assert_eq!(Some(path.metadata()?.len()), asset.size);
        assert_eq!(digest(&path)?, asset.sha256);
        Ok(path)
    }

    // Compare the actual files written by the prior client, independently of the
    // delta manifest's own list of expected files. Empty directories are immaterial.
    fn files(root: &Path, dir: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                files(root, &path, paths)?;
            } else {
                assert!(kind.is_file() || kind.is_symlink());
                paths.insert(path.strip_prefix(root)?.to_owned());
            }
        }
        Ok(())
    }

    fn inventory(root: &Path) -> Result<BTreeSet<PathBuf>> {
        let mut paths = BTreeSet::new();
        files(root, root, &mut paths)?;
        assert!(!paths.is_empty());
        Ok(paths)
    }

    fn compare(
        base: &Path,
        full: &Path,
        rebuilt: &Path,
        deleted: Vec<String>,
        mac: bool,
    ) -> Result<usize> {
        let paths = inventory(full)?;
        assert_eq!(inventory(rebuilt)?, paths);
        let removed = inventory(base)?
            .difference(&paths)
            .filter(|p| !base.join(p).is_symlink())
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(deleted.len(), removed.len());
        assert_eq!(
            deleted
                .into_iter()
                .map(PathBuf::from)
                .collect::<BTreeSet<_>>(),
            removed
        );
        for path in &paths {
            let a = full.join(path);
            let b = rebuilt.join(path);
            assert_eq!(a.is_symlink(), b.is_symlink(), "{path:?}");
            if a.is_symlink() {
                assert_eq!(fs::read_link(&a)?, fs::read_link(&b)?, "{path:?}");
            } else {
                assert_eq!(digest(&a)?, digest(&b)?, "{path:?}");
                #[cfg(unix)]
                if mac {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(
                        a.metadata()?.permissions().mode() & 0o111,
                        b.metadata()?.permissions().mode() & 0o111,
                        "{path:?}"
                    );
                }
            }
        }
        Ok(paths.len())
    }

    #[test]
    fn apply_previous_update() -> Result<()> {
        let prior = PathBuf::from(env::var("IRIS_PRIOR_ASSETS")?);
        let assets = PathBuf::from(env::var("IRIS_TARGET_ASSETS")?);
        let scratch = PathBuf::from(env::var("IRIS_UPGRADE_TEMP")?);
        let version = env::var("IRIS_TARGET_VERSION")?;
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(assets.join("latest.json"))?)?;
        let mut results = Vec::new();
        for slug in ["macos-arm64", "macos-x86_64", "windows-x86_64", "inno"] {
            let temp = scratch.join(slug);
            fs::create_dir(&temp)?;
            let cfg = config(slug, &temp);
            assert_eq!(cfg.current_version, env::var("IRIS_PRIOR_VERSION")?);
            if slug == "inno" {
                // The real client probes writability. A missing or protected app
                // directory must select the setup executable even with a patch.
                let fallback = manifest(&cfg, &assets, &version)?;
                assert!(fallback.delta.is_none());
                assert_eq!(
                    fallback.asset.unwrap().kind,
                    TargetAssetKind::WindowsSetupExe
                );
                fs::create_dir_all(temp.join("base/Iris"))?;
            }
            let info = manifest(&cfg, &assets, &version)?;
            let zip = full_asset(&info, &assets, slug)?;
            let platform = cfg.platform_target.unwrap().slug();
            let rows = doc["deltas"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["platform"] == platform)
                .collect::<Vec<_>>();
            assert!(rows.len() <= 1);
            let available = rows
                .first()
                .is_some_and(|d| slug != "inno" || d["inno_compatible"] == true);
            assert_eq!(
                info.delta.is_some(),
                available,
                "{slug} selected the wrong update"
            );
            let mut files_checked = None;
            if slug != "inno" {
                let old = manifest(&cfg, &prior, &cfg.current_version)?;
                let base_zip = full_asset(&old, &prior, slug)?;
                let mac = slug.starts_with("macos");
                let root = if mac { "Iris.app" } else { "Iris" };
                for (dir, archive) in [("base", base_zip), ("full", zip)] {
                    let unpack = temp.join(dir);
                    fs::create_dir(&unpack)?;
                    crate::apply::extract_zip_pure_rust(&archive, &unpack)?;
                    assert!(unpack.join(root).is_dir());
                }
                if let Some(d) = &info.delta {
                    assert_eq!(d.from_version, cfg.current_version);
                    assert_eq!(d.platform, platform);
                    assert_eq!(
                        d.target_kind,
                        if mac {
                            DeltaTargetKind::MacAppZip
                        } else {
                            DeltaTargetKind::WindowsDir
                        }
                    );
                    assert_eq!(
                        d.name,
                        format!(
                            "Iris-{}-to-{version}-{platform}.delta.zip",
                            cfg.current_version
                        )
                    );
                    let delta = assets.join(&d.name);
                    assert_eq!(delta.metadata()?.len(), d.size);
                    assert_eq!(digest(&delta)?, d.sha256);
                    let base = temp.join("base").join(root);
                    let rebuilt = temp.join("reconstructed");
                    let deleted = reconstruct_from_delta_zip(
                        &delta,
                        &base,
                        &rebuilt,
                        &DeltaReconstructExpectation {
                            from_version: &cfg.current_version,
                            to_version: &version,
                            platform,
                            root_dir: root,
                            target_tree_sha256: &d.target_tree_sha256,
                        },
                    )?;
                    files_checked = Some(compare(
                        &base,
                        &temp.join("full").join(root),
                        &rebuilt.join(root),
                        deleted,
                        mac,
                    )?);
                }
            } else if let Some(d) = &info.delta {
                assert!(d.inno_compatible);
                assert_eq!(d.from_version, cfg.current_version);
                assert_eq!(d.name, rows[0]["name"]);
            }
            results.push(serde_json::json!({
                "target":slug, "full":info.asset.unwrap().name,
                "delta":info.delta.map(|d| d.name), "compared_files":files_checked,
            }));
            fs::remove_dir_all(temp)?;
        }
        println!("IRIS_UPGRADE_OK {}", serde_json::to_string(&results)?);
        Ok(())
    }
}
