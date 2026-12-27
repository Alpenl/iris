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

/// Generates bilingual `const fn(loc: UiLocale) -> (&'static str, &'static str)` `(title, hint)` pairs.
macro_rules! l10n_copy {
    ($( $name:ident => ($zt:literal, $et:literal; $zh:literal, $eh:literal) ),+ $(,)?) => {
        $(
            pub(in crate::ui) const fn $name(
                loc: iris_core::locale::UiLocale,
            ) -> (&'static str, &'static str) {
                (loc.pick($zt, $et), loc.pick($zh, $eh))
            }
        )+
    };
}

/// Generates bilingual `fn(loc: UiLocale, ...) -> String` formatting helpers.
macro_rules! l10n_fmt {
    ($( $name:ident ( $( $arg:ident : $ty:ty ),+ ) => ($zh:literal, $en:literal) ),+ $(,)?) => {
        $(
            pub(in crate::ui) fn $name(
                loc: iris_core::locale::UiLocale,
                $( $arg : $ty ),+
            ) -> String {
                match loc {
                    iris_core::locale::UiLocale::ZhHans => format!($zh),
                    iris_core::locale::UiLocale::En => format!($en),
                }
            }
        )+
    };
}

pub(crate) mod actions;
pub(crate) mod chrome;
pub(in crate::ui) mod errors;
pub(in crate::ui) mod presets;
pub(in crate::ui) mod settings;

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;

    l10n_copy! {
        sample_copy => ("标题", "Title"; "说明", "Hint"),
    }
    l10n_fmt! {
        sample_fmt(name: &str, count: usize) => ("{name}（{count}）", "{name} ({count})"),
    }

    #[test]
    fn declarative_copy_and_fmt_macros_preserve_bilingual_parity() {
        assert_eq!(sample_copy(UiLocale::ZhHans), ("标题", "说明"));
        assert_eq!(sample_copy(UiLocale::En), ("Title", "Hint"));
        assert_eq!(sample_fmt(UiLocale::ZhHans, "预设", 3), "预设（3）");
        assert_eq!(sample_fmt(UiLocale::En, "Preset", 3), "Preset (3)");
    }
}
