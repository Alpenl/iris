use std::{
    ffi::OsString,
    io::BufRead,
    path::{Component, Path},
};

const USAGE: &str = "profile maintenance requires --profile-dir ABSOLUTE_PARENT followed by --backup-profile DIR, --restore-profile DIR, --repair-profile DIR, --backup-preferences DIR, --restore-preferences DIR, --import-preferences OLD_DIR, --import-favorites OLD_DIR [--explain], --import-queue OLD_DIR [--explain], --import-annotations OLD_DIR [--explain], --import-folder-skips OLD_DIR [--explain] or --import-note OLD_DIR STEM";
const BAD_REPLY: &str = "profile maintenance confirmation rejected; preview again";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action<'a> {
    Backup,
    Restore,
    Repair,
    BackupPreferences,
    RestorePreferences,
    Preferences,
    Favorites,
    Queue,
    Annotations,
    FolderSkips,
    Note(&'a str),
}

impl Action<'_> {
    pub fn name(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Restore => "restore",
            Self::Repair => "repair",
            Self::BackupPreferences => "backup-preferences",
            Self::RestorePreferences => "restore-preferences",
            Self::Preferences => "import-preferences",
            Self::Favorites => "import-favorites",
            Self::Queue => "import-queue",
            Self::Annotations => "import-annotations",
            Self::FolderSkips => "import-folder-skips",
            Self::Note(_) => "import-note",
        }
    }
}

#[derive(Debug)]
pub(super) struct Request<'a> {
    pub selector: &'a [OsString],
    pub action: Action<'a>,
    pub directory: &'a Path,
    pub explain: bool,
}

pub(super) fn explicit(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

/// Only consume a maintenance flag immediately after the explicit selector.
/// In particular, never search a list of media names for a command.
pub(super) fn parse(args: &[OsString]) -> Option<Result<Request<'_>, &'static str>> {
    let [selector, parent, flag, rest @ ..] = args else {
        return None;
    };
    if selector != "--profile-dir" {
        return None;
    }
    let action = match flag.to_str()? {
        "--backup-profile" => Action::Backup,
        "--restore-profile" => Action::Restore,
        "--repair-profile" => Action::Repair,
        "--backup-preferences" => Action::BackupPreferences,
        "--restore-preferences" => Action::RestorePreferences,
        "--import-preferences" => Action::Preferences,
        "--import-favorites" => Action::Favorites,
        "--import-queue" => Action::Queue,
        "--import-annotations" => Action::Annotations,
        "--import-folder-skips" => Action::FolderSkips,
        "--import-note" => match rest.get(1).and_then(|s| s.to_str()) {
            Some(stem)
                if stem == "notes"
                    || (stem.len() == 64
                        && stem
                            .bytes()
                            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))) =>
            {
                Action::Note(stem)
            }
            _ => return Some(Err(USAGE)),
        },
        _ => return None,
    };
    let explain = matches!(
        action,
        Action::Favorites | Action::Queue | Action::Annotations | Action::FolderSkips
    ) && matches!(rest, [_, option] if option == "--explain");
    if rest.len() != 1 + usize::from(explain || matches!(action, Action::Note(_)))
        || !explicit(Path::new(parent))
        || !explicit(Path::new(&rest[0]))
    {
        return Some(Err(USAGE));
    }
    Some(Ok(Request {
        selector: &args[..2],
        action,
        directory: Path::new(&rest[0]),
        explain,
    }))
}

/// At most one complete line. A cut-off pipe must never authorize a write.
pub(in crate::startup) fn confirmed(
    input: impl BufRead,
    challenge: &str,
) -> Result<bool, &'static str> {
    let mut bytes = Vec::new();
    let count = input
        .take(75)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| BAD_REPLY)?;
    if count == 0 {
        return Ok(false);
    }
    let line = bytes.strip_suffix(b"\n").ok_or(BAD_REPLY)?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line == b"cancel" || line.is_empty() {
        return Ok(false);
    }
    if line.strip_prefix(b"confirm ") == Some(challenge.as_bytes()) {
        return Ok(true);
    }
    Err(BAD_REPLY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    const PARENT: &str = r"C:\explicit";
    #[cfg(not(windows))]
    const PARENT: &str = "/explicit";

    #[test]
    fn commands_never_consume_an_ordinary_or_restricted_launch() {
        for args in [
            vec!["--", "--profile-dir", PARENT, "--backup-profile", PARENT],
            vec!["--profile-dir", PARENT, "--", "--restore-profile"],
            vec!["--profile-dir", PARENT, "--init-profile"],
            vec!["--profile-dir", PARENT, "--verify-profile"],
            vec!["--portable", "--repair-profile", PARENT],
            vec!["--dev-profile", PARENT, "--backup-profile", PARENT],
            vec!["--probe-profile", PARENT, "--repair-profile", PARENT],
            vec!["--portable", "--import-favorites", PARENT],
            vec!["--portable", "--backup-preferences", PARENT],
            vec![
                "--private-window",
                "--profile-dir",
                PARENT,
                "--restore-preferences",
                PARENT,
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--",
                "--restore-preferences",
                PARENT,
            ],
            vec!["--profile-dir", PARENT, "--", "--import-queue", PARENT],
            vec![
                "--probe-video",
                "--profile-dir",
                PARENT,
                "--backup-profile",
                PARENT,
            ],
            vec![
                "--profile-dir",
                PARENT,
                "movie",
                "--restore-profile",
                PARENT,
            ],
            vec![
                "--safe-mode",
                "--profile-dir",
                PARENT,
                "--repair-profile",
                PARENT,
            ],
            vec![
                "--private-window",
                "--profile-dir",
                PARENT,
                "--backup-profile",
                PARENT,
            ],
        ] {
            let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            assert!(parse(&args).is_none());
        }
    }

    #[test]
    fn a_single_explicit_pair_has_no_trailing_media_or_options() {
        for flag in [
            "--backup-profile",
            "--restore-profile",
            "--repair-profile",
            "--backup-preferences",
            "--restore-preferences",
            "--import-preferences",
            "--import-favorites",
            "--import-queue",
        ] {
            let mut args = ["--profile-dir", PARENT, flag].map(OsString::from).to_vec();
            assert!(parse(&args).is_some_and(|result| result.is_err()), "{flag}");
            args.push(PARENT.into());
            let request = parse(&args).unwrap().unwrap();
            assert!(!request.explain);
            assert_eq!(request.selector, &args[..2]);
            assert_eq!(request.directory, Path::new(PARENT));
            if flag.starts_with("--import-") || flag.ends_with("-preferences") {
                assert_eq!(request.action.name(), &flag[2..]);
            }
            for extra in [
                "--",
                "--safe-mode",
                "--private-window",
                "--check-startup",
                "--probe-profile",
                "--dev-profile",
                "--probe-video",
                "movie",
                "--confirm",
            ] {
                args.push(extra.into());
                assert!(parse(&args).unwrap().is_err());
                args.pop();
            }
            for bad in ["", "relative", "--private-window", "--portable"] {
                args[3] = bad.into();
                assert!(parse(&args).unwrap().is_err());
            }
            args[3] = Path::new(PARENT).join("..").into_os_string();
            assert!(parse(&args).unwrap().is_err());
        }
        for stem in [
            "notes",
            &"f1".repeat(32),
            "../notes",
            "notes.md",
            &"A".repeat(64),
        ] {
            let args = ["--profile-dir", PARENT, "--import-note", PARENT, stem].map(OsString::from);
            assert_eq!(
                parse(&args).unwrap().is_ok(),
                stem == "notes" || stem.starts_with('f')
            );
        }
    }

    #[test]
    fn only_the_two_explicit_media_imports_can_request_a_read_only_explanation() {
        for flag in [
            "--import-favorites",
            "--import-queue",
            "--import-annotations",
            "--import-folder-skips",
        ] {
            let args = ["--profile-dir", PARENT, flag, PARENT, "--explain"].map(OsString::from);
            let parsed = parse(&args).unwrap().unwrap();
            assert!(parsed.explain);
            assert_eq!(parsed.action.name(), &flag[2..]);
            assert_eq!(parsed.directory, Path::new(PARENT));
            for extra in ["--explain", "--confirm", "clip", "--private-window"] {
                let mut extended = args.to_vec();
                extended.push(extra.into());
                assert!(parse(&extended).unwrap().is_err());
            }
        }
        for args in [
            vec![
                "--profile-dir",
                PARENT,
                "--import-note",
                PARENT,
                "notes",
                "--explain",
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--import-preferences",
                PARENT,
                "--explain",
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--backup-profile",
                PARENT,
                "--explain",
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--backup-preferences",
                PARENT,
                "--explain",
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--restore-preferences",
                PARENT,
                "--explain",
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--import-queue",
                "--explain",
                PARENT,
            ],
            vec![
                "--profile-dir",
                PARENT,
                "--import-favorites",
                "relative",
                "--explain",
            ],
        ] {
            let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            assert!(parse(&args).unwrap().is_err());
        }
    }

    #[test]
    fn stale_echo_truncation_and_unbounded_input_are_not_consent() {
        let code = "a".repeat(64);
        for suffix in ["\n", "\r\n"] {
            assert_eq!(
                confirmed(format!("confirm {code}{suffix}").as_bytes(), &code),
                Ok(true)
            );
            assert_eq!(
                confirmed(format!("cancel{suffix}").as_bytes(), &code),
                Ok(false)
            );
        }
        assert_eq!(confirmed(&b""[..], &code), Ok(false));
        for bad in [
            format!("confirm {code}"),
            format!("confirm {code} \n"),
            format!("confirm {}\n", "b".repeat(64)),
            format!("yes {code}\n"),
            "a".repeat(8192),
        ] {
            assert!(confirmed(bad.as_bytes(), &code).is_err());
        }
    }
}
