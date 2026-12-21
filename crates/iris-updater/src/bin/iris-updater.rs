//! Standalone native Windows in-place update swapper (`iris-updater.exe`).
//!
//! Built with `windows_subsystem = "windows"` so detached swaps never flash a
//! console window and never spawn `powershell.exe`.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some(arg), None) if arg == iris_updater::WINDOWS_SWAP_APPLY_ARG => {
            iris_updater::run_windows_swap_helper()
        }
        _ => {
            eprintln!(
                "Usage: iris-updater {}",
                iris_updater::WINDOWS_SWAP_APPLY_ARG
            );
            ExitCode::from(2)
        }
    }
}
