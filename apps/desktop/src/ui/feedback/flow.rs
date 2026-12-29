//! All rendered actions are keyboard reachable. A pending job keeps one
//! cancellation target, and changing pages builds fresh action identities.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Page {
    Edit,
    Review,
    Draft,
    Picture,
    Errors,
    Help,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Storage {
    Off,
    Retry,
    Empty,
    Written,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) enum Command {
    Help,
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
    Pick,
    Inspect,
    Remove,
    Zoom,
    Keep,
    InspectErrors,
    IncludeErrors,
    DetachErrors,
    ClearErrors,
}

pub(crate) fn choices(
    page: Page,
    storage: Storage,
    attached: bool,
    summary: bool,
    errors: bool,
    busy: bool,
) -> Vec<Command> {
    use Command::*;
    if busy {
        return vec![Cancel];
    }
    let mut controls = vec![Back];
    match page {
        Page::Edit => {
            controls.push(Help);
            match storage {
                Storage::Retry => controls.push(Retry),
                Storage::Written => controls.push(ShowDraft),
                _ => {}
            }
            if attached {
                controls.extend([Inspect, Remove]);
            } else {
                controls.push(Pick);
            }
            controls.push(if summary { DetachErrors } else { InspectErrors });
            controls.push(Review);
        }
        Page::Draft if storage == Storage::Written => controls.extend([Delete, Restore]),
        Page::Draft => {}
        Page::Review => {
            controls.push(Copy);
            match storage {
                Storage::Empty => controls.push(Save),
                Storage::Written => controls.push(Replace),
                _ => {}
            }
            controls.push(Export);
        }
        Page::Picture => controls.extend([Zoom, Keep]),
        Page::Errors if errors => controls.extend([ClearErrors, IncludeErrors]),
        Page::Errors => {}
        Page::Help => controls.extend([Source, Release, Plugins, Security]),
    }
    controls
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
    fn private_feedback_has_no_draft_actions_and_no_implicit_attachment() {
        let editor = choices(Page::Edit, Storage::Off, false, false, false, false);
        assert_eq!(editor, [Back, Help, Pick, InspectErrors, Review]);
        let review = choices(Page::Review, Storage::Off, true, false, false, false);
        assert_eq!(review, [Back, Copy, Export]);
        assert_eq!(
            choices(Page::Draft, Storage::Off, false, false, false, false),
            [Back]
        );
        assert_eq!(
            choices(Page::Errors, Storage::Off, false, false, false, false),
            [Back]
        );
    }

    #[test]
    fn stored_text_and_attachment_have_explicit_independent_lifetimes() {
        assert!(choices(Page::Edit, Storage::Retry, false, false, false, false).contains(&Retry));
        assert!(choices(Page::Review, Storage::Empty, false, false, false, false).contains(&Save));
        let edit = choices(Page::Edit, Storage::Written, true, true, false, false);
        assert!(
            edit.contains(&ShowDraft) && edit.contains(&Remove) && edit.contains(&DetachErrors)
        );
        assert!(!edit.contains(&Pick));
        assert_eq!(
            choices(Page::Draft, Storage::Written, true, false, false, false),
            [Back, Delete, Restore]
        );
        assert_eq!(
            choices(Page::Review, Storage::Written, true, false, false, false),
            [Back, Copy, Replace, Export]
        );
        for page in [
            Page::Edit,
            Page::Review,
            Page::Draft,
            Page::Errors,
            Page::Picture,
            Page::Help,
        ] {
            assert_eq!(
                choices(page, Storage::Written, true, true, true, true),
                [Cancel]
            );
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
