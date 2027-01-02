//! Native process evidence for the signed loopback release. Only the generated
//! probe runs. Neither a real installation nor system registration is needed.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::TestDir;
use crate::StagedUpdate;

pub(super) fn build_probe(dir: &Path, exe: &Path, version: &str) {
    let source = dir.join("probe.rs");
    fs::write(
        &source,
        r#"fn main() {
    let exe = std::env::current_exe().unwrap();
    let report = std::env::args_os().nth(1).unwrap();
    let mut file = std::fs::File::create_new(report).unwrap();
    use std::io::Write;
    writeln!(file, "{}\n{}", env!("PROBE_VERSION"), exe.display()).unwrap();
}"#,
    )
    .unwrap();
    let status = Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(exe)
        .env("PROBE_VERSION", version)
        .status()
        .unwrap();
    assert!(status.success(), "failed to compile mock executable");
}

#[cfg(windows)]
pub(super) fn build_windows_zip(dir: &TestDir) -> Vec<u8> {
    use std::io::Write;
    let exe = dir.join("candidate.exe");
    build_probe(dir, &exe, "0.0.5");
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file("Iris/iris.exe", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(&fs::read(exe).unwrap()).unwrap();
    writer.finish().unwrap().into_inner()
}

fn read_identity(report: &Path, exe: &Path) -> String {
    let output = fs::read_to_string(report).expect("missing child process report");
    let mut lines = output.lines();
    let version = lines.next().unwrap();
    let actual = Path::new(lines.next().unwrap());
    assert_eq!(actual.canonicalize().unwrap(), exe.canonicalize().unwrap());
    assert_eq!(lines.next(), None);
    version.to_owned()
}

pub(super) fn launch(exe: &Path, report: &Path) -> String {
    let status = Command::new(exe).arg(report).status().unwrap();
    assert!(status.success());
    read_identity(report, exe)
}

#[cfg(target_os = "macos")]
pub(super) fn mac_swap(
    target: &Path,
    payload: &Path,
    stage: &Path,
    report: Option<&Path>,
    payload_sha256: &str,
    signing_requirement: &str,
) -> std::process::Output {
    // The production script still checks the signature, payload tree digest, and
    // performs the swap and rollback. A synchronous launch of our own binary replaces open(1).
    let command = crate::apply::macos_swap_command(
        999_999_999,
        target,
        payload,
        stage,
        report.is_some(),
        3,
        payload_sha256,
        signing_requirement,
    );
    let mut args = command.get_args();
    assert_eq!(args.next().unwrap(), "-c");
    let script = args
        .next()
        .unwrap()
        .to_str()
        .unwrap()
        .replace("/usr/bin/open", "launch_probe")
        .replace("\"$LSREGISTER\"", "\"\"");
    assert!(!script.contains("/usr/bin/open") && !script.contains("$LSREGISTER"));
    let script = format!(
        r#"launch_probe() {{
  [ "$1" = "-n" ] && [ "$2" = "$TEST_TARGET" ] && "$2/Contents/MacOS/iris" "$TEST_REPORT"
}}
{script}"#
    );
    Command::new(command.get_program())
        .args(["-c", &script])
        .args(args)
        .env("TEST_TARGET", target)
        .env("TEST_REPORT", report.unwrap_or_else(|| Path::new("")))
        .output()
        .unwrap()
}

pub(super) fn install_and_restart(dir: &TestDir, exe: &Path, staged: &StagedUpdate) -> String {
    staged.verify_for_handoff().unwrap();
    let base = iris_base::fs_util::enclosing_macos_app_bundle(exe).unwrap_or(exe);
    let profile = base.parent().unwrap().join("portable_data");
    fs::create_dir(&profile).unwrap();
    let settings = profile.join("settings.conf");
    fs::write(&settings, b"speed = 1.50\n").unwrap();
    assert_eq!(launch(exe, &dir.join("before")), "0.0.4");
    let report = dir.join("relaunched");
    #[cfg(target_os = "macos")]
    {
        let signing_req = crate::apply::resolve_macos_signing_requirement_for_handoff(
            base,
            staged.macos_signing_requirement.as_deref(),
        )
        .unwrap();
        let output = mac_swap(
            base,
            &staged.payload_path,
            &staged.staging_dir,
            Some(&report),
            &staged.payload_sha256,
            &signing_req,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    #[cfg(windows)]
    crate::windows_swap::swap_probe(exe, staged, &report);
    assert_eq!(read_identity(&report, exe), "0.0.5");
    assert!(!staged.staging_dir.exists());
    assert!(staged.verify_for_handoff().is_err());
    let version = launch(exe, &dir.join("next-start"));
    assert_eq!(version, "0.0.5");
    assert_eq!(fs::read(settings).unwrap(), b"speed = 1.50\n");
    version
}
