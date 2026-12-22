//! End-to-end integration tests for the native Rust Windows swap helper (`iris-updater.exe`).
//!
//! Runs the compiled `iris-updater.exe` binary (`CARGO_BIN_EXE_iris-updater`) without
//! invoking `powershell.exe`.
#![cfg(windows)]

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

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "iris-updater-win-swap-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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
        let app = dir.join(app_name);
        let stage = dir.join("updates/v1");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("ready.json"), "ready").unwrap();
        let marker = dir.join("restarted");
        let relaunch = dir.join("relaunch.cmd");
        let args = dir.join("installer-args");
        std::fs::write(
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
            std::fs::create_dir_all(&payload).unwrap();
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
        std::fs::copy(helper_bin_path(), self.app.join(WINDOWS_SWAP_HELPER_EXE)).unwrap();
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
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--apply-swap"),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn windows_portable_swap_aborts_when_old_process_lives() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    std::fs::write(fixture.app.join("keep.dll"), "keep").unwrap();
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new").unwrap();
    let child = ChildGuard(
        Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let output = fixture.run("portable", child.0.id());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains(&child.0.id().to_string()), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("keep.dll")).unwrap(),
        "keep"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "old"
    );
    assert!(fixture.staged.payload_path.join("iris.exe").is_file());
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_inno_failure_preserves_staging_and_does_not_restart() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    std::fs::write(&fixture.staged.payload_path, "@echo off\r\nexit 3\r\n").unwrap();
    let output = fixture.run("inno", 999_999_999);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("exit code 3"), "{stderr}");
    assert!(fixture.staged.staging_dir.is_dir());
    assert!(fixture.staged.payload_path.is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_inno_success_quotes_destination_cleans_staging_and_restarts() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    std::fs::write(
        &fixture.staged.payload_path,
        format!(
            "@echo off\r\n>\"{}\" echo(%*\r\nexit 0\r\n",
            fixture.args.display(),
        ),
    )
    .unwrap();
    let output = fixture.run("inno", 999_999_999);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);
    let args = std::fs::read_to_string(&fixture.args).unwrap();
    assert!(
        args.contains(&format!("/DIR=\"{}\"", fixture.app.display())),
        "{args}"
    );
}

#[test]
fn windows_portable_success_replaces_files_cleans_staging_and_restarts() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.app.join("old.dll"), "old dll").unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new").unwrap();
    std::fs::write(fixture.staged.payload_path.join("new.dll"), "new dll").unwrap();
    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    std::fs::create_dir_all(updates_root.join("v0.9/extracted/Iris")).unwrap();
    std::fs::write(updates_root.join("v0.9/extracted/Iris/iris.exe"), "stale").unwrap();
    std::fs::write(updates_root.join("old-package.zip.part"), "stale").unwrap();
    std::fs::write(updates_root.join(".old-package.zip.part"), "stale").unwrap();
    std::fs::write(updates_root.join("swap.log"), "keep audit").unwrap();

    let output = fixture.run("portable", 999_999_999);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new"
    );
    assert!(!fixture.app.join("old.dll").exists());
    assert!(fixture.app.join("new.dll").is_file());
    assert!(!fixture.staged.staging_dir.exists());
    assert!(!updates_root.join("v0.9").exists());
    assert!(!updates_root.join("old-package.zip.part").exists());
    assert!(!updates_root.join(".old-package.zip.part").exists());
    assert_eq!(
        std::fs::read_to_string(updates_root.join("swap.log")).unwrap(),
        "keep audit"
    );
    fixture.assert_restarted(true);
}

#[test]
fn windows_portable_failure_restores_backup_and_preserves_staging() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.app.join("old.dll"), "old dll").unwrap();
    std::fs::remove_dir_all(&fixture.staged.payload_path).unwrap();
    let output = fixture.run("portable", 999_999_999);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("old.dll")).unwrap(),
        "old dll"
    );
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_portable_swap_handles_brackets_and_nested_dirs_on_apply_and_rollback() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::with_app_name(false, "install [Media] dir");
    std::fs::create_dir_all(fixture.app.join("Resources/Plugins")).unwrap();
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.app.join("old.dll"), "old dll").unwrap();
    std::fs::write(fixture.app.join("Resources/Plugins/guide.wasm"), "old wasm").unwrap();
    std::fs::create_dir_all(fixture.staged.payload_path.join("Resources/Plugins")).unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new").unwrap();
    std::fs::write(fixture.staged.payload_path.join("new.dll"), "new dll").unwrap();
    std::fs::write(
        fixture
            .staged
            .payload_path
            .join("Resources/Plugins/guide.wasm"),
        "new wasm",
    )
    .unwrap();

    let output = fixture.run("portable", 999_999_999);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new"
    );
    assert!(!fixture.app.join("old.dll").exists());
    assert!(fixture.app.join("new.dll").is_file());
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("Resources/Plugins/guide.wasm")).unwrap(),
        "new wasm"
    );
    assert!(!fixture.app.join("Resources/Resources").exists());
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);

    let rb = WindowsSwapFixture::with_app_name(false, "rollback [Media] dir");
    std::fs::create_dir_all(rb.app.join("Resources/Plugins")).unwrap();
    std::fs::write(rb.app.join("iris.exe"), "old").unwrap();
    std::fs::write(rb.app.join("old.dll"), "old dll").unwrap();
    std::fs::write(rb.app.join("Resources/Plugins/guide.wasm"), "old wasm").unwrap();
    std::fs::remove_dir_all(&rb.staged.payload_path).unwrap();

    let rb_out = rb.run("portable", 999_999_999);
    let rb_stderr = String::from_utf8_lossy(&rb_out.stderr);
    assert_eq!(rb_out.status.code(), Some(1), "{rb_stderr}");
    assert_eq!(
        std::fs::read_to_string(rb.app.join("iris.exe")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(rb.app.join("old.dll")).unwrap(),
        "old dll"
    );
    assert_eq!(
        std::fs::read_to_string(rb.app.join("Resources/Plugins/guide.wasm")).unwrap(),
        "old wasm"
    );
    assert!(rb.staged.staging_dir.join("ready.json").is_file());
    rb.assert_restarted(false);
}

#[test]
fn windows_dir_delta_swaps_subdirs_atomically_and_rolls_back_on_locked_file() {
    let _serial = lock_windows_swap_tests();

    let mut fixture = WindowsSwapFixture::new(false);
    std::fs::create_dir_all(fixture.app.join("compliance/rust-licenses/old-crate")).unwrap();
    std::fs::create_dir_all(fixture.app.join("compliance/rust-licenses/keep-crate")).unwrap();
    std::fs::write(fixture.app.join("iris.exe"), "old-exe").unwrap();
    std::fs::write(fixture.app.join("unins000.exe"), "uninstaller").unwrap();
    std::fs::write(
        fixture
            .app
            .join("compliance/rust-licenses/old-crate/LICENSE"),
        "old-license",
    )
    .unwrap();
    std::fs::write(
        fixture
            .app
            .join("compliance/rust-licenses/keep-crate/LICENSE"),
        "old-keep",
    )
    .unwrap();

    std::fs::create_dir_all(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/keep-crate"),
    )
    .unwrap();
    std::fs::create_dir_all(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/new-crate"),
    )
    .unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new-exe").unwrap();
    std::fs::write(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/keep-crate/LICENSE"),
        "new-keep",
    )
    .unwrap();
    std::fs::write(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/new-crate/LICENSE"),
        "new-license",
    )
    .unwrap();
    fixture.staged.deleted_rel_paths = vec!["compliance/rust-licenses/old-crate/LICENSE".into()];
    std::fs::write(
        fixture.staged.staging_dir.join("delete-list.txt"),
        "compliance/rust-licenses/old-crate/LICENSE\n",
    )
    .unwrap();

    let output = fixture.run("dir_delta", 999_999_999);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("Payload swap completed"), "stdout={stdout}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new-exe"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("unins000.exe")).unwrap(),
        "uninstaller"
    );
    assert!(
        !fixture
            .app
            .join("compliance/rust-licenses/old-crate/LICENSE")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(
            fixture
                .app
                .join("compliance/rust-licenses/keep-crate/LICENSE")
        )
        .unwrap(),
        "new-keep"
    );
    assert_eq!(
        std::fs::read_to_string(
            fixture
                .app
                .join("compliance/rust-licenses/new-crate/LICENSE")
        )
        .unwrap(),
        "new-license"
    );
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);

    // A leftover list must be ignored if this update has no deletions.
    let empty = WindowsSwapFixture::new(false);
    std::fs::write(
        empty.staged.staging_dir.join("delete-list.txt"),
        "keep.dll\n",
    )
    .unwrap();
    std::fs::write(empty.app.join("keep.dll"), "keep").unwrap();
    std::fs::write(empty.staged.payload_path.join("iris.exe"), "new").unwrap();
    let empty_out = empty.run("dir_delta", 999_999_999);
    assert!(
        empty_out.status.success(),
        "empty dir_delta swap failed (code={:?})\nstdout={}\nstderr={}",
        empty_out.status.code(),
        String::from_utf8_lossy(&empty_out.stdout),
        String::from_utf8_lossy(&empty_out.stderr),
    );
    assert!(empty.app.join("keep.dll").is_file());

    // A different list after handoff must abort before any file is swapped.
    let mut changed = WindowsSwapFixture::new(false);
    changed.staged.deleted_rel_paths = vec!["old.dll".into()];
    std::fs::write(changed.app.join("new.dll"), "keep").unwrap();
    std::fs::write(
        changed.staged.staging_dir.join("delete-list.txt"),
        "new.dll\n",
    )
    .unwrap();
    std::fs::write(changed.staged.payload_path.join("iris.exe"), "new").unwrap();
    assert!(!changed.run("dir_delta", 999_999_999).status.success());
    assert!(changed.app.join("new.dll").is_file());
    assert!(!changed.app.join("iris.exe").exists());

    // Rollback path: lock target iris.exe exclusively so apply_tree_fast moves `compliance/`
    // atomically first and then fails on `iris.exe`; both `dst` and staged `src` must roll back.
    let mut rb = WindowsSwapFixture::new(false);
    std::fs::create_dir_all(rb.app.join("compliance/rust-licenses/old-crate")).unwrap();
    std::fs::write(rb.app.join("iris.exe"), "old-exe").unwrap();
    std::fs::write(
        rb.app.join("compliance/rust-licenses/old-crate/LICENSE"),
        "old-license",
    )
    .unwrap();
    std::fs::create_dir_all(
        rb.staged
            .payload_path
            .join("compliance/rust-licenses/new-crate"),
    )
    .unwrap();
    std::fs::write(rb.staged.payload_path.join("iris.exe"), "new-exe").unwrap();
    std::fs::write(
        rb.staged
            .payload_path
            .join("compliance/rust-licenses/new-crate/LICENSE"),
        "new-license",
    )
    .unwrap();
    rb.staged.deleted_rel_paths = vec!["compliance/rust-licenses/old-crate/LICENSE".into()];
    std::fs::write(
        rb.staged.staging_dir.join("delete-list.txt"),
        "compliance/rust-licenses/old-crate/LICENSE\n",
    )
    .unwrap();

    let lock_handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(rb.app.join("iris.exe"))
        .unwrap();
    let rb_out = rb.run("dir_delta", 999_999_999);
    drop(lock_handle);

    let rb_stderr = String::from_utf8_lossy(&rb_out.stderr);
    assert_eq!(rb_out.status.code(), Some(1), "{rb_stderr}");
    assert_eq!(
        std::fs::read_to_string(rb.app.join("iris.exe")).unwrap(),
        "old-exe"
    );
    assert_eq!(
        std::fs::read_to_string(rb.app.join("compliance/rust-licenses/old-crate/LICENSE")).unwrap(),
        "old-license"
    );
    assert!(
        !rb.app
            .join("compliance/rust-licenses/new-crate/LICENSE")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(rb.staged.payload_path.join("iris.exe")).unwrap(),
        "new-exe"
    );
    assert_eq!(
        std::fs::read_to_string(
            rb.staged
                .payload_path
                .join("compliance/rust-licenses/new-crate/LICENSE")
        )
        .unwrap(),
        "new-license"
    );
    assert!(rb.staged.staging_dir.join("ready.json").is_file());
    rb.assert_restarted(false);
}

#[test]
fn windows_spawn_helper_executes_with_production_creation_flags_and_logs() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    fixture.install_helper_in_app_dir();
    std::fs::write(
        &fixture.staged.payload_path,
        format!(
            "@echo off\r\n>\"{}\" echo(%*\r\nexit 0\r\n",
            fixture.args.display(),
        ),
    )
    .unwrap();
    let (log_path, mut helper) = spawn_windows_swap_helper_with_pid(
        "inno",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .unwrap();
    let status = helper.wait().unwrap();
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(status.code(), Some(0), "swap.log={log:?}");
    fixture.assert_restarted(true);
    assert!(
        log.contains("Inno installer exited with code: 0")
            && log.contains("Relaunching updated application:")
            && !fixture.staged.staging_dir.exists(),
        "production swap helper did not complete cleanly; swap.log={log:?}"
    );
    let args = std::fs::read_to_string(&fixture.args).unwrap();
    assert!(
        args.contains(&format!("/DIR=\"{}\"", fixture.app.display())),
        "{args}"
    );

    // Next-launch cleanup retires the staged helper copy, leaving only swap.log.
    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    cleanup_stale_updates(updates_root, "1.0.0");
    let remaining: Vec<_> = std::fs::read_dir(updates_root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining, vec!["swap.log"]);
}

#[test]
fn windows_spawn_helper_replaces_installed_helper_exe_in_place() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    fixture.install_helper_in_app_dir();
    std::fs::write(fixture.app.join("iris.exe"), "old-iris").unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new-iris").unwrap();
    std::fs::write(
        fixture.staged.payload_path.join(WINDOWS_SWAP_HELPER_EXE),
        b"MZ-new-helper-payload",
    )
    .unwrap();

    let (log_path, mut helper) = spawn_windows_swap_helper_with_pid(
        "portable",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .unwrap();
    let status = helper.wait().unwrap();
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(status.code(), Some(0), "swap.log={log:?}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new-iris"
    );
    assert_eq!(
        std::fs::read(fixture.app.join(WINDOWS_SWAP_HELPER_EXE)).unwrap(),
        b"MZ-new-helper-payload"
    );
    fixture.assert_restarted(true);

    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    cleanup_stale_updates(updates_root, "1.0.0");
    let remaining: Vec<_> = std::fs::read_dir(updates_root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining, vec!["swap.log"]);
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
    std::fs::write(&log_path, "previous log sentinel").unwrap();
    std::fs::write(&fixture.staged.payload_path, "@echo off\r\nexit 3\r\n").unwrap();
    let (returned_log, mut helper) = spawn_windows_swap_helper_with_pid(
        "inno",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .unwrap();
    assert_eq!(returned_log, log_path);
    let status = helper.wait().unwrap();
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(status.code(), Some(3), "swap.log={log:?}");
    assert!(
        log.contains("Inno installer failed with exit code 3"),
        "stderr missing from swap.log: {log:?}"
    );
    assert!(!log.contains("previous log sentinel"));
    assert!(fixture.staged.staging_dir.is_dir());
    assert!(fixture.staged.payload_path.is_file());
    fixture.assert_restarted(false);
}

#[test]
fn windows_spawn_helper_fails_closed_when_helper_exe_missing_or_corrupt() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    let err = spawn_windows_swap_helper_with_pid(
        "portable",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .expect_err("missing iris-updater.exe must fail closed");
    assert!(matches!(
        err.downcast_ref::<RelaunchError>(),
        Some(RelaunchError::SpawnWindowsHelperFailed(_))
    ));

    std::fs::write(fixture.app.join(WINDOWS_SWAP_HELPER_EXE), b"not-a-pe").unwrap();
    let err = spawn_windows_swap_helper_with_pid(
        "portable",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .expect_err("corrupt iris-updater.exe must fail closed");
    assert!(matches!(
        err.downcast_ref::<RelaunchError>(),
        Some(RelaunchError::SpawnWindowsHelperFailed(_))
    ));
}
