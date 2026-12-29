//! Iris Next. Startup checks do not create a platform or media client.
mod library;
mod platform;
#[cfg(feature = "devtools")]
#[cfg_attr(not(target_os = "macos"), path = "native_probe.rs")]
mod probe;
mod profile;
mod progress;
mod startup;
mod ui;

use std::process::ExitCode;

fn run() -> Result<(), &'static str> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if let Some(result) = startup::update::run(&args) {
        return result;
    }
    if let Some(result) = startup::maintenance::run(&args) {
        return result;
    }
    let (launch, selection) = startup::parse_with_profile(args.into_iter())?;
    let startup::Launch {
        mode,
        check,
        paths,
        literal,
    } = launch;
    let scope = startup::Scope::acquire(mode)?;
    let scope = scope.select(selection, &paths)?;
    let batch = startup::Selection::Arguments(paths, literal).prepare();
    if check {
        let status = startup::check_inputs(&batch, mode);
        scope.finish()?;
        let status = status?;
        println!(
            "iris-next-dev: startup ok, {}{status}, closed",
            mode.check_prefix()
        );
        return Ok(());
    }
    #[cfg(feature = "devtools")]
    let probe: Option<ui::Probe> = if mode == startup::Mode::Probe {
        if batch.items().len() != 1 || batch.playback().is_none() {
            return Err("the video probe requires its synthetic clip");
        }
        Some(probe::start)
    } else {
        None
    };
    ui::launch(
        scope,
        batch,
        #[cfg(feature = "devtools")]
        probe,
    )
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("iris-next-dev: {message}");
            ExitCode::FAILURE
        }
    }
}
