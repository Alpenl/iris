use super::*;
use iris_plugin_sdk::api::{SourceManageAction, is_valid_id};

#[test]
fn propfind_closes_response_handle_on_url_and_read_errors() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");

    plugin.event(scoped(1, browse(210)), &mut host).unwrap();
    let http = authorize(&mut plugin, &mut host, 1, "https://nas.example");
    let commands = plugin
        .event(
            scoped(
                1,
                done(
                    http,
                    json!({
                        "ok": {
                            "state": "response",
                            "stream_handle": "2101",
                            "status": 207,
                            "url": "https://evil.example/dav/",
                            "headers": [],
                            "written": null
                        }
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        commands.as_slice(),
        [HostCommand::SourceError { .. }]
    ));
    assert!(host.closed.contains(&Id(2101)));

    plugin.event(scoped(1, browse(211)), &mut host).unwrap();
    let http = authorize(&mut plugin, &mut host, 1, "https://nas.example");
    let (read_op, task) = {
        let commands = plugin
            .event(
                scoped(
                    1,
                    done(
                        http,
                        json!({
                            "ok": {
                                "state": "response",
                                "stream_handle": "2102",
                                "status": 207,
                                "url": "https://nas.example/dav/",
                                "headers": [],
                                "written": null
                            }
                        }),
                    ),
                ),
                &mut host,
            )
            .unwrap();
        let (read_op, task) = host.pop();
        assert!(commands.is_empty());
        (read_op, task)
    };
    assert!(matches!(
        task,
        Task::HttpRead {
            handle: Id(2102),
            ..
        }
    ));
    let commands = plugin
        .event(
            scoped(
                1,
                done(
                    read_op,
                    json!({
                        "error": {
                            "code": iris_plugin_sdk::api::v2::ErrorCode::IoError as i32,
                            "message": "read failed"
                        }
                    }),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        commands.as_slice(),
        [HostCommand::SourceError { .. }]
    ));
    assert!(host.closed.contains(&Id(2102)));
}

#[test]
fn browse_pages_echo_implicit_explicit_and_normalized_folder_identities() {
    for folder in [None, Some("/"), Some("/folder/")] {
        let (mut plugin, mut host) = fixture("https://nas.example/dav/");
        let path = protocol::normalize_dav_path(folder.unwrap_or("/"));
        let prefix = if path == "/" {
            String::new()
        } else {
            path.clone()
        };
        plugin
            .event(
                scoped(
                    1,
                    HostEvent::SourceBrowse {
                        request_id: Id(100),
                        source_id: "nas".into(),
                        folder_id: folder.map(str::to_owned),
                        page: None,
                        query: None,
                        filters: BTreeMap::new(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        let operation = authorize(&mut plugin, &mut host, 1, "https://nas.example");
        let url = format!("https://nas.example/dav{prefix}/");
        plugin.event(scoped(1, done(operation, json!({"ok":{
            "state":"response", "stream_handle":"990", "status":207, "url":url, "headers":[], "written":null
        }}))), &mut host).unwrap();
        let (operation, _) = host.pop();
        let mut xml = String::from("<d:multistatus xmlns:d='DAV:'>");
        for i in 0..130 {
            xml.push_str(&format!(
                "<d:response><d:href>/dav{prefix}/ep{i}.mp4</d:href><d:prop/></d:response>"
            ));
        }
        xml.push_str("</d:multistatus>");
        host.blobs.insert(Id(989), xml.into_bytes());
        let commands = plugin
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
        let [HostCommand::ProvideSourcePage { page, .. }] = commands.as_slice() else {
            panic!("expected first page")
        };
        assert_eq!(page.folder_id.as_deref(), folder);
        assert_eq!(page.entries.len(), 128);
        let commands = plugin
            .event(
                scoped(
                    1,
                    HostEvent::SourceBrowse {
                        request_id: Id(101),
                        source_id: "nas".into(),
                        folder_id: page.folder_id.clone(),
                        page: page.next_page.clone(),
                        query: None,
                        filters: BTreeMap::new(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        let [HostCommand::ProvideSourcePage { page, .. }] = commands.as_slice() else {
            panic!("expected continuation")
        };
        assert_eq!(page.folder_id.as_deref(), folder);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.next_page, None);
        assert!(
            host.tasks.is_empty(),
            "continuation must use the cached listing"
        );
    }
}

#[test]
fn configure_uses_a_valid_modal_id_and_submits_to_the_same_connection() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let commands = plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();
    let [HostCommand::OpenModal { modal }] = commands.as_slice() else {
        panic!("expected edit modal")
    };
    assert_eq!(modal.id, modal::EDIT_MODAL_ID);
    assert!(is_valid_id(&modal.id));
    let values = BTreeMap::from([
        ("name".into(), "Renamed NAS".into()),
        ("endpoint".into(), "https://nas.example/dav/".into()),
        ("auth".into(), "basic".into()),
        ("username".into(), "test".into()),
    ]);
    let validated = modal::validate_modal_submit(
        &plugin.servers,
        &modal.id,
        plugin.windows[&Id(1)].editing.as_deref(),
        &values,
    )
    .unwrap();
    assert_eq!(validated.conn.id, "nas");
    assert_eq!(validated.conn.name, "Renamed NAS");
    assert_eq!(
        validated.secret, None,
        "an unchanged credential must be retained"
    );
}

#[test]
fn max_length_64_byte_connection_id_opens_valid_modal_and_preserves_credential_key() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let id_64 = "a".repeat(64);
    assert!(is_valid_id(&id_64));
    plugin.servers[0].id = id_64.clone();

    let cred_key = config::secret_key(&plugin.servers[0]).expect("valid cred.<hex> key");
    assert!(is_valid_id(cred_key));
    let expected_key = cred_key.to_owned();

    let commands = plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: id_64.clone(),
                    action: SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();
    let [HostCommand::OpenModal { modal }] = commands.as_slice() else {
        panic!("expected configure modal")
    };
    assert_eq!(modal.id, modal::EDIT_MODAL_ID);
    assert!(is_valid_id(&modal.id));

    let submit_cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal.id.clone(),
                    values: BTreeMap::from([
                        ("name".into(), "64-Byte NAS".into()),
                        ("endpoint".into(), "https://nas.example/dav/".into()),
                        ("auth".into(), "basic".into()),
                        ("username".into(), "test".into()),
                        ("password".into(), String::new()),
                    ]),
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(submit_cmds.is_empty());
    let probe_cmds = complete_probe(
        &mut plugin,
        &mut host,
        1,
        "https://nas.example",
        "https://nas.example/dav/",
        true,
    );
    assert!(
        probe_cmds.is_empty(),
        "valid 64-byte ID edit should submit StateWrite after probe, got {probe_cmds:?}"
    );
    let (write_op, task) = host.pop();
    let Task::StateWrite {
        value: Some(raw), ..
    } = task
    else {
        panic!("expected StateWrite for unchanged secret")
    };
    let decoded =
        config::decode_servers(Some(&raw)).expect("saved servers must pass decode_servers");
    assert_eq!(decoded[0].id, id_64);
    assert_eq!(
        decoded[0].credential_key.as_deref(),
        Some(expected_key.as_str())
    );
    let finish = plugin
        .event(
            scoped(
                1,
                done(write_op, json!({"ok":{"stored":true,"revision":"2"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(finish.iter().any(|c| matches!(
        c,
        HostCommand::CloseModal { id: Some(closed) } if closed == modal::EDIT_MODAL_ID
    )));
    assert_eq!(plugin.windows[&Id(1)].editing, None);
}

#[test]
fn long_names_and_duplicate_name_suffixes_allow_credentialed_connections() {
    for (auth, secret_field) in [("basic", "password"), ("token", "token")] {
        let (mut plugin, mut host) = fixture("https://nas.example/dav/");
        let name = "abcdefghijklmnopqrstuvwxyz123456";
        // Force allocation of a suffix in addition to the longest generated slug.
        plugin.servers[0].id = name.into();
        let commands = plugin
            .event(
                scoped(
                    1,
                    HostEvent::ModalSubmit {
                        id: modal::ADD_MODAL_ID.into(),
                        values: BTreeMap::from([
                            ("name".into(), name.into()),
                            ("endpoint".into(), "https://nas.example/dav/".into()),
                            ("auth".into(), auth.into()),
                            ("username".into(), "test".into()),
                            (secret_field.into(), "new-secret".into()),
                        ]),
                        action: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(commands.is_empty());
        let probe_cmds = complete_probe(
            &mut plugin,
            &mut host,
            1,
            "https://nas.example",
            "https://nas.example/dav/",
            false,
        );
        assert!(probe_cmds.is_empty());
        let (write_secret, task) = host.pop();
        let Task::SecretWrite {
            key,
            value: Some(secret),
            ..
        } = task
        else {
            panic!("expected secret write")
        };
        assert!(is_valid_id(&key));
        assert!(key.starts_with("cred."));
        assert_eq!(secret, "new-secret");
        plugin
            .event(
                scoped(
                    1,
                    done(write_secret, json!({"ok":{"stored":true,"revision":null}})),
                ),
                &mut host,
            )
            .unwrap();
        let (write_state, task) = host.pop();
        let Task::StateWrite {
            value: Some(raw), ..
        } = task
        else {
            panic!("expected config commit")
        };
        let saved = config::decode_servers(Some(&raw)).unwrap();
        assert_eq!(saved[1].id, format!("{name}-2"));
        assert_eq!(saved[1].credential_key.as_deref(), Some(key.as_str()));
        assert!(!raw.contains("new-secret"));
        assert!(is_valid_id(&modal::build_modal(Some(&saved[1]), true).id));
        plugin
            .event(
                scoped(
                    1,
                    done(write_state, json!({"ok":{"stored":true,"revision":"2"}})),
                ),
                &mut host,
            )
            .unwrap();
        assert_eq!(config::secret_key(&plugin.servers[1]), Some(key.as_str()));
    }
}

#[test]
fn connection_omits_legacy_allow_insecure_auth_and_rejects_userinfo_endpoints() {
    let legacy = r#"[{"id":"nas","name":"NAS","endpoint":"https://nas.example/dav/","allow_insecure_auth":true}]"#;
    let decoded = config::decode_servers(Some(legacy)).unwrap();
    let encoded = serde_json::to_string(&decoded).unwrap();
    assert!(!encoded.contains("allow_insecure_auth"));

    let mut with_user = decoded[0].clone();
    with_user.endpoint = "https://user:pass@nas.example/dav/".into();
    assert!(with_user.root_segments().is_err());

    let mut long_conn = decoded[0].clone();
    long_conn.base_path = format!("/{}", "a".repeat(300));
    let descriptors = modal::source_descriptors(&[long_conn]);
    assert!(iris_plugin_sdk::api::v2::source::SourceDescriptor::validate_all(&descriptors).is_ok());
}

#[test]
fn removing_connection_clears_editing_target_across_all_open_windows() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");

    // Window 1 opens Configure modal for `nas`.
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));

    // Window 2 removes `nas`; editing target stays intact until StateWrite commits.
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
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));
    let (rm_state_op, _) = host.pop();
    plugin
        .event(
            scoped(
                2,
                done(rm_state_op, json!({"ok":{"stored":true,"revision":"2"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.windows[&Id(1)].editing, None);
    let _ = host.pop(); // old secret cleanup

    // Window 2 adds a fresh connection whose slug is also `nas`.
    plugin
        .event(
            scoped(
                2,
                HostEvent::ModalSubmit {
                    id: modal::ADD_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("name".into(), "NAS".into()),
                        ("endpoint".into(), "https://fresh.example/dav/".into()),
                        ("auth".into(), "anonymous".into()),
                    ]),
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let probe_cmds = complete_probe(
        &mut plugin,
        &mut host,
        2,
        "https://fresh.example",
        "https://fresh.example/dav/",
        false,
    );
    assert!(probe_cmds.is_empty());
    let (add_state_op, _) = host.pop();
    plugin
        .event(
            scoped(
                2,
                done(add_state_op, json!({"ok":{"stored":true,"revision":"3"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.servers.len(), 1);
    assert_eq!(plugin.servers[0].id, "nas");
    assert_eq!(plugin.servers[0].endpoint, "https://fresh.example/dav/");

    // Window 1 submitting its stale edit modal must NOT overwrite Window 2's new `nas`.
    let stale_cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal::EDIT_MODAL_ID.into(),
                    values: BTreeMap::from([
                        ("name".into(), "Stale Overwrite".into()),
                        ("endpoint".into(), "https://stale.example/dav/".into()),
                        ("auth".into(), "anonymous".into()),
                    ]),
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        stale_cmds.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("未找到正在编辑的连接")
    ));
    assert!(host.tasks.is_empty());
    assert_eq!(plugin.servers[0].endpoint, "https://fresh.example/dav/");
}

#[test]
fn media_only_generation_advance_preserves_browse_http_job_without_leaking_handles() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_context = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(2),
    };

    plugin
        .event(scoped_event(1, gen0, browse(200)), &mut host)
        .unwrap();
    let (origin_op, _) = host.pop();
    plugin
        .event(
            scoped_event(
                1,
                gen0,
                done(
                    origin_op,
                    json!({"ok":{"origin":"https://nas.example","origin_grant":"991","insecure_auth":false}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (secret_op, _) = host.pop();
    plugin
        .event(
            scoped_event(
                1,
                gen0,
                done(
                    secret_op,
                    json!({"ok":{"store_value":"password","revision":null}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (http_op, _) = host.pop();
    plugin
        .event(
            scoped_event(
                1,
                gen0,
                done(
                    http_op,
                    json!({"ok":{"state":"response","stream_handle":"770","status":207,"url":"https://nas.example/dav/","headers":[],"written":null}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    let (read_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::HttpRead {
            handle: Id(770),
            ..
        }
    ));

    // Media-only generation advance arrives while PROPFIND body read is still in flight.
    // WebDAV must keep tracking the Control HTTP job and close stream_handle 770 on completion.
    host.blobs.insert(
        Id(771),
        b"<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav/ep1.mp4</d:href><d:prop/></d:response></d:multistatus>"
            .to_vec(),
    );
    let cmds = plugin
        .event(
            scoped_event(
                1,
                gen_next_media,
                HostEvent::Completed {
                    operation_id: read_op,
                    generation: gen_next_media,
                    result: json!({"ok":{"eof":true,"text":null,"blob":"771"}}),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        cmds.as_slice(),
        [HostCommand::ProvideSourcePage { page, .. }] if page.entries.len() == 1
    ));
    assert!(
        host.closed.contains(&Id(770)),
        "surviving Control HTTP stream handle must be closed after media advance"
    );

    // Context advance still revokes window state cleanly.
    plugin
        .event(scoped_event(1, gen_next_media, browse(201)), &mut host)
        .unwrap();
    let _ = host.pop();
    assert_eq!(plugin.windows[&Id(1)].jobs.len(), 1);
    plugin
        .event(
            scoped_event(
                1,
                gen_next_context,
                HostEvent::StateChanged {
                    generation: gen_next_context,
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(plugin.windows[&Id(1)].jobs.is_empty());
    assert!(plugin.windows[&Id(1)].cache.is_none());
}

#[test]
fn bidi_controls_modal_title_cap_breadcrumbs_and_percent_decoded_names_stay_host_valid() {
    use iris_plugin_sdk::api::{
        v2::source::{SourceDescriptor, SourceEntrySummary},
        validate_single_line,
    };

    // 1. Modal submit rejects Unicode bidi controls in name, base_path, and username.
    for (field, bad_val) in [
        ("name", "Home\u{202E}NAS"),
        ("name", "Home\u{2066}NAS"),
        ("base_path", "/Movies/\u{202E}4K"),
        ("username", "alice\u{202E}"),
    ] {
        let mut values = BTreeMap::from([
            ("name".into(), "Home NAS".into()),
            ("endpoint".into(), "https://nas.example/dav/".into()),
            ("auth".into(), "basic".into()),
            ("username".into(), "alice".into()),
            ("password".into(), "pw".into()),
            ("base_path".into(), "/Movies".into()),
        ]);
        values.insert(field.into(), bad_val.into());
        assert!(
            modal::validate_modal_submit(&[], modal::ADD_MODAL_ID, None, &values).is_err(),
            "expected bidi rejection for field `{field}`"
        );
    }

    // 2. Persisted legacy server with bidi controls self-heals in SetSources, summaries,
    //    and Edit modal (and Edit modal title is clamped <= 256 UTF-8 bytes on char boundaries).
    let bidi_conn = protocol::WebDavConnection {
        id: "nas-bidi".into(),
        name: format!("家庭\u{202E}NAS\u{2066}{}", "影".repeat(85)),
        endpoint: "https://nas.example/dav/".into(),
        base_path: "/Movies\u{202E}".into(),
        auth: protocol::WebDavAuth::None,
        credential_key: None,
    };
    let descriptors = modal::source_descriptors(std::slice::from_ref(&bidi_conn));
    assert!(SourceDescriptor::validate_all(&descriptors).is_ok());
    let HostCommand::PublishSourceSummaries { entries, .. } =
        modal::source_summaries(std::slice::from_ref(&bidi_conn))
    else {
        panic!("expected PublishSourceSummaries");
    };
    assert!(SourceEntrySummary::validate_all(&entries).is_ok());

    let max_name_conn = protocol::WebDavConnection {
        id: "nas-long".into(),
        name: "a".repeat(256),
        endpoint: "https://nas.example/dav/".into(),
        base_path: "/".into(),
        auth: protocol::WebDavAuth::None,
        credential_key: None,
    };
    for conn in [&bidi_conn, &max_name_conn] {
        let m = modal::build_modal(Some(conn), false);
        assert!(
            m.title.len() <= 256 && validate_single_line(&m.title, 256).is_ok(),
            "edit modal title must stay valid single-line <= 256 bytes, got {}B",
            m.title.len()
        );
    }

    // 3. Breadcrumbs are capped at 16 for >16-level deep paths, and deep long paths leave
    //    sufficient envelope budget for entries within DEFAULT_PAGE_JSON_BUDGET.
    let (plugin, _) = fixture("https://nas.example/dav/");
    let conn = &plugin.servers[0];
    let deep_path: String = (1..=20).map(|i| format!("/d{i}")).collect();
    let deep_url = conn.build_url(&deep_path, true).unwrap();
    let deep_xml = format!(
        "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav{deep_path}/ep1.mp4</d:href><d:prop/></d:response></d:multistatus>"
    );
    let deep_listing = parse_listing(&deep_xml, &deep_url, &deep_path).unwrap();
    let deep_cache = browse::Cache::new(
        conn.clone(),
        std::rc::Rc::new(deep_listing),
        Id(10),
        None,
        None,
    )
    .unwrap();
    let deep_cmds = deep_cache.first_page(Id(10), Some(&deep_path)).unwrap();
    let [HostCommand::ProvideSourcePage { page, .. }] = deep_cmds.as_slice() else {
        panic!("expected ProvideSourcePage");
    };
    assert_eq!(page.breadcrumbs.len(), 16);
    assert_eq!(page.breadcrumbs.first().unwrap().label, "d5");
    assert_eq!(page.breadcrumbs.last().unwrap().label, "d20");
    assert_eq!(
        page.breadcrumbs.last().unwrap().folder_id.as_deref(),
        Some(deep_path.as_str())
    );
    assert_eq!(page.entries.len(), 1);

    let wide_path: String = (1..=20)
        .map(|i| format!("/s{i:02}_{}", "x".repeat(180)))
        .collect();
    let wide_url = conn.build_url(&wide_path, true).unwrap();
    let wide_xml = format!(
        "<d:multistatus xmlns:d='DAV:'><d:response><d:href>/dav{wide_path}/ep1.mp4</d:href><d:prop/></d:response></d:multistatus>"
    );
    let wide_listing = parse_listing(&wide_xml, &wide_url, &wide_path).unwrap();
    let wide_cache = browse::Cache::new(
        conn.clone(),
        std::rc::Rc::new(wide_listing),
        Id(11),
        None,
        None,
    )
    .unwrap();
    let wide_cmds = wide_cache.first_page(Id(11), Some(&wide_path)).unwrap();
    let [
        HostCommand::ProvideSourcePage {
            page: wide_page, ..
        },
    ] = wide_cmds.as_slice()
    else {
        panic!("expected ProvideSourcePage for wide path");
    };
    assert!(wide_page.breadcrumbs.len() <= 16);
    assert_eq!(wide_page.entries.len(), 1);
    assert!(
        serde_json::to_vec(&wide_page).unwrap().len()
            <= iris_plugin_sdk::source::DEFAULT_PAGE_JSON_BUDGET
    );

    // 4. Post-percent-decode controls & Unicode bidi chars are rejected in hrefs and stripped
    //    from displayname fallbacks.
    let (root_url, _) = conn.root_segments().unwrap();
    let evil_xml = concat!(
        "<d:multistatus xmlns:d='DAV:'>",
        "<d:response><d:href>/dav/bad%0Aline.mp4</d:href><d:prop/></d:response>",
        "<d:response><d:href>/dav/bad%09tab.mp4</d:href><d:prop/></d:response>",
        "<d:response><d:href>/dav/bad%7Fdel.mp4</d:href><d:prop/></d:response>",
        "<d:response><d:href>/dav/bad%E2%80%AEbidi.mp4</d:href><d:prop/></d:response>",
        "<d:response><d:href>/dav/bad%E2%81%A6iso.mp4</d:href><d:prop/></d:response>",
        "<d:response><d:href>/dav/opaque123</d:href><d:prop><d:displayname>Clean\u{202E}\u{2066}\t\u{007F}Title.mp4</d:displayname></d:prop></d:response>",
        "<d:response><d:href>/dav/ok.mp4</d:href><d:prop/></d:response>",
        "</d:multistatus>"
    );
    let parsed = parse_listing(evil_xml, &root_url, "/").unwrap();
    assert_eq!(
        parsed
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.name.as_str()))
            .collect::<Vec<_>>(),
        vec![("/opaque123", "CleanTitle.mp4"), ("/ok.mp4", "ok.mp4"),]
    );
}

struct FailingSubmitHost {
    inner: Mock,
    fail_state_write: Option<ErrorCode>,
}

impl iris_plugin_sdk::client::Host for FailingSubmitHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        if matches!(task, Task::StateWrite { .. })
            && let Some(err) = self.fail_state_write.take()
        {
            return Err(err);
        }
        self.inner.submit(task)
    }

    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        self.inner.blob(bytes)
    }

    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        self.inner.take_blob(id)
    }

    fn close(&mut self, id: Id) {
        self.inner.close(id);
    }

    fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
        self.inner.random(bytes)
    }

    fn clock(&mut self, monotonic: bool) -> Result<Id, ErrorCode> {
        self.inner.clock(monotonic)
    }
}

#[test]
fn failed_remove_preserves_editing_target_and_reload_reconciles_deleted_targets() {
    // 1. Immediate StateWrite submission failure must keep Window 1's Edit target intact.
    let (mut plugin, host) = fixture("https://nas.example/dav/");
    let mut host = FailingSubmitHost {
        inner: host,
        fail_state_write: Some(ErrorCode::Backpressure),
    };
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));

    let failed_remove = plugin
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
    assert!(matches!(
        failed_remove.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("位置还没移除")
    ));
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));
    assert!(!plugin.config.is_saving());

    // 2. Async StateWrite failure in config_completed reloads from disk; if `nas` is still
    //    present on disk, Window 1's Edit modal remains valid and submittable.
    let mut host = host.inner;
    let saved_json = serde_json::to_string(&plugin.servers).unwrap();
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
    let (rm_op, _) = host.pop();
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));

    let fail_cmds = plugin
        .event(
            scoped(
                2,
                done(rm_op, json!({"ok":{"stored":false,"revision":null}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        fail_cmds.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("重新读取设置")
    ));
    let (reload_op, task) = host.pop();
    assert!(matches!(task, Task::StateRead { .. }));
    plugin
        .event(
            scoped(
                2,
                done(
                    reload_op,
                    json!({"ok":{"store_value":saved_json,"revision":"2"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));

    // Window 1 can still submit its open Edit modal cleanly.
    let edit_values = BTreeMap::from([
        ("name".into(), "NAS Still Here".into()),
        ("endpoint".into(), "https://nas.example/dav/".into()),
        ("auth".into(), "basic".into()),
        ("username".into(), "test".into()),
        ("password".into(), String::new()),
    ]);
    let submit_cmds = plugin
        .event(
            scoped(
                1,
                HostEvent::ModalSubmit {
                    id: modal::EDIT_MODAL_ID.into(),
                    values: edit_values,
                    action: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(submit_cmds.is_empty());
    let probe_cmds = complete_probe(
        &mut plugin,
        &mut host,
        1,
        "https://nas.example",
        "https://nas.example/dav/",
        true,
    );
    assert!(probe_cmds.is_empty());
    let (edit_write_op, _) = host.pop();
    plugin
        .event(
            scoped(
                1,
                done(edit_write_op, json!({"ok":{"stored":true,"revision":"3"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.servers[0].name, "NAS Still Here");

    // 3. Uncertain Remove whose disk write actually succeeded clears `editing` upon reload.
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Configure,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(plugin.windows[&Id(1)].editing.as_deref(), Some("nas"));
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
    let (_rm_op2, _) = host.pop();
    plugin
        .event(HostEvent::WindowClosed { window: Id(2) }, &mut host)
        .unwrap();
    assert!(!plugin.config.is_loaded());

    // Window 1 triggers reload; disk now has empty server list -> editing is cleared.
    let _ = plugin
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
    let (reload_op2, _) = host.pop();
    plugin
        .event(
            scoped(
                1,
                done(
                    reload_op2,
                    json!({"ok":{"store_value":"[]","revision":"4"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(plugin.servers.is_empty());
    assert_eq!(plugin.windows[&Id(1)].editing, None);
}

#[test]
fn extra_windows_past_cap_are_ignored_without_failing_plugin() {
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    for window in 3..=4 {
        plugin
            .event(
                scoped(window, HostEvent::WindowOpened { snapshot: None }),
                &mut host,
            )
            .unwrap();
    }
    let fifth = plugin
        .event(
            scoped(5, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .expect("5th window must not fail control actor with QuotaExceeded");
    assert!(fifth.is_empty());
    // Windows 1..=4 remain intact and usable after 5th window arrives.
    let modal = plugin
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
    assert!(matches!(modal.as_slice(), [HostCommand::OpenModal { .. }]));
}

#[test]
fn remove_config_reports_remove_toast_on_success_and_unconfirmed_remove_on_failure() {
    // 1. Confirmed remove emits "已移除 WebDAV 位置" (never "已保存 WebDAV 位置").
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Remove,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (write_op, task) = host.pop();
    assert!(matches!(task, Task::StateWrite { .. }));
    let cmds = plugin
        .event(
            scoped(
                1,
                done(write_op, json!({"ok":{"stored":true,"revision":"2"}})),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        cmds.iter().any(
            |c| matches!(c, HostCommand::ShowToast { message } if message == "已移除 WebDAV 位置")
        ),
        "expected remove confirmation toast, got {cmds:?}"
    );
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, HostCommand::ShowToast { message } if message.contains("已保存"))),
        "remove must never claim saved: {cmds:?}"
    );

    // 2. Unconfirmed remove emits remove-specific reconciliation toast.
    let (mut plugin, mut host) = fixture("https://nas.example/dav/");
    plugin
        .event(
            scoped(
                1,
                HostEvent::SourceManage {
                    source_id: "nas".into(),
                    action: SourceManageAction::Remove,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (write_op, _) = host.pop();
    let cmds = plugin
        .event(
            scoped(
                1,
                done(
                    write_op,
                    json!({"error":{"code": ErrorCode::IoError as i32, "message":"disk err"}}),
                ),
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        cmds.iter().any(
            |c| matches!(c, HostCommand::ShowToast { message } if message.contains("没收到移除成功的确认"))
        ),
        "expected remove-unconfirmed toast, got {cmds:?}"
    );
}
