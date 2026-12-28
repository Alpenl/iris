//! Centralized bilingual (`zh-Hans` / `en`) UI copy and canonical labels
//! shared across menus, toolbars, dialogs, popovers, and shortcuts.

// Check all declared pairs, including text for other platforms. The first
// function gives the group's test module a unique name.
macro_rules! check_pairs {
    ($first:ident $($rest:ident)*; $pairs:expr) => {
        #[cfg(test)]
        mod $first {
            #[test]
            fn translations() {
                for (zh, en) in $pairs {
                    $crate::ui::strings::assert_bilingual(zh, en);
                }
            }
        }
    };
}

/// Generates bilingual `const fn(loc: UiLocale) -> &'static str` wrappers.
macro_rules! l10n {
    (
        $(
            $(#[$meta:meta])*
            $vis:vis $name:ident => ($zh:expr, $en:expr);
        )+
    ) => {
        $(
            $(#[$meta])*
            $vis const fn $name(loc: iris_core::locale::UiLocale) -> &'static str {
                loc.pick($zh, $en)
            }
        )+
        check_pairs! { $($name)+; [$(($zh, $en)),+] }
    };
    ($vis:vis, { $($(#[$meta:meta])* $name:ident => ($zh:expr, $en:expr);)+ }) => {
        l10n! { $($(#[$meta])* $vis $name => ($zh, $en);)+ }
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
        check_pairs! { $($name)+; [$(($zt, $et), ($zh, $eh)),+] }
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
                // Explicit names make a missing argument in either language a compile error.
                match loc {
                    iris_core::locale::UiLocale::ZhHans => format!($zh, $($arg = $arg),+),
                    iris_core::locale::UiLocale::En => format!($en, $($arg = $arg),+),
                }
            }
        )+
        check_pairs! { $($name)+; [$(($zh, $en)),+] }
    };
}

pub(crate) mod actions;
pub(crate) mod chrome;
pub(in crate::ui) mod errors;
pub(in crate::ui) mod feedback;
pub(in crate::ui) mod presets;
pub(in crate::ui) mod settings;

#[cfg(test)]
fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| matches!(c,
        '\u{3000}'..='\u{303F}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'
        | '\u{FF01}'..='\u{FF60}'
    ))
}

#[cfg(test)]
fn assert_bilingual(zh: &str, en: &str) {
    assert!(
        !zh.trim().is_empty() && !en.trim().is_empty() && zh != en,
        "expected two translations for {zh:?} / {en:?}"
    );
    assert!(!has_cjk(en), "unexpected CJK in English: {en}");
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;

    l10n! {
        sample_label => ("标题", "Title");
    }
    l10n_copy! {
        sample_copy => ("标题", "Title"; "说明", "Hint"),
    }
    l10n_fmt! {
        sample_fmt(name: &str, count: usize) => ("{name}（{count}）", "{name} ({count})"),
    }

    #[test]
    fn translation_macros_select_the_requested_language() {
        assert_eq!(sample_label(UiLocale::ZhHans), "标题");
        assert_eq!(sample_label(UiLocale::En), "Title");
        assert_eq!(sample_copy(UiLocale::ZhHans), ("标题", "说明"));
        assert_eq!(sample_copy(UiLocale::En), ("Title", "Hint"));
        assert_eq!(sample_fmt(UiLocale::ZhHans, "预设", 3), "预设（3）");
        assert_eq!(sample_fmt(UiLocale::En, "Preset", 3), "Preset (3)");
    }
}
