//! Iris — mpv-based photo/video player.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod assets;
mod debug;
mod instance;
mod platform;
mod theme;
mod ui;
mod video;

use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use futures::StreamExt;
use gpui::{App, Application};
use iris_app::StartupWorkbench;
use iris_core::locale::{AppLocale, UiLocale, resolve_locale};
use iris_core::{logging, media_uri::MediaUri};

fn cli_help(locale: UiLocale) -> &'static str {
    locale.pick(
        "Iris 照片 / 视频播放器\n用法：iris [--] [本地文件或文件夹…]\n  --version  显示版本\n  --help     显示本说明\n  --check-plugin-runtime  校验内嵌 Wasm 运行时",
        "Iris Photo / Video Player\nUsage: iris [--] [local files or folders...]\n  --version               Show version\n  --help                  Show this help message\n  --check-plugin-runtime  Verify embedded Wasm runtime",
    )
}

enum Invocation {
    Open(Vec<PathBuf>),
    Help,
    Version,
    CheckPluginRuntime,
}

fn parse_args(
    args: impl IntoIterator<Item = OsString>,
    locale: UiLocale,
) -> Result<Invocation, String> {
    let mut args = args.into_iter().peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == "--check-plugin-runtime")
    {
        args.next();
        return if args.next().is_some() {
            Err(locale
                .pick(
                    "--check-plugin-runtime 必须单独使用",
                    "--check-plugin-runtime must be used by itself",
                )
                .into())
        } else {
            Ok(Invocation::CheckPluginRuntime)
        };
    }
    if let Some("--help" | "--version") = args.peek().and_then(|arg| arg.to_str()) {
        let help = args.next().unwrap() == "--help";
        return if args.peek().is_some() {
            Err(locale
                .pick(
                    "--help 和 --version 必须单独使用",
                    "--help and --version must be used by themselves",
                )
                .into())
        } else if help {
            Ok(Invocation::Help)
        } else {
            Ok(Invocation::Version)
        };
    }

    let mut literal = false;
    let mut paths = Vec::new();
    for arg in args {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if arg.is_empty() {
            continue;
        }
        if !literal && arg.as_encoded_bytes().starts_with(b"-") {
            return Err(match locale {
                UiLocale::ZhHans => format!("未知选项 {arg:?}，用 --help 查看用法"),
                UiLocale::En => format!("Unknown option {arg:?}; run with --help for usage"),
            });
        }
        let file_url = arg.to_str().filter(|value| {
            !literal
                && value
                    .as_bytes()
                    .get(..7)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
        });
        let path = if let Some(value) = file_url {
            MediaUri::local_file_uri_path(value)
                .ok_or_else(|| locale.pick("无效的本地文件 URL", "Invalid local file URL"))?
        } else {
            PathBuf::from(arg)
        };
        paths.push(path);
    }
    Ok(Invocation::Open(paths))
}

fn print_cli_line(line: std::fmt::Arguments<'_>) -> ExitCode {
    attach_parent_console(false);
    let mut out = io::stdout().lock();
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            attach_parent_console(true);
            let _ = writeln!(io::stderr(), "Iris: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let cli_locale = resolve_locale(AppLocale::System, platform::system_locale_tag().as_deref());
    let initial = match parse_args(std::env::args_os().skip(1), cli_locale) {
        Ok(Invocation::Open(paths)) => paths,
        Ok(Invocation::Help) => return print_cli_line(format_args!("{}", cli_help(cli_locale))),
        Ok(Invocation::Version) => {
            return print_cli_line(format_args!("Iris {}", env!("CARGO_PKG_VERSION")));
        }
        Ok(Invocation::CheckPluginRuntime) => {
            return match iris_plugin_host::check_embedded_runtime() {
                Ok(receipt) => print_cli_line(format_args!("{receipt}")),
                Err(error) => {
                    attach_parent_console(true);
                    let prefix = cli_locale.pick(
                        "内嵌插件运行时校验失败",
                        "Embedded plugin runtime check failed",
                    );
                    let _ = writeln!(io::stderr(), "Iris: {prefix}: {error:?}");
                    ExitCode::FAILURE
                }
            };
        }
        Err(message) => {
            attach_parent_console(true);
            let _ = writeln!(io::stderr(), "Iris: {message}");
            return ExitCode::FAILURE;
        }
    };

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories,
        };
        // SAFETY: The flag uses the application, System32 and registered user directories.
        if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) } == 0 {
            let error = std::io::Error::last_os_error();
            attach_parent_console(true);
            let prefix = cli_locale.pick(
                "初始化 DLL 搜索路径失败",
                "Failed to initialize DLL search path",
            );
            let _ = writeln!(io::stderr(), "Iris: {prefix}: {error}");
            return ExitCode::FAILURE;
        }
    }
    run(initial, cli_locale)
}

#[cfg(target_os = "windows")]
fn attach_parent_console(stderr: bool) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };

    // SAFETY: This only queries the current process and attaches to its parent's console.
    unsafe {
        let handle = GetStdHandle(if stderr {
            STD_ERROR_HANDLE
        } else {
            STD_OUTPUT_HANDLE
        });
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn attach_parent_console(_: bool) {}

fn run(initial: Vec<PathBuf>, cli_locale: UiLocale) -> ExitCode {
    // This variable makes GPUI draw into an opaque swap chain, which hides
    // the video layer underneath (docs/ARCHITECTURE.md).
    #[cfg(target_os = "windows")]
    // SAFETY: first thing in main, before any other thread exists.
    unsafe {
        std::env::remove_var("GPUI_DISABLE_DIRECT_COMPOSITION")
    };
    #[cfg(target_os = "windows")]
    let (_instance, mut instance_rx) = {
        let (tx, rx) = futures::channel::mpsc::channel::<instance::OpenRequest>(0);
        match instance::claim(&initial, tx) {
            instance::Claim::Primary(guard) => (guard, rx),
            instance::Claim::Forwarded => return ExitCode::SUCCESS,
            instance::Claim::Rejected => {
                attach_parent_console(true);
                let msg = cli_locale.pick(
                    "无法将打开请求交给正在运行的实例",
                    "Failed to forward open request to running instance",
                );
                let _ = writeln!(io::stderr(), "Iris: {msg}");
                return ExitCode::FAILURE;
            }
        }
    };
    logging::init();
    let startup = match StartupWorkbench::load() {
        Ok(startup) => startup,
        Err(e) => {
            // A partially restored profile is unsafe even for key bindings,
            // plugins, automatic updates and the OS recent-document policy.
            log::error!("profile unavailable before startup: {:?}", e.kind());
            attach_parent_console(true);
            let message = cli_locale.pick(
                "无法安全读取配置，已停止启动。请关闭其他 Iris 实例后重试。若仍失败，请保留配置目录和恢复记录。",
                "Iris could not safely load your profile. Close other Iris instances and try again. If the problem persists, keep the profile directory and recovery record intact.",
            );
            let _ = writeln!(io::stderr(), "Iris: {message}");
            platform::show_profile_error(message);
            logging::shutdown();
            return ExitCode::FAILURE;
        }
    };
    // Native file URLs delivered by the application backend (e.g. Finder).
    let (open_tx, mut open_rx) = futures::channel::mpsc::unbounded::<Vec<PathBuf>>();
    let app = Application::new().with_assets(assets::Assets);
    app.on_open_urls(move |urls| {
        let paths: Vec<_> = urls
            .iter()
            .filter_map(|value| MediaUri::local_file_uri_path(value))
            .collect();
        if !paths.is_empty() {
            let _ = open_tx.unbounded_send(paths);
        }
    });
    app.on_reopen(|cx| {
        ui::WindowManager::activate_or_reopen(cx);
    });
    app.run(move |cx: &mut App| {
        if let Err(e) = cx.text_system().add_fonts(vec![
            Cow::Borrowed(include_bytes!(
                "../../../Resources/Fonts/SpaceGrotesk-VariableFont_wght.ttf"
            )),
            Cow::Borrowed(include_bytes!(
                "../../../Resources/Fonts/IBMPlexMono-Regular.ttf"
            )),
            Cow::Borrowed(include_bytes!(
                "../../../Resources/Fonts/IBMPlexMono-Medium.ttf"
            )),
        ]) {
            log::error!("fonts: {e:#}");
        }
        let ui_locale = resolve_locale(
            startup.settings().locale,
            platform::system_locale_tag().as_deref(),
        );
        cx.set_global(theme::ActiveLocale(ui_locale));
        ui::rebind_keys(cx, startup.keymap());
        cx.set_menus(ui::app_menus(ui_locale));
        platform::mark_app_menus_dirty();
        platform::sync_app_menus();
        cx.on_action(|_: &ui::Quit, cx| cx.quit());
        cx.on_action(|_: &ui::HideApp, cx| cx.hide());
        cx.on_action(|_: &ui::NewWindow, cx| {
            ui::WindowManager::spawn_new_empty_window(None, cx);
        });

        let initial_tokens = theme::ThemeTokens::resolve_scaled(
            &startup.settings().theme_id,
            None,
            startup.settings().ui_size,
        );
        cx.set_global(initial_tokens);
        cx.set_global(theme::ThemeFonts::resolve(
            &startup.settings().ui_font,
            &startup.settings().mono_font,
            None,
        ));

        if let Err(e) = ui::WindowManager::bootstrap(startup, initial, cx) {
            log::error!("opening initial window: {e:#}");
            cx.quit();
            return;
        }
        cx.spawn(async move |cx| {
            while let Some(paths) = open_rx.next().await {
                if cx
                    .update(|cx| ui::WindowManager::route_external_open(paths, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        #[cfg(target_os = "windows")]
        cx.spawn(async move |cx| {
            while let Some(request) = instance_rx.next().await {
                let forwarded = cx.update(|cx| {
                    if request.ack.send(()).is_ok() {
                        ui::WindowManager::route_external_open(request.paths, cx);
                    }
                });
                if forwarded.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            ui::WindowManager::shutdown_all_for_quit(cx);
            // AppKit may terminate without returning from Application::run.
            logging::shutdown();
            async {}
        })
        .detach();
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    logging::shutdown();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use gpui::{Bounds, MenuItem, WindowBounds, point, px, size};
    use iris_app::{InitialWindowMode, InitialWindowState};
    use iris_core::locale::UiLocale;
    use iris_core::media_uri::MediaUri;

    use super::ui::{self, window_manager::resolve_window_placement};
    use super::{Invocation, parse_args};

    #[test]
    fn cli_validates_all_options_and_preserves_literal_paths() {
        let parse =
            |args: &[&str]| parse_args(args.iter().copied().map(OsString::from), UiLocale::ZhHans);
        assert!(matches!(parse(&["--help"]), Ok(Invocation::Help)));
        assert!(matches!(
            parse(&["--check-plugin-runtime"]),
            Ok(Invocation::CheckPluginRuntime)
        ));
        assert!(parse(&["--check-plugin-runtime", "clip.mp4"]).is_err());
        assert!(parse(&["--version", "clip.mp4"]).is_err());
        assert!(parse(&["clip.mp4", "--typo"]).is_err());
        assert!(parse(&["file://example.com/share/clip.mp4"]).is_err());
        let path = std::env::temp_dir().join("字幕 #1.srt");
        let url = url::Url::from_file_path(&path).unwrap();
        let Ok(Invocation::Open(paths)) = parse(&[url.as_str(), "--", "-clip.mp4"]) else {
            panic!("expected media paths");
        };
        assert_eq!(paths, [path, PathBuf::from("-clip.mp4")]);
        assert!(parse(&[&format!("{url}?option=x")]).is_err());
        assert!(parse(&[&format!("{url}#fragment")]).is_err());
        assert!(MediaUri::local_file_uri_path("https://example.com/video.mp4").is_none());
        let Ok(Invocation::Open(empty_skipped)) = parse(&[""]) else {
            panic!("empty CLI arg must not fail");
        };
        assert!(empty_skipped.is_empty());
    }

    #[test]
    fn app_menus_match_canonical_action_titles() {
        for locale in [UiLocale::ZhHans, UiLocale::En] {
            let menus = ui::app_menus(locale);
            let menu_names: Vec<String> = menus.iter().map(|m| m.name.to_string()).collect();
            let labels: Vec<String> = menus
                .into_iter()
                .flat_map(|menu| menu.items)
                .filter_map(|item| match item {
                    MenuItem::Action { name, .. } => Some(name.to_string()),
                    _ => None,
                })
                .collect();
            for expected in [
                ui::strings::actions::action_title(locale, "new_window"),
                ui::strings::actions::action_title(locale, "open_file"),
                ui::strings::actions::action_title(locale, "open_settings"),
                ui::strings::actions::action_title(locale, "toggle_loop"),
                ui::strings::actions::action_title(locale, "cycle_playback_mode"),
                ui::strings::actions::action_title(locale, "toggle_fullscreen"),
                ui::strings::chrome::open_stream_label(locale),
                ui::strings::chrome::media_info_label(locale),
                ui::strings::chrome::reset_appearance_label(locale),
            ] {
                assert!(
                    labels.iter().any(|l| l == expected),
                    "missing canonical menu label {expected:?} for {locale:?}"
                );
            }
            if crate::platform::IS_MACOS {
                assert!(menu_names.iter().any(|n| n == locale.pick("编辑", "Edit")));
                assert!(
                    menu_names
                        .iter()
                        .any(|n| n == locale.pick("窗口", "Window"))
                );
                for expected in [
                    locale.pick("隐藏 Iris", "Hide Iris"),
                    locale.pick("关闭窗口", "Close Window"),
                    locale.pick("剪切", "Cut"),
                    locale.pick("拷贝", "Copy"),
                    locale.pick("粘贴", "Paste"),
                    locale.pick("全选", "Select All"),
                    locale.pick("最小化", "Minimize"),
                    locale.pick("缩放", "Zoom"),
                ] {
                    assert!(
                        labels.iter().any(|l| l == expected),
                        "missing macOS menu item {expected:?} for {locale:?}"
                    );
                }
            } else {
                let open_folder = ui::strings::actions::action_title(locale, "open_folder");
                assert!(
                    labels.iter().any(|l| l == open_folder),
                    "missing Windows Open Folder menu item for {locale:?}"
                );
            }
        }
    }

    #[test]
    fn resolve_window_placement_handles_centering_clamping_multimonitor_display_id_and_modes() {
        let primary = (
            1u32,
            Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.))),
        );
        let left_monitor = (
            2u32,
            Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1080.))),
        );
        let right_monitor = (
            3u32,
            Bounds::new(point(px(1920.), px(0.)), size(px(2560.), px(1440.))),
        );
        let small_laptop = (
            1u32,
            Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.))),
        );

        // 1. Default centered on 1920x1080 primary display.
        let (centered, centered_id) = resolve_window_placement(
            InitialWindowState {
                origin: None,
                size: (1280., 800.),
                mode: InitialWindowMode::Windowed,
            },
            &[primary],
            Some(primary),
        );
        assert_eq!(centered_id, Some(1));
        assert_eq!(
            centered,
            WindowBounds::Windowed(Bounds::new(
                point(px(320.), px(140.)),
                size(px(1280.), px(800.))
            ))
        );

        // 2. Small 1280x720 display clamps default 1280x800 size with safe margins.
        let (clamped_small, clamped_id) = resolve_window_placement(
            InitialWindowState {
                origin: None,
                size: (1280., 800.),
                mode: InitialWindowMode::Windowed,
            },
            &[small_laptop],
            Some(small_laptop),
        );
        assert_eq!(clamped_id, Some(1));
        assert_eq!(
            clamped_small,
            WindowBounds::Windowed(Bounds::new(
                point(px(12.), px(24.)),
                size(px(1256.), px(672.))
            ))
        );

        // 3. Multi-monitor restore onto negative-x secondary monitor selects its DisplayId.
        let (restored_left, left_id) = resolve_window_placement(
            InitialWindowState {
                origin: Some((-1700., 120.)),
                size: (1400., 860.),
                mode: InitialWindowMode::Windowed,
            },
            &[primary, left_monitor, right_monitor],
            Some(primary),
        );
        assert_eq!(left_id, Some(2));
        assert_eq!(
            restored_left,
            WindowBounds::Windowed(Bounds::new(
                point(px(-1700.), px(120.)),
                size(px(1400.), px(860.))
            ))
        );

        // 3b. Positive-x secondary monitor also selects its DisplayId.
        let (restored_right, right_id) = resolve_window_placement(
            InitialWindowState {
                origin: Some((2100., 160.)),
                size: (1400., 860.),
                mode: InitialWindowMode::Windowed,
            },
            &[primary, left_monitor, right_monitor],
            Some(primary),
        );
        assert_eq!(right_id, Some(3));
        assert_eq!(
            restored_right,
            WindowBounds::Windowed(Bounds::new(
                point(px(2100.), px(160.)),
                size(px(1400.), px(860.))
            ))
        );

        // 4. Disconnected external monitor falls back to centered on primary with primary DisplayId.
        let (disconnected, disconnected_id) = resolve_window_placement(
            InitialWindowState {
                origin: Some((-1700., 120.)),
                size: (1400., 860.),
                mode: InitialWindowMode::Windowed,
            },
            &[primary],
            Some(primary),
        );
        assert_eq!(disconnected_id, Some(1));
        assert_eq!(
            disconnected,
            WindowBounds::Windowed(Bounds::new(
                point(px(260.), px(110.)),
                size(px(1400.), px(860.))
            ))
        );

        // 5. Maximized and Fullscreen preserve restore bounds inside matching WindowBounds variant,
        //    and clamp slightly-above-top origin so titlebar stays reachable.
        let (maximized, max_id) = resolve_window_placement(
            InitialWindowState {
                origin: Some((100., -6.)),
                size: (1500., 900.),
                mode: InitialWindowMode::Maximized,
            },
            &[primary],
            Some(primary),
        );
        assert_eq!(max_id, Some(1));
        assert_eq!(
            maximized,
            WindowBounds::Maximized(Bounds::new(
                point(px(100.), px(0.)),
                size(px(1500.), px(900.))
            ))
        );

        let (fullscreen, fs_id) = resolve_window_placement(
            InitialWindowState {
                origin: Some((200., 80.)),
                size: (1400., 820.),
                mode: InitialWindowMode::Fullscreen,
            },
            &[primary],
            Some(primary),
        );
        assert_eq!(fs_id, Some(1));
        assert_eq!(
            fullscreen,
            WindowBounds::Fullscreen(Bounds::new(
                point(px(200.), px(80.)),
                size(px(1400.), px(820.))
            ))
        );
    }
}
