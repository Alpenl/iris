//! Data exchanged with a source script on a plugin worker. Scripts can select
//! metadata and arrange opaque rows, never author an HTTP request or a URL.
use super::{Entry, Target, listing::MAX_ITEMS};
use crate::manifest::{Manifest, PackageEntry};
use iris_api::v2::{Capability, ErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};

const PAGE_SIZE: usize = 128;

pub fn declares_provider(manifest: &Manifest) -> bool {
    PackageEntry::from_manifest(manifest) == Ok(PackageEntry::Script)
        && manifest.source_provider.is_some()
        && [Capability::MediaSource, Capability::NetHttp]
            .iter()
            .all(|cap| manifest.permissions.contains(cap))
}

/// The host always needs the resource kind and validators. The source can
/// also request display labels. No custom body, headers or depth are accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    pub(super) display_names: bool,
}

impl TryFrom<Value> for Query {
    type Error = ErrorCode;

    fn try_from(value: Value) -> Result<Self, ErrorCode> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Proposal {
            method: String,
            depth: u8,
            properties: Vec<String>,
        }
        let proposal: Proposal =
            serde_json::from_value(value).map_err(|_| ErrorCode::InvalidArgument)?;
        let mut properties = proposal.properties;
        properties.sort_unstable();
        let display_names = properties.first().is_some_and(|s| s == "displayname");
        if proposal.method != "PROPFIND"
            || proposal.depth != 1
            || properties[usize::from(display_names)..]
                != ["getcontentlength", "getetag", "resourcetype"]
        {
            return Err(ErrorCode::Denied);
        }
        Ok(Self { display_names })
    }
}

pub enum SourceInput {
    Request,
    Entries(Vec<Entry>),
}

pub enum SourceOutput {
    Request(Query),
    Entries(Vec<Entry>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    entries: Vec<usize>,
}

fn arrange(
    rows: Vec<Entry>,
    mut browse: impl FnMut(Value) -> Result<Value, ErrorCode>,
) -> Result<Vec<Entry>, ErrorCode> {
    if rows.len() > MAX_ITEMS {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut output = Vec::with_capacity(rows.len());
    let mut rows = rows.into_iter().map(Some);
    // Every page is a permutation of its input. A plugin cannot invent a
    // sibling, repeat a row, or quietly drop files it cannot classify.
    loop {
        let start = output.len();
        let mut page: Vec<_> = rows.by_ref().take(PAGE_SIZE).collect();
        let entries: Vec<_> = page
            .iter()
            .enumerate()
            .map(|(offset, row)| {
                json!({
                    "id": start + offset,
                    "collection": matches!(row, Some(Entry { target: Target::Folder(_), .. })),
                })
            })
            .collect();
        let value = browse(json!({"phase": "entries", "entries": entries}))?;
        let response: Page =
            serde_json::from_value(value).map_err(|_| ErrorCode::InvalidArgument)?;
        if response.entries.len() != page.len() {
            return Err(ErrorCode::InvalidArgument);
        }
        for id in response.entries {
            let row = id
                .checked_sub(start)
                .and_then(|offset| page.get_mut(offset))
                .and_then(Option::take)
                .ok_or(ErrorCode::InvalidArgument)?;
            output.push(row);
        }
        if rows.len() == 0 {
            break;
        }
    }
    Ok(output)
}

impl SourceInput {
    pub(crate) fn run(
        self,
        mut browse: impl FnMut(Value) -> Result<Value, ErrorCode>,
    ) -> Result<SourceOutput, ErrorCode> {
        match self {
            Self::Request => Ok(SourceOutput::Request(Query::try_from(browse(
                json!({"phase": "request"}),
            )?)?)),
            Self::Entries(rows) => Ok(SourceOutput::Entries(arrange(rows, browse)?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    #[test]
    fn proposal_is_a_one_level_metadata_request_without_transport_parameters() {
        let allowed = json!({
            "method": "PROPFIND", "depth": 1,
            "properties": ["resourcetype", "getcontentlength", "getetag"]
        });
        let mut labeled = allowed.clone();
        labeled["properties"]
            .as_array_mut()
            .unwrap()
            .push(json!("displayname"));
        assert!(!Query::try_from(allowed.clone()).unwrap().display_names);
        assert!(Query::try_from(labeled).unwrap().display_names);
        for (field, input) in [
            ("origin", json!("https://other.invalid/")),
            ("depth", json!(2)),
            ("method", json!("PUT")),
            ("headers", json!({})),
            ("properties", json!([])),
            (
                "properties",
                json!(["getetag", "getetag", "getcontentlength", "resourcetype"]),
            ),
            (
                "properties",
                json!(["owner", "getetag", "getcontentlength", "resourcetype"]),
            ),
        ] {
            let mut proposal = allowed.clone();
            proposal[field] = input;
            assert!(Query::try_from(proposal).is_err());
        }
    }

    fn files(count: usize) -> Vec<Entry> {
        (0..count)
            .map(|index| Entry {
                name: format!("private-{index}.future"),
                target: Target::File {
                    url: Url::parse("https://fixture.invalid/secret/").unwrap(),
                    size: Some(512),
                    etag: Some("private".to_owned()),
                },
            })
            .collect()
    }

    #[test]
    fn opaque_pages_never_reveal_names_or_omit_duplicate_or_invent_a_file() {
        for count in [0, 1, PAGE_SIZE, PAGE_SIZE + 1, 2 * PAGE_SIZE] {
            let mut offset = 0;
            let rows = arrange(files(count), |request| {
                let entries = request["entries"].as_array().unwrap();
                assert_eq!(entries.len(), (count - offset).min(PAGE_SIZE));
                let ids = (offset..offset + entries.len()).collect::<Vec<_>>();
                for (item, id) in entries.iter().zip(&ids) {
                    assert_eq!(*item, json!({"id": id, "collection": false}));
                }
                offset += entries.len();
                Ok(json!({"entries": ids}))
            })
            .unwrap();
            assert_eq!(offset, count);
            assert_eq!(rows.len(), count);
        }
        for reply in [
            json!({"entries": [0]}),
            json!({"entries": [0, 0]}),
            json!({"entries": [0, 2]}),
            json!({"entries": [1, 0], "label": "spoofed"}),
        ] {
            assert!(matches!(
                arrange(files(2), |_| Ok(reply.clone())),
                Err(ErrorCode::InvalidArgument)
            ));
        }
        assert!(matches!(
            arrange(files(PAGE_SIZE + 1), |input| {
                let count = input["entries"].as_array().unwrap().len();
                Ok(json!({"entries": (0..count).collect::<Vec<_>>()}))
            }),
            Err(ErrorCode::InvalidArgument)
        ));
    }
}
