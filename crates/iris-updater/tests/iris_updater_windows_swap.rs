//! End-to-end integration tests for the native Rust Windows swap helper (`iris-updater.exe`).
//!
//! Runs the compiled `iris-updater.exe` binary (`CARGO_BIN_EXE_iris-updater`) without
//! invoking `powershell.exe`.
#![cfg(windows)]

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use iris_updater::{
    RelaunchError, StagedUpdate, TargetAssetKind, WINDOWS_SWAP_HELPER_EXE, cleanup_stale_updates,
    spawn_windows_swap_helper_with_pid, windows_swap_command,
};

static WINDOWS_SWAP_TEST_LOCK: Mutex<()> = Mutex::new(());
static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

fn lock_windows_swap_tests() -> std::sync::MutexGuard<'static, ()> {
    WINDOWS_SWAP_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn helper_bin_path() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_iris-updater"))
}

fn write_tree(root: &Path, files: &[(&str, &str)]) {
    for &(rel, body) in files {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, body).unwrap();
    }
}

fn assert_tree(root: &Path, files: &[(&str, &str)]) {
    for &(rel, expected) in files {
        assert_eq!(
            fs::read_to_string(root.join(rel)).unwrap(),
            expected,
            "{rel}"
        );
    }
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "iris-updater-win-swap-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct WindowsSwapFixture {
    _dir: TestDir,
    app: PathBuf,
    staged: StagedUpdate,
    relaunch: PathBuf,
    marker: PathBuf,
    args: PathBuf,
}

impl WindowsSwapFixture {
    fn new(inno: bool) -> Self {
        Self::with_app_name(inno, "install with spaces")
    }

    fn with_app_name(inno: bool, app_name: &str) -> Self {
        let dir = TestDir::new("swap");
        let (app, stage) = (dir.join(app_name), dir.join("updates/v1"));
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("ready.json"), "ready").unwrap();
        let (marker, relaunch, args) = (
            dir.join("restarted"),
            dir.join("relaunch.cmd"),
            dir.join("installer-args"),
        );
        fs::write(
            &relaunch,
            format!("@echo off\r\n>\"{}\" echo(ok\r\n", marker.display()),
        )
        .unwrap();
        let payload = if inno {
            stage.join("setup.cmd")
        } else {
            stage.join("extracted/Iris")
        };
        if !inno {
            fs::create_dir_all(&payload).unwrap();
        }
        let staged = StagedUpdate {
            version: "1.0.0".into(),
            kind: if inno {
                TargetAssetKind::WindowsSetupExe
            } else {
                TargetAssetKind::WindowsPortableZip
            },
            staging_dir: stage,
            payload_path: payload,
            payload_sha256: "0".repeat(64),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
            macos_signing_requirement: None,
        };
        Self {
            _dir: dir,
            app,
            staged,
            relaunch,
            marker,
            args,
        }
    }

    fn install_helper_in_app_dir(&self) {
        fs::copy(helper_bin_path(), self.app.join(WINDOWS_SWAP_HELPER_EXE)).unwrap();
    }

    fn set_deletions(&mut self, paths: &[&str]) {
        self.staged.deleted_rel_paths = paths.iter().map(|s| (*s).to_owned()).collect();
        let mut body = paths.join("\n");
        body.push('\n');
        fs::write(self.staged.staging_dir.join("delete-list.txt"), body).unwrap();
    }

    fn run(&self, mode: &str, pid: u32) -> Output {
        windows_swap_command(
            helper_bin_path(),
            mode,
            &self.app,
            &self.relaunch,
            &self.staged,
            pid,
            3,
        )
        .unwrap()
        .output()
        .unwrap()
    }

    fn run_expect(&self, mode: &str, pid: u32, code: i32) -> Output {
        let out = self.run(mode, pid);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn spawn_and_wait(&self, mode: &str) -> (PathBuf, Option<i32>, String) {
        let (log_path, mut helper) = spawn_windows_swap_helper_with_pid(
            mode,
            &self.app,
            &self.relaunch,
            &self.staged,
            999_999_999,
            3,
        )
        .unwrap();
        let status = helper.wait().unwrap();
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        (log_path, status.code(), log)
    }

    fn assert_restarted(&self, expected: bool) {
        if expected {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !self.marker.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
        } else {
            std::thread::sleep(Duration::from_millis(500));
        }
        assert_eq!(self.marker.exists(), expected);
    }
}

#[test]
fn helper_without_apply_swap_flag_exits_nonzero_without_modifying_files() {
    let output = Command::new(helper_bin_path()).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--apply-swap"));
}

#[test]
fn windows_portable_swap_aborts_when_old_process_lives() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    write_tree(&fixture.app, &[("keep.dll", "keep"), ("iris.exe", "old")]);
    write_tree(&fixture.staged.payload_path, &[("iris.exe", "new")]);
    let child = ChildGuard(
        Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let output = fixture.run_expect("portable", child.0.id(), 2);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&child.0.id().to_string()), "{stderr}");
    assert_tree(&fixture.app, &[("keep.dll", "keep"), ("iris.exe", "old")]);
    assert!(fixture.staged.payload_path.join("iris.exe").is_file());
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_inno_failure_preserves_staging_and_does_not_restart() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    fs::write(&fixture.staged.payload_path, "@echo off\r\nexit 3\r\n").unwrap();
    let output = fixture.run_expect("inno", 999_999_999, 3);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("exit code 3"), "{stderr}");
    assert!(fixture.staged.staging_dir.is_dir() && fixture.staged.payload_path.is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_inno_success_quotes_destination_cleans_staging_and_restarts() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    fs::write(
        &fixture.staged.payload_path,
        format!(
            "@echo off\r\n>\"{}\" echo(%*\r\nexit 0\r\n",
            fixture.args.display()
        ),
    )
    .unwrap();
    fixture.run_expect("inno", 999_999_999, 0);
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);
    let args = fs::read_to_string(&fixture.args).unwrap();
    assert!(
        args.contains(&format!("/DIR=\"{}\"", fixture.app.display())),
        "{args}"
    );
}

#[test]
fn windows_portable_success_replaces_files_cleans_staging_and_restarts() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    write_tree(&fixture.app, &[("iris.exe", "old"), ("old.dll", "old dll")]);
    write_tree(
        &fixture.staged.payload_path,
        &[("iris.exe", "new"), ("new.dll", "new dll")],
    );
    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    write_tree(
        updates_root,
        &[
            ("v0.9/extracted/Iris/iris.exe", "stale"),
            ("old-package.zip.part", "stale"),
            (".old-package.zip.part", "stale"),
            ("swap.log", "keep audit"),
        ],
    );

    fixture.run_expect("portable", 999_999_999, 0);
    assert_tree(&fixture.app, &[("iris.exe", "new"), ("new.dll", "new dll")]);
    assert!(!fixture.app.join("old.dll").exists());
    for gone in [
        &fixture.staged.staging_dir,
        &updates_root.join("v0.9"),
        &updates_root.join("old-package.zip.part"),
        &updates_root.join(".old-package.zip.part"),
    ] {
        assert!(!gone.exists(), "{}", gone.display());
    }
    assert_eq!(
        fs::read_to_string(updates_root.join("swap.log")).unwrap(),
        "keep audit"
    );
    fixture.assert_restarted(true);
}

#[test]
fn windows_portable_failure_restores_backup_and_preserves_staging() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    write_tree(&fixture.app, &[("iris.exe", "old"), ("old.dll", "old dll")]);
    fs::remove_dir_all(&fixture.staged.payload_path).unwrap();
    fixture.run_expect("portable", 999_999_999, 1);
    assert_tree(&fixture.app, &[("iris.exe", "old"), ("old.dll", "old dll")]);
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_portable_swap_handles_brackets_and_nested_dirs_on_apply_and_rollback() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::with_app_name(false, "install [Media] dir");
    let old_files = [
        ("iris.exe", "old"),
        ("old.dll", "old dll"),
        ("Resources/Plugins/guide.wasm", "old wasm"),
    ];
    let new_files = [
        ("iris.exe", "new"),
        ("new.dll", "new dll"),
        ("Resources/Plugins/guide.wasm", "new wasm"),
    ];
    write_tree(&fixture.app, &old_files);
    write_tree(&fixture.staged.payload_path, &new_files);

    fixture.run_expect("portable", 999_999_999, 0);
    assert_tree(&fixture.app, &new_files);
    assert!(
        !fixture.app.join("old.dll").exists() && !fixture.app.join("Resources/Resources").exists()
    );
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);

    let rb = WindowsSwapFixture::with_app_name(false, "rollback [Media] dir");
    write_tree(&rb.app, &old_files);
    fs::remove_dir_all(&rb.staged.payload_path).unwrap();

    rb.run_expect("portable", 999_999_999, 1);
    assert_tree(&rb.app, &old_files);
    assert!(rb.staged.staging_dir.join("ready.json").is_file());
    rb.assert_restarted(false);
}

#[test]
fn windows_dir_delta_swaps_subdirs_atomically_and_rolls_back_on_locked_file() {
    let _serial = lock_windows_swap_tests();

    let mut fixture = WindowsSwapFixture::new(false);
    write_tree(
        &fixture.app,
        &[
            ("iris.exe", "old-exe"),
            ("unins000.exe", "uninstaller"),
            ("compliance/rust-licenses/old-crate/LICENSE", "old-license"),
            ("compliance/rust-licenses/keep-crate/LICENSE", "old-keep"),
        ],
    );
    write_tree(
        &fixture.staged.payload_path,
        &[
            ("iris.exe", "new-exe"),
            ("compliance/rust-licenses/keep-crate/LICENSE", "new-keep"),
            ("compliance/rust-licenses/new-crate/LICENSE", "new-license"),
        ],
    );
    fixture.set_deletions(&["compliance/rust-licenses/old-crate/LICENSE"]);

    let output = fixture.run("dir_delta", 999_999_999);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("Payload swap completed"), "stdout={stdout}");
    assert_tree(
        &fixture.app,
        &[
            ("iris.exe", "new-exe"),
            ("unins000.exe", "uninstaller"),
            ("compliance/rust-licenses/keep-crate/LICENSE", "new-keep"),
            ("compliance/rust-licenses/new-crate/LICENSE", "new-license"),
        ],
    );
    assert!(
        !fixture
            .app
            .join("compliance/rust-licenses/old-crate/LICENSE")
            .exists()
    );
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);

    let empty = WindowsSwapFixture::new(false);
    fs::write(
        empty.staged.staging_dir.join("delete-list.txt"),
        "keep.dll\n",
    )
    .unwrap();
    write_tree(&empty.app, &[("keep.dll", "keep")]);
    write_tree(&empty.staged.payload_path, &[("iris.exe", "new")]);
    assert!(empty.run("dir_delta", 999_999_999).status.success());
    assert!(empty.app.join("keep.dll").is_file());

    let mut changed = WindowsSwapFixture::new(false);
    changed.staged.deleted_rel_paths = vec!["old.dll".into()];
    write_tree(&changed.app, &[("new.dll", "keep")]);
    fs::write(
        changed.staged.staging_dir.join("delete-list.txt"),
        "new.dll\n",
    )
    .unwrap();
    write_tree(&changed.staged.payload_path, &[("iris.exe", "new")]);
    assert!(!changed.run("dir_delta", 999_999_999).status.success());
    assert!(changed.app.join("new.dll").is_file() && !changed.app.join("iris.exe").exists());

    let mut rb = WindowsSwapFixture::new(false);
    write_tree(
        &rb.app,
        &[
            ("iris.exe", "old-exe"),
            ("compliance/rust-licenses/old-crate/LICENSE", "old-license"),
        ],
    );
    write_tree(
        &rb.staged.payload_path,
        &[
            ("iris.exe", "new-exe"),
            ("compliance/rust-licenses/new-crate/LICENSE", "new-license"),
        ],
    );
    rb.set_deletions(&["compliance/rust-licenses/old-crate/LICENSE"]);

    let lock_handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(rb.app.join("iris.exe"))
        .unwrap();
    let rb_out = rb.run("dir_delta", 999_999_999);
    drop(lock_handle);

    assert_eq!(
        rb_out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&rb_out.stderr)
    );
    assert_tree(
        &rb.app,
        &[
            ("iris.exe", "old-exe"),
            ("compliance/rust-licenses/old-crate/LICENSE", "old-license"),
        ],
    );
    assert!(
        !rb.app
            .join("compliance/rust-licenses/new-crate/LICENSE")
            .exists()
    );
    assert_tree(
        &rb.staged.payload_path,
        &[
            ("iris.exe", "new-exe"),
            ("compliance/rust-licenses/new-crate/LICENSE", "new-license"),
        ],
    );
    assert!(rb.staged.staging_dir.join("ready.json").is_file());
    rb.assert_restarted(false);
}

fn assert_only_swap_log_remains(updates_root: &Path) {
    cleanup_stale_updates(updates_root, "1.0.0");
    let remaining: Vec<_> = fs::read_dir(updates_root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining, vec!["swap.log"]);
}

#[test]
fn windows_spawn_helper_executes_with_production_creation_flags_and_logs() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    fixture.install_helper_in_app_dir();
    fs::write(
        &fixture.staged.payload_path,
        format!(
            "@echo off\r\n>\"{}\" echo(%*\r\nexit 0\r\n",
            fixture.args.display()
        ),
    )
    .unwrap();
    let (_, code, log) = fixture.spawn_and_wait("inno");
    assert_eq!(code, Some(0), "swap.log={log:?}");
    fixture.assert_restarted(true);
    assert!(
        log.contains("Inno installer exited with code: 0")
            && log.contains("Relaunching updated application:")
            && !fixture.staged.staging_dir.exists(),
        "swap.log={log:?}"
    );
    assert!(
        fs::read_to_string(&fixture.args)
            .unwrap()
            .contains(&format!("/DIR=\"{}\"", fixture.app.display()))
    );
    assert_only_swap_log_remains(fixture.staged.staging_dir.parent().unwrap());
}

#[test]
fn windows_spawn_helper_replaces_installed_helper_exe_in_place() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    fixture.install_helper_in_app_dir();
    write_tree(&fixture.app, &[("iris.exe", "old-iris")]);
    write_tree(&fixture.staged.payload_path, &[("iris.exe", "new-iris")]);
    fs::write(
        fixture.staged.payload_path.join(WINDOWS_SWAP_HELPER_EXE),
        b"MZ-new-helper-payload",
    )
    .unwrap();

    let (_, code, log) = fixture.spawn_and_wait("portable");
    assert_eq!(code, Some(0), "swap.log={log:?}");
    assert_tree(&fixture.app, &[("iris.exe", "new-iris")]);
    assert_eq!(
        fs::read(fixture.app.join(WINDOWS_SWAP_HELPER_EXE)).unwrap(),
        b"MZ-new-helper-payload"
    );
    fixture.assert_restarted(true);
    assert_only_swap_log_remains(fixture.staged.staging_dir.parent().unwrap());
}

#[test]
fn windows_spawn_helper_writes_stderr_to_truncated_swap_log_on_failure() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    fixture.install_helper_in_app_dir();
    let log_path = fixture
        .staged
        .staging_dir
        .parent()
        .unwrap()
        .join("swap.log");
    fs::write(&log_path, "previous log sentinel").unwrap();
    fs::write(&fixture.staged.payload_path, "@echo off\r\nexit 3\r\n").unwrap();
    let (returned_log, code, log) = fixture.spawn_and_wait("inno");
    assert_eq!(
        (returned_log, code),
        (log_path, Some(3)),
        "swap.log={log:?}"
    );
    assert!(
        log.contains("Inno installer failed with exit code 3")
            && !log.contains("previous log sentinel")
    );
    assert!(fixture.staged.staging_dir.is_dir() && fixture.staged.payload_path.is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_spawn_helper_fails_closed_when_helper_exe_missing_or_corrupt() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    for write_bad in [false, true] {
        if write_bad {
            fs::write(fixture.app.join(WINDOWS_SWAP_HELPER_EXE), b"not-a-pe").unwrap();
        }
        let err = spawn_windows_swap_helper_with_pid(
            "portable",
            &fixture.app,
            &fixture.relaunch,
            &fixture.staged,
            999_999_999,
            3,
        )
        .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<RelaunchError>(),
            Some(RelaunchError::SpawnWindowsHelperFailed(_))
        ));
    }
}

#[test]
fn windows_immediate_startup_error_rolls_back_even_when_shell_launch_succeeds() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    let old_files = [("iris.exe", "old-exe"), ("unins000.exe", "uninstaller")];
    let new_files = [("iris.exe", "new-exe"), ("new.dll", "new-dll")];
    write_tree(&fixture.app, &old_files);
    write_tree(&fixture.staged.payload_path, &new_files);
    // The desktop main returns ExitCode::FAILURE on a startup error.
    fs::write(&fixture.relaunch, "@echo off\r\nexit 1\r\n").unwrap();

    let out = fixture.run_expect("dir_delta", 999_999_999, 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("0x00000001"), "{stderr}");
    assert_tree(&fixture.app, &old_files);
    assert!(!fixture.app.join("new.dll").exists());
    assert_tree(&fixture.staged.payload_path, &new_files);
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
}

#[test]
fn windows_portable_relaunch_failure_rolls_back_to_previous_version_and_restores_staging() {
    let _serial = lock_windows_swap_tests();
    let mut fixture = WindowsSwapFixture::new(false);
    let old_files = [
        ("iris.exe", "old-exe"),
        ("old.dll", "old-dll"),
        ("Resources/Plugins/guide.wasm", "old-wasm"),
    ];
    let new_files = [
        ("iris.exe", "new-exe"),
        ("new.dll", "new-dll"),
        ("Resources/Plugins/guide.wasm", "new-wasm"),
    ];
    write_tree(&fixture.app, &old_files);
    write_tree(&fixture.staged.payload_path, &new_files);
    // Point relaunch target to a nonexistent executable so `ShellExecuteExW` fails.
    fixture.relaunch = fixture.app.join("missing-relaunch-target.exe");

    let out = fixture.run_expect("portable", 999_999_999, 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Update relaunch failed"), "{stderr}");
    assert_tree(&fixture.app, &old_files);
    assert!(!fixture.app.join("new.dll").exists());
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    assert_tree(&fixture.staged.payload_path, &new_files);

    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    for entry in fs::read_dir(updates_root).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(".iris-backup-") && !name.starts_with(".iris-stage-"),
            "unexpected leftover recovery directory: {name}"
        );
    }
}

#[test]
fn windows_dir_delta_relaunch_failure_rolls_back_deletions_and_restores_staging() {
    let _serial = lock_windows_swap_tests();
    let mut fixture = WindowsSwapFixture::new(false);
    let old_files = [
        ("iris.exe", "old-exe"),
        ("unins000.exe", "uninstaller"),
        ("compliance/rust-licenses/old-crate/LICENSE", "old-license"),
        ("compliance/rust-licenses/keep-crate/LICENSE", "old-keep"),
    ];
    let new_files = [
        ("iris.exe", "new-exe"),
        ("compliance/rust-licenses/keep-crate/LICENSE", "new-keep"),
        ("compliance/rust-licenses/new-crate/LICENSE", "new-license"),
    ];
    write_tree(&fixture.app, &old_files);
    write_tree(&fixture.staged.payload_path, &new_files);
    fixture.set_deletions(&["compliance/rust-licenses/old-crate/LICENSE"]);
    // Corrupt non-PE exe causes `ShellExecuteExW` to fail launching the updated binary.
    fixture.relaunch = fixture.app.join("iris.exe");

    let out = fixture.run_expect("dir_delta", 999_999_999, 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Update relaunch failed"), "{stderr}");
    assert_tree(&fixture.app, &old_files);
    assert!(
        !fixture
            .app
            .join("compliance/rust-licenses/new-crate/LICENSE")
            .exists()
    );
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    assert!(fixture.staged.staging_dir.join("delete-list.txt").is_file());
    assert_tree(&fixture.staged.payload_path, &new_files);

    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    for entry in fs::read_dir(updates_root).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(".iris-backup-") && !name.starts_with(".iris-stage-"),
            "unexpected leftover recovery directory: {name}"
        );
    }
}
