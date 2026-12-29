use super::*;

fn folder() -> Folder {
    Folder::review(ProfileMode::Normal, "https://fixture.invalid/dav").unwrap()
}

fn row(href: &str, props: &str) -> String {
    format!(
        "<response><href>{href}</href><propstat><prop>{props}</prop><status>HTTP/1.1 200 OK</status></propstat></response>"
    )
}

fn parse(dir: &Folder, rows: &str) -> Result<Vec<Entry>, Error> {
    listing::parse(
        dir,
        format!(r#"<multistatus xmlns="DAV:">{rows}</multistatus>"#).as_bytes(),
    )
}

#[test]
fn review_is_anonymous_and_does_not_grant_another_collection() {
    for mode in [ProfileMode::Safe, ProfileMode::Private] {
        assert!(matches!(
            Folder::review(mode, "https://fixture.invalid/"),
            Err(Error::Denied)
        ));
    }
    for value in [
        "https://name:fixture@fixture.invalid/dav/",
        "https://fixture.invalid/dav/?source=fixture",
        "https://fixture.invalid/dav/#fixture",
        "https://fixture.invalid/dav/../",
        "https://fixture.invalid/dav/%2e%2e/",
        "https://fixture.invalid/dav/%255c/",
        "https://fixture.invalid/dav//",
        "https:/fixture.invalid/other://name",
        "file:///dav",
    ] {
        assert!(
            matches!(
                Folder::review(ProfileMode::Normal, value),
                Err(Error::Address)
            ),
            "{value}"
        );
    }
    let root = folder();
    assert_eq!(root.url().as_str(), "https://fixture.invalid/dav/");
    assert!(root.parent().is_none());
    assert!(!root.same_collection(&folder()));
    let expiry = Instant::now() + Duration::from_secs(1);
    let token = HttpCancel::new();
    let other = NetworkScope::new(root.url().join("other/").unwrap());
    assert!(matches!(
        root.list(&other, &token, expiry),
        Err(Error::Denied)
    ));
    token.cancel();
    let scoped = NetworkScope::new(root.url().clone());
    assert!(matches!(
        root.list(&scoped, &token, expiry),
        Err(Error::Cancelled)
    ));
}

#[test]
fn only_successful_direct_children_survive_and_no_suffix_selects_a_viewer() {
    let mut rows = String::new();
    for bad in [
        "/dav/",
        "/dav/..",
        "../other",
        "bad%2fsub",
        "%252F",
        "bad%5cname",
        "bad%0Aname",
        "bad%FF",
        "/dav2/book.pdf",
        "/dav/sub/book.pdf",
        "//fixture.invalid/dav/x",
        "https://other.invalid/dav/x",
        "https://fixture.invalid/else/../dav/y",
        "/dav/name?query",
        "unverified/",
    ] {
        rows.push_str(&row(bad, ""));
    }
    rows.push_str(&row("/dav/private", "").replace("200 OK", "403 Forbidden"));
    rows.push_str(&row(
        "/dav/book.PDF",
        "<getetag>&quot;1&quot;</getetag><getcontentlength>42</getcontentlength>",
    ));
    rows.push_str(&row(
        "https://fixture.invalid/dav/opaque",
        "<displayname>video.mp4</displayname>",
    ));
    rows.push_str(&row(
        "weak",
        r#"<getetag>W/"1"</getetag><getcontentlength>-5</getcontentlength>"#,
    ));
    let entries = parse(&folder(), &rows).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].name, "book.PDF");
    assert!(
        matches!(&entries[0].target, Target::File{size:Some(42),etag:Some(tag),..} if tag == r#""1""#)
    );
    assert_eq!(entries[1].name, "opaque · video.mp4");
    assert!(
        matches!(&entries[1].target, Target::File{url,etag:None,..} if url.path() == "/dav/opaque")
    );
    assert!(matches!(
        &entries[2].target,
        Target::File { size: None, .. }
    ));
}

#[test]
fn split_property_groups_cannot_import_denied_or_conflicting_revisions() {
    let dir = folder();
    let long_name = "界".repeat(255);
    let rows = format!(
        r#"<response><href>/dav/{long_name}</href>
        <propstat><prop><getcontentlength>16</getcontentlength></prop><status>HTTP/1.1 200 OK</status></propstat>
        <propstat><prop><getetag>"v2"</getetag></prop><status>HTTP/1.1 200 OK</status></propstat>
        <propstat><prop><getetag>"denied"</getetag></prop><status>HTTP/1.1 403 Forbidden</status></propstat>
        </response>"#
    );
    let entries = parse(&dir, &rows).unwrap();
    assert_eq!(entries[0].name, long_name);
    assert!(
        matches!(&entries[0].target,Target::File {size:Some(16),etag:Some(tag),..} if tag == r#""v2""#)
    );
    assert!(matches!(
        parse(&dir, &rows.replace("403 Forbidden", "200 OK")),
        Err(Error::Response)
    ));
}

#[test]
fn explicit_directory_membership_stops_at_the_reviewed_root() {
    let root = folder();
    let rows = row(
        "/dav/manual%20one/",
        "<resourcetype><collection/></resourcetype>",
    );
    let items = parse(&root, &rows).unwrap();
    let Target::Folder(dir) = &items[0].target else {
        panic!()
    };
    assert_eq!(dir.url().path(), "/dav/manual%20one/");
    assert!(root.same_collection(dir));
    let parent = dir.parent().unwrap();
    assert_eq!(parent.url(), root.url());
    assert!(parent.parent().is_none());
    assert_eq!(parse(dir, &row("/dav/book.PDF", "")).unwrap().len(), 0);
    let root = Folder::review(ProfileMode::Normal, "https://fixture.invalid").unwrap();
    let entries = parse(
        &root,
        &row("/dav/", "<resourcetype><collection/></resourcetype>"),
    )
    .unwrap();
    let Target::Folder(dir) = &entries[0].target else {
        panic!()
    };
    assert_eq!(dir.parent().unwrap().url(), root.url());
}

#[test]
fn malformed_or_over_budget_responses_are_not_partial_successes() {
    let dir = folder();
    let duplicate = row("/dav/book", "") + &row("%62ook", "");
    let multiple = row("book", "<getetag>a</getetag><getetag>b</getetag>");
    let conflicting = row("book", "").replace("200 OK", "403 Denied") + &row("book", "");
    for value in [duplicate, multiple, conflicting] {
        assert!(matches!(parse(&dir, &value), Err(Error::Response)));
    }
    for xml in [
        r#"<!DOCTYPE root [<!ENTITY a "text">]><multistatus xmlns="DAV:">&a;</multistatus>"#,
        "<multistatus/>",
    ] {
        assert!(matches!(
            listing::parse(&dir, xml.as_bytes()),
            Err(Error::Response)
        ));
    }
    let rows = (0..=10_000)
        .map(|i| row(&i.to_string(), ""))
        .collect::<String>();
    assert!(matches!(parse(&dir, &rows), Err(Error::Limit)));
    let overflow = row("first", "") + &row(&"x".repeat(1025), "");
    assert!(matches!(parse(&dir, &overflow), Err(Error::Limit)));
}
