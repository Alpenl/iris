use super::*;
use crate::test_support::wat_bytes;
use std::io::Write;

use iris_api::v2::enhance::SubtitleFormat;
use iris_core::ownership::{AutomationOutcome, AutomationOwner, ControlledStateKey};
use iris_core::preset::{PluginPatch, WorkspacePreset};
use iris_core::safe_mode::{LaunchMode, SafeModeReason};
use iris_plugin_host::{BeginSubtitleTranslationParams, PluginHost, PluginUpdaterHandle};

use crate::model::{
    GuardedPresetSwitchOutcome as Guard, PresetSwitchPrompt, PresetSwitchRequest as Request,
};
use crate::plugins::{
    AuxiliaryAction, PENDING_INTENT_TTL, PendingIntentKind, PluginController, PluginSideEffect,
    ScopedPendingIntent, WorkbenchEnterOutcome, WorkbenchExitReason,
};
use crate::workbench::{StartupWorkbench, WindowStateSnapshot, WorkbenchController};

pub(super) fn make_workbench_zip(
    id: &str,
    name: &str,
    frame: &str,
    initial_size: [u32; 2],
    with_aux: bool,
    guest: Option<&[u8]>,
) -> Vec<u8> {
    let mut aux_list = Vec::new();
    if with_aux {
        aux_list.push(serde_json::json!({
            "id": "inspector",
            "view": "assets/inspector.json",
            "initial_size": [420, 320]
        }));
    }
    let manifest = serde_json::json!({
        "id": id,
        "name": name,
        "version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "api_version": "0.0.3",
        "entry": guest.map(|_| "plugin.wasm"),
        "permissions": [],
        "workbench": {
            "view": "assets/main.json",
            "window": {
                "frame": frame,
                "initial_size": initial_size
            },
            "auxiliary": aux_list
        }
    });
    let mut main_children = vec![
        serde_json::json!({
            "kind": "text",
            "id": "title",
            "bind": "media.title",
            "format": "plain"
        }),
        serde_json::json!({
            "kind": "button",
            "id": "play",
            "action": "toggle_playback",
            "label": { "value": "Play" }
        }),
    ];
    if with_aux {
        main_children.push(serde_json::json!({
            "kind": "button",
            "id": "open-inspector",
            "action": "open_auxiliary",
            "target": "inspector",
            "label": { "value": "Inspector" }
        }));
    }
    if guest.is_some() {
        main_children.push(serde_json::json!({"kind": "region", "id": "marks"}));
    }
    let main_view = serde_json::json!({
        "kind": "flow",
        "id": "root",
        "direction": "column",
        "children": main_children
    });
    let aux_view = serde_json::json!({
        "kind": "flow",
        "id": "aux-root",
        "direction": "column",
        "children": [
            {
                "kind": "text",
                "id": "aux-title",
                "value": "Inspector"
            }
        ]
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("plugin.json", opts).unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("assets/main.json", opts).unwrap();
        zip.write_all(main_view.to_string().as_bytes()).unwrap();
        if with_aux {
            zip.start_file("assets/inspector.json", opts).unwrap();
            zip.write_all(aux_view.to_string().as_bytes()).unwrap();
        }
        if let Some(wasm) = guest {
            zip.start_file("plugin.wasm", opts).unwrap();
            zip.write_all(wasm).unwrap();
        }
        zip.finish().unwrap();
    }
    buf.into_inner()
}

// Reply to a four-byte marker in the test event, acknowledge all other events.
fn fixture_guest(marker: [u8; 4], reply: &[u8]) -> Vec<u8> {
    let marker = i32::from_le_bytes(marker);
    let reply_len = reply.len();
    let escaped = wat_bytes(reply);
    let empty_reply = br#"{"ok":[]}"#;
    let empty_len = empty_reply.len();
    let empty_escaped = wat_bytes(empty_reply);
    let wat_src = format!(
        r#"(module
          (memory (export "memory") 2)
          (func (export "iris_abi_version") (result i32) i32.const 2)
          (func (export "iris_dealloc") (param i32 i32))
          (global $hp (mut i32) (i32.const 4096))
          (data (i32.const 65536) "{escaped}")
          (data (i32.const 66000) "{empty_escaped}")
          (func (export "iris_alloc") (param $n i32) (result i32)
            (local $p i32)
            (local.set $p (global.get $hp))
            (global.set $hp (i32.add (local.get $p) (local.get $n)))
            (local.get $p))
          (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
            (local $i i32)
            (block $done
              (loop $scan
                (br_if $done (i32.gt_u (i32.add (local.get $i) (i32.const 4)) (local.get $len)))
                (if (i32.eq (i32.load (i32.add (local.get $ptr) (local.get $i))) (i32.const {marker}))
                  (then
                    (return (i64.or
                      (i64.shl (i64.const 65536) (i64.const 32))
                      (i64.const {reply_len})))))
                (local.set $i (i32.add (local.get $i) (i32.const 1)))
                (br $scan)))
            (i64.or
              (i64.shl (i64.const 66000) (i64.const 32))
              (i64.const {empty_len}))))"#
    );
    wat::parse_str(&wat_src).unwrap()
}

fn make_dormant_wasm_zip(id: &str, command_id: &str, perms: &[&str]) -> Vec<u8> {
    command_guest_zip(
        id,
        "0.0.1",
        command_id,
        perms,
        "0.0.3",
        serde_json::json!([]),
        br#"{"ok":[{"command":"show_toast","message":"ran"}]}"#,
    )
}

fn wasm_package(manifest: &serde_json::Value, wasm: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(wasm).unwrap();
    zip.finish().unwrap().into_inner()
}

fn command_guest_zip(
    id: &str,
    version: &str,
    command_id: &str,
    perms: &[&str],
    api_version: &str,
    rules: serde_json::Value,
    reply: &[u8],
) -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": id,
        "name": id,
        "version": version,
        "protocol": 2,
        "abi": 2,
        "api_version": api_version,
        "auto_rules": rules,
        "entry": "plugin.wasm",
        "permissions": perms,
        "commands": [
            { "id": command_id, "title": "Run" }
        ]
    });
    let wasm = fixture_guest(*b"ping", reply);
    wasm_package(&manifest, &wasm)
}

#[test]
fn playback_view_current_sub_text_privacy_and_readable_subtitle_revisions() {
    let dir = TempAppDir::new("wave3-sub-view");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    app.playback.session_mut().loaded = true;
    app.playback.session_mut().state.current_sub_text = Some("Hello subtitle".into());
    app.playback.session_mut().state.tracks = vec![
        Track {
            id: 1,
            kind: TrackKind::Audio,
            title: "English".into(),
            lang: "eng".into(),
            codec: "aac".into(),
            selected: true,
            external: false,
            external_path: None,
            is_text_codec: false,
        },
        Track {
            id: 2,
            kind: TrackKind::Sub,
            title: "English SRT".into(),
            lang: "eng".into(),
            codec: "subrip".into(),
            selected: true,
            external: false,
            external_path: None,
            is_text_codec: true,
        },
        Track {
            id: 3,
            kind: TrackKind::Sub,
            title: "PGS Bitmap".into(),
            lang: "jpn".into(),
            codec: "hdmv_pgs_subtitle".into(),
            selected: false,
            external: false,
            external_path: None,
            is_text_codec: false,
        },
    ];

    assert_eq!(
        app.playback_view().current_sub_text(),
        Some("Hello subtitle")
    );
    let readable = app.playback().readable_subtitle_tracks();
    assert_eq!(readable.len(), 1);
    assert_eq!(readable[0].track.id, 2);
    let rev_initial = readable[0].content_revision;

    // Privacy mode redacts `current_sub_text`.
    let _ = app.set_privacy_mode(true);
    assert_eq!(app.playback_view().current_sub_text(), None);
    let _ = app.set_privacy_mode(false);
    assert_eq!(
        app.playback_view().current_sub_text(),
        Some("Hello subtitle")
    );

    // Seeking advances seek generation WITHOUT bumping subtitle `content_revision`.
    let gen_before = app.plugins().generation();
    let seek_out = app.seek_absolute(42.0);
    assert!(seek_out.error.is_none());
    let gen_after = app.plugins().generation();
    assert_eq!(gen_after.media, gen_before.media);
    assert_eq!(gen_after.seek.0, gen_before.seek.0 + 1);
    let _ = app.advance_plugin_seek(std::time::Instant::now());
    assert_eq!(app.plugins().generation(), gen_after);
    assert_eq!(app.playback().subtitle_track_revision(2), rev_initial);

    // Reloading subtitle track bumps monotonic `content_revision`.
    let rev_reloaded = app.notify_subtitle_track_reloaded(2);
    assert!(rev_reloaded > rev_initial);
    assert_eq!(app.playback().subtitle_track_revision(2), rev_reloaded);

    // Media open bumps subtitle revisions again cleanly.
    app.finish_media_open();
    assert!(app.playback().subtitle_track_revision(2) > rev_reloaded);

    // SubTextChanged event updates playback state cleanly.
    let report = app.process_session_updates(
        vec![SessionEvent::SubTextChanged(Some("Second line".into()))],
        false,
        now,
    );
    assert!(report.changes.sub_text_changed);
    assert_eq!(app.playback_view().current_sub_text(), Some("Second line"));

    app.shutdown_plugins();
}

#[test]
fn safe_mode_orchestration_fail_closed_disable_inventory_and_native_photo_annotations() {
    let dir = TempAppDir::new("wave3-safe-mode");
    let data_dir = dir.join("data");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let locations_file = dir.join("locations.json");
    let store_dir = dir.join("store");
    let photo_file = dir.join("sample.jpg");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::write(&photo_file, b"fake-jpeg").unwrap();

    // Pre-install a third-party plugin on disk so Safe Mode inventory can inspect it without booting Wasm.
    {
        let normal_host =
            PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ctrl, _wake) =
            PluginController::open_window(normal_host, &[], "graphite", Instant::now());
        let zip = make_workbench_zip(
            "vendor.safe-target",
            "Safe Target",
            "frameless",
            [360, 220],
            false,
            None,
        );
        let pkg = dir.join("vendor.safe-target.irisplugin");
        std::fs::write(&pkg, zip).unwrap();
        let _ = ctrl.review_package_path(pkg);
        let mut player = MockAppSession::new(photo_file.clone());
        let mut store = Store::load_from_dir(&store_dir);
        let settings = Settings::default();
        let mut active_source = crate::plugins::ActiveSource::Local;
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while ctrl.review_summary().is_none() && Instant::now() < deadline {
            let _ = ctrl.poll(
                crate::plugins::PluginContext {
                    player: &mut player,
                    store: &mut store,
                    settings: &settings,
                    active_source: &mut active_source,
                    ownership: None,
                },
                Instant::now(),
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = ctrl.approve_host_consent();
        while !ctrl.list().iter().any(|p| p.id == "vendor.safe-target") && Instant::now() < deadline
        {
            let _ = ctrl.poll(
                crate::plugins::PluginContext {
                    player: &mut player,
                    store: &mut store,
                    settings: &settings,
                    active_source: &mut active_source,
                    ownership: None,
                },
                Instant::now(),
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        ctrl.shutdown();
    }

    // Seed settings with a persisted plugin theme so we verify Safe Mode skips it WITHOUT overwriting disk!
    let seed = Settings {
        theme_id: "plugin:vendor.safe-target".into(),
        ..Settings::default()
    };
    seed.save_to(&settings_file).unwrap();

    let now = Instant::now();
    let safe_host = Arc::new(PluginHost::open_safe_mode(Some(data_dir.clone())));
    let (plugins, _wake) = PluginController::open_safe_mode_window(Arc::clone(&safe_host), now);
    let startup = StartupWorkbench::from_paths(settings_file.clone(), keymap_file.clone());
    let catalog = test_catalog(
        LocationStore::load_from(&locations_file),
        Store::load_from_dir(&store_dir),
    );
    let mut mock_session = MockAppSession::new(photo_file.clone());
    mock_session.kind = Some(Kind::Photo);
    mock_session.loaded = true;
    let playback = PlaybackOrchestrator::new(mock_session, now);
    let mut app = AppModel::from_parts_with_mode(
        playback,
        catalog,
        plugins,
        startup.workbench,
        LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt),
    );

    assert!(app.is_safe_mode());
    assert_eq!(
        app.launch_mode(),
        LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt)
    );
    assert!(app.plugins().github_updater_handle().is_none());
    assert_eq!(
        app.plugins_mut().check_github_updates(true, None, now),
        (false, 0)
    );
    assert!(!app.refresh_plugin_directory());
    assert!(app.install_plugin_from_github("github:user/repo").is_err());

    // Skips plugin themes, plugin presets, and plugin workbenches without modifying settings.conf.
    assert!(app.active_plugin_theme().is_none());
    assert!(app.plugins().window().workbenches().is_empty());
    assert!(
        app.select_custom_workbench("vendor.safe-target", Some((1280, 800)), None)
            .is_err()
    );
    let (resolved_theme, plugin_spec, _) = app.select_active_theme();
    assert_eq!(resolved_theme, "graphite");
    assert!(plugin_spec.is_none());
    assert_eq!(
        Settings::load_from(&settings_file).theme_id,
        "plugin:vendor.safe-target",
        "Safe Mode must NOT overwrite user's persisted plugin theme_id"
    );

    // Safe Mode inventory reads disk metadata with zero Wasm instances.
    let inv = app.plugins().safe_mode_inventory();
    assert!(
        inv.plugins
            .iter()
            .any(|p| p.plugin_id == "vendor.safe-target")
    );
    assert_eq!(app.plugins().telemetry().active_control_instances, 0);

    // Native photo annotations continue working cleanly in Safe Mode!
    let ann_job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .expect("native photo annotations must work in Safe Mode");
    assert!(ann_job.is_some());

    // Safe Mode Fail-Closed disable: writable path persists cleanly.
    app.workbench_mut()
        .safe_mode_disable_plugin("vendor.safe-target")
        .expect("writable settings.conf persists disabled plugin");
    assert!(
        Settings::load_from(&settings_file)
            .disabled_plugins
            .iter()
            .any(|id| id == "vendor.safe-target")
    );

    // Safe Mode Fail-Closed disable: when settings.conf becomes write-blocked, MUST return Err
    // and NOT claim the plugin was disabled!
    app.workbench.preset_rt.block_settings_writes();
    assert!(
        app.workbench_mut()
            .safe_mode_disable_plugin("vendor.other")
            .is_err()
    );
    assert!(
        !app.settings()
            .disabled_plugins
            .iter()
            .any(|id| id == "vendor.other")
    );

    // Safe Mode Fail-Closed disable on unwritable path (directory replacing settings.conf):
    let blocked_dir = dir.join("unwritable");
    std::fs::create_dir_all(&blocked_dir).unwrap();
    let bad_settings_path = blocked_dir.join("settings.conf");
    // Seed a valid file first so load succeeds, then replace it with a directory before disable.
    Settings::default().save_to(&bad_settings_path).unwrap();
    let bad_wb =
        StartupWorkbench::from_paths(bad_settings_path.clone(), blocked_dir.join("km.json"));
    std::fs::remove_file(&bad_settings_path).unwrap();
    std::fs::create_dir_all(&bad_settings_path).unwrap();
    let mut bad_wb = bad_wb.workbench;
    assert!(
        bad_wb
            .safe_mode_disable_plugin("vendor.cannot-save")
            .is_err()
    );
    assert!(
        !bad_wb
            .settings()
            .disabled_plugins
            .iter()
            .any(|id| id == "vendor.cannot-save"),
        "failed save must roll back in-memory disabled_plugins"
    );

    // Safe Mode uninstall removes third-party plugin on disk and blocks official iris.* plugins.
    assert!(
        app.safe_mode_uninstall_plugin("iris.guides", "missing", false)
            .is_err()
    );
    let installation = inv
        .plugins
        .iter()
        .find(|p| p.plugin_id == "vendor.safe-target")
        .and_then(|p| p.installation_id.as_deref())
        .unwrap();
    assert!(
        app.safe_mode_uninstall_plugin("vendor.safe-target", "expired", true)
            .is_err()
    );
    app.safe_mode_uninstall_plugin("vendor.safe-target", installation, true)
        .expect("safe mode uninstall succeeds");
    assert!(
        !app.plugins()
            .safe_mode_inventory()
            .plugins
            .iter()
            .any(|p| p.plugin_id == "vendor.safe-target")
    );

    app.shutdown_plugins();
}

#[test]
fn custom_workbench_is_window_local_preserves_normal_size_and_tears_down_on_fault() {
    let dir = TempAppDir::new("wave3-custom-wb");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let locations_file = dir.join("locations.json");
    let store_dir = dir.join("store");
    let plugins_dir = dir.join("plugins");
    let media = dir.join("demo.mp4");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::write(&media, b"stub").unwrap();

    let seed = Settings {
        window_frame: WindowFrame::Standard,
        remember_window_size: true,
        window_width: Some(1280.0),
        window_height: Some(800.0),
        ..Settings::default()
    };
    seed.save_to(&settings_file).unwrap();

    let now = Instant::now();
    let host = Arc::new(
        PluginHost::open_in(&plugins_dir, CredentialVault::in_memory(), &[], false).unwrap(),
    );
    let gh = Arc::new(PluginUpdaterHandle::disabled());

    let build_win = |wb: WorkbenchController| {
        let (plugins, _wake) = PluginController::open_shared_window(
            Arc::clone(&host),
            Arc::clone(&gh),
            &wb.settings().disabled_plugins,
            &wb.settings().theme_id,
            now,
        );
        let catalog = test_catalog(
            LocationStore::load_from(&locations_file),
            Store::load_from_dir(&store_dir),
        );
        let playback = PlaybackOrchestrator::new(MockAppSession::new(media.clone()), now);
        AppModel::from_parts(playback, catalog, plugins, wb)
    };

    let startup = StartupWorkbench::from_paths(settings_file.clone(), keymap_file);
    let mut win_a = build_win(startup.workbench);
    let mut win_b = build_win(win_a.clone_workbench_for_secondary_window().workbench);

    let amber_zip = make_workbench_zip(
        "example.amber-dial",
        "Amber Dial",
        "frameless",
        [360, 220],
        true,
        None,
    );
    let cinema_zip = make_workbench_zip(
        "example.deep-cinema",
        "Deep Cinema",
        "standard",
        [1100, 720],
        false,
        None,
    );
    install_plugin_with_grants(
        &mut win_a,
        &dir,
        "example.amber-dial",
        &amber_zip,
        BTreeSet::new(),
    );
    install_plugin_with_grants(
        &mut win_a,
        &dir,
        "example.deep-cinema",
        &cinema_zip,
        BTreeSet::new(),
    );

    // 1. First entry requires host-derived consent prompt.
    let consent_out = win_a
        .select_custom_workbench("example.amber-dial", Some((1280, 800)), None)
        .unwrap();
    assert!(matches!(
        consent_out,
        WorkbenchEnterOutcome::ConsentRequired(ref prompt)
            if !prompt.has_wasm_code && prompt.permissions.is_empty()
    ));
    assert!(win_a.active_custom_workbench().is_none());

    let WorkbenchEnterOutcome::ConsentRequired(prompt) = consent_out else {
        unreachable!()
    };
    let mut stale = prompt.clone();
    stale.content_digest[0] ^= 1;
    let mut replaced = prompt.clone();
    replaced.installation_id.push('x');
    for previous in [stale, replaced] {
        let result = win_a
            .select_custom_workbench("example.amber-dial", Some((1280, 800)), Some(&previous))
            .unwrap();
        assert!(
            matches!(result, WorkbenchEnterOutcome::ConsentRequired(ref fresh) if fresh == &prompt)
        );
        assert!(win_a.active_custom_workbench().is_none());
    }
    // 2. User approves -> enters Amber Dial ONLY in Window A.
    let entered = win_a
        .select_custom_workbench("example.amber-dial", Some((1280, 800)), Some(&prompt))
        .unwrap();
    assert!(matches!(
        entered,
        WorkbenchEnterOutcome::Entered {
            initial_size: Some((360, 220)),
            frame_override: Some(WindowFrame::Frameless),
            ..
        }
    ));
    assert_eq!(win_a.effective_shell_config().frame, WindowFrame::Frameless);
    assert_eq!(win_a.settings().window_frame, WindowFrame::Standard);

    // Sibling window B and sync snapshot MUST NOT inherit Window A's custom workbench!
    let snap = win_a.export_workbench_sync_snapshot();
    let _ = win_b.apply_workbench_sync_snapshot(&snap);
    assert!(win_b.active_custom_workbench().is_none());
    assert_eq!(win_b.effective_shell_config().frame, WindowFrame::Standard);

    // 3. Manual resize inside mini workbench preserves pre_enter_normal_size (1280x800).
    win_a.note_custom_workbench_resized((420, 260));
    assert_eq!(
        win_a
            .active_custom_workbench()
            .unwrap()
            .pre_enter_normal_size,
        Some((1280, 800))
    );

    // 4. Open auxiliary window (max 1 per target_id).
    assert!(matches!(
        win_a.open_auxiliary_window("inspector"),
        AuxiliaryAction::OpenNew { ref target_id, .. } if target_id == "inspector"
    ));
    assert_eq!(
        win_a.open_auxiliary_window("inspector"),
        AuxiliaryAction::FocusExisting {
            target_id: "inspector".into(),
        }
    );

    // 5. Persisting shutdown state while in mini workbench writes 1280x800 (NEVER 360x220!).
    win_a.persist_shutdown_state(Some(WindowStateSnapshot {
        normal_origin: Some((50.0, 50.0)),
        normal_size: Some((360.0, 220.0)),
        maximized: false,
        fullscreen: false,
    }));
    let saved = Settings::load_from(&settings_file);
    assert_eq!(saved.window_width, Some(1280.0));
    assert_eq!(saved.window_height, Some(800.0));

    use iris_core::player::AudioAnalysisMode;
    // The existing workbench does not declare a meter. Simulate an existing session
    // demand directly to check revocation even before the next render.
    win_a.set_audio_analysis_mode(AudioAnalysisMode::Spectrum, false);
    assert_eq!(win_a.playback.session().analysis, AudioAnalysisMode::Off);
    win_a.playback.session_mut().analysis = AudioAnalysisMode::Spectrum;
    // 6. Direct switch to second custom workbench closes previous auxiliary targets and keeps 1280x800!
    let cinema_prompt = win_a
        .workbench_consent_prompt("example.deep-cinema")
        .unwrap();
    let sw2 = win_a
        .select_custom_workbench(
            "example.deep-cinema",
            Some((420, 260)),
            Some(&cinema_prompt),
        )
        .unwrap();
    assert!(matches!(
        sw2,
        WorkbenchEnterOutcome::Entered {
            ref closed_auxiliary,
            ..
        } if closed_auxiliary == &vec!["inspector".to_owned()]
    ));
    assert_eq!(
        win_a
            .active_custom_workbench()
            .unwrap()
            .pre_enter_normal_size,
        Some((1280, 800))
    );

    assert_eq!(win_a.playback.session().analysis, AudioAnalysisMode::Off);
    win_a.playback.session_mut().analysis = AudioAnalysisMode::Levels;
    // 7. Fatal fault fallback exits cleanly, sets non-blocking fault notice, restores 1280x800,
    //    and preserves shared settings edits made while inside the workbench.
    let _ = win_a.workbench_mut().set_theme_id("nord");
    let fault = win_a
        .fallback_custom_workbench_on_fault("render crash")
        .unwrap();
    assert_eq!(win_a.playback.session().analysis, AudioAnalysisMode::Off);
    assert_eq!(fault.restore_normal_size, Some((1280, 800)));
    assert!(fault.fault_notice.is_some());
    assert!(win_a.last_workbench_fault_notice().is_some());
    assert!(win_a.active_custom_workbench().is_none());
    assert_eq!(win_a.settings().theme_id, "nord");
    assert_eq!(win_a.effective_shell_config().frame, WindowFrame::Standard);

    // 8. Re-entering after approval skips consent prompt and manual exit restores 1280x800 cleanly.
    let reenter = win_a
        .select_custom_workbench("example.amber-dial", Some((1280, 800)), None)
        .unwrap();
    assert!(matches!(reenter, WorkbenchEnterOutcome::Entered { .. }));
    let exited = win_a
        .exit_custom_workbench(WorkbenchExitReason::UserExit)
        .unwrap();
    assert_eq!(exited.restore_normal_size, Some((1280, 800)));
    assert!(exited.fault_notice.is_none());

    win_b.shutdown_plugins();
    win_a.shutdown_plugins();
    host.shutdown();
}

#[test]
fn failed_decoration_keeps_the_approved_workbench_without_retrying_the_guest() {
    let dir = TempAppDir::new("failed-decoration");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let id = "vendor.dial";
    // Fail only the optional marks request with an invalid guest response.
    let wasm = fixture_guest(*b"mark", b"{}");
    let zip = make_workbench_zip(id, "Dial", "frameless", [680, 360], false, Some(&wasm));
    install_plugin_with_grants(&mut app, &dir, id, &zip, BTreeSet::new());
    let prompt = app.workbench_consent_prompt(id).unwrap();
    app.select_custom_workbench(id, Some((1024, 768)), Some(&prompt))
        .unwrap();
    let instance = app.active_custom_workbench().unwrap().workbench_instance_id;
    app.request_workbench_region(id, "marks", [240., 240.], 100., &[])
        .unwrap();
    app.poll_plugins_until("decoration failed", |app| {
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == id && matches!(p.status, PluginStatus::Failed(_)))
    });
    let wb = app.active_custom_workbench().unwrap();
    assert_eq!(wb.workbench_instance_id, instance);
    assert!(
        app.plugins()
            .window()
            .workbench_region_nodes(id, "marks")
            .is_empty()
    );
    assert_eq!(app.effective_shell_config().frame, WindowFrame::Frameless);
    assert!(
        app.request_workbench_region(id, "marks", [240., 240.], 100., &[])
            .is_err()
    );
    let exited = app
        .exit_custom_workbench(WorkbenchExitReason::UserExit)
        .unwrap();
    assert_eq!(exited.restore_normal_size, Some((1024, 768)));
    app.shutdown_plugins();
}

fn enable_speed_persistence(app: &mut AppModel<MockAppSession>, settings_file: &std::path::Path) {
    app.workbench.settings.speed = Some(1.0);
    app.settings().save_to(settings_file).unwrap();
    app.workbench.preset_rt = iris_core::preset::PresetRuntime::new(
        app.workbench.settings.clone(),
        Some(settings_file.to_owned()),
        iris_core::write_guard::WriteBlock::None,
    );
}

#[test]
fn shutdown_remembers_user_speed_after_another_media_automates_speed() {
    let dir = TempAppDir::new("user-speed-after-media-switch");
    let (mut app, file, _, _) = build_test_app_model(&dir);
    enable_speed_persistence(&mut app, &file);
    assert!(app.set_speed(1.4).0.error.is_none());
    app.finish_media_open();
    assert!(
        app.apply_plugin_automation_command("vendor.auto-a", "rule", Command::SetSpeed(1.8))
            .0
            .is_applied()
    );
    assert_eq!(app.playback.effective_baseline_speed(), 1.4);
    assert_eq!(app.playback.session().state().speed, 1.8);
    app.persist_shutdown_state(None);
    assert_eq!(Settings::load_from(&file).speed, Some(1.4));
    app.shutdown_plugins();
}

#[test]
fn failed_manual_takeover_keeps_the_hold_and_never_saves_the_boost() {
    use iris_core::keymap::HeldKey;
    use iris_core::settings::HoldSpeedBoostRate;
    let dir = TempAppDir::new("held-baseline");
    let (mut app, file, _, _) = build_test_app_model(&dir);
    enable_speed_persistence(&mut app, &file);
    app.playback.session_mut().state.speed = 1.;
    app.playback.session_mut().state.paused = false;
    let key = HeldKey::from_parts("d", false, false, false, false);
    app.playback
        .on_hold_speed_boost_key_down(key, HoldSpeedBoostRate::Three);
    assert_eq!(app.playback.session().state().speed, 3.);
    app.playback.session_mut().fail_speed_submit = true;
    assert!(app.set_speed(1.7).0.error.is_some());
    assert!(app.playback.is_temporary_speed_boost_active());
    assert_eq!(app.playback.effective_baseline_speed(), 1.);
    assert!(
        !app.playback()
            .ownership()
            .is_manual_takeover(ControlledStateKey::PlaybackSpeed)
    );
    app.playback.session_mut().fail_speed_submit = false;
    assert!(app.playback.on_speed_boost_key_up("d").1.is_none());
    assert_eq!(app.playback.session().state().speed, 1.);
    app.persist_shutdown_state(None);
    assert_eq!(Settings::load_from(&file).speed, Some(1.));
    app.shutdown_plugins();
}

#[test]
fn failed_speed_submission_after_cache_change_preserves_saved_speed() {
    let dir = TempAppDir::new("speed-submit-error");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);
    enable_speed_persistence(&mut app, &settings_file);
    app.playback.session_mut().state.speed = 1.0;
    app.playback.session_mut().fail_speed_submit = true;
    let (outcome, applied, _) =
        app.apply_plugin_automation_command("vendor.auto", "study", Command::SetSpeed(1.75));
    assert_eq!(outcome, AutomationOutcome::Failed);
    assert!(applied.unwrap().error.is_some());
    assert!(!app.playback.is_speed_owned_by_automation());
    assert_eq!(app.playback.session().state().speed, 1.75);
    app.persist_shutdown_state(None);
    assert_eq!(Settings::load_from(&settings_file).speed, Some(1.0));
    app.shutdown_plugins();
}

#[test]
fn ownership_manual_same_value_takeover_conflict_shutdown_and_preset_stream_guard() {
    let dir = TempAppDir::new("wave3-ownership-guard");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    enable_speed_persistence(&mut app, &settings_file);

    // 1. Plugin A automation applies speed 1.5x.
    let (out_a, pb_a, notice_a) =
        app.apply_plugin_automation_command("vendor.auto-a", "anime", Command::SetSpeed(1.5));
    assert_eq!(out_a, AutomationOutcome::Applied);
    assert!(pb_a.is_some());
    assert!(notice_a.is_none());
    assert!(app.playback().ownership().is_speed_owned_by_automation());
    app.playback.session_mut().state.speed = 1.5;

    // 2. Shutdown persistence while automation owns speed MUST NOT overwrite user's 1.0x baseline!
    app.persist_shutdown_state(None);
    assert_eq!(Settings::load_from(&settings_file).speed, Some(1.0));

    // 3. Competing Plugin B tries to set speed 2.0x -> ConflictPending (NO last-writer-wins!).
    let (out_b, pb_b, notice_b) =
        app.apply_plugin_automation_command("vendor.auto-b", "podcast", Command::SetSpeed(2.0));
    assert!(matches!(out_b, AutomationOutcome::ConflictPending { .. }));
    assert!(pb_b.is_none());
    assert!(notice_b.is_some());
    assert_eq!(app.playback.session().state().speed, 1.5);

    let stale = app
        .playback
        .pending_automation_id(ControlledStateKey::PlaybackSpeed)
        .unwrap();
    // 4. User manually selects 1.5x (EXACT same numeric value as automation!) -> manual takeover!
    let (out_manual, wb_manual) = app.set_speed(1.5);
    assert!(out_manual.error.is_none());
    assert!(wb_manual.changed);
    assert!(
        app.playback()
            .ownership()
            .is_manual_takeover(ControlledStateKey::PlaybackSpeed)
    );
    assert!(!app.playback().ownership().is_speed_owned_by_automation());
    assert_eq!(Settings::load_from(&settings_file).speed, Some(1.5));

    // Subsequent automation is suppressed cleanly.
    let (out_suppressed, pb_suppressed, _) =
        app.apply_plugin_automation_command("vendor.auto-a", "anime", Command::SetSpeed(1.75));
    assert_eq!(out_suppressed, AutomationOutcome::IgnoredManualTakeover);
    assert!(pb_suppressed.is_none());

    // Shutdown AFTER manual takeover DOES persist user's 1.5x speed!
    app.persist_shutdown_state(None);
    assert_eq!(Settings::load_from(&settings_file).speed, Some(1.5));

    // 5. A stale decision cannot undo takeover. A fresh conflict can be
    // resolved once, applying the selected command and remembering its author.
    let winner = AutomationOwner::new("vendor.auto-b", "podcast");
    let key = ControlledStateKey::PlaybackSpeed;
    app.resolve_automation_conflict(key, stale, winner.clone())
        .unwrap();
    assert!(app.playback().ownership().is_manual_takeover(key));
    app.finish_media_open();
    app.apply_plugin_automation_command("vendor.auto-a", "anime", Command::SetSpeed(1.5));
    app.apply_plugin_automation_command("vendor.auto-b", "podcast", Command::SetSpeed(2.0));
    app.resolve_automation_conflict(
        key,
        app.playback.pending_automation_id(key).unwrap(),
        winner.clone(),
    )
    .unwrap();
    assert_eq!(app.playback.session().state().speed, 2.0);
    app.finish_media_open();
    assert_eq!(
        app.playback()
            .ownership()
            .preferred_owner(ControlledStateKey::PlaybackSpeed),
        Some(&winner)
    );

    // 6. A peer's playing stream is protected through cancellation and
    // resubmission. Time, pause and a resize do not start a new stream.
    let saved_id = save_stream_preset(&mut app, false);
    let mut peer = preset_peer(&dir, &app);
    peer.playback
        .session_mut()
        .play_plugin_item("iris.webdav", "nas", "first");
    let request = Request::Activate(saved_id.clone());
    let preview = |app: &mut AppModel<MockAppSession>| {
        expect_prompt(app.try_switch_preset_guarded(
            &request,
            None,
            &peer.active_preset_streams(),
            now,
        ))
    };
    let previous = app.settings().active_preset.clone();
    let disabled = app.settings().disabled_plugins.clone();
    let before = preset_files(&dir);
    let commands = peer.playback.session().commands.clone();
    let canceled = preview(&mut app);
    assert_eq!(canceled.affected().len(), 1);
    assert_eq!(canceled.affected()[0].1, "iris.webdav");
    assert!(app.cancel_preset_switch(&canceled));
    let prompt = preview(&mut app);
    assert!(matches!(
        app.confirm_preset_switch(&canceled, None, &peer.active_preset_streams(), now),
        Ok(Guard::Unavailable)
    ));
    assert_eq!(app.settings().active_preset, previous);
    assert_eq!(app.settings().disabled_plugins, disabled);
    assert_eq!(preset_files(&dir), before);
    assert_eq!(peer.playback.session().commands, commands);

    peer.playback.session_mut().state.paused = true;
    peer.playback.session_mut().state.time_pos += 7.0;
    assert!(matches!(
        app.confirm_preset_switch(
            &prompt,
            Some((995., 600.)),
            &peer.active_preset_streams(),
            now
        ),
        Ok(Guard::Switched(_))
    ));
    assert_eq!(app.settings().active_preset, saved_id);
    assert!(matches!(
        app.confirm_preset_switch(&prompt, None, &peer.active_preset_streams(), now),
        Ok(Guard::Unavailable)
    ));
    app.shutdown_plugins();
}

pub(super) fn preset_peer(
    dir: &TempAppDir,
    app: &AppModel<MockAppSession>,
) -> AppModel<MockAppSession> {
    shared_test_window(
        dir,
        app.clone_workbench_for_secondary_window().workbench,
        PlaybackOrchestrator::new(MockAppSession::new(dir.join("peer.mp4")), Instant::now()),
        &app.plugins().shared_host(),
        app.plugins().github_updater_handle().unwrap(),
    )
}

pub(super) fn save_stream_preset(app: &mut AppModel<MockAppSession>, enable: bool) -> String {
    let patch = if enable {
        PluginPatch {
            enable_plugins: vec!["iris.webdav".into()],
            disable_plugins: vec![],
        }
    } else {
        PluginPatch {
            enable_plugins: vec![],
            disable_plugins: vec!["iris.webdav".into(), "vendor.b".into()],
        }
    };
    app.workbench
        .presets
        .save_custom(WorkspacePreset {
            id: "focus-nas".into(),
            name: "Focus NAS".into(),
            description: String::new(),
            origin: iris_core::preset::PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: Some(patch),
            open_source: None,
        })
        .unwrap()
}

fn preset_files(dir: &TempAppDir) -> (Option<Vec<u8>>, Vec<u8>) {
    (
        std::fs::read(dir.join("settings.conf")).ok(),
        std::fs::read(dir.join("presets.json")).unwrap(),
    )
}

fn expect_prompt(result: Result<Guard, String>) -> Arc<PresetSwitchPrompt> {
    match result.unwrap() {
        Guard::NeedsConfirmation(prompt) => prompt,
        other => panic!("expected a stream confirmation, got {other:?}"),
    }
}

#[test]
fn preset_guard_rechecks_both_windows_and_same_plugin_source_changes() {
    let dir = TempAppDir::new("preset-recheck");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    let target = save_stream_preset(&mut app, false);
    let mut peer = preset_peer(&dir, &app);
    app.playback
        .session_mut()
        .play_plugin_item("iris.webdav", "nas", "first");
    let before = preset_files(&dir);
    let commands = app.playback.session().commands.clone();
    let first = expect_prompt(app.try_switch_preset_guarded(
        &Request::Activate(target.clone()),
        None,
        &peer.active_preset_streams(),
        now,
    ));
    assert_eq!(first.affected().len(), 1);
    assert!(!first.changed);
    let mut prompt = Arc::clone(&first);
    for (plugin, source, item) in [
        ("vendor.b", "remote", "second"),
        ("iris.webdav", "nas", "first"),
        ("iris.webdav", "other", "first"),
        ("iris.webdav", "other", "second"),
    ] {
        peer.playback
            .session_mut()
            .play_plugin_item(plugin, source, item);
        let peers = peer.active_preset_streams();
        prompt = expect_prompt(app.confirm_preset_switch(&prompt, None, &peers, now));
        assert!(prompt.changed);
        assert_eq!(prompt.affected().len(), 2);
        assert_ne!(prompt.affected()[0].0, prompt.affected()[1].0);
        assert!(prompt.affected().iter().any(|(_, id)| id == plugin));
        assert!(matches!(
            app.confirm_preset_switch(&first, None, &peers, now),
            Ok(Guard::Unavailable)
        ));
        assert!(!app.cancel_preset_switch(&first));
        assert_eq!(app.settings().active_preset, "default");
        assert_eq!(preset_files(&dir), before);
        assert_eq!(app.playback.session().commands, commands);
    }
    // Only a subset remains. The current receipt may still switch once.
    peer.playback.session_mut().state.ended = true;
    assert!(peer.active_preset_streams().is_empty());
    assert!(matches!(
        app.confirm_preset_switch(&prompt, None, &peer.active_preset_streams(), now),
        Ok(Guard::Switched(_))
    ));
    assert_eq!(app.settings().active_preset, target);
    app.shutdown_plugins();
}

#[test]
fn preset_guard_stops_only_confirmed_peer_loads_after_shared_disable() {
    let dir = TempAppDir::new("preset-peer-stop");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    let pid = "vendor.b";
    install_automation_guest(
        &mut app,
        &dir,
        pid,
        "0.0.1",
        make_dormant_wasm_zip(pid, "ping", &["notifications"]),
    );
    let target = save_stream_preset(&mut app, false);
    let mut paused = preset_peer(&dir, &app);
    let mut replaced = preset_peer(&dir, &app);
    let mut local = preset_peer(&dir, &app);
    for peer in [&mut paused, &mut replaced] {
        peer.poll_plugins_until("peer sees installation", |peer| {
            peer.plugins().plugin_identity(pid).is_some()
        });
    }
    paused.workbench.settings.window_width = Some(901.);
    assert!(local.push_queue_item(QueueItem::new(MediaUri::Local(media), "Local", Kind::Video)));
    let local_uri = local.playback.session().current_media_uri();
    let now = Instant::now();
    app.playback
        .session_mut()
        .play_plugin_item(pid, "songs", "one");
    let initial = expect_prompt(app.try_switch_preset_guarded(
        &Request::Activate(target),
        None,
        &BTreeSet::new(),
        now,
    ));
    paused
        .playback
        .session_mut()
        .play_plugin_item(pid, "songs", "two");
    paused.playback.session_mut().state.paused = true;
    replaced
        .playback
        .session_mut()
        .play_plugin_item(pid, "songs", "three");
    let mut peers = paused.active_preset_streams();
    peers.extend(replaced.active_preset_streams());
    let revised = expect_prompt(app.confirm_preset_switch(&initial, None, &peers, now));
    assert_eq!(revised.affected().len(), 3);
    assert!(app.playback.session().is_loaded() && paused.playback.session().is_loaded());
    let Guard::Switched(switched) = app
        .confirm_preset_switch(&revised, None, &peers, now)
        .unwrap()
    else {
        panic!("confirmed streams should be disabled");
    };
    assert!(!app.playback.session().is_loaded());
    let stops = switched.peer_stops.expect("targeted peer cleanup");
    let committed = preset_files(&dir);
    // A disable requires the committed preference, even with a valid receipt.
    assert!(paused.apply_peer_preset_stops(&stops, now).is_none());
    let snapshot = app.export_workbench_sync_snapshot();
    for peer in [&mut paused, &mut replaced, &mut local] {
        peer.apply_workbench_sync_snapshot(&snapshot);
        peer.poll_plugins_until("shared provider disabled", |peer| {
            peer.plugins()
                .list()
                .iter()
                .any(|p| p.id == pid && !p.enabled)
        });
    }
    assert_eq!(paused.settings().window_width, Some(901.));
    assert!(paused.playback.session().state.paused);
    assert!(paused.playback.session().is_loaded() && replaced.playback.session().is_loaded());
    let (stopped, out) = paused.apply_peer_preset_stops(&stops, now).unwrap();
    assert_eq!(stopped, pid);
    assert!(out.effects.contains(&PluginSideEffect::PlaybackStopped));
    for effect in &out.effects {
        paused.apply_plugin_media_side_effect(effect, now);
    }
    assert!(!paused.playback.session().is_loaded());
    assert!(paused.active_playing_plugin_ids().is_empty());
    assert!(paused.apply_peer_preset_stops(&stops, now).is_none());

    // A delayed delivery may encounter a different item or a new load of the same URI.
    replaced
        .playback
        .session_mut()
        .play_plugin_item(pid, "songs", "four");
    assert!(replaced.apply_peer_preset_stops(&stops, now).is_none());
    replaced
        .playback
        .session_mut()
        .play_plugin_item(pid, "songs", "three");
    replaced.playback.commit_media_open_generation();
    assert!(replaced.apply_peer_preset_stops(&stops, now).is_none());
    assert!(replaced.playback.session().is_loaded());

    assert!(local.apply_peer_preset_stops(&stops, now).is_none());
    assert_eq!(local.playback.session().current_media_uri(), local_uri);
    assert!(local.playback.session().is_loaded());
    assert_eq!(local.catalog().queue().len(), 1);
    assert_eq!(preset_files(&dir), committed);
    app.shutdown_plugins();
}

#[test]
fn preset_guard_rejects_replaced_and_removed_targets_even_when_the_stream_ends() {
    use iris_core::backup::BackupSelection;
    let dir = TempAppDir::new("preset-replacement");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    let id = save_stream_preset(&mut app, false);
    let request = Request::Activate(id.clone());
    app.playback
        .session_mut()
        .play_plugin_item("iris.webdav", "nas", "first");
    let peers = BTreeSet::new();
    let prompt = expect_prompt(app.try_switch_preset_guarded(&request, None, &peers, now));
    let other_dir = TempAppDir::new("preset-import");
    let (mut other, _, _, _) = build_test_app_model(&other_dir);
    assert_eq!(save_stream_preset(&mut other, true), id);
    let selection = BackupSelection {
        settings: false,
        bookmarks: false,
        keymap: false,
        presets: true,
    };
    let bundle = other
        .export_profile_bundle_json("0.0.63", selection)
        .unwrap();
    other.shutdown_plugins();
    let (out, _) = app
        .import_profile_bundle_bytes(bundle.as_bytes(), selection, now)
        .unwrap();
    assert!(out.presets_changed);
    assert_eq!(app.find_preset(&id).unwrap().name, prompt.target_name);
    app.playback.session_mut().state.ended = true;
    let replaced = preset_files(&dir);
    assert!(matches!(
        app.confirm_preset_switch(&prompt, None, &peers, now),
        Ok(Guard::Unavailable)
    ));
    assert_eq!(app.settings().active_preset, "default");
    assert_eq!(preset_files(&dir), replaced);

    assert!(app.workbench.presets.delete_custom(&id).unwrap());
    assert_eq!(save_stream_preset(&mut app, false), id);
    app.playback.session_mut().state.ended = false;
    let prompt = expect_prompt(app.try_switch_preset_guarded(&request, None, &peers, now));
    assert!(app.workbench.presets.delete_custom(&id).unwrap());
    let removed = preset_files(&dir);
    assert!(matches!(
        app.confirm_preset_switch(&prompt, None, &peers, now),
        Ok(Guard::Unavailable)
    ));
    assert_eq!(app.settings().active_preset, "default");
    assert_eq!(preset_files(&dir), removed);
    app.shutdown_plugins();
}

#[test]
fn preset_guard_cancels_copy_save_reapply_and_active_delete_before_writes() {
    let dir = TempAppDir::new("preset-outgoing");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    let peers = BTreeSet::new();
    app.workbench
        .set_plugin_enabled_preference("iris.webdav", false);
    let id = save_stream_preset(&mut app, true);
    app.switch_preset(&id, None, now).unwrap();
    app.playback
        .session_mut()
        .play_plugin_item("iris.webdav", "nas", "first");
    let before = preset_files(&dir);
    let commands = app.playback.session().commands.clone();
    let delete = Request::Delete(id.clone());
    for request in [
        Request::Activate("default".into()),
        Request::Duplicate {
            source_id: "study".into(),
            name: "Copy".into(),
        },
        Request::Save {
            name: "Snapshot".into(),
            description: String::new(),
            scope: iris_core::preset::PresetCaptureScope {
                plugins: false,
                ..Default::default()
            },
        },
        delete.clone(),
    ] {
        let prompt = expect_prompt(app.try_switch_preset_guarded(&request, None, &peers, now));
        assert!(app.cancel_preset_switch(&prompt));
        assert_eq!(app.settings().active_preset, id);
        assert_eq!(app.playback.session().commands, commands);
        assert_eq!(preset_files(&dir), before);
    }
    let prompt = expect_prompt(app.try_switch_preset_guarded(&delete, None, &peers, now));
    assert!(matches!(
        app.confirm_preset_switch(&prompt, None, &peers, now),
        Ok(Guard::Deleted(_))
    ));
    assert_eq!(app.settings().active_preset, "default");
    assert!(app.find_preset(&id).is_none());

    let id = save_stream_preset(&mut app, false);
    app.switch_preset(&id, None, now).unwrap();
    app.workbench
        .set_plugin_enabled_preference("iris.webdav", true);
    let before = preset_files(&dir);
    let prompt = expect_prompt(app.try_switch_preset_guarded(&Request::Reapply, None, &peers, now));
    assert!(app.cancel_preset_switch(&prompt));
    assert_eq!(preset_files(&dir), before);
    // Once the last stream has gone the action is safe to commit.
    let prompt = expect_prompt(app.try_switch_preset_guarded(&Request::Reapply, None, &peers, now));
    app.playback.session_mut().state.ended = true;
    assert!(matches!(
        app.confirm_preset_switch(&prompt, None, &peers, now),
        Ok(Guard::Switched(_))
    ));
    assert!(
        app.settings()
            .disabled_plugins
            .iter()
            .any(|pid| pid == "iris.webdav")
    );
    app.shutdown_plugins();
}

fn install_dormant_guest(
    app: &mut AppModel<MockAppSession>,
    dir: &TempAppDir,
    id: &str,
    zip: Vec<u8>,
) {
    let pkg = dir.join(&format!("{id}.irisplugin"));
    std::fs::write(&pkg, zip).unwrap();
    review_and_approve(app, pkg, "dormant plugin review");
    app.poll_plugins_until("dormant plugin installed", |app| {
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == id && p.status == PluginStatus::Dormant)
    });
}

#[test]
fn waking_a_plugin_before_broadcast_sends_the_current_loop_mode() {
    let dir = TempAppDir::new("wake-playback");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let id = "vendor.loop-reader";
    let badge = r#"{"ok":[{"command":"set_statuses","badges":[{"id":"loop","text":"repeat"}]}]}"#;
    let wat = build_routed_wat(&[(b"peat_all", badge)], r#"{"ok":[]}"#);
    let zip = package_zip(
        id,
        &[Capability::ReadState, Capability::UiStatus],
        &[],
        &[],
        None,
        &wat,
    );
    install_dormant_guest(&mut app, &dir, id, zip);
    app.set_playback_mode(OnEof::RepeatAll);
    app.activate_plugin(id).unwrap();
    app.poll_plugins_until("WindowOpened includes Repeat All", |app| {
        app.plugins
            .window()
            .status_badges()
            .into_iter()
            .any(|(pid, badge)| pid == id && badge.text == "repeat")
    });
    app.shutdown_plugins();
}

#[test]
fn lazy_activation_scoped_pending_intent_delivers_once_and_drops_on_invalidation() {
    let dir = TempAppDir::new("wave3-lazy-intent");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    let wasm_zip = make_dormant_wasm_zip("vendor.lazy-cmd", "ping", &["notifications"]);
    install_dormant_guest(&mut app, &dir, "vendor.lazy-cmd", wasm_zip);

    // 1. Stale digest / TTL / media-change / cancel invalidation drops pending intents silently.
    let info = app
        .plugins()
        .list()
        .iter()
        .find(|p| p.id == "vendor.lazy-cmd")
        .unwrap()
        .clone();
    let installed = info.installed.unwrap();
    let cur_gen = app.plugins().generation();

    // Wrong digest intent -> dropped on poll without delivering.
    app.plugins.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "vendor.lazy-cmd".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: [0xEE; 32],
        generation: cur_gen,
        kind: PendingIntentKind::Command {
            command_id: "ping".into(),
        },
        created_at: now,
    });
    let _ = app.poll_plugins(now);
    assert!(app.plugins().pending_intents().is_empty());

    // Expired TTL intent -> dropped silently.
    app.plugins.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "vendor.lazy-cmd".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: cur_gen,
        kind: PendingIntentKind::Command {
            command_id: "ping".into(),
        },
        created_at: now,
    });
    let _ = app.poll_plugins(now + PENDING_INTENT_TTL);
    assert!(app.plugins().pending_intents().is_empty());

    // Media change drops media-scoped intent immediately.
    app.plugins.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "vendor.lazy-cmd".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: cur_gen,
        kind: PendingIntentKind::SubtitleTranslate {
            params: BeginSubtitleTranslationParams {
                plugin_id: "vendor.lazy-cmd".into(),
                session_id: Id(0),
                media_id: cur_gen.media,
                generation: cur_gen,
                track_id: 2,
                track_revision: 1,
                source_lang: Some("en".into()),
                target_lang: "zh-Hans".into(),
                format: SubtitleFormat::SubRip,
                source_text: "1\n00:00:01,000 --> 00:00:02,000\nHi\n".into(),
                approved_destination: None,
                workbench_instance_id: None,
            },
        },
        created_at: now,
    });
    let _ = app.advance_plugin_media();
    assert!(app.plugins().pending_intents().is_empty());

    // Subtitle track revision bump drops stale pending SubtitleTranslate intent!
    let next_gen = app.plugins().generation();
    app.plugins.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "vendor.lazy-cmd".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: next_gen,
        kind: PendingIntentKind::SubtitleTranslate {
            params: BeginSubtitleTranslationParams {
                plugin_id: "vendor.lazy-cmd".into(),
                session_id: Id(0),
                media_id: next_gen.media,
                generation: next_gen,
                track_id: 2,
                track_revision: 1,
                source_lang: Some("en".into()),
                target_lang: "zh-Hans".into(),
                format: SubtitleFormat::SubRip,
                source_text: "1\n00:00:01,000 --> 00:00:02,000\nHi\n".into(),
                approved_destination: None,
                workbench_instance_id: None,
            },
        },
        created_at: now,
    });
    let _ = app.notify_subtitle_track_reloaded(2);
    assert!(app.plugins().pending_intents().is_empty());

    // 2. Clicking static command on Dormant plugin activates it and delivers AT MOST ONCE on Ready!
    let _ = app.invoke_plugin_command("vendor.lazy-cmd", "ping", now);
    assert_eq!(app.plugins().pending_intents().len(), 1);
    let mut toast_count = 0usize;
    wait_until("lazy command wakes plugin and delivers toast once", || {
        let (out, _) = app.poll_plugins(Instant::now());
        toast_count += out
            .effects
            .iter()
            .filter(|e| matches!(e, crate::plugins::PluginSideEffect::ShowToast { message, .. } if message == "ran"))
            .count();
        toast_count > 0 && app.plugins().window().is_ready("vendor.lazy-cmd")
    });
    assert_eq!(toast_count, 1);
    assert!(app.plugins().pending_intents().is_empty());
    // Subsequent polls never re-deliver the intent.
    let (extra_out, _) = app.poll_plugins(Instant::now());
    assert!(
        !extra_out
            .effects
            .iter()
            .any(|e| matches!(e, crate::plugins::PluginSideEffect::ShowToast { message, .. } if message == "ran"))
    );

    // A ready process is not the same as a second window being attached.
    // The second command must wake only its own window and reuse the guest.
    let (other, _rx) = PluginController::open_shared_window(
        app.plugins().shared_host(),
        Arc::new(PluginUpdaterHandle::disabled()),
        &[],
        "graphite",
        Instant::now(),
    );
    let primary = std::mem::replace(&mut app.plugins, other);
    app.poll_plugins_until("shared catalog ready", |app| {
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.lazy-cmd" && p.status == PluginStatus::Ready)
    });
    assert!(!app.plugins().window().is_ready("vendor.lazy-cmd"));
    let before = app.plugins().host().telemetry().wasm_instantiations;
    let _ = app.invoke_plugin_command("vendor.lazy-cmd", "ping", Instant::now());
    assert_eq!(app.plugins().pending_intents().len(), 1);
    wait_until("second window receives its command", || {
        let (out, _) = app.poll_plugins(Instant::now());
        out.effects.iter().any(|e| matches!(e, crate::plugins::PluginSideEffect::ShowToast {message, ..} if message == "ran"))
    });
    assert!(app.plugins().pending_intents().is_empty());
    assert_eq!(app.plugins().host().telemetry().wasm_instantiations, before);
    app.shutdown_plugins();
    app.plugins = primary;
    app.shutdown_plugins();
}

#[test]
fn dormant_preset_and_dynamic_open_source_trigger_activation_instead_of_deadlocking() {
    use iris_core::preset::PresetOrigin;

    let dir = TempAppDir::new("wave3-dormant-preset-wake");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    // 1. Dynamic-only MediaSource plugin (`sources: []` in manifest, registers `dyn_feed` on Init).
    let set_sources_reply = br#"{"ok":[{"command":"set_sources","sources":[{"id":"dyn_feed","name":"Dynamic Feed"}]}]}"#;
    let dyn_wasm = fixture_guest(*b"init", set_sources_reply);
    let dyn_manifest = serde_json::json!({
        "id": "vendor.dynpreset",
        "name": "DynPreset",
        "version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "entry": "plugin.wasm",
        "permissions": ["media_source"],
        "sources": []
    });
    let buf = wasm_package(&dyn_manifest, &dyn_wasm);
    install_dormant_guest(&mut app, &dir, "vendor.dynpreset", buf);

    let preset_id = app
        .workbench
        .presets
        .save_custom(WorkspacePreset {
            id: "open-dyn-feed".into(),
            name: "Open Dyn Feed".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: None,
            open_source: Some(("vendor.dynpreset".into(), "dyn_feed".into())),
        })
        .unwrap();

    // Switching to the preset must wake the Dormant plugin and open `dyn_feed` once Ready.
    let _ = app.switch_preset(&preset_id, None, now);
    wait_until(
        "dormant open_source plugin activates and opens dyn_feed",
        || {
            let _ = app.poll_plugins(Instant::now());
            let _ = app.reconcile_plugin_presets(None, Instant::now());
            app.plugins().window().is_ready("vendor.dynpreset")
                && matches!(
                    app.catalog().active_source(),
                    crate::plugins::ActiveSource::Plugin(ps)
                        if ps.plugin_id == "vendor.dynpreset" && ps.source_id == "dyn_feed"
                )
        },
    );

    // 2. Dynamic plugin preset (`pending_startup_preset = Some("plugin:vendor.dyn_ps")`)
    //    whose Wasm plugin is Dormant must also trigger activation on `reconcile_plugin_presets`.
    let set_preset_reply = br#"{"ok":[{"command":"set_preset","preset":{"name":"Dynamic Mode","layout":{"theme":"studio"}}}]}"#;
    let ps_wasm = fixture_guest(*b"init", set_preset_reply);
    let ps_manifest = serde_json::json!({
        "id": "vendor.dyn_ps",
        "name": "DynPresetPlugin",
        "version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "entry": "plugin.wasm",
        "permissions": []
    });
    let buf2 = wasm_package(&ps_manifest, &ps_wasm);
    install_dormant_guest(&mut app, &dir, "vendor.dyn_ps", buf2);

    app.workbench.pending_startup_preset = Some("plugin:vendor.dyn_ps".into());
    let _ = app.reconcile_plugin_presets(None, Instant::now());
    wait_until(
        "pending_startup_preset wakes dormant plugin and applies preset",
        || {
            let _ = app.poll_plugins(Instant::now());
            let _ = app.reconcile_plugin_presets(None, Instant::now());
            app.plugins().window().is_ready("vendor.dyn_ps")
                && app.settings().active_preset == "plugin:vendor.dyn_ps"
                && app.settings().theme_id == "studio"
        },
    );

    app.shutdown_plugins();
}

#[test]
fn reconcile_plugin_outcome_releases_automation_ownership_on_disable_and_backup_import() {
    use iris_core::backup::BackupSelection;

    let dir = TempAppDir::new("wave3-auto-release");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    let wasm_zip = make_dormant_wasm_zip("vendor.auto-rel", "ping", &["notifications"]);
    install_automation_guest(&mut app, &dir, "vendor.auto-rel", "0.0.1", wasm_zip);

    // 1. Disabling via backup import must release automation ownership.
    let (out_a, _, _) =
        app.apply_plugin_automation_command("vendor.auto-rel", "rule1", Command::SetSpeed(1.5));
    assert_eq!(out_a, AutomationOutcome::Applied);
    assert!(app.playback().ownership().is_speed_owned_by_automation());

    let bundle = br#"{
        "schema_version": 1,
        "app_version": "0.0.43",
        "sections": {
            "settings_conf": "disabled_plugins = vendor.auto-rel\n"
        }
    }"#;
    let sel = BackupSelection {
        settings: true,
        keymap: false,
        bookmarks: false,
        presets: false,
    };
    let _ = app
        .import_profile_bundle_bytes(bundle, sel, now)
        .expect("import disabling plugin");
    assert!(
        !app.playback().ownership().is_speed_owned_by_automation(),
        "disabling owner via profile import must release automation ownership"
    );

    // 2. Re-enable, re-acquire ownership, and verify `reconcile_plugin_outcome` releases
    //    when a status change marks the owner disabled or absent.
    let _ = app.toggle_plugin_enabled("vendor.auto-rel", true, now);
    app.poll_plugins_until("auto-rel re-enabled", |app| {
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.auto-rel" && p.enabled)
    });
    let (out_b, _, _) =
        app.apply_plugin_automation_command("vendor.auto-rel", "rule1", Command::SetSpeed(1.25));
    assert_eq!(out_b, AutomationOutcome::Applied);
    assert!(app.playback().ownership().is_speed_owned_by_automation());

    let _ = app.toggle_plugin_enabled("vendor.auto-rel", false, now);
    assert!(!app.playback().ownership().is_speed_owned_by_automation());

    // 3. Ownership held by an unknown/uninstalled plugin is also released on `status_changed`.
    let (out_c, _, _) =
        app.apply_plugin_automation_command("vendor.ghost", "rule2", Command::SetSpeed(1.75));
    assert_eq!(out_c, AutomationOutcome::Applied);
    assert!(app.playback().ownership().is_speed_owned_by_automation());
    let mut synthetic = crate::plugins::PluginBatchOutcome {
        status_changed: true,
        ..Default::default()
    };
    app.reconcile_plugin_outcome(&mut synthetic);
    assert!(!app.playback().ownership().is_speed_owned_by_automation());

    app.shutdown_plugins();
}

#[test]
fn subtitle_track_revisions_clear_removed_tracks_and_playback_stopped_in_plugin_controller() {
    use iris_core::player::{SessionEvent, Track, TrackKind};

    let dir = TempAppDir::new("wave3-sub-rev-clear");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    let make_sub = |id: i64, title: &str| Track {
        id,
        kind: TrackKind::Sub,
        title: title.into(),
        lang: "eng".into(),
        codec: "subrip".into(),
        selected: id == 2,
        external: id == 4,
        external_path: None,
        is_text_codec: true,
    };

    app.playback.session_mut().state.tracks = vec![make_sub(2, "Embedded"), make_sub(4, "Sidecar")];
    app.finish_media_open();
    let rev2_initial = app.playback().subtitle_track_revision(2);
    let rev4_initial = app.playback().subtitle_track_revision(4);
    assert_eq!(app.plugins().subtitle_track_revision(2), Some(rev2_initial));
    assert_eq!(app.plugins().subtitle_track_revision(4), Some(rev4_initial));

    // Removing external subtitle track 4 via `TracksChanged` must evict track 4 from
    // `PluginController::subtitle_track_revisions` instead of leaving a stale entry.
    app.playback.session_mut().state.tracks = vec![make_sub(2, "Embedded")];
    let _ = app.process_session_updates(vec![SessionEvent::TracksChanged], false, now);
    let rev2_bumped = app.playback().subtitle_track_revision(2);
    assert!(rev2_bumped > rev2_initial);
    assert_eq!(app.plugins().subtitle_track_revision(2), Some(rev2_bumped));
    assert_eq!(
        app.plugins().subtitle_track_revision(4),
        None,
        "removed subtitle track ID must be cleared from PluginController"
    );

    // `PluginSideEffect::PlaybackStopped` must clear ALL remaining subtitle track revisions
    // in `PluginController` even when `advance_media` did not clear them separately.
    let _ = app.playback.session_mut().stop();
    app.apply_plugin_media_side_effect(&PluginSideEffect::PlaybackStopped, now);
    assert_eq!(
        app.plugins().subtitle_track_revision(2),
        None,
        "PlaybackStopped must clear all subtitle track revisions in PluginController"
    );

    app.shutdown_plugins();
}

#[test]
fn custom_workbench_bar_drag_auto_cancels_on_playback_stopped_and_media_open() {
    let dir = TempAppDir::new("wave3-wb-bar-drag-cancel");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    let zip = make_workbench_zip(
        "vendor.bar-cancel",
        "Bar Cancel",
        "frameless",
        [360, 220],
        false,
        None,
    );
    let pkg = dir.join("vendor.bar-cancel.irisplugin");
    std::fs::write(&pkg, zip).unwrap();
    review_and_approve(&mut app, pkg, "bar-cancel review ready");
    app.poll_plugins_until("bar-cancel ready", |app| {
        app.plugins().window().is_ready("vendor.bar-cancel")
    });

    let prompt = match app
        .select_custom_workbench("vendor.bar-cancel", Some((1280, 720)), None)
        .expect("enter requires consent")
    {
        WorkbenchEnterOutcome::ConsentRequired(p) => *p,
        other => panic!("expected consent prompt, got {other:?}"),
    };
    let entered = app
        .select_custom_workbench("vendor.bar-cancel", Some((1280, 720)), Some(&prompt))
        .expect("enter workbench");
    assert!(matches!(entered, WorkbenchEnterOutcome::Entered { .. }));

    let media_gen = app.plugins().generation().media;
    {
        let wb = app.active_custom_workbench_mut().expect("active workbench");
        assert!(wb.range.press_bar(
            "seek-bar",
            0.4,
            Some(crate::RangeScale::Seek(120.0)),
            media_gen
        ));
        assert!(wb.has_active_drag());
    }

    // `PlaybackStopped` cancels `range` bar drag automatically inside `iris-app`.
    app.apply_plugin_media_side_effect(&PluginSideEffect::PlaybackStopped, now);
    assert!(
        !app.active_custom_workbench()
            .expect("workbench remains open")
            .has_active_drag(),
        "PlaybackStopped must cancel active bar_drag"
    );

    // `finish_media_open` also cancels `range` bar drag automatically.
    {
        let wb = app.active_custom_workbench_mut().expect("active workbench");
        assert!(wb.range.press_bar(
            "volume",
            0.6,
            Some(crate::RangeScale::Volume(100.0)),
            media_gen
        ));
        assert!(wb.range.is_dragging());
    }
    app.finish_media_open();
    assert!(
        !app.active_custom_workbench()
            .expect("workbench remains open")
            .range
            .is_dragging(),
        "finish_media_open must cancel active bar_drag"
    );

    app.shutdown_plugins();
}

#[test]
fn wasm_speed_release_restores_user_speed_before_shutdown() {
    let dir = TempAppDir::new("speed-release");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    enable_speed_persistence(&mut app, &settings_file);

    let wasm_zip = command_guest_zip(
        "vendor.auto-rel",
        "0.0.1",
        "ping",
        &["control_playback", "read_state"],
        iris_api::PLUGIN_API_VERSION,
        serde_json::json!([
            {"id":"study","title":"Study","controls":["playback_speed"],"default_enabled":false},
            {"id":"podcast","title":"Podcast","controls":["playback_speed"],"default_enabled":true}
        ]),
        br#"{"ok":[{"command":"apply_auto_rule","rule_id":"podcast","value":{"command":"set_speed","speed":1.5}}]}"#,
    );
    install_automation_guest(&mut app, &dir, "vendor.auto-rel", "0.0.1", wasm_zip);

    app.playback.session_mut().state.speed = 1.0;
    let _ = app.invoke_plugin_command("vendor.auto-rel", "ping", Instant::now());
    app.poll_plugins_until("plugin speed", |app| {
        app.playback.session().state().speed == 1.5
    });

    assert!(app.playback().ownership().is_speed_owned_by_automation());
    let (installation, digest) = app.plugins().plugin_identity("vendor.auto-rel").unwrap();
    assert_eq!(
        app.playback()
            .ownership()
            .active_owner(ControlledStateKey::PlaybackSpeed),
        Some(
            &AutomationOwner::new("vendor.auto-rel", "podcast")
                .for_installation(installation, digest)
        )
    );
    // Saving during and after the override must preserve the user baseline.
    app.persist_shutdown_state(None);
    assert_eq!(Settings::load_from(&settings_file).speed, Some(1.0));

    let _ = app.toggle_plugin_enabled("vendor.auto-rel", false, now);
    assert!(!app.playback().ownership().is_speed_owned_by_automation());
    app.persist_shutdown_state(None);
    assert_eq!(app.playback.session().state().speed, 1.0);
    let actual = Settings::load_from(&settings_file).speed;
    app.shutdown_plugins();
    assert_eq!(actual, Some(1.0), "saved speed after disabling the plugin");
}

fn install_automation_guest(
    app: &mut AppModel<MockAppSession>,
    dir: &TempAppDir,
    id: &str,
    version: &str,
    zip: Vec<u8>,
) {
    let pkg = dir.join(&format!("{id}.irisplugin"));
    std::fs::write(&pkg, zip).unwrap();
    review_and_approve(app, pkg, "automation review");
    app.poll_plugins_until("automation install", |app| {
        app.plugins().list().iter().any(|p| {
            p.id == id && p.enabled && p.manifest.as_ref().is_some_and(|m| m.version == version)
        })
    });
}

#[test]
fn plain_playback_commands_belong_to_the_plugin_even_with_overlapping_rules() {
    for api_version in ["0.0.3", "0.1.1", iris_api::PLUGIN_API_VERSION] {
        let dir = TempAppDir::new("plain-control");
        let (mut app, _, _, _) = build_test_app_model(&dir);
        let id = "vendor.plain";
        let zip = command_guest_zip(
            id,
            "0.0.1",
            "ping",
            &["control_playback"],
            api_version,
            serde_json::json!([
                {"id":"default","title":"First","controls":["playback_speed"]},
                {"id":"second","title":"Second","controls":["playback_speed"]}
            ]),
            br#"{"ok":[{"command":"set_speed","speed":1.25}]}"#,
        );
        install_automation_guest(&mut app, &dir, id, "0.0.1", zip);
        app.playback.session_mut().state.speed = 1.1;
        let _ = app.invoke_plugin_command(id, "ping", Instant::now());
        app.poll_plugins_until("plain speed", |app| {
            app.playback.session().state().speed == 1.25
        });
        let active = app
            .playback()
            .ownership()
            .active_owner(ControlledStateKey::PlaybackSpeed)
            .unwrap();
        assert_eq!(active.plugin_id, id);
        assert_eq!(active.rule_id, None);
        assert!(active.installation.is_some());
        let _ = app.toggle_plugin_enabled(id, false, Instant::now());
        assert_eq!(app.playback.session().state().speed, 1.1);
        app.shutdown_plugins();
    }
}

#[test]
fn wasm_conflict_commits_winner_and_package_replacement_revokes_old_authority() {
    let dir = TempAppDir::new("replace-rule");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let id = "vendor.speed";
    let key = ControlledStateKey::PlaybackSpeed;
    let zip = command_guest_zip(id, "0.0.1", "ping", &["control_playback"], iris_api::PLUGIN_API_VERSION,
        serde_json::json!([
            {"id":"study","title":"Study","controls":["playback_speed"]},
            {"id":"talk","title":"Talk","controls":["playback_speed"]}
        ]),
        br#"{"ok":[{"command":"apply_auto_rule","rule_id":"study","value":{"command":"set_speed","speed":1.5}},{"command":"apply_auto_rule","rule_id":"talk","value":{"command":"set_speed","speed":2.0}}]}"#);
    install_automation_guest(&mut app, &dir, id, "0.0.1", zip);
    app.playback.session_mut().state.speed = 1.1;
    let _ = app.invoke_plugin_command(id, "ping", Instant::now());
    let mut winner = None;
    wait_until("conflicting rules", || {
        let (batch, _) = app.poll_plugins(Instant::now());
        winner = batch.effects.into_iter().find_map(|e| match e {
            PluginSideEffect::AutomationConflict {
                request,
                challenger,
                ..
            } => Some((request, challenger)),
            _ => None,
        });
        winner.is_some()
    });
    assert_eq!(app.playback.session().state().speed, 1.5);
    let (request, winner) = winner.unwrap();
    app.resolve_automation_conflict(key, request, winner.clone())
        .unwrap();
    assert_eq!(app.playback.session().state().speed, 2.);
    assert_eq!(app.playback().ownership().active_owner(key), Some(&winner));
    assert_eq!(
        app.playback().ownership().preferred_owner(key),
        Some(&winner)
    );
    let zip = command_guest_zip(
        id,
        "0.0.2",
        "ping",
        &["notifications"],
        iris_api::PLUGIN_API_VERSION,
        serde_json::json!([]),
        br#"{"ok":[]}"#,
    );
    install_automation_guest(&mut app, &dir, id, "0.0.2", zip);
    assert_eq!(app.playback().ownership().active_owner(key), None);
    assert_eq!(app.playback().ownership().preferred_owner(key), None);
    assert_eq!(app.playback.session().state().speed, 1.1);
    app.resolve_automation_conflict(key, request, winner)
        .unwrap();
    assert_eq!(app.playback.session().state().speed, 1.1);
    app.shutdown_plugins();
}
