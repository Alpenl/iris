//! Validated declarative workbench view bundles, locale catalogs, and SVG asset tables.
use iris_api::{
    DerivedWorkbenchScope, LocaleCatalog, ViewNode, WorkbenchDiagnostic,
    WorkbenchValidationContext, WorkbenchViewDoc, format_message_with_fallback, resolve_locale_tag,
    v2::{MESSAGE_LIMIT, Manifest},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Immutable, pre-validated declarative workbench/locale/component-slot assets
/// parsed from a plugin archive or dev directory without instantiating Wasm.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedWorkbenchBundle {
    pub main_view: Option<WorkbenchViewDoc>,
    pub auxiliary_views: BTreeMap<String, WorkbenchViewDoc>,
    pub derived_scope: DerivedWorkbenchScope,
    pub locales: BTreeMap<String, LocaleCatalog>,
    pub default_locale: Option<String>,
    pub icon_svgs: BTreeMap<String, Arc<str>>,
    pub decor_svgs: BTreeMap<String, Arc<str>>,
    pub font_assets: BTreeMap<String, Arc<[u8]>>,
    pub component_scopes: BTreeMap<String, DerivedWorkbenchScope>,
    pub component_slot_views: BTreeMap<String, WorkbenchViewDoc>,
}

impl ValidatedWorkbenchBundle {
    /// Resolves the active locale tag using strict BCP-47 script-safe fallback.
    pub fn resolve_locale_tag(
        &self,
        explicit_user_locale: Option<&str>,
        system_locales: &[&str],
    ) -> Option<String> {
        let default = self.default_locale.as_deref()?;
        let available: Vec<&str> = self.locales.keys().map(String::as_str).collect();
        Some(resolve_locale_tag(
            explicit_user_locale,
            system_locales,
            &available,
            default,
        ))
    }

    /// Resolves and formats a localized message with whole-message fallback to
    /// the package's `default_locale` catalog.
    pub fn resolve_message(
        &self,
        explicit_user_locale: Option<&str>,
        system_locales: &[&str],
        key: &str,
        params: &BTreeMap<String, String>,
    ) -> Option<String> {
        let default_tag = self.default_locale.as_deref()?;
        let default_catalog = self.locales.get(default_tag)?;
        let active_tag = self.resolve_locale_tag(explicit_user_locale, system_locales)?;
        let active_catalog = self.locales.get(&active_tag).unwrap_or(default_catalog);
        format_message_with_fallback(active_catalog, default_catalog, key, params)
    }

    /// Returns `true` if `region_id` is declared in this workbench bundle's views.
    pub fn has_region(&self, region_id: &str) -> bool {
        self.derived_scope.region_ids.contains(region_id)
    }
}

/// Validates every bundled font file declared in `manifest.theme.fonts` (including
/// theme-only packages with no `workbench` section).
pub(super) fn validate_theme_font_assets(
    manifest: &Manifest,
    files: &BTreeMap<String, Arc<[u8]>>,
) -> Result<(), Vec<WorkbenchDiagnostic>> {
    let Some(theme) = &manifest.theme else {
        return Ok(());
    };
    let mut diagnostics = Vec::new();
    for (slot, asset_path) in &theme.fonts {
        let _ = load_validated_font(
            asset_path,
            &format!("theme.fonts.{slot}"),
            files,
            &mut diagnostics,
        );
    }
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(diagnostics)
    }
}

pub(super) fn validate_and_build_bundle(
    manifest: &Manifest,
    files: &BTreeMap<String, Arc<[u8]>>,
) -> Result<Option<Arc<ValidatedWorkbenchBundle>>, Vec<WorkbenchDiagnostic>> {
    if manifest.workbench.is_none()
        && manifest.locales.is_none()
        && manifest.component_slots.is_empty()
    {
        return Ok(None);
    }

    let available_assets: BTreeSet<String> = files
        .keys()
        .filter(|path| path.starts_with("assets/"))
        .cloned()
        .collect();

    let mut diagnostics = Vec::new();
    let mut locales = BTreeMap::new();
    let mut default_locale = None;

    if let Some(spec) = &manifest.locales {
        default_locale = Some(spec.default_locale.clone());
        for (tag, path) in &spec.files {
            let Some(bytes) = files.get(path) else {
                diagnostics.push(WorkbenchDiagnostic {
                    file: path.clone(),
                    path: format!("locales.files.{tag}"),
                    code: "missing_locale_file",
                    message: format!("locale file `{path}` for `{tag}` does not exist in package"),
                });
                continue;
            };
            match iris_core::bounded_json::decode_exact::<LocaleCatalog>(bytes, MESSAGE_LIMIT) {
                Ok(catalog) => match catalog.validate() {
                    Ok(()) => {
                        locales.insert(tag.clone(), catalog);
                    }
                    Err(reason) => {
                        diagnostics.push(WorkbenchDiagnostic {
                            file: path.clone(),
                            path: format!("locales.files.{tag}"),
                            code: "invalid_locale_catalog",
                            message: reason.to_owned(),
                        });
                    }
                },
                Err(_) => {
                    diagnostics.push(WorkbenchDiagnostic {
                        file: path.clone(),
                        path: format!("locales.files.{tag}"),
                        code: "invalid_locale_json",
                        message: format!("failed to parse locale catalog `{path}`"),
                    });
                }
            }
        }
    }

    let default_locale_keys = if manifest.locales.is_none() {
        Some(BTreeSet::new())
    } else {
        default_locale
            .as_deref()
            .and_then(|tag| locales.get(tag))
            .map(LocaleCatalog::key_set)
    };

    let api_version = manifest.api_version.as_deref();
    let mut main_view = None;
    let mut auxiliary_views = BTreeMap::new();
    let mut derived_scope = DerivedWorkbenchScope::default();
    let mut icon_svgs = BTreeMap::new();
    let mut font_assets = BTreeMap::new();
    let mut referenced_decor_assets = BTreeSet::new();
    let mut component_scopes = BTreeMap::new();
    let mut component_slot_views = BTreeMap::new();

    if let Some(wb) = &manifest.workbench {
        let auxiliary_ids = wb.auxiliary_id_set();
        let main_ctx = WorkbenchValidationContext {
            source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
            role: iris_api::WorkbenchRole::Main,
            auxiliary_ids: auxiliary_ids.clone(),
            available_assets: Some(available_assets.clone()),
            default_locale_keys: default_locale_keys.clone(),
        };
        if let Some((doc, scope)) =
            decode_and_validate_view(&wb.view, files, &main_ctx, api_version, &mut diagnostics)
        {
            collect_svg_decor_assets(&doc.root, &mut referenced_decor_assets);
            if scope.has_content_panel && !manifest.has_content_api() {
                diagnostics.push(WorkbenchDiagnostic {
                    file: wb.view.clone(),
                    path: "root".into(),
                    code: "content_panel_api",
                    message: "content_panel requires API 0.1.3".into(),
                });
            }
            merge_scope(&mut derived_scope, scope, &wb.view, &mut diagnostics);
            main_view = Some(doc);
        }

        let aux_ctx = WorkbenchValidationContext {
            source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
            role: iris_api::WorkbenchRole::Auxiliary,
            auxiliary_ids,
            available_assets: Some(available_assets.clone()),
            default_locale_keys: default_locale_keys.clone(),
        };
        for aux in &wb.auxiliary {
            if let Some((doc, scope)) =
                decode_and_validate_view(&aux.view, files, &aux_ctx, api_version, &mut diagnostics)
            {
                collect_svg_decor_assets(&doc.root, &mut referenced_decor_assets);
                merge_scope(&mut derived_scope, scope, &aux.view, &mut diagnostics);
                auxiliary_views.insert(aux.id.clone(), doc);
            }
        }

        for (icon_id, asset_path) in &wb.icons {
            if let Some(svg) = load_validated_svg(
                asset_path,
                &format!("workbench.icons.{icon_id}"),
                files,
                &mut diagnostics,
            ) {
                icon_svgs.insert(icon_id.clone(), svg);
            }
        }

        for (slot, asset_path) in &wb.fonts {
            if let Some(font_bytes) = load_validated_font(
                asset_path,
                &format!("workbench.fonts.{slot}"),
                files,
                &mut diagnostics,
            ) {
                font_assets.insert(slot.clone(), font_bytes);
            }
        }
    }

    let slot_ctx = WorkbenchValidationContext {
        source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
        role: manifest.component_role(),
        auxiliary_ids: BTreeSet::new(),
        available_assets: Some(available_assets),
        default_locale_keys,
    };
    for slot in &manifest.component_slots {
        if let Some((doc, scope)) =
            decode_and_validate_view(&slot.view, files, &slot_ctx, api_version, &mut diagnostics)
        {
            collect_svg_decor_assets(&doc.root, &mut referenced_decor_assets);
            component_scopes.insert(slot.id.clone(), scope.clone());
            merge_scope(&mut derived_scope, scope, &slot.view, &mut diagnostics);
            component_slot_views.insert(slot.id.clone(), doc);
        }
    }

    let mut decor_svgs = BTreeMap::new();
    for asset_path in referenced_decor_assets {
        if let Some(svg) =
            load_validated_svg(&asset_path, "svg_decor.asset", files, &mut diagnostics)
        {
            decor_svgs.insert(asset_path, svg);
        }
    }

    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    Ok(Some(Arc::new(ValidatedWorkbenchBundle {
        main_view,
        auxiliary_views,
        derived_scope,
        locales,
        default_locale,
        icon_svgs,
        decor_svgs,
        font_assets,
        component_scopes,
        component_slot_views,
    })))
}

fn decode_and_validate_view(
    file_path: &str,
    files: &BTreeMap<String, Arc<[u8]>>,
    ctx: &WorkbenchValidationContext,
    api_version: Option<&str>,
    diagnostics: &mut Vec<WorkbenchDiagnostic>,
) -> Option<(WorkbenchViewDoc, DerivedWorkbenchScope)> {
    let Some(bytes) = files.get(file_path) else {
        diagnostics.push(WorkbenchDiagnostic {
            file: file_path.to_owned(),
            path: "$".to_owned(),
            code: "missing_view_file",
            message: format!("declared workbench view `{file_path}` does not exist in package"),
        });
        return None;
    };
    let doc: WorkbenchViewDoc = match iris_core::bounded_json::decode_exact(bytes, MESSAGE_LIMIT) {
        Ok(doc) => doc,
        Err(_) => {
            diagnostics.push(WorkbenchDiagnostic {
                file: file_path.to_owned(),
                path: "$".to_owned(),
                code: "invalid_view_json",
                message: format!("failed to parse workbench view JSON `{file_path}`"),
            });
            return None;
        }
    };
    match doc.validate_for_api(file_path, ctx, api_version) {
        Ok(scope) => Some((doc, scope)),
        Err(errs) => {
            diagnostics.extend(errs);
            None
        }
    }
}

fn load_validated_font(
    asset_path: &str,
    field_path: &str,
    files: &BTreeMap<String, Arc<[u8]>>,
    diagnostics: &mut Vec<WorkbenchDiagnostic>,
) -> Option<Arc<[u8]>> {
    let Some(bytes) = files.get(asset_path) else {
        diagnostics.push(WorkbenchDiagnostic {
            file: asset_path.to_owned(),
            path: field_path.to_owned(),
            code: "missing_font_asset",
            message: format!("declared font asset `{asset_path}` does not exist in package"),
        });
        return None;
    };
    if let Err(reason) = iris_api::validate_sfnt_font(bytes) {
        diagnostics.push(WorkbenchDiagnostic {
            file: asset_path.to_owned(),
            path: field_path.to_owned(),
            code: "invalid_font_asset",
            message: format!("font asset `{asset_path}` failed SFNT validation: {reason}"),
        });
        return None;
    }
    Some(Arc::clone(bytes))
}

fn load_validated_svg(
    asset_path: &str,
    field_path: &str,
    files: &BTreeMap<String, Arc<[u8]>>,
    diagnostics: &mut Vec<WorkbenchDiagnostic>,
) -> Option<Arc<str>> {
    let Some(bytes) = files.get(asset_path) else {
        diagnostics.push(WorkbenchDiagnostic {
            file: asset_path.to_owned(),
            path: field_path.to_owned(),
            code: "missing_svg_asset",
            message: format!("declared SVG asset `{asset_path}` does not exist in package"),
        });
        return None;
    };
    let Ok(svg) = std::str::from_utf8(bytes) else {
        diagnostics.push(WorkbenchDiagnostic {
            file: asset_path.to_owned(),
            path: field_path.to_owned(),
            code: "invalid_svg_utf8",
            message: format!("SVG asset `{asset_path}` is not valid UTF-8"),
        });
        return None;
    };
    if let Err(code) = crate::validation::validate_safe_svg(svg) {
        diagnostics.push(WorkbenchDiagnostic {
            file: asset_path.to_owned(),
            path: field_path.to_owned(),
            code: "unsafe_svg_asset",
            message: format!("SVG asset `{asset_path}` failed safety validation ({code:?})"),
        });
        return None;
    }
    Some(Arc::from(svg))
}

fn collect_svg_decor_assets(node: &ViewNode, out: &mut BTreeSet<String>) {
    match node {
        ViewNode::Canvas { children, .. }
        | ViewNode::Flow { children, .. }
        | ViewNode::Pages { children, .. } => {
            for child in children {
                collect_svg_decor_assets(child, out);
            }
        }
        ViewNode::List { item, .. } | ViewNode::Grid { item, .. } => {
            collect_svg_decor_assets(item, out);
        }
        ViewNode::Region { fallback, .. } => {
            for child in fallback {
                collect_svg_decor_assets(child, out);
            }
        }
        ViewNode::SvgDecor { asset, .. } => {
            out.insert(asset.clone());
        }
        ViewNode::ComponentSwitch { .. }
        | ViewNode::ComponentValue { .. }
        | ViewNode::Range { .. }
        | ViewNode::Button { .. }
        | ViewNode::Text { .. }
        | ViewNode::PlaybackList { .. }
        | ViewNode::MediaCover { .. }
        | ViewNode::Viewport { .. }
        | ViewNode::ContentPanel { .. }
        | ViewNode::Slot { .. }
        | ViewNode::TimedText { .. }
        | ViewNode::AudioLevels { .. }
        | ViewNode::AudioSpectrum { .. }
        | ViewNode::SearchField { .. }
        | ViewNode::SiblingPicker { .. }
        | ViewNode::SourceFilters { .. }
        | ViewNode::NumberGrid { .. }
        | ViewNode::Line { .. } => {}
    }
}

fn merge_scope(
    target: &mut DerivedWorkbenchScope,
    other: DerivedWorkbenchScope,
    file: &str,
    diagnostics: &mut Vec<WorkbenchDiagnostic>,
) {
    if let Err(error) = target.component.merge(&other.component, file) {
        diagnostics.push(error);
    }
    target.bindings.extend(other.bindings);
    target.actions.extend(other.actions);
    target.auxiliary_targets.extend(other.auxiliary_targets);
    for region_id in other.region_ids {
        if !target.region_ids.insert(region_id.clone()) {
            diagnostics.push(WorkbenchDiagnostic {
                file: file.to_owned(),
                path: format!("region.{region_id}"),
                code: "duplicate_region_id",
                message: format!("duplicate region id `{region_id}` across workbench views"),
            });
        }
    }
    target.slot_accepts.extend(other.slot_accepts);
    target.has_content_panel |= other.has_content_panel;
    target.has_viewport |= other.has_viewport;
    target.uses_workbench_ext |= other.uses_workbench_ext;
    target.node_count = target.node_count.saturating_add(other.node_count);
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::{ViewAction, ViewBinding};

    #[test]
    fn playback_api_floor_applies_to_every_packaged_view_and_nested_labels() {
        let mut manifest: Manifest = serde_json::from_str(r#"{
            "id":"test.controls","name":"Controls","version":"1.0.0","protocol":2,"abi":2,
            "api_version":"0.1.2","entry":null,
            "workbench":{"view":"assets/main.json","auxiliary":[{"id":"playlist","view":"assets/playlist.json"}]},
            "component_slots":[{"id":"tools","slot_kind":"media.tools","view":"assets/slot.json","title":"Tools"}]
        }"#).unwrap();
        manifest.validate_extended().unwrap();
        let files: BTreeMap<String, Arc<[u8]>> = BTreeMap::from([
            ("assets/main.json".into(), br#"{"kind":"button","id":"next","action":"open_next"}"#.as_slice().into()),
            ("assets/playlist.json".into(), br#"{"kind":"list","id":"rows","bind":"source.entries",
                "item":{"kind":"button","id":"play","action":"toggle_playback","label":{"bind":"playback.paused"}}}"#.as_slice().into()),
            ("assets/slot.json".into(), br#"{"kind":"range","id":"v","bind":"playback.volume",
                "action":"set_volume","step":1,"shape":{"kind":"bar","width":128,"height":8}}"#.as_slice().into()),
        ]);
        let errors = validate_and_build_bundle(&manifest, &files).unwrap_err();
        assert!(
            errors.iter().all(|e| e.code == "playback_api_version"),
            "{errors:?}"
        );
        assert_eq!(
            errors.iter().map(|e| &e.file).collect::<BTreeSet<_>>(),
            files.keys().collect()
        );
        manifest.api_version = Some("0.1.3".into());
        let bundle = validate_and_build_bundle(&manifest, &files)
            .unwrap()
            .unwrap();
        assert!(
            bundle
                .derived_scope
                .bindings
                .contains(&ViewBinding::PlaybackPaused)
        );
        assert!(bundle.derived_scope.actions.contains(&ViewAction::OpenNext));
        let slot = &bundle.component_scopes["tools"];
        assert_eq!(slot.bindings, BTreeSet::from([ViewBinding::PlaybackVolume]));
        assert_eq!(slot.actions, BTreeSet::from([ViewAction::SetVolume]));
        assert!(!slot.component.dynamic());
    }
}
