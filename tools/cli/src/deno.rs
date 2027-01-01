//! Run only a user-selected, versioned Deno installation. Never run a submitted
//! module, hook, task or plugin. Deno only receives files from a private scratch
//! directory with the CLI's own pinned configuration and lint plugin.
use crate::{
    input::{self, Template},
    starter,
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const LINT_CONFIG: &str =
    r#"{"lint":{"plugins":["./author_lint.js"]},"nodeModulesDir":"none","lock":false}"#;
const LINT_RULES: &str = include_str!("author_lint.js");
pub const TYPESCRIPT: &str = "6.0.3";

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Untrusted,
    Version,
    Unavailable,
    Timeout,
}

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub struct Deno {
    binary: PathBuf,
    workspace: PathBuf,
    template: Template,
    deadline: input::Deadline,
}

impl Drop for Deno {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.workspace);
    }
}

fn private_directory(project: &Path) -> io::Result<PathBuf> {
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let temp = std::env::temp_dir().canonicalize()?;
    if temp.starts_with(project) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    for _ in 0..16 {
        let dir = starter::temporary(&temp);
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

pub fn compatible(stdout: &[u8]) -> bool {
    let Ok(version) = std::str::from_utf8(stdout) else {
        return false;
    };
    let mut lines = version.lines();
    let first = lines.next().unwrap_or_default();
    first.starts_with(&format!("deno {} (stable,", starter::PINS[0].1.trim()))
        && lines.next().is_some_and(|v| v.starts_with("v8 "))
        && lines.next().and_then(|v| v.strip_prefix("typescript ")) == Some(TYPESCRIPT)
        && lines.next().is_none()
}

impl Deno {
    pub fn open(executable: &Path, root: &Path, template: Template) -> Result<Self, Failure> {
        Self::open_bounded(executable, root, template, input::Deadline::default())
    }

    pub fn open_bounded(
        executable: &Path,
        root: &Path,
        template: Template,
        deadline: input::Deadline,
    ) -> Result<Self, Failure> {
        if !executable.is_absolute() {
            return Err(Failure::Untrusted);
        }
        let binary = executable.canonicalize()?;
        let root = root.canonicalize()?;
        let name = if cfg!(windows) { "deno.exe" } else { "deno" };
        if binary.file_name().is_none_or(|file| file != name)
            || binary.starts_with(&root)
            || !binary.is_file()
        {
            return Err(Failure::Untrusted);
        }
        let tool = Self {
            binary,
            workspace: private_directory(&root)?,
            template,
            deadline,
        };
        let version = tool.invoke(&["--version"], false)?;
        if !version.success || !compatible(&version.stdout) {
            return Err(Failure::Version);
        }
        for (file, data) in starter::PINS {
            fs::write(tool.workspace.join(file), data)?;
        }
        fs::write(tool.workspace.join("lint.json"), LINT_CONFIG)?;
        fs::write(tool.workspace.join("author_lint.js"), LINT_RULES)?;
        Ok(tool)
    }

    fn source(&self) -> &'static str {
        self.template.source().0
    }

    pub fn stage(&self, input: &[u8]) -> Result<(), Failure> {
        Ok(fs::write(self.workspace.join(self.source()), input)?)
    }

    fn invoke(&self, args: &[&str], use_source: bool) -> Result<Output, Failure> {
        let dir = &self.workspace;
        let stdout = dir.join("stdout");
        let stderr = dir.join("stderr");
        let stdin = if use_source {
            Stdio::from(File::open(dir.join(self.source()))?)
        } else {
            Stdio::null()
        };
        let mut cmd = Command::new(&self.binary);
        cmd.args(args)
            .current_dir(dir)
            .env_clear()
            .env("DENO_DIR", dir.join("cache"))
            .stdin(stdin)
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?);
        for key in [
            "DENO_NO_UPDATE_CHECK",
            "DENO_NO_PROMPT",
            "DENO_NO_PACKAGE_JSON",
            "NO_COLOR",
        ] {
            cmd.env(key, "1");
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "TMP",
            "TMPDIR",
            "TEMP",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
        ] {
            cmd.env(key, dir);
        }
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        if self.deadline.stopped().is_some() {
            return Err(Failure::Timeout);
        }
        let mut child = cmd.spawn()?;
        let start = Instant::now();
        let success = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None)
                    if start.elapsed() < Duration::from_secs(15)
                        && self.deadline.stopped().is_none() =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(if result.is_err() {
                        Failure::Unavailable
                    } else {
                        Failure::Timeout
                    });
                }
            }
        };
        let read = |path: &Path| input::read(path, 1024 * 1024).map_err(|_| Failure::Unavailable);
        Ok(Output {
            success,
            stdout: read(&stdout)?,
            stderr: read(&stderr)?,
        })
    }

    pub fn format(&self) -> Result<Output, Failure> {
        self.invoke(
            &[
                "fmt",
                "--no-config",
                "--no-editorconfig",
                "--ext",
                self.template.extension(),
                "-",
            ],
            true,
        )
    }

    pub fn lint(&self) -> Result<Output, Failure> {
        self.invoke(
            &["lint", "--config=lint.json", "--json", self.source()],
            false,
        )
    }

    pub fn lint_compiled(&self) -> Result<Output, Failure> {
        self.invoke(
            &["lint", "--config=lint.json", "--json", "output.js"],
            false,
        )
    }

    pub fn check(&self) -> Result<Output, Failure> {
        self.invoke(
            &[
                "check",
                "--config=deno.json",
                "--no-remote",
                "--no-npm",
                "--cached-only",
                "--deny-import",
                "--lock=deno.lock",
                "--frozen-lockfile",
                "--no-code-cache",
                self.source(),
            ],
            false,
        )
    }

    pub fn transpile(&self) -> Result<Output, Failure> {
        let out_path = self.workspace.join("output.js");
        let _ = fs::remove_file(&out_path);
        let mut report = self.invoke(
            &[
                "transpile",
                "--config=deno.json",
                "--no-remote",
                "--no-npm",
                "--source-map=none",
                "-o",
                "output.js",
                self.source(),
            ],
            false,
        )?;
        if report.success {
            report.stdout =
                input::read(&out_path, 1024 * 1024).map_err(|_| Failure::Unavailable)?;
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_space_cannot_be_created_inside_the_project() {
        let project = std::env::temp_dir().canonicalize().unwrap();
        assert_eq!(
            private_directory(&project).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn the_checker_requires_the_pinned_stable_runtime_and_compiler_pair() {
        let valid = "deno 2.9.9 (stable, release, test)\nv8 15.8\ntypescript 6.0.3\n";
        assert!(compatible(valid.as_bytes()));
        assert!(compatible(valid.replace('\n', "\r\n").as_bytes()));
        for bad in [
            valid.replace("stable", "canary"),
            valid.replace("2.9.9", "2.9.10"),
            valid.replace("6.0.3", "6.0.4"),
            valid.replace("typescript 6.0.3", ""),
            format!("{valid}unknown\n"),
        ] {
            assert!(!compatible(bad.as_bytes()));
        }
    }
}
