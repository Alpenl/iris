//! Centralized bilingual (`zh-Hans` / `en`) UI copy and canonical labels
//! shared across menus, toolbars, dialogs, popovers, and shortcuts.

/// Generates bilingual `const fn(loc: UiLocale) -> &'static str` wrappers cleanly.
macro_rules! l10n {
    (
        $(
            $(#[$meta:meta])*
            $vis:vis $name:ident => ($zh:expr, $en:expr);
        )*
    ) => {
        $(
            $(#[$meta])*
            $vis const fn $name(loc: iris_core::locale::UiLocale) -> &'static str {
                loc.pick($zh, $en)
            }
        )*
    };
    (
        $vis:vis, {
            $(
                $(#[$meta:meta])*
                $name:ident => ($zh:expr, $en:expr);
            )*
        }
    ) => {
        $(
            $(#[$meta])*
            $vis const fn $name(loc: iris_core::locale::UiLocale) -> &'static str {
                loc.pick($zh, $en)
            }
        )*
    };
}

pub(crate) mod actions;
pub(crate) mod chrome;
pub(in crate::ui) mod errors;
pub(in crate::ui) mod presets;
pub(in crate::ui) mod settings;
