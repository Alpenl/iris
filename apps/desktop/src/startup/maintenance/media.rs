//! The legacy URI selects existing library metadata only. Importing a list
//! never opens a named media file, registers a directory or grants access.
use super::{OUTPUT, Result, database_error, import_error, imported, status};
use iris_data::{
    Profile,
    db::Database,
    import::{
        Status,
        media::{self, Report, Selection, UnmatchedReason},
    },
};
use std::{
    fmt::Write as _,
    io::{self, IsTerminal, Write},
    path::Path,
};

pub(super) const UNMATCHED: &str =
    "profile maintenance cannot match each item uniquely, check the local library before importing";

fn details(report: &Report) -> Result<String> {
    let state = match report.status {
        Status::Conflict => "conflict",
        other => status(other)?,
    };
    let mut text = format!(
        "status={state} source_bytes={} items={} unmatched={} offline={} duplicates={}",
        report.source_bytes,
        report.items,
        report.unmatched.len(),
        report.offline,
        report.duplicates,
    );
    for issue in &report.unmatched {
        let (reason, next) = match issue.reason {
            UnmatchedReason::NotIndexed => ("not-indexed", "gallery-add-folder"),
            UnmatchedReason::Ambiguous => ("ambiguous", "review-library"),
            UnmatchedReason::NonLocal => ("non-local", "keep-original"),
            UnmatchedReason::Unsupported => ("unsupported", "keep-original"),
        };
        write!(
            text,
            "\niris-next: unmatched row={} reason={reason} next={next}",
            issue.row
        )
        .map_err(|_| OUTPUT)?;
    }
    Ok(text)
}

pub(super) fn migrate(
    source: &Path,
    profile: &Profile,
    selection: Selection,
    explain: bool,
    approve: impl FnOnce(&str, u64) -> Result<bool>,
) -> Result<Option<String>> {
    if explain {
        let db = Database::open_read_only(profile).map_err(database_error)?;
        let report = media::inspect(source, &db, selection).map_err(import_error)?;
        return details(&report).map(Some);
    }
    let mut db = Database::open_current(profile).map_err(database_error)?;
    let mut plan = media::preview(source, &db, selection).map_err(import_error)?;
    if plan.unmatched() != 0 {
        // Preserve the ordinary pipe error. A redirected caller can opt in
        // to the same report with --explain and no write-capable preview.
        if io::stdin().is_terminal() && io::stderr().is_terminal() {
            let mut error = io::stderr().lock();
            writeln!(error, "iris-next: inspection {}", details(plan.report())?)
                .map_err(|_| OUTPUT)?;
            if plan
                .report()
                .unmatched
                .iter()
                .any(|row| row.reason == UnmatchedReason::NotIndexed)
            {
                writeln!(error, "For not-indexed rows, verify the original media. In this profile choose Gallery > Add folder, close the window, then retry the import.")
                    .map_err(|_| OUTPUT)?;
            }
        }
        plan.cancel();
        return Err(UNMATCHED);
    }
    status(plan.status())?;
    if !approve(&details(plan.report())?, plan.transaction_id())? {
        plan.cancel();
        return Ok(None);
    }
    Ok(Some(imported(plan.confirm(&mut db).map_err(import_error)?)))
}
