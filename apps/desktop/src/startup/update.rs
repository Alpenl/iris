//! Explicit offline commands before the desktop opens a window. Only a
//! separately confirmed preference or export can publish local files.
mod command;
mod export;
mod preference;

use command::{Command, Control, Query};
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
            "staged files missing, changed or inconsistent with the pinned build"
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
            installation(info, "build-inputs-and-policy-match-digest")
        }
        Query::Control(Control {
            directory,
            channel,
            install_type,
            repository,
        }) => {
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
            Command::Export { control, destination } => export::run(control, destination, &mut out)?,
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

    fn assert_has(text: &str, fields: &str) {
        for field in fields.split('|') {
            assert!(text.contains(field), "{field} not in {text}");
        }
    }

    #[test]
    fn ordinary_unbundled_binary_stays_offline_and_reports_why() {
        let text = report(Query::Current).unwrap();
        assert_has(
            &text,
            "offline read-only|default-policy=notify|automatic-check=stopped|check-now=stopped|download=stopped|install=blocked|reason=no-next-installation-record",
        );
        assert!(!text.contains("latest") && !text.contains("://"));
    }

    #[test]
    fn missing_or_legacy_inputs_produce_a_safe_error_without_creating_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let directory = root.join("sensitive-name");
        let digest = "1".repeat(64);
        for query in [
            Query::Assembly {
                directory: &directory,
                digest: &digest,
            },
            Query::Control(Control {
                directory: &directory,
                channel: "dev",
                install_type: "macos-app",
                repository: "Alpenl/iris",
            }),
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
            assert_has(
                &text,
                "selected=7|uncommitted=8|preserve=selected-pair|recovery=blocked|no-downgrade",
            );
            let first = recovery(Selection {
                retained: false,
                ..record
            });
            assert!(first.contains("preserve=selected-pair") && !first.contains("phase=committed"));
        }
        record.phase = Phase::Selected;
        let committed = recovery(record);
        assert_has(&committed, "preserve=current-work|no-downgrade");
        assert!(!committed.contains("uncommitted"));
    }

    #[test]
    fn control_query_reads_real_local_launcher_states_while_staying_offline() {
        use iris_updater::recovery::{
            Coordinator, Feed, Health, LocalLauncher, Package, Pair, Program, Readiness, Release,
            Signed, Target, local::HostChecks,
        };

        // Disposable synthetic Ed25519 test vector for `iris-next-control-query-fixture-v1`.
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
        let mut local = LocalLauncher::new(&root, &target).unwrap();
        let checks = |healthy| HostChecks {
            authorize: Box::new(|_| Ok(())),
            verify_platform: Box::new(|_| Ok(())),
            authorize_repair: Box::new(|_| Err(Failure::Trust)),
            probe: Box::new(move |_| {
                Ok(Health {
                    main_window: healthy,
                    data_read_write: true,
                    native_backend: true,
                })
            }),
            disable_failed_extension: Box::new(|| Err(Failure::OptionalExtension)),
        };
        local.bind_host(checks(false));
        let synthetic_appimage = |tag: &[u8]| -> Vec<u8> {
            let mut img = vec![0u8; 64 + 96 + tag.len()];
            img[0..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            img[8..11].copy_from_slice(b"AI\x02");
            img[16..18].copy_from_slice(&2u16.to_le_bytes());
            img[18..20].copy_from_slice(&62u16.to_le_bytes());
            img[20..24].copy_from_slice(&1u32.to_le_bytes());
            img[64..68].copy_from_slice(b"hsqs");
            img[64 + 28..64 + 30].copy_from_slice(&4u16.to_le_bytes());
            img[64 + 30..64 + 32].copy_from_slice(&0u16.to_le_bytes());
            img[64 + 40..64 + 48].copy_from_slice(&(96u64 + tag.len() as u64).to_le_bytes());
            img[64 + 96..].copy_from_slice(tag);
            img
        };

        let (v1_name, v1_bytes, v2_name, v2_bytes, full_name, full_path) =
            if install_type == "linux-appimage" {
                let v1 = synthetic_appimage(b"v1-player");
                let v2 = synthetic_appimage(b"v2-player");
                let path = root.join("v8-full.AppImage");
                std::fs::write(&path, &v2).unwrap();
                (
                    "Iris Next Dev.AppImage",
                    v1,
                    "Iris Next Dev.AppImage",
                    v2,
                    "v8-full.AppImage",
                    path,
                )
            } else {
                let path = root.join("v8-full.zip");
                LocalLauncher::build_full_zip(&target, &path, &[("iris", b"v2-player")]).unwrap();
                (
                    "iris",
                    b"v1-player".to_vec(),
                    "iris",
                    b"v2-player".to_vec(),
                    "v8-full.zip",
                    path,
                )
            };

        let pair1 = Pair {
            program: local.seed_program(4, &[(v1_name, &v1_bytes)]).unwrap(),
            data: local
                .seed_profile(10, 1, 1, &[("bookmarks.tsv", b"saved")])
                .unwrap(),
        };

        let td = tempfile::tempdir().unwrap();
        let dir = td.path().canonicalize().unwrap();
        std::fs::write(dir.join(v2_name), &v2_bytes).unwrap();
        let v2_tree = LocalLauncher::measure_program_tree(&dir).unwrap();
        let full_url = FEED_URL.replace("feed.json", full_name);
        let full_pkg: Package = LocalLauncher::file_package(&full_url, &full_path).unwrap();
        local.register_package(&full_url, full_path);

        let control_dir = local.control_dir();
        let control = Control {
            directory: &control_dir,
            channel: &target.channel,
            install_type: &target.install_type,
            repository: &target.repository,
        };
        let query = || Query::Control(control);
        let rescue = tempfile::tempdir().unwrap();
        let output = rescue.path().canonicalize().unwrap();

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
        assert_eq!(
            export::session(control, &output, |_, _| panic!("busy selector")),
            Err("update record in use, retry after the other operation finishes")
        );
        drop(coord);

        // 2. Selected state (initial clean pair, retained=false).
        assert_has(
            &report(query()).unwrap(),
            "offline read-only|automatic-check=stopped|check-now=stopped|download=stopped|install=blocked|selected=4|data-format=1|retained=false|phase=selected|recovery=blocked",
        );

        // 3. Interrupted Trial state (probe fails before commit -> Trial(8) persisted).
        let feed = Feed {
            policy: Policy::PreDownload,
            pinned_url: FEED_URL,
            next_keys: &[TEST_PUBKEY],
        };
        let stage_v8 = |coord: &mut Coordinator, local: &mut LocalLauncher| {
            let signed = Signed {
                source_url: FEED_URL,
                bytes: TEST_BODY,
                signature: TEST_SIG,
            };
            let rel = Release {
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
            let offer = coord
                .check(&feed, Request::DownloadNow, signed, |_| Ok(rel), local)
                .unwrap();
            coord.stage(offer, local).unwrap()
        };

        let mut coord = Coordinator::open(&control_dir, target.clone(), Mode::Online).unwrap();
        let staged = stage_v8(&mut coord, &mut local);
        assert_eq!(
            coord.install(staged, READY, &mut local).err(),
            Some(Failure::Unhealthy)
        );
        drop(coord);

        assert_has(
            &report(query()).unwrap(),
            "offline read-only|selected=4|data-format=1|retained=false|phase=trial uncommitted=8 preserve=selected-pair|recovery=blocked",
        );
        // Neither an uncommitted trial nor a stale confirmation is an export source.
        let record = control_dir.join("update-pair.json");
        let trial = std::fs::read(&record).unwrap();
        std::fs::write(
            local.profile_generation(10, 2).join("work/bookmarks.tsv"),
            b"trial",
        )
        .unwrap();
        let mut cancelled = String::new();
        let preview = export::session(control, &output, |details, code| {
            assert_has(
                details,
                "selected=4|phase=trial|withdrawal-source=local withdrawn=false|files=1 bytes=5|install=blocked",
            );
            assert_eq!(code.len(), 64);
            assert!(matches!(
                Coordinator::open(&control_dir, target.clone(), Mode::Offline),
                Err(Failure::NotReady)
            ));
            cancelled = code.to_owned();
            Ok(false)
        })
        .unwrap();
        assert!(preview.contains("cancelled"));
        assert!(
            export::session(control, &output, |_, code| {
                assert_ne!(code, cancelled);
                crate::startup::maintenance::confirmed(
                    format!("confirm {cancelled}\n").as_bytes(),
                    code,
                )
            })
            .is_err()
        );
        assert_eq!(output.read_dir().unwrap().count(), 0);
        let done = export::session(control, &output, |_, _| Ok(true)).unwrap();
        assert_has(
            &done,
            "completed action=export-update-work|selected=4|phase=trial",
        );
        assert_eq!(
            std::fs::read(output.join("Iris-recovered-work/bookmarks.tsv")).unwrap(),
            b"saved"
        );
        assert_eq!(std::fs::read(&record).unwrap(), trial);

        // 4. Resume clears Trial, then healthy install commits (retained=true, no-downgrade).
        local.bind_host(checks(true));
        let mut coord = Coordinator::open(&control_dir, target.clone(), Mode::Online).unwrap();
        coord.resume(&mut local).unwrap();
        let staged = stage_v8(&mut coord, &mut local);
        let committed = coord.install(staged, READY, &mut local).unwrap();
        drop(coord);

        assert_has(
            &report(query()).unwrap(),
            "offline read-only|automatic-check=stopped|install=blocked|selected=8|data-format=2|retained=true|phase=committed preserve=current-work no-downgrade|recovery=blocked",
        );
        let current = local.profile_generation(10, committed.data.generation);
        std::fs::write(current.join("work/bookmarks.tsv"), b"new work").unwrap();
        std::fs::write(current.join("work/note.md"), b"edited").unwrap();
        std::fs::write(current.join("grants"), b"denied").unwrap();
        local.revoke_program(committed.program.tree).unwrap();
        let before = std::fs::read(&record).unwrap();
        assert!(export::session(control, &output, |_, _| panic!("existing export")).is_err());
        let fresh = tempfile::tempdir().unwrap();
        let destination = fresh.path().canonicalize().unwrap();
        let done = export::session(control, &destination, |details, _| {
            assert_has(
                details,
                "selected=8|phase=committed|withdrawal-source=local withdrawn=true|files=2 bytes=14|install=blocked",
            );
            Ok(true)
        })
        .unwrap();
        assert!(done.contains("output=Iris-recovered-work"));
        let copy = destination.join("Iris-recovered-work");
        assert_eq!(
            std::fs::read(copy.join("bookmarks.tsv")).unwrap(),
            b"new work"
        );
        assert_eq!(std::fs::read(copy.join("note.md")).unwrap(), b"edited");
        assert_eq!(copy.read_dir().unwrap().count(), 2);
        assert_eq!(std::fs::read(&record).unwrap(), before);
        assert_eq!(std::fs::read(current.join("grants")).unwrap(), b"denied");
    }
}
