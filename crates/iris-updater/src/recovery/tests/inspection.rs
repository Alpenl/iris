//! Local fixtures have no install authority, signature, URL or real profile.
use super::*;
use iris_base::{fs_util::FileStamp, text::hex_encode};
use serde_json::{Value, json};

pub(super) fn inspect(root: &Path) -> Result<status::Selection> {
    let t = target();
    status::selector(
        root,
        &t.channel,
        &t.install_type,
        &t.repository,
        Mode::Offline,
    )
}

#[test]
fn inspection_never_initializes_a_missing_control_or_recreates_its_lock() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let root = lab.control();
    assert!(inspect(&root.join("missing")).is_err());
    assert_eq!(inspect(&root), Err(Failure::InvalidRecord));
    assert!(matches!(
        Coordinator::open(&root, target(), Mode::Offline),
        Err(Failure::InvalidRecord)
    ));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    let writer = lab.initialize();
    assert_eq!(inspect(&root), Err(Failure::NotReady));
    assert!(matches!(
        Coordinator::open(&root, target(), Mode::Offline),
        Err(Failure::NotReady)
    ));
    drop(writer);
    let lock = root.join("update-pair.lock");
    let record = root.join("update-pair.json");
    let before = FileStamp::read(&record).unwrap();
    let original_lock = FileStamp::read(&lock).unwrap();
    assert_eq!(inspect(&root).unwrap().sequence, 4);
    assert_eq!(FileStamp::read(&record).unwrap(), before);
    assert_eq!(FileStamp::read(&lock).unwrap(), original_lock);
    fs::remove_file(&lock).unwrap();
    assert_eq!(inspect(&root), Err(Failure::InvalidRecord));
    assert!(matches!(
        Coordinator::open(&root, target(), Mode::Offline),
        Err(Failure::InvalidRecord)
    ));
    assert!(Coordinator::initialize(&root, target(), Mode::Offline, lab.old(), &mut lab).is_err());
    assert!(!lock.exists());
    assert_eq!(FileStamp::read(&record).unwrap(), before);
}

#[test]
fn inspection_rejects_a_wrong_scope_and_uses_the_writers_strict_decoder() {
    let temp = tempfile::tempdir().unwrap();
    let mut lab = Lab::fresh(temp.path());
    let (t, root) = (target(), lab.control());
    drop(lab.initialize());
    for (channel, repo, mode, expected) in [
        ("dev", "fixture/next", Mode::Restricted, Failure::Disabled),
        ("dev", "alpenl/IRIS", Mode::Offline, Failure::Trust),
        (
            "dev",
            "fixture/other",
            Mode::Offline,
            Failure::InvalidRecord,
        ),
        (
            "stable",
            "fixture/next",
            Mode::Offline,
            Failure::InvalidRecord,
        ),
    ] {
        assert_eq!(
            status::selector(&root, channel, &t.install_type, repo, mode),
            Err(expected)
        );
    }
    let record = root.join("update-pair.json");
    let mut bytes = fs::read(&record).unwrap();
    bytes.push(b' ');
    for invalid in [bytes, b"{}".to_vec(), vec![0; 8193]] {
        fs::write(&record, &invalid).unwrap();
        assert!(inspect(&root).is_err() && fs::read(&record).unwrap() == invalid);
    }
}

struct Assembly {
    path: PathBuf,
    player: PathBuf,
    worker: PathBuf,
    seal: PathBuf,
    other_input: PathBuf,
    policy: PathBuf,
    digest: String,
    embedded: Value,
}

fn fixture_file(path: &Path, body: &[u8], executable: bool) {
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(windows)]
    let _ = executable;
}

impl Assembly {
    fn create(directory: &Path) -> Self {
        let t = target();
        let (name, exe, compliance) = match t.platform.as_str() {
            "macos" => (
                "Iris Next Dev.app",
                "Contents/MacOS/iris",
                "Contents/Resources/compliance",
            ),
            "windows" => ("Iris Next Dev", "iris.exe", "compliance"),
            "linux" => (
                "Iris Next Dev.AppDir",
                "usr/bin/iris",
                "usr/share/iris/compliance",
            ),
            _ => panic!("unsupported target"),
        };
        let path = directory.canonicalize().unwrap();
        let root = path.join("payload").join(name);
        let player = root.join(exe);
        let policy = root.join(compliance).join("next-install.json");
        let (install, profile, registration) = match t.platform.as_str() {
            "macos" => (
                "Applications/Iris Next Dev.app",
                "HOME/Library/Application Support/Iris Next Dev",
                "io.github.alpenl.iris-next.dev",
            ),
            "windows" => (
                "EXTRACT/Iris Next Dev",
                "APPDATA/Iris Next Dev",
                "Iris.Next.dev.Media",
            ),
            "linux" => (
                "APPIMAGE_DIR/Iris Next Dev.AppImage",
                "XDG_CONFIG_HOME/io.github.alpenl.iris-next.dev",
                "io.github.alpenl.iris-next.dev.desktop",
            ),
            _ => panic!("unsupported target"),
        };
        fs::create_dir_all(player.parent().unwrap()).unwrap();
        fs::create_dir_all(policy.parent().unwrap()).unwrap();
        let worker = player.with_file_name(if cfg!(windows) {
            "iris-pdf-worker.exe"
        } else {
            "iris-pdf-worker"
        });
        let seal = if cfg!(target_os = "macos") {
            root.join("Contents/Resources/iris-pdf-worker.sha256")
        } else {
            player.with_file_name("iris-pdf-worker.sha256")
        };
        let other_input = policy.with_file_name("LICENSE");
        let worker_bytes = b"independent native worker";
        let worker_pin = format!("{}\n", hex_encode(&sha256(worker_bytes)));
        let mut files = json!({});
        for (file, body, executable) in [
            (&player, FULL, true),
            (&worker, worker_bytes.as_slice(), true),
            (&seal, worker_pin.as_bytes(), false),
            (&other_input, b"notices".as_slice(), false),
        ] {
            fixture_file(file, body, executable);
            let key = file
                .strip_prefix(&root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            files[key] = json!({"size":body.len(),"sha256":hex_encode(&sha256(body)),"executable":executable});
        }
        if cfg!(target_os = "macos") {
            fixture_file(&root.join("Contents/Info.plist"), b"application", false);
            fixture_file(
                &root.join("Contents/Resources/AppIcon.icns"),
                b"icon",
                false,
            );
        } else if cfg!(target_os = "linux") {
            for name in [
                ".DirIcon",
                "io.github.alpenl.iris-next.dev.svg",
                "io.github.alpenl.iris-next.dev.desktop",
            ] {
                fixture_file(&root.join(name), b"platform", false);
            }
            fixture_file(&root.join("AppRun"), b"launcher", true);
        }
        let mut embedded = json!({
            "schema": 1, "version":"0.0.71", "build":31, "commit":"5".repeat(40),
            "identity": {
                "channel":"dev", "platform":t.platform, "arch":t.arch, "install_type":t.install_type,
                "app_id":"io.github.alpenl.iris-next.dev", "root":name, "executable":exe, "compliance":compliance,
                "name":"Iris Next Dev", "install":install, "profile":profile, "registration":registration,
                "portable_profile":"BESIDE/iris-next-dev-data", "portable_default":false, "portable_unwritable":"stop",
                "credential_prefix":"io.github.alpenl.iris-next.dev.vault:", "instance_lock":".iris-next-dev.lock",
                "ipc":"io.github.alpenl.iris-next.dev.player",
                "plugin_activation":"PROFILE/io.github.alpenl.iris-next.dev/activations",
                "system_integration":{"associations":false,"thumbnails":false,"login":false},
                "uninstall":"owned-program-files-only",
                "update_namespace":"io.github.alpenl.iris-next.dev.updates", "update_owner":"unbound",
                "auto_update":false, "manifest_url":null, "trusted_origin":null, "signing_identity":null,
                "legacy_notice":false, "replace_legacy":false, "migration":"explicit-separate-copy",
                "inherit_credentials":false, "inherit_permissions":false
            },
            "files":files
        });
        let input = serde_json::to_vec(&embedded).unwrap();
        let digest = hex_encode(&sha256(&input));
        fs::write(path.join("next-build.json"), input).unwrap();
        embedded.as_object_mut().unwrap().remove("files");
        embedded["stage"] = json!("offline-unsigned");
        embedded["release_eligible"] = json!(false);
        embedded["input_sha256"] = json!(digest);
        fixture_file(&policy, &serde_json::to_vec(&embedded).unwrap(), false);
        Self {
            path,
            player,
            worker,
            seal,
            other_input,
            policy,
            digest,
            embedded,
        }
    }

    fn read(&self) -> Result<status::Installation> {
        status::staged_player(&self.path, &self.digest, Mode::Offline)
    }
}

#[test]
fn a_matching_player_and_build_still_have_no_update_authority() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    let info = a.read().unwrap();
    assert_eq!(info.commit, "5".repeat(40));
    assert_eq!(
        (info.version.as_str(), info.policy),
        ("0.0.71", Policy::Disabled)
    );
    assert_eq!(
        status::installed(&a.player, Mode::Offline).unwrap(),
        Some(info)
    );
    assert_eq!(
        status::installed(&a.player, Mode::Restricted),
        Err(Failure::Disabled)
    );
    assert_eq!(
        status::staged_player(&a.path, &a.digest, Mode::Restricted),
        Err(Failure::Disabled)
    );
    assert_eq!(
        status::staged_player(&a.path, &"1".repeat(64), Mode::Offline),
        Err(Failure::Trust)
    );
    let mut changed = a.embedded.clone();
    changed["build"] = json!(32);
    fs::write(&a.policy, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert_eq!(a.read(), Err(Failure::Trust));
    fs::write(&a.policy, serde_json::to_vec(&a.embedded).unwrap()).unwrap();
    let bad = vec![b'x'; FULL.len()];
    fs::write(&a.player, &bad).unwrap();
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
    assert_eq!(fs::read(&a.player).unwrap(), bad);
    fs::write(&a.player, FULL).unwrap();
    fs::write(a.path.join("next-build.json"), b"{}").unwrap();
    assert_eq!(a.read(), Err(Failure::Trust));
}

#[test]
fn assembly_rejects_an_adjacent_channel_or_extra_file_in_payload() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    let sibling = a.path.join("payload/Iris Next Preview");
    fs::create_dir(&sibling).unwrap();
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
    fs::remove_dir(&sibling).unwrap();
    fs::write(&sibling, b"foreign").unwrap();
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
    assert_eq!(fs::read(sibling).unwrap(), b"foreign");
}

#[test]
fn assembly_rejects_unlisted_or_missing_input_files() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    let extra = a.player.with_file_name("other-runtime");
    fs::write(&extra, b"unlisted").unwrap();
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
    assert_eq!(fs::read(&extra).unwrap(), b"unlisted");
    fs::remove_file(extra).unwrap();
    for file in [&a.other_input, &a.worker, &a.seal] {
        let original = fs::read(file).unwrap();
        fs::write(file, vec![b'x'; original.len()]).unwrap();
        assert_eq!(a.read(), Err(Failure::DamagedPackage));
        fs::write(file, original).unwrap();
        a.read().unwrap();
    }
    fs::remove_file(&a.worker).unwrap();
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
    assert!(!a.worker.exists());
}

#[cfg(unix)]
#[test]
fn assembly_rejects_changed_modes_or_a_link_to_an_external_worker() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    let worker = fs::read(&a.worker).unwrap();
    fixture_file(&a.worker, &worker, false);
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
    fixture_file(&a.worker, &worker, true);
    a.read().unwrap();
    fs::hard_link(&a.worker, a.path.join("external")).unwrap();
    assert_eq!(a.read(), Err(Failure::DamagedPackage));
}

#[test]
fn pinning_an_inconsistent_worker_seal_or_an_external_name_never_admits_the_build() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = Assembly::create(temp.path());
    let seal_file = a.seal.clone();
    let file = a.path.join("next-build.json");
    let original: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let mut repin = |build: Value| {
        let raw = serde_json::to_vec(&build).unwrap();
        a.digest = hex_encode(&sha256(&raw));
        fs::write(&file, raw).unwrap();
        a.embedded["input_sha256"] = json!(a.digest);
        fs::write(&a.policy, serde_json::to_vec(&a.embedded).unwrap()).unwrap();
        assert_eq!(a.read(), Err(Failure::InvalidRecord));
    };
    let mut external = original.clone();
    external["files"]["../outside"] = json!({
        "size":0, "sha256":hex_encode(&sha256(b"")), "executable":false
    });
    repin(external);
    let mut broken = original;
    let (_, seal) = broken["files"]
        .as_object_mut()
        .unwrap()
        .iter_mut()
        .find(|(name, _)| name.ends_with("iris-pdf-worker.sha256"))
        .unwrap();
    let bad_seal = format!("{}\n", "0".repeat(64));
    seal["sha256"] = json!(hex_encode(&sha256(bad_seal.as_bytes())));
    fs::write(&seal_file, &bad_seal).unwrap();
    repin(broken);
    assert_eq!(fs::read_to_string(seal_file).unwrap(), bad_seal);
}

#[test]
fn explicit_open_with_choices_never_enable_system_integration_or_updates() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    for choices in [
        json!(["mp4", "png"]),
        json!(["png", "mp4"]),
        json!(["mp4", "mp4"]),
        json!([]),
    ] {
        let mut data = a.embedded.clone();
        data["identity"]["open_with"] = choices.clone();
        fs::write(&a.policy, serde_json::to_vec(&data).unwrap()).unwrap();
        let result = status::installed(&a.player, Mode::Offline);
        if !cfg!(windows) && choices == json!(["mp4", "png"]) {
            assert_eq!(result.unwrap().unwrap().policy, Policy::Disabled);
        } else {
            assert_eq!(result, Err(Failure::Trust));
        }
    }
}

#[test]
fn local_metadata_cannot_enable_a_feed_claim_trust_or_inherit_permissions() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    for (key, replacement) in [
        ("manifest_url", json!("latest.json")),
        ("trusted_origin", json!("old")),
        ("signing_identity", json!("self")),
        ("legacy_notice", json!(true)),
        ("replace_legacy", json!(true)),
        ("inherit_credentials", json!(true)),
        ("inherit_permissions", json!(true)),
        ("auto_update", json!(true)),
        ("executable", json!("../other")),
        ("update_owner", json!("self")),
        ("arch", json!("other")),
        ("channel", json!("stable")),
        ("install", json!("EXTRACT/Iris")),
        ("profile", json!("APPDATA/Iris")),
        ("portable_profile", json!("BESIDE/portable_data")),
        ("portable_default", json!(true)),
        ("portable_unwritable", json!("fallback")),
        (
            "credential_prefix",
            json!("io.github.alpenl.iris-next.preview.vault:"),
        ),
        ("instance_lock", json!(".iris-next-stable.lock")),
        ("ipc", json!("io.github.alpenl.iris-next.stable.player")),
        ("plugin_activation", json!("PROFILE/legacy/activations")),
        ("registration", json!("Iris.Media")),
        ("uninstall", json!("everything")),
        (
            "system_integration",
            json!({"associations":true, "thumbnails":false, "login":false}),
        ),
        ("open_with", json!(["unknown"])),
        ("alternative_feed", json!("legacy")),
    ] {
        let mut input = a.embedded.clone();
        input["identity"][key] = replacement;
        fs::write(&a.policy, serde_json::to_vec(&input).unwrap()).unwrap();
        assert_eq!(
            status::installed(&a.player, Mode::Offline),
            Err(Failure::Trust),
            "{key}"
        );
    }
    let mut input = a.embedded.clone();
    input["identity"]
        .as_object_mut()
        .unwrap()
        .remove("manifest_url");
    fs::write(&a.policy, serde_json::to_vec(&input).unwrap()).unwrap();
    assert_eq!(
        status::installed(&a.player, Mode::Offline),
        Err(Failure::Trust)
    );
    fs::write(&a.policy, b"{\"schema\":1,\"schema\":1}").unwrap();
    assert_eq!(
        status::installed(&a.player, Mode::Offline),
        Err(Failure::InvalidRecord)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn appimage_runtime_roots_are_not_build_roots_and_extraction_is_manual_only() {
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    let original = a.path.join("payload/Iris Next Dev.AppDir");
    for (name, kind) in [
        (".mount_IrisNex123", "linux-appimage"),
        ("squashfs-root", "linux-extracted"),
    ] {
        let runtime = a.path.join("payload").join(name);
        fs::rename(&original, &runtime).unwrap();
        let player = runtime.join("usr/bin/iris");
        let info = status::installed(&player, Mode::Offline).unwrap().unwrap();
        assert_eq!(info.install_type, kind);
        assert_eq!(info.policy, Policy::Disabled);
        assert!(a.read().is_err());
        fs::rename(&runtime, &original).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn inspection_rejects_linked_directories_and_replaced_players() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let a = Assembly::create(temp.path());
    let other = tempfile::tempdir().unwrap();
    let alias = other.path().canonicalize().unwrap().join("alias");
    symlink(&a.path, &alias).unwrap();
    assert!(status::staged_player(&alias, &a.digest, Mode::Offline).is_err());
    let moved = a.player.with_extension("other");
    fs::rename(&a.player, &moved).unwrap();
    symlink(moved, &a.player).unwrap();
    assert!(a.read().is_err());
}
