use std::{
    ffi::{OsStr, OsString},
    path::{Component, Path},
};

const USAGE: &str = "usage: iris --update-status [--assembly ABSOLUTE_DIR --build-sha256 HEX | --control ABSOLUTE_DIR --channel CHANNEL --install-type TYPE --repository OWNER/REPO]";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Query<'a> {
    Current,
    Assembly {
        directory: &'a Path,
        digest: &'a str,
    },
    Control {
        directory: &'a Path,
        channel: &'a str,
        install_type: &'a str,
        repository: &'a str,
    },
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
            Ok(Query::Control {
                directory: directory(root)?,
                channel: field(channel)?,
                install_type: field(install_type)?,
                repository: field(repository)?,
            })
        }
        _ => Err(USAGE),
    }
}

/// Never scan media names or consume an option after a literal separator.
pub(super) fn parse(args: &[OsString]) -> Option<Result<Query<'_>, &'static str>> {
    let (flag, rest) = args.split_first()?;
    (flag == "--update-status").then(|| query(rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn update_status_only_claims_the_explicit_first_switch() {
        assert_eq!(parse(&args(&["--update-status"])), Some(Ok(Query::Current)));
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
        assert!(matches!(parse(&staged), Some(Ok(Query::Assembly { .. }))));
        assert!(matches!(parse(&control), Some(Ok(Query::Control { .. }))));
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
