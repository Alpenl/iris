//! Only a leading selector can grant a profile. Leave mode selection and
//! literal file names after the end-of-options marker to the launch parser.
use super::super::{Launch, Mode};
#[cfg(feature = "devtools")]
use super::command;
use std::{
    ffi::OsString,
    path::{Component, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Window,
    Initialize,
    Verify,
}

pub(crate) enum Target {
    Directory(PathBuf),
    Portable,
}

pub(crate) enum Request {
    Persistent(Target, Action),
    #[cfg(feature = "devtools")]
    Fixture(command::Selection),
}

pub(crate) fn parse(
    args: impl Iterator<Item = OsString>,
) -> Result<(Launch, Option<Request>), &'static str> {
    const BAD: &str = "usage: iris (--profile-dir ABSOLUTE_PARENT | --portable) [--init-profile | --verify-profile | [--] files...]";
    let mut args = args.peekable();
    let request = match args.peek().and_then(|arg| arg.to_str()) {
        Some("--profile-dir" | "--portable") => {
            let target =
                if args.next().as_deref().and_then(|arg| arg.to_str()) == Some("--portable") {
                    Target::Portable
                } else {
                    let parent = PathBuf::from(args.next().ok_or(BAD)?);
                    if !parent.is_absolute()
                        || parent.components().any(|part| part == Component::ParentDir)
                    {
                        return Err(BAD);
                    }
                    Target::Directory(parent)
                };
            let action = match args.peek().and_then(|arg| arg.to_str()) {
                Some("--init-profile") => Action::Initialize,
                Some("--verify-profile") => Action::Verify,
                _ => Action::Window,
            };
            if action != Action::Window {
                args.next();
                if args.next().is_some() {
                    return Err(BAD);
                }
            }
            Request::Persistent(target, action)
        }
        #[cfg(feature = "devtools")]
        Some(flag) if command::recognizes(flag) => Request::Fixture(command::parse(&mut args)?),
        _ => return Launch::parse(args).map(|launch| (launch, None)),
    };
    let launch = Launch::parse(args)?;
    if launch.mode != Mode::Normal || launch.check {
        return Err(BAD);
    }
    Ok((launch, Some(request)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(args: &[&str]) -> Result<(Launch, Option<Request>), &'static str> {
        parse(args.iter().map(OsString::from))
    }

    #[cfg(windows)]
    const PARENT: &str = r"C:\explicit";
    #[cfg(not(windows))]
    const PARENT: &str = "/explicit";

    #[test]
    fn an_explicit_location_has_distinct_window_initialization_and_verification_actions() {
        let (launch, request) =
            check(&["--profile-dir", PARENT, "movie", "--", "--portable"]).unwrap();
        assert_eq!(launch.paths, ["movie", "--portable"].map(PathBuf::from));
        assert_eq!(launch.literal, 1);
        assert!(
            matches!(request, Some(Request::Persistent(Target::Directory(path), Action::Window)) if path == std::path::Path::new(PARENT))
        );
        for (flag, action) in [
            ("--init-profile", Action::Initialize),
            ("--verify-profile", Action::Verify),
        ] {
            let (launch, choice) = check(&["--portable", flag]).unwrap();
            assert!(launch.paths.is_empty());
            assert!(
                matches!(choice, Some(Request::Persistent(Target::Portable, purpose)) if purpose == action)
            );
            assert!(check(&["--profile-dir", PARENT, flag, "movie"]).is_err());
            assert!(check(&["--portable", flag, "--"]).is_err());
            assert!(check(&[flag]).is_err());
        }
        let (plain, none) =
            check(&["--", "--profile-dir", "--portable", "--init-profile"]).unwrap();
        assert!(none.is_none());
        assert_eq!(plain.paths.len(), 3);
    }

    #[test]
    fn a_profile_cannot_be_inferred_from_media_or_combined_with_another_mode() {
        for option in [
            "--private-window",
            "--safe-mode",
            "--check-startup",
            "--probe-video",
            "--probe-profile",
            "--dev-profile",
            "--profile-dir",
            "--portable",
        ] {
            assert!(
                check(&["--profile-dir", PARENT, option, PARENT]).is_err(),
                "{option}"
            );
            assert!(check(&["--portable", option, PARENT]).is_err(), "{option}");
            assert!(
                check(&[option, "--profile-dir", PARENT]).is_err(),
                "{option}"
            );
            assert!(check(&[option, PARENT, "--portable"]).is_err(), "{option}");
        }
        for bad in ["", "relative", "--portable", "--", "relative/.."] {
            assert!(check(&["--profile-dir", bad]).is_err());
        }
        assert!(check(&["--profile-dir"]).is_err());
        assert!(check(&["media", "--profile-dir", PARENT]).is_err());
        assert!(check(&["media", "--portable"]).is_err());
        assert!(check(&["--portable", "--verify-profile", "--init-profile"]).is_err());
    }

    #[cfg(not(feature = "devtools"))]
    #[test]
    fn production_selection_does_not_admit_fixture_operations() {
        assert!(check(&["--probe-profile", PARENT, "inspect"]).is_err());
        assert!(check(&["--dev-profile", PARENT]).is_err());
    }
}
