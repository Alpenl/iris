//! Offline confirmation for imports, repairs, backups and restores. A
//! running window may only confirm operations on its own active profile.
mod command;
mod media;
#[cfg(test)]
mod tests;

use super::{Mode, ProfileAction, Scope, parse_with_profile, profile::checked_parent};
pub(super) use command::confirmed;
use command::{Action, Request};
use iris_base::{fs_util::new_file::checkpoint_digest, text::hex_encode};
use iris_data::{
    Profile, ProfileMode,
    annotations::FrameIssue,
    backup,
    config::PreferenceCopy,
    db::{Database, DbError},
    import::{self, ImportError, Outcome, Status, media::Selection},
};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, &'static str>;
const BUSY: &str = "profile maintenance busy, close the other instance and retry";
const CHANGED: &str = "profile maintenance source or target changed, preview again";
const CONFLICT: &str = "profile maintenance conflict, existing data cannot be overwritten";
const INVALID: &str = "profile maintenance requires an existing normal profile and a separate, explicit local directory";
const OUTPUT: &str = "profile maintenance output unavailable";

/// Use the same absolute, non-aliased local selection in both entry points.
/// This checks the filesystem and must run off the rendering thread.
pub(crate) fn selected_folder(path: &Path) -> Option<PathBuf> {
    if !command::explicit(path) {
        return None;
    }
    checked_parent(path).ok()
}

fn database_error(error: DbError) -> &'static str {
    match error {
        DbError::Busy => BUSY,
        DbError::Stale => CHANGED,
        DbError::Conflict => CONFLICT,
        DbError::Invalid => INVALID,
        DbError::Storage => {
            "profile maintenance storage unavailable, check the files and free space"
        }
        DbError::ReadOnly => "profile maintenance access denied or unfinished transaction",
        DbError::Corrupt => "profile maintenance found damaged data, preserve the originals",
        DbError::Unsupported => "profile maintenance requires a compatible database",
        DbError::Limit => "profile maintenance size limit exceeded",
    }
}

fn preference_error(error: DbError) -> &'static str {
    match error {
        DbError::Corrupt => {
            "profile maintenance found damaged or foreign preferences, preserve the originals"
        }
        DbError::Unsupported => "profile maintenance found no supported saved preferences",
        DbError::Invalid => {
            "profile maintenance requires an independent directory and existing source preferences"
        }
        other => database_error(other),
    }
}

fn import_error(error: ImportError) -> &'static str {
    match error {
        ImportError::Busy => BUSY,
        ImportError::Conflict => CONFLICT,
        ImportError::SourceChanged | ImportError::TargetChanged | ImportError::Expired => CHANGED,
        ImportError::Unfinished => "profile maintenance found an unfinished legacy operation",
        ImportError::InvalidSource | ImportError::Unavailable => {
            "profile maintenance legacy source unavailable or invalid"
        }
        ImportError::NoPreferences => "profile maintenance found no supported preferences",
        ImportError::Database(err) => database_error(err),
        ImportError::Target(kind) => database_error(io::Error::from(kind).into()),
    }
}

fn status(status: Status) -> Result<&'static str> {
    match status {
        Status::Ready => Ok("ready"),
        Status::AlreadyMatches => Ok("already-matches"),
        Status::Conflict => Err(CONFLICT),
        Status::Expired => Err(CHANGED),
    }
}

fn imported(outcome: Outcome) -> String {
    match outcome {
        Outcome::Imported => "outcome=imported",
        Outcome::AlreadyMatches => "outcome=already-matches",
    }
    .to_owned()
}

fn summary(report: &backup::Report) -> String {
    let mut text = format!(
        "revision={} notes={} drafts={} missing_frames={} detached={} unrecognized={} skipped={} already_present={} to_copy={} write_bytes={}",
        report.revision,
        report.notes,
        report.drafts,
        report.missing_frames.len(),
        report.detached,
        report.unrecognized,
        report.skipped,
        report.already_present,
        report.to_copy,
        report.write_bytes
    );
    if report.damaged_originals > 0 {
        text.push_str(&format!(" damaged_originals={}", report.damaged_originals));
    }
    text
}

/// None means ordinary startup. Once recognized, even a malformed command
/// must return an error here instead of falling through to the window.
pub(crate) fn run(args: &[OsString]) -> Option<Result<()>> {
    let parsed = command::parse(args)?;
    crate::platform::console::attach_parent();
    Some(parsed.and_then(|request| {
        let operation = request.action;
        let explain = request.explain;
        let action = operation.name();
        let mut output = io::stdout().lock();
        let done = session(request, |details, code| {
            writeln!(
                output,
                "iris-next: preview action={action} {details} confirm={code}"
            )
            .and_then(|()| output.flush())
            .map_err(|_| OUTPUT)?;
            let input = io::stdin();
            if input.is_terminal() {
                let scope = match operation {
                    Action::Backup => "Copy the library and native originals only. Settings, permissions and loose files are excluded.",
                    Action::Restore => "Restore the missing library to its original profile. Keep the original profile identity.",
                    Action::Repair => "Fill in missing originals for unchanged records. The library will not be replaced.",
                    Action::BackupPreferences => "Save supported preferences and their profile identifier separately. Existing files, device settings, accounts and permissions stay unchanged.",
                    Action::RestorePreferences => "Restore only missing settings for this profile. The library, device settings, accounts and permissions stay unchanged.",
                    Action::Preferences => "Copy supported preferences only. Accounts and permissions stay unchanged.",
                    Action::Favorites => "Mark favorites in the existing library only. No media or playback history will be copied.",
                    Action::Progress => "Copy positions and watched intervals only for uniquely indexed media. Do not replace local checkpoints.",
                    Action::Recent => "Copy recent files and their titles into a separate playlist, newest first. Do not replace recent history or open media.",
                    Action::Annotations => "Copy ratings, colors, rejection flags and time markers to uniquely indexed local media. Existing edits are protected.",
                    Action::FolderSkips => "Copy intro and credit rules for indexed local folders only. Existing rules are protected.",
                    Action::Queue => "Copy the queue into a separate playlist. Keep repeated entries and leave playback settings unchanged.",
                    Action::Note(_) => "Copy one note and verified frames. Match time links against indexed local media only. Missing and damaged frames are skipped. Media files will not be opened.",
                };
                writeln!(
                    io::stderr().lock(),
                    "{scope}\nEnter 'confirm {code}' to proceed or 'cancel' to stop."
                )
                .map_err(|_| OUTPUT)?;
            }
            command::confirmed(input.lock(), code)
        })?;
        match done {
            Some(details) if explain => writeln!(output, "iris-next: inspection action={action} {details}"),
            Some(details) => writeln!(output, "iris-next: completed action={action} {details}"),
            None => writeln!(output, "iris-next: cancelled action={action}"),
        }
        .and_then(|()| output.flush())
        .map_err(|_| OUTPUT)
    }))
}

fn session(
    request: Request<'_>,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<Option<String>> {
    let (launch, selection) =
        parse_with_profile(request.selector.iter().cloned()).map_err(|_| INVALID)?;
    if launch.mode != Mode::Normal
        || launch.check
        || !launch.paths.is_empty()
        || selection.is_none()
    {
        return Err(INVALID);
    }
    let scope = Scope::acquire(launch.mode)
        .and_then(|scope| scope.select(selection, &[]))
        .map_err(|_| INVALID)?;
    let result = execute(&scope, request, answer);
    scope
        .finish()
        .map_err(|_| "profile maintenance temporary session cleanup failed")?;
    result
}

fn execute(
    scope: &Scope,
    request: Request<'_>,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<Option<String>> {
    if !scope
        .persistent
        .as_ref()
        .is_some_and(|s| !s.portable && s.action == ProfileAction::Window)
    {
        return Err(INVALID);
    }
    let parent = scope.profile_parent().ok_or(INVALID)?;
    let folder = selected_folder(request.directory).ok_or(INVALID)?;
    let profile = Profile::reopen(&parent, ProfileMode::Normal, false)
        .map_err(|e| database_error(e.into()))?;
    let root = profile.root().map_err(|_| CHANGED)?;
    if folder.starts_with(root) || root.starts_with(&folder) {
        return Err(INVALID);
    }

    // The randomly selected launch directory distinguishes even two separate
    // processes with equal profile session numbers and identical summaries.
    // Only the in-memory preview carries authority. It rechecks the original
    // source, destination and lease after the user answers.
    let approve = |details: &str, transaction: u64| {
        let stem = match request.action {
            Action::Note(stem) => stem,
            _ => "",
        };
        let digest = checkpoint_digest(&[
            scope.directory.path().as_os_str().as_encoded_bytes(),
            &std::process::id().to_be_bytes(),
            &profile.id().to_be_bytes(),
            &profile.session_id().to_be_bytes(),
            request.action.name().as_bytes(),
            stem.as_bytes(),
            folder.as_os_str().as_encoded_bytes(),
            &transaction.to_be_bytes(),
            details.as_bytes(),
        ]);
        if !answer(details, &hex_encode(&digest))? {
            return Ok(false);
        }
        if scope.profile_parent().as_ref() != Some(&parent)
            || selected_folder(request.directory).as_ref() != Some(&folder)
            || profile.root().is_err()
        {
            return Err(CHANGED);
        }
        Ok(true)
    };

    let completed = match request.action {
        Action::Backup => {
            let db = Database::open_read_only(&profile).map_err(database_error)?;
            let plan = backup::preview_create(&db, &folder).map_err(database_error)?;
            let backup::Report {
                revision,
                notes,
                drafts,
                ..
            } = plan.report();
            let details = format!(
                "revision={revision} notes={notes} drafts={drafts} source_bytes={} files={}",
                plan.source_bytes(),
                plan.source_files()
            );
            if !approve(&details, *revision)? {
                plan.cancel();
                return Ok(None);
            }
            summary(&plan.create(&db).map_err(database_error)?)
        }
        Action::Restore | Action::Repair => {
            let db = if request.action == Action::Repair {
                Some(Database::open_current(&profile).map_err(database_error)?)
            } else {
                None
            };
            let plan = match &db {
                Some(db) => backup::preview_repair(db, &folder),
                None => backup::preview_restore(&profile, &folder),
            }
            .map_err(database_error)?;
            let details = summary(plan.report());
            let revision = plan.report().revision;
            if !approve(&details, revision)? {
                plan.cancel();
                return Ok(None);
            }
            if let Some(db) = db {
                summary(&plan.repair(&db).map_err(database_error)?)
            } else {
                let restored = plan.restore(&profile).map_err(database_error)?;
                if restored.revision().map_err(database_error)? != revision {
                    return Err(CHANGED);
                }
                details
            }
        }
        Action::BackupPreferences | Action::RestorePreferences => {
            let saving = request.action == Action::BackupPreferences;
            let plan = if saving {
                PreferenceCopy::backup(&profile, &folder)
            } else {
                PreferenceCopy::restore(&profile, &folder)
            }
            .map_err(preference_error)?;
            let unchanged = plan.already_matches();
            let state = if unchanged {
                "already-matches"
            } else {
                "ready"
            };
            let details = format!(
                "status={state} source_bytes={} write_bytes={} omitted={}",
                plan.source_bytes(),
                plan.write_bytes(),
                plan.omitted(),
            );
            if !approve(&details, plan.transaction_id())? {
                return Ok(None);
            }
            plan.confirm().map_err(preference_error)?;
            if unchanged {
                "outcome=already-matches".into()
            } else if saving {
                "outcome=backed-up".into()
            } else {
                "outcome=restored".into()
            }
        }
        Action::Preferences => {
            let mut plan = import::preview(&folder, &profile).map_err(import_error)?;
            let details = format!(
                "status={} source_bytes={} write_bytes={} differences={} omitted={}",
                status(plan.status())?,
                plan.source_bytes(),
                plan.write_bytes(),
                plan.difference_count(),
                plan.omitted()
            );
            if !approve(&details, plan.transaction_id())? {
                plan.cancel();
                return Ok(None);
            }
            imported(plan.confirm(&profile).map_err(import_error)?)
        }
        Action::Favorites
        | Action::Progress
        | Action::Recent
        | Action::Annotations
        | Action::FolderSkips
        | Action::Queue => {
            let selection = match request.action {
                Action::Favorites => Selection::Favorites,
                Action::Progress => Selection::Progress,
                Action::Recent => Selection::Recent,
                Action::Annotations => Selection::Annotations,
                Action::FolderSkips => Selection::FolderSkips,
                Action::Queue => Selection::Queue,
                _ => unreachable!(),
            };
            return media::migrate(&folder, &profile, selection, request.explain, approve);
        }
        Action::Note(stem) => {
            let mut db = Database::open_current(&profile).map_err(database_error)?;
            let mut plan = import::notes::preview(&folder, stem, &db).map_err(import_error)?;
            let mut missing = 0;
            let mut damaged = 0;
            for issue in plan.issues() {
                match issue {
                    FrameIssue::Missing(_) => missing += 1,
                    FrameIssue::Damaged(_) => damaged += 1,
                }
            }
            let details = format!(
                "status={} source_bytes={} write_bytes={} issues={} missing_frames={missing} damaged_frames={damaged} unmatched={}",
                status(plan.status())?,
                plan.source_bytes(),
                plan.write_bytes(),
                plan.issues().len(),
                plan.unmatched()
            );
            if !approve(&details, plan.transaction_id())? {
                plan.cancel();
                return Ok(None);
            }
            imported(plan.confirm(&mut db).map_err(import_error)?.0)
        }
    };
    Ok(Some(completed))
}
