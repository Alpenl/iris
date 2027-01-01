use super::Policy;
use std::{
    ffi::{OsStr, OsString},
    path::{Component, Path},
};

const USAGE: &str = "usage: iris --update-status [--assembly ABSOLUTE_DIR --build-sha256 HEX | --control ABSOLUTE_DIR --channel CHANNEL --install-type TYPE --repository OWNER/REPO]";
const POLICY_USAGE: &str = "usage: iris --profile-dir ABSOLUTE_PARENT (--update-status | --update-policy notify|pre-download|disabled)";
const EXPORT_USAGE: &str = "usage: iris --export-update-work EMPTY_ABSOLUTE_DIR --control ABSOLUTE_DIR --channel CHANNEL --install-type TYPE --repository OWNER/REPO";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command<'a> {
    Status(Query<'a>),
    Export {
        control: Control<'a>,
        destination: &'a Path,
    },
    Profile {
        selector: &'a [OsString],
        selected: Option<Policy>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Query<'a> {
    Current,
    Assembly {
        directory: &'a Path,
        digest: &'a str,
    },
    Control(Control<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Control<'a> {
    pub directory: &'a Path,
    pub channel: &'a str,
    pub install_type: &'a str,
    pub repository: &'a str,
}

fn directory(value: &OsStr) -> Result<&Path, &'static str> {
    let path = Path::new(value);
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return Err(USAGE);
    }
    if !path.is_absolute()
        || path.parent().is_none()
        || value.as_encoded_bytes().starts_with(b"//")
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(USAGE);
    }
    Ok(path)
}

fn field(value: &OsStr) -> Result<&str, &'static str> {
    value
        .to_str()
        .filter(|s| !s.is_empty() && !s.starts_with("--") && s.len() <= 256)
        .ok_or(USAGE)
}

fn query(args: &[OsString]) -> Result<Query<'_>, &'static str> {
    match args {
        [] => Ok(Query::Current),
        [flag, root, pin, digest] if flag == "--assembly" && pin == "--build-sha256" => {
            Ok(Query::Assembly {
                directory: directory(root)?,
                digest: field(digest)?,
            })
        }
        [
            flag,
            root,
            scope,
            channel,
            form,
            install_type,
            origin,
            repository,
        ] if flag == "--control"
            && scope == "--channel"
            && form == "--install-type"
            && origin == "--repository" =>
        {
            Ok(Query::Control(Control {
                directory: directory(root)?,
                channel: field(channel)?,
                install_type: field(install_type)?,
                repository: field(repository)?,
            }))
        }
        _ => Err(USAGE),
    }
}

/// Never scan media names or consume an option after a literal separator.
pub(super) fn parse(args: &[OsString]) -> Option<Result<Command<'_>, &'static str>> {
    let (flag, rest) = args.split_first()?;
    if flag == "--update-status" {
        return Some(query(rest).map(Command::Status));
    }
    if flag == "--export-update-work" {
        let Some((output, scope)) = rest.split_first() else {
            return Some(Err(EXPORT_USAGE));
        };
        let (Ok(destination), Ok(Query::Control(control))) = (directory(output), query(scope))
        else {
            return Some(Err(EXPORT_USAGE));
        };
        return Some(Ok(Command::Export {
            control,
            destination,
        }));
    }
    if flag == "--update-policy" {
        return Some(Err(POLICY_USAGE));
    }
    let [_, operation, tail @ ..] = rest else {
        return None;
    };
    if flag != "--profile-dir" {
        return None;
    }
    let selected = match (operation.to_str()?, tail) {
        ("--update-status", []) => None,
        ("--update-policy", [value]) => {
            let Ok(choice) = Policy::from_preference(value.as_encoded_bytes()) else {
                return Some(Err(POLICY_USAGE));
            };
            Some(choice)
        }
        ("--update-policy" | "--update-status", _) => return Some(Err(POLICY_USAGE)),
        _ => return None,
    };
    // Use the normal desktop selector to validate the location, including
    // platform path rules, fixture exclusions and the original profile lock.
    Some(Ok(Command::Profile {
        selector: &args[..2],
        selected,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn policy_requires_an_explicit_normal_profile_and_a_single_exact_choice() {
        let root = if cfg!(windows) {
            r"C:\profile"
        } else {
            "/profile"
        };
        let selector = args(&["--profile-dir", root]);
        for (value, expected) in [
            ("notify", Policy::Notify),
            ("pre-download", Policy::PreDownload),
            ("disabled", Policy::Disabled),
        ] {
            let request = args(&["--profile-dir", root, "--update-policy", value]);
            assert_eq!(
                parse(&request),
                Some(Ok(Command::Profile {
                    selector: &selector,
                    selected: Some(expected),
                }))
            );
        }
        let status = args(&["--profile-dir", root, "--update-status"]);
        assert_eq!(
            parse(&status),
            Some(Ok(Command::Profile {
                selector: &selector,
                selected: None,
            }))
        );
        for rejected in [
            &["--update-policy", "disabled"][..],
            &["--profile-dir", root, "--update-policy"],
            &["--profile-dir", root, "--update-policy", "auto"],
            &["--profile-dir", root, "--update-policy", "--safe-mode"],
            &[
                "--profile-dir",
                root,
                "--update-policy",
                "disabled",
                "--confirm",
            ],
            &["--profile-dir", root, "--update-policy", "notify", "movie"],
            &["--profile-dir", root, "--update-status", "--install"],
            &["--profile-dir", root, "--update-status", "--private-window"],
        ] {
            assert!(parse(&args(rejected)).unwrap().is_err(), "{rejected:?}");
        }
        for prefix in [
            "--",
            "movie.mp4",
            "--safe-mode",
            "--private-window",
            "--portable",
            "--dev-profile",
        ] {
            let cmd = [prefix, "--profile-dir", root, "--update-policy", "disabled"];
            assert!(parse(&args(&cmd)).is_none());
        }
        assert!(parse(&args(&["--profile-dir", root, "--", "--update-policy"])).is_none());
        assert!(parse(&args(&["--profile-dir", root, "--backup-profile", root])).is_none());
    }

    #[test]
    fn update_status_only_claims_the_explicit_first_switch() {
        assert_eq!(
            parse(&args(&["--update-status"])),
            Some(Ok(Command::Status(Query::Current)))
        );
        assert!(parse(&[]).is_none());
        for prefix in [
            "--",
            "movie.mp4",
            "--safe-mode",
            "--private-window",
            "--check-startup",
        ] {
            assert!(parse(&args(&[prefix, "--update-status"])).is_none());
        }
        for suffix in [
            "--safe-mode",
            "--private-window",
            "--",
            "media.mp4",
            "--download",
            "--install",
            "--check-startup",
        ] {
            assert_eq!(parse(&args(&["--update-status", suffix])), Some(Err(USAGE)));
        }
    }

    #[test]
    fn both_checks_require_explicit_local_input_and_separate_expectations() {
        let root = if cfg!(windows) {
            r"C:\staging"
        } else {
            "/staging"
        };
        let staged = args(&[
            "--update-status",
            "--assembly",
            root,
            "--build-sha256",
            "digest",
        ]);
        let control = args(&[
            "--update-status",
            "--control",
            root,
            "--channel",
            "dev",
            "--install-type",
            "windows-zip",
            "--repository",
            "owner/next",
        ]);
        assert!(matches!(
            parse(&staged),
            Some(Ok(Command::Status(Query::Assembly { .. })))
        ));
        assert!(matches!(
            parse(&control),
            Some(Ok(Command::Status(Query::Control(_))))
        ));
        let mut export = args(&["--export-update-work", root]);
        export.extend_from_slice(&control[1..]);
        assert!(matches!(parse(&export), Some(Ok(Command::Export { .. }))));
        for end in 1..export.len() {
            assert_eq!(parse(&export[..end]), Some(Err(EXPORT_USAGE)));
        }
        export[1] = "relative".into();
        assert_eq!(parse(&export), Some(Err(EXPORT_USAGE)));
        export[1] = root.into();
        export.push("--confirm".into());
        assert_eq!(parse(&export), Some(Err(EXPORT_USAGE)));
        for first in ["--", "--safe-mode", "--private-window", "movie.mp4"] {
            let mut combined = args(&[first]);
            combined.extend_from_slice(&export[..export.len() - 1]);
            assert!(parse(&combined).is_none());
        }
        for mut request in [staged, control] {
            for end in 2..request.len() {
                assert_eq!(parse(&request[..end]), Some(Err(USAGE)));
            }
            for invalid in ["relative", "//remote/share", "https://invalid.example/"] {
                request[2] = invalid.into();
                assert_eq!(parse(&request), Some(Err(USAGE)));
            }
        }
    }
}
