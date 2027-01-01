//! All rendered actions are keyboard reachable. A pending job keeps one
//! cancellation target, and changing pages builds fresh action identities.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Page {
    Edit,
    Details,
    Email,
    Review,
    Diagnostics,
    Draft,
    Picture,
    /// None means the window cannot access local counters.
    Errors(Option<bool>),
    Privacy,
    Help,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Storage {
    Off,
    Retry,
    Empty,
    /// The writer found a draft but the user has not seen this revision.
    Written,
    Reviewed,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Command {
    Help,
    Details,
    EnterEmail,
    AttachEmail,
    RemoveEmail,
    Environment(bool),
    Source,
    Release,
    Security,
    Plugins,
    Cancel,
    Back,
    Retry,
    ShowDraft,
    Restore,
    Delete,
    Save,
    Replace,
    Review,
    Copy,
    Export,
    RefreshDiagnostics,
    Pick,
    Inspect,
    Remove,
    Zoom,
    Keep,
    InspectErrors,
    Recording(bool),
    Privacy,
    #[cfg(feature = "devtools")]
    Rehearse(super::privacy::rehearsal::Action),
    #[cfg(feature = "devtools")]
    Guest(super::trial::Action),
    IncludeErrors,
    DetachErrors,
    ClearErrors,
    CopyErrors,
}

pub(crate) fn choices(
    page: Page,
    storage: Storage,
    attached: bool,
    summary: bool,
    errors: bool,
    busy: bool,
    details: &iris_app::feedback::FeedbackDetails,
) -> Vec<Command> {
    use Command::*;
    if busy {
        return vec![Cancel];
    }
    let mut controls = vec![Back];
    match page {
        Page::Edit => {
            if attached {
                controls.extend([Inspect, Remove]);
            }
            if summary {
                controls.push(DetachErrors);
            }
            controls.push(Help);
            match storage {
                Storage::Retry => controls.push(Retry),
                Storage::Written | Storage::Reviewed => controls.push(ShowDraft),
                _ => {}
            }
            if !attached {
                controls.push(Pick);
            }
            if !summary {
                controls.push(InspectErrors);
            }
            controls.extend([Details, Review]);
        }
        Page::Details => controls.extend([
            if details.email().is_some() {
                RemoveEmail
            } else {
                EnterEmail
            },
            Environment(!details.environment),
        ]),
        Page::Email => controls.push(AttachEmail),
        Page::Draft if storage == Storage::Reviewed => controls.extend([Delete, Restore]),
        Page::Draft => {}
        Page::Review => {
            controls.push(Copy);
            match storage {
                Storage::Empty => controls.push(Save),
                Storage::Written => controls.push(ShowDraft),
                Storage::Reviewed => controls.push(Replace),
                _ => {}
            }
            controls.push(Export);
        }
        Page::Diagnostics => controls.extend([RefreshDiagnostics, Copy, Export]),
        Page::Picture => controls.extend([Zoom, Keep]),
        Page::Errors(Some(recording)) => {
            controls.extend([Recording(!recording), Privacy]);
            if errors {
                controls.extend([ClearErrors, CopyErrors, IncludeErrors]);
            }
        }
        Page::Errors(None) | Page::Privacy => {}
        Page::Help => controls.extend([Source, Release, Plugins, Security]),
    }
    controls
}

/// Resolve a command against the freshly mounted controls. A picker or a
/// second window can outlive the original control, even on the same page.
pub(super) fn return_target<T>(buttons: &[(Command, T)], preferred: Option<Command>) -> Option<&T> {
    let command = preferred?;
    buttons
        .iter()
        .find_map(|(action, target)| (*action == command).then_some(target))
}

pub(super) fn picture_return(action: Command, pending: bool) -> Command {
    match action {
        Command::Remove => Command::Pick,
        Command::Back if pending => Command::Pick,
        _ => Command::Inspect,
    }
}

/// Index zero is the text field, document or image. F6 crosses regions.
pub(crate) fn next(at: usize, count: usize, shift: bool, region: bool) -> usize {
    if region && at != 0 {
        0
    } else if shift {
        (at + count - 1) % count
    } else {
        (at + 1) % count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Command::*;

    #[test]
    fn attaching_and_removing_optional_fields_are_separate_decisions() {
        let mut d = iris_app::feedback::FeedbackDetails::default();
        let commands = |page, details: &iris_app::feedback::FeedbackDetails| {
            choices(page, Storage::Off, false, false, false, false, details)
        };
        assert_eq!(
            commands(Page::Details, &d),
            [Back, EnterEmail, Environment(true)]
        );
        assert_eq!(commands(Page::Email, &d), [Back, AttachEmail]);
        assert!(d.attach_email("reply@example.invalid"));
        assert_eq!(
            commands(Page::Details, &d),
            [Back, RemoveEmail, Environment(true)]
        );
        d.environment = true;
        assert_eq!(
            commands(Page::Details, &d),
            [Back, RemoveEmail, Environment(false)]
        );
        d.remove_email();
        assert_eq!(
            commands(Page::Details, &d),
            [Back, EnterEmail, Environment(false)]
        );
        assert_eq!(commands(Page::Review, &d), [Back, Copy, Export]);
        assert_eq!(commands(Page::Errors(None), &d), [Back]);
    }

    #[test]
    fn screenshot_and_export_focus_follow_the_new_controls_not_the_old_index() {
        let empty = &Default::default();
        for storage in [
            Storage::Off,
            Storage::Retry,
            Storage::Written,
            Storage::Reviewed,
        ] {
            let controls = |page, attached, busy| {
                choices(page, storage, attached, false, false, busy, empty)
                    .into_iter()
                    .enumerate()
                    .map(|(index, command)| (command, index + 1))
                    .collect::<Vec<_>>()
            };
            for (action, pending, expected) in [
                (Back, true, Pick),
                (Keep, true, Inspect),
                (Back, false, Inspect),
                (Keep, false, Inspect),
                (Remove, false, Pick),
            ] {
                let buttons = controls(Page::Edit, expected == Inspect, false);
                let preferred = picture_return(action, pending);
                let index = *return_target(&buttons, Some(preferred)).unwrap();
                assert_eq!(buttons[index - 1].0, expected);
                assert_eq!(next(index, buttons.len() + 1, false, true), 0);
            }
            for (page, retry) in [(Page::Edit, Pick), (Page::Review, Export)] {
                let buttons = controls(page, false, false);
                let index = *return_target(&buttons, Some(retry)).unwrap();
                assert_eq!(buttons[index - 1].0, retry);
                assert_eq!(
                    return_target(&controls(page, false, true), Some(retry)),
                    None
                );
                assert_eq!(return_target(&buttons, None), None);
            }
            assert_eq!(
                return_target(&controls(Page::Edit, false, false), Some(Export)),
                None
            );
            assert_eq!(
                return_target(&controls(Page::Edit, true, false), Some(Pick)),
                None
            );
        }
    }

    #[test]
    fn private_feedback_has_no_draft_actions_and_no_implicit_attachment() {
        let empty = &Default::default();
        let ch = |page, att| choices(page, Storage::Off, att, false, false, false, empty);
        assert_eq!(
            ch(Page::Edit, false),
            [Back, Help, Pick, InspectErrors, Details, Review]
        );
        assert_eq!(ch(Page::Review, true), [Back, Copy, Export]);
        assert_eq!(ch(Page::Draft, false), [Back]);
        assert_eq!(ch(Page::Errors(None), false), [Back]);
    }

    #[test]
    fn diagnostics_review_never_offers_feedback_or_draft_operations() {
        let empty = &Default::default();
        for storage in [
            Storage::Off,
            Storage::Empty,
            Storage::Written,
            Storage::Reviewed,
        ] {
            assert_eq!(
                choices(Page::Diagnostics, storage, true, true, true, false, empty),
                [Back, RefreshDiagnostics, Copy, Export]
            );
            assert_eq!(
                choices(Page::Diagnostics, storage, false, false, false, true, empty),
                [Cancel]
            );
        }
    }

    #[test]
    fn stored_text_and_attachment_have_explicit_independent_lifetimes() {
        let empty = &Default::default();
        let ch = |page, st, att, sum| choices(page, st, att, sum, false, false, empty);
        assert!(ch(Page::Edit, Storage::Retry, false, false).contains(&Retry));
        assert!(ch(Page::Review, Storage::Empty, false, false).contains(&Save));
        assert_eq!(
            ch(Page::Edit, Storage::Written, true, true),
            [
                Back,
                Inspect,
                Remove,
                DetachErrors,
                Help,
                ShowDraft,
                Details,
                Review
            ]
        );
        assert_eq!(
            ch(Page::Draft, Storage::Reviewed, true, false),
            [Back, Delete, Restore]
        );
        assert_eq!(
            ch(Page::Review, Storage::Reviewed, true, false),
            [Back, Copy, Replace, Export]
        );
        for page in [
            Page::Edit,
            Page::Details,
            Page::Email,
            Page::Review,
            Page::Draft,
            Page::Errors(Some(true)),
            Page::Privacy,
            Page::Picture,
            Page::Help,
        ] {
            assert_eq!(
                choices(page, Storage::Written, true, true, true, true, empty),
                [Cancel]
            );
        }
    }

    #[test]
    fn discovering_a_peers_draft_cannot_grant_overwrite_or_restore() {
        let empty = &Default::default();
        for page in [Page::Edit, Page::Review] {
            let actions = choices(page, Storage::Written, false, false, false, false, empty);
            assert!(actions.contains(&ShowDraft));
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, Replace | Save | Delete | Restore))
            );
        }
        assert_eq!(
            choices(
                Page::Review,
                Storage::Written,
                true,
                true,
                false,
                false,
                empty
            ),
            [Back, Copy, ShowDraft, Export]
        );
        assert_eq!(
            choices(
                Page::Draft,
                Storage::Written,
                false,
                false,
                false,
                false,
                empty
            ),
            [Back]
        );
    }

    #[test]
    fn stale_draft_actions_disappear_but_review_and_local_copy_remain_independent() {
        let empty = &Default::default();
        let ch = |page, st, att, sum, err| choices(page, st, att, sum, err, false, empty);
        assert_eq!(ch(Page::Draft, Storage::Retry, false, false, true), [Back]);
        assert_eq!(
            ch(Page::Review, Storage::Retry, true, true, false),
            [Back, Copy, Export]
        );
        assert_eq!(
            ch(Page::Errors(Some(false)), Storage::Off, false, false, true),
            [
                Back,
                Recording(true),
                Privacy,
                ClearErrors,
                CopyErrors,
                IncludeErrors
            ]
        );
        assert_eq!(
            ch(Page::Errors(None), Storage::Off, true, true, false),
            [Back]
        );
    }

    #[test]
    fn diagnostics_actions_follow_the_window_even_without_a_draft_or_any_faults() {
        let empty = &Default::default();
        for storage in [
            Storage::Off,
            Storage::Retry,
            Storage::Empty,
            Storage::Reviewed,
        ] {
            for recording in [false, true] {
                let page = Page::Errors(Some(recording));
                assert_eq!(
                    choices(page, storage, false, false, false, false, empty),
                    [Back, Recording(!recording), Privacy]
                );
                assert_eq!(
                    choices(page, storage, false, false, true, false, empty),
                    [
                        Back,
                        Recording(!recording),
                        Privacy,
                        ClearErrors,
                        CopyErrors,
                        IncludeErrors
                    ]
                );
            }
            for page in [Page::Errors(None), Page::Privacy] {
                assert_eq!(
                    choices(page, storage, true, true, true, false, empty),
                    [Back]
                );
            }
        }
    }

    #[test]
    fn help_and_draft_actions_cycle_back_to_the_document_in_both_directions() {
        let empty = &Default::default();
        assert_eq!(
            choices(Page::Help, Storage::Off, false, false, false, false, empty),
            [Back, Source, Release, Plugins, Security]
        );
        for (page, storage) in [
            (Page::Help, Storage::Off),
            (Page::Errors(Some(true)), Storage::Off),
            (Page::Privacy, Storage::Off),
            (Page::Review, Storage::Written),
            (Page::Review, Storage::Reviewed),
            (Page::Draft, Storage::Reviewed),
            (Page::Draft, Storage::Retry),
        ] {
            let count = 1 + choices(page, storage, false, false, false, false, empty).len();
            for shift in [false, true] {
                let mut current = 0;
                for step in 1..count {
                    current = next(current, count, shift, false);
                    assert_eq!(current, if shift { count - step } else { step });
                    assert_eq!(next(current, count, shift, true), 0);
                }
                assert_eq!(next(current, count, shift, false), 0);
            }
        }
    }

    #[test]
    fn navigation_never_focuses_an_unmounted_control() {
        assert_eq!(next(0, 4, false, false), 1);
        assert_eq!(next(0, 4, true, false), 3);
        assert_eq!(next(3, 4, false, false), 0);
        assert_eq!(next(2, 4, true, false), 1);
        assert_eq!(next(2, 4, false, true), 0);
        assert_eq!(next(0, 4, true, true), 3);
    }
}
