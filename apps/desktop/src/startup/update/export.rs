//! Offline recovery only. Never launch either program generation.
use super::{Control, Failure, MODE, Phase, Result, unavailable};
use crate::startup::maintenance;
use iris_updater::recovery::local::WorkExport;
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};

const OUTPUT: &str = "cannot display the update work export preview";

fn failed(error: Failure) -> &'static str {
    match error {
        Failure::Replay => "choose a separate empty local directory, then review the export again",
        Failure::BadProfile => {
            "selected work is damaged or changed, preserve all copies and review again"
        }
        Failure::NoSpace => {
            "not enough space for the work copy, keep the originals and retry elsewhere"
        }
        Failure::Io(_) => {
            "cannot verify the work export, keep the originals and inspect the destination"
        }
        other => unavailable(other),
    }
}

pub(super) fn run(
    control: Control<'_>,
    destination: &Path,
    out: &mut impl Write,
) -> Result<String> {
    session(control, destination, |details, code| {
        writeln!(out, "iris-next: preview {details} confirm={code}")
            .and_then(|()| out.flush())
            .map_err(|_| OUTPUT)?;
        let input = io::stdin();
        if input.is_terminal() {
            writeln!(
                io::stderr().lock(),
                "Copy the selected generation's work to Iris-recovered-work in the chosen empty folder. The copy may contain private material. No program is run or replaced.\nEnter 'confirm {code}' to export or 'cancel' to stop."
            ).map_err(|_| OUTPUT)?;
        }
        maintenance::confirmed(input.lock(), code)
    })
}

pub(super) fn session(
    control: Control<'_>,
    destination: &Path,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<String> {
    let review = WorkExport::review(
        control.directory,
        control.channel,
        control.install_type,
        control.repository,
        MODE,
        destination,
    )
    .map_err(failed)?;
    let selected = review.selection();
    let phase = match selected.phase {
        Phase::Selected if selected.retained => "committed",
        Phase::Selected => "selected",
        Phase::Prepared(_) => "prepared",
        Phase::Trial(_) => "trial",
    };
    let details = format!(
        "action=export-update-work offline=true selected={} data-format={} phase={phase} withdrawal-source=local withdrawn={} files={} bytes={} install=blocked",
        selected.sequence,
        selected.data_format,
        review.withdrawn(),
        review.files(),
        review.bytes(),
    );
    if !answer(&details, review.code())? {
        return Ok("iris-next: cancelled action=export-update-work".into());
    }
    review.export().map_err(failed)?;
    Ok(format!(
        "iris-next: completed {details} output=Iris-recovered-work"
    ))
}
