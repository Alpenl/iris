//! Executable authoring examples are exercised as untrusted user packages
//! strictly through the public [`PluginHost`] and [`WindowSession`] facade.
use iris_api::{
    MediaKind, OverlayNode, ThemeMode, Widget,
    v2::{
        Capability, HostEvent, Id, Manifest, SidebarTab,
        source::{PlaybackSnapshot, TrackSummary},
    },
};
use iris_core::{player::Command as PlayerCommand, store::AnnotationError, vault::CredentialVault};
use iris_plugin_host::{
    ActionKind, BrowseTarget, EnhancementOutcome, Notice, PluginHost, PluginStatus, ReadyEffect,
    WindowSession,
};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

const DECLARATIVE_THEME_EXAMPLES: &[&str] = &[
    "cinema-ui",
    "daylight-studio",
    "nordic-glass",
    "pot-studio",
    "slate-minimal",
];

const SVG_ICON_PACK_THEMES: &[&str] = &["daylight-studio", "nordic-glass", "pot-studio"];

fn all_examples() -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(examples_root())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("plugin.json").is_file())
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert!(!names.is_empty());
    names
}

/// Valid host icon names mirrored from `crates/iris/src/assets.rs`.
const HOST_ICON_NAMES: &[&str] = &[
    "play",
    "pause",
    "prev",
    "next",
    "star",
    "star-fill",
    "fullscreen",
    "fullscreen-exit",
    "panel-left",
    "panel-right",
    "subtitles",
    "audio",
    "volume",
    "volume-mute",
    "video",
    "photo",
    "fit",
    "plus",
    "minus",
    "settings",
    "folder-open",
    "refresh",
    "repeat",
    "rotate",
    "close",
    "minimize",
    "maximize",
    "check",
    "pin",
    "search",
    "sort",
    "camera",
    "info",
    "more",
    "folder",
    "arrow-up",
    "filmstrip",
    "music",
    "flip-h",
    "aspect",
    "puzzle",
    "command",
    "globe",
    "layers",
    "sliders",
    "bookmark",
    "link",
];

#[track_caller]
fn wait(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("iris-example-{}-{}-{seq}", std::process::id(), tag));
        assert!(!dir.exists(), "fixture root must be new");
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if self.0.starts_with(std::env::temp_dir()) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn examples_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins")
}

fn write_manifest_only_zip(path: &Path, manifest_bytes: &[u8]) {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(manifest_bytes).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    std::fs::write(path, bytes).unwrap();
}

fn install_example_package(manager: &mut WindowSession, pkg_path: PathBuf, id: &str) -> bool {
    let review_id = manager.review_package(pkg_path).unwrap();
    let mut summary = None;
    wait(|| {
        for notice in manager.poll().notices {
            match notice {
                Notice::Review(r) if r.id == review_id => summary = Some(r),
                Notice::Error { code, .. } => panic!("example review failed for {id}: {code:?}"),
                _ => {}
            }
        }
        summary.is_some()
    });
    let summary = summary.unwrap();
    let has_wasm = summary.manifest.entry.is_some();
    let has_workbench = summary.manifest.workbench.is_some();
    let grants = summary.manifest.permissions.iter().copied().collect();
    manager.approve_review(review_id, grants, false).unwrap();
    wait(|| {
        manager.poll();
        manager.list().iter().any(|p| {
            p.id == id
                && p.enabled
                && matches!(
                    p.status,
                    PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
                )
        })
    });
    if manager.has_dynamic_components(id) {
        assert!(!manager.component_active(id));
        assert!(!manager.is_ready(id));
        return has_workbench;
    }
    if has_wasm {
        manager.activate_plugin(id).unwrap();
    }
    wait(|| {
        let ready = manager.is_ready(id);
        manager.poll();
        ready
            && manager
                .list()
                .iter()
                .any(|p| p.id == id && p.status == PluginStatus::Ready)
    });
    has_workbench
}

fn assert_theme_overrides(name: &str, host: &PluginHost, manager: &WindowSession) {
    assert_eq!(host.control_stores_used(), 0);
    let theme = manager
        .active_theme()
        .unwrap_or_else(|| panic!("{name}: expected active UiThemeSpec"));
    assert!(
        theme
            .danger
            .as_deref()
            .is_some_and(iris_api::is_valid_hex_color),
        "{name}: expected valid danger hex color"
    );
    match name {
        "cinema-ui" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert_eq!(theme.danger.as_deref(), Some("#F87171"));
            assert_eq!(theme.dock_bg.as_deref(), Some("#1E1813EB"));
        }
        "daylight-studio" => {
            assert_eq!(theme.mode, Some(ThemeMode::Light));
            assert_eq!(theme.danger.as_deref(), Some("#DC2626"));
            assert!(theme.icons.len() >= 10);
        }
        "nordic-glass" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert_eq!(theme.danger.as_deref(), Some("#F87171"));
            assert_eq!(theme.dock_bg.as_deref(), Some("#131C28E6"));
            assert!(theme.icons.len() >= 10);
        }
        "pot-studio" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert_eq!(theme.danger.as_deref(), Some("#F87171"));
            assert!(theme.icons.len() >= 10);
        }
        "slate-minimal" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert_eq!(theme.danger.as_deref(), Some("#F87171"));
            assert_eq!(theme.line.as_deref(), Some("#00000000"));
            assert_eq!(theme.line_strong.as_deref(), Some("#00000000"));
            assert_eq!(theme.accent_text.as_deref(), Some("#0B0D10"));
            assert_eq!(theme.dock_bg.as_deref(), Some("#101318E6"));
            assert_eq!(theme.corner_radius, Some(0.0));
            let shell = theme
                .shell
                .as_ref()
                .expect("slate-minimal must declare UiShellSpec");
            assert_eq!(shell.hide_dividers, Some(true));
            assert_eq!(shell.dock_margin, Some(0.0));
            let focus = manager.preset_for("example.slate-minimal").expect(
                "slate-minimal declarative preset should be exposed in WindowSession::preset_for",
            );
            assert_eq!(focus.name, "石板无框观影");
            assert_eq!(
                focus.layout.as_ref().and_then(|l| l.theme.as_ref()),
                Some(&iris_api::PresetThemeSpec::SelfTheme),
                "slate-minimal focus preset must declare layout.theme = \"self\""
            );
        }
        other => panic!("unexpected theme example {other}"),
    }
}

fn fetch_loopback_http(url_str: &str) -> Vec<u8> {
    let url = url::Url::parse(url_str).unwrap();
    let authority = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
    let mut socket = TcpStream::connect(&authority).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        socket,
        "GET {} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n",
        url.path()
    )
    .unwrap();
    let mut response = Vec::new();
    socket.take(1 << 20).read_to_end(&mut response).unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200 "));
    let start = response.windows(4).position(|v| v == b"\r\n\r\n").unwrap() + 4;
    response[start..].to_vec()
}

#[test]
fn example_manifests_and_declarative_svg_theme_packages_pass_host_validation() {
    let root_dir = examples_root();
    for name in all_examples().iter().map(String::as_str) {
        let raw = std::fs::read(root_dir.join(name).join("plugin.json"))
            .unwrap_or_else(|e| panic!("failed to read {name}/plugin.json: {e}"));
        let manifest: Manifest = serde_json::from_slice(&raw)
            .unwrap_or_else(|e| panic!("failed to deserialize {name}/plugin.json: {e}"));
        manifest
            .validate()
            .unwrap_or_else(|e| panic!("manifest.validate() failed for {name}: {e}"));
        assert_eq!(manifest.id, format!("example.{name}"));
        assert!(
            iris_core::semver::parse_semver(&manifest.version).is_some(),
            "{name}: manifest.version `{}` must be valid SemVer",
            manifest.version
        );
        assert_eq!(
            manifest.api_version.as_deref(),
            Some(iris_api::PLUGIN_API_VERSION),
            "{name}: manifest.api_version must match PLUGIN_API_VERSION"
        );
        let cargo_toml_path = root_dir.join(name).join("Cargo.toml");
        if cargo_toml_path.is_file() {
            let cargo_toml = std::fs::read_to_string(&cargo_toml_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", cargo_toml_path.display()));
            let pkg_version = cargo_toml
                .lines()
                .find_map(|line| {
                    let line = line.trim();
                    let rest = line.strip_prefix("version")?;
                    let rest = rest.trim_start().strip_prefix('=')?;
                    Some(rest.trim().trim_matches('"').to_owned())
                })
                .unwrap_or_else(|| panic!("{name}: missing explicit version in Cargo.toml"));
            assert_eq!(
                manifest.version, pkg_version,
                "{name}: plugin.json version must match Cargo.toml version"
            );
        }
        if name == "watch-stats" {
            assert_eq!(
                manifest.settings_command_id.as_deref(),
                Some("open_settings")
            );
            assert!(
                manifest
                    .subscribe_events
                    .iter()
                    .any(|ev| ev == "workspace_changed")
            );
            assert!(manifest.permissions.contains(&Capability::UiOverlay));
            assert!(manifest.permissions.contains(&Capability::UiModal));
        }
        if name == "virtual-audio" {
            assert!(manifest.permissions.contains(&Capability::MediaSource));
            assert!(manifest.permissions.contains(&Capability::ControlPlayback));
            assert!(manifest.permissions.contains(&Capability::MediaEnhance));
        }
        if SVG_ICON_PACK_THEMES.contains(&name) {
            let theme = manifest.theme.as_ref().expect("theme spec");
            assert!(
                theme.icons.len() >= 10,
                "{name} should showcase at least 10 custom SVG icon overrides"
            );
            for (icon_key, svg) in &theme.icons {
                assert!(
                    HOST_ICON_NAMES.contains(&icon_key.as_str()),
                    "{name}: unknown host icon key `{icon_key}`"
                );
                assert!(
                    svg.contains("viewBox=\"0 0 24 24\""),
                    "{name}: icon `{icon_key}` must declare viewBox=\"0 0 24 24\""
                );
                assert!(
                    svg.len() <= 16 * 1024,
                    "{name}: icon `{icon_key}` exceeds 16 KiB limit"
                );
            }
        }
    }

    // Exercise all 5 zero-Wasm declarative themes through full host review & activation
    // (runs Package::from_zip, validation::manifest, validate_safe_svg, UiShellSpec, and Minimal).
    for name in DECLARATIVE_THEME_EXAMPLES {
        let id = format!("example.{name}");
        let manifest_bytes = std::fs::read(root_dir.join(name).join("plugin.json")).unwrap();
        let dir = TestDir::new(&format!("decl-{name}"));
        let pkg_path = dir.0.join(format!("{id}.irisplugin"));
        write_manifest_only_zip(&pkg_path, &manifest_bytes);

        let host_dir = dir.0.join("host");
        std::fs::create_dir_all(&host_dir).unwrap();
        let host =
            PluginHost::open_in(&host_dir, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut manager, _) = host.open_window(&[], &format!("plugin:{id}"));
        install_example_package(&mut manager, pkg_path, &id);
        assert_theme_overrides(name, &host, &manager);

        manager.shutdown();
        drop(manager);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0);
        assert_eq!(host.wasm_bytes_used(), 0);
    }
}

#[test]
#[ignore = "build real SDK examples with scripts/test-plugin-v2-examples.py"]
fn user_packages_provide_theme_timer_and_real_random_access_pcm() {
    let input =
        PathBuf::from(std::env::var_os("IRIS_V2_EXAMPLES").expect("example archive directory"));
    for name in all_examples().iter().map(String::as_str) {
        let id = format!("example.{name}");
        let root = TestDir::new(name);

        let host = PluginHost::open_in(&root.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut manager, _) = host.open_window(&[], &format!("plugin:{id}"));
        let pkg_path = input.join(format!("{id}.irisplugin"));
        if install_example_package(&mut manager, pkg_path, &id) {
            assert!(manager.workbenches().iter().any(|(pid, _, _)| *pid == id));
            let bundle = manager.workbench_bundle(&id).expect("installed workbench");
            assert!(bundle.main_view.is_some());
            if name == "playback-desk" {
                assert_eq!(host.control_stores_used(), 0);
                assert!(bundle.auxiliary_views.contains_key("notes"));
                assert!(bundle.derived_scope.has_viewport);
                assert!(
                    bundle
                        .derived_scope
                        .bindings
                        .contains(&iris_api::ViewBinding::PlaybackList)
                );
            }
        } else if DECLARATIVE_THEME_EXAMPLES.contains(&name) {
            assert_theme_overrides(name, &host, &manager);
        } else if matches!(name, "content-reader" | "video-discussion" | "notebook") {
            check_content_package(&host, &mut manager, &id, name);
        } else if name == "watch-stats" {
            use iris_api::v2::{ComponentInput, ComponentOutcome, ComponentValue, WireU64};
            use iris_plugin_host::{ComponentKey, ComponentStatus};
            let installed = manager
                .list()
                .iter()
                .find(|info| info.id == id)
                .unwrap()
                .installed
                .as_ref()
                .unwrap();
            let key = ComponentKey {
                plugin: id.clone(),
                installation: installed.installation_id.clone(),
                digest: installed.digest,
                contribution: "watch_tools".into(),
            };
            let instance = manager.open_workbench_instance().unwrap();
            manager.mount_component(instance, 1, &key).unwrap();
            manager.mount_component(instance, 2, &key).unwrap();
            wait(|| {
                manager.poll();
                !manager.status_badges().is_empty() && !manager.sidebar_panels().is_empty()
            });
            let generation = manager.generation();
            let rich = PlaybackSnapshot {
                media: Some(Id(1)),
                kind: Some(MediaKind::Video),
                position: 30.0,
                duration: 120.0,
                paused: false,
                speed: 1.5,
                tracks: vec![TrackSummary {
                    id: 1,
                    kind: "sub".into(),
                    title: "简体中文".into(),
                    lang: "zh".into(),
                    codec: "ass".into(),
                    selected: true,
                    external: false,
                }],
                video_width: Some(3840),
                video_height: Some(2160),
                hwdec: Some("videotoolbox".into()),
                subs_visible: true,
                ab_start: Some(15.0),
                ab_end: Some(45.0),
                ..Default::default()
            };
            let _ = manager.broadcast(&HostEvent::StateChanged {
                generation,
                snapshot: rich,
            });
            wait(|| {
                manager.poll();
                manager
                    .status_badges()
                    .iter()
                    .any(|(_, b)| b.text.contains("4K") && b.text.contains("A-B"))
            });
            assert!(manager.sidebar_panels().iter().any(|(_, panel)| {
                let has_res = panel.sections.iter().any(|sec| {
                    sec.widgets.iter().any(
                        |w| matches!(w, Widget::Stat { value, .. } if value.contains("3840×2160")),
                    )
                });
                let has_row_badge = panel.sections.iter().any(|sec| {
                    sec.widgets.iter().any(|w| matches!(
                        w,
                        Widget::Row { children, .. }
                            if children.iter().any(|c| matches!(c, Widget::Badge { text, .. } if text == "4K"))
                    ))
                });
                has_res && has_row_badge
            }));

            // Opt-in WorkspaceChanged event updates sidebar with active theme & locale.
            let _ = manager.broadcast(&HostEvent::WorkspaceChanged {
                locale: "zh-CN".into(),
                theme_mode: "dark".into(),
                active_theme_id: "example.slate-minimal".into(),
                fullscreen: false,
                always_on_top: true,
                sidebar_open: true,
                sidebar_mode: SidebarTab::Browse,
            });
            wait(|| {
                manager.poll();
                manager.sidebar_panels().iter().any(|(_, panel)| {
                    panel.sections.iter().any(|sec| {
                        sec.widgets.iter().any(|w| matches!(
                            w,
                            Widget::Stat { label, value, .. }
                                if label == "工作区状态" && value.contains("example.slate-minimal")
                        ))
                    })
                })
            });

            manager
                .invoke_component(1, &key, "reset", ComponentInput::Trigger)
                .unwrap();
            wait(|| {
                manager.poll();
                manager.component_view(1, &key).is_some_and(|v| {
                    v.status == ComponentStatus::Confirmed(ComponentOutcome::Applied)
                })
            });
            let second = manager.component_view(2, &key).unwrap();
            assert_eq!(second.status, ComponentStatus::Ready);
            assert_eq!(
                second.values["watched_ms"],
                ComponentValue::DurationMs(WireU64(0))
            );
            assert!(
                manager
                    .status_badges()
                    .iter()
                    .any(|(_, badge)| badge.text.contains("0 秒"))
            );
            // Toggle vector HUD through a target value, not an unqualified toggle.
            manager
                .invoke_component(
                    2,
                    &key,
                    "toggle_hud",
                    ComponentInput::SetBool {
                        field: "hud_enabled".into(),
                        expected: false,
                        desired: true,
                    },
                )
                .unwrap();
            wait(|| {
                manager.poll();
                let mut has_circle = false;
                let mut has_polyline = false;
                for (_, node) in manager.overlay_nodes() {
                    match node {
                        OverlayNode::Circle { .. } => has_circle = true,
                        OverlayNode::Polyline { .. } => has_polyline = true,
                        _ => {}
                    }
                }
                has_circle && has_polyline
            });

            assert!(manager.component_view(1, &key).unwrap().overlay_accepted);
            manager.close_workbench_instance(instance);
            assert!(manager.component_active(&id));
            assert!(manager.component_view(2, &key).is_none());
            manager.set_component_native(&id, true).unwrap();
            // Pause is only a request until the player confirms it.
            let _ = manager.send_user_event(
                &id,
                HostEvent::Action {
                    id: "pause_toggle".into(),
                    value: None,
                    snapshot: None,
                },
            );
            let mut saw_set_paused = false;
            wait(|| {
                for act in manager.poll().actions {
                    match act.kind {
                        ActionKind::Player(PlayerCommand::SetPaused(true)) => {
                            saw_set_paused = true;
                        }
                        ActionKind::ShowOsd { .. } => panic!("unconfirmed pause"),
                        _ => {}
                    }
                }
                saw_set_paused
            });

            // User-initiated copy_summary -> verifies CopyToClipboard gate passes.
            let _ = manager.send_user_event(
                &id,
                HostEvent::Command {
                    id: "copy_summary".into(),
                    snapshot: None,
                },
            );
            let mut copied_text = None;
            wait(|| {
                for act in manager.poll().actions {
                    if let ActionKind::CopyToClipboard { text } = act.kind {
                        copied_text = Some(text);
                    }
                }
                copied_text.is_some()
            });
            assert!(
                copied_text
                    .as_deref()
                    .is_some_and(|t| t.contains("example.slate-minimal"))
            );

            // settings_command_id -> opens sized settings modal.
            let _ = manager.send_user_event(
                &id,
                HostEvent::Command {
                    id: "open_settings".into(),
                    snapshot: None,
                },
            );
            wait(|| {
                manager.poll();
                manager
                    .active_modal()
                    .is_some_and(|(_, m)| m.id == "watch_stats_settings" && m.width == Some(440.0))
            });

            // Preset v1 lifecycle: manifest preset discovery, user-initiated ActivatePreset,
            // PresetActivated (enables HUD overlay), and PresetDeactivated (clears HUD overlay).
            assert!(
                manager
                    .preset_for(&id)
                    .is_some_and(|spec| spec.name == "观影计时 HUD 模式")
            );
            let _ = manager.send_user_event(
                &id,
                HostEvent::Action {
                    id: "toggle_hud_preset".into(),
                    value: None,
                    snapshot: None,
                },
            );
            let mut saw_activate_preset = false;
            wait(|| {
                for act in manager.poll().actions {
                    if matches!(act.kind, ActionKind::ActivatePreset { active: true }) {
                        saw_activate_preset = true;
                    }
                }
                saw_activate_preset
            });
            manager.set_component_preset(&id, true).unwrap();
            manager.set_component_preset(&id, false).unwrap();
            // Manual HUD preference survives the preset. The native action closes it.
            let _ = manager.send_user_event(
                &id,
                HostEvent::Command {
                    id: "toggle_hud".into(),
                    snapshot: None,
                },
            );
            wait(|| {
                manager.poll();
                manager.overlay_nodes().next().is_none()
            });
            manager.set_component_native(&id, false).unwrap();
            assert!(!manager.component_active(&id));
            assert!(manager.status_badges().is_empty() && manager.sidebar_panels().is_empty());
            let replacement = manager.open_workbench_instance().unwrap();
            let _ = manager.uninstall(&id, false);
            wait(|| {
                manager.poll();
                manager.list().iter().all(|p| p.id != id)
            });
            install_example_package(&mut manager, input.join(format!("{id}.irisplugin")), &id);
            assert!(manager.mount_component(replacement, 3, &key).is_err());
            let installed = manager
                .list()
                .iter()
                .find(|p| p.id == id)
                .unwrap()
                .installed
                .as_ref()
                .unwrap();
            assert_ne!(key.installation, installed.installation_id);
            let mut new_key = key.clone();
            new_key.installation = installed.installation_id.clone();
            manager.mount_component(replacement, 4, &new_key).unwrap();
            wait(|| {
                manager.poll();
                manager.component_view(4, &new_key).is_some_and(|v| {
                    v.status == ComponentStatus::Ready
                        && v.values["hud_enabled"] == ComponentValue::Bool(false)
                        && !v.overlay_accepted
                })
            });
            assert!(
                manager
                    .invoke_component(4, &key, "reset", ComponentInput::Trigger)
                    .is_err()
            );
            manager.close_workbench_instance(replacement);
        } else if name == "virtual-audio" {
            wait(|| {
                manager.poll();
                !manager.sidebar_panels().is_empty()
            });
            assert!(manager.sidebar_panels().iter().any(|(_, panel)| {
                let has_slider = panel.sections.iter().any(|sec| {
                    sec.widgets
                        .iter()
                        .any(|w| matches!(w, Widget::Slider { id, .. } if id == "freq_hz"))
                });
                let has_thumb_item = panel.sections.iter().any(|sec| {
                    sec.widgets.iter().any(|w| {
                        matches!(
                            w,
                            Widget::ListItem {
                                thumbnail: Some(_),
                                ..
                            }
                        )
                    })
                });
                has_slider && has_thumb_item
            }));

            // Browse verifies SourceEntry.badge and SourceEntry.actions.
            let (view, browse_req) = manager
                .browse(
                    &id,
                    BrowseTarget {
                        source: "audio".into(),
                        folder: None,
                        query: None,
                        filters: BTreeMap::new(),
                    },
                )
                .unwrap();
            let mut page = None;
            wait(|| {
                for notice in manager.poll().notices {
                    if let Notice::Page {
                        request, page: p, ..
                    } = notice
                        && request == browse_req
                    {
                        page = Some(p);
                    }
                }
                page.is_some()
            });
            let page = page.unwrap();
            assert_eq!(page.page.entries.len(), 3);
            assert_eq!(page.page.entries[0].badge.as_deref(), Some("PCM 400Hz"));
            assert_eq!(page.page.entries[0].actions.len(), 2);

            let initial = &page.page.entries[0];
            assert_eq!(initial.variants.len(), 2);
            assert_eq!(
                initial.details.as_ref().unwrap().collection.as_deref(),
                Some("听辨练习")
            );
            let next = manager
                .next_page(&id, view, page.page.next_page.as_deref().unwrap())
                .unwrap();
            let mut review = None;
            wait(|| {
                for notice in manager.poll().notices {
                    match notice {
                        Notice::Page { request, page, .. } if request == next => {
                            review = Some(page)
                        }
                        Notice::Error { code, .. } => panic!("lesson continuation: {code:?}"),
                        _ => {}
                    }
                }
                review.is_some()
            });
            let review = review.unwrap();
            assert!(review.append);
            assert_eq!(review.page.revision, page.page.revision);
            assert!(review.page.next_page.is_none());
            assert_eq!(review.page.entries.len(), 1);
            let repeated = &review.page.entries[0];
            assert_ne!(repeated.id, initial.id);
            assert_eq!(repeated.playback_id(), initial.playback_id());
            manager.close_view(&id, view).unwrap();

            // SourceEntryAction verifies OpenSourceEntry and QueueAdd.
            let _ = manager.send_user_event(
                &id,
                HostEvent::SourceEntryAction {
                    source_id: "audio".into(),
                    folder_id: None,
                    entry_id: "tone-a4".into(),
                    action_id: "play_now".into(),
                },
            );
            let mut saw_open_entry = false;
            wait(|| {
                for act in manager.poll().actions {
                    if let ActionKind::OpenSourceEntry {
                        source_id,
                        entry_id,
                        ..
                    } = act.kind
                        && source_id == "audio"
                        && entry_id == "tone-a4"
                    {
                        saw_open_entry = true;
                    }
                }
                saw_open_entry
            });

            let _ = manager.send_user_event(
                &id,
                HostEvent::SourceEntryAction {
                    source_id: "audio".into(),
                    folder_id: None,
                    entry_id: "tone-low".into(),
                    action_id: "queue_next".into(),
                },
            );
            let mut saw_queue_add = false;
            wait(|| {
                for act in manager.poll().actions {
                    if let ActionKind::QueueAdd { items, play_next } = act.kind
                        && play_next
                        && items.len() == 1
                        && items[0].entry_id == "tone-low"
                    {
                        saw_queue_add = true;
                    }
                }
                saw_queue_add
            });

            // Inline Blob subtitle attachment round-trip via WindowSession::execute_enhancement.
            manager.advance_media().unwrap();
            let media_gen = manager.generation();
            let _ = manager.broadcast(&HostEvent::MediaOpened {
                generation: media_gen,
                snapshot: PlaybackSnapshot {
                    media: Some(media_gen.media),
                    kind: Some(MediaKind::Audio),
                    ..Default::default()
                },
            });
            let _ = manager.send_user_event(
                &id,
                HostEvent::Action {
                    id: "attach_caption".into(),
                    value: None,
                    snapshot: None,
                },
            );
            let mut enhance_req = None;
            wait(|| {
                for act in manager.poll().actions {
                    if let ActionKind::Enhancement(req) = act.kind {
                        enhance_req = Some(req);
                    }
                }
                enhance_req.is_some()
            });
            let outcome = manager.execute_enhancement(enhance_req.unwrap(), true, 0, || {
                Err(AnnotationError::InvalidArgument)
            });
            assert!(matches!(outcome, EnhancementOutcome::Queued));
            let mut ready_track = None;
            wait(|| {
                for effect in manager.poll().effects {
                    if let ReadyEffect::Attachment(att) = effect {
                        ready_track = Some(att.into_external_track());
                    }
                }
                ready_track.is_some()
            });
            let track = ready_track.unwrap();
            assert!(!track.is_audio());
            assert_eq!(track.lang(), Some("zh"));
            let vtt_bytes = fetch_loopback_http(track.url());
            let vtt_text = std::str::from_utf8(&vtt_bytes).unwrap();
            assert!(vtt_text.starts_with("WEBVTT"));
            assert!(vtt_text.contains("440 Hz"));
            drop(track);

            // Real RandomAccess WAV PCM streaming through isolated StreamStore.
            manager.advance_media().unwrap();
            let generation = manager.generation();
            let request = manager
                .resolve(
                    &id,
                    "audio",
                    None,
                    repeated.playback_id(),
                    Some("quiet".into()),
                    false,
                )
                .unwrap();
            let mut playback = None;
            wait(|| {
                for notice in manager.poll().notices {
                    match notice {
                        Notice::Playback {
                            ticket,
                            playback: p,
                            ..
                        } => {
                            assert_eq!(ticket.id, request);
                            playback = Some(p);
                        }
                        Notice::Error { code, .. } => panic!("example playback: {code:?}"),
                        _ => {}
                    }
                }
                playback.is_some()
            });
            let playback = playback.unwrap();
            let bytes = fetch_loopback_http(&playback.url);
            assert_eq!(bytes.len(), 48044);
            assert_eq!(&bytes[..4], b"RIFF");
            assert_eq!(&bytes[8..12], b"WAVE");
            assert!(bytes[44..].iter().any(|b| *b != 0));
            assert_eq!(
                playback.default_start,
                Some(iris_api::v2::source::PlaybackStart::Beginning)
            );
            assert_eq!(playback.active_variant.as_deref(), Some("quiet"));
            assert_eq!(
                playback.details.as_ref().unwrap().creator.as_deref(),
                Some("Iris 示例")
            );
            let scoped = manager
                .admit_playback(&id, generation, playback, Ok::<_, ()>)
                .unwrap()
                .unwrap();
            assert!(
                manager
                    .notify_stream_status(&id, Some(request))
                    .notices
                    .is_empty()
            );
            manager
                .announce_media_opened(PlaybackSnapshot {
                    media: Some(generation.media),
                    kind: Some(MediaKind::Audio),
                    duration: 3.0,
                    ..Default::default()
                })
                .unwrap();
            // A backend restoring a variant may confirm the seek while
            // the media-open notification or its full transcript is in flight.
            manager.advance_seek().unwrap();
            wait(|| {
                let report = manager.poll();
                for notice in report.notices {
                    if let Notice::Error { code, .. } = notice {
                        panic!("lesson text: {code:?}")
                    }
                }
                for action in report.actions {
                    if let ActionKind::Enhancement(req) = action.kind {
                        assert!(matches!(
                            manager.execute_enhancement(req, true, 0, || Err(
                                AnnotationError::InvalidArgument
                            )),
                            EnhancementOutcome::Queued
                        ));
                    }
                }
                manager.timed_text_frame(Instant::now()).is_some()
            });
            let now = Instant::now();
            manager.update_overlay_clock(1.6, 1., true, false, 3., now);
            let frame = manager.timed_text_frame(now).unwrap();
            assert_eq!(frame.name, "lesson");
            assert_eq!(frame.rows.len(), 2);
            assert_eq!(frame.anchor(), Some(1));
            assert_eq!(frame.seek_target(1), Some(1.5));
            assert!(frame.rows[1].text.contains("30%"));
            assert_eq!(frame.next, None);
            let key = frame.key;
            assert!(!manager.change_timed_text(key + 1, Some(1)));
            assert!(!manager.change_timed_text(key, None));
            assert!(manager.change_timed_text(key, Some(250)));
            let late = manager.timed_text_frame(now).unwrap();
            assert_eq!(late.anchor(), Some(0));
            assert_eq!(late.seek_target(1), Some(1.75));
            assert_eq!(late.seek_target(2), None);
            assert!(manager.change_timed_text(key, Some(-500)));
            manager.update_overlay_clock(1., 2., false, false, 3., now);
            let early = manager.timed_text_frame(now).unwrap();
            assert_eq!(early.seek_target(0), Some(0.));
            assert_eq!(early.seek_target(1), Some(1.25));
            assert_eq!(early.next, Some(Duration::from_millis(125)));
            let later = now + Duration::from_millis(125);
            assert_eq!(manager.timed_text_frame(later).unwrap().anchor(), Some(1));
            manager.update_overlay_clock(1., 2., false, true, 3., later);
            let stalled = manager
                .timed_text_frame(later + Duration::from_secs(5))
                .unwrap();
            assert_eq!((stalled.anchor(), stalled.next), (Some(0), None));
            manager.advance_seek().unwrap();
            manager.update_overlay_clock(1.75, 1., true, false, 3., later);
            let landed = manager.timed_text_frame(later).unwrap();
            assert_eq!(
                (landed.key, landed.anchor(), landed.offset_ms),
                (key, Some(1), -250)
            );
            assert!(manager.change_timed_text(key, Some(i64::MAX)));
            assert_eq!(manager.timed_text_frame(now).unwrap().offset_ms, 60_000);
            manager.advance_media().unwrap();
            assert!(manager.timed_text_frame(now).is_none());
            assert!(!manager.change_timed_text(key, Some(100)));
            drop(scoped);
        }
        manager.shutdown();
        drop(manager);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0);
        assert_eq!(host.wasm_bytes_used(), 0);
    }
}

/// Exercise actual guest serialization, actor admission and ordered delivery.
/// In particular a typed editor submission must make the round trip, including
/// a private storage task completion in the notebook guest.
fn check_content_package(host: &PluginHost, manager: &mut WindowSession, pid: &str, name: &str) {
    use iris_api::{
        content::{CollectionReason, ContentInput, ContentOutcome, ContentTarget},
        v2::WireU64,
    };
    let (list, action, initial) = match name {
        "content-reader" => ("posts", "publish", 2),
        "video-discussion" => ("comments", "send", 2),
        "notebook" => ("notes", "save", 0),
        _ => unreachable!(),
    };
    let poll = |manager: &mut WindowSession| {
        for notice in manager.poll().notices {
            if let Notice::Error { code, .. } = notice {
                panic!("{name}: unexpected error {code:?}");
            }
        }
    };
    wait(|| {
        poll(manager);
        manager.collection(pid, None, list).is_some()
    });
    let open_notebook =
        |manager: &mut WindowSession| {
            let generation = manager.generation();
            manager.broadcast(&HostEvent::StateChanged {
                generation,
                snapshot: PlaybackSnapshot {
                    media: Some(generation.media),
                    kind: Some(MediaKind::Video),
                    position: 13.25,
                    paused: true,
                    duration: 120.0,
                    uri: Some("file:///iris-content-fixture.mp4".into()),
                    ..Default::default()
                },
            });
            wait(|| {
                poll(manager);
                manager.sidebar_panels().iter().any(|(_, panel)| {
                    panel.sections.iter().flat_map(|s| &s.widgets).any(
                        |w| matches!(w, Widget::Button {action_id, ..} if action_id == "reload"),
                    )
                })
            });
        };
    if name == "notebook" {
        open_notebook(manager);
    }
    let read = |manager: &mut WindowSession, reason: CollectionReason, count: usize| {
        wait(|| {
            poll(manager);
            manager
                .collection(pid, None, list)
                .is_some_and(|v| match reason {
                    CollectionReason::After => v.after && v.needed.is_none(),
                    CollectionReason::Before => v.before && v.needed.is_none(),
                    _ => v.needed == Some(reason),
                })
        });
        let view = manager.collection(pid, None, list).unwrap();
        assert!(manager.request_collection(pid, &view, reason, None));
        wait(|| {
            poll(manager);
            manager.collection(pid, None, list).is_some_and(|v| {
                assert!(v.failed.is_none(), "{name} read failed");
                v.pending.is_none() && v.rows().len() == count
            })
        });
    };
    read(manager, CollectionReason::Initial, initial);
    let draft_key = manager
        .sidebar_panels()
        .iter()
        .flat_map(|(_, panel)| &panel.sections)
        .flat_map(|s| &s.widgets)
        .find_map(|w| match w {
            Widget::TextArea { draft_key, .. } => Some(draft_key.clone()),
            _ => None,
        })
        .expect("example provides an editor");
    if name == "notebook" {
        // Two paused seeks can both finish inside a single 200 ms Tick window.
        // Only the opt-in Seeked events carry these confirmed positions.
        for position in [18.25, 23.25] {
            manager.advance_seek().unwrap();
            manager.broadcast(&HostEvent::Seeked {
                generation: manager.generation(),
                position,
            });
        }
    }
    let invocation = manager
        .send_content_action(
            pid,
            &manager.content_owner(pid).unwrap(),
            ContentTarget::Editor {
                id: "editor".into(),
                draft_key,
                modal_id: None,
            },
            action.into(),
            Some(ContentInput {
                text: "示例输入 🌄".into(),
                revision: WireU64(1),
                attachments: vec![],
            }),
            None,
        )
        .unwrap();
    wait(|| {
        poll(manager);
        manager.take_content_results().iter().any(|receipt| {
            assert_eq!(
                receipt.outcome,
                ContentOutcome::Confirmed,
                "{name}: {:?}",
                receipt.message
            );
            receipt.invocation_id == invocation
        })
    });
    read(manager, CollectionReason::Refresh, initial + 1);
    let view = manager.collection(pid, None, list).unwrap();
    let added = view.rows().last().unwrap();
    assert!(added.widgets.iter().any(
        |widget| matches!(widget,Widget::RichText { content,.. } if match content {
            iris_api::content::TextContent::Plain { text } => text == "示例输入 🌄",
            _ => content.spans().any(|s| s.text.contains("示例输入 🌄")),
        })
    ));
    if name == "content-reader" {
        // Cross the 256-row retention limit, request a discarded page, then
        // change sort order. The retired mount must not accept any more reads.
        for (action, first) in [("switch", 0), ("sort", 999)] {
            let old = manager.collection(pid, None, list).unwrap();
            manager.send_user_event(
                pid,
                HostEvent::Action {
                    id: action.into(),
                    value: None,
                    snapshot: None,
                },
            );
            read(manager, CollectionReason::Initial, 24);
            assert!(!manager.request_collection(pid, &old, CollectionReason::After, None));
            let key = |index: usize| {
                let n = if first == 0 { index } else { first - index };
                format!("sample-{n}")
            };
            for page in 2..=12 {
                read(manager, CollectionReason::After, (page * 24).min(256));
            }
            let paged = manager.collection(pid, None, list).unwrap();
            assert_eq!(paged.row(0).unwrap().key, key(32));
            assert_eq!(paged.row(255).unwrap().key, key(287));
            assert!(paged.before && paged.after);
            read(manager, CollectionReason::Before, 256);
            let back = manager.collection(pid, None, list).unwrap();
            assert_eq!(back.row(0).unwrap().key, key(8));
            assert_eq!(back.row(255).unwrap().key, key(263));
            assert!(back.before && back.after);
        }
    }
    if name == "notebook" {
        assert!(added.widgets.iter().any(|widget| {
            matches!(widget, Widget::RichText { content, .. } if content.spans().any(|span|
                span.action == Some(iris_api::content::TextAction::Seek { seconds: 23.25 })))
        }));
        // Another window has a fresh guest session. It can find the saved
        // note only through the plugin-private state API.
        let (mut reopened, _wake) = host.open_window(&[], "");
        reopened.activate_plugin(pid).unwrap();
        wait(|| {
            poll(&mut reopened);
            reopened.collection(pid, None, list).is_some()
        });
        open_notebook(&mut reopened);
        read(&mut reopened, CollectionReason::Initial, 1);
        assert_eq!(
            reopened.collection(pid, None, list).unwrap().row(0),
            Some(added)
        );
        reopened.shutdown();
    }
}
