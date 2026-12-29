//! Iris Next. Startup checks do not create a platform or media client.
mod platform;
#[cfg(all(feature = "devtools", target_os = "macos"))]
mod probe;
mod startup;
mod ui;

use iris_app::Player;
use std::{path::PathBuf, process::ExitCode};

fn run() -> Result<(), &'static str> {
    let mut args = std::env::args_os().skip(1).peekable();
    let check = args.next_if(|value| value == "--check-startup").is_some();
    #[cfg(feature = "devtools")]
    let probe: Option<ui::Probe> = if !check && args.next_if(|v| v == "--probe-video").is_some() {
        #[cfg(not(target_os = "macos"))]
        return Err("native window probe unavailable on this platform");
        #[cfg(target_os = "macos")]
        {
            if args.len() != 1 {
                return Err("the video probe requires its synthetic clip");
            }
            Some(probe::start)
        }
    } else {
        None
    };
    if args.len() > 1 {
        return Err("usage: iris [--check-startup] [local file]");
    }
    let scope = startup::Scope::acquire()?;
    let path = args
        .next()
        .map(PathBuf::from)
        .map(startup::local_file)
        .transpose()?;
    if check {
        let mut player = Player::default();
        let status = if let Some(input) = path {
            let _request = player.open(input).ok_or("player closed")?;
            "local input prepared"
        } else {
            "idle"
        };
        player.close();
        scope.finish()?;
        println!("iris-next-dev: startup ok, {status}, closed");
        return Ok(());
    }
    ui::launch(
        scope,
        path,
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
