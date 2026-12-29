//! Only the selected normal profile owns this preference. It cannot edit the
//! installation's update owner, create a source or grant any network access.
use super::{Policy, Result, current_player, decisions};
use crate::startup::{Mode, ProfileAction, Scope, maintenance, parse_with_profile};
use iris_base::{fs_util::new_file::checkpoint_digest, text::hex_encode};
use iris_data::{Profile, ProfileMode, config::UpdatePolicyFile};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
};

#[cfg(test)]
mod tests;

const INVALID: &str = "select an existing normal Next profile with --profile-dir";
const BUSY: &str = "profile in use, close the other instance and try again";
const DAMAGED: &str =
    "invalid or unreadable update preference, keep the original and check the profile";
const CHANGED: &str = "profile or update preference changed, review again";
const VERIFY: &str = "could not verify the saved preference, preserve the files and run --profile-dir ABSOLUTE_PARENT --update-status";
const OUTPUT: &str = "cannot display the update preference preview";

pub(super) fn run(
    selector: &[OsString],
    selected: Option<Policy>,
    out: &mut impl Write,
) -> Result<String> {
    session(selector, selected, |preview, code| {
        writeln!(out, "iris-next: preview {preview} confirm={code}")
            .and_then(|()| out.flush())
            .map_err(|_| OUTPUT)?;
        let input = io::stdin();
        if input.is_terminal() {
            writeln!(
                io::stderr().lock(),
                "Save this local preference only. No update source is enabled. Nothing will be sent, downloaded or installed.\nEnter 'confirm {code}' to save or 'cancel' to keep the current setting."
            )
            .map_err(|_| OUTPUT)?;
        }
        maintenance::confirmed(input.lock(), code)
    })
}

fn session(
    selector: &[OsString],
    selected: Option<Policy>,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<String> {
    let (launch, selection) = parse_with_profile(selector.iter().cloned()).map_err(|_| INVALID)?;
    if launch.mode != Mode::Normal
        || launch.check
        || !launch.paths.is_empty()
        || selection.is_none()
    {
        return Err(INVALID);
    }
    let scope = Scope::acquire(launch.mode)?.select(selection, &[])?;
    let result = execute(&scope, selected, answer);
    scope.finish().map_err(
        |_| "temporary session cleanup failed, check --profile-dir ABSOLUTE_PARENT --update-status",
    )?;
    result
}

fn saved(file: &UpdatePolicyFile<'_>) -> Result<Option<Policy>> {
    file.bytes()
        .map(Policy::from_preference)
        .transpose()
        .map_err(|_| DAMAGED)
}

fn execute(
    scope: &Scope,
    selected: Option<Policy>,
    answer: impl FnOnce(&str, &str) -> Result<bool>,
) -> Result<String> {
    if !scope
        .persistent
        .as_ref()
        .is_some_and(|p| !p.portable && p.action == ProfileAction::Window)
    {
        return Err(INVALID);
    }
    let parent = scope.profile_parent().ok_or(INVALID)?;
    let profile = Profile::reopen(&parent, ProfileMode::Normal, false).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            BUSY
        } else {
            INVALID
        }
    })?;
    let file = UpdatePolicyFile::open(&profile).map_err(|_| DAMAGED)?;
    let stored = saved(&file)?;
    let prior = stored.unwrap_or_default();
    let source = if stored.is_some() {
        "profile"
    } else {
        "default"
    };
    let player = current_player()?;
    let details = format!(
        "user-policy={} policy-source={source} update-source=unavailable {} {player}",
        prior.preference(),
        decisions(prior)
    );
    let Some(choice) = selected else {
        return Ok(format!("iris-next: offline read-only {details}"));
    };
    if stored == Some(choice) {
        return Ok(format!("iris-next: offline unchanged {details}"));
    }

    // Bind consent to this one review, including the original local setting.
    // The random session directory distinguishes independent invocations.
    let preview = format!(
        "action=update-policy offline preference-only {details} selected-policy={}",
        choice.preference()
    );
    let code = hex_encode(&checkpoint_digest(&[
        scope.directory.path().as_os_str().as_encoded_bytes(),
        &std::process::id().to_be_bytes(),
        &profile.id().to_be_bytes(),
        &profile.session_id().to_be_bytes(),
        preview.as_bytes(),
    ]));
    if !answer(&preview, &code)? {
        return Ok("iris-next: cancelled action=update-policy".into());
    }
    if scope.profile_parent().as_ref() != Some(&parent) || current_player()? != player {
        return Err(CHANGED);
    }
    file.publish(choice.preference())
        .map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => CHANGED,
            io::ErrorKind::StorageFull => {
                "insufficient space, run --profile-dir ABSOLUTE_PARENT --update-status before trying again"
            }
            _ => VERIFY,
        })?;
    let confirmed = UpdatePolicyFile::open(&profile).map_err(|_| VERIFY)?;
    if saved(&confirmed)? != Some(choice) {
        return Err(VERIFY);
    }
    Ok(format!(
        "iris-next: offline saved action=update-policy user-policy={} policy-source=profile update-source=unavailable {} {player}",
        choice.preference(),
        decisions(choice)
    ))
}
