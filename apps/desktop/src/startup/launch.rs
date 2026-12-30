//! Decide which inputs a window may receive before opening files or starting GPUI.
use std::{ffi::OsString, path::PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Normal,
    Safe,
    Private,
    #[cfg(feature = "devtools")]
    Probe,
}

impl Mode {
    /// An OS open event has no explicit target window. Never forward it to
    /// a private window, a recovery session, or a diagnostic probe.
    pub(crate) fn accepts_associations(self) -> bool {
        self == Self::Normal
    }

    /// A new peer may enter private mode. It cannot promote a restricted
    /// window to a regular one or leave recovery mode.
    pub(crate) fn allows_peer(self, destination: Self) -> bool {
        self == destination || (self == Self::Normal && destination == Self::Private)
    }

    pub(crate) fn indicator(self) -> Option<&'static str> {
        match self {
            Self::Safe => Some("安全模式（播放与修复）"),
            Self::Private => Some("隐私窗口（实验）"),
            _ => None,
        }
    }

    pub(crate) fn check_prefix(self) -> &'static str {
        match self {
            Self::Safe => "safe mode, ",
            Self::Private => "private window, ",
            _ => "",
        }
    }

    pub(crate) fn reports_selection(self) -> bool {
        matches!(self, Self::Normal | Self::Safe)
    }
}

pub(crate) struct Launch {
    pub(crate) mode: Mode,
    pub(crate) check: bool,
    pub(crate) paths: Vec<PathBuf>,
    /// Index of the first argument after the end-of-options marker.
    pub(crate) literal: usize,
}

impl Launch {
    pub(crate) fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self, &'static str> {
        const USAGE: &str = "usage: iris [--check-startup] [--safe-mode | --private-window] [--] [local files or folders...]";
        let mut check = false;
        let mut mode = Mode::Normal;
        let mut paths = Vec::new();
        for arg in args.by_ref() {
            match arg.to_str() {
                Some("--") => break,
                Some("--check-startup") if !check && paths.is_empty() => check = true,
                #[cfg(feature = "devtools")]
                Some("--probe-video") if !check && mode == Mode::Normal && paths.is_empty() => {
                    // The diagnostic accepts exactly one literal clip path.
                    mode = Mode::Probe;
                    break;
                }
                Some("--safe-mode") if mode == Mode::Normal => mode = Mode::Safe,
                Some("--private-window") if mode == Mode::Normal => mode = Mode::Private,
                _ if arg.as_encoded_bytes().starts_with(b"--") => return Err(USAGE),
                _ => paths.push(PathBuf::from(arg)),
            }
        }
        let literal = paths.len();
        paths.extend(args.map(PathBuf::from));
        #[cfg(feature = "devtools")]
        if mode == Mode::Probe
            && (paths.len() != 1 || paths[0].as_os_str().as_encoded_bytes().starts_with(b"--"))
        {
            return Err("the video probe requires its synthetic clip");
        }
        Ok(Self {
            mode,
            check,
            paths,
            literal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Launch, &'static str> {
        Launch::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn private_peers_stay_private_and_recovery_cannot_escape_its_mode() {
        assert!(Mode::Normal.allows_peer(Mode::Private));
        assert!(Mode::Normal.allows_peer(Mode::Normal));
        assert!(Mode::Private.allows_peer(Mode::Private));
        assert!(!Mode::Private.allows_peer(Mode::Normal));
        assert!(Mode::Safe.allows_peer(Mode::Safe));
        assert!(!Mode::Safe.allows_peer(Mode::Normal));
        assert!(!Mode::Safe.allows_peer(Mode::Private));
        #[cfg(feature = "devtools")]
        {
            assert!(!Mode::Probe.allows_peer(Mode::Private));
            assert!(!Mode::Probe.allows_peer(Mode::Normal));
            assert!(!Mode::Normal.allows_peer(Mode::Probe));
        }
    }

    #[test]
    fn normal_launch_still_accepts_associations_and_literal_option_names() {
        let normal = parse(&["--check-startup", "--", "--safe-mode"]).unwrap();
        assert_eq!(normal.mode, Mode::Normal);
        assert!(normal.mode.accepts_associations());
        assert!(normal.mode.reports_selection());
        assert_eq!(normal.mode.indicator(), None);
        assert_eq!(normal.mode.check_prefix(), "");
        assert_eq!(normal.paths, [PathBuf::from("--safe-mode")]);
        assert_eq!(normal.literal, 0);
    }

    #[test]
    fn safe_startup_keeps_explicit_inputs_without_accepting_later_associations() {
        let safe = parse(&["--check-startup", "--safe-mode", "clip.mp4"]).unwrap();
        assert!(safe.check);
        assert_eq!(safe.mode, Mode::Safe);
        assert!(!safe.mode.accepts_associations());
        assert!(safe.mode.indicator().is_some());
        assert_eq!(safe.paths, [PathBuf::from("clip.mp4")]);
        assert_eq!(safe.literal, 1);
        let reversed = parse(&["--safe-mode", "--check-startup"]).unwrap();
        assert!(reversed.check);
        assert_eq!(reversed.mode, Mode::Safe);
        let empty = parse(&["--safe-mode"]).unwrap();
        assert!(!empty.check);
        assert!(empty.paths.is_empty());
        assert_eq!(empty.mode, Mode::Safe);
    }

    #[test]
    fn the_first_separator_ends_option_and_url_interpretation() {
        let launch = parse(&[
            "file:///clip.mp4",
            "--safe-mode",
            "--",
            "--private-window",
            "--",
            "file:///literal.mp4",
        ])
        .unwrap();
        assert_eq!(launch.mode, Mode::Safe);
        assert_eq!(launch.literal, 1);
        assert_eq!(
            launch.paths,
            [
                "file:///clip.mp4",
                "--private-window",
                "--",
                "file:///literal.mp4"
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn ambiguous_or_unknown_modes_cannot_become_normal_launches() {
        for args in [
            ["--safe-mode", "--safe-mode"],
            ["--private-window", "--private-window"],
            ["--safe-mode", "--private-window"],
            ["--private-window", "--safe-mode"],
            ["--probe-video", "--safe-mode"],
            ["--safe-mode", "--probe-video"],
            ["--check-startup", "--probe-video"],
            ["clip.mp4", "--unknown"],
            ["clip.mp4", "--check-startup"],
            ["--check-startup", "--check-startup"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[cfg(not(feature = "devtools"))]
    #[test]
    fn release_build_has_no_development_or_probe_launch() {
        for diagnostic in ["--probe-video", "--probe-profile", "--dev-profile"] {
            assert!(parse(&[diagnostic, "clip.y4m"]).is_err());
            assert!(parse(&["--private-window", diagnostic]).is_err());
        }
    }

    #[test]
    fn private_window_takes_only_explicit_inputs_and_never_reports_selection() {
        let private = parse(&["--check-startup", "--private-window", "clip.mp4"]).unwrap();
        assert!(private.check);
        assert_eq!(private.mode, Mode::Private);
        assert!(!private.mode.accepts_associations());
        assert!(!private.mode.reports_selection());
        assert_eq!(private.mode.indicator(), Some("隐私窗口（实验）"));
        assert_eq!(private.mode.check_prefix(), "private window, ");
        assert_eq!(private.paths, [PathBuf::from("clip.mp4")]);
        let blank = parse(&["--private-window"]).unwrap();
        assert_eq!(blank.mode, Mode::Private);
        assert!(blank.paths.is_empty() && !blank.check);
        for selected in [
            "--profile-dir",
            "--portable",
            "--dev-profile",
            "--probe-profile",
        ] {
            assert!(parse(&["--private-window", selected]).is_err());
        }
        assert!(parse(&["--private-window", "--probe-video", "clip.y4m"]).is_err());
        assert!(parse(&["--probe-video", "clip.y4m", "--private-window"]).is_err());
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn probe_has_distinct_restricted_inputs() {
        let probe = parse(&["--probe-video", "clip.y4m"]).unwrap();
        assert_eq!(probe.mode, Mode::Probe);
        assert!(!probe.mode.accepts_associations());
        assert_eq!(probe.literal, 0);
    }
}
