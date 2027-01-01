//! A finite, single-threaded dev/test session. Only successful candidates can
//! replace the last published value. Failed revisions preserve the previous live instance.
use crate::{
    input::{self, Deadline},
    samples,
    viewer::SampleFile,
};
use iris_api::v2::Capability;
use std::{
    collections::BTreeSet,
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
    pub sample_file: Option<SampleFile>,
    pub deadline: Deadline,
    pub plain: bool,
    pub expected_position: Option<f64>,
    pub sha256: Option<String>,
    pub invocations: Vec<String>,
    pub grants: Option<BTreeSet<Capability>>,
    pub script_test: bool,
}

fn local_path(arg: OsString) -> Option<PathBuf> {
    (input::local(&arg) && !arg.to_string_lossy().starts_with('-')).then(|| arg.into())
}

fn parse_target_id(arg: OsString) -> Option<String> {
    let text = arg.to_str()?;
    (!text.is_empty()
        && text.len() <= 128
        && !text.starts_with('-')
        && input::local(&arg)
        && iris_api::validate_single_line(text, 128).is_ok())
    .then(|| text.to_owned())
}

fn parse_grant(arg: OsString) -> Option<Capability> {
    let cap = samples::parse_capability(arg.to_str()?)?;
    samples::is_allowed_script_capability(cap).then_some(cap)
}

pub fn parse(args: Vec<OsString>) -> Option<Options> {
    let mut args = args.into_iter();
    let (mut seconds, mut stop_file, mut deno, mut reference, mut sha256) =
        (None, None, None, None, None);
    let (mut plain, mut no_grants, mut invocations) = (false, false, Vec::new());
    let mut explicit_grants: Option<BTreeSet<Capability>> = None;
    let mut sample_file = None;
    let path = loop {
        let arg = args.next()?;
        match arg.to_str() {
            Some("--watch") if seconds.is_none() => {
                let d = args.next()?.to_str()?.parse::<u64>().ok()?;
                seconds = Some((1..=120).contains(&d).then_some(d)?);
            }
            Some("--stop-file") if stop_file.is_none() => {
                stop_file = Some(local_path(args.next()?)?)
            }
            Some("--deno") if deno.is_none() => {
                let bin = local_path(args.next()?)?;
                deno = Some(bin.is_absolute().then_some(bin)?);
            }
            Some("--sdk-reference") if reference.is_none() => {
                reference = Some(local_path(args.next()?)?)
            }
            Some("--sample-file") if sample_file.is_none() => {
                sample_file = Some(SampleFile::new(local_path(args.next()?)?));
            }
            Some("--sha256") if sha256.is_none() => {
                sha256 = Some(input::digest_arg(&args.next()?)?)
            }
            Some("--invoke") if invocations.len() < 32 => {
                invocations.push(parse_target_id(args.next()?)?)
            }
            Some("--grant") if !no_grants => {
                explicit_grants
                    .get_or_insert_default()
                    .insert(parse_grant(args.next()?)?);
            }
            Some("--no-grants") if !no_grants && explicit_grants.is_none() => {
                no_grants = true;
                explicit_grants = Some(BTreeSet::new());
            }
            Some("--plain") if !plain => plain = true,
            Some("--") => {
                let path = args.next()?;
                break input::local(&path).then(|| path.into())?;
            }
            _ => break local_path(arg)?,
        }
    };
    if args.next().is_some()
        || (stop_file.is_some() && seconds.is_none())
        || input::is_archive(&path) != sha256.is_some()
        || (sha256.is_some() && (seconds.is_some() || deno.is_some()))
    {
        return None;
    }
    let until = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    Some(Options {
        path,
        deno,
        reference,
        sample_file,
        plain,
        expected_position: None,
        sha256,
        invocations,
        grants: explicit_grants,
        script_test: false,
        deadline: Deadline { until, stop_file },
    })
}

pub fn parse_scenario(args: &[OsString]) -> Option<Options> {
    if let [flag, position, rest @ ..] = args
        && flag == "--expect-position"
    {
        let value = position.to_str()?.parse::<f64>().ok()?;
        let mut options = parse(rest.to_vec())?;
        if !value.is_finite()
            || value < 0.0
            || options.plain
            || options.deadline.until.is_some()
            || options.deno.is_some()
            || options.sample_file.is_some()
            || !options.invocations.is_empty()
            || options.grants.is_some()
        {
            return None;
        }
        options.expected_position = Some(value);
        return Some(options);
    }

    let mut options = parse(args.to_vec())?;
    if options.plain
        || options.deadline.until.is_some()
        || options.deadline.stop_file.is_some()
        || options.reference.is_some()
        || !options.invocations.is_empty()
        || options.grants.is_some()
    {
        return None;
    }
    options.script_test = true;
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

    fn parse_strs(args: &[&str]) -> Option<Options> {
        parse(args.iter().map(OsString::from).collect())
    }

    fn parse_scen(args: &[&str]) -> Option<Options> {
        parse_scenario(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn errors_never_displace_the_last_valid_instance_or_spin_the_output() {
        let mut state = Session::new();
        assert_eq!(
            (state.update(Err("missing")), state.revision),
            (Some("rejected"), 0)
        );
        assert_eq!(state.update(Ok("original")), Some("ready"));
        assert_eq!(state.update(Ok("original")), None);
        assert_eq!(state.update(Err("denied")), Some("rejected"));
        assert_eq!(state.update(Err("denied")), None);
        assert_eq!((state.current, state.revision), (Some("original"), 1));
        assert_eq!(state.update(Ok("original")), Some("restored"));
        assert_eq!(state.update(Ok("next")), Some("reloaded"));
        assert_eq!(
            (state.current, state.revision, state.failure),
            (Some("next"), 2, None)
        );
    }

    #[test]
    fn dev_requires_a_finite_watch_and_cannot_enable_writes_or_network_paths() {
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
            &["--grant", "net_http", "p"],
            &["--no-grants", "--grant", "read_state", "p"],
            &["p", "q"],
        ] {
            assert!(parse_strs(bad).is_none(), "{bad:?}");
        }
        let options = parse_strs(&[
            "--plain",
            "--watch",
            "120",
            "--sdk-reference",
            "edition",
            "--invoke",
            "counter.increment",
            "--grant",
            "read_state",
            "--",
            "-p",
        ])
        .unwrap();
        assert!(options.plain && options.deno.is_none() && options.deadline.until.is_some());
        assert_eq!(options.path, PathBuf::from("-p"));
        assert_eq!(options.reference, Some(PathBuf::from("edition")));
        assert_eq!(options.invocations, vec!["counter.increment"]);
        assert_eq!(
            options.grants,
            Some(BTreeSet::from([Capability::ReadState]))
        );
        assert!(parse_strs(&["p"]).unwrap().deadline.until.is_none());
    }

    #[test]
    fn preview_only_accepts_a_single_digest_for_a_one_shot_archive() {
        let (hash, package) = ("AB".repeat(32), "preview.irisplugin");
        let options = parse_strs(&["--plain", "--sha256", &hash, "--", package]).unwrap();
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
            assert!(parse_strs(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn archive_scenarios_require_a_digest_selected_outside_the_package() {
        let hash = "ab".repeat(32);
        assert_eq!(
            parse_scen(&[
                "--expect-position",
                "5",
                "--sha256",
                &hash,
                "sample.irisplugin"
            ])
            .unwrap()
            .sha256
            .as_ref(),
            Some(&hash)
        );
        assert!(parse_scen(&["--expect-position", "5", "sample.irisplugin"]).is_none());
        assert!(parse_scen(&["--expect-position", "5", "--sha256", &hash, "sample"]).is_none());
        assert!(parse_scen(&["--expect-position", "5", "sample"]).is_some());
        assert!(parse_scen(&["counter"]).unwrap().script_test);
        assert!(parse_scen(&["sample.irisplugin"]).is_none());
        assert!(
            parse_scen(&["--sha256", &hash, "sample.irisplugin"])
                .unwrap()
                .script_test
        );
    }

    #[test]
    fn a_seek_scenario_is_finite_and_never_enables_tools_or_watching() {
        assert_eq!(
            parse_scen(&[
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
            assert!(parse_scen(bad).is_none());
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
        assert_eq!((status, state.revision), (0, 1));
        assert_eq!(events, [(Some("active"), "stopped", Some("cancelled"))]);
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
                |s, p, r| {
                    events.push((s.failure, p, r));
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
        assert_eq!(
            Deadline {
                until: Some(Instant::now()),
                stop_file: None
            }
            .stopped(),
            Some("timeout")
        );
        let marker = PathBuf::from(option_env!("CARGO_MANIFEST_DIR").unwrap_or("tools/cli"))
            .join("Cargo.toml");
        assert_eq!(
            Deadline {
                until: None,
                stop_file: Some(marker)
            }
            .stopped(),
            Some("cancelled")
        );
    }
}
