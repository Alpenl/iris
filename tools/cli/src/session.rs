//! A finite, single-threaded preview session. Only successful candidates can
//! replace the last published value. No grants or handles are kept here.
use crate::input::{self, Deadline};
use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct Options {
    pub path: PathBuf,
    pub deno: Option<PathBuf>,
    pub reference: Option<PathBuf>,
    pub deadline: Deadline,
    pub plain: bool,
    pub expected_position: Option<f64>,
    pub sha256: Option<String>,
}

fn local_path(arg: OsString) -> Option<PathBuf> {
    (input::local(&arg) && !arg.to_string_lossy().starts_with('-')).then(|| arg.into())
}

pub fn parse(args: Vec<OsString>) -> Option<Options> {
    let mut args = args.into_iter();
    let mut seconds = None;
    let mut stop_file = None;
    let mut deno = None;
    let mut reference = None;
    let mut sha256 = None;
    let mut plain = false;
    let path = loop {
        let arg = args.next()?;
        match arg.to_str() {
            Some("--watch") if seconds.is_none() => {
                let duration = args.next()?.to_str()?.parse::<u64>().ok()?;
                if !(1..=120).contains(&duration) {
                    return None;
                }
                seconds = Some(duration);
            }
            Some("--stop-file") if stop_file.is_none() => {
                stop_file = Some(local_path(args.next()?)?)
            }
            Some("--deno") if deno.is_none() => {
                let binary = local_path(args.next()?)?;
                if !binary.is_absolute() {
                    return None;
                }
                deno = Some(binary)
            }
            Some("--sdk-reference") if reference.is_none() => {
                reference = Some(local_path(args.next()?)?)
            }
            Some("--sha256") if sha256.is_none() => {
                sha256 = Some(input::digest_arg(&args.next()?)?)
            }
            Some("--plain") if !plain => plain = true,
            Some("--") => {
                let path = args.next()?;
                if !input::local(&path) {
                    return None;
                }
                break path.into();
            }
            _ => break local_path(arg)?,
        }
    };
    // A reviewed archive is a single immutable input. Never poll it, run
    // external tools or fall back to resolving a neighboring source project.
    if args.next().is_some()
        || stop_file.is_some() && seconds.is_none()
        || input::is_archive(&path) != sha256.is_some()
        || sha256.is_some() && (seconds.is_some() || deno.is_some())
    {
        return None;
    }
    let until = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    Some(Options {
        path,
        deno,
        reference,
        plain,
        expected_position: None,
        sha256,
        deadline: Deadline { until, stop_file },
    })
}

pub fn parse_scenario(args: &[OsString]) -> Option<Options> {
    let [flag, position, rest @ ..] = args else {
        return None;
    };
    if flag != "--expect-position" {
        return None;
    }
    let value = position.to_str()?.parse::<f64>().ok()?;
    let mut options = parse(rest.to_vec())?;
    if !value.is_finite()
        || value < 0.0
        || options.plain
        || options.deadline.until.is_some()
        || options.deno.is_some()
    {
        return None;
    }
    options.expected_position = Some(value);
    Some(options)
}

pub struct Session<T, E> {
    pub revision: u32,
    pub current: Option<T>,
    pub failure: Option<E>,
}

impl<T: PartialEq, E: PartialEq> Session<T, E> {
    pub fn new() -> Self {
        Self {
            revision: 0,
            current: None,
            failure: None,
        }
    }

    pub fn run(
        &mut self,
        deadline: &Deadline,
        mut prepare: impl FnMut(Option<&T>) -> Result<T, E>,
        mut publish: impl FnMut(&Self, &'static str, Option<&'static str>) -> io::Result<()>,
    ) -> io::Result<u8> {
        loop {
            if let Some(reason) = deadline.stopped() {
                publish(self, "stopped", Some(reason))?;
                break;
            }
            let candidate = prepare(self.current.as_ref());
            // A cancellation during validation takes precedence over the new result.
            if let Some(reason) = deadline.stopped() {
                publish(self, "stopped", Some(reason))?;
                break;
            }
            if let Some(phase) = self.update(candidate) {
                publish(self, phase, None)?;
            }
            if deadline.until.is_none() {
                break;
            }
            // Check no more than four times a second. Cancellation is observed
            // during this idle interval as well as during child execution.
            for _ in 0..5 {
                if deadline.stopped().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(u8::from(self.current.is_none() || self.failure.is_some()))
    }

    fn update(&mut self, result: Result<T, E>) -> Option<&'static str> {
        match result {
            Err(error) if self.failure.as_ref() == Some(&error) => None,
            Err(error) => {
                self.failure = Some(error);
                Some("rejected")
            }
            Ok(candidate) if self.current.as_ref() == Some(&candidate) => {
                self.failure.take().map(|_| "restored")
            }
            Ok(candidate) => {
                self.failure = None;
                self.current = Some(candidate);
                self.revision += 1;
                Some(if self.revision == 1 {
                    "ready"
                } else {
                    "reloaded"
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_never_displace_the_last_valid_instance_or_spin_the_output() {
        let mut state = Session::new();
        assert_eq!(state.update(Err("missing")), Some("rejected"));
        assert_eq!(state.revision, 0);
        assert_eq!(state.update(Ok("original")), Some("ready"));
        assert_eq!(state.update(Ok("original")), None);
        assert_eq!(state.update(Err("denied")), Some("rejected"));
        assert_eq!(state.update(Err("denied")), None);
        assert_eq!(state.current, Some("original"));
        assert_eq!(state.revision, 1);
        assert_eq!(state.update(Ok("original")), Some("restored"));
        assert_eq!(state.update(Ok("next")), Some("reloaded"));
        assert_eq!(state.current, Some("next"));
        assert_eq!(state.revision, 2);
        assert_eq!(state.failure, None);
    }

    #[test]
    fn dev_requires_a_finite_watch_and_cannot_enable_writes_or_network_paths() {
        let parse = |args: &[&str]| parse(args.iter().map(OsString::from).collect());
        for bad in [
            &["--watch", "0", "p"][..],
            &["--watch", "121", "p"],
            &["--watch", "p"],
            &["--write", "p"],
            &["--allow-net", "p"],
            &["--deno", "deno", "p"],
            &["--stop-file", "stop", "p"],
            &[
                "--watch",
                "2",
                "--stop-file",
                "https://example.invalid",
                "p",
            ],
            &["--sdk-reference", "//server/share", "p"],
            &["p", "q"],
        ] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
        let options = parse(&[
            "--plain",
            "--watch",
            "120",
            "--sdk-reference",
            "edition",
            "--",
            "-p",
        ])
        .unwrap();
        assert!(options.plain);
        assert_eq!(options.path, PathBuf::from("-p"));
        assert_eq!(options.reference, Some(PathBuf::from("edition")));
        assert!(options.deno.is_none());
        assert!(options.deadline.until.is_some());
        assert!(parse(&["p"]).unwrap().deadline.until.is_none());
    }
    #[test]
    fn preview_only_accepts_a_single_digest_for_a_one_shot_archive() {
        let parse = |args: &[&str]| parse(args.iter().map(OsString::from).collect());
        let hash = "AB".repeat(32);
        let package = "preview.irisplugin";
        let options = parse(&["--plain", "--sha256", &hash, "--", package]).unwrap();
        assert_eq!(options.sha256, Some(hash.to_ascii_lowercase()));
        assert!(options.plain);
        for bad in [
            &[package][..],
            &["--sha256", "not-a-digest", package],
            &["--sha256", &hash, "--sha256", &hash, package],
            &["--sha256", &hash, "source"],
            &["--sha256", &hash, "mark.js"],
            &["--sha256", &hash, "--watch", "1", package],
            &["--sha256", &hash, "--deno", "/bin/deno", package],
            &[
                "--sha256",
                &hash,
                "--",
                "https://example.invalid/a.irisplugin",
            ],
        ] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn archive_scenarios_require_a_digest_selected_outside_the_package() {
        let parse =
            |args: &[&str]| parse_scenario(&args.iter().map(OsString::from).collect::<Vec<_>>());
        let hash = "ab".repeat(32);
        let options = parse(&[
            "--expect-position",
            "5",
            "--sha256",
            &hash,
            "sample.irisplugin",
        ])
        .unwrap();
        assert_eq!(options.sha256.as_ref(), Some(&hash));
        assert!(parse(&["--expect-position", "5", "sample.irisplugin"]).is_none());
        assert!(parse(&["--expect-position", "5", "--sha256", &hash, "sample"]).is_none());
        assert!(parse(&["--expect-position", "5", "sample"]).is_some());
    }

    #[test]
    fn a_seek_scenario_is_finite_and_never_enables_tools_or_watching() {
        let scenario =
            |args: &[&str]| parse_scenario(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(
            scenario(&[
                "--expect-position",
                "124.75",
                "--sdk-reference",
                "sdk",
                "project"
            ])
            .unwrap()
            .expected_position,
            Some(124.75)
        );
        for bad in [
            &["--expect-position", "NaN", "p"][..],
            &["--expect-position", "-1", "p"],
            &["--expect-position", "inf", "p"],
            &["--expect-position", "10", "--watch", "1", "p"],
            &["--expect-position", "10", "--deno", "/bin/deno", "p"],
            &["--expect-position", "10", "--plain", "p"],
        ] {
            assert!(scenario(bad).is_none());
        }
    }

    #[test]
    fn a_cancelled_in_progress_candidate_is_never_published() {
        let marker = crate::starter::temporary(&std::env::temp_dir());
        let deadline = Deadline {
            until: Some(Instant::now() + Duration::from_secs(3)),
            stop_file: Some(marker.clone()),
        };
        let mut state = Session::<_, ()>::new();
        assert_eq!(state.update(Ok("active")), Some("ready"));
        let mut events = Vec::new();
        let status = state
            .run(
                &deadline,
                |current| {
                    assert_eq!(current, Some(&"active"));
                    std::fs::File::create_new(&marker).unwrap();
                    Ok("late")
                },
                |state, phase, reason| {
                    events.push((state.current, phase, reason));
                    Ok(())
                },
            )
            .unwrap();
        std::fs::remove_file(marker).unwrap();
        assert_eq!(status, 0);
        assert_eq!(events, [(Some("active"), "stopped", Some("cancelled"))]);
        assert_eq!(state.revision, 1);
    }

    #[test]
    fn timeout_preserves_the_last_error_and_returns_failure_once() {
        let deadline = Deadline {
            until: Some(Instant::now() + Duration::from_millis(100)),
            stop_file: None,
        };
        let mut state = Session::<(), _>::new();
        let mut events = Vec::new();
        let status = state
            .run(
                &deadline,
                |_| Err("invalid"),
                |state, phase, reason| {
                    events.push((state.failure, phase, reason));
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(status, 1);
        assert_eq!(
            events,
            [
                (Some("invalid"), "rejected", None),
                (Some("invalid"), "stopped", Some("timeout"))
            ]
        );
    }

    #[test]
    fn deadlines_stop_on_expiry_or_a_local_marker() {
        let expired = Deadline {
            until: Some(Instant::now()),
            stop_file: None,
        };
        assert_eq!(expired.stopped(), Some("timeout"));
        let marker = PathBuf::from(option_env!("CARGO_MANIFEST_DIR").unwrap_or("tools/cli"))
            .join("Cargo.toml");
        let cancelled = Deadline {
            until: None,
            stop_file: Some(marker),
        };
        assert_eq!(cancelled.stopped(), Some("cancelled"));
    }
}
