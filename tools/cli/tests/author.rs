//! Exercise the distributable binary in fresh directories, without a checkout,
//! network access, a PATH lookup or a JS tool installation.
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

static SERIAL: AtomicU64 = AtomicU64::new(0);

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        let id = SERIAL.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("iris-starter-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn run(&self, args: &[&str], code: i32) -> Value {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_iris-cli"));
        cmd.current_dir(&self.0).env_clear().args(args);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        let output = cmd.output().unwrap();
        assert!(output.stderr.is_empty());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {report}");
        assert!(!report.to_string().contains("iris-starter-"));
        report
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn simple_starters_validate_offline_and_refuse_overwrites() {
    let project = Project::new();
    for (kind, target, src) in [
        ("js", "first script.js", "first script.js"),
        ("config", "workspace", "workspace/plugin.json"),
    ] {
        let create = ["create", "--template", kind, target];
        project.run(&create, 0);
        project.run(&["check", target], 0);
        project.run(&["lint", target], 0);
        let path = project.0.join(src);
        let original = fs::read(&path).unwrap();
        project.run(&["fmt", "--write", target], 1);
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, b"existing work").unwrap();
        project.run(&create, 1);
        assert_eq!(fs::read(&path).unwrap(), b"existing work");
    }
    project.run(&["create", "--template", "js", "no-extension"], 1);
    assert!(!project.0.join("no-extension").exists());
    project.run(&["create", "--template", "config", "missing/child"], 1);
    assert!(!project.0.join("missing").exists());
}

#[test]
fn typed_projects_require_an_opted_in_tool_and_unchanged_pins() {
    let project = Project::new();
    project.run(&["create", "standard"], 0);
    assert!(project.0.join("standard/main.ts").is_file());
    for (template, file) in [
        ("ts", "main.ts"),
        ("tsx", "panel.tsx"),
        ("jsx", "panel.jsx"),
    ] {
        project.run(&["create", "--template", template, template], 0);
        let root = project.0.join(template);
        let entry = root.join(file);
        let original = fs::read(&entry).unwrap();
        let no_tool = project.run(&["check", template], 1);
        assert_eq!(no_tool["diagnostics"][0]["file"], "deno");
        for name in [".deno-version", "deno.lock", "deno.json"] {
            let pin = root.join(name);
            let expected = fs::read(&pin).unwrap();
            fs::remove_file(&pin).unwrap();
            for tamper in [false, true] {
                if tamper {
                    fs::write(&pin, b"untrusted-secret").unwrap();
                }
                let issue = project.run(&["lint", template], 1);
                assert_eq!(issue["diagnostics"][0]["code"], "IRIS-PLUGIN-002");
                assert_eq!(issue["diagnostics"][0]["file"], name);
                assert!(!issue.to_string().contains("untrusted-secret"));
            }
            fs::write(pin, expected).unwrap();
        }
        assert_eq!(fs::read(entry).unwrap(), original);
    }
}

#[test]
fn a_project_cannot_authorize_its_own_executable_or_change_command_modes() {
    let project = Project::new();
    project.run(&["create", "standard"], 0);
    let root = project.0.join("standard");
    let executable = root.join(if cfg!(windows) { "deno.exe" } else { "deno" });
    fs::write(&executable, b"not executable").unwrap();
    let issue = project.run(
        &["check", "--deno", executable.to_str().unwrap(), "standard"],
        1,
    );
    assert_eq!(issue["diagnostics"][0]["field"], "toolchain");
    for args in [
        &["lint", "--write", "standard"][..],
        &["check", "--allow-net", "standard"],
        &["fmt", "--check", "--write", "standard"],
        &["create", "--template", "npm", "target"],
        &["create", "--deno", "./deno", "target"],
    ] {
        project.run(args, 2);
    }
    assert!(!project.0.join("target").exists());
    fs::write(root.join("plugin.json"), b"{}").unwrap();
    let issue = project.run(&["check", "standard"], 1);
    assert_eq!(issue["diagnostics"][0]["code"], "IRIS-PLUGIN-004");
}

#[cfg(unix)]
#[test]
fn linked_files_cannot_replace_or_redirect_an_author_input() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    let target = project.0.join("keep.js");
    fs::write(&target, b"existing work").unwrap();
    symlink(&target, project.0.join("linked.js")).unwrap();
    project.run(&["create", "--template", "js", "linked.js"], 1);
    project.run(&["fmt", "--write", "linked.js"], 1);
    assert_eq!(fs::read(&target).unwrap(), b"existing work");
}
