use super::*;
use iris_plugin_sdk::{
    api::v2::{
        Generation, Role,
        task::{CredentialBucket, Task},
    },
    testing::{MockHost, completed_err, init_event, scoped_event},
};
use serde_json::json;

mod regressions;

type Mock = MockHost;

fn scoped(window: u64, body: HostEvent<Value>) -> HostEvent<Value> {
    scoped_event(window, Generation::default(), body)
}
fn done(id: Id, result: Value) -> HostEvent<Value> {
    HostEvent::Completed {
        operation_id: id,
        generation: Generation::default(),
        result,
    }
}
const FIXTURE_CRED_KEY: &str = "cred.0102030405060708090a0b0c0d0e0f10";

fn fixture(endpoint: &str) -> (WebDav, Mock) {
    let mut plugin = WebDav::default();
    let mut host = MockHost::with_random_fill(42);
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (id, task) = host.pop();
    assert!(matches!(task, Task::StateRead { key } if key == "servers"));
    let servers = json!([{
        "id": "nas",
        "name": "NAS",
        "endpoint": endpoint,
        "auth": {"kind": "basic", "username": "test"},
        "credential_key": FIXTURE_CRED_KEY,
        "allow_insecure_auth": true
    }])
    .to_string();
    let commands = plugin
        .event(
            done(id, json!({"ok":{"store_value":servers,"revision":"1"}})),
            &mut host,
        )
        .unwrap();
    assert!(matches!(&commands[0], HostCommand::SetSources { sources } if sources[0].id == "nas"));
    for window in [1, 2] {
        plugin
            .event(
                scoped(window, HostEvent::WindowOpened { snapshot: None }),
                &mut host,
            )
            .unwrap();
    }
    (plugin, host)
}
fn complete_probe(
    plugin: &mut WebDav,
    host: &mut Mock,
    window: u64,
    origin: &str,
    url: &str,
    read_stored_secret: bool,
) -> Vec<HostCommand> {
    let (origin_op, task) = host.pop();
    assert!(matches!(task, Task::OriginLookup { origin: requested } if requested == origin));
    plugin
        .event(
            scoped(
                window,
                done(
                    origin_op,
                    json!({"ok":{"origin":origin,"origin_grant":"991","insecure_auth":true}}),
                ),
            ),
            host,
        )
        .unwrap();
    if read_stored_secret {
        let (sec_op, task) = host.pop();
        assert!(matches!(
            task,
            Task::SecretRead {
                bucket: CredentialBucket::Plugin,
                ..
            }
        ));
        plugin
            .event(
                scoped(
                    window,
                    done(
                        sec_op,
                        json!({"ok":{"store_value":"password","revision":null}}),
                    ),
                ),
                host,
            )
            .unwrap();
    }
    let (http_op, task) = host.pop();
    assert!(matches!(task, Task::HttpStart {
        method, url: requested, follow_redirects: false, timeout_ms: Some(15_000), ..
    } if method == "PROPFIND" && requested == url));
    finish_probe(plugin, host, window, http_op, url)
}

fn finish_probe(
    plugin: &mut WebDav,
    host: &mut Mock,
    window: u64,
    http_op: Id,
    url: &str,
) -> Vec<HostCommand> {
    plugin
        .event(
            scoped(
                window,
                done(
                    http_op,
                    json!({"ok":{"state":"response","stream_handle":"980","status":207,"url":url,"headers":[],"written":null}}),
                ),
            ),
            host,
        )
        .unwrap();
    let (read_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::HttpRead {
            handle: Id(980),
            ..
        }
    ));
    host.blobs.insert(
        Id(981),
        b"<d:multistatus xmlns:d='DAV:'></d:multistatus>".to_vec(),
    );
    plugin
        .event(
            scoped(
                window,
                done(read_op, json!({"ok":{"eof":true,"text":null,"blob":"981"}})),
            ),
            host,
        )
        .unwrap()
}
fn browse(request: u64) -> HostEvent<Value> {
    HostEvent::SourceBrowse {
        request_id: Id(request),
        source_id: "nas".into(),
        folder_id: None,
        page: None,
        query: None,
        filters: BTreeMap::new(),
    }
}
fn authorize(plugin: &mut WebDav, host: &mut Mock, window: u64, origin: &str) -> Id {
    let (id, task) = host.pop();
    assert!(matches!(task, Task::OriginLookup { .. }));
    plugin
        .event(
            scoped(
                window,
                done(
                    id,
                    json!({"ok":{"origin":origin,"origin_grant":"991","insecure_auth":true}}),
                ),
            ),
            host,
        )
        .unwrap();
    let (id, task) = host.pop();
    assert!(
        matches!(task, Task::SecretRead { bucket: CredentialBucket::Plugin, key } if key == FIXTURE_CRED_KEY)
    );
    plugin
        .event(
            scoped(
                window,
                done(id, json!({"ok":{"store_value":"password","revision":null}})),
            ),
            host,
        )
        .unwrap();
    let (id, task) = host.pop();
    assert!(
        matches!(task, Task::HttpStart { origin_grant: Some(Id(991)), follow_redirects:false, headers, .. } if headers.iter().any(|(k,_)| k == "Authorization"))
    );
    id
}
#[test]
fn private_origin_and_plaintext_approval_precede_secrets_and_cancellation_is_scoped() {
    let (mut plugin, mut host) = fixture("http://192.168.1.50:5244/dav/");
    plugin.event(scoped(1, browse(100)), &mut host).unwrap();
    let (id, _) = host.pop();
    let commands = plugin.event(scoped(1, done(id, json!({"ok":{"origin":"http://192.168.1.50:5244", "origin_grant":"991", "insecure_auth":false}}))), &mut host).unwrap();
    assert!(matches!(
        &commands[0],
        HostCommand::RequestOrigin {
            request_id: Id(100),
            ..
        }
    ));
    assert!(
        host.tasks.is_empty(),
        "legacy checkbox must not authorize reading or sending secrets"
    );
    let commands = plugin
        .event(
            scoped(
                2,
                HostEvent::OriginGranted {
                    request_id: Id(100),
                    origin: "http://192.168.1.50:5244".into(),
                    grant: Some(Id(991)),
                    insecure_auth: true,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(commands.is_empty());
    assert!(
        host.tasks.is_empty(),
        "another window cannot finish the consent"
    );
    plugin
        .event(
            scoped(
                1,
                HostEvent::RequestCancelled {
                    request_id: Id(100),
                },
            ),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            scoped(
                1,
                HostEvent::OriginGranted {
                    request_id: Id(100),
                    origin: "http://192.168.1.50:5244".into(),
                    grant: Some(Id(991)),
                    insecure_auth: true,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        host.tasks.is_empty(),
        "a late approval cannot restart cancelled I/O"
    );
    plugin.event(scoped(1, browse(101)), &mut host).unwrap();
    let one = authorize(&mut plugin, &mut host, 1, "http://192.168.1.50:5244");
    plugin.event(scoped(2, browse(102)), &mut host).unwrap();
    let two = authorize(&mut plugin, &mut host, 2, "http://192.168.1.50:5244");
    let full = plugin.event(scoped(2, browse(103)), &mut host).unwrap();
    assert!(matches!(full.as_slice(), [HostCommand::SourceError { .. }]));
    plugin
        .event(
            scoped(
                1,
                HostEvent::RequestCancelled {
                    request_id: Id(101),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(host.closed.contains(&one));
    assert!(!host.closed.contains(&two));
    assert_eq!(plugin.windows[&Id(2)].jobs.len(), 1);
}
#[test]
fn bounded_http_reads_produce_pages_and_cached_playback_without_extra_propfind() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    plugin.event(scoped(1, browse(100)), &mut host).unwrap();
    let operation = authorize(&mut plugin, &mut host, 1, "https://nas.example");
    plugin.event(scoped(1, done(operation, json!({"ok":{"state":"response","stream_handle":"990","status":207,"url":"https://nas.example/dav/","headers":[],"written":null}}))), &mut host).unwrap();
    let (operation, task) = host.pop();
    assert!(matches!(
        task,
        Task::HttpRead {
            handle: Id(990),
            ..
        }
    ));
    let mut xml = String::from("<d:multistatus xmlns:d='DAV:'>");
    for index in 0..200 {
        xml.push_str(&format!("<d:response><d:href>/dav/ep{index}.mp4</d:href><d:propstat><d:status>HTTP/1.1 200 OK</d:status><d:prop><d:getcontentlength>123</d:getcontentlength></d:prop></d:propstat></d:response>"));
    }
    xml.push_str(
        "<d:response><d:href>/dav/ep2.zh.srt</d:href><d:prop/></d:response></d:multistatus>",
    );
    host.blobs.insert(Id(989), xml.into_bytes());
    let first = plugin
        .event(
            scoped(
                1,
                done(
                    operation,
                    json!({"ok":{"eof":true,"text":null,"blob":"989"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let HostCommand::ProvideSourcePage { page, .. } = &first[0] else {
        panic!("expected page")
    };
    assert_eq!(page.entries[2].name, "ep2.mp4");
    assert_eq!(page.entries.len(), 128);
    assert_eq!(page.folder_id, None);
    assert!(host.closed.contains(&Id(990)));
    let next = plugin
        .event(
            scoped(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(101),
                    source_id: "nas".into(),
                    folder_id: page.folder_id.clone(),
                    page: page.next_page.clone(),
                    query: None,
                    filters: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(&next[0], HostCommand::ProvideSourcePage { page, .. } if page.entries.len() == 72 && page.next_page.is_none() && page.folder_id.is_none())
    );
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceResolve {
                    request_id: Id(102),
                    source_id: "nas".into(),
                    folder_id: Some("/".into()),
                    entry_id: "/ep2.mp4".into(),
                    variant: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (id, _) = host.pop();
    plugin.event(scoped(1, done(id, json!({"ok":{"origin":"https://nas.example", "origin_grant":"991", "insecure_auth":false}}))), &mut host).unwrap();
    let (id, _) = host.pop();
    let resolved = plugin
        .event(
            scoped(
                1,
                done(id, json!({"ok":{"store_value":"password","revision":null}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(&resolved[0], HostCommand::ResolveStream { media, .. } if media.stream.entry_id.as_deref() == Some("/ep2.mp4") && media.stream.subtitles.len() == 1 && media.playlist.iter().any(|i| i.entry_id == "/ep2.mp4"))
    );
    assert!(host.tasks.is_empty());
    assert!(serde_json::to_vec(&resolved).unwrap().len() < 64 * 1024);
}
#[test]
fn credentials_are_versioned_before_config_commit_and_uncertain_writes_reload() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let mut fields = edit_fields();
    fields.insert("name".into(), "Renamed".into());
    fields.insert("password".into(), "new-password".into());
    for window in [1, 2] {
        open_edit(&mut plugin, &mut host, window);
    }
    assert!(submit_edit(&mut plugin, &mut host, 1, fields.clone()).is_empty());
    let cmds = complete_probe(
        &mut plugin,
        &mut host,
        1,
        "https://nas.example",
        "https://nas.example/dav/",
        false,
    );
    assert!(cmds.is_empty());
    let (id, task) = host.pop();
    assert!(
        matches!(task, Task::SecretWrite { key, value:Some(v), .. } if key.starts_with("cred.") && v == "new-password")
    );
    assert_eq!(plugin.servers[0].name, "NAS");
    let busy = submit_edit(&mut plugin, &mut host, 2, fields);
    assert!(matches!(&busy[0], HostCommand::ShowToast { .. }));
    assert!(host.tasks.is_empty());
    plugin
        .event(
            scoped(1, done(id, json!({"ok":{"stored":true,"revision":null}}))),
            &mut host,
        )
        .unwrap();
    let (write, task) = host.pop();
    let Task::StateWrite {
        value: Some(saved), ..
    } = task
    else {
        panic!("configuration must follow successful secret write")
    };
    assert!(saved.contains("cred."));
    assert!(!saved.contains("new-password"));
    // A window can disappear after the atomic filesystem commit but before receipt.
    plugin
        .event(HostEvent::WindowClosed { window: Id(1) }, &mut host)
        .unwrap();
    assert!(!plugin.config.is_loaded());
    plugin
        .event(
            scoped(
                2,
                HostEvent::Command {
                    id: "add_server".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (id, task) = host.pop();
    assert!(matches!(task, Task::StateRead { .. }));
    plugin
        .event(
            scoped(
                2,
                done(id, json!({"ok":{"store_value":saved,"revision":"2"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.servers[0].name, "Renamed");
    let late = plugin
        .event(
            scoped(2, done(write, json!({"ok":{"stored":true,"revision":"2"}}))),
            &mut host,
        )
        .unwrap();
    assert!(late.is_empty());
    assert!(
        host.tasks.is_empty(),
        "unconfirmed old credential must not be deleted"
    );
}
fn parse_listing(
    xml: &str,
    url: &url::Url,
    path: &str,
) -> Result<protocol::WebDavListResult, ErrorCode> {
    protocol::Propfind::new(url, path)?
        .push(url, xml.as_bytes(), true)?
        .ok_or(ErrorCode::BadState)
}

#[test]
fn deep_directory_playlist_keeps_the_selected_episode_and_adjacent_rows_in_order() {
    let (plugin, _) = fixture("https://nas.example/dav/");
    let conn = &plugin.servers[0];
    // Each path and HTTP URL fits 4096 bytes, but the 16 preceding paths
    // alone exceed the entire 56 KiB resolve reply budget.
    let folder = format!("/{}", "a".repeat(184)).repeat(20);
    let url = conn.build_url(&folder, true).unwrap();
    let mut xml = String::from("<multistatus xmlns='DAV:'>");
    for i in 0..18 {
        xml.push_str(&format!("<response><href>ep{i}.mp4</href></response>"));
    }
    xml.push_str("</multistatus>");
    let listing = parse_listing(&xml, &url, &folder).unwrap();
    let selected = format!("{folder}/ep16.mp4");
    assert!(conn.build_url(&selected, false).unwrap().as_str().len() <= 4096);
    let cache = browse::Cache::new(
        conn.clone(),
        std::rc::Rc::new(listing),
        Id(1),
        None,
        Some(folder.clone()),
    )
    .unwrap();
    let first = cache.first_page(Id(1), Some(&folder)).unwrap();
    assert!(matches!(
        first.as_slice(),
        [HostCommand::ProvideSourcePage { page, .. }] if page.next_page.is_some()
    ));

    let commands = cache.resolve(Id(2), &selected, &[], Some(Id(9))).unwrap();
    let [HostCommand::ResolveStream { media, .. }] = commands.as_slice() else {
        panic!("expected ResolveStream");
    };
    let rows = &media.playlist;
    assert!((3..18).contains(&rows.len()));
    let expected = &cache.listing.entries[18 - rows.len()..];
    for (row, item) in rows.iter().zip(expected) {
        assert_eq!(row.entry_id, item.path);
    }
    assert_eq!(rows[rows.len() - 2].entry_id, selected);
    let reply = iris_plugin_sdk::api::v2::Reply::Ok { ok: commands };
    assert!(serde_json::to_vec(&reply).unwrap().len() <= 56 * 1024);
}

#[test]
fn subtitles_follow_the_longest_video_stem_across_browse_pages() {
    let (plugin, _) = fixture("https://nas.example/dav/");
    let conn = &plugin.servers[0];
    let (url, _) = conn.root_segments().unwrap();
    let mut xml = String::from("<multistatus xmlns='DAV:'>");
    // Put both containers for Film 2 on the first page and Film.mp4 on the next.
    for i in 0..125 {
        xml.push_str(&format!("<response><href>/dav/a{i}.mp4</href></response>"));
    }
    for name in [
        "Film.mp4",
        "Film%202.mp4",
        "Film%202.mkv",
        "Film%202.en.mp3",
        "Film%202.srt",
        "film%202.en.srt",
    ] {
        xml.push_str(&format!("<response><href>/dav/{name}</href></response>"));
    }
    xml.push_str("</multistatus>");
    let listing = parse_listing(&xml, &url, "/").unwrap();
    let cache =
        browse::Cache::new(conn.clone(), std::rc::Rc::new(listing), Id(1), None, None).unwrap();
    let first = cache.first_page(Id(1), None).unwrap();
    let [HostCommand::ProvideSourcePage { page, .. }] = first.as_slice() else {
        panic!("expected first page");
    };
    let next = cache
        .page(Id(2), "nas", None, None, page.next_page.as_deref().unwrap())
        .unwrap();
    let [HostCommand::ProvideSourcePage { page, .. }] = next.as_slice() else {
        panic!("expected second page");
    };
    assert_eq!(page.entries[0].name, "Film.mp4");

    let subtitles = |path| {
        let commands = cache.resolve(Id(3), path, &[], Some(Id(9))).unwrap();
        let [HostCommand::ResolveStream { media, .. }] = commands.as_slice() else {
            panic!("expected ResolveStream");
        };
        media
            .stream
            .subtitles
            .iter()
            .map(|sub| (sub.label.clone(), sub.default))
            .collect::<Vec<_>>()
    };
    assert!(subtitles("/Film.mp4").is_empty());
    for path in ["/Film 2.mp4", "/Film 2.mkv"] {
        assert_eq!(
            subtitles(path),
            [
                ("film 2.en.srt".to_owned(), true),
                ("Film 2.srt".to_owned(), false)
            ]
        );
    }
}

#[test]
fn subtitle_language_suffix_preserves_unicode_stem_ownership() {
    let url = url::Url::parse("https://nas.example/dav/").unwrap();
    let xml = concat!(
        "<multistatus xmlns='DAV:'>",
        "<response><href>/dav/Film.mp4</href></response>",
        "<response><href>/dav/Film%20İΟΣ.mp4</href></response>",
        "<response><href>/dav/Film%20İΟΣ.en.srt</href></response>",
        "<response><href>/dav/film%20i\u{307}ος.srt</href></response>",
        "</multistatus>"
    );
    let listing = parse_listing(xml, &url, "/").unwrap();
    assert!(listing.matching_subtitles("Film.mp4").is_empty());
    // İ expands when lowercased, and the final Σ must stay word-final.
    assert_eq!(listing.matching_subtitles("Film İΟΣ.mp4").len(), 2);
}

#[test]
fn directory_children_use_one_authority_and_one_decoded_path_level() {
    let (plugin, _) = fixture("https://nas.example/dav/");
    let (url, _) = plugin.servers[0].root_segments().unwrap();
    let mut xml = String::from("<d:multistatus xmlns:d='DAV:'>");
    for href in [
        "/dav/movie%201.mp4?opaque",
        "/dav/movie 1.mp4#duplicate",
        "/dav/影片%3F1.mp4#fragment",
        "dav/?self",
        "./dav/?child",
        "/dav/%FF.mp4",
        "/DAV/a%20b/",
        "two.mp4",
        "//nas.example/dav/three.mp4",
        "https://nas.example/dav/four.mp4",
        "//other.example/dav/foreign.mp4",
        "//nas.example:9443/dav/port.mp4",
        "//user@nas.example/dav/user.mp4",
        "/dav/sub/nested.mp4",
        "/dav/bad%5Cname.mp4",
        "/dav/%2e%2e/escaped.mp4",
        "/dav/bad%2Fname.mp4",
        "/dav/bad%00.mp4",
        "/other/foreign.mp4",
    ] {
        xml.push_str(&format!(
            "<d:response><d:href>{href}</d:href><d:prop/></d:response>"
        ));
    }
    xml.push_str("</d:multistatus>");
    let listing = parse_listing(&xml, &url, "/").unwrap();
    assert_eq!(
        listing
            .entries
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        [
            "/four.mp4",
            "/movie 1.mp4",
            "/three.mp4",
            "/two.mp4",
            "/影片?1.mp4"
        ]
    );
    assert_eq!(listing.subfolders.len(), 2);
    assert_eq!(listing.subfolders[0].path, "/a b");
    assert_eq!(listing.subfolders[1].path, "/dav");
}

#[test]
fn http_dates_validate_the_calendar_before_converting_to_unix_seconds() {
    use protocol::parse_http_date;

    for raw in [
        "Thu, 29 Feb 2024 00:00:00 GMT",
        "Thursday, 29-Feb-24 00:00:00 GMT",
        "Thu Feb 29 00:00:00 2024",
    ] {
        assert_eq!(parse_http_date(raw), Some(1_709_164_800), "{raw}");
    }
    assert_eq!(
        parse_http_date("Tue, 29 Feb 2000 00:00:00 GMT"),
        Some(951_782_400)
    );
    for raw in [
        "Wed, 29 Feb 2023 00:00:00 GMT",
        "Fri, 31 Feb 2023 00:00:00 GMT",
        "Mon, 29 Feb 2100 00:00:00 GMT",
        "Mon Apr 31 00:00:00 2023",
        "Fri, 03 Marble 2023 00:00:00 GMT",
        "Friday, 03-Mar-23-extra 00:00:00 GMT",
        "Friday, 03-Mar-3 00:00:00 GMT",
    ] {
        assert_eq!(parse_http_date(raw), None, "{raw}");
    }
}

#[test]
fn invalid_modification_date_does_not_hide_entries_or_affect_other_timestamps() {
    let (plugin, _) = fixture("https://nas.example/dav/");
    let conn = &plugin.servers[0];
    let (url, _) = conn.root_segments().unwrap();
    let xml = concat!(
        "<multistatus xmlns='DAV:'>",
        "<response><href>/dav/a.mp4</href><prop>",
        "<getlastmodified>Fri, 31 Feb 2023 00:00:00 GMT</getlastmodified>",
        "</prop></response>",
        "<response><href>/dav/b.mp4</href><prop>",
        "<getlastmodified>Fri, 03 Mar 2023 00:00:00 GMT</getlastmodified>",
        "</prop></response></multistatus>"
    );
    let listing = parse_listing(xml, &url, "/").unwrap();
    let cache =
        browse::Cache::new(conn.clone(), std::rc::Rc::new(listing), Id(1), None, None).unwrap();
    let commands = cache.first_page(Id(1), None).unwrap();
    let [HostCommand::ProvideSourcePage { page, .. }] = commands.as_slice() else {
        panic!("expected ProvideSourcePage");
    };
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].name, "a.mp4");
    assert_eq!(page.entries[0].modified_secs, None);
    assert_eq!(page.entries[1].name, "b.mp4");
    assert_eq!(page.entries[1].modified_secs, Some(1_677_801_600u64.into()));
}

#[test]
fn xml_and_modal_reject_scope_escape_and_dtd() {
    let (plugin, _) = fixture("https://nas.example/dav/");
    let conn = &plugin.servers[0];
    let (url, _) = conn.root_segments().unwrap();
    let xml = "<d:multistatus xmlns:d='DAV:'><d:response><d:href>https://evil.example/dav/steal.mp4</d:href><d:prop/></d:response><d:response><d:href>/dav/a%2fb.mp4</d:href><d:prop/></d:response><d:response><d:href>/other/hidden.mp4</d:href><d:prop/></d:response><d:response><d:href>/dav/ok.mp4</d:href><d:prop/></d:response></d:multistatus>";
    let listing = parse_listing(xml, &url, "/").unwrap();
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].path, "/ok.mp4");
    assert!(
        parse_listing(
            "<!DOCTYPE a [<!ENTITY x SYSTEM 'file:///secret'>]><a>&x;</a>",
            &url,
            "/"
        )
        .is_err()
    );
    let values = BTreeMap::from([
        ("name".into(), "NAS".into()),
        ("endpoint".into(), "https://nas.example/dav/".into()),
        ("auth".into(), "basic".into()),
        ("username".into(), "different".into()),
    ]);
    assert!(
        modal::validate_modal_submit(&plugin.servers, "webdav.edit", Some("nas"), &values).is_err()
    );
    assert!(config::decode_servers(Some("not JSON")).is_err());
    assert!(media::is_subtitle(std::path::Path::new("/Movies/ep1.ssa")));
    assert!(media::is_subtitle(std::path::Path::new("/Movies/ep1.SSA")));
    let sub_xml = "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav/ep1.mkv</d:href><d:prop/></d:response><d:response><d:href>/dav/ep1.zh.ssa</d:href><d:prop/></d:response></d:multistatus>";
    let sub_listing = parse_listing(sub_xml, &url, "/").unwrap();
    assert_eq!(sub_listing.subtitles.len(), 1);
    assert_eq!(sub_listing.subtitles[0].name, "ep1.zh.ssa");

    // Folders emitted by WebDAV browse cache are navigable only (not directly playable via
    // `SourceResolve`, which resolves individual media entries + sibling playlists).
    let folder_xml = "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav/Season1/</d:href><d:propstat><d:status>HTTP/1.1 200 OK</d:status><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response><d:response><d:href>/dav/ep1.mp4</d:href><d:prop/></d:response></d:multistatus>";
    let folder_listing = parse_listing(folder_xml, &url, "/").unwrap();
    let cache = browse::Cache::new(
        conn.clone(),
        std::rc::Rc::new(folder_listing),
        Id(1),
        None,
        None,
    )
    .unwrap();
    let page_cmds = cache.first_page(Id(1), None).unwrap();
    let [HostCommand::ProvideSourcePage { page, .. }] = page_cmds.as_slice() else {
        panic!("expected ProvideSourcePage");
    };
    assert_eq!(
        cache
            .page(Id(1), "nas", Some("/"), None, "1:1")
            .unwrap_err(),
        ErrorCode::StaleHandle,
        "root cursor from None must not cross into Some(\"/\") browse identity"
    );
    assert_eq!(page.entries.len(), 2);
    assert!(!page.entries[0].playable_folder);
    assert!(!page.entries[1].playable_folder);
    assert!(page.breadcrumbs.is_empty());

    // Subfolder listings emit clickable path breadcrumbs.
    let sub_url = conn.build_url("/Movies/4K", true).unwrap();
    let sub_folder_xml = "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav/Movies/4K/film.mkv</d:href><d:prop/></d:response></d:multistatus>";
    let sub_folder_listing = parse_listing(sub_folder_xml, &sub_url, "/Movies/4K").unwrap();
    let sub_cache = browse::Cache::new(
        conn.clone(),
        std::rc::Rc::new(sub_folder_listing),
        Id(2),
        None,
        Some("/Movies/4K".into()),
    )
    .unwrap();
    let sub_cmds = sub_cache.first_page(Id(2), Some("/Movies/4K")).unwrap();
    let [HostCommand::ProvideSourcePage { page: sub_page, .. }] = sub_cmds.as_slice() else {
        panic!("expected subfolder ProvideSourcePage");
    };
    assert_eq!(sub_page.breadcrumbs.len(), 2);
    assert_eq!(
        sub_page.breadcrumbs[0].folder_id.as_deref(),
        Some("/Movies")
    );
    assert_eq!(sub_page.breadcrumbs[0].label, "Movies");
    assert_eq!(
        sub_page.breadcrumbs[1].folder_id.as_deref(),
        Some("/Movies/4K")
    );
    assert_eq!(sub_page.breadcrumbs[1].label, "4K");
}

#[test]
fn connect_verifies_before_writing_credentials_and_opens_only_after_commit() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let values = BTreeMap::from([
        ("name".into(), "Home NAS".into()),
        ("endpoint".into(), "https://home.example/dav/".into()),
        ("auth".into(), "basic".into()),
        ("username".into(), "yuki".into()),
        ("password".into(), "pw".into()),
    ]);
    let cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal::ADD_MODAL_ID.into(),
                    values,
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(cmds.is_empty());
    let (origin_op, task) = host.pop();
    assert!(matches!(task, Task::OriginLookup { .. }));
    let origin_cmds = plugin
        .event(
            scoped(
                1,
                done(
                    origin_op,
                    json!({"error":{"code": ErrorCode::Denied as i32, "message": null}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let [HostCommand::RequestOrigin { request_id, origin }] = origin_cmds.as_slice() else {
        panic!("expected probe RequestOrigin, got {origin_cmds:?}");
    };
    assert_eq!(origin, "https://home.example");
    let granted_cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::OriginGranted {
                    request_id: *request_id,
                    origin: origin.clone(),
                    grant: Some(Id(501)),
                    insecure_auth: false,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(granted_cmds.is_empty());
    let (http_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::HttpStart { method, origin_grant: Some(Id(501)), follow_redirects: false, timeout_ms: Some(15_000), .. } if method == "PROPFIND"
    ));
    assert!(host.tasks.is_empty());
    plugin
        .event(
            scoped(
                1,
                done(
                    http_op,
                    json!({"ok":{"state":"response","stream_handle":"880","status":207,"url":"https://home.example/dav/","headers":[],"written":null}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (read_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::HttpRead {
            handle: Id(880),
            ..
        }
    ));
    assert!(
        host.tasks.is_empty(),
        "HTTP 207 alone cannot authorize a write"
    );
    host.blobs.insert(
        Id(881),
        b"<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav/Movies/</d:href><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:response><d:response><d:href>/dav/ep1.mp4</d:href><d:prop/></d:response></d:multistatus>"
            .to_vec(),
    );
    let checked = plugin
        .event(
            scoped(
                1,
                done(read_op, json!({"ok":{"eof":true,"text":null,"blob":"881"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(host.closed.contains(&Id(880)));
    assert!(checked.is_empty());
    assert_eq!(plugin.servers.len(), 1);
    let (sec_op, task) = host.pop();
    assert!(matches!(task, Task::SecretWrite { value: Some(secret), .. } if secret == "pw"));
    assert!(host.tasks.is_empty());
    let pending = plugin
        .event(
            scoped(
                1,
                done(sec_op, json!({"ok":{"stored":true,"revision":null}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(pending.is_empty());
    assert_eq!(plugin.servers.len(), 1);
    let (state_op, task) = host.pop();
    assert!(matches!(task, Task::StateWrite { .. }));
    let done_cmds = plugin
        .event(
            scoped(
                1,
                done(state_op, json!({"ok":{"stored":true,"revision":"2"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.servers.len(), 2);
    assert_eq!(plugin.servers[1].base_path, "/");
    assert!(host.tasks.is_empty());
    assert!(done_cmds.iter().any(|c| matches!(
        c, HostCommand::CloseModal { id: Some(id) } if id == modal::ADD_MODAL_ID
    )));
    assert!(done_cmds.iter().any(|c| matches!(
        c,
        HostCommand::OpenSourceFolder { source_id, folder_id: None } if source_id == "home-nas"
    )));
    assert!(done_cmds.iter().any(|c| matches!(
        c,
        HostCommand::ShowToast { message } if message.contains("已连通 · 2 项")
    )));
}

#[test]
fn probe_auth_failure_reports_actionable_error_without_saving() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let values = BTreeMap::from([
        ("name".into(), "Bad Auth".into()),
        ("endpoint".into(), "https://bad.example/dav/".into()),
        ("auth".into(), "basic".into()),
        ("username".into(), "yuki".into()),
        ("password".into(), "wrong".into()),
    ]);
    plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal::ADD_MODAL_ID.into(),
                    values,
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (origin_op, _) = host.pop();
    plugin
        .event(
            scoped(
                1,
                done(
                    origin_op,
                    json!({"ok":{"origin":"https://bad.example","origin_grant":"600","insecure_auth":false}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (http_op, _) = host.pop();
    let err_cmds = plugin
        .event(
            scoped(
                1,
                done(
                    http_op,
                    json!({"ok":{"state":"response","stream_handle":"601","status":401,"url":"https://bad.example/dav/","headers":[["WWW-Authenticate","Basic realm=\"dav\""]],"written":null}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(host.closed.contains(&Id(601)));
    assert_eq!(plugin.servers.len(), 1, "failed probe must not save server");
    assert!(host.tasks.is_empty());
    assert!(plugin.windows[&Id(1)].probe.is_none());
    assert!(matches!(
        err_cmds.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("用户名或密码不对")
    ));
}

fn open_edit(
    plugin: &mut WebDav,
    host: &mut Mock,
    window: u64,
) -> iris_plugin_sdk::api::PluginModal {
    let mut commands = plugin
        .event(
            scoped(
                window,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Configure,
                },
            ),
            host,
        )
        .unwrap();
    let Some(HostCommand::OpenModal { modal }) = commands.pop() else {
        panic!("expected an edit form");
    };
    assert!(commands.is_empty());
    *modal
}

fn edit_fields() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("name".into(), "NAS Renamed".into()),
        ("endpoint".into(), "https://nas.example/dav/".into()),
        ("auth".into(), "basic".into()),
        ("username".into(), "test".into()),
        ("password".into(), String::new()),
        ("more_options".into(), "false".into()),
    ])
}

fn submit_edit(
    plugin: &mut WebDav,
    host: &mut Mock,
    window: u64,
    values: BTreeMap<String, String>,
) -> Vec<HostCommand> {
    plugin
        .event(
            scoped(
                window,
                HostEvent::ModalSubmit {
                    id: modal::EDIT_MODAL_ID.into(),
                    values,
                    action: None,
                },
            ),
            host,
        )
        .unwrap()
}

#[test]
fn collapsed_edit_probes_and_persists_the_saved_folder_and_keeps_the_credential() {
    use iris_plugin_sdk::api::Widget;
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    plugin.servers[0].base_path = "/Movies".into();
    let form = open_edit(&mut plugin, &mut host, 1);
    assert_eq!(form.title, "编辑「NAS」");
    assert_eq!(form.submit_label.as_deref(), Some("连接"));
    assert!(form.secondary_actions.is_empty());
    assert!(form.widgets.iter().any(|w| matches!(
        w, Widget::Toggle { id, checked: true, action_id: None, .. } if id == "more_options"
    )));
    assert!(form.widgets.iter().any(|w| matches!(
        w, Widget::Input { id, value, visible_when: Some(cond), .. }
            if id == "base_path" && value == "/Movies" && cond.field == "more_options" && cond.matches("true")
    )));
    assert!(form.widgets.iter().any(|w| matches!(
        w, Widget::Input {id, value, secret: true, ..} if id == "password" && value.is_empty()
    )));
    assert!(submit_edit(&mut plugin, &mut host, 1, edit_fields()).is_empty());
    assert!(
        complete_probe(
            &mut plugin,
            &mut host,
            1,
            "https://nas.example",
            "https://nas.example/dav/Movies/",
            true
        )
        .is_empty()
    );
    let (write, task) = host.pop();
    let Task::StateWrite {
        value: Some(raw), ..
    } = task
    else {
        panic!("expected a configuration write without changing the secret");
    };
    let saved = config::decode_servers(Some(&raw)).unwrap();
    assert_eq!(saved[0].base_path, "/Movies");
    assert_eq!(config::secret_key(&saved[0]), Some(FIXTURE_CRED_KEY));
    let result = plugin
        .event(
            scoped(1, done(write, json!({"ok":{"stored":true}}))),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.servers, saved);
    assert!(host.tasks.is_empty());
    assert!(result.iter().any(|cmd| matches!(
        cmd,
        HostCommand::SetSources { sources }
            if sources[0].subtitle.as_deref() == Some("https://nas.example/dav/ · /Movies")
    )));
    assert!(result.iter().any(|cmd| matches!(
        cmd,
        HostCommand::OpenSourceFolder { source_id, folder_id: None } if source_id == "nas"
    )));

    // An explicitly cleared field is distinct from an omitted field.
    let mut fields = edit_fields();
    fields.insert("more_options".into(), "true".into());
    fields.insert("base_path".into(), String::new());
    let reset =
        modal::validate_modal_submit(&plugin.servers, modal::EDIT_MODAL_ID, Some("nas"), &fields)
            .unwrap();
    assert_eq!(reset.conn.base_path, "/");
    assert_eq!(config::secret_key(&reset.conn), Some(FIXTURE_CRED_KEY));
}

#[test]
fn undeclared_secondary_submission_cannot_start_a_connection() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let form = open_edit(&mut plugin, &mut host, 1);
    let commands = plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: form.id,
                    values: edit_fields(),
                    action: Some("unexpected".into()),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        commands.as_slice(),
        [HostCommand::ShowToast { .. }]
    ));
    assert!(host.tasks.is_empty());
    assert!(plugin.windows[&Id(1)].probe.is_none());
}

#[test]
fn changed_login_or_server_requires_matching_credentials_before_io() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let original = plugin.servers.clone();
    let form = open_edit(&mut plugin, &mut host, 1);
    assert!(form.widgets.iter().any(|w| matches!(
        w, iris_plugin_sdk::api::Widget::Toggle { id, checked: false, .. } if id == "more_options"
    )));
    for (field, value, message) in [
        (
            "endpoint",
            "https://other.example/dav/",
            "改了地址，密码要重新填一次",
        ),
        (
            "endpoint",
            "http://nas.example/dav/",
            "改了地址，密码要重新填一次",
        ),
        (
            "endpoint",
            "https://nas.example:5006/dav/",
            "改了地址，密码要重新填一次",
        ),
        ("endpoint", "https://nas.example/a%2Fb", "地址里的路径无效"),
        (
            "endpoint",
            "https://user:secret@nas.example/dav/",
            "不能带账号密码",
        ),
        ("username", "different", "改了用户名，密码要重新填一次"),
        ("auth", "token", "改了登录方式，令牌要重新填一次"),
    ] {
        let mut fields = edit_fields();
        fields.insert(field.into(), value.into());
        let commands = submit_edit(&mut plugin, &mut host, 1, fields);
        assert!(
            matches!(commands.as_slice(), [HostCommand::ShowToast { message: text }] if text.contains(message)),
            "{commands:?}"
        );
        assert!(host.tasks.is_empty());
        assert_eq!(plugin.servers, original);
    }
}

#[test]
fn edit_timeout_and_cancel_leave_original_untouched_and_retry_rechecks() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let original = plugin.servers.clone();
    open_edit(&mut plugin, &mut host, 1);
    assert!(submit_edit(&mut plugin, &mut host, 1, edit_fields()).is_empty());
    let http = authorize(&mut plugin, &mut host, 1, "https://nas.example");
    let failed = plugin
        .event(
            scoped(1, completed_err(http, ErrorCode::Timeout, None)),
            &mut host,
        )
        .unwrap();
    assert!(
        matches!(failed.as_slice(), [HostCommand::ShowToast { message }] if message.contains("太久没有回应"))
    );
    assert_eq!(plugin.servers, original);
    assert!(host.tasks.is_empty());
    assert!(plugin.windows[&Id(1)].probe.is_none());

    assert!(submit_edit(&mut plugin, &mut host, 1, edit_fields()).is_empty());
    let http = authorize(&mut plugin, &mut host, 1, "https://nas.example");
    let response = json!({"ok":{
        "state":"response", "stream_handle":"701", "status":207,
        "url":"https://nas.example/dav/", "headers":[]
    }});
    plugin
        .event(scoped(1, done(http, response)), &mut host)
        .unwrap();
    let (read, task) = host.pop();
    assert!(matches!(
        task,
        Task::HttpRead {
            handle: Id(701),
            ..
        }
    ));
    plugin
        .event(
            scoped(
                1,
                HostEvent::ModalCancel {
                    id: modal::EDIT_MODAL_ID.into(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(host.closed.contains(&read) && host.closed.contains(&Id(701)));
    let late = plugin
        .event(
            scoped(1, completed_err(read, ErrorCode::Cancelled, None)),
            &mut host,
        )
        .unwrap();
    assert!(late.is_empty());
    assert!(host.tasks.is_empty());
    assert_eq!(plugin.servers, original);
}

fn start_secret_update(plugin: &mut WebDav, host: &mut Mock) -> (Id, String) {
    open_edit(plugin, host, 1);
    let mut fields = edit_fields();
    fields.insert("password".into(), "replacement".into());
    assert!(submit_edit(plugin, host, 1, fields).is_empty());
    let checked = complete_probe(
        plugin,
        host,
        1,
        "https://nas.example",
        "https://nas.example/dav/",
        false,
    );
    assert!(checked.is_empty());
    let (write, task) = host.pop();
    let Task::SecretWrite {
        key,
        value: Some(secret),
        ..
    } = task
    else {
        panic!("expected new secret");
    };
    assert_eq!(secret, "replacement");
    assert_ne!(key, FIXTURE_CRED_KEY);
    assert!(host.tasks.is_empty());
    (write, key)
}

#[test]
fn cancelling_during_storage_never_opens_a_folder_or_drops_the_committed_credential() {
    for state_sent in [false, true] {
        let (mut plugin, mut host) = fixture("https://nas.example/dav/");
        let original = plugin.servers.clone();
        let (secret, new_key) = start_secret_update(&mut plugin, &mut host);
        let stored = |op| scoped(1, done(op, json!({"ok":{"stored":true}})));
        let pending = if state_sent {
            assert!(plugin.event(stored(secret), &mut host).unwrap().is_empty());
            let (write, task) = host.pop();
            assert!(matches!(task, Task::StateWrite { .. }));
            write
        } else {
            secret
        };
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::ModalCancel {
                        id: modal::EDIT_MODAL_ID.into(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(host.tasks.is_empty());
        let commands = plugin.event(stored(pending), &mut host).unwrap();
        let unused = if state_sent {
            assert_eq!(
                config::secret_key(&plugin.servers[0]),
                Some(new_key.as_str())
            );
            assert!(matches!(
                commands.as_slice(),
                [
                    HostCommand::SetSources { .. },
                    HostCommand::PublishSourceSummaries { .. }
                ]
            ));
            FIXTURE_CRED_KEY
        } else {
            assert_eq!(plugin.servers, original);
            assert!(commands.is_empty());
            new_key.as_str()
        };
        assert!(
            matches!(host.pop().1, Task::SecretWrite { key, value: None, .. } if key == unused)
        );
        assert!(host.tasks.is_empty());
        assert!(!plugin.config.is_saving());
    }
}

#[test]
fn save_failure_discards_only_new_secret_and_identical_retry_rechecks() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let original = plugin.servers.clone();
    let (write, key) = start_secret_update(&mut plugin, &mut host);
    let failed = plugin
        .event(
            scoped(1, done(write, json!({"ok":{"stored":false}}))),
            &mut host,
        )
        .unwrap();
    assert!(matches!(failed.as_slice(), [HostCommand::ShowToast { .. }]));
    assert!(
        matches!(host.pop().1, Task::SecretWrite { key: removed, value: None, .. } if removed == key)
    );
    assert!(host.tasks.is_empty());
    assert_eq!(plugin.servers, original);
    let mut fields = edit_fields();
    fields.insert("password".into(), "replacement".into());
    assert!(submit_edit(&mut plugin, &mut host, 1, fields).is_empty());
    assert!(matches!(host.pop().1, Task::OriginLookup { .. }));
    assert!(host.tasks.is_empty());
}

#[test]
fn connect_rejects_commit_if_edited_server_was_removed_or_changed_mid_probe() {
    for remove in [true, false] {
        let (mut plugin, mut host) = fixture("https://nas.example/dav/");
        open_edit(&mut plugin, &mut host, 1);
        assert!(submit_edit(&mut plugin, &mut host, 1, edit_fields()).is_empty());
        let http = authorize(&mut plugin, &mut host, 1, "https://nas.example");
        if remove {
            plugin
                .event(
                    scoped(
                        2,
                        HostEvent::SourceManage {
                            source_id: "nas".into(),
                            action: SourceManageAction::Remove,
                        },
                    ),
                    &mut host,
                )
                .unwrap();
        } else {
            open_edit(&mut plugin, &mut host, 2);
            let mut fields = edit_fields();
            fields.insert("name".into(), "Other window".into());
            assert!(submit_edit(&mut plugin, &mut host, 2, fields).is_empty());
            assert!(
                complete_probe(
                    &mut plugin,
                    &mut host,
                    2,
                    "https://nas.example",
                    "https://nas.example/dav/",
                    true
                )
                .is_empty()
            );
        }
        let (write, task) = host.pop();
        assert!(matches!(task, Task::StateWrite { .. }));
        plugin
            .event(
                scoped(2, done(write, json!({"ok":{"stored":true,"revision":"3"}}))),
                &mut host,
            )
            .unwrap();
        let expected = if remove {
            assert!(
                matches!(host.pop().1, Task::SecretWrite { key, value: None, .. } if key == FIXTURE_CRED_KEY)
            );
            assert!(plugin.servers.is_empty());
            "已经被移除"
        } else {
            assert_eq!(plugin.servers[0].name, "Other window");
            "另一个窗口更改"
        };
        let current = plugin.servers.clone();
        let commands = finish_probe(&mut plugin, &mut host, 1, http, "https://nas.example/dav/");
        assert!(
            matches!(commands.as_slice(),
            [HostCommand::ShowToast { message }] if message.contains(expected)),
            "{commands:?}"
        );
        assert_eq!(plugin.servers, current);
        assert!(host.tasks.is_empty());
    }
}

#[test]
fn connect_blocks_commit_and_reloads_when_lost_scope_invalidates_loaded() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");

    // Window 2 starts connecting to a second server.
    let values = BTreeMap::from([
        ("name".into(), "Office NAS".into()),
        ("endpoint".into(), "https://office.example/dav/".into()),
        ("auth".into(), "anonymous".into()),
    ]);
    plugin
        .event(
            scoped(
                2,
                HostEvent::ModalSubmit {
                    id: modal::ADD_MODAL_ID.into(),
                    values,
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (origin_op, _) = host.pop();
    plugin
        .event(
            scoped(
                2,
                done(
                    origin_op,
                    json!({"ok":{"origin":"https://office.example","origin_grant":"800","insecure_auth":false}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (http_op, _) = host.pop();
    plugin
        .event(
            scoped(
                2,
                done(
                    http_op,
                    json!({"ok":{"state":"response","stream_handle":"801","status":207,"url":"https://office.example/dav/","headers":[],"written":null}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (read_op, _) = host.pop();

    // Window 1 starts a config mutation (Remove) and closes mid-write -> lost_scope sets loaded = false.
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: iris_plugin_sdk::api::SourceManageAction::Remove,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (_rm_op, _) = host.pop();
    plugin
        .event(HostEvent::WindowClosed { window: Id(1) }, &mut host)
        .unwrap();
    assert!(!plugin.config.is_loaded());

    // Window 2's probe finishes with Ready, but must NOT persist stale servers over disk.
    host.blobs.insert(
        Id(802),
        b"<d:multistatus xmlns:d='DAV:'></d:multistatus>".to_vec(),
    );
    let cmds = plugin
        .event(
            scoped(
                2,
                done(read_op, json!({"ok":{"eof":true,"text":null,"blob":"802"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("还在读取")
    ));
    assert!(!plugin.config.is_saving());
    let (_, reload_task) = host.pop();
    assert!(
        matches!(reload_task, iris_plugin_sdk::api::v2::task::Task::StateRead { ref key } if key == "servers"),
        "expected reload StateRead instead of StateWrite, got {reload_task:?}"
    );
    assert!(
        host.tasks.is_empty(),
        "must not issue StateWrite/SecretWrite"
    );
}

#[test]
fn stale_probe_seq_completion_preserves_active_probe() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let values = BTreeMap::from([
        ("name".into(), "Active".into()),
        ("endpoint".into(), "https://active.example/dav/".into()),
        ("auth".into(), "anonymous".into()),
    ]);
    plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal::ADD_MODAL_ID.into(),
                    values,
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (active_op, _) = host.pop();
    let Some(active_probe) = &plugin.windows.get(&Id(1)).unwrap().probe else {
        panic!("expected running probe");
    };
    let active_seq = active_probe.seq;

    // Inject a stale WindowOp::Probe with an older seq and deliver its completion.
    let stale_op = Id(9999);
    plugin
        .windows
        .get_mut(&Id(1))
        .unwrap()
        .ops
        .track(stale_op, WindowOp::Probe(active_seq + 99))
        .unwrap();
    let cmds = plugin
        .event(
            scoped(
                1,
                done(stale_op, json!({"error":{"code":-3,"message":"stale"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(cmds.is_empty());
    assert!(
        matches!(
            &plugin.windows.get(&Id(1)).unwrap().probe,
            Some(p) if p.seq == active_seq
        ),
        "stale probe completion must restore active probe instead of cancelling it"
    );
    assert!(
        !host.closed.contains(&active_op),
        "active probe operation must not be cancelled by stale seq completion"
    );
}

#[test]
fn manifest_and_add_modal_declare_one_primary_action_and_conditional_fields() {
    use iris_plugin_sdk::api::{FieldCondition, Widget, v2::Manifest};

    let manifest: Manifest = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    manifest.validate().unwrap();
    assert_eq!(
        manifest.api_version.as_deref(),
        Some(iris_plugin_sdk::api::PLUGIN_API_VERSION)
    );
    assert_eq!(
        manifest
            .source_provider
            .as_ref()
            .map(|p| p.display_short_name()),
        Some("WebDAV")
    );

    let add = modal::build_modal(None);
    assert_eq!(add.id, modal::ADD_MODAL_ID);
    assert_eq!(add.title, "添加 WebDAV");
    assert!(add.subtitle.is_none());
    assert_eq!(add.submit_label.as_deref(), Some("连接"));
    assert!(add.cancel_label.is_none(), "the host localizes Cancel");
    assert!(add.secondary_actions.is_empty());
    assert!(add.status.is_none());

    let auth_options: Vec<String> = add
        .widgets
        .iter()
        .find_map(|w| match w {
            Widget::Select { id, options, .. } if id == "auth" => {
                Some(options.iter().map(|o| o.value.clone()).collect())
            }
            _ => None,
        })
        .expect("auth select");
    assert_eq!(auth_options, vec!["basic", "token", "anonymous"]);

    let find_input = |target: &str| {
        add.widgets
            .iter()
            .find_map(|w| match w {
                Widget::Input {
                    id,
                    secret,
                    visible_when,
                    ..
                } if id == target => Some((*secret, visible_when.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing input `{target}`"))
    };
    assert_eq!(
        find_input("username"),
        (false, Some(FieldCondition::equals("auth", "basic")))
    );
    assert_eq!(
        find_input("password"),
        (true, Some(FieldCondition::equals("auth", "basic")))
    );
    assert_eq!(
        find_input("token"),
        (true, Some(FieldCondition::equals("auth", "token")))
    );
    assert!(add.widgets.iter().any(|w| matches!(
        w,
        Widget::Toggle {
            id, label, checked: false, action_id: None, visible_when: None,
        } if id == "more_options" && label == "更多选项"
    )));
    assert_eq!(
        find_input("base_path"),
        (false, Some(FieldCondition::equals("more_options", "true")))
    );
    assert_eq!(find_input("name"), (false, None));
    assert_eq!(find_input("endpoint"), (false, None));

    // Legacy auth values and `secret` field are strictly rejected.
    for (auth, key) in [("bearer", "secret"), ("none", "secret")] {
        let legacy = BTreeMap::from([
            ("name".into(), "Legacy".into()),
            ("endpoint".into(), "https://legacy.example/dav/".into()),
            ("auth".into(), auth.into()),
            (key.into(), "tok".into()),
        ]);
        assert!(modal::validate_modal_submit(&[], modal::ADD_MODAL_ID, None, &legacy).is_err());
    }
}

#[test]
fn structured_source_errors_emit_kinds_and_exact_focus_fields() {
    let mut plugin = WebDav::default();
    let mut host = MockHost::with_random_fill(42);
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (id, _) = host.pop();
    let servers = json!([
        {
            "id": "basic-nas",
            "name": "Basic NAS",
            "endpoint": "https://basic.example/dav/",
            "auth": {"kind": "basic", "username": "alice"},
            "credential_key": "cred.11111111111111111111111111111111"
        },
        {
            "id": "token-nas",
            "name": "Token NAS",
            "endpoint": "https://token.example/dav/",
            "auth": {"kind": "bearer"},
            "credential_key": "cred.22222222222222222222222222222222"
        },
        {
            "id": "anon-nas",
            "name": "Anon NAS",
            "endpoint": "https://anon.example/dav/",
            "auth": {"kind": "none"}
        }
    ])
    .to_string();
    plugin
        .event(
            done(id, json!({"ok":{"store_value":servers,"revision":"1"}})),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            scoped(1, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();

    let run_http = |plugin: &mut WebDav,
                    host: &mut Mock,
                    req: u64,
                    source_id: &str,
                    origin: &str,
                    url: &str,
                    has_secret: bool,
                    status: u16,
                    headers: serde_json::Value| {
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::SourceBrowse {
                        request_id: Id(req),
                        source_id: source_id.into(),
                        folder_id: None,
                        page: None,
                        query: None,
                        filters: BTreeMap::new(),
                    },
                ),
                host,
            )
            .unwrap();
        let (origin_op, _) = host.pop();
        plugin
            .event(
                scoped(
                    1,
                    done(
                        origin_op,
                        json!({"ok":{"origin":origin,"origin_grant":"991","insecure_auth":false}}),
                    ),
                ),
                host,
            )
            .unwrap();
        if has_secret {
            let (sec_op, task) = host.pop();
            assert!(matches!(task, Task::SecretRead { .. }));
            plugin
                .event(
                    scoped(
                        1,
                        done(sec_op, json!({"ok":{"store_value":"pw","revision":null}})),
                    ),
                    host,
                )
                .unwrap();
        }
        let (http_op, task) = host.pop();
        assert!(matches!(task, Task::HttpStart { .. }));
        let commands = plugin
            .event(
                scoped(
                    1,
                    done(
                        http_op,
                        json!({"ok":{"state":"response","stream_handle":(900 + req).to_string(),"status":status,"url":url,"headers":headers,"written":null}}),
                    ),
                ),
                host,
            )
            .unwrap();
        assert!(
            host.closed.contains(&Id(900 + req)),
            "HTTP response handle must close on status {status}"
        );
        commands
    };

    // Basic auth 401 -> SourceErrorKind::Auth + focus_field = Some("password").
    let cmds = run_http(
        &mut plugin,
        &mut host,
        10,
        "basic-nas",
        "https://basic.example",
        "https://basic.example/dav/",
        true,
        401,
        json!([["WWW-Authenticate", "Basic realm=\"dav\""]]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(10),
            kind: SourceErrorKind::Auth,
            focus_field: Some(field),
            ..
        }] if field == "password"
    ));

    // Bearer token auth 401 -> SourceErrorKind::Auth + focus_field = Some("token").
    let cmds = run_http(
        &mut plugin,
        &mut host,
        11,
        "token-nas",
        "https://token.example",
        "https://token.example/dav/",
        true,
        401,
        json!([]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(11),
            kind: SourceErrorKind::Auth,
            focus_field: Some(field),
            ..
        }] if field == "token"
    ));

    // Anonymous 401 skips SecretRead and emits Auth with focus_field = None.
    let cmds = run_http(
        &mut plugin,
        &mut host,
        12,
        "anon-nas",
        "https://anon.example",
        "https://anon.example/dav/",
        false,
        401,
        json!([]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(12),
            kind: SourceErrorKind::Auth,
            focus_field: None,
            ..
        }]
    ));

    // Digest-only 401 -> Config + focus_field = None.
    let cmds = run_http(
        &mut plugin,
        &mut host,
        13,
        "basic-nas",
        "https://basic.example",
        "https://basic.example/dav/",
        true,
        401,
        json!([["WWW-Authenticate", "Digest realm=\"dav\""]]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(13),
            kind: SourceErrorKind::Config,
            focus_field: None,
            ..
        }]
    ));

    // HTTP 302 redirect -> Config + focus_field = Some("endpoint").
    let cmds = run_http(
        &mut plugin,
        &mut host,
        14,
        "anon-nas",
        "https://anon.example",
        "https://anon.example/dav/",
        false,
        302,
        json!([]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(14),
            kind: SourceErrorKind::Config,
            focus_field: Some(field),
            ..
        }] if field == "endpoint"
    ));

    // At the root the starting folder is hidden, so a 404 should focus the address.
    let cmds = run_http(
        &mut plugin,
        &mut host,
        15,
        "anon-nas",
        "https://anon.example",
        "https://anon.example/dav/",
        false,
        404,
        json!([]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(15),
            kind: SourceErrorKind::NotFound,
            focus_field: Some(field),
            message,
        }] if field == "endpoint" && message.contains("更多选项")
    ));

    plugin.servers[2].base_path = "/Movies".into();
    let cmds = run_http(
        &mut plugin,
        &mut host,
        20,
        "anon-nas",
        "https://anon.example",
        "https://anon.example/dav/Movies/",
        false,
        404,
        json!([]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(20),
            kind: SourceErrorKind::NotFound,
            focus_field: Some(field),
            ..
        }] if field == "base_path"
    ));

    // HTTP 503 -> Network + focus_field = None.
    let cmds = run_http(
        &mut plugin,
        &mut host,
        16,
        "anon-nas",
        "https://anon.example",
        "https://anon.example/dav/",
        false,
        503,
        json!([]),
    );
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(16),
            kind: SourceErrorKind::Network,
            focus_field: None,
            ..
        }]
    ));

    // Missing source -> NotFound + focus_field = None.
    let cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(17),
                    source_id: "removed-nas".into(),
                    folder_id: None,
                    page: None,
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(17),
            kind: SourceErrorKind::NotFound,
            focus_field: None,
            ..
        }]
    ));

    // Stale browse cursor (evicted cache / mismatched cursor serial) -> NotFound + focus_field = None.
    let cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::SourceBrowse {
                    request_id: Id(18),
                    source_id: "anon-nas".into(),
                    folder_id: None,
                    page: Some("999:128".into()),
                    query: None,
                    filters: BTreeMap::new(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(18),
            kind: SourceErrorKind::NotFound,
            focus_field: None,
            ..
        }]
    ));

    // Direct `browse::failure` mapping for `ErrorCode::StaleHandle`.
    let cmds = browse::failure(Id(19), ErrorCode::StaleHandle, None);
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(19),
            kind: SourceErrorKind::NotFound,
            focus_field: None,
            ..
        }]
    ));
}

#[test]
fn decode_servers_requires_cred_hex_keys_and_rejects_legacy_secret_keys() {
    let missing_key = r#"[{"id":"nas","name":"NAS","endpoint":"https://nas.example/dav/","auth":{"kind":"basic","username":"u"}}]"#;
    assert_eq!(
        config::decode_servers(Some(missing_key)),
        Err(ErrorCode::InvalidArgument)
    );

    let legacy_key = r#"[{"id":"nas","name":"NAS","endpoint":"https://nas.example/dav/","auth":{"kind":"basic","username":"u"},"credential_key":"secret.nas"}]"#;
    assert_eq!(
        config::decode_servers(Some(legacy_key)),
        Err(ErrorCode::InvalidArgument)
    );

    let anon_with_key = r#"[{"id":"nas","name":"NAS","endpoint":"https://nas.example/dav/","auth":{"kind":"none"},"credential_key":"cred.01020304"}]"#;
    assert_eq!(
        config::decode_servers(Some(anon_with_key)),
        Err(ErrorCode::InvalidArgument)
    );

    let valid = r#"[{"id":"nas","name":"NAS","endpoint":"https://nas.example/dav/","auth":{"kind":"basic","username":"u"},"credential_key":"cred.0102030405060708090a0b0c0d0e0f10"}]"#;
    let decoded = config::decode_servers(Some(valid)).unwrap();
    assert_eq!(
        config::secret_key(&decoded[0]),
        Some("cred.0102030405060708090a0b0c0d0e0f10")
    );
}

fn published_summaries(commands: &[HostCommand]) -> Vec<(String, String, Option<String>)> {
    let summaries: Vec<_> = commands
        .iter()
        .filter_map(|c| match c {
            HostCommand::PublishSourceSummaries {
                source_id,
                folder_id,
                entries,
            } => {
                assert_eq!(source_id, modal::SUMMARY_SOURCE_ID);
                assert_eq!(folder_id, &None);
                assert!(
                    iris_plugin_sdk::api::v2::SourceEntrySummary::validate_all(entries).is_ok()
                );
                let wire = serde_json::to_string(c).unwrap();
                for leak in [
                    "http",
                    "nas.example",
                    "5006",
                    "/dav",
                    "alice",
                    "cred.",
                    "secret",
                    "password",
                ] {
                    assert!(!wire.contains(leak), "summary leaked `{leak}`: {wire}");
                }
                Some(entries.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        summaries.len(),
        1,
        "exactly one summary command: {commands:?}"
    );
    let set_sources = commands
        .iter()
        .position(|c| matches!(c, HostCommand::SetSources { .. }))
        .expect("SetSources accompanies summaries");
    let publish = commands
        .iter()
        .position(|c| matches!(c, HostCommand::PublishSourceSummaries { .. }))
        .unwrap();
    assert!(set_sources < publish);
    summaries[0]
        .iter()
        .map(|e| (e.entry_id.clone(), e.display_name.clone(), e.icon.clone()))
        .collect()
}

#[test]
fn source_summaries_publish_only_opaque_connection_identity_on_load_save_and_remove() {
    let mut plugin = WebDav::default();
    let mut host = MockHost::with_random_fill(42);
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (id, _) = host.pop();
    let servers = json!([{
        "id": "nas",
        "name": "家庭 NAS",
        "endpoint": "https://nas.example:5006/dav/",
        "base_path": "/secret-movies",
        "auth": {"kind": "basic", "username": "alice"},
        "credential_key": FIXTURE_CRED_KEY
    }])
    .to_string();
    let loaded = plugin
        .event(
            done(id, json!({"ok":{"store_value":servers,"revision":"1"}})),
            &mut host,
        )
        .unwrap();
    assert_eq!(
        published_summaries(&loaded),
        vec![("nas".into(), "家庭 NAS".into(), Some("globe".into()))]
    );
    for window in [1, 2] {
        plugin
            .event(
                scoped(window, HostEvent::WindowOpened { snapshot: None }),
                &mut host,
            )
            .unwrap();
    }

    // Save: adding an anonymous connection re-publishes both connections.
    plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal::ADD_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("name".into(), "Office".into()),
                        ("endpoint".into(), "https://office.example/dav/".into()),
                        ("auth".into(), "anonymous".into()),
                    ]),
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let probe = complete_probe(
        &mut plugin,
        &mut host,
        1,
        "https://office.example",
        "https://office.example/dav/",
        false,
    );
    assert!(probe.is_empty());
    let (write, _) = host.pop();
    let saved = plugin
        .event(
            scoped(1, done(write, json!({"ok":{"stored":true,"revision":"2"}}))),
            &mut host,
        )
        .unwrap();
    assert_eq!(
        published_summaries(&saved),
        vec![
            ("nas".into(), "家庭 NAS".into(), Some("globe".into())),
            ("office".into(), "Office".into(), Some("globe".into())),
        ]
    );

    // Remove: the summary list shrinks without leaking the removed connection's endpoint.
    plugin
        .event(
            scoped(
                2,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: iris_plugin_sdk::api::SourceManageAction::Remove,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (remove, _) = host.pop();
    let removed = plugin
        .event(
            scoped(
                2,
                done(remove, json!({"ok":{"stored":true,"revision":"3"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(
        published_summaries(&removed),
        vec![("office".into(), "Office".into(), Some("globe".into()))]
    );
}

#[test]
fn startup_race_queues_and_replays_add_server_without_toast_for_both_completion_orders() {
    let saved_servers = json!([{
        "id": "6pan",
        "name": "6盘",
        "endpoint": "https://dav.example/6pan/",
        "auth": {"kind": "none"},
    }])
    .to_string();

    // Order A: Window-scoped load completes before global Init's state_read.
    {
        let mut plugin = WebDav::default();
        let mut host = MockHost::with_random_fill(7);
        plugin.event(init_event(Role::Control), &mut host).unwrap();
        let (init_op, init_task) = host.pop();
        assert!(matches!(init_task, Task::StateRead { key } if key == "servers"));

        let early = plugin
            .event(
                scoped(
                    1,
                    HostEvent::Command {
                        id: "add_server".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            early.is_empty(),
            "add_server during startup state_read must queue silently, got {early:?}"
        );
        // Duplicate add_server while still loading coalesces into a single queued command.
        let dup = plugin
            .event(
                scoped(
                    1,
                    HostEvent::Command {
                        id: "add_server".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(dup.is_empty());
        let (win_op, win_task) = host.pop();
        assert!(matches!(win_task, Task::StateRead { key } if key == "servers"));
        assert!(
            host.tasks.is_empty(),
            "duplicate add_server must not submit a second StateRead"
        );

        let replayed = plugin
            .event(
                scoped(
                    1,
                    done(
                        win_op,
                        json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
                    ),
                ),
                &mut host,
            )
            .unwrap();
        assert!(matches!(
            &replayed[0],
            HostCommand::SetSources { sources } if sources.len() == 1 && sources[0].id == "6pan"
        ));
        assert!(matches!(
            &replayed[1],
            HostCommand::PublishSourceSummaries { entries, .. }
                if entries.len() == 1 && entries[0].entry_id == "6pan"
        ));
        let modals: Vec<_> = replayed
            .iter()
            .filter(|c| matches!(c, HostCommand::OpenModal { modal } if modal.id == modal::ADD_MODAL_ID))
            .collect();
        assert_eq!(
            modals.len(),
            1,
            "expected exactly one add modal: {replayed:?}"
        );

        // Late global Init completion is safely ignored once already loaded.
        let late_init = plugin
            .event(
                done(
                    init_op,
                    json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
                ),
                &mut host,
            )
            .unwrap();
        assert!(late_init.is_empty());
    }

    // Order B: Global Init's state_read finishes first (emits ONLY global commands), then
    // window-scoped completion replays the queued add_server inside Window 1's context.
    {
        let mut plugin = WebDav::default();
        let mut host = MockHost::with_random_fill(7);
        plugin.event(init_event(Role::Control), &mut host).unwrap();
        let (init_op, _) = host.pop();

        let early = plugin
            .event(
                scoped(
                    1,
                    HostEvent::Command {
                        id: "add_server".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(early.is_empty());
        let (win_op, _) = host.pop();

        let global_cmds = plugin
            .event(
                done(
                    init_op,
                    json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            global_cmds.iter().all(|c| matches!(
                c,
                HostCommand::SetSources { .. } | HostCommand::PublishSourceSummaries { .. }
            )),
            "global Init completion must emit only global-safe commands: {global_cmds:?}"
        );

        let win_cmds = plugin
            .event(
                scoped(
                    1,
                    done(win_op, json!({"ok":{"store_value":"[]","revision":"0"}})),
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            matches!(&win_cmds[..], [HostCommand::OpenModal { modal }] if modal.id == modal::ADD_MODAL_ID),
            "window completion must replay queued add_server without overwriting loaded servers: {win_cmds:?}"
        );
        assert_eq!(plugin.servers.len(), 1);
        assert_eq!(plugin.servers[0].id, "6pan");
    }
}

#[test]
fn startup_race_queues_and_replays_manage_browse_resolve_and_respects_cancellation() {
    let saved_servers = json!([{
        "id": "nas",
        "name": "NAS",
        "endpoint": "https://nas.example/dav/",
        "auth": {"kind": "basic", "username": "test"},
        "credential_key": FIXTURE_CRED_KEY,
    }])
    .to_string();

    let mut plugin = WebDav::default();
    let mut host = MockHost::with_random_fill(11);
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (_init_op, _) = host.pop();

    // Window 1 queues Configure, a cancelled Browse, a surviving Browse, and a Resolve.
    assert!(
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::SourceManage {
                        source_id: "nas".into(),
                        action: iris_plugin_sdk::api::SourceManageAction::Configure,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        plugin
            .event(scoped(1, browse(500)), &mut host)
            .unwrap()
            .is_empty()
    );
    assert!(
        plugin
            .event(scoped(1, browse(501)), &mut host)
            .unwrap()
            .is_empty()
    );
    assert!(
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::SourceResolve {
                        request_id: Id(502),
                        source_id: "nas".into(),
                        folder_id: None,
                        entry_id: "/ep1.mp4".into(),
                        variant: None,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    // Cancel browse 500 before config finishes loading -> must never start.
    assert!(
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::RequestCancelled {
                        request_id: Id(500),
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    let (win1_op, _) = host.pop();
    assert!(host.tasks.is_empty());

    // Window 2 independently queues Remove.
    assert!(
        plugin
            .event(
                scoped(
                    2,
                    HostEvent::SourceManage {
                        source_id: "nas".into(),
                        action: iris_plugin_sdk::api::SourceManageAction::Remove,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    let (win2_op, _) = host.pop();

    // Completing Window 1's load opens Edit modal and starts browse 501 + resolve 502 (not 500).
    let win1_cmds = plugin
        .event(
            scoped(
                1,
                done(
                    win1_op,
                    json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        win1_cmds.iter().any(
            |c| matches!(c, HostCommand::OpenModal { modal } if modal.id == modal::EDIT_MODAL_ID)
        ),
        "queued Configure must open edit modal: {win1_cmds:?}"
    );
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));
    assert!(!plugin.windows[&Id(1)].jobs.contains_key(&Id(500)));
    assert!(plugin.windows[&Id(1)].jobs.contains_key(&Id(501)));
    assert!(plugin.windows[&Id(1)].jobs.contains_key(&Id(502)));
    let (_, t1) = host.pop();
    let (_, t2) = host.pop();
    assert!(matches!(t1, Task::OriginLookup { .. }));
    assert!(matches!(t2, Task::OriginLookup { .. }));

    // Completing Window 2's load replays its queued Remove -> submits StateWrite("[]").
    let win2_cmds = plugin
        .event(
            scoped(
                2,
                done(
                    win2_op,
                    json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(win2_cmds.is_empty());
    let (_, rm_task) = host.pop();
    assert!(matches!(
        rm_task,
        Task::StateWrite {
            key,
            value: Some(ref raw),
        } if key == "servers" && raw == "[]"
    ));
}

#[test]
fn startup_load_failure_fails_queued_events_cleanly_without_wedging_and_allows_retry() {
    let mut plugin = WebDav::default();
    let mut host = MockHost::with_random_fill(13);
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();

    assert!(
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::Command {
                        id: "add_server".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        plugin
            .event(scoped(1, browse(600)), &mut host)
            .unwrap()
            .is_empty()
    );
    let (win_op, _) = host.pop();

    // Global Init fails first, then window-scoped load also fails with IoError.
    assert!(matches!(
        plugin.event(
            done(
                init_op,
                json!({"error":{"code": ErrorCode::IoError as i32, "message": "disk"}}),
            ),
            &mut host,
        ),
        Err(ErrorCode::IoError)
    ));
    let failed = plugin
        .event(
            scoped(
                1,
                done(
                    win_op,
                    json!({"error":{"code": ErrorCode::IoError as i32, "message": "disk"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        failed.iter().any(|c| matches!(
            c,
            HostCommand::SourceError {
                request_id: Id(600),
                ..
            }
        )),
        "queued browse must receive SourceError instead of wedging: {failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|c| matches!(c, HostCommand::ShowToast { message } if message.contains("读取 WebDAV 设置失败"))),
        "queued UI command must surface load failure toast: {failed:?}"
    );
    assert!(!plugin.config.is_loaded());

    // Subsequent retry succeeds cleanly.
    assert!(
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::Command {
                        id: "add_server".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    let (retry_op, _) = host.pop();
    let recovered = plugin
        .event(
            scoped(
                1,
                done(retry_op, json!({"ok":{"store_value":"[]","revision":"1"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(recovered.iter().any(|c| matches!(
        c,
        HostCommand::OpenModal { modal } if modal.id == modal::ADD_MODAL_ID
    )));
}

#[test]
fn startup_queue_enforces_bounds_modal_cancel_fifo_drain_and_context_reset() {
    let saved_servers = json!([{
        "id": "nas",
        "name": "NAS",
        "endpoint": "https://nas.example/dav/",
        "auth": {"kind": "none"},
    }])
    .to_string();

    let mut plugin = WebDav::default();
    let mut host = MockHost::with_random_fill(19);
    plugin.event(init_event(Role::Control), &mut host).unwrap();
    let (init_op, _) = host.pop();

    // Queue up to MAX_PENDING_WINDOW_EVENTS unique browse requests on Window 1.
    for req in 700..(700 + MAX_PENDING_WINDOW_EVENTS as u64) {
        assert!(
            plugin
                .event(scoped(1, browse(req)), &mut host)
                .unwrap()
                .is_empty()
        );
    }
    let (win1_load_op, _) = host.pop();
    // Duplicate request_id and overflow beyond MAX_PENDING_WINDOW_EVENTS fail fast with Backpressure.
    let dup = plugin.event(scoped(1, browse(700)), &mut host).unwrap();
    assert!(matches!(
        dup.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(700),
            ..
        }]
    ));
    let overflow = plugin.event(scoped(1, browse(799)), &mut host).unwrap();
    assert!(matches!(
        overflow.as_slice(),
        [HostCommand::SourceError {
            request_id: Id(799),
            ..
        }]
    ));

    // Context generation advance on Window 1 discards all queued pending events cleanly.
    let next_ctx = Generation {
        media: Id(0),
        seek: Id(0),
        context: Id(1),
    };
    assert!(
        plugin
            .event(
                scoped_event(
                    1,
                    next_ctx,
                    HostEvent::StateChanged {
                        generation: next_ctx,
                        snapshot: Default::default(),
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    assert!(plugin.windows[&Id(1)].pending_events.is_empty());

    // Queue a ModalSubmit + Command on Window 2, then cancel the modal before load finishes.
    assert!(
        plugin
            .event(
                scoped(
                    2,
                    HostEvent::ModalSubmit {
                        id: modal::ADD_MODAL_ID.into(),
                        values: BTreeMap::new(),
                        action: None,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        plugin
            .event(
                scoped(
                    2,
                    HostEvent::Command {
                        id: "add_server".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        plugin
            .event(
                scoped(
                    2,
                    HostEvent::ModalCancel {
                        id: modal::ADD_MODAL_ID.into(),
                    },
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
    let (win2_load_op, _) = host.pop();

    // Global Init finishes first; then a new event arrives on Window 2 BEFORE win2_load_op returns.
    // Window 2 must drain its surviving queued `add_server` in FIFO order and close win2_load_op.
    let _ = plugin
        .event(
            done(
                init_op,
                json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
            ),
            &mut host,
        )
        .unwrap();
    let drained = plugin
        .event(
            scoped(
                2,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: iris_plugin_sdk::api::SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(host.closed.contains(&win2_load_op));
    assert_eq!(drained.len(), 2);
    assert!(
        matches!(&drained[0], HostCommand::OpenModal { modal } if modal.id == modal::ADD_MODAL_ID)
    );
    assert!(
        matches!(&drained[1], HostCommand::OpenModal { modal } if modal.id == modal::EDIT_MODAL_ID)
    );

    // Stale Window 1 load completion after context advance is a safe no-op.
    assert!(
        plugin
            .event(
                scoped_event(
                    1,
                    next_ctx,
                    done(
                        win1_load_op,
                        json!({"ok":{"store_value":saved_servers,"revision":"1"}}),
                    ),
                ),
                &mut host,
            )
            .unwrap()
            .is_empty()
    );
}

#[test]
fn large_cjk_directory_fits_cache_budget_and_clamps_long_subtitle_attachment_labels() {
    use std::rc::Rc;

    let conn = protocol::WebDavConnection {
        id: "cd2".into(),
        name: "CD2 115".into(),
        endpoint: "https://nas.example/dav/".into(),
        base_path: String::new(),
        auth: protocol::WebDavAuth::None,
        credential_key: None,
    };
    let long_stem = "超长中文影视资源合集文件名测试".repeat(9); // 126 chars = 378 UTF-8 bytes
    let long_video = format!("{long_stem}.mp4");
    let long_sub = format!("{long_stem}.chs.srt");
    let mut entries = Vec::with_capacity(5_001);
    entries.push(protocol::WebDavEntry {
        path: format!("/115/{long_video}"),
        name: long_video.clone(),
        kind: media::Kind::Video,
        size: 1024,
        modified_secs: 0,
    });
    for i in 0..5_000 {
        let name = format!("第{i:04}集_高清压制测试片源名称_{i:04}.mkv");
        entries.push(protocol::WebDavEntry {
            path: format!("/115/合集目录/{name}"),
            name,
            kind: media::Kind::Video,
            size: 2048,
            modified_secs: 0,
        });
    }
    let listing = Rc::new(protocol::WebDavListResult {
        path: "/115".into(),
        parent_path: Some("/".into()),
        subfolders: Vec::new(),
        entries,
        subtitles: vec![protocol::WebDavSubtitle {
            path: format!("/115/{long_sub}"),
            name: long_sub,
        }],
    });
    let cache = browse::Cache::new(conn, listing, Id(1), None, Some("/115".into())).unwrap();
    let page_cmds = cache.first_page(Id(1), Some("/115")).unwrap();
    assert!(matches!(
        page_cmds.as_slice(),
        [HostCommand::ProvideSourcePage { .. }]
    ));

    let resolve_cmds = cache
        .resolve(Id(2), &format!("/115/{long_video}"), &[], Some(Id(9)))
        .unwrap();
    let [HostCommand::ResolveStream { media, .. }] = resolve_cmds.as_slice() else {
        panic!("expected ResolveStream, got {resolve_cmds:?}");
    };
    assert_eq!(media.stream.subtitles.len(), 1);
    let label = &media.stream.subtitles[0].label;
    assert!(
        !label.is_empty() && label.len() <= 256,
        "subtitle attachment label must be clamped to <= 256 bytes, got {}B",
        label.len()
    );
}
