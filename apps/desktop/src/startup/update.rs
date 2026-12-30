//! Explicit offline commands before the desktop opens a window. Only a
//! separately selected, confirmed local preference can publish anything.
mod command;
mod preference;

use command::{Command, Query};
use iris_updater::recovery::{
    Action, Failure, Mode, Policy, Request,
    status::{self, Installation, Phase, Selection},
};
use std::{
    ffi::OsString,
    io::{self, Write},
};

const MODE: Mode = Mode::Offline;
type Result<T> = std::result::Result<T, &'static str>;

fn unavailable(reason: Failure) -> &'static str {
    match reason {
        Failure::NotReady => "update record in use, retry after the other operation finishes",
        Failure::Disabled => "update checks unavailable for this installation or session",
        Failure::Trust => {
            "update identity, policy or build digest mismatch, keep the original files"
        }
        Failure::DamagedPackage => {
            "staged player missing or its digest differs from the pinned build"
        }
        Failure::InvalidRecord => {
            "missing, unsafe or invalid Next update record, preserve all copies"
        }
        Failure::Io(_) => {
            "Next update files inaccessible or changed, preserve all copies and retry"
        }
        _ => "Next update check unavailable, preserve all copies",
    }
}

fn action(preference: Policy, request: Request) -> &'static str {
    match preference.action(MODE, request) {
        Action::Stop => "stopped",
        Action::Notify => "notify",
        Action::Stage => "stage",
    }
}

fn decisions(preference: Policy) -> String {
    format!(
        "automatic-check={} check-now={} download={} install=blocked",
        action(preference, Request::Automatic),
        action(preference, Request::CheckNow),
        action(preference, Request::DownloadNow)
    )
}

fn installation(info: Installation, evidence: &str) -> String {
    let reason = if info.install_type == "linux-extracted" {
        "manual-installation"
    } else {
        "no-trusted-next-source"
    };
    format!(
        "scope={evidence} channel={} install-type={} version={} build={} package-policy={} signature=unsigned reason={reason}",
        info.channel,
        info.install_type,
        info.version,
        info.build,
        info.policy.preference()
    )
}

fn recovery(record: Selection) -> String {
    let phase = match record.phase {
        Phase::Selected if record.retained => "phase=committed preserve=current-work".to_owned(),
        Phase::Selected => "phase=selected preserve=current-pair".to_owned(),
        Phase::Prepared(sequence) => {
            format!("phase=prepared uncommitted={sequence} preserve=selected-pair")
        }
        Phase::Trial(sequence) => {
            format!("phase=trial uncommitted={sequence} preserve=selected-pair")
        }
    };
    let protection = if record.retained { " no-downgrade" } else { "" };
    format!(
        "scope=selector-only selected={} data-format={} retained={} {phase}{protection} recovery=blocked reason=requires-live-authorization-and-program-profile-verification",
        record.sequence, record.data_format, record.retained
    )
}

fn current_player() -> Result<String> {
    let path = std::env::current_exe().map_err(|_| "cannot identify the current player")?;
    Ok(match status::installed(&path, MODE).map_err(unavailable)? {
        Some(info) => installation(info, "local-policy-only"),
        None => "scope=current-player reason=no-next-installation-record".to_owned(),
    })
}

fn report(query: Query<'_>) -> Result<String> {
    let details = match query {
        Query::Current => current_player()?,
        Query::Assembly { directory, digest } => {
            let info = status::staged_player(directory, digest, MODE).map_err(unavailable)?;
            installation(info, "player-and-policy-match-build-digest")
        }
        Query::Control {
            directory,
            channel,
            install_type,
            repository,
        } => {
            let record = status::selector(directory, channel, install_type, repository, MODE)
                .map_err(unavailable)?;
            recovery(record)
        }
    };
    let default = Policy::default();
    Ok(format!(
        "iris-next: offline read-only default-policy={} {} {details}",
        default.preference(),
        decisions(default)
    ))
}

pub(crate) fn run(args: &[OsString]) -> Option<Result<()>> {
    let command = command::parse(args)?;
    crate::platform::console::attach_parent();
    Some(command.and_then(|command| {
        if ["IRIS_SETTINGS", "IRIS_DATA_DIR"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return Err("conflicting legacy environment");
        }
        let mut out = io::stdout().lock();
        let text = match command {
            Command::Status(query) => report(query)?,
            Command::Profile { selector, selected } => {
                preference::run(selector, selected, &mut out)?
            }
        };
        writeln!(out, "{text}").and_then(|()| out.flush()).map_err(
            |_| "update output unavailable, repeat the read-only status query for the selected profile or installation",
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_unbundled_binary_stays_offline_and_reports_why() {
        let text = report(Query::Current).unwrap();
        for field in [
            "offline read-only",
            "default-policy=notify",
            "automatic-check=stopped",
            "check-now=stopped",
            "download=stopped",
            "install=blocked",
            "reason=no-next-installation-record",
        ] {
            assert!(text.contains(field), "{field}");
        }
        assert!(!text.contains("latest") && !text.contains("://"));
    }

    #[test]
    fn missing_or_legacy_inputs_produce_a_safe_error_without_creating_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let directory = root.join("sensitive-name");
        for query in [
            Query::Assembly {
                directory: &directory,
                digest: &"1".repeat(64),
            },
            Query::Control {
                directory: &directory,
                channel: "dev",
                install_type: "macos-app",
                repository: "Alpenl/iris",
            },
        ] {
            let error = report(query).unwrap_err();
            assert!(!error.contains("sensitive-name") && !error.contains("Alpenl"));
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn offline_wins_over_all_automatic_and_manual_preferences() {
        for preference in [Policy::Notify, Policy::PreDownload, Policy::Disabled] {
            for request in [Request::Automatic, Request::CheckNow, Request::DownloadNow] {
                assert_eq!(action(preference, request), "stopped");
            }
        }
    }

    #[test]
    fn before_and_after_commit_require_different_preservation_advice() {
        let mut record = Selection {
            sequence: 7,
            data_format: 3,
            retained: true,
            phase: Phase::Trial(8),
        };
        for phase in [Phase::Trial(8), Phase::Prepared(8)] {
            record.phase = phase;
            let text = recovery(record);
            assert!(text.contains("selected=7") && text.contains("uncommitted=8"));
            assert!(text.contains("preserve=selected-pair") && text.contains("recovery=blocked"));
            // The previous commit can already contain new work when a
            // subsequent update is interrupted.
            assert!(text.contains("no-downgrade"));
            let first = recovery(Selection {
                retained: false,
                ..record
            });
            assert!(first.contains("preserve=selected-pair"));
            assert!(!first.contains("phase=committed"));
        }
        record.phase = Phase::Selected;
        let committed = recovery(record);
        assert!(committed.contains("preserve=current-work") && committed.contains("no-downgrade"));
        assert!(!committed.contains("uncommitted"));
    }

    #[test]
    fn control_query_reads_real_local_launcher_states_while_staying_offline() {
        use iris_updater::recovery::{
            Coordinator, Feed, LocalLauncher, Package, Pair, Program, Readiness, Release, Signed,
            Target,
        };

        // Disposable synthetic Ed25519 test vector for `iris-next-control-query-fixture-v1`.
        // Never participates in any product feed or signing workflow.
        const TEST_PUBKEY: [u8; 32] = [
            244, 186, 49, 86, 191, 133, 48, 35, 235, 108, 162, 49, 93, 143, 48, 163, 237, 200, 185,
            53, 35, 168, 97, 8, 63, 200, 158, 106, 167, 233, 247, 162,
        ];
        const TEST_BODY: &[u8] = b"iris-next-control-query-fixture-v1";
        const TEST_SIG: &[u8] =
            b"JohmCeHZCo7aSbftDHRsmlI6WY/xWBWf+9mm2PCDvcJFuA6tf41CKDs4tyLm9w5+VFvFkm9zv28alJRW0dhWCA==";
        const FEED_URL: &str =
            "https://github.com/fixture/next/releases/download/next-v1/feed.json";
        const READY: Readiness = Readiness {
            confirmed: true,
            playback_stopped: true,
            drafts_saved: true,
            jobs_resolved: true,
        };

        let (platform, arch, install_type) = if cfg!(windows) {
            ("windows", "x86_64", "windows-zip")
        } else if cfg!(target_os = "linux") {
            ("linux", "x86_64", "linux-appimage")
        } else if cfg!(target_arch = "x86_64") {
            ("macos", "x86_64", "macos-app")
        } else {
            ("macos", "arm64", "macos-app")
        };
        let target = Target {
            app_id: "io.github.alpenl.iris-next.dev".into(),
            channel: "dev".into(),
            platform: platform.into(),
            arch: arch.into(),
            install_type: install_type.into(),
            repository: "fixture/next".into(),
        };

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut local = LocalLauncher::new(&root).unwrap();
        let p1 = local.seed_program(4, &[("iris", b"v1-player")]).unwrap();
        let d1 = local
            .seed_profile(10, 1, 1, &[("bookmarks.tsv", b"saved")])
            .unwrap();
        let pair1 = Pair {
            program: p1,
            data: d1,
        };

        let v2_zip = root.join("v8-full.zip");
        LocalLauncher::build_full_zip(&v2_zip, &[("iris", b"v2-player")]).unwrap();
        let v2_tree = {
            let td = tempfile::tempdir().unwrap();
            let dir = td.path().canonicalize().unwrap();
            std::fs::write(dir.join("iris"), b"v2-player").unwrap();
            LocalLauncher::measure_program_tree(&dir).unwrap()
        };
        let full_url = FEED_URL.replace("feed.json", "v8-full.zip");
        let full_pkg: Package = LocalLauncher::file_package(&full_url, &v2_zip).unwrap();
        local.register_package(&full_url, v2_zip);

        let control_dir = local.control_dir();
        let query = || Query::Control {
            directory: &control_dir,
            channel: &target.channel,
            install_type: &target.install_type,
            repository: &target.repository,
        };

        // 1. While Coordinator holds the exclusive lock, Query::Control fails closed as NotReady.
        let coord = Coordinator::initialize(
            &control_dir,
            target.clone(),
            Mode::Online,
            pair1,
            &mut local,
        )
        .unwrap();
        assert_eq!(
            report(query()).unwrap_err(),
            "update record in use, retry after the other operation finishes"
        );
        drop(coord);

        // 2. Selected state (initial clean pair, retained=false).
        let selected = report(query()).unwrap();
        for expected in [
            "offline read-only",
            "automatic-check=stopped",
            "check-now=stopped",
            "download=stopped",
            "install=blocked",
            "selected=4",
            "data-format=1",
            "retained=false",
            "phase=selected",
            "recovery=blocked",
        ] {
            assert!(selected.contains(expected), "{expected} not in {selected}");
        }

        // 3. Interrupted Trial state (probe fails before commit -> Trial(8) persisted).
        let feed = Feed {
            policy: Policy::PreDownload,
            pinned_url: FEED_URL,
            next_keys: &[TEST_PUBKEY],
        };
        let signed = || Signed {
            source_url: FEED_URL,
            bytes: TEST_BODY,
            signature: TEST_SIG,
        };
        let make_release = || Release {
            target: target.clone(),
            program: Program {
                sequence: 8,
                tree: v2_tree,
            },
            data_format: 2,
            full: Package {
                url: full_pkg.url.clone(),
                size: full_pkg.size,
                sha256: full_pkg.sha256,
            },
            delta: None,
        };
        let mut coord = Coordinator::open(&control_dir, target.clone(), Mode::Online).unwrap();
        let offer = coord
            .check(
                &feed,
                Request::DownloadNow,
                signed(),
                |_| Ok(make_release()),
                &mut local,
            )
            .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        local.set_probe_failure(Some(Failure::Unhealthy));
        assert_eq!(
            coord.install(staged, READY, &mut local).err(),
            Some(Failure::Unhealthy)
        );
        drop(coord);

        let trial = report(query()).unwrap();
        for expected in [
            "offline read-only",
            "selected=4",
            "data-format=1",
            "retained=false",
            "phase=trial uncommitted=8 preserve=selected-pair",
            "recovery=blocked",
        ] {
            assert!(trial.contains(expected), "{expected} not in {trial}");
        }

        // 4. Resume clears Trial, then healthy install commits (retained=true, no-downgrade).
        local.set_probe_failure(None);
        let mut coord = Coordinator::open(&control_dir, target.clone(), Mode::Online).unwrap();
        coord.resume(&mut local).unwrap();
        let offer = coord
            .check(
                &feed,
                Request::DownloadNow,
                signed(),
                |_| Ok(make_release()),
                &mut local,
            )
            .unwrap();
        let staged = coord.stage(offer, &mut local).unwrap();
        coord.install(staged, READY, &mut local).unwrap();
        drop(coord);

        let committed = report(query()).unwrap();
        for expected in [
            "offline read-only",
            "automatic-check=stopped",
            "install=blocked",
            "selected=8",
            "data-format=2",
            "retained=true",
            "phase=committed preserve=current-work no-downgrade",
            "recovery=blocked",
        ] {
            assert!(
                committed.contains(expected),
                "{expected} not in {committed}"
            );
        }
    }
}
