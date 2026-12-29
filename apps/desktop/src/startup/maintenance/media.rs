//! The legacy URI selects existing library metadata only. Importing a list
//! never opens a named media file, registers a directory or grants access.
use super::{Result, database_error, import_error, imported, status};
use iris_data::{
    Profile,
    db::Database,
    import::media::{self, Selection},
};
use std::path::Path;

pub(super) const UNMATCHED: &str =
    "profile maintenance cannot match each item uniquely, check the local library before importing";

pub(super) fn migrate(
    source: &Path,
    profile: &Profile,
    selection: Selection,
    approve: impl FnOnce(&str, u64) -> Result<bool>,
) -> Result<Option<String>> {
    let mut db = Database::open_current(profile).map_err(database_error)?;
    let mut plan = media::preview(source, &db, selection).map_err(import_error)?;
    if plan.unmatched() != 0 {
        plan.cancel();
        return Err(UNMATCHED);
    }
    let details = format!(
        "status={} source_bytes={} items={} unmatched={} offline={} duplicates={}",
        status(plan.status())?,
        plan.source_bytes(),
        plan.items(),
        plan.unmatched(),
        plan.offline(),
        plan.duplicates(),
    );
    if !approve(&details, plan.transaction_id())? {
        plan.cancel();
        return Ok(None);
    }
    Ok(Some(imported(plan.confirm(&mut db).map_err(import_error)?)))
}
