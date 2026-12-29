//! Accessible descriptions use the same active content bindings as the
//! palette. Recorded keys may have been displaced or reserved by the host.
use crate::ui::kit::Appearance;
use iris_app::shortcuts::{Chord, Command, Content, Focus, Keymap, Route};

pub(super) struct Hint {
    pub(super) shortcut: Option<String>,
    pub(super) description: Option<String>,
}

pub(super) fn button(
    map: &Keymap,
    content: Content,
    command: Command,
    a: Appearance,
    available: impl Fn(Command) -> bool,
) -> Hint {
    use Command::{ClearAbLoop, CycleAbLoop};

    // The interval button changes its primary action after setting B.
    // Both commands remain useful, but only one activates the button.
    let actions = match command {
        CycleAbLoop | ClearAbLoop => &[CycleAbLoop, ClearAbLoop][..],
        _ => std::slice::from_ref(&command),
    };
    let mut shortcut = None;
    let mut descriptions = Vec::new();
    for &action in actions {
        // The button owner already checked its primary action. The other
        // interval command may be unavailable after a duration change.
        if action != command && !available(action) {
            continue;
        }
        let keys = map.keys(action, content);
        if keys.is_empty() {
            continue;
        }
        let label = match action {
            CycleAbLoop | ClearAbLoop => a.label(action.zh(), action.en()),
            _ => a.label("内容区快捷键", "Content shortcut"),
        };
        let keys = keys.join(" · ");
        descriptions.push(format!("{label} {keys}"));
        if action == command {
            shortcut = Some(keys);
        }
    }
    Hint {
        shortcut,
        description: (!descriptions.is_empty()).then(|| descriptions.join(a.label("，", ". "))),
    }
}

pub(in crate::ui) fn photo_help(map: &Keymap, embedded: bool, a: Appearance) -> Option<String> {
    let mut help = Vec::new();
    let keys = map.keys(Command::PhotoPeek, Content::Image);
    if !keys.is_empty() {
        let keys = keys.join(a.label(" 或 ", " or "));
        let pixels = if embedded {
            a.label("预览像素", "preview pixels")
        } else {
            a.label("原图", "actual size")
        };
        help.push(if a.english() {
            format!("Hold {keys} to switch between {pixels} and fit.")
        } else {
            format!("按住 {keys} 临时切换{pixels}与全图。")
        });
    }
    // Photo panning is a local fallback, not a command. Describe a pair
    // only when both directions still reach Change::shortcut.
    for (pair, zh, en) in [
        (
            ["up", "down"],
            "放大后用上下键纵向平移。",
            "When zoomed in, use Up and Down to pan vertically.",
        ),
        (
            ["shift-up", "shift-down"],
            "放大后用 Shift 加上下键横向平移。",
            "When zoomed in, use Shift+Up and Shift+Down to pan horizontally.",
        ),
    ] {
        if pair.into_iter().all(|raw| {
            Chord::parse(raw).is_ok_and(|key| {
                map.resolve(Content::Image, Focus::Content, &key) == Route::Unbound
            })
        }) {
            help.push(a.label(zh, en).to_owned());
        }
    }
    (!help.is_empty()).then(|| help.join(a.label("", " ")))
}

#[cfg(test)]
mod tests;
