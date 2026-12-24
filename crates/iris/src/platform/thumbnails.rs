//! System thumbnails are an OS registration, independent of the player, profile
//! and default-app associations. All operations run on GPUI's background pool.
use std::path::Path;
use std::process::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    Working,
    Unavailable,
    Disabled { blocked: bool },
    Enabled { partial: bool },
    Inactive,
    Other,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Check,
    Enable,
    Prefer,
    Disable,
}

pub(crate) fn run(action: Action) -> Status {
    let Ok(exe) = std::env::current_exe() else {
        return Status::Unavailable;
    };
    let Some(dir) = exe.parent() else {
        return Status::Unavailable;
    };
    native::apply(dir, action).unwrap_or(Status::Failed)
}

#[cfg(target_os = "windows")]
mod native {
    use super::*;
    use std::os::windows::process::CommandExt;

    pub(super) fn invoke(dir: &Path, action: &str) -> Option<Status> {
        let exe = dir.join("iris-thumbnails.exe");
        if !exe.is_file() {
            return Some(Status::Unavailable);
        }
        let output = Command::new(exe)
            .arg(action)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        Some(match std::str::from_utf8(&output.stdout).ok()?.trim() {
            "off" => Status::Disabled { blocked: false },
            "on" => Status::Enabled { partial: false },
            "partial" => Status::Enabled { partial: true },
            "blocked" => Status::Disabled { blocked: true },
            "other" => Status::Other,
            "broken" | "displaced" => Status::Inactive,
            "setup" => Status::Unavailable,
            _ => return None,
        })
    }

    pub(super) fn apply(dir: &Path, action: Action) -> Option<Status> {
        match action {
            Action::Check => {}
            Action::Enable => {
                invoke(dir, "enable")?;
            }
            Action::Prefer => {
                invoke(dir, "prefer")?;
            }
            Action::Disable => {
                invoke(dir, "disable")?;
            }
        }
        invoke(dir, "status")
    }
}

// Directory updates keep the installer and swap the payload without running Setup.
#[cfg(target_os = "windows")]
pub(crate) fn sync_after_update() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && native::invoke(dir, "sync").is_none()
    {
        log::warn!("Could not refresh Explorer thumbnail registration");
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;

    const ID: &str = "io.github.alpenl.iris.thumbnails";
    const TOOL: &str = "/usr/bin/pluginkit";
    const OFF: Status = Status::Disabled { blocked: false };
    const ON: Status = Status::Enabled { partial: false };

    // Election is per identifier, while registration is per path. Refuse to
    // change an election shared with a second copy, including older versions.
    fn parse(list: &str, path: &Path, id: &str) -> Option<Status> {
        let mut status = OFF;
        for line in list.lines() {
            if line.trim_start().starts_with('(') || line.is_empty() {
                continue;
            }
            let mut fields = line.splitn(4, '\t');
            let name = fields.next()?;
            if !name
                .trim_start_matches(['+', '-', ' '])
                .strip_prefix(id)?
                .starts_with('(')
            {
                return None;
            }
            if Path::new(fields.nth(2)?) != path {
                return Some(Status::Other);
            }
            status = if name.starts_with('-') {
                Status::Inactive
            } else {
                ON
            };
        }
        Some(status)
    }

    fn inspect(path: &Path, id: &str) -> Option<Status> {
        let output = Command::new(TOOL)
            .args(["-m", "-v", "-A", "-D", "-i", id])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse(std::str::from_utf8(&output.stdout).ok()?, path, id)
    }

    fn register(path: &Path, flag: &str) -> bool {
        Command::new(TOOL)
            .arg(flag)
            .arg(path)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn elect(id: &str, choice: &str) -> bool {
        Command::new(TOOL)
            .args(["-e", choice, "-i", id])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    pub(super) fn apply(dir: &Path, action: Action) -> Option<Status> {
        let path = dir.parent()?.join("Helpers/IrisThumbnails.appex");
        if !dir.ends_with("Contents/MacOS") || !path.is_dir() {
            return Some(Status::Unavailable);
        }
        change(&path, ID, action)
    }

    fn change(path: &Path, id: &str, action: Action) -> Option<Status> {
        let before = inspect(path, id)?;
        if before == Status::Other || action == Action::Check {
            return Some(before);
        }
        if action == Action::Disable {
            if before == OFF {
                return Some(OFF);
            }
            if !elect(id, "ignore") || !register(path, "-r") {
                return None;
            }
            return inspect(path, id).filter(|s| *s == OFF);
        }
        if before == OFF && !register(path, "-a") {
            return None;
        }
        if matches!(inspect(path, id), Some(ON | Status::Inactive))
            && elect(id, "use")
            && inspect(path, id) == Some(ON)
        {
            return Some(ON);
        }
        if before == OFF {
            register(path, "-r");
        }
        None
    }

    #[test]
    fn elections_are_scoped_to_the_installed_bundle() {
        let path = Path::new("/Apps/Iris Test.app/Contents/Helpers/IrisThumbnails.appex");
        let line = format!("    {ID}(0.0.1)\tuuid\tdate\t{}\n", path.display());
        assert_eq!(parse("  (no matches)\n", path, ID), Some(OFF));
        assert_eq!(parse(&format!("+{line} (1 plug-in)\n"), path, ID), Some(ON));
        assert_eq!(parse(&format!("-{line}"), path, ID), Some(Status::Inactive));
        assert_eq!(
            parse(
                &format!("+{line}+{}", line.replace("Apps", "Other")),
                path,
                ID
            ),
            Some(Status::Other)
        );
        assert_eq!(parse("unknown", path, ID), None);
    }
}
