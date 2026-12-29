//! Iris Next desktop composition root. Dev builds never attach to an installed player.
#![forbid(unsafe_code)]
mod startup;

use iris_app::Player;
use std::process::ExitCode;

fn run() -> Result<(), &'static str> {
    let mut args = std::env::args_os().skip(1);
    if !args.next().is_some_and(|value| value == "--check-startup") || args.len() > 1 {
        return Err("usage: iris --check-startup [local file]");
    }
    let scope = startup::Scope::acquire()?;
    let mut player = Player::default();
    let check = if let Some(input) = args.next() {
        let file = startup::local_file(input.into())?;
        let _request = player.open(file).ok_or("player closed")?;
        "local input prepared"
    } else {
        "idle"
    };
    player.close();
    scope.finish()?;
    println!("iris-next-dev: startup ok, {check}, closed");
    Ok(())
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
