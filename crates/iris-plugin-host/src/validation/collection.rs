use iris_api::{
    Widget,
    content::{COLLECTION_BATCH_ROWS, CollectionBatch, CollectionChange},
    v2::ErrorCode,
};

fn row_widgets(widgets: &[Widget], remaining: &mut usize) -> Result<(), ErrorCode> {
    *remaining = remaining
        .checked_sub(widgets.len())
        .ok_or(ErrorCode::QuotaExceeded)?;
    for widget in widgets {
        match widget {
            Widget::Label {
                visible_when: None, ..
            }
            | Widget::Stat { .. }
            | Widget::Progress { .. }
            | Widget::RichText { .. }
            | Widget::Button { .. }
            | Widget::Image {
                action_id: None, ..
            }
            | Widget::Badge {
                action_id: None, ..
            }
            | Widget::Divider => {}
            Widget::Card {
                children,
                visible_when: None,
                ..
            }
            | Widget::Column {
                children,
                visible_when: None,
                ..
            }
            | Widget::Row {
                children,
                visible_when: None,
                ..
            } => row_widgets(children, remaining)?,
            _ => return Err(ErrorCode::InvalidArgument),
        }
    }
    Ok(())
}

/// Stateless validation on the actor, before a reply enters its window inbox.
/// A row is a separate widget namespace. Editors and collections cannot be
/// recycled as child controls of another collection.
pub(crate) fn validate_batch(batch: &CollectionBatch) -> Result<(), ErrorCode> {
    if [batch.mount_id, batch.request_id]
        .iter()
        .any(|id| !(1..=i64::MAX as u64).contains(&id.0))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    if batch.changes.len() > COLLECTION_BATCH_ROWS {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut remaining = COLLECTION_BATCH_ROWS;
    let mut widgets = 512;
    for change in &batch.changes {
        let rows = match change {
            CollectionChange::Reset { rows } => {
                if batch.changes.len() != 1 {
                    return Err(ErrorCode::InvalidArgument);
                }
                rows.as_slice()
            }
            CollectionChange::Insert { after, rows } => {
                if rows.is_empty() {
                    return Err(ErrorCode::InvalidArgument);
                }
                if let Some(key) = after {
                    super::identifier(key)?;
                }
                rows.as_slice()
            }
            CollectionChange::Replace { row } => std::slice::from_ref(row),
            CollectionChange::Remove { key } => {
                super::identifier(key)?;
                continue;
            }
        };
        remaining = remaining
            .checked_sub(rows.len())
            .ok_or(ErrorCode::QuotaExceeded)?;
        for row in rows {
            super::identifier(&row.key)?;
            if row.revision.0 == 0 || row.widgets.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            super::widgets(&row.widgets)?;
            row_widgets(&row.widgets, &mut widgets)?;
        }
    }
    Ok(())
}
