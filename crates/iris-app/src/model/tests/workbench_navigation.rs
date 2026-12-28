//! Exercise the public page transition with real Wasm replies. Hold the exact
//! notice between host acceptance and AppModel dispatch to control ordering.
use super::*;
use crate::plugins::{WorkbenchEnterOutcome, WorkbenchExitReason};
use crate::{CatalogEntryTarget, WorkbenchNavigation as Nav, WorkbenchPageTarget};
use iris_plugin_host::{Notice, PollReport};

type App = AppModel<MockAppSession>;
const A: &str = "vendor.nav-a";
const B: &str = "vendor.nav-b";

fn install(app: &mut App, dir: &TempAppDir, pid: &str) {
    use std::io::{Cursor, Write};
    let source = serde_json::json!({"id":"src", "name":"Library", "supports_search":true});
    let opened =
        serde_json::json!({"ok":[{"command":"set_sources", "sources":[source]}]}).to_string();
    let page = |name: &str, folder: Option<&str>, playback: Option<&str>| {
        serde_json::json!({"ok":[{
            "command":"provide_source_page", "request_id":"{{REQ}}",
            "page":{"source_id":"src","title":"Library","folder_id":folder,
                "entries":[{"id":"folder-1","kind":"folder","name":"Series"},
                           {"id":"same-row","kind":"video","name":name,"playback_id":playback}],
                "filters":[{"id":"genre","label":"Genre","selected":(name=="Drama").then_some("genre-01"),
                    "options":[{"value":"genre-01","label":"Drama"}]}]
            }
        }]}).to_string()
    };
    let wat = crate::test_support::build_routed_wat(
        &[
            (b"w_opened", &opened),
            (b"folder-1", &page("Episode", Some("folder-1"), None)),
            (b"retry-01", &page("Before retry", None, Some("video-a"))),
            (
                b"retry-01",
                r#"{"ok":[{"command":"source_error","request_id":"{{REQ}}","message":"Retry this source","kind":"network"}]}"#,
            ),
            (b"retry-01", &page("Retried", None, Some("video-a"))),
            (b"retry-01", &page("Reassigned", None, Some("video-b"))),
            (b"genre-01", &page("Drama", None, None)),
            (b"search-a", &page("Search", None, None)),
            (b"source_b", &page("Original", None, None)),
        ],
        r#"{"ok":[]}"#,
    );
    let manifest = serde_json::json!({
        "id": pid, "name":pid, "version":"0.0.1", "protocol":2, "abi":2,
        "api_version":iris_api::PLUGIN_API_VERSION, "entry":"plugin.wasm",
        "permissions":["media_source"],"sources":[source],
        "workbench":{"view":"assets/nav.json","window":{"frame":"standard"}}
    });
    let pages = serde_json::json!({
        "kind":"pages","id":"root","start":"home",
        "children":[{"kind":"text","id":"home","value":"Home"},
                    {"kind":"text","id":"catalog","value":"Library"},
                    {"kind":"text","id":"detail","value":"Detail"},
                    {"kind":"pages","id":"shelf","start":"other","children":[
                        {"kind":"grid","id":"library","bind":"source.entries",
                         "min_column_width":180.0,"gap":12.0,"prefetch_rows":1,
                         "source":{"source_id":"src"},
                         "item":{"kind":"button","id":"poster","action":"open_entry",
                                 "target":"detail","folder_target":"catalog","label":{"bind":"item.name"}}},
                        {"kind":"text","id":"other","value":"Other"},
                        {"kind":"text","id":"empty","value":"Empty"}
                    ]}]
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::<u8>::new()));
    for (name, bytes) in [
        ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
        ("assets/nav.json", serde_json::to_vec(&pages).unwrap()),
        ("plugin.wasm", wat::parse_str(&wat).unwrap()),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&bytes).unwrap();
    }
    install_plugin_with_grants(
        app,
        dir,
        pid,
        &zip.finish().unwrap().into_inner(),
        BTreeSet::from([Capability::MediaSource]),
    );
}

fn enter(app: &mut App, pid: &str) -> Id {
    wait_until("workbench installation is visible", || {
        app.poll_plugins(Instant::now());
        app.workbench_consent_prompt(pid).is_some()
    });
    let approval = app.workbench_consent_prompt(pid).unwrap();
    let WorkbenchEnterOutcome::Entered {
        workbench_instance_id,
        ..
    } = app
        .select_custom_workbench(pid, None, Some(&approval))
        .unwrap()
    else {
        panic!("workbench not entered")
    };
    workbench_instance_id
}

fn nav(app: &mut App, action: Nav<'_>) -> crate::WorkbenchNavigationOutcome {
    nav_at(app, "", action)
}

fn nav_at(app: &mut App, path: &str, action: Nav<'_>) -> crate::WorkbenchNavigationOutcome {
    let wb = app.active_custom_workbench().unwrap();
    let instance = wb.workbench_instance_id;
    let page = wb
        .pages
        .get(path)
        .unwrap()
        .current_page_id()
        .unwrap()
        .to_owned();
    app.navigate_workbench(
        WorkbenchPageTarget {
            instance,
            path: Some(path),
            page: Some(&page),
            mount: None,
        },
        action,
        Instant::now(),
    )
    .unwrap()
}

fn browse(app: &mut App) -> u64 {
    let pid = app.active_custom_workbench().unwrap().plugin_id.clone();
    let installation = app.plugins.plugin_identity(&pid).unwrap().0.to_owned();
    nav(
        app,
        Nav::Browse {
            plugin: &pid,
            source: "src",
            installation: &installation,
            fixed: None,
            destination: "catalog",
        },
    );
    current(app)
}

fn current(app: &App) -> u64 {
    app.active_custom_workbench()
        .unwrap()
        .pages
        .get("")
        .unwrap()
        .current()
        .unwrap()
        .visit_id
        .unwrap()
}

fn wait_for_row(app: &mut App, id: u64, name: &str) -> CatalogEntryTarget {
    wait_until("the requested catalog page arrived", || {
        app.poll_plugins(Instant::now());
        app.plugins.catalog_visits.visit(id).is_some_and(|v| {
            !v.loading()
                && v.is_exhausted()
                && v.entries.get(1).is_some_and(|e| e.entry.name == name)
        })
    });
    let v = app.plugins.catalog_visits.visit(id).unwrap();
    v.entry_target(v.entries[1].key.clone())
}

fn hold_page(app: &mut App, expected: &str) -> Notice {
    let mut held = None;
    wait_until("a real accepted page is waiting for dispatch", || {
        let mut report = app.plugins.component_window().unwrap().poll();
        if let Some(index) = report
            .notices
            .iter()
            .position(|n| matches!(n, Notice::Page { .. }))
        {
            held = Some(report.notices.remove(index));
        }
        app.with_plugin_ctx(|ctrl, mut ctx| {
            ctrl.apply_poll_report(&mut ctx, report, Instant::now())
        });
        held.is_some()
    });
    let notice = held.unwrap();
    let Notice::Page {
        request,
        page,
        binding,
        ..
    } = &notice
    else {
        unreachable!()
    };
    assert!(app.plugins.is_browse_pending(*request));
    assert_eq!(page.page.entries[1].name, expected);
    assert_eq!(
        binding.installed.installation_id,
        app.plugins
            .catalog_visits
            .active_visit()
            .unwrap()
            .provider_installation_id
    );
    notice
}

fn deliver_obsolete(app: &mut App, notice: Notice) {
    let Notice::Page { request, .. } = &notice else {
        unreachable!()
    };
    assert!(!app.plugins.is_browse_pending(*request));
    let report = PollReport {
        notices: vec![notice],
        ..Default::default()
    };
    let out = app
        .with_plugin_ctx(|ctrl, mut ctx| ctrl.apply_poll_report(&mut ctx, report, Instant::now()));
    assert!(!out.domain.workbench_region_changed && out.effects.is_empty());
}

#[test]
fn catalog_history_restores_rows_and_releases_only_unreferenced_visits() {
    let dir = TempAppDir::new("catalog-history");
    let (mut app, ..) = build_test_app_model(&dir);
    install(&mut app, &dir, A);
    enter(&mut app, A);
    let a = browse(&mut app);
    let row = wait_for_row(&mut app, a, "Original");
    nav(
        &mut app,
        Nav::OpenEntry {
            row: &row,
            destination: Some("detail"),
        },
    );
    assert_eq!(current(&app), a);
    let b = browse(&mut app);
    wait_for_row(&mut app, b, "Original");
    assert_ne!(a, b);
    nav(&mut app, Nav::Back);
    assert_eq!(current(&app), a);
    assert!(app.plugins.catalog_visits.visit(b).is_some());
    nav(&mut app, Nav::Forward);
    assert_eq!(current(&app), b);
    nav(&mut app, Nav::Back);
    let restored = nav(&mut app, Nav::Back);
    assert_eq!(restored.focus, Some((a, row.key.clone())));
    let v = app.plugins.catalog_visits.active_visit().unwrap();
    assert_eq!(v.visit_id, a);
    assert_eq!(v.selected_entry_id.as_ref(), Some(&row.key));
    assert_eq!(v.focus_entry_id.as_ref(), Some(&row.key));
    assert_eq!(v.scroll_anchor_entry_id.as_ref(), Some(&row.key));
    let folder = v.entry_target(v.entries[0].key.clone());
    nav(
        &mut app,
        Nav::OpenEntry {
            row: &folder,
            destination: Some("catalog"),
        },
    );
    assert!(
        app.plugins.catalog_visits.visit(b).is_none(),
        "new branch dropped forward stack"
    );
    let series = current(&app);
    let pending = app
        .plugins
        .catalog_visits
        .visit(series)
        .unwrap()
        .page_generation();
    let episode = wait_for_row(&mut app, series, "Episode");
    assert_ne!(episode.page_generation, pending);
    let restored = nav(&mut app, Nav::Back);
    assert_eq!(restored.focus, Some((a, folder.key)));
    let origin = app.plugins.catalog_visits.visit(a).unwrap().request();
    let toggle = || Nav::Filter {
        origin: &origin,
        field: "genre",
        value: "genre-01",
    };
    nav(&mut app, toggle());
    let filtered = current(&app);
    wait_for_row(&mut app, filtered, "Drama");
    assert!(app.plugins.catalog_visits.visit(a).is_none());
    assert!(app.plugins.catalog_visits.visit(series).is_none());
    // Both clicks come from the same painted filter, before the next poll.
    nav(&mut app, toggle());
    assert!(
        app.plugins
            .catalog_visits
            .active_visit()
            .unwrap()
            .filter
            .is_empty()
    );
    nav(&mut app, toggle());
    let filtered = current(&app);
    assert_eq!(
        app.plugins.catalog_visits.visit(filtered).unwrap().filter["genre"],
        "genre-01"
    );
    wait_for_row(&mut app, filtered, "Drama");
    nav(
        &mut app,
        Nav::Search {
            visit: filtered,
            query: "search-a",
            destination: "catalog",
        },
    );
    let searched = current(&app);
    wait_for_row(&mut app, searched, "Drama");
    assert_eq!(
        app.plugins
            .catalog_visits
            .visit(searched)
            .unwrap()
            .query
            .as_deref(),
        Some("search-a")
    );
    nav(&mut app, Nav::Back);
    assert_eq!(current(&app), filtered);
    assert!(app.plugins.catalog_visits.visit(searched).is_some());
    nav(&mut app, Nav::Forward);
    assert_eq!(current(&app), searched);
}

#[test]
fn nested_catalog_back_restores_only_the_visible_originating_row() {
    let dir = TempAppDir::new("nested-catalog-history");
    let (mut app, ..) = build_test_app_model(&dir);
    install(&mut app, &dir, A);
    enter(&mut app, A);
    nav(&mut app, Nav::Page("shelf"));
    let child = "/page:shelf";
    nav_at(&mut app, child, Nav::Page("library"));
    let source = iris_api::CatalogSource {
        source_id: "src".into(),
        folder_id: None,
    };
    nav_at(
        &mut app,
        child,
        Nav::Fixed {
            plugin: A,
            source: &source,
        },
    );
    let fixed = app
        .plugins
        .catalog_visits
        .fixed_visit(A, &source, None, Some(child), Some("library"))
        .unwrap()
        .visit_id;
    let row = wait_for_row(&mut app, fixed, "Original");
    let visit = app.plugins.catalog_visits.visit(fixed).unwrap();
    let folder = visit.entry_target(visit.entries[0].key.clone());

    nav_at(
        &mut app,
        child,
        Nav::OpenEntry {
            row: &folder,
            destination: Some("catalog"),
        },
    );
    let series = current(&app);
    wait_for_row(&mut app, series, "Episode");
    assert_eq!(
        nav(&mut app, Nav::Back).focus,
        Some((fixed, folder.key.clone()))
    );
    let pages = &app.active_custom_workbench().unwrap().pages;
    assert_eq!(pages.get("").unwrap().current_page_id(), Some("shelf"));
    assert_eq!(pages.get(child).unwrap().current_page_id(), Some("library"));
    assert_eq!(pages.get(child).unwrap().back_stack().len(), 1);
    nav(&mut app, Nav::Forward);
    assert_eq!(current(&app), series);
    assert_eq!(nav(&mut app, Nav::Back).focus, Some((fixed, folder.key)));

    // A different row replaces the parent's old forward branch.
    nav_at(
        &mut app,
        child,
        Nav::OpenEntry {
            row: &row,
            destination: Some("detail"),
        },
    );
    assert!(app.plugins.catalog_visits.visit(series).is_none());
    assert_eq!(nav(&mut app, Nav::Back).focus, Some((fixed, row.key)));

    // A hidden grid cannot claim keyboard focus from the new child page.
    nav_at(&mut app, child, Nav::Back);
    nav(&mut app, Nav::Forward);
    assert!(nav(&mut app, Nav::Back).focus.is_none());

    // Drop the grid, then the parent detail. Only the focus bookmark remains.
    nav_at(&mut app, child, Nav::Page("empty"));
    assert!(app.plugins.catalog_visits.visit(fixed).is_some());
    nav(&mut app, Nav::Page("home"));
    assert!(app.plugins.catalog_visits.visit(fixed).is_none());
    assert!(nav(&mut app, Nav::Back).focus.is_none());
}

#[test]
fn accepted_catalog_replies_cannot_replace_reopened_switched_or_reinstalled_pages() {
    let dir = TempAppDir::new("catalog-delivery");
    let (mut app, ..) = build_test_app_model(&dir);
    install(&mut app, &dir, A);
    install(&mut app, &dir, B);
    enter(&mut app, A);
    for change in ["switch", "exit", "disable", "reinstall"] {
        let old_instance = app.active_custom_workbench().unwrap().workbench_instance_id;
        let old = browse(&mut app);
        let notice = hold_page(&mut app, "Original");
        let old_installation = app.plugins.plugin_identity(A).unwrap().0.to_owned();
        match change {
            "switch" => {
                enter(&mut app, B);
                let b = browse(&mut app);
                wait_for_row(&mut app, b, "Original");
            }
            "exit" => {
                app.exit_custom_workbench(WorkbenchExitReason::UserExit)
                    .unwrap();
            }
            "disable" => {
                app.toggle_plugin_enabled(A, false, Instant::now());
                wait_until("disabled", || {
                    app.poll_plugins(Instant::now());
                    app.plugins.plugin_identity(A).is_none()
                });
                assert!(app.workbench_consent_prompt(A).is_none());
                app.toggle_plugin_enabled(A, true, Instant::now());
            }
            "reinstall" => {
                app.uninstall_plugin(A, false, Instant::now());
                wait_until("uninstalled", || {
                    app.poll_plugins(Instant::now());
                    !app.plugins.list().iter().any(|p| p.id == A)
                });
                install(&mut app, &dir, A);
                assert_ne!(app.plugins.plugin_identity(A).unwrap().0, old_installation);
            }
            _ => unreachable!(),
        }
        assert!(app.plugins.catalog_visits.visit(old).is_none());
        assert_ne!(enter(&mut app, A), old_instance);
        let next = browse(&mut app);
        let row = wait_for_row(&mut app, next, "Original");
        nav(
            &mut app,
            Nav::Search {
                visit: next,
                query: "search-a",
                destination: "catalog",
            },
        );
        let latest = current(&app);
        let selected = wait_for_row(&mut app, latest, "Search");
        assert_eq!(row.key.entry_id, selected.key.entry_id);
        deliver_obsolete(&mut app, notice);
        assert_eq!(current(&app), latest);
        let v = app.plugins.catalog_visits.active_visit().unwrap();
        assert_eq!(v.entries[1].entry.name, "Search");
        if change == "reinstall" {
            let old_key = crate::CatalogEntryKey::new(old_installation, "src", "same-row");
            assert!(v.find_entry(&old_key).is_none());
        }
        let fresh = browse(&mut app);
        wait_for_row(&mut app, fresh, "Original");
    }
}

#[test]
fn retry_keeps_the_row_and_rejects_the_previous_generation_and_missing_destination() {
    let dir = TempAppDir::new("catalog-retry");
    let (mut app, ..) = build_test_app_model(&dir);
    install(&mut app, &dir, A);
    let instance = enter(&mut app, A);
    let root = browse(&mut app);
    wait_for_row(&mut app, root, "Original");
    nav(
        &mut app,
        Nav::Search {
            visit: root,
            query: "retry-01",
            destination: "catalog",
        },
    );
    let id = current(&app);
    // The old row is painted under the new search while the reply is pending.
    // Even a freshly captured target must not authorize that old media.
    let preview = app.plugins.catalog_visits.visit(id).unwrap();
    let target = preview.entry_target(preview.entries[1].key.clone());
    assert_eq!(preview.entries[1].entry.name, "Original");
    assert!(
        app.resolve_visit_entry(&target, None, Instant::now())
            .is_none()
    );
    app.queue_visit_entry(id, &target.key, true);
    assert!(app.catalog.queue().is_empty());
    let row = wait_for_row(&mut app, id, "Before retry");
    nav(
        &mut app,
        Nav::OpenEntry {
            row: &row,
            destination: Some("detail"),
        },
    );
    nav(&mut app, Nav::Back);
    app.refresh_workbench_source(A, "src", Instant::now());
    wait_until("refresh reports an error from the guest", || {
        app.poll_plugins(Instant::now());
        app.plugins
            .catalog_visits
            .visit(id)
            .unwrap()
            .error()
            .is_some()
    });
    let generation = app
        .plugins
        .catalog_visits
        .visit(id)
        .unwrap()
        .page_generation();
    let outcome = nav(
        &mut app,
        Nav::Retry {
            visit: id,
            generation,
        },
    );
    assert_eq!(outcome.focus, Some((id, row.key.clone())));
    let fresh = wait_for_row(&mut app, id, "Retried");
    assert_eq!(fresh.key, row.key);
    assert_ne!(fresh.page_generation, row.page_generation);
    let pages = app.active_custom_workbench().unwrap().pages.clone();
    let count = app.plugins.catalog_visits.ordered_visits().len();
    for action in [
        Nav::Retry {
            visit: id,
            generation,
        },
        Nav::OpenEntry {
            row: &row,
            destination: Some("detail"),
        },
        Nav::Search {
            visit: id,
            query: "search-a",
            destination: "missing",
        },
    ] {
        assert!(
            app.navigate_workbench(
                WorkbenchPageTarget {
                    instance,
                    path: Some(""),
                    page: Some("catalog"),
                    mount: None
                },
                action,
                Instant::now()
            )
            .is_none()
        );
    }
    assert_eq!(app.active_custom_workbench().unwrap().pages, pages);
    assert_eq!(app.plugins.catalog_visits.ordered_visits().len(), count);
    assert_eq!(
        app.plugins
            .catalog_visits
            .visit(id)
            .unwrap()
            .focus_entry_id
            .as_ref(),
        Some(&fresh.key)
    );
    nav(&mut app, Nav::Forward);
    assert_eq!(current(&app), id);
    nav(&mut app, Nav::Back);
    nav(
        &mut app,
        Nav::OpenEntry {
            row: &fresh,
            destination: Some("detail"),
        },
    );
    assert_eq!(
        app.active_custom_workbench()
            .unwrap()
            .pages
            .single_visible_page(),
        Some("detail")
    );

    // The detail page rebuilds its actions with the latest generation. Neither
    // that page nor a round trip through history may follow a reused row ID.
    app.refresh_workbench_source(A, "src", Instant::now());
    let replacement = wait_for_row(&mut app, id, "Reassigned");
    assert_eq!(replacement.key.entry_id, fresh.key.entry_id);
    for _ in 0..2 {
        let pages = &app.active_custom_workbench().unwrap().pages;
        let detail = pages.get("").unwrap().current().unwrap();
        let v = app.plugins.catalog_visits.visit(id).unwrap();
        let target = v.entry_target(detail.selected_entry.clone().unwrap());
        assert!(v.find_entry(&target.key).is_none());
        assert!(
            app.resolve_visit_entry(&target, None, Instant::now())
                .is_none()
        );
        assert!(nav(&mut app, Nav::Back).focus.is_none());
        nav(&mut app, Nav::Forward);
    }

    // A dynamic provider can temporarily remove a declared fixed source.
    // Its initial failure must still render a Retry owned by this page.
    let missing = iris_api::CatalogSource {
        source_id: "unpublished".into(),
        folder_id: None,
    };
    nav(
        &mut app,
        Nav::Fixed {
            plugin: A,
            source: &missing,
        },
    );
    let fixed = app
        .plugins
        .catalog_visits
        .fixed_visit(A, &missing, None, Some(""), Some("detail"))
        .unwrap();
    let id = fixed.visit_id;
    let failed = app.plugins.live_catalog_visit(id).unwrap();
    assert!(failed.error().is_some());
    let generation = failed.page_generation();
    nav(
        &mut app,
        Nav::Retry {
            visit: id,
            generation,
        },
    );
    assert_ne!(
        app.plugins
            .live_catalog_visit(id)
            .unwrap()
            .page_generation(),
        generation
    );
}

#[test]
fn fixed_catalog_pages_and_shared_host_windows_keep_independent_cursors_and_history() {
    let dir = TempAppDir::new("catalog-siblings");
    let (mut a, _, _, media) = build_test_app_model(&dir);
    install(&mut a, &dir, A);
    let mut b = shared_test_window(
        &dir,
        a.clone_workbench_for_secondary_window().workbench,
        PlaybackOrchestrator::new(MockAppSession::new(media), Instant::now()),
        &a.plugins.shared_host(),
        a.plugins.github_updater_handle().unwrap(),
    );
    let instance = enter(&mut a, A);
    enter(&mut b, A);
    let source = iris_api::CatalogSource {
        source_id: "src".into(),
        folder_id: None,
    };
    let fixed = |app: &mut App, page: &str| {
        nav(
            app,
            Nav::Fixed {
                plugin: A,
                source: &source,
            },
        );
        let id = app
            .plugins
            .catalog_visits
            .fixed_visit(A, &source, None, Some(""), Some(page))
            .unwrap()
            .visit_id;
        wait_for_row(app, id, "Original")
    };
    let home = fixed(&mut a, "home");
    let other = fixed(&mut b, "home");
    assert_eq!(home.key, other.key);
    nav(&mut a, Nav::Page("catalog"));
    let catalog = fixed(&mut a, "catalog");
    assert_ne!(catalog.visit_id, home.visit_id);
    assert!(
        a.navigate_workbench(
            WorkbenchPageTarget {
                instance,
                path: Some(""),
                page: Some("catalog"),
                mount: None
            },
            Nav::OpenEntry {
                row: &home,
                destination: Some("detail")
            },
            Instant::now()
        )
        .is_none()
    );
    let folder = {
        let v = a.plugins.catalog_visits.visit(catalog.visit_id).unwrap();
        v.entry_target(v.entries[0].key.clone())
    };
    nav(
        &mut a,
        Nav::OpenEntry {
            row: &folder,
            destination: Some("detail"),
        },
    );
    let series = current(&a);
    wait_for_row(&mut a, series, "Episode");
    nav(
        &mut b,
        Nav::Search {
            visit: other.visit_id,
            query: "search-a",
            destination: "catalog",
        },
    );
    let search = current(&b);
    wait_for_row(&mut b, search, "Search");
    let b_pages = b.active_custom_workbench().unwrap().pages.clone();
    let restored = nav(&mut a, Nav::Back);
    assert_eq!(restored.focus, Some((catalog.visit_id, folder.key.clone())));
    let visits = &a.plugins.catalog_visits;
    assert_eq!(
        visits
            .visit(catalog.visit_id)
            .unwrap()
            .selected_entry_id
            .as_ref(),
        Some(&folder.key)
    );
    assert!(
        visits
            .visit(home.visit_id)
            .unwrap()
            .selected_entry_id
            .is_none()
    );
    assert!(
        b.plugins
            .catalog_visits
            .visit(other.visit_id)
            .unwrap()
            .selected_entry_id
            .is_none()
    );
    nav(&mut a, Nav::Back);
    nav(&mut a, Nav::Forward);
    assert!(a.plugins.catalog_visits.visit(series).is_some());
    a.exit_custom_workbench(WorkbenchExitReason::UserExit)
        .unwrap();
    assert!(a.plugins.catalog_visits.ordered_visits().is_empty());
    assert_eq!(b.active_custom_workbench().unwrap().pages, b_pages);
    assert_eq!(current(&b), search);
    nav(&mut b, Nav::Back);
    nav(&mut b, Nav::Forward);
    assert_eq!(current(&b), search);
    assert_eq!(
        b.plugins.catalog_visits.active_visit().unwrap().entries[1]
            .entry
            .name,
        "Search"
    );
}
