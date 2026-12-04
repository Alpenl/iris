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
use gpui::{
    App, AppContext as _, Application, Bounds, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, px, size,
};
use iris_app::StartupWorkbench;
use iris_core::locale::{AppLocale, UiLocale, resolve_locale};
use iris_core::{logging, media_uri::MediaUri, player::Session};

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

fn run(initial: Vec<PathBuf>, _cli_locale: UiLocale) -> ExitCode {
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
                let msg = _cli_locale.pick(
                    "无法将打开请求交给正在运行的实例",
                    "Failed to forward open request to running instance",
                );
                let _ = writeln!(io::stderr(), "Iris: {msg}");
                return ExitCode::FAILURE;
            }
        }
    };
    logging::init();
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
        let startup = StartupWorkbench::load();
        let ui_locale = resolve_locale(
            startup.settings().locale,
            platform::system_locale_tag().as_deref(),
        );
        cx.set_global(theme::ActiveLocale(ui_locale));
        ui::rebind_keys(cx, startup.keymap());
        cx.set_menus(ui::app_menus(ui_locale));
        cx.on_action(|_: &ui::Quit, cx| cx.quit());

        let session = match Session::new() {
            Ok(m) => m,
            Err(e) => {
                log::error!("player initialization: {e:#}");
                cx.quit();
                return;
            }
        };

        let plugin_host =
            iris_plugin_host::PluginHost::open_default(&startup.settings().disabled_plugins);
        cx.set_global(theme::ThemeTokens::resolve_scaled(
            &startup.settings().theme_id,
            None,
            startup.settings().ui_font_scale,
        ));
        cx.set_global(theme::ThemeFonts::resolve(
            &startup.settings().ui_font,
            &startup.settings().mono_font,
            None,
        ));

        let (win_w, win_h) = startup.initial_window_size();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(win_w), px(win_h)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Iris".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(480.), px(300.))),
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        };
        let window = match cx.open_window(options, move |window, cx| {
            cx.new(|cx| ui::IrisWindow::new(session, plugin_host, startup, initial, window, cx))
        }) {
            Ok(window) => window,
            Err(e) => {
                log::error!("opening window: {e:#}");
                cx.quit();
                return;
            }
        };
        cx.spawn(async move |cx| {
            while let Some(paths) = open_rx.next().await {
                let opened = window.update(cx, |this, window, cx| {
                    window.activate_window();
                    this.open_paths(paths, cx);
                });
                if opened.is_err() {
                    break;
                }
            }
        })
        .detach();
        #[cfg(target_os = "windows")]
        cx.spawn(async move |cx| {
            while let Some(request) = instance_rx.next().await {
                let opened = window.update(cx, |this, window, cx| {
                    if request.ack.send(()).is_ok() {
                        window.activate_window();
                        this.open_paths(request.paths, cx);
                    }
                });
                if opened.is_err() {
                    break;
                }
            }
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

    use gpui::MenuItem;
    use iris_core::locale::UiLocale;
    use iris_core::media_uri::MediaUri;

    use super::{Invocation, parse_args, ui};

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
            let labels: Vec<String> = ui::app_menus(locale)
                .into_iter()
                .flat_map(|menu| menu.items)
                .filter_map(|item| match item {
                    MenuItem::Action { name, .. } => Some(name.to_string()),
                    _ => None,
                })
                .collect();
            for expected in [
                ui::strings::actions::action_title(locale, "open_file"),
                ui::strings::actions::action_title(locale, "open_settings"),
                ui::strings::actions::action_title(locale, "cycle_preset"),
                ui::strings::actions::action_title(locale, "toggle_loop"),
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
        }
    }
}
