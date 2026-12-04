//! Executable authoring examples are exercised as untrusted user packages
//! strictly through the public [`PluginHost`] and [`WindowSession`] facade.
use iris_api::{
    LayoutItem, MediaKind, ThemeMode, Widget,
    v2::{
        HostEvent, Id, Manifest,
        source::{PlaybackSnapshot, TrackSummary},
    },
};
use iris_core::vault::CredentialVault;
use iris_plugin_host::{Notice, PluginHost, PluginStatus, WindowSession};
use std::{
    io::{Cursor, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

const DECLARATIVE_THEME_EXAMPLES: &[&str] =
    &["cinema-ui", "daylight-studio", "nordic-glass", "pot-studio"];

const SVG_ICON_PACK_THEMES: &[&str] = &["daylight-studio", "nordic-glass", "pot-studio"];

const ALL_EXAMPLES: &[&str] = &[
    "cinema-ui",
    "daylight-studio",
    "nordic-glass",
    "pot-studio",
    "watch-stats",
    "virtual-audio",
];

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

fn install_example_package(manager: &mut WindowSession, pkg_path: PathBuf, id: &str) {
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
    let grants = summary
        .unwrap()
        .manifest
        .permissions
        .iter()
        .copied()
        .collect();
    manager.approve_review(review_id, grants, false).unwrap();
    wait(|| {
        let ready = manager.is_ready(id);
        manager.poll();
        ready
            && manager
                .list()
                .iter()
                .any(|p| p.id == id && p.status == PluginStatus::Ready)
    });
}

fn assert_layout_items_have_no_plugin_prefix(items: &[LayoutItem]) {
    for item in items {
        match item {
            LayoutItem::ActionButton {
                action, alt_action, ..
            } => {
                assert!(
                    !action.starts_with("plugin:"),
                    "plugin theme action must not use plugin: prefix: {action}"
                );
                if let Some(alt) = alt_action {
                    assert!(
                        !alt.starts_with("plugin:"),
                        "plugin theme alt_action must not use plugin: prefix: {alt}"
                    );
                }
            }
            LayoutItem::Group { items, .. } => assert_layout_items_have_no_plugin_prefix(items),
            _ => {}
        }
    }
}

fn assert_theme_overrides(name: &str, host: &PluginHost, manager: &WindowSession) {
    assert_eq!(host.control_stores_used(), 0);
    let (theme, chrome) = manager.active_ui_overrides();
    let theme = theme.unwrap_or_else(|| panic!("{name}: expected active UiThemeSpec"));
    let chrome = chrome.unwrap_or_else(|| panic!("{name}: expected active ChromeLayoutSpec"));
    let layout = chrome
        .layout
        .as_ref()
        .unwrap_or_else(|| panic!("{name}: expected declarative chrome.layout"));
    for bar in [
        &layout.titlebar,
        &layout.dock_video,
        &layout.dock_audio,
        &layout.dock_photo,
        &layout.dock_fullscreen,
    ]
    .into_iter()
    .flatten()
    {
        for row in &bar.rows {
            assert_layout_items_have_no_plugin_prefix(row);
        }
    }
    match name {
        "cinema-ui" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert!(layout.dock_video.is_some());
        }
        "daylight-studio" => {
            assert_eq!(theme.mode, Some(ThemeMode::Light));
            assert!(theme.icons.len() >= 10);
            assert!(layout.titlebar.is_some());
            assert!(layout.dock_video.is_some());
            assert!(layout.dock_photo.is_some());
        }
        "nordic-glass" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert_eq!(chrome.hide_titlebar, Some(true));
            assert!(theme.icons.len() >= 10);
            assert!(layout.dock_video.is_some());
            assert!(layout.dock_fullscreen.is_some());
        }
        "pot-studio" => {
            assert_eq!(theme.mode, Some(ThemeMode::Dark));
            assert_eq!(chrome.floating_dock, Some(false));
            assert!(theme.icons.len() >= 10);
            assert_eq!(layout.dock_video.as_ref().unwrap().rows.len(), 2);
        }
        other => panic!("unexpected theme example {other}"),
    }
}

#[test]
fn example_manifests_and_declarative_svg_theme_packages_pass_host_validation() {
    let root_dir = examples_root();
    for name in ALL_EXAMPLES {
        let raw = std::fs::read(root_dir.join(name).join("plugin.json"))
            .unwrap_or_else(|e| panic!("failed to read {name}/plugin.json: {e}"));
        let manifest: Manifest = serde_json::from_slice(&raw)
            .unwrap_or_else(|e| panic!("failed to deserialize {name}/plugin.json: {e}"));
        manifest
            .validate()
            .unwrap_or_else(|e| panic!("manifest.validate() failed for {name}: {e}"));
        assert_eq!(manifest.id, format!("example.{name}"));
        if SVG_ICON_PACK_THEMES.contains(name) {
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

    // Exercise all 4 zero-Wasm declarative themes through full host review & activation
    // (runs Package::from_zip, validation::manifest, validate_safe_svg, and shell_layout).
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
    for name in ALL_EXAMPLES {
        let id = format!("example.{name}");
        let root = TestDir::new(name);

        let host = PluginHost::open_in(&root.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut manager, _) = host.open_window(&[], &format!("plugin:{id}"));
        let pkg_path = input.join(format!("{id}.irisplugin"));
        install_example_package(&mut manager, pkg_path, &id);

        if DECLARATIVE_THEME_EXAMPLES.contains(name) {
            assert_theme_overrides(name, &host, &manager);
        } else if *name == "watch-stats" {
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
                panel.sections.iter().any(|sec| {
                    sec.widgets.iter().any(
                        |w| matches!(w, Widget::Stat { value, .. } if value.contains("3840×2160")),
                    )
                })
            }));
        } else {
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
            let request = manager.resolve(&id, "audio", None, "tone", None).unwrap();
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
            let url = url::Url::parse(&playback.url).unwrap();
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
            let bytes = &response[start..];
            assert_eq!(bytes.len(), 48044);
            assert_eq!(&bytes[..4], b"RIFF");
            assert_eq!(&bytes[8..12], b"WAVE");
            assert!(bytes[44..].iter().any(|b| *b != 0));
            drop(playback);
        }
        manager.shutdown();
        drop(manager);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0);
        assert_eq!(host.wasm_bytes_used(), 0);
    }
}
