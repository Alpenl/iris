//! An explicit offline query, before the application opens a profile or window.
//! No defaults from the legacy updater and no endpoint, installer or writer.
mod command;

use command::Query;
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

fn policy(preference: Policy) -> &'static str {
    match preference {
        Policy::Notify => "notify",
        Policy::PreDownload => "pre-download",
        Policy::Disabled => "disabled",
    }
}

fn action(preference: Policy, request: Request) -> &'static str {
    match preference.action(MODE, request) {
        Action::Stop => "stopped",
        Action::Notify => "notify",
        Action::Stage => "stage",
    }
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
        policy(info.policy)
    )
}

fn recovery(record: Selection) -> String {
    let phase = match record.phase {
        Phase::Selected if record.retained => {
            "phase=committed preserve=current-work no-downgrade".to_owned()
        }
        Phase::Selected => "phase=selected preserve=current-pair".to_owned(),
        Phase::Prepared(sequence) => {
            format!("phase=prepared uncommitted={sequence} preserve=selected-pair")
        }
        Phase::Trial(sequence) => {
            format!("phase=trial uncommitted={sequence} preserve=selected-pair")
        }
    };
    format!(
        "scope=selector-only selected={} data-format={} retained={} {phase} recovery=blocked reason=requires-live-authorization-and-program-profile-verification",
        record.sequence, record.data_format, record.retained
    )
}

fn report(query: Query<'_>) -> Result<String> {
    let details = match query {
        Query::Current => {
            let path = std::env::current_exe().map_err(|_| "cannot identify the current player")?;
            match status::installed(&path, MODE).map_err(unavailable)? {
                Some(info) => installation(info, "local-policy-only"),
                None => "scope=current-player reason=no-next-installation-record".to_owned(),
            }
        }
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
        "iris-next: offline read-only default-policy={} automatic-check={} check-now={} download={} install=blocked {details}",
        policy(default),
        action(default, Request::Automatic),
        action(default, Request::CheckNow),
        action(default, Request::DownloadNow)
    ))
}

pub(crate) fn run(args: &[OsString]) -> Option<Result<()>> {
    let query = command::parse(args)?;
    Some(query.and_then(|query| {
        if ["IRIS_SETTINGS", "IRIS_DATA_DIR"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return Err("conflicting legacy environment");
        }
        let text = report(query)?;
        let mut out = io::stdout().lock();
        writeln!(out, "{text}")
            .and_then(|()| out.flush())
            .map_err(|_| "update status output unavailable")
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
        }
        record.phase = Phase::Selected;
        let committed = recovery(record);
        assert!(committed.contains("preserve=current-work") && committed.contains("no-downgrade"));
        assert!(!committed.contains("uncommitted"));
    }
}
