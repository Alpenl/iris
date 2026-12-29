#![cfg(feature = "devtools")]
//! Only the developer build recognizes a restart fixture or its diagnostics.
use std::{ffi::OsString, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Window,
    Init,
    Inspect,
    Hold,
    Configure,
    Import(PathBuf),
}

pub(crate) struct Selection {
    pub(super) path: PathBuf,
    pub(super) action: Operation,
}

pub(super) fn recognizes(flag: &str) -> bool {
    matches!(flag, "--probe-profile" | "--dev-profile")
}

pub(super) fn parse(args: &mut impl Iterator<Item = OsString>) -> Result<Selection, &'static str> {
    const BAD: &str = "invalid temporary profile request";
    let headless = args.next().as_deref().and_then(|arg| arg.to_str()) == Some("--probe-profile");
    let path = PathBuf::from(args.next().ok_or(BAD)?);
    if path.as_os_str().as_encoded_bytes().starts_with(b"--") {
        return Err(BAD);
    }
    let action = if headless {
        let action = match args.next().as_deref().and_then(|a| a.to_str()) {
            Some("init") => Operation::Init,
            Some("inspect") => Operation::Inspect,
            Some("hold") => Operation::Hold,
            Some("configure") => Operation::Configure,
            Some("import") => Operation::Import(PathBuf::from(args.next().ok_or(BAD)?)),
            _ => return Err(BAD),
        };
        if args.next().is_some() {
            return Err(BAD);
        }
        action
    } else {
        Operation::Window
    };
    Ok(Selection { path, action })
}

#[cfg(test)]
mod tests {
    use super::super::{
        super::Launch,
        selection::{Request, parse as parse_launch},
    };
    use super::*;

    fn check(args: &[&str]) -> Result<(Launch, Option<Request>), &'static str> {
        parse_launch(args.iter().map(OsString::from))
    }

    #[test]
    fn a_dev_profile_cannot_be_attached_to_a_restricted_or_noninteractive_startup() {
        for flag in [
            "--private-window",
            "--safe-mode",
            "--check-startup",
            "--probe-video",
        ] {
            assert!(check(&["--dev-profile", "dir", flag, "clip.y4m"]).is_err());
            assert!(check(&[flag, "--dev-profile", "dir"]).is_err());
        }
        assert!(check(&["--probe-profile", "dir", "init", "extra"]).is_err());
        assert!(check(&["--probe-profile", "dir", "import"]).is_err());
        assert!(check(&["--dev-profile"]).is_err());
        let (ordinary, profile) = check(&["--", "--dev-profile", "--probe-profile"]).unwrap();
        assert_eq!(ordinary.paths.len(), 2);
        assert!(profile.is_none());
    }

    #[test]
    fn only_explicit_ordinary_windows_receive_files() {
        let (launch, selection) = check(&["--dev-profile", "dir", "--", "clip.y4m"]).unwrap();
        let Some(Request::Fixture(request)) = selection else {
            panic!("missing fixture")
        };
        assert_eq!(request.path, PathBuf::from("dir"));
        assert_eq!(request.action, Operation::Window);
        assert_eq!(launch.paths, [PathBuf::from("clip.y4m")]);
        let (launch, selection) = check(&["--probe-profile", "dir", "import", "media"]).unwrap();
        assert!(launch.paths.is_empty());
        let Some(Request::Fixture(request)) = selection else {
            panic!("missing fixture")
        };
        assert_eq!(request.action, Operation::Import("media".into()));
    }
}
