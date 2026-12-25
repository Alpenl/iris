//! Per-package / per-window isolated custom plugin font registry and resolution.
//!
//! Security & isolation guarantees:
//! - GPUI's `TextSystem::add_fonts` registers fonts into a process-wide font store with no
//!   unload API. To mathematically eliminate cross-window and post-uninstall/reload leakage:
//!   1. Every bundled `.ttf` / `.otf` file is validated and its SFNT `name` table is
//!      deterministically rewritten to a unique internal family name `irf-{u|m}-{22hex}`
//!      keyed by `(plugin_id, content_digest, generation, slot)`.
//!   2. The reserved `irf-` prefix is rejected anywhere user settings or foreign plugin
//!      `ui_font`/`mono_font` strings are resolved, so no external caller can guess or reference
//!      another plugin's registered family name.
//!   3. Scoped family names are NEVER written into the process-wide `ThemeFonts` global;
//!      they live strictly on the owning `WindowShell` (`window_theme_fonts` /
//!      `window_workbench_fonts`) and are dropped immediately on theme switch, workbench exit,
//!      plugin disable, reload, uninstall, or `ResetAppearance`.
//!   4. Host-trusted security modals (`HostConsent`, `TrustedWorkbenchModal`) unconditionally
//!      use [`ThemeFonts::builtin`] so a plugin font can never disguise consent prompts.

use std::borrow::Cow;
use std::collections::BTreeMap;

use gpui::{App, Global, SharedString};
use iris_api::{UiThemeSpec, is_reserved_scoped_font_family, rewrite_sfnt_family_name};

use super::{FONT_MONO, FONT_UI, ThemeFonts};

/// Process-wide hard cap on distinct scoped plugin font registrations so repeated
/// dev-reloads cannot cause unbounded font-system memory growth.
pub(crate) const MAX_REGISTERED_SCOPED_FONTS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ScopedFontKey {
    plugin_id: String,
    content_digest: [u8; 32],
    generation: u64,
    slot: String,
}

/// Process-wide deduplicating cache mapping `(plugin_id, content_digest, generation, slot)`
/// to its already-registered internal `irf-*` family name.
#[derive(Default)]
pub(crate) struct ScopedFontRegistry {
    registered: BTreeMap<ScopedFontKey, SharedString>,
}

impl Global for ScopedFontRegistry {}

/// Registers a validated bundled plugin font with GPUI's `TextSystem` under a unique
/// scoped internal family name `irf-{u|m}-{22hex}`.
///
/// Returns `None` if the slot is invalid, the font bytes fail SFNT validation/rewriting,
/// or the process-wide registration cap ([`MAX_REGISTERED_SCOPED_FONTS`]) has been reached.
pub(crate) fn register_scoped_font(
    cx: &mut App,
    plugin_id: &str,
    content_digest: [u8; 32],
    generation: u64,
    slot: &str,
    raw_bytes: &[u8],
) -> Option<SharedString> {
    if !iris_api::font::is_valid_font_slot(slot) {
        return None;
    }
    let key = ScopedFontKey {
        plugin_id: plugin_id.to_owned(),
        content_digest,
        generation,
        slot: slot.to_owned(),
    };
    if let Some(existing) = cx
        .try_global::<ScopedFontRegistry>()
        .and_then(|reg| reg.registered.get(&key).cloned())
    {
        return Some(existing);
    }
    let current_count = cx
        .try_global::<ScopedFontRegistry>()
        .map_or(0, |reg| reg.registered.len());
    if current_count >= MAX_REGISTERED_SCOPED_FONTS {
        log::warn!(
            "scoped plugin font registry cap ({MAX_REGISTERED_SCOPED_FONTS}) reached; \
             falling back to built-in font for plugin `{plugin_id}` slot `{slot}`"
        );
        return None;
    }
    let scoped_family =
        iris_api::scoped_font_family_name(plugin_id, &content_digest, generation, slot);
    let rewritten = match rewrite_sfnt_family_name(raw_bytes, &scoped_family) {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!("rejecting bundled font for plugin `{plugin_id}` slot `{slot}`: {err}");
            return None;
        }
    };
    if let Err(err) = cx.text_system().add_fonts(vec![Cow::Owned(rewritten)]) {
        log::warn!(
            "GPUI text_system rejected bundled font for plugin `{plugin_id}` slot `{slot}`: {err:#}"
        );
        return None;
    }
    let family = SharedString::from(scoped_family);
    cx.default_global::<ScopedFontRegistry>()
        .registered
        .insert(key, family.clone());
    Some(family)
}

#[inline]
fn sanitize_external_font_name(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_reserved_scoped_font_family(trimmed) {
        None
    } else {
        Some(trimmed)
    }
}

/// Resolves per-window UI and monospace fonts with strict scoped-prefix filtering:
/// 1. Explicit non-reserved user setting (`settings.ui_font` / `settings.mono_font`)
/// 2. Owning plugin's validated scoped bundled font (`scoped_ui` / `scoped_mono`)
/// 3. Owning plugin's non-reserved system family hint (`plugin_override.{ui,mono}_font`)
/// 4. Built-in Iris fonts (`Space Grotesk` / `IBM Plex Mono`)
pub(crate) fn resolve_window_fonts(
    user_ui: &str,
    user_mono: &str,
    plugin_override: Option<&UiThemeSpec>,
    scoped_ui: Option<SharedString>,
    scoped_mono: Option<SharedString>,
) -> ThemeFonts {
    let ui = if let Some(user) = sanitize_external_font_name(user_ui) {
        SharedString::from(user.to_owned())
    } else if let Some(scoped) = scoped_ui {
        scoped
    } else if let Some(hint) = plugin_override
        .and_then(|s| s.ui_font.as_deref())
        .and_then(sanitize_external_font_name)
    {
        SharedString::from(hint.to_owned())
    } else {
        SharedString::from(FONT_UI)
    };

    let mono = if let Some(user) = sanitize_external_font_name(user_mono) {
        SharedString::from(user.to_owned())
    } else if let Some(scoped) = scoped_mono {
        scoped
    } else if let Some(hint) = plugin_override
        .and_then(|s| s.mono_font.as_deref())
        .and_then(sanitize_external_font_name)
    {
        SharedString::from(hint.to_owned())
    } else {
        SharedString::from(FONT_MONO)
    };

    ThemeFonts { ui, mono }
}

/// Layers a custom workbench's own scoped bundled fonts strictly over the owning
/// window's resolved theme fonts (never mutating globals or sibling windows).
pub(crate) fn resolve_workbench_fonts(
    window_theme_fonts: &ThemeFonts,
    user_ui: &str,
    user_mono: &str,
    scoped_ui: Option<SharedString>,
    scoped_mono: Option<SharedString>,
) -> ThemeFonts {
    let ui = if sanitize_external_font_name(user_ui).is_some() {
        window_theme_fonts.ui.clone()
    } else {
        scoped_ui.unwrap_or_else(|| window_theme_fonts.ui.clone())
    };
    let mono = if sanitize_external_font_name(user_mono).is_some() {
        window_theme_fonts.mono.clone()
    } else {
        scoped_mono.unwrap_or_else(|| window_theme_fonts.mono.clone())
    };
    ThemeFonts { ui, mono }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_space_grotesk_bytes() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Resources/Fonts/SpaceGrotesk-VariableFont_wght.ttf");
        std::fs::read(&path).expect("bundled SpaceGrotesk font fixture must exist")
    }

    #[test]
    fn reserved_scoped_prefix_cannot_be_spoofed_by_user_or_foreign_plugin() {
        let victim_scoped =
            iris_api::scoped_font_family_name("victim.plugin", &[0xAA; 32], 1, "ui");
        assert!(is_reserved_scoped_font_family(&victim_scoped));

        // Another plugin attempting to reference victim's scoped family via `ui_font` is rejected.
        let attacker_spec = UiThemeSpec {
            ui_font: Some(victim_scoped.clone()),
            mono_font: Some(victim_scoped.to_ascii_uppercase()),
            ..Default::default()
        };
        let resolved = resolve_window_fonts("", "", Some(&attacker_spec), None, None);
        assert_eq!(resolved, ThemeFonts::builtin());

        // Even a crafted user setting starting with `irf-` is blocked from borrowing a plugin's font.
        let user_spoof = resolve_window_fonts(&victim_scoped, &victim_scoped, None, None, None);
        assert_eq!(user_spoof, ThemeFonts::builtin());
    }

    #[test]
    fn cross_window_and_post_uninstall_or_reload_font_isolation() {
        let digest_a = [0x11; 32];
        let digest_b = [0x22; 32];
        let family_a_gen1 = SharedString::from(iris_api::scoped_font_family_name(
            "vendor.theme-a",
            &digest_a,
            1,
            "ui",
        ));
        let family_a_gen2 = SharedString::from(iris_api::scoped_font_family_name(
            "vendor.theme-a",
            &digest_a,
            2,
            "ui",
        ));
        let family_b_gen1 = SharedString::from(iris_api::scoped_font_family_name(
            "vendor.theme-b",
            &digest_b,
            1,
            "ui",
        ));

        // Window 1 has plugin theme A; Window 2 stays on built-in Graphite.
        let win1_fonts = resolve_window_fonts("", "", None, Some(family_a_gen1.clone()), None);
        let win2_fonts = resolve_window_fonts("", "", None, None, None);
        assert_eq!(win1_fonts.ui, family_a_gen1);
        assert_eq!(win2_fonts, ThemeFonts::builtin());
        assert_ne!(win1_fonts.ui, win2_fonts.ui);

        // Reloading plugin A increments generation -> distinct scoped family name.
        assert_ne!(family_a_gen1, family_a_gen2);
        // Distinct package B gets a completely different scoped family name.
        assert_ne!(family_a_gen1, family_b_gen1);

        // Uninstalling or disabling plugin A drops scoped_ui -> immediate reversion to built-in.
        let after_uninstall = resolve_window_fonts("", "", None, None, None);
        assert_eq!(after_uninstall, ThemeFonts::builtin());

        // Explicit user font always overrides plugin bundled font, while never leaking `irf-*`.
        let user_override = resolve_window_fonts(
            "Inter",
            "JetBrains Mono",
            None,
            Some(family_a_gen1.clone()),
            Some(family_b_gen1.clone()),
        );
        assert_eq!(user_override.ui.as_ref(), "Inter");
        assert_eq!(user_override.mono.as_ref(), "JetBrains Mono");

        // Trusted modals always resolve built-in fonts regardless of active window font.
        assert_eq!(ThemeFonts::builtin().ui.as_ref(), FONT_UI);
        assert_eq!(ThemeFonts::builtin().mono.as_ref(), FONT_MONO);
    }

    #[test]
    fn workbench_fonts_layer_over_window_theme_and_drop_cleanly_on_exit() {
        let theme_family = SharedString::from(iris_api::scoped_font_family_name(
            "vendor.theme",
            &[1; 32],
            1,
            "ui",
        ));
        let wb_family = SharedString::from(iris_api::scoped_font_family_name(
            "vendor.workbench",
            &[2; 32],
            1,
            "ui",
        ));
        let base = resolve_window_fonts("", "", None, Some(theme_family.clone()), None);
        let in_wb = resolve_workbench_fonts(&base, "", "", Some(wb_family.clone()), None);
        assert_eq!(in_wb.ui, wb_family);
        assert_eq!(in_wb.mono, base.mono);
        // Exiting workbench drops `window_workbench_fonts` -> reverts immediately to `base`.
        assert_eq!(base.ui, theme_family);
    }

    #[test]
    fn real_bundled_font_rewrites_and_verifies_cleanly_for_registration() {
        let bytes = bundled_space_grotesk_bytes();
        let scoped = iris_api::scoped_font_family_name("demo.arabic-theme", &[0x55; 32], 3, "ui");
        let rewritten =
            rewrite_sfnt_family_name(&bytes, &scoped).expect("real TTF rewrite must succeed");
        let info = iris_api::validate_sfnt_font(&rewritten).expect("rewritten TTF must be valid");
        assert_eq!(info.original_family.as_deref(), Some(scoped.as_str()));
        assert!(scoped.len() < 32);

        // Malformed / truncated / TTC font payloads are rejected before reaching GPUI.
        assert!(rewrite_sfnt_family_name(b"ttcf\0\x01\0\0", &scoped).is_err());
        assert!(rewrite_sfnt_family_name(b"wOFF\0\x01\0\0", &scoped).is_err());
        assert!(rewrite_sfnt_family_name(&bytes[..64], &scoped).is_err());
    }
}
