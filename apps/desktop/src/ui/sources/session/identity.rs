//! Allocate opaque object numbers only for explicit selections in this
//! session. A later listing may reorder, rename or replace rows at will.
use std::collections::HashMap;

const MAX_OPENED: usize = 512;

pub(super) struct Object {
    number: u64,
    size: u64,
    tag: String,
    revision: u64,
}

pub(super) fn bind(
    table: &mut HashMap<String, Object>,
    locator: &str,
    size: u64,
    tag: &str,
) -> Option<(u64, u64)> {
    if let Some(current) = table.get_mut(locator) {
        if current.size != size || current.tag != tag {
            current.revision = current.revision.checked_add(1)?;
            current.size = size;
            tag.clone_into(&mut current.tag);
        }
        return Some((current.number, current.revision));
    }
    if table.len() >= MAX_OPENED {
        return None;
    }
    let number = table.len() as u64 + 1;
    table.insert(
        locator.to_owned(),
        Object {
            number,
            size,
            tag: tag.to_owned(),
            revision: 1,
        },
    );
    Some((number, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordering_keeps_identity_and_even_same_length_replacements_advance_revision() {
        let mut table = HashMap::new();
        assert_eq!(bind(&mut table, "/a/opaque", 7, "first"), Some((1, 1)));
        assert_eq!(bind(&mut table, "/b/opaque", 7, "first"), Some((2, 1)));
        assert_eq!(bind(&mut table, "/a/opaque", 7, "first"), Some((1, 1)));
        assert_eq!(bind(&mut table, "/a/opaque", 7, "second"), Some((1, 2)));
        assert_eq!(bind(&mut table, "/a/opaque", 8, "second"), Some((1, 3)));
        assert_eq!(bind(&mut table, "/a/opaque", 7, "first"), Some((1, 4)));
    }

    #[test]
    fn the_session_never_recycles_an_object_id_when_full() {
        let mut table = HashMap::new();
        for i in 0..MAX_OPENED {
            assert_eq!(
                bind(&mut table, &i.to_string(), 1, "v"),
                Some((i as u64 + 1, 1))
            );
        }
        assert_eq!(bind(&mut table, "other", 1, "v"), None);
        assert_eq!(bind(&mut table, "0", 1, "v2"), Some((1, 2)));
        table.get_mut("0").unwrap().revision = u64::MAX;
        assert_eq!(bind(&mut table, "0", 1, "v3"), None);
    }
}
