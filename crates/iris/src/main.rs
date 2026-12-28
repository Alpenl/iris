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
use iris_api::workbench_view::DerivedWorkbenchScope;
use iris_app::StartupWorkbench;
use iris_core::locale::{AppLocale, UiLocale, resolve_locale};
use iris_core::safe_mode::{
    LaunchMode, SafeModeReason, StartupDecision, StartupHealthStore, current_unix_ms,
    resolve_launch_mode,
};
use iris_core::{logging, media_uri::MediaUri};
use iris_plugin_host::ArchiveCheckReport;
use ui::startup::{self, Notice};

fn cli_help(locale: UiLocale) -> &'static str {
    locale.pick(
        "Iris 照片 / 视频播放器\n用法：iris [--safe-mode] [--] [本地文件或文件夹…]\n  --safe-mode                    以安全模式启动（跳过全部插件与工作台）\n  --version                      显示版本\n  --help                         显示本说明\n  --check-plugin-runtime         校验内嵌 Wasm 运行时\n  --check-plugin-archive <路径>  离线校验 .irisplugin 插件包并输出 JSON",
        "Iris Photo / Video Player\nUsage: iris [--safe-mode] [--] [local files or folders...]\n  --safe-mode                     Launch in Safe Mode (skip all plugins and workbenches)\n  --version                       Show version\n  --help                          Show this help message\n  --check-plugin-runtime          Verify embedded Wasm runtime\n  --check-plugin-archive <path>   Validate a .irisplugin archive offline and print JSON",
    )
}

enum Invocation {
    Open {
        paths: Vec<PathBuf>,
        safe_mode: bool,
    },
    Help,
    Version,
    CheckPluginRuntime,
    CheckPluginArchive {
        path: PathBuf,
        allow_official: bool,
    },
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
    if args
        .peek()
        .is_some_and(|arg| arg == "--check-plugin-archive")
    {
        args.next();
        let mut allow_official = false;
        let mut archive_path: Option<PathBuf> = None;
        for arg in args {
            if arg == "--allow-official" && !allow_official {
                allow_official = true;
            } else if archive_path.is_none() {
                if arg.is_empty() {
                    return Err(locale
                        .pick(
                            "--check-plugin-archive 插件包路径不能为空",
                            "--check-plugin-archive path cannot be empty",
                        )
                        .into());
                }
                if arg.to_str().is_some_and(|s| s.starts_with('-')) {
                    return Err(locale
                        .pick(
                            "--check-plugin-archive 必须单独使用",
                            "--check-plugin-archive must be used with a single archive path",
                        )
                        .into());
                }
                archive_path = Some(PathBuf::from(arg));
            } else {
                return Err(locale
                    .pick(
                        "--check-plugin-archive 必须单独使用",
                        "--check-plugin-archive must be used with a single archive path",
                    )
                    .into());
            }
        }
        let Some(path) = archive_path else {
            return Err(locale
                .pick(
                    "--check-plugin-archive 需要指定插件包路径",
                    "--check-plugin-archive requires an archive path",
                )
                .into());
        };
        return Ok(Invocation::CheckPluginArchive {
            path,
            allow_official,
        });
    }
    if let Some("--help" | "--version") = args.peek().and_then(|arg| arg.to_str()) {
        let help = args.next().is_some_and(|arg| arg == "--help");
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
    let mut safe_mode = false;
    let mut paths = Vec::new();
    for arg in args {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal && arg == "--safe-mode" {
            safe_mode = true;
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
    Ok(Invocation::Open { paths, safe_mode })
}

fn push_json_str(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_json_opt_str(out: &mut String, value: Option<&str>) {
    match value {
        Some(text) => push_json_str(out, text),
        None => out.push_str("null"),
    }
}

fn push_json_str_list<'a>(out: &mut String, items: impl IntoIterator<Item = &'a str>) {
    out.push('[');
    for (idx, item) in items.into_iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_str(out, item);
    }
    out.push(']');
}

fn push_derived_scope_json(out: &mut String, scope: &DerivedWorkbenchScope) {
    use std::fmt::Write as _;

    out.push_str("{\"bindings\":");
    push_json_str_list(out, scope.bindings.iter().map(|b| b.as_str()));
    out.push_str(",\"actions\":");
    push_json_str_list(out, scope.actions.iter().map(|a| a.as_str()));
    out.push_str(",\"auxiliary_targets\":");
    push_json_str_list(out, scope.auxiliary_targets.iter().map(String::as_str));
    out.push_str(",\"region_ids\":");
    push_json_str_list(out, scope.region_ids.iter().map(String::as_str));
    out.push_str(",\"slot_accepts\":");
    push_json_str_list(out, scope.slot_accepts.iter().map(String::as_str));
    let _ = write!(
        out,
        ",\"has_viewport\":{},\"node_count\":{}}}",
        scope.has_viewport, scope.node_count
    );
}

fn format_archive_check_report_json(report: &ArchiveCheckReport) -> String {
    let mut out = String::with_capacity(256);
    out.push_str("{\"ok\":");
    out.push_str(if report.valid { "true" } else { "false" });
    out.push_str(",\"api_version\":");
    push_json_str(&mut out, iris_api::PLUGIN_API_VERSION);
    out.push_str(",\"plugin_id\":");
    push_json_opt_str(&mut out, report.plugin_id.as_deref());
    out.push_str(",\"version\":");
    push_json_opt_str(&mut out, report.version.as_deref());
    out.push_str(",\"content_digest\":");
    let digest_hex = report
        .content_digest
        .as_ref()
        .map(assets::format_digest_hex);
    push_json_opt_str(&mut out, digest_hex.as_deref());
    if report.valid {
        out.push_str(",\"derived_scope\":");
        match report.derived_scope.as_ref() {
            Some(scope) => push_derived_scope_json(&mut out, scope),
            None => out.push_str("null"),
        }
    } else {
        out.push_str(",\"error_code\":");
        let code_str = report.error_code.map(|code| format!("{code:?}"));
        push_json_opt_str(&mut out, code_str.as_deref());
        out.push_str(",\"diagnostics\":[");
        for (idx, diag) in report.diagnostics.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("{\"file\":");
            push_json_str(&mut out, &diag.file);
            out.push_str(",\"path\":");
            push_json_str(&mut out, &diag.path);
            out.push_str(",\"field\":");
            push_json_str(&mut out, &diag.path);
            out.push_str(",\"code\":");
            push_json_str(&mut out, diag.code);
            out.push_str(",\"message\":");
            push_json_str(&mut out, &diag.message);
            out.push_str(",\"reason\":");
            push_json_str(&mut out, &diag.message);
            out.push_str(",\"hint\":\"\"}");
        }
        out.push(']');
    }
    out.push('}');
    out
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
    let (initial, cli_safe_mode) = match parse_args(std::env::args_os().skip(1), cli_locale) {
        Ok(Invocation::Open { paths, safe_mode }) => (paths, safe_mode),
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
        Ok(Invocation::CheckPluginArchive {
            path,
            allow_official,
        }) => {
            let report = iris_plugin_host::check_archive_path_with_options(&path, allow_official);
            let json = format_archive_check_report_json(&report);
            let printed = print_cli_line(format_args!("{json}"));
            return if report.valid {
                printed
            } else {
                ExitCode::FAILURE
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
    run(initial, cli_safe_mode, cli_locale)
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

#[cfg(target_os = "windows")]
type WindowsInstanceState = (
    instance::Guard,
    futures::channel::mpsc::Receiver<instance::OpenRequest>,
);

#[cfg(target_os = "windows")]
fn claim_windows_instance(
    initial: &[PathBuf],
    explicit_safe_mode: bool,
    cli_locale: UiLocale,
) -> Result<WindowsInstanceState, ExitCode> {
    let (tx, rx) = futures::channel::mpsc::channel::<instance::OpenRequest>(0);
    match instance::claim_with_mode(initial, tx, explicit_safe_mode) {
        instance::InstanceOutcome::Primary(guard) => Ok((guard, rx)),
        instance::InstanceOutcome::Forwarded => Err(ExitCode::SUCCESS),
        instance::InstanceOutcome::SafeModeConflict => {
            startup::report(Notice::SafeModeConflict, cli_locale, platform::application);
            Err(ExitCode::SUCCESS)
        }
        instance::InstanceOutcome::Rejected => {
            attach_parent_console(true);
            let msg = cli_locale.pick(
                "无法将打开请求交给正在运行的实例",
                "Failed to forward open request to running instance",
            );
            let _ = writeln!(io::stderr(), "Iris: {msg}");
            Err(ExitCode::FAILURE)
        }
    }
}

fn acquire_profile_lock(
    explicit_safe_mode: bool,
    cli_locale: UiLocale,
) -> Result<instance::InstanceLockGuard, ExitCode> {
    match instance::acquire_primary_instance_lock() {
        instance::InstanceLockOutcome::Acquired(guard) => Ok(guard),
        instance::InstanceLockOutcome::AlreadyRunning if explicit_safe_mode => {
            startup::report(Notice::SafeModeConflict, cli_locale, platform::application);
            Err(ExitCode::SUCCESS)
        }
        failure => {
            let notice = match failure {
                instance::InstanceLockOutcome::AlreadyRunning => Notice::ProfileBusy,
                _ => Notice::ProfileNotWritable,
            };
            startup::report(notice, cli_locale, platform::application);
            Err(ExitCode::FAILURE)
        }
    }
}

struct Launch {
    mode: LaunchMode,
    startup: StartupWorkbench,
    health: Option<StartupHealthStore>,
    first_session: gpui::Task<anyhow::Result<iris_core::player::Session>>,
    action: ui::WindowLaunchAction,
}

fn prepare_launch(
    mode: LaunchMode,
    mut health: StartupHealthStore,
    initial: Vec<PathBuf>,
    executor: &gpui::BackgroundExecutor,
) -> Option<Launch> {
    if mode.is_safe_mode() {
        #[cfg(target_os = "windows")]
        instance::stop_windows_ipc_listener();
        health.record_safe_mode_entered();
    }
    let mut health = (!mode.is_safe_mode()).then_some(health);
    let startup = StartupWorkbench::load()
        .map_err(|e| {
            if let Some(health) = health.as_mut() {
                health.cancel_pending_launch();
            }
            // No partial profile may govern keys, plugins, updates or OS recents.
            log::error!("profile unavailable before startup: {:?}", e.kind());
        })
        .ok()?;
    let (first_session, action) = ui::WindowLaunchAction::paths(initial).start(executor);
    Some(Launch {
        mode,
        startup,
        health,
        first_session,
        action,
    })
}

fn configure_app_globals(startup: &StartupWorkbench, launch_mode: LaunchMode, cx: &mut App) {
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
    cx.on_action(|_: &ui::Quit, cx| ui::WindowManager::request_quit(cx));
    cx.on_action(|_: &ui::HideApp, cx| cx.hide());
    cx.on_action(|_: &ui::NewWindow, cx| {
        ui::WindowManager::spawn_new_empty_window(None, cx);
    });

    let initial_theme_id =
        if launch_mode.is_safe_mode() && startup.settings().theme_id.starts_with("plugin:") {
            "graphite"
        } else {
            startup.settings().theme_id.as_str()
        };
    let initial_tokens =
        theme::ThemeTokens::resolve_scaled(initial_theme_id, None, startup.settings().ui_size);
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
}

fn spawn_external_open_listeners(
    mut open_rx: futures::channel::mpsc::UnboundedReceiver<Vec<PathBuf>>,
    #[cfg(target_os = "windows")] mut instance_rx: futures::channel::mpsc::Receiver<
        instance::OpenRequest,
    >,
    launch_mode: LaunchMode,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while let Some(paths) = open_rx.next().await {
            cx.update(|cx| ui::WindowManager::route_external_open(paths, cx))
                .await;
        }
    })
    .detach();
    #[cfg(target_os = "windows")]
    if !launch_mode.is_safe_mode() {
        cx.spawn(async move |cx| {
            while let Some(request) = instance_rx.next().await {
                handle_forwarded_open(request.ack, request.deadline, || {
                    cx.update(|cx| ui::WindowManager::route_external_open(request.paths, cx))
                })
                .await;
            }
        })
        .detach();
    }
    #[cfg(not(target_os = "windows"))]
    let _ = launch_mode;
}

fn run(initial: Vec<PathBuf>, cli_safe_mode: bool, cli_locale: UiLocale) -> ExitCode {
    // This variable makes GPUI draw into an opaque swap chain, which hides
    // the video layer underneath (docs/ARCHITECTURE.md).
    #[cfg(target_os = "windows")]
    // SAFETY: first thing in main, before any other thread exists.
    unsafe {
        std::env::remove_var("GPUI_DISABLE_DIRECT_COMPOSITION")
    };

    // Resolve explicit Safe Mode strictly BEFORE file forwarding, StartupHealthStore,
    // preset restoration, or PluginHost creation.
    let explicit_safe_mode =
        resolve_launch_mode(cli_safe_mode, platform::is_safe_mode_shift_held());

    #[cfg(target_os = "windows")]
    let (_instance, instance_rx) =
        match claim_windows_instance(&initial, explicit_safe_mode.is_some(), cli_locale) {
            Ok(state) => state,
            Err(code) => return code,
        };

    // LaunchServices, the Windows forwarding endpoint and the CLI can all open the
    // same profile. Every non-forwarded launch needs exclusive access before it
    // reads startup health or restores settings, regardless of its launch mode.
    let _instance_lock = match acquire_profile_lock(explicit_safe_mode.is_some(), cli_locale) {
        Ok(guard) => guard,
        Err(code) => return code,
    };

    logging::init();

    let mut health = StartupHealthStore::open_default();
    let decision = match explicit_safe_mode {
        Some(reason) => Ok(LaunchMode::SafeMode(reason)),
        None => match health.begin_normal_launch(std::process::id(), current_unix_ms()) {
            StartupDecision::ProceedNormal => Ok(LaunchMode::Normal),
            StartupDecision::PromptSafeMode {
                consecutive_failures,
            } if platform::interactive_startup() => Err(consecutive_failures),
            StartupDecision::PromptSafeMode { .. } => {
                Ok(LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt))
            }
        },
    };

    // Native file URLs delivered by the application backend (e.g. Finder).
    let (open_tx, open_rx) = futures::channel::mpsc::unbounded::<Vec<PathBuf>>();
    let app = platform::application()
        .with_assets(assets::Assets)
        // WindowManager includes queued GPUI opens when deciding whether this was the last window.
        .with_quit_mode(QuitMode::Explicit);
    // Keep the first session and file open parallel to GPUI startup. A crash
    // loop defers *both* until the user has decided whether plugins may run.
    let launch = match decision {
        Ok(mode) => {
            let Some(launch) = prepare_launch(mode, health, initial, &app.background_executor())
            else {
                startup::report(Notice::ProfileUnreadable, cli_locale, || app);
                logging::shutdown();
                return ExitCode::FAILURE;
            };
            Ok(launch)
        }
        Err(count) => Err((count, health, initial)),
    };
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
        if cx.has_global::<ui::WindowManager>() {
            ui::WindowManager::activate_or_reopen(cx);
        } else {
            cx.activate(true);
        }
    });
    app.run(move |cx: &mut App| {
        let start = move |launch: Launch, cx: &mut App| {
            let Launch {
                mode: launch_mode,
                startup,
                action: first_action,
                health: startup_health,
                first_session,
            } = launch;
            configure_app_globals(&startup, launch_mode, cx);
            let initial_window = ui::WindowManager::bootstrap(
                startup,
                first_action,
                launch_mode,
                startup_health,
                first_session,
                cx,
            );
            cx.spawn(async move |cx| {
                if let Err(e) = initial_window.await {
                    log::error!("opening initial window: {e:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
                cx.update(|cx| {
                    #[cfg(target_os = "windows")]
                    if !launch_mode.is_safe_mode() {
                        cx.background_executor()
                            .spawn(async { platform::thumbnails::sync_after_update() })
                            .detach();
                    }
                    spawn_external_open_listeners(
                        open_rx,
                        #[cfg(target_os = "windows")]
                        instance_rx,
                        launch_mode,
                        cx,
                    );
                });
            })
            .detach();
            cx.activate(true);
        };
        match launch {
            Ok(launch) => start(launch, cx),
            Err((count, mut health, paths)) => {
                let choice = startup::show(Notice::Recovery(count), cli_locale, cx);
                cx.spawn(async move |cx| {
                    let mode = choice.await;
                    cx.update(move |cx| {
                        let Some(mode) = mode else {
                            health.cancel_pending_launch();
                            logging::shutdown();
                            cx.quit();
                            return;
                        };
                        if mode == LaunchMode::Normal {
                            health.begin_normal_retry_after_prompt(
                                std::process::id(),
                                current_unix_ms(),
                            );
                        }
                        match prepare_launch(mode, health, paths, cx.background_executor()) {
                            Some(launch) => start(launch, cx),
                            None => {
                                logging::shutdown();
                                startup::show_and_quit(Notice::ProfileUnreadable, cli_locale, cx);
                            }
                        }
                    });
                })
                .detach();
            }
        }
    });
    logging::shutdown();
    ExitCode::SUCCESS
}

/// The primary may still be opening its first window when the pipe times
/// out. Routing has immediate side effects, so defer even creating the task.
#[cfg(any(target_os = "windows", test))]
async fn handle_forwarded_open<F: std::future::Future<Output = bool>>(
    ack: futures::channel::oneshot::Sender<()>,
    deadline: std::time::Instant,
    route: impl FnOnce() -> F,
) -> bool {
    if ack.is_canceled() || std::time::Instant::now() >= deadline {
        return false;
    }
    route().await && ack.send(()).is_ok()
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
    use super::{Invocation, format_archive_check_report_json, parse_args};

    #[test]
    fn cli_validates_all_options_and_preserves_literal_paths() {
        let parse =
            |args: &[&str]| parse_args(args.iter().copied().map(OsString::from), UiLocale::ZhHans);
        assert!(matches!(parse(&["--help"]), Ok(Invocation::Help)));
        assert!(matches!(
            parse(&["--check-plugin-runtime"]),
            Ok(Invocation::CheckPluginRuntime)
        ));
        assert!(matches!(
            parse(&["--check-plugin-archive", "demo.irisplugin"]),
            Ok(Invocation::CheckPluginArchive {
                path,
                allow_official: false
            }) if path == std::path::Path::new("demo.irisplugin")
        ));
        assert!(matches!(
            parse(&[
                "--check-plugin-archive",
                "--allow-official",
                "iris.guides.irisplugin"
            ]),
            Ok(Invocation::CheckPluginArchive {
                path,
                allow_official: true
            }) if path == std::path::Path::new("iris.guides.irisplugin")
        ));
        assert!(parse(&["--check-plugin-archive"]).is_err());
        assert!(parse(&["--check-plugin-archive", ""]).is_err());
        assert!(parse(&["--check-plugin-archive", "a.irisplugin", "b.irisplugin"]).is_err());
        assert!(parse(&["--check-plugin-archive", "a.irisplugin", "--safe-mode"]).is_err());
        assert!(parse(&["--check-plugin-runtime", "clip.mp4"]).is_err());
        assert!(parse(&["--version", "clip.mp4"]).is_err());
        assert!(parse(&["--safe-mode", "--help"]).is_err());
        assert!(parse(&["clip.mp4", "--typo"]).is_err());
        assert!(parse(&["file://example.com/share/clip.mp4"]).is_err());
        let path = std::env::temp_dir().join("字幕 #1.srt");
        let url = url::Url::from_file_path(&path).unwrap();
        let Ok(Invocation::Open { paths, safe_mode }) = parse(&[url.as_str(), "--", "-clip.mp4"])
        else {
            panic!("expected media paths");
        };
        assert!(!safe_mode);
        assert_eq!(paths, [path.clone(), PathBuf::from("-clip.mp4")]);
        let Ok(Invocation::Open {
            paths: safe_paths,
            safe_mode: is_safe,
        }) = parse(&["--safe-mode", url.as_str(), "--", "--safe-mode"])
        else {
            panic!("expected safe mode invocation");
        };
        assert!(is_safe);
        assert_eq!(safe_paths, [path, PathBuf::from("--safe-mode")]);
        assert!(parse(&[&format!("{url}?option=x")]).is_err());
        assert!(parse(&[&format!("{url}#fragment")]).is_err());
        assert!(MediaUri::local_file_uri_path("https://example.com/video.mp4").is_none());
        let Ok(Invocation::Open {
            paths: empty_skipped,
            safe_mode: empty_safe,
        }) = parse(&[""])
        else {
            panic!("empty CLI arg must not fail");
        };
        assert!(!empty_safe);
        assert!(empty_skipped.is_empty());
    }

    #[test]
    fn archive_check_report_json_emits_canonical_ok_and_diagnostics() {
        use iris_api::workbench_view::{DerivedWorkbenchScope, ViewAction, ViewBinding};
        use iris_api::{WorkbenchDiagnostic, v2::ErrorCode};
        use iris_plugin_host::ArchiveCheckReport;

        let mut scope = DerivedWorkbenchScope::default();
        scope.bindings.insert(ViewBinding::PlaybackPosition);
        scope.actions.insert(ViewAction::SeekAbsolute);
        scope.bindings.insert(ViewBinding::PlaybackVolume);
        scope.actions.insert(ViewAction::SetVolume);
        scope.auxiliary_targets.insert("lyrics".into());
        scope.node_count = 4;

        let ok_report = ArchiveCheckReport {
            valid: true,
            plugin_id: Some("example.amber-dial".into()),
            version: Some("0.0.1".into()),
            content_digest: Some([0xab; 32]),
            derived_scope: Some(scope),
            diagnostics: Vec::new(),
            error_code: None,
        };
        let ok_json = format_archive_check_report_json(&ok_report);
        assert!(ok_json.starts_with("{\"ok\":true,"));
        assert!(ok_json.contains("\"plugin_id\":\"example.amber-dial\""));
        assert!(ok_json.contains("\"bindings\":[\"playback.position\",\"playback.volume\"]"));
        assert!(ok_json.contains("\"actions\":[\"seek_absolute\",\"set_volume\"]"));
        assert!(ok_json.contains("\"auxiliary_targets\":[\"lyrics\"]"));
        assert!(ok_json.contains("\"node_count\":4"));

        let bad_report = ArchiveCheckReport {
            valid: false,
            plugin_id: None,
            version: None,
            content_digest: None,
            derived_scope: None,
            diagnostics: vec![WorkbenchDiagnostic {
                file: "assets/main.json".into(),
                path: "root.children[0]".into(),
                code: "invalid_view_json",
                message: "bad \"quote\" \\ slash\nline2".into(),
            }],
            error_code: Some(ErrorCode::InvalidArgument),
        };
        let bad_json = format_archive_check_report_json(&bad_report);
        assert!(bad_json.starts_with("{\"ok\":false,"));
        assert!(bad_json.contains("\"error_code\":\"InvalidArgument\""));
        assert!(bad_json.contains("\"code\":\"invalid_view_json\""));
        assert!(bad_json.contains("\"field\":\"root.children[0]\""));
        assert!(bad_json.contains("\"message\":\"bad \\\"quote\\\" \\\\ slash\\nline2\""));
        assert!(bad_json.contains("\"reason\":\"bad \\\"quote\\\" \\\\ slash\\nline2\""));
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
                locale.pick("笔记", "Notes"),
                ui::strings::chrome::reset_appearance_label(locale),
            ] {
                assert!(
                    labels.iter().any(|l| l == expected),
                    "missing canonical menu label {expected:?} for {locale:?}"
                );
            }
            let prev = labels
                .iter()
                .position(|label| {
                    label == ui::strings::actions::action_title(locale, "prev_chapter")
                })
                .unwrap();
            assert_eq!(
                labels[prev + 1],
                ui::strings::actions::action_title(locale, "next_chapter")
            );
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

    #[test]
    fn forwarded_open_ack_only_succeeds_after_routing_returns_true() {
        use futures::channel::oneshot;
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        // 1. ACK must not be sent while routing is still pending, and sends once routing resolves true.
        let (ack_tx, mut ack_rx) = oneshot::channel();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let (route_tx, route_rx) = oneshot::channel::<bool>();
        let mut fut = Box::pin(super::handle_forwarded_open(
            ack_tx,
            deadline,
            || async move { route_rx.await.unwrap_or(false) },
        ));
        assert_eq!(Pin::as_mut(&mut fut).poll(&mut cx), Poll::Pending);
        assert_eq!(ack_rx.try_recv(), Ok(None));
        route_tx.send(true).unwrap();
        assert_eq!(Pin::as_mut(&mut fut).poll(&mut cx), Poll::Ready(true));
        assert_eq!(ack_rx.try_recv(), Ok(Some(())));

        // 2. When routing returns false (e.g. app shutting down), ACK is dropped (rejected).
        let (ack_tx, mut ack_rx) = oneshot::channel();
        let mut fut = Box::pin(super::handle_forwarded_open(ack_tx, deadline, || async {
            false
        }));
        assert_eq!(Pin::as_mut(&mut fut).poll(&mut cx), Poll::Ready(false));
        assert!(ack_rx.try_recv().is_err());
    }

    #[test]
    fn stale_forwarded_opens_do_not_route_before_a_live_retry() {
        use futures::channel::oneshot;
        use std::time::{Duration, Instant};
        let routes = std::cell::Cell::new(0);
        let route = || {
            routes.set(routes.get() + 1);
            std::future::ready(true)
        };
        let now = Instant::now();
        let future = now + Duration::from_secs(3);
        let (tx, mut rx) = oneshot::channel();
        assert!(!futures::executor::block_on(super::handle_forwarded_open(
            tx, now, route
        )));
        assert!(rx.try_recv().is_err());
        let (tx, rx) = oneshot::channel();
        drop(rx);
        assert!(!futures::executor::block_on(super::handle_forwarded_open(
            tx, future, route
        )));
        assert_eq!(routes.get(), 0);
        let (tx, mut rx) = oneshot::channel();
        assert!(futures::executor::block_on(super::handle_forwarded_open(
            tx, future, route
        )));
        assert_eq!(routes.get(), 1);
        assert_eq!(rx.try_recv(), Ok(Some(())));
    }
}
