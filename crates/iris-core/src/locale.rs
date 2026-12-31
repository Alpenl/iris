//! Zero-dependency application locale preference and BCP-47 / POSIX tag resolution.

/// Persisted user locale preference (`"system" | "zh" | "en"`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AppLocale {
    #[default]
    System,
    ZhHans,
    En,
}

impl AppLocale {
    /// Ordered variants for settings selectors.
    pub const ALL: [AppLocale; 3] = [AppLocale::System, AppLocale::ZhHans, AppLocale::En];

    /// Parses a persisted preference value (`"system" | "zh" | "en"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "system" => Some(Self::System),
            "zh" => Some(Self::ZhHans),
            "en" => Some(Self::En),
            _ => None,
        }
    }

    /// Canonical preference value (`"system" | "zh" | "en"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::ZhHans => "zh",
            Self::En => "en",
        }
    }

    /// Resolves this preference against an optional OS/environment BCP-47 or POSIX locale tag.
    pub fn resolve(self, system_tag: Option<&str>) -> UiLocale {
        resolve_locale(self, system_tag)
    }
}

/// Resolved concrete UI language (`ZhHans` or `En`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum UiLocale {
    #[default]
    ZhHans,
    En,
}

impl UiLocale {
    /// Picks the Simplified Chinese or English static string for this locale.
    pub const fn pick(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            UiLocale::ZhHans => zh,
            UiLocale::En => en,
        }
    }

    /// Returns `true` when rendering in Simplified Chinese.
    pub const fn is_zh(self) -> bool {
        matches!(self, UiLocale::ZhHans)
    }

    /// Canonical BCP-47 language tag for this UI locale.
    pub const fn code(self) -> &'static str {
        match self {
            UiLocale::ZhHans => "zh-Hans",
            UiLocale::En => "en",
        }
    }

    /// Endonym shown in language selectors regardless of current UI language.
    pub const fn native_name(self) -> &'static str {
        match self {
            UiLocale::ZhHans => "简体中文",
            UiLocale::En => "English",
        }
    }
}

/// Resolves an [`AppLocale`] preference with an optional OS/environment locale tag.
///
/// Any `zh*` BCP-47 or POSIX tag (e.g. `zh`, `zh-Hans`, `zh-CN`, `zh_CN.UTF-8`, `zh-Hant-TW`)
/// resolves to [`UiLocale::ZhHans`]; all other tags and `None` fall back to [`UiLocale::En`].
pub fn resolve_locale(pref: AppLocale, system_tag: Option<&str>) -> UiLocale {
    match pref {
        AppLocale::ZhHans => UiLocale::ZhHans,
        AppLocale::En => UiLocale::En,
        AppLocale::System => match system_tag.and_then(primary_language_subtag) {
            Some(lang)
                if lang.eq_ignore_ascii_case("zh")
                    || lang.eq_ignore_ascii_case("zho")
                    || lang.eq_ignore_ascii_case("chi") =>
            {
                UiLocale::ZhHans
            }
            _ => UiLocale::En,
        },
    }
}

/// Resolves a preference string (`"system" | "zh" | "en"`) against ordered OS/environment
/// locale tags (POSIX `LANGUAGE` colon-separated entries are supported).
///
/// Returns `true` when the UI should render in English.
pub fn resolve_english(pref: &str, env_langs: &[String]) -> bool {
    let locale = AppLocale::parse(pref).unwrap_or(AppLocale::System);
    let system_tag = env_langs
        .iter()
        .flat_map(|entry| entry.split(':'))
        .map(str::trim)
        .find(|tag| !tag.is_empty());
    !resolve_locale(locale, system_tag).is_zh()
}

fn primary_language_subtag(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip POSIX `.encoding` and `@modifier` suffixes before splitting BCP-47 / POSIX subtags.
    let without_suffix = trimmed.split(['.', '@']).next().unwrap_or(trimmed).trim();
    let primary = without_suffix
        .split(['-', '_'])
        .next()
        .unwrap_or(without_suffix)
        .trim();
    (!primary.is_empty()).then_some(primary)
}

/// Reads the first non-empty locale tag from standard environment variables:
/// `IRIS_LOCALE` -> `LC_ALL` -> `LC_MESSAGES` -> `LANGUAGE` (first non-empty `:` segment) -> `LANG`.
pub fn detect_env_locale_tag() -> Option<String> {
    detect_env_locale_tag_from(|key| std::env::var(key).ok())
}

fn detect_env_locale_tag_from(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    for key in ["IRIS_LOCALE", "LC_ALL", "LC_MESSAGES"] {
        if let Some(val) = get(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    if let Some(val) = get("LANGUAGE") {
        for part in val.split(':') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    if let Some(val) = get("LANG") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{AppLocale, UiLocale, detect_env_locale_tag_from, resolve_english, resolve_locale};

    #[test]
    fn app_locale_parse_and_code_are_strict() {
        for locale in AppLocale::ALL {
            assert_eq!(AppLocale::parse(locale.code()), Some(locale));
        }
        for invalid in ["", "zh-hans", "zh-CN", "en-US", "auto", "SYSTEM"] {
            assert_eq!(
                AppLocale::parse(invalid),
                None,
                "unexpected match for {invalid:?}"
            );
        }
    }

    #[test]
    fn resolve_locale_explicit_preferences_ignore_system_tag() {
        assert_eq!(
            resolve_locale(AppLocale::ZhHans, Some("en-US")),
            UiLocale::ZhHans
        );
        assert_eq!(resolve_locale(AppLocale::ZhHans, None), UiLocale::ZhHans);
        assert_eq!(resolve_locale(AppLocale::En, Some("zh-CN")), UiLocale::En);
        assert_eq!(resolve_locale(AppLocale::En, None), UiLocale::En);
    }

    #[test]
    fn resolve_locale_system_tag_matrix() {
        for tag in [
            "zh",
            "ZH",
            "zh-CN",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-Hant-TW",
            "zh-SG",
            "zh_CN.UTF-8",
            "zh_HK@euro",
            "  zh-Hans-MO  ",
            "zho",
            "chi-CN",
        ] {
            assert_eq!(
                resolve_locale(AppLocale::System, Some(tag)),
                UiLocale::ZhHans,
                "expected ZhHans for {tag:?}"
            );
        }

        for tag in [
            "",
            "   ",
            "C",
            "POSIX",
            "C.UTF-8",
            "en",
            "en-US",
            "en_GB.UTF-8",
            "ja-JP",
            "ko_KR.UTF-8",
            "fr_FR@euro",
            "zhx-CN",
        ] {
            assert_eq!(
                resolve_locale(AppLocale::System, Some(tag)),
                UiLocale::En,
                "expected En for {tag:?}"
            );
        }

        assert_eq!(resolve_locale(AppLocale::System, None), UiLocale::En);
        assert_eq!(AppLocale::System.resolve(Some("zh-CN")), UiLocale::ZhHans);
        assert_eq!(AppLocale::System.resolve(Some("en-US")), UiLocale::En);
    }

    #[test]
    fn resolve_english_handles_env_lists_and_explicit_overrides() {
        let zh_list = vec!["".to_owned(), "zh_CN.UTF-8:en".to_owned()];
        let en_list = vec!["en_US.UTF-8".to_owned(), "zh_CN.UTF-8".to_owned()];
        let c_then_zh = vec!["C".to_owned(), "zh_CN.UTF-8".to_owned()];
        assert!(resolve_english("en", &zh_list));
        assert!(!resolve_english("zh", &en_list));
        assert!(!resolve_english("system", &zh_list));
        assert!(resolve_english("system", &en_list));
        assert!(resolve_english("system", &c_then_zh));
        assert!(resolve_english("system", &[]));
    }

    #[test]
    fn env_locale_precedence_matches_posix_and_iris_override() {
        let lookup = |pairs: &[(&str, &str)]| {
            detect_env_locale_tag_from(|key| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_owned())
            })
        };
        assert_eq!(
            lookup(&[
                ("IRIS_LOCALE", "zh-CN"),
                ("LC_ALL", "en_US.UTF-8"),
                ("LANG", "ja_JP.UTF-8"),
            ]),
            Some("zh-CN".to_owned())
        );
        assert_eq!(
            lookup(&[("LC_ALL", "C"), ("LANG", "zh_CN.UTF-8"),]),
            Some("C".to_owned())
        );
        assert_eq!(
            lookup(&[("LC_MESSAGES", "zh_TW.UTF-8"), ("LANG", "en_US.UTF-8")]),
            Some("zh_TW.UTF-8".to_owned())
        );
        assert_eq!(
            lookup(&[("LANGUAGE", ":zh_CN:en_US"), ("LANG", "fr_FR.UTF-8")]),
            Some("zh_CN".to_owned())
        );
        assert_eq!(
            lookup(&[("LANG", "en_GB.UTF-8")]),
            Some("en_GB.UTF-8".to_owned())
        );
        assert_eq!(lookup(&[("LANGUAGE", ":::  ")]), None);
    }

    #[test]
    fn ui_locale_pick_and_metadata() {
        assert_eq!(UiLocale::ZhHans.pick("中文", "English"), "中文");
        assert_eq!(UiLocale::En.pick("中文", "English"), "English");
        assert!(UiLocale::ZhHans.is_zh());
        assert!(!UiLocale::En.is_zh());
        assert_eq!(UiLocale::ZhHans.code(), "zh-Hans");
        assert_eq!(UiLocale::En.code(), "en");
        assert_eq!(UiLocale::ZhHans.native_name(), "简体中文");
        assert_eq!(UiLocale::En.native_name(), "English");
    }
}
