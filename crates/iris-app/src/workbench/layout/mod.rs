//! Declarative shell layout Fail-Closed persistence store (`layout.json`)
//! and slot-level editing operations.

mod templates;
mod validation;

use std::path::{Path, PathBuf};

use iris_api::{
    BarPlacement, BarSpec, ControlDisplayStyle, HostControlId, LayoutItem, ShellLayoutSpec,
    SidebarTabId, TimelineStyle,
};
use iris_base::fs_util;

pub use templates::{
    BUILTIN_LAYOUT_TEMPLATES, LayoutTemplateInfo, LayoutZone, builtin_shell_layout,
    core_to_api_osd_anchor, merge_shell_layout,
};
pub use validation::validate_shell_layout;

use templates::{is_spec_empty, seed_zone_bar};

pub fn layout_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("IRIS_LAYOUT") {
        return Some(PathBuf::from(p));
    }
    fs_util::data_dir().map(|d| d.join("layout.json"))
}

fn warn_corrupt(path: &Path, stage: &str, err: impl std::fmt::Display) {
    log::warn!(
        "{stage} layout.json at {} failed ({err}); keeping file intact and blocking writes",
        path.display()
    );
}

/// Fail-Closed user custom shell layout store (`<data_dir>/layout.json`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellLayoutStore {
    custom: Option<ShellLayoutSpec>,
    backing_path: Option<PathBuf>,
    write_blocked: bool,
    locale: iris_core::locale::UiLocale,
}

impl ShellLayoutStore {
    pub fn set_locale(&mut self, locale: iris_core::locale::UiLocale) {
        self.locale = locale;
    }

    pub fn load() -> Self {
        layout_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        let mut store = Self {
            custom: None,
            backing_path: Some(path.to_path_buf()),
            write_blocked: false,
            locale: iris_core::locale::UiLocale::default(),
        };
        match fs_util::retry_sharing_violation(|| std::fs::read_to_string(path)) {
            Ok(raw) if raw.trim().is_empty() => {}
            Ok(raw) => match serde_json::from_str::<ShellLayoutSpec>(&raw) {
                Ok(parsed) => match validate_shell_layout(&parsed) {
                    Ok(()) => store.custom = Some(parsed),
                    Err(reason) => {
                        warn_corrupt(path, "validating", reason);
                        store.write_blocked = true;
                    }
                },
                Err(e) => {
                    warn_corrupt(path, "parsing", e);
                    store.write_blocked = true;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                warn_corrupt(path, "reading", e);
                store.write_blocked = true;
            }
        }
        store
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_blocked
    }

    pub fn custom(&self) -> Option<&ShellLayoutSpec> {
        self.custom.as_ref()
    }

    pub fn has_custom(&self) -> bool {
        self.custom.is_some()
    }

    pub fn has_custom_zone(&self, zone: LayoutZone) -> bool {
        self.custom.as_ref().is_some_and(|c| zone.bar(c).is_some())
    }

    pub fn save(&self) {
        if self.write_blocked {
            log::warn!("refusing to overwrite unreadable or corrupt layout.json");
            return;
        }
        let Some(path) = self.backing_path.clone().or_else(layout_path) else {
            return;
        };
        match &self.custom {
            Some(spec) => match serde_json::to_string_pretty(spec) {
                Ok(json) => {
                    if let Err(e) = fs_util::atomic_write(&path, json.as_bytes()) {
                        log::error!("saving layout.json to {} failed: {e}", path.display());
                    }
                }
                Err(e) => log::error!("serializing layout.json failed: {e}"),
            },
            None => {
                if path.exists()
                    && let Err(e) = std::fs::remove_file(&path)
                {
                    log::error!(
                        "removing reset layout.json at {} failed: {e}",
                        path.display()
                    );
                }
            }
        }
    }

    pub fn clear(&mut self) {
        if self.custom.take().is_some() {
            self.save();
        }
    }

    /// Resets only `zone` back to the active template/preset baseline while keeping
    /// customizations in other zones intact. Removes `layout.json` when no overrides remain.
    pub fn reset_zone(&mut self, zone: LayoutZone) -> bool {
        let Some(custom) = self.custom.as_mut() else {
            return false;
        };
        if zone.bar_mut(custom).take().is_none() {
            return false;
        }
        if is_spec_empty(custom) {
            self.custom = None;
        }
        self.save();
        true
    }

    fn edit_zone(
        &mut self,
        zone: LayoutZone,
        base: &ShellLayoutSpec,
        f: impl FnOnce(&mut BarSpec),
    ) {
        self.edit_zone_if(zone, base, |bar| {
            f(bar);
            true
        });
    }

    fn edit_zone_if(
        &mut self,
        zone: LayoutZone,
        base: &ShellLayoutSpec,
        f: impl FnOnce(&mut BarSpec) -> bool,
    ) -> bool {
        let mut bar = self
            .custom
            .as_ref()
            .and_then(|c| zone.bar(c))
            .cloned()
            .unwrap_or_else(|| seed_zone_bar(zone, base));
        if bar.rows.is_empty() {
            bar.rows.push(Vec::new());
        }
        if !f(&mut bar) {
            return false;
        }
        let custom = self.custom.get_or_insert_with(ShellLayoutSpec::default);
        *zone.bar_mut(custom) = Some(bar);
        self.save();
        true
    }

    pub fn toggle_control(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        id: HostControlId,
        base: &ShellLayoutSpec,
    ) {
        self.edit_zone(zone, base, |bar| {
            let target_row = row_ix.min(1);
            while bar.rows.len() <= target_row {
                bar.rows.push(Vec::new());
            }
            let mut removed = false;
            for row in &mut bar.rows {
                if let Some(pos) = row.iter().position(
                    |item| matches!(item, LayoutItem::Control { id: cur, .. } if *cur == id),
                ) {
                    row.remove(pos);
                    removed = true;
                    break;
                }
            }
            if !removed && bar.rows[target_row].len() < 48 {
                bar.rows[target_row].push(LayoutItem::control(id));
            }
        });
    }

    pub fn move_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        delta: isize,
        base: &ShellLayoutSpec,
    ) {
        self.edit_zone_if(zone, base, |bar| {
            let Some(row) = bar.rows.get_mut(row_ix) else {
                return false;
            };
            let next = idx as isize + delta;
            if idx >= row.len() || next < 0 || next as usize >= row.len() {
                return false;
            }
            row.swap(idx, next as usize);
            true
        });
    }

    pub fn move_item_to_row(
        &mut self,
        zone: LayoutZone,
        from_row: usize,
        idx: usize,
        to_row: usize,
        base: &ShellLayoutSpec,
    ) -> Option<usize> {
        let dest = to_row.min(1);
        if from_row == dest {
            return None;
        }
        let mut inserted_idx = None;
        let moved = self.edit_zone_if(zone, base, |bar| {
            if bar.rows.len() < 2
                || from_row >= bar.rows.len()
                || idx >= bar.rows[from_row].len()
                || bar.rows[dest].len() >= 48
            {
                return false;
            }
            let item = bar.rows[from_row].remove(idx);
            bar.rows[dest].push(item);
            inserted_idx = Some(bar.rows[dest].len() - 1);
            true
        });
        moved.then_some(inserted_idx).flatten()
    }

    pub fn insert_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        item: LayoutItem,
        base: &ShellLayoutSpec,
    ) {
        let _ = self.try_insert_item(zone, row_ix, item, base);
    }

    pub fn try_insert_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        item: LayoutItem,
        base: &ShellLayoutSpec,
    ) -> Result<usize, String> {
        validation::validate_single_item(&item, self.locale)?;
        let mut inserted_idx = None;
        let ok = self.edit_zone_if(zone, base, |bar| {
            let target_row = row_ix.min(1);
            while bar.rows.len() <= target_row {
                bar.rows.push(Vec::new());
            }
            if bar.rows[target_row].len() >= 48 {
                return false;
            }
            bar.rows[target_row].push(item);
            inserted_idx = Some(bar.rows[target_row].len() - 1);
            true
        });
        ok.then(|| inserted_idx.unwrap_or(0)).ok_or_else(|| {
            self.locale
                .pick(
                    "单行槽位数量已达上限（最多 48 项）",
                    "Row item limit reached (max 48 items)",
                )
                .into()
        })
    }

    pub fn update_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        item: LayoutItem,
        base: &ShellLayoutSpec,
    ) -> Result<(), String> {
        validation::validate_single_item(&item, self.locale)?;
        let ok = self.edit_zone_if(zone, base, |bar| {
            let Some(slot) = bar.rows.get_mut(row_ix).and_then(|r| r.get_mut(idx)) else {
                return false;
            };
            *slot = item;
            true
        });
        if ok {
            Ok(())
        } else {
            Err(self
                .locale
                .pick("目标槽位已不存在", "Target slot no longer exists")
                .into())
        }
    }

    pub fn remove_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        base: &ShellLayoutSpec,
    ) {
        self.edit_zone_if(zone, base, |bar| {
            let Some(row) = bar.rows.get_mut(row_ix).filter(|r| idx < r.len()) else {
                return false;
            };
            row.remove(idx);
            true
        });
    }

    pub fn set_control_style(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        style: ControlDisplayStyle,
        base: &ShellLayoutSpec,
    ) -> bool {
        self.edit_zone_if(zone, base, |bar| {
            let Some(LayoutItem::Control { style: cur, .. }) =
                bar.rows.get_mut(row_ix).and_then(|r| r.get_mut(idx))
            else {
                return false;
            };
            if *cur == style {
                return false;
            }
            *cur = style;
            true
        })
    }

    pub fn set_item_priority(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        priority: u8,
        base: &ShellLayoutSpec,
    ) -> bool {
        let clamped = priority.min(3);
        self.edit_zone_if(zone, base, |bar| {
            match bar.rows.get_mut(row_ix).and_then(|r| r.get_mut(idx)) {
                Some(
                    LayoutItem::Control { priority: cur, .. }
                    | LayoutItem::ActionButton { priority: cur, .. },
                ) if *cur != clamped => {
                    *cur = clamped;
                    true
                }
                _ => false,
            }
        })
    }

    pub fn wrap_item_in_group(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        pill: bool,
        include_next: bool,
        base: &ShellLayoutSpec,
    ) -> bool {
        self.edit_zone_if(zone, base, |bar| {
            let Some(row) = bar.rows.get_mut(row_ix).filter(|r| idx < r.len()) else {
                return false;
            };
            let take_two = include_next && idx + 1 < row.len();
            let mut items = vec![row[idx].clone()];
            if take_two {
                items.push(row[idx + 1].clone());
            }
            let grouped = LayoutItem::Group { items, pill };
            if validation::validate_single_item(&grouped, iris_core::locale::UiLocale::ZhHans)
                .is_err()
            {
                return false;
            }
            row[idx] = grouped;
            if take_two {
                row.remove(idx + 1);
            }
            true
        })
    }

    pub fn toggle_group_pill(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        base: &ShellLayoutSpec,
    ) -> bool {
        self.edit_zone_if(zone, base, |bar| {
            let Some(LayoutItem::Group { pill, .. }) =
                bar.rows.get_mut(row_ix).and_then(|r| r.get_mut(idx))
            else {
                return false;
            };
            *pill = !*pill;
            true
        })
    }

    pub fn unwrap_group(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        base: &ShellLayoutSpec,
    ) -> bool {
        self.edit_zone_if(zone, base, |bar| {
            let Some(row) = bar.rows.get_mut(row_ix) else {
                return false;
            };
            let Some(LayoutItem::Group { items, .. }) = row.get(idx) else {
                return false;
            };
            if row.len().saturating_sub(1) + items.len() > 48 {
                return false;
            }
            let LayoutItem::Group { items, .. } = row.remove(idx) else {
                return false;
            };
            row.splice(idx..idx, items);
            true
        })
    }

    pub fn set_bar_placement(
        &mut self,
        zone: LayoutZone,
        placement: BarPlacement,
        base: &ShellLayoutSpec,
    ) {
        self.edit_zone(zone, base, |bar| bar.placement = placement);
    }

    pub fn set_timeline_style(
        &mut self,
        zone: LayoutZone,
        style: TimelineStyle,
        base: &ShellLayoutSpec,
    ) {
        self.edit_zone(zone, base, |bar| bar.timeline_style = style);
    }

    pub fn set_bar_visible(&mut self, zone: LayoutZone, visible: bool, base: &ShellLayoutSpec) {
        self.edit_zone(zone, base, |bar| bar.visible = visible);
    }

    pub fn set_bar_dual_row(&mut self, zone: LayoutZone, dual: bool, base: &ShellLayoutSpec) {
        self.edit_zone(zone, base, |bar| {
            if dual {
                if bar.rows.len() < 2 {
                    bar.rows
                        .insert(0, vec![LayoutItem::control(HostControlId::Timeline)]);
                    if bar.timeline_style == TimelineStyle::Seam {
                        bar.timeline_style = TimelineStyle::Embedded;
                    }
                }
            } else if bar.rows.len() > 1 {
                for item in bar.rows.remove(0) {
                    if !matches!(
                        item,
                        LayoutItem::Control {
                            id: HostControlId::Timeline,
                            ..
                        }
                    ) && bar.rows[0].len() < 48
                    {
                        bar.rows[0].push(item);
                    }
                }
                if bar.timeline_style == TimelineStyle::Embedded {
                    bar.timeline_style = TimelineStyle::Seam;
                }
            }
        });
    }

    pub fn set_floating_max_width(
        &mut self,
        zone: LayoutZone,
        max_width: Option<f32>,
        base: &ShellLayoutSpec,
    ) {
        self.edit_zone(zone, base, |bar| {
            bar.floating_max_width = max_width
                .filter(|w| w.is_finite())
                .map(|w| w.clamp(320., 2400.));
        });
    }

    fn edit_sidebar_tabs(
        &mut self,
        base: &ShellLayoutSpec,
        f: impl FnOnce(&mut Vec<SidebarTabId>) -> bool,
    ) {
        let custom = self.custom.get_or_insert_with(ShellLayoutSpec::default);
        let tabs = custom.sidebar_tabs.get_or_insert_with(|| {
            base.sidebar_tabs
                .clone()
                .unwrap_or_else(|| SidebarTabId::ALL.to_vec())
        });
        if f(tabs) {
            self.save();
        }
    }

    pub fn toggle_sidebar_tab(&mut self, tab: SidebarTabId, base: &ShellLayoutSpec) {
        self.edit_sidebar_tabs(base, |tabs| {
            if let Some(pos) = tabs.iter().position(|t| *t == tab) {
                if tabs.len() > 1 {
                    tabs.remove(pos);
                    return true;
                }
                return false;
            }
            tabs.push(tab);
            true
        });
    }

    pub fn move_sidebar_tab(&mut self, tab: SidebarTabId, delta: isize, base: &ShellLayoutSpec) {
        self.edit_sidebar_tabs(base, |tabs| {
            let Some(idx) = tabs.iter().position(|t| *t == tab) else {
                return false;
            };
            let next = idx as isize + delta;
            if next < 0 || next as usize >= tabs.len() {
                return false;
            }
            tabs.swap(idx, next as usize);
            true
        });
    }

    pub fn export_json(effective: &ShellLayoutSpec) -> Result<String, String> {
        Self::export_json_for(iris_core::locale::UiLocale::ZhHans, effective)
    }

    pub fn export_json_for(
        locale: iris_core::locale::UiLocale,
        effective: &ShellLayoutSpec,
    ) -> Result<String, String> {
        let prefix = locale.pick("导出布局失败", "Failed to export layout");
        serde_json::to_string_pretty(effective).map_err(|e| format!("{prefix}: {e}"))
    }

    pub fn export_theme_package_json(
        theme: iris_api::UiThemeSpec,
        layout: ShellLayoutSpec,
    ) -> Result<String, String> {
        Self::export_theme_package_json_for(iris_core::locale::UiLocale::ZhHans, theme, layout)
    }

    pub fn export_theme_package_json_for(
        locale: iris_core::locale::UiLocale,
        theme: iris_api::UiThemeSpec,
        layout: ShellLayoutSpec,
    ) -> Result<String, String> {
        templates::export_theme_package_json(locale, theme, layout)
    }

    pub fn import_json(&mut self, raw: &str) -> Result<(), String> {
        if self.write_blocked {
            return Err("layout.json is write-blocked".into());
        }
        self.custom = Some(validation::parse_layout_json(raw, self.locale)?);
        self.save();
        Ok(())
    }

    /// Replaces the custom layout override atomically after validation, refusing mutation if
    /// `layout.json` is write-blocked.
    pub fn replace_custom(&mut self, spec: Option<ShellLayoutSpec>) -> Result<(), String> {
        if self.write_blocked {
            return Err("layout.json is write-blocked".into());
        }
        if let Some(ref next) = spec {
            validate_shell_layout(next)?;
        }
        self.custom = spec;
        self.save();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_templates_all_validate_and_roundtrip_json() {
        for tpl in BUILTIN_LAYOUT_TEMPLATES {
            let spec = builtin_shell_layout(tpl.id);
            validate_shell_layout(&spec).unwrap_or_else(|e| panic!("{}: {e}", tpl.id));
            let json = ShellLayoutStore::export_json(&spec).expect("export");
            let parsed: ShellLayoutSpec = serde_json::from_str(&json).expect("roundtrip");
            assert_eq!(parsed, spec);
        }
    }

    #[test]
    fn corrupt_layout_json_blocks_writes_fail_closed() {
        let dir = std::env::temp_dir().join(format!("iris-layout-corrupt-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("layout.json");
        let corrupt = r#"{ "dock_video": { broken "#;
        std::fs::write(&file, corrupt).unwrap();

        let mut store = ShellLayoutStore::load_from(&file);
        assert!(store.is_write_blocked());
        let base = builtin_shell_layout("iris_default");
        store.toggle_control(LayoutZone::DockVideo, 0, HostControlId::Screenshot, &base);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_editing_and_import_export_work_cleanly() {
        let dir = std::env::temp_dir().join(format!("iris-layout-edit-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("layout.json");
        let _ = std::fs::remove_file(&file);

        let base = builtin_shell_layout("iris_default");
        let mut store = ShellLayoutStore::load_from(&file);
        assert!(!store.has_custom());

        store.toggle_control(LayoutZone::DockVideo, 0, HostControlId::Screenshot, &base);
        assert!(store.has_custom());
        let dock = store.custom().unwrap().dock_video.as_ref().unwrap();
        assert!(!dock.rows[0].iter().any(|i| matches!(
            i,
            LayoutItem::Control {
                id: HostControlId::Screenshot,
                ..
            }
        )));

        store.set_bar_dual_row(LayoutZone::DockVideo, true, &base);
        assert_eq!(
            store
                .custom()
                .unwrap()
                .dock_video
                .as_ref()
                .unwrap()
                .rows
                .len(),
            2
        );

        let reloaded = ShellLayoutStore::load_from(&file);
        assert_eq!(reloaded.custom(), store.custom());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
