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
use gpui::{App, CursorHideMode, QuitMode};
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
    let app = platform::application()
        .with_assets(assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed);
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
        // Prevent GPUI 0.3.0's default `OnTypingAndAction` from hiding the mouse
        // cursor on playback shortcuts (Space, arrows, etc.); Iris manages
        // fullscreen idle cursor hiding explicitly.
        cx.set_cursor_hide_mode(CursorHideMode::Never);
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

        cx.on_app_quit(|cx| {
            ui::WindowManager::shutdown_all_for_quit(cx);
            // AppKit may terminate without returning from Application::run.
            logging::shutdown();
            async {}
        })
        .detach();

        let initial_window = ui::WindowManager::bootstrap(startup, initial, cx);
        cx.spawn(async move |cx| {
            if let Err(e) = initial_window.await {
                log::error!("opening initial window: {e:#}");
                cx.update(|cx| cx.quit());
                return;
            }
            cx.update(|cx| {
                cx.spawn(async move |cx| {
                    while let Some(paths) = open_rx.next().await {
                        let pending =
                            cx.update(|cx| ui::WindowManager::route_external_open(paths, cx));
                        if let Some(task) = pending {
                            task.await;
                        }
                    }
                })
                .detach();
                #[cfg(target_os = "windows")]
                cx.spawn(async move |cx| {
                    while let Some(request) = instance_rx.next().await {
                        let pending = cx.update(|cx| {
                            if request.ack.send(()).is_ok() {
                                ui::WindowManager::route_external_open(request.paths, cx)
                            } else {
                                None
                            }
                        });
                        if let Some(task) = pending {
                            task.await;
                        }
                    }
                })
                .detach();
            });
        })
        .detach();
        cx.activate(true);
    });
    logging::shutdown();
    ExitCode::SUCCESS
}

/// Runs `f` with a minimal headless `gpui::App` on any test worker thread (no AppKit main-thread
/// or Win32 OLE/WindowServer dependency) so unit tests can exercise `KeyBinding::load` and
/// `cx.platform_info()` without enabling `gpui/test-support`.
#[cfg(test)]
pub(crate) fn with_test_app<R>(f: impl FnOnce(&mut App) -> R) -> R {
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;

    use futures::channel::oneshot;
    use gpui::{
        Action, ActivityGuard, AnyWindowHandle, Application, BackgroundExecutor, ClipboardItem,
        CursorStyle, DummyKeyboardMapper, ForegroundExecutor, Menu, MenuItem, NoopTextSystem,
        OperatingSystem, PathPromptOptions, Platform, PlatformDispatcher, PlatformDisplay,
        PlatformInfo, PlatformKeyboardLayout, PlatformKeyboardMapper, PlatformTarget,
        PlatformTextSystem, PlatformWindow, Priority, RunnableVariant, Task, ThermalState,
        WindowAppearance, WindowParams,
    };

    struct NoopDispatcher;

    impl PlatformDispatcher for NoopDispatcher {
        fn is_main_thread(&self) -> bool {
            true
        }

        fn dispatch(&self, _: RunnableVariant, _: Priority) {}
        fn dispatch_on_main_thread(&self, _: RunnableVariant, _: Priority) {}
        fn dispatch_after(&self, _: Duration, _: RunnableVariant) {}
        fn spawn_realtime(&self, _: Box<dyn FnOnce() + Send>) {}
    }

    struct NoopKeyboardLayout;

    impl PlatformKeyboardLayout for NoopKeyboardLayout {
        fn id(&self) -> &str {
            "iris.test"
        }

        fn name(&self) -> &str {
            "iris.test"
        }
    }

    struct TestStubPlatform;

    impl Platform for TestStubPlatform {
        fn platform_info(&self) -> PlatformInfo {
            PlatformInfo {
                os: if cfg!(target_os = "macos") {
                    OperatingSystem::Mac
                } else if cfg!(target_os = "windows") {
                    OperatingSystem::Windows
                } else {
                    OperatingSystem::Linux
                },
                target: PlatformTarget::Native,
            }
        }

        fn background_executor(&self) -> BackgroundExecutor {
            BackgroundExecutor::new(Arc::new(NoopDispatcher))
        }

        fn foreground_executor(&self) -> ForegroundExecutor {
            ForegroundExecutor::new(Arc::new(NoopDispatcher))
        }

        fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
            Arc::new(NoopTextSystem::new())
        }

        fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
            on_finish_launching();
        }

        fn quit(&self) {}
        fn restart(&self, _: Option<PathBuf>, _: Vec<OsString>) {}
        fn activate(&self, _: bool) {}
        fn hide(&self) {}
        fn hide_other_apps(&self) {}
        fn unhide_other_apps(&self) {}

        fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
            Vec::new()
        }

        fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
            None
        }

        fn on_displays_changed(&self, _: Box<dyn FnMut()>) {}

        fn active_window(&self) -> Option<AnyWindowHandle> {
            None
        }

        fn open_window(
            &self,
            _: AnyWindowHandle,
            _: WindowParams,
        ) -> anyhow::Result<Box<dyn PlatformWindow>> {
            anyhow::bail!("test stub platform does not open windows")
        }

        fn window_appearance(&self) -> WindowAppearance {
            WindowAppearance::Dark
        }

        fn open_url(&self, _: &str) {}
        fn on_open_urls(&self, _: Box<dyn FnMut(Vec<String>)>) {}

        fn register_url_scheme(&self, _: &str) -> Task<anyhow::Result<()>> {
            Task::ready(Ok(()))
        }

        fn prompt_for_paths(
            &self,
            _: PathPromptOptions,
        ) -> oneshot::Receiver<anyhow::Result<Option<Vec<PathBuf>>>> {
            oneshot::channel().1
        }

        fn prompt_for_new_path(
            &self,
            _: &Path,
            _: Option<&str>,
        ) -> oneshot::Receiver<anyhow::Result<Option<PathBuf>>> {
            oneshot::channel().1
        }

        fn can_select_mixed_files_and_dirs(&self) -> bool {
            false
        }

        fn reveal_path(&self, _: &Path) {}
        fn open_with_system(&self, _: &Path) {}
        fn on_quit(&self, _: Box<dyn FnMut() -> bool>) {}
        fn on_reopen(&self, _: Box<dyn FnMut()>) {}
        fn on_system_sleep(&self, _: Box<dyn FnMut()>) {}
        fn on_system_wake(&self, _: Box<dyn FnMut()>) {}
        fn set_menus(&self, _: Vec<Menu>, _: &gpui::Keymap) {}
        fn set_dock_menu(&self, _: Vec<MenuItem>, _: &gpui::Keymap) {}
        fn on_app_menu_action(&self, _: Box<dyn FnMut(&dyn Action)>) {}
        fn on_will_open_app_menu(&self, _: Box<dyn FnMut()>) {}
        fn on_validate_app_menu_command(&self, _: Box<dyn FnMut(&dyn Action) -> bool>) {}

        fn thermal_state(&self) -> ThermalState {
            ThermalState::Nominal
        }

        fn on_thermal_state_change(&self, _: Box<dyn FnMut()>) {}

        fn prevent_idle_sleep(&self, _: &str) -> Task<anyhow::Result<ActivityGuard>> {
            Task::ready(Ok(ActivityGuard::noop()))
        }

        fn app_path(&self) -> anyhow::Result<PathBuf> {
            anyhow::bail!("test stub platform has no app path")
        }

        fn path_for_auxiliary_executable(&self, _: &str) -> anyhow::Result<PathBuf> {
            anyhow::bail!("test stub platform has no auxiliary executable")
        }

        fn set_cursor_style(&self, _: CursorStyle) {}
        fn hide_cursor_until_mouse_moves(&self) {}

        fn is_cursor_visible(&self) -> bool {
            true
        }

        fn should_auto_hide_scrollbars(&self) -> bool {
            false
        }

        fn read_from_clipboard(&self) -> Option<ClipboardItem> {
            None
        }

        fn write_to_clipboard(&self, _: ClipboardItem) {}

        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        fn read_from_primary(&self) -> Option<ClipboardItem> {
            None
        }

        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        fn write_to_primary(&self, _: ClipboardItem) {}

        #[cfg(target_os = "macos")]
        fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
            None
        }

        #[cfg(target_os = "macos")]
        fn write_to_find_pasteboard(&self, _: ClipboardItem) {}

        fn write_credentials(&self, _: &str, _: &str, _: &[u8]) -> Task<anyhow::Result<()>> {
            Task::ready(Ok(()))
        }

        fn read_credentials(&self, _: &str) -> Task<anyhow::Result<Option<(String, Vec<u8>)>>> {
            Task::ready(Ok(None))
        }

        fn delete_credentials(&self, _: &str) -> Task<anyhow::Result<()>> {
            Task::ready(Ok(()))
        }

        fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
            Box::new(NoopKeyboardLayout)
        }

        fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
            Rc::new(DummyKeyboardMapper)
        }

        fn on_keyboard_layout_change(&self, _: Box<dyn FnMut()>) {}
    }

    let handle = Application::with_platform(Rc::new(TestStubPlatform)).run_embedded(|_| {});
    handle.update(f)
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
