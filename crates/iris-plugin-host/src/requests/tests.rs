use super::*;
use iris_api::v2::source::SourceEntry;
fn target() -> BrowseTarget {
    BrowseTarget {
        source: "nas".into(),
        folder: Some("/videos".into()),
        query: None,
        filters: BTreeMap::new(),
    }
}
fn page(entry: &str, next: Option<&str>) -> SourcePage {
    SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "nas".into(),
        folder_id: Some("/videos".into()),
        parent_id: None,
        title: "Videos".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: entry.into(),
            name: entry.into(),
            kind: iris_api::SourceEntryKind::Video,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: None,
            variants: vec![],
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: vec![],
            playable_folder: false,
        }],
        next_page: next.map(Into::into),
        authenticated: true,
        auth_hint: None,
        filters: vec![],
        breadcrumbs: vec![],
    }
}
#[test]
fn sibling_metadata_keeps_the_same_lease_as_an_equivalent_directory_row() {
    let mut source = page("/videos", None);
    source.entries[0].kind = iris_api::SourceEntryKind::Folder;
    source.entries[0].subtitle = Some("x".repeat(1024));
    let expected = estimate_page_bytes(&source).unwrap() * 32;
    source.siblings = std::mem::take(&mut source.entries);
    crate::validation::page(&source).unwrap();
    let ledger = Ledger::default();
    let mut table = SourceRequests::new(ledger.clone());
    let (view, request) = table.open_view("owner", Id(1), target()).unwrap();
    let accepted = table
        .accept_page("owner", request.id, Id(1), source)
        .unwrap();
    let preview = accepted.lease.clone();
    table.close_view("owner", view).unwrap();
    drop((request, accepted));
    assert_eq!(ledger.used(None, Resource::HostBytes), expected);
    drop(preview);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn pages_require_owner_view_generation_and_exact_cursor_without_overwriting_on_rejection() {
    let ledger = Ledger::default();
    let mut table = SourceRequests::new(ledger.clone());
    let (view, first) = table.open_view("install-a", Id(1), target()).unwrap();
    assert!(matches!(
        table.accept_page("install-b", first.id, Id(1), page("one", Some("p2"))),
        Err(ErrorCode::Denied)
    ));
    assert!(matches!(
        table.accept_page("install-a", first.id, Id(2), page("one", Some("p2"))),
        Err(ErrorCode::StaleHandle)
    ));
    let first_page = table
        .accept_page("install-a", first.id, Id(1), page("one", Some("p2")))
        .unwrap();
    assert!(!first_page.append);
    assert!(table.next_page("install-a", view, "wrong").is_err());
    let second = table.next_page("install-a", view, "p2").unwrap();
    assert!(table.next_page("install-a", view, "p2").is_err());
    assert!(
        table
            .accept_page("install-a", second.id, Id(1), page("two", Some("p2")))
            .is_err()
    );
    let mut wrong = page("two", None);
    wrong.folder_id = Some("/private".into());
    assert!(
        table
            .accept_page("install-a", second.id, Id(1), wrong)
            .is_err()
    );
    let mut overlapping = page("one", None);
    overlapping
        .entries
        .push(page("two", None).entries.remove(0));
    overlapping
        .entries
        .push(page("two", None).entries.remove(0));
    let second_page = table
        .accept_page("install-a", second.id, Id(1), overlapping)
        .unwrap();
    assert!(second_page.append);
    assert_eq!(second_page.page.entries.len(), 1);
    assert_eq!(second_page.page.entries[0].id, "two");
    assert!(
        table
            .accept_page("install-a", second.id, Id(1), page("three", None))
            .is_err()
    );
    table.close_view("install-a", view).unwrap();
    drop((first, second, first_page, second_page, table));
    assert_eq!(ledger.used(None, Resource::Handle), 0);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}
#[test]
fn expired_page_does_not_consume_the_cursor_or_its_entries() {
    let mut table = SourceRequests::new(Ledger::default());
    let (view, first) = table.open_view("owner", Id(1), target()).unwrap();
    table
        .accept_page("owner", first.id, Id(1), page("one", Some("p2")))
        .unwrap();
    let late = table.next_page("owner", view, "p2").unwrap();
    table.views.get_mut(&view).unwrap().pending = Some((late.id, Instant::now()));
    let reply = page("two", Some("p3"));
    assert_eq!(
        table
            .accept_page("owner", late.id, Id(1), reply.clone())
            .err(),
        Some(ErrorCode::Timeout)
    );
    table.fail("owner", late.id, Id(1)).unwrap();
    let retry = table.next_page("owner", view, "p2").unwrap();
    let accepted = table.accept_page("owner", retry.id, Id(1), reply).unwrap();
    assert_eq!(accepted.page.entries[0].id, "two");
    assert!(table.next_page("owner", view, "p3").is_ok());
}

#[test]
fn closing_a_view_cancels_in_flight_requests_and_keeps_actual_worker_reservations() {
    let ledger = Ledger::default();
    let mut table = SourceRequests::new(ledger.clone());
    let (view, request) = table.open_view("a", Id(1), target()).unwrap();
    let page = table
        .accept_page("a", request.id, Id(1), page("media", Some("p2")))
        .unwrap();
    drop(request);
    let next = table.next_page("a", view, "p2").unwrap();
    let close = table.close_view("a", view).unwrap();
    assert!(close.contains(&next.id));
    assert!(next.cancel.is_cancelled());
    assert_eq!(ledger.used(None, Resource::Handle), 1);
    drop((next, page));
    assert_eq!(ledger.used(None, Resource::Handle), 0);
    let (_, old) = table.open_view("a", Id(2), target()).unwrap();
    table.cancel_owner("a");
    assert!(old.cancel.is_cancelled());
    assert!(
        table
            .accept_page("a", old.id, Id(2), super::tests::page("late", None))
            .is_err()
    );
    drop(old);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn root_browse_canonicalizes_folder_id_and_deduplicates_duplicate_only_page() {
    let ledger = Ledger::default();
    let mut table = SourceRequests::new(ledger.clone());
    let root_target = BrowseTarget {
        source: "nas".into(),
        folder: None,
        query: None,
        filters: BTreeMap::new(),
    };
    let (view, first) = table.open_view("install-a", Id(1), root_target).unwrap();
    let mut p1 = page("ep1", Some("cursor-2"));
    p1.folder_id = Some("/".into());
    let accepted1 = table.accept_page("install-a", first.id, Id(1), p1).unwrap();
    assert!(!accepted1.append);
    assert_eq!(
        table.target("install-a", view).unwrap().folder.as_deref(),
        Some("/")
    );

    let second = table.next_page("install-a", view, "cursor-2").unwrap();
    let mut wrong_folder = page("ep2", None);
    wrong_folder.folder_id = Some("/other".into());
    assert_eq!(
        table
            .accept_page("install-a", second.id, Id(1), wrong_folder)
            .err(),
        Some(ErrorCode::Denied)
    );

    // Duplicate-only page is gracefully accepted with empty deduplicated entries.
    let mut dup_only = page("ep1", None);
    dup_only.folder_id = Some("/".into());
    let accepted2 = table
        .accept_page("install-a", second.id, Id(1), dup_only)
        .unwrap();
    assert!(accepted2.append);
    assert!(accepted2.page.entries.is_empty());

    table.close_view("install-a", view).unwrap();
    drop((first, second, accepted1, accepted2, table));
    assert_eq!(ledger.used(None, Resource::Handle), 0);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn duplicate_targets_and_revisions_are_verified_before_commit() {
    let mut table = SourceRequests::new(Ledger::default());
    let (view, first) = table.open_view("owner", Id(1), target()).unwrap();
    let occurrence = |row: &str, media: &str, next| {
        let mut page = page(row, next);
        page.revision = Some("stable".into());
        page.entries[0].playback_id = Some(media.into());
        page
    };
    let mut conflict = occurrence("row-1", "A", Some("more"));
    conflict
        .entries
        .extend(occurrence("row-1", "B", None).entries);
    assert_eq!(
        table.accept_page("owner", first.id, Id(1), conflict).err(),
        Some(ErrorCode::InvalidArgument)
    );
    table
        .accept_page(
            "owner",
            first.id,
            Id(1),
            occurrence("row-1", "A", Some("more")),
        )
        .unwrap();
    let second = table.next_page("owner", view, "more").unwrap();
    let mut stale = occurrence("row-2", "B", None);
    stale.revision = Some("updated".into());
    assert_eq!(
        table.accept_page("owner", second.id, Id(1), stale).err(),
        Some(ErrorCode::StaleHandle)
    );
    let mut conflict = occurrence("row-2", "B", None);
    conflict
        .entries
        .extend(occurrence("row-1", "C", None).entries);
    assert_eq!(
        table.accept_page("owner", second.id, Id(1), conflict).err(),
        Some(ErrorCode::InvalidArgument)
    );
    let mut good = occurrence("row-1", "A", None);
    good.entries.extend(occurrence("row-2", "B", None).entries);
    good.entries.extend(occurrence("row-3", "A", None).entries);
    let result = table.accept_page("owner", second.id, Id(1), good).unwrap();
    let rows: Vec<_> = result
        .page
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.playback_id()))
        .collect();
    assert_eq!(rows, [("row-2", "B"), ("row-3", "A")]);
}

#[test]
fn summaries_keep_the_verified_installations_quota_after_raw_pages_are_released() {
    let ledger = Ledger::default();
    let mut table = SourceRequests::new(ledger.clone());
    let (view, first) = table.open_view("owner", Id(1), target()).unwrap();
    let accepted = table
        .accept_page("owner", first.id, Id(1), page("A", None))
        .unwrap();
    let mut budget = accepted.lease.playlist_budget().unwrap();
    let entry = accepted.page.entries[0].as_playlist_entry("nas");
    budget.charge(std::slice::from_ref(&entry), 0).unwrap();
    table.close_view("owner", view).unwrap();
    drop((first, accepted, table));
    let used = ledger.used(Some("owner"), Resource::HostBytes);
    assert!(used > 0);
    assert_eq!(ledger.used(None, Resource::HostBytes), used);
    let mut oversized = page("B", None).entries[0].as_playlist_entry("nas");
    oversized.title = "b".repeat(64 * 1024);
    assert_eq!(
        budget.charge(&vec![oversized; 128], 0),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(
        budget.charge(&[entry], usize::MAX),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(ledger.used(None, Resource::HostBytes), used);
    drop(budget);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}
