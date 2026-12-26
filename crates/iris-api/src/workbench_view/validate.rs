//! Canonical declarative workbench view validator shared by host loader and packager CLI.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::manifest::{has_disallowed_single_line_char, is_safe_asset_path};
use crate::{Color, is_valid_id};

use super::{
    ButtonShape, DecorClock, ImageBindSpec, MAX_CANVAS_EXTENT, MAX_STROKE_WIDTH,
    MAX_TEXT_VALUE_BYTES, RangeShape, TextFormat, TextSpec, ViewAction, ViewBinding, ViewNode,
    WORKBENCH_MAX_DEPTH, WORKBENCH_MAX_NODES, WORKBENCH_MAX_PREFETCH_ROWS,
    WORKBENCH_MIN_GRID_COLUMN_WIDTH, valid_color, valid_non_neg_finite, valid_point,
    valid_pos_finite,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkbenchRole {
    #[default]
    Main,
    Auxiliary,
    Component {
        commands: BTreeSet<String>,
        can_run: bool,
        overlay: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentField {
    DurationMs,
    Bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentOperation {
    Trigger,
    SetBool { field: String },
}

/// The authority of one contribution. Only the field union is used for provider snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComponentContract {
    pub fields: BTreeMap<String, ComponentField>,
    pub commands: BTreeMap<String, ComponentOperation>,
}
impl ComponentContract {
    pub fn dynamic(&self) -> bool {
        !self.fields.is_empty() || !self.commands.is_empty()
    }

    pub fn merge(&mut self, other: &Self, file: &str) -> Result<(), WorkbenchDiagnostic> {
        let conflict = |path: String| WorkbenchDiagnostic {
            file: file.into(),
            path,
            code: "component_signature_conflict",
            message: "use the same field type and command input across all contributions".into(),
        };
        for (key, value) in &other.fields {
            if self.fields.get(key).is_some_and(|v| v != value) {
                return Err(conflict(format!("field.{key}")));
            }
        }
        for (key, value) in &other.commands {
            if self.commands.get(key).is_some_and(|v| v != value) {
                return Err(conflict(format!("target.{key}")));
            }
        }
        self.fields.extend(other.fields.clone());
        self.commands.extend(other.commands.clone());
        Ok(())
    }
}

/// Validation context supplied by the host or packager CLI when validating a workbench view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchValidationContext {
    pub source_ids: BTreeSet<String>,
    pub role: WorkbenchRole,
    /// Auxiliary window IDs declared in `WorkbenchSpec.auxiliary`.
    pub auxiliary_ids: BTreeSet<String>,
    /// Optional packaged asset inventory (`assets/...`) used to verify `SvgDecor.asset` existence.
    pub available_assets: Option<BTreeSet<String>>,
    /// Optional default locale message keys used to verify `message_key` references.
    pub default_locale_keys: Option<BTreeSet<String>>,
}

/// Structured diagnostic produced by [`validate_workbench_view`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchDiagnostic {
    pub file: String,
    pub path: String,
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for WorkbenchDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: [{}] {}",
            self.file, self.path, self.code, self.message
        )
    }
}

/// Derived read/action/region summary computed by [`validate_workbench_view`] for the
/// host's native install/activation consent UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DerivedWorkbenchScope {
    pub uses_catalog: bool,
    pub component: ComponentContract,
    pub bindings: BTreeSet<ViewBinding>,
    pub actions: BTreeSet<ViewAction>,
    pub auxiliary_targets: BTreeSet<String>,
    pub region_ids: BTreeSet<String>,
    pub slot_accepts: BTreeSet<String>,
    pub has_viewport: bool,
    pub has_content_panel: bool,
    pub uses_workbench_ext: bool,
    pub node_count: usize,
}

fn is_extended_playback_binding(binding: &ViewBinding) -> bool {
    matches!(
        binding,
        ViewBinding::PlaybackDuration
            | ViewBinding::PlaybackPaused
            | ViewBinding::PlaybackBuffering
            | ViewBinding::PlaybackSeekable
            | ViewBinding::PlaybackVolume
            | ViewBinding::PlaybackMuted
            | ViewBinding::PlaybackMode
            | ViewBinding::AudioCodec
            | ViewBinding::AudioSampleRate
            | ViewBinding::AudioChannels
            | ViewBinding::AudioBitDepth
            | ViewBinding::AudioBitrate
            | ViewBinding::AudioFormat
            | ViewBinding::AudioLevels
            | ViewBinding::AudioSpectrum
            | ViewBinding::TimedText
            | ViewBinding::PlaybackVariant
            | ViewBinding::PlaybackList
            | ViewBinding::MediaCreator
            | ViewBinding::MediaCollection
            | ViewBinding::MediaCover
            | ViewBinding::ItemCreator
            | ViewBinding::ItemCollection
            | ViewBinding::ItemUnavailableReason
            | ViewBinding::GroupProgress
    )
}

fn is_extended_playback_action(action: &ViewAction) -> bool {
    matches!(
        action,
        ViewAction::OpenPrevious
            | ViewAction::OpenNext
            | ViewAction::ToggleMute
            | ViewAction::CyclePlaybackMode
            | ViewAction::SetVolume
            | ViewAction::ChooseVariant
            | ViewAction::ChoosePlaybackMode
            | ViewAction::PlayGroup
            | ViewAction::PlayFromBeginning
            | ViewAction::ResumeEntry
            | ViewAction::QueueNext
            | ViewAction::ReplaceQueue
            | ViewAction::RetryStream
            | ViewAction::CancelGroup
    )
}

impl DerivedWorkbenchScope {
    pub(super) fn requires_extended_playback(&self) -> bool {
        self.bindings.iter().any(is_extended_playback_binding)
            || self.actions.iter().any(is_extended_playback_action)
    }
}

#[derive(Clone, Copy)]
struct VisitCtx<'a> {
    depth: usize,
    in_canvas: bool,
    collection: Option<ViewBinding>,
    in_region_fallback: bool,
    enclosing_pages: &'a [BTreeSet<String>],
}

impl<'a> VisitCtx<'a> {
    fn child(self) -> Self {
        Self {
            depth: self.depth + 1,
            ..self
        }
    }

    fn item_child(self, binding: ViewBinding) -> Self {
        Self {
            depth: self.depth + 1,
            collection: Some(binding),
            ..self
        }
    }

    fn region_fallback_child(self) -> Self {
        Self {
            depth: self.depth + 1,
            in_region_fallback: true,
            ..self
        }
    }

    fn with_pages<'b>(self, enclosing_pages: &'b [BTreeSet<String>]) -> VisitCtx<'b> {
        VisitCtx {
            depth: self.depth + 1,
            in_canvas: self.in_canvas,
            collection: self.collection,
            in_region_fallback: self.in_region_fallback,
            enclosing_pages,
        }
    }
}

struct Validator<'a> {
    file: &'a str,
    ctx: &'a WorkbenchValidationContext,
    diagnostics: Vec<WorkbenchDiagnostic>,
    scope: DerivedWorkbenchScope,
    region_ids: BTreeSet<String>,
    fixed_sources: BTreeSet<(String, Option<String>)>,
    reported_max_nodes: bool,
}

impl<'a> Validator<'a> {
    fn err(&mut self, path: &str, code: &'static str, message: impl Into<String>) {
        self.diagnostics.push(WorkbenchDiagnostic {
            file: self.file.to_owned(),
            path: path.to_owned(),
            code,
            message: message.into(),
        });
    }

    fn check_opt_id(&mut self, path: &str, id: Option<&str>) {
        if let Some(raw) = id
            && !is_valid_id(raw)
        {
            self.err(path, "invalid_id", format!("invalid node id `{raw}`"));
        }
    }

    fn check_interactive_id(&mut self, path: &str, id: &str, page_ids: &mut BTreeSet<String>) {
        if !is_valid_id(id) {
            self.err(path, "invalid_id", format!("invalid interactive id `{id}`"));
            return;
        }
        if !page_ids.insert(id.to_owned()) {
            self.err(
                path,
                "duplicate_id",
                format!("duplicate interactive id `{id}` within the same view/page"),
            );
        }
    }

    fn check_opt_color(&mut self, path: &str, field: &str, color: Option<&Color>) {
        if let Some(c) = color
            && !valid_color(c)
        {
            self.err(path, "invalid_color", format!("invalid color in `{field}`"));
        }
    }

    fn check_text_spec(&mut self, path: &str, spec: &TextSpec, collection: Option<ViewBinding>) {
        if spec.bind.is_none() && spec.value.is_none() && spec.message_key.is_none() {
            self.err(
                path,
                "empty_text_spec",
                "text spec must specify at least one of `bind`, `value`, or `message_key`",
            );
        }
        if let Some(bind) = spec.bind {
            self.check_text_binding(path, bind, collection);
        }
        if let Some(val) = &spec.value {
            self.check_text_literal(path, val);
        }
        if let Some(key) = &spec.message_key {
            self.check_message_key(path, key);
        }
    }

    fn check_text_binding(
        &mut self,
        path: &str,
        bind: ViewBinding,
        collection: Option<ViewBinding>,
    ) {
        if bind.is_collection()
            || bind.is_image()
            || matches!(
                bind,
                ViewBinding::MediaCover
                    | ViewBinding::PlaybackList
                    | ViewBinding::AudioLevels
                    | ViewBinding::AudioSpectrum
                    | ViewBinding::TimedText
            )
        {
            self.err(
                path,
                "invalid_text_binding",
                format!("binding `{}` cannot be rendered as text", bind.as_str()),
            );
            return;
        }
        if bind.is_item_scoped() && collection.is_none() {
            self.err(
                path,
                "item_binding_outside_template",
                format!(
                    "item-scoped binding `{}` is only valid inside `list.item` or `grid.item`",
                    bind.as_str()
                ),
            );
            return;
        }
        self.scope.uses_catalog |= matches!(
            bind,
            ViewBinding::ItemSubtitle
                | ViewBinding::ItemBadge
                | ViewBinding::ItemDescription
                | ViewBinding::SelectionSubtitle
                | ViewBinding::SelectionBadge
                | ViewBinding::SelectionDescription
        );
        if collection != Some(ViewBinding::SourceEntries)
            && matches!(
                bind,
                ViewBinding::ItemCreator
                    | ViewBinding::ItemSubtitle
                    | ViewBinding::ItemBadge
                    | ViewBinding::ItemDescription
                    | ViewBinding::ItemCollection
                    | ViewBinding::ItemUnavailableReason
            )
        {
            self.err(
                path,
                "entry_binding_context",
                format!(
                    "binding `{}` requires a `source.entries` template",
                    bind.as_str()
                ),
            );
            return;
        }
        self.scope.bindings.insert(bind);
    }

    fn check_text_literal(&mut self, path: &str, val: &str) {
        if val.len() > MAX_TEXT_VALUE_BYTES || has_disallowed_single_line_char(val) {
            self.err(
                path,
                "invalid_text_value",
                "text value exceeds 256 bytes or contains disallowed control/bidi characters",
            );
        }
    }

    fn check_message_key(&mut self, path: &str, key: &str) {
        if !is_valid_id(key) {
            self.err(
                path,
                "invalid_locale_key",
                format!("invalid locale message key `{key}`"),
            );
            return;
        }
        if let Some(default_keys) = &self.ctx.default_locale_keys
            && !default_keys.contains(key)
        {
            self.err(
                path,
                "missing_locale_key",
                format!("message_key `{key}` not found in default locale catalog"),
            );
        }
    }

    fn visit(
        &mut self,
        node: &ViewNode,
        path: &str,
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) -> usize {
        let source = match node {
            ViewNode::List {
                source,
                title,
                bind,
                ..
            }
            | ViewNode::Grid {
                source,
                title,
                bind,
                ..
            } => {
                if source.is_some() && *bind != ViewBinding::SourceEntries {
                    self.err(path, "catalog_source", "expected source.entries");
                }
                if let Some(t) = title {
                    self.scope.uses_catalog = true;
                    self.check_text_literal(path, t);
                }
                if let ViewNode::Grid {
                    max_rows: Some(n), ..
                } = node
                {
                    self.scope.uses_catalog = true;
                    if !(1..=16).contains(n) || *bind != ViewBinding::SourceEntries {
                        self.err(path, "max_rows", "expected 1..16 rows of source.entries");
                    }
                }
                source
            }
            ViewNode::Button { source, action, .. } => {
                if source.is_some()
                    && (*action != ViewAction::BrowseSource || vctx.collection.is_some())
                {
                    self.err(path, "catalog_source", "expected standalone browse_source");
                }
                source
            }
            ViewNode::SearchField { source, .. } => source,
            _ => &None,
        };
        if let Some(source) = source {
            if self
                .fixed_sources
                .insert((source.source_id.clone(), source.folder_id.clone()))
                && self.fixed_sources.len() == 5
            {
                self.err(
                    path,
                    "catalog_source_limit",
                    "at most four distinct fixed directories per page",
                );
            }
            self.scope.uses_catalog = true;
            self.scope.bindings.insert(ViewBinding::SourceEntries);
            if self.ctx.role != WorkbenchRole::Main
                || !self.ctx.source_ids.contains(&source.source_id)
                || source
                    .folder_id
                    .as_ref()
                    .is_some_and(|s| s.is_empty() || s.len() > 4096 || s.contains('\0'))
            {
                self.err(
                    path,
                    "catalog_source",
                    "use a declared source and a valid folder",
                );
            }
        }
        self.scope.node_count += 1;
        if self.scope.node_count > WORKBENCH_MAX_NODES {
            if !self.reported_max_nodes {
                self.reported_max_nodes = true;
                self.err(
                    path,
                    "max_nodes",
                    format!("view exceeds maximum node count of {WORKBENCH_MAX_NODES}"),
                );
            }
            return 0;
        }
        if vctx.depth > WORKBENCH_MAX_DEPTH {
            self.err(
                path,
                "max_depth",
                format!("view exceeds maximum nesting depth of {WORKBENCH_MAX_DEPTH}"),
            );
            return 0;
        }

        match node {
            ViewNode::Canvas { .. } | ViewNode::Flow { .. } | ViewNode::Pages { .. } => {
                self.visit_container(node, path, vctx, page_ids)
            }
            ViewNode::List { .. } | ViewNode::Grid { .. } => {
                self.visit_collection(node, path, vctx, page_ids)
            }
            ViewNode::SearchField { id, .. }
            | ViewNode::SourceFilters { id }
            | ViewNode::NumberGrid { id, .. }
            | ViewNode::SiblingPicker { id } => {
                self.scope.uses_catalog = true;
                self.scope.bindings.insert(ViewBinding::SourceEntries);
                self.check_interactive_id(path, id, page_ids);
                if self.ctx.role != WorkbenchRole::Main
                    || vctx.collection.is_some()
                    || vctx.in_region_fallback
                    || vctx.in_canvas
                    || vctx.enclosing_pages.is_empty()
                {
                    self.err(
                        path,
                        "catalog_context",
                        "catalog controls require a main flow inside pages",
                    );
                }
                match node {
                    ViewNode::SearchField {
                        placeholder,
                        target,
                        ..
                    } => {
                        self.check_text_literal(path, placeholder);
                        self.validate_button_target(
                            path,
                            ViewAction::NavigateTo,
                            Some(target),
                            vctx.enclosing_pages,
                        );
                    }
                    ViewNode::NumberGrid { bind, target, .. } => {
                        if *bind != ViewBinding::SourceEntries {
                            self.err(path, "number_grid", "requires source.entries");
                        }
                        self.scope.actions.insert(ViewAction::PlayEntry);
                        self.validate_button_target(
                            path,
                            ViewAction::PlayEntry,
                            target.as_deref(),
                            vctx.enclosing_pages,
                        );
                    }
                    _ => {}
                }
                0
            }
            ViewNode::TimedText { id }
            | ViewNode::AudioLevels { id }
            | ViewNode::AudioSpectrum { id } => {
                self.check_interactive_id(path, id, page_ids);
                let binding = match node {
                    ViewNode::TimedText { .. } => ViewBinding::TimedText,
                    ViewNode::AudioLevels { .. } => ViewBinding::AudioLevels,
                    _ => ViewBinding::AudioSpectrum,
                };
                if vctx.collection.is_some()
                    || vctx.in_canvas
                    || vctx.in_region_fallback
                    || matches!(self.ctx.role, WorkbenchRole::Component { .. })
                    || !self.scope.bindings.insert(binding)
                {
                    self.err(
                        path,
                        "media_view_context",
                        "declare each media view once in a main or auxiliary flow",
                    );
                }
                0
            }
            ViewNode::PlaybackList { id } | ViewNode::MediaCover { id, .. } => {
                self.check_interactive_id(path, id, page_ids);
                if vctx.collection.is_some() || vctx.in_canvas || vctx.in_region_fallback {
                    self.err(
                        path,
                        "playback_node_context",
                        "place host playback nodes in a flow outside item templates and region fallbacks",
                    );
                }
                if let ViewNode::MediaCover { size, .. } = node {
                    if !(16..=160).contains(size) {
                        self.err(
                            path,
                            "cover_size",
                            "cover size must be 16 to 160 logical pixels",
                        );
                    }
                    self.scope.bindings.insert(ViewBinding::MediaCover);
                } else if self.ctx.role != WorkbenchRole::Main
                    || !self.scope.bindings.insert(ViewBinding::PlaybackList)
                {
                    self.err(
                        path,
                        "playlist_context",
                        "declare at most one playback list in the main layout",
                    );
                }
                0
            }
            ViewNode::ComponentValue { id, field, .. } => {
                self.check_interactive_id(path, id, page_ids);
                self.component(path, vctx, Some((field, ComponentField::DurationMs)), None);
                0
            }
            ViewNode::ComponentSwitch {
                id,
                field,
                target,
                label,
                ..
            } => {
                self.check_interactive_id(path, id, page_ids);
                self.check_text_spec(&format!("{path}.label"), label, None);
                self.component(
                    path,
                    vctx,
                    Some((field, ComponentField::Bool)),
                    Some((
                        target,
                        ComponentOperation::SetBool {
                            field: field.clone(),
                        },
                    )),
                );
                0
            }
            ViewNode::Range { .. } | ViewNode::Button { .. } => {
                self.visit_control(node, path, vctx, page_ids);
                0
            }
            ViewNode::ContentPanel { .. }
            | ViewNode::Viewport { .. }
            | ViewNode::Slot { .. }
            | ViewNode::Region { .. } => self.visit_host_surface(node, path, vctx, page_ids),
            ViewNode::Text { .. } | ViewNode::SvgDecor { .. } | ViewNode::Line { .. } => {
                self.visit_leaf(node, path, vctx);
                0
            }
        }
    }

    fn visit_children_counting_viewports(
        &mut self,
        path: &str,
        children: &[ViewNode],
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) -> usize {
        let mut viewports = 0usize;
        let child_ctx = vctx.child();
        for (idx, child) in children.iter().enumerate() {
            let child_path = format!("{path}.children[{idx}]");
            viewports += self.visit(child, &child_path, child_ctx, page_ids);
        }
        if viewports > 1 {
            self.err(
                path,
                "duplicate_viewport",
                "at most one viewport may be active simultaneously in a layout",
            );
        }
        viewports
    }

    fn visit_container(
        &mut self,
        node: &ViewNode,
        path: &str,
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) -> usize {
        match node {
            ViewNode::Canvas {
                id,
                size,
                background,
                children,
            } => {
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "container_in_region",
                        "`canvas` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_opt_id(path, id.as_deref());
                if !valid_pos_finite(size[0], MAX_CANVAS_EXTENT)
                    || !valid_pos_finite(size[1], MAX_CANVAS_EXTENT)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "canvas size must be finite and > 0 (<= 4096)",
                    );
                }
                self.check_opt_color(path, "background", background.as_ref());
                self.visit_children_counting_viewports(
                    path,
                    children,
                    VisitCtx {
                        in_canvas: true,
                        ..vctx
                    },
                    page_ids,
                )
            }
            ViewNode::Flow {
                id,
                direction: _,
                layout_direction,
                align,
                compact_below,
                gap,
                padding,
                padding_start,
                padding_end,
                background,
                children,
            } => {
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "container_in_region",
                        "`flow` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_opt_id(path, id.as_deref());
                if layout_direction.is_some()
                    || align.is_some()
                    || padding_start.is_some()
                    || padding_end.is_some()
                {
                    self.scope.uses_workbench_ext = true;
                }
                if let Some(cb) = compact_below
                    && !valid_pos_finite(*cb, MAX_CANVAS_EXTENT)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "flow compact_below must be finite and > 0",
                    );
                }
                if let Some(g) = gap
                    && !valid_non_neg_finite(*g, 512.0)
                {
                    self.err(path, "invalid_geometry", "flow gap must be finite and >= 0");
                }
                if let Some(p) = padding
                    && !valid_non_neg_finite(*p, 512.0)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "flow padding must be finite and >= 0",
                    );
                }
                if let Some(ps) = padding_start
                    && !valid_non_neg_finite(*ps, 512.0)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "flow padding_start must be finite and >= 0",
                    );
                }
                if let Some(pe) = padding_end
                    && !valid_non_neg_finite(*pe, 512.0)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "flow padding_end must be finite and >= 0",
                    );
                }
                self.check_opt_color(path, "background", background.as_ref());
                self.visit_children_counting_viewports(path, children, vctx, page_ids)
            }
            ViewNode::Pages {
                id,
                start,
                children,
            } => self.visit_pages(path, id.as_deref(), start, children, vctx, page_ids),
            _ => unreachable!("visit_container only receives container nodes"),
        }
    }

    fn visit_pages(
        &mut self,
        path: &str,
        id: Option<&str>,
        start: &str,
        children: &[ViewNode],
        vctx: VisitCtx<'_>,
        page_ids: &BTreeSet<String>,
    ) -> usize {
        if vctx.in_region_fallback {
            self.err(
                path,
                "container_in_region",
                "`pages` is forbidden inside decorative `region.fallback`",
            );
        }
        if vctx.collection.is_some() {
            self.err(
                path,
                "pages_in_template",
                "`pages` is forbidden inside repeating `list.item` or `grid.item`",
            );
        }
        self.check_opt_id(path, id);
        if children.is_empty() {
            self.err(
                path,
                "empty_pages",
                "pages container must declare at least one child page",
            );
            return 0;
        }
        let mut child_page_ids = BTreeSet::new();
        for (idx, child) in children.iter().enumerate() {
            let child_path = format!("{path}.children[{idx}]");
            match child.id() {
                Some(pid) if is_valid_id(pid) => {
                    if !child_page_ids.insert(pid.to_owned()) {
                        self.err(
                            &child_path,
                            "duplicate_page_id",
                            format!("duplicate page id `{pid}` in pages container"),
                        );
                    }
                }
                Some(pid) => {
                    self.err(
                        &child_path,
                        "invalid_page_id",
                        format!("invalid page id `{pid}`"),
                    );
                }
                None => {
                    self.err(
                        &child_path,
                        "missing_page_id",
                        "direct child of `pages` must declare a valid `id`",
                    );
                }
            }
        }
        if !is_valid_id(start) || !child_page_ids.contains(start) {
            self.err(
                path,
                "unknown_pages_start",
                format!("pages.start `{start}` does not match any child page id"),
            );
        }
        let mut next_enclosing = vctx.enclosing_pages.to_vec();
        next_enclosing.push(child_page_ids);
        let child_ctx = vctx.with_pages(&next_enclosing);
        let mut max_viewports = 0usize;
        for (idx, child) in children.iter().enumerate() {
            let child_path = format!("{path}.children[{idx}]");
            let mut child_scope_ids = page_ids.clone();
            let outer_sources = std::mem::take(&mut self.fixed_sources);
            let child_vp = self.visit(child, &child_path, child_ctx, &mut child_scope_ids);
            self.fixed_sources = outer_sources;
            max_viewports = max_viewports.max(child_vp);
        }
        max_viewports
    }

    fn check_collection_common(
        &mut self,
        kind: &str,
        path: &str,
        id: &str,
        bind: ViewBinding,
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) {
        if vctx.in_region_fallback {
            self.err(
                path,
                "interactive_in_region",
                format!(
                    "interactive collection `{kind}` is forbidden inside decorative `region.fallback`"
                ),
            );
        }
        if vctx.collection.is_some() {
            self.err(
                path,
                "collection_in_template",
                format!(
                    "repeating collection `{kind}` is forbidden inside `list.item` or `grid.item`"
                ),
            );
        }
        self.check_interactive_id(path, id, page_ids);
        if !bind.is_collection() {
            self.err(
                path,
                "invalid_collection_binding",
                format!(
                    "{kind} `{id}` must bind to `media.sources` or `source.entries`, got `{}`",
                    bind.as_str()
                ),
            );
        } else {
            self.scope.bindings.insert(bind);
        }
    }

    fn visit_collection(
        &mut self,
        node: &ViewNode,
        path: &str,
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) -> usize {
        match node {
            ViewNode::List { id, bind, item, .. } => {
                self.check_collection_common("list", path, id, *bind, vctx, page_ids);
                let item_path = format!("{path}.item");
                let mut item_ids = BTreeSet::new();
                self.visit(item, &item_path, vctx.item_child(*bind), &mut item_ids)
            }
            ViewNode::Grid {
                id,
                bind,
                min_column_width,
                gap,
                prefetch_rows,
                item,
                ..
            } => {
                self.check_collection_common("grid", path, id, *bind, vctx, page_ids);
                if !min_column_width.is_finite()
                    || *min_column_width < WORKBENCH_MIN_GRID_COLUMN_WIDTH
                    || *min_column_width > 2048.0
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "grid min_column_width must be finite and in 48..=2048",
                    );
                }
                if !valid_non_neg_finite(*gap, 256.0) {
                    self.err(path, "invalid_geometry", "grid gap must be finite and >= 0");
                }
                if let Some(p) = prefetch_rows
                    && *p > WORKBENCH_MAX_PREFETCH_ROWS
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        format!("grid prefetch_rows must be <= {WORKBENCH_MAX_PREFETCH_ROWS}"),
                    );
                }
                let item_path = format!("{path}.item");
                let mut item_ids = BTreeSet::new();
                self.visit(item, &item_path, vctx.item_child(*bind), &mut item_ids)
            }
            _ => unreachable!("visit_collection only receives collection nodes"),
        }
    }

    fn visit_control(
        &mut self,
        node: &ViewNode,
        path: &str,
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) {
        // Auxiliary views render readouts only. A repeated item has no unique
        // pointer-capture target for a global transport control.
        if let ViewNode::Button { action, .. } | ViewNode::Range { action, .. } = node
            && is_extended_playback_action(action)
            && (self.ctx.role == WorkbenchRole::Auxiliary
                || vctx.collection.is_some_and(|collection| {
                    collection != ViewBinding::SourceEntries
                        || !matches!(
                            action,
                            ViewAction::PlayGroup
                                | ViewAction::PlayFromBeginning
                                | ViewAction::ResumeEntry
                                | ViewAction::QueueNext
                        )
                })
                || (self.ctx.role != WorkbenchRole::Main
                    && matches!(
                        action,
                        ViewAction::ReplaceQueue
                            | ViewAction::QueueNext
                            | ViewAction::PlayGroup
                            | ViewAction::CancelGroup
                            | ViewAction::RetryStream
                    )))
        {
            self.err(
                path,
                "playback_control_context",
                format!("action `{}` is unavailable here. Use a main layout or a supported `source.entries` action", action.as_str()),
            );
        }
        match node {
            ViewNode::Range {
                id,
                bind,
                action,
                step,
                shape,
                hit_width,
                track,
                fill,
                label,
            } => {
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "interactive_in_region",
                        "interactive `range` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if !matches!(
                    bind,
                    ViewBinding::PlaybackPosition | ViewBinding::PlaybackVolume
                ) {
                    self.err(
                        path,
                        "invalid_range_binding",
                        format!("range `{id}` cannot bind `{}`", bind.as_str()),
                    );
                }
                if !matches!(
                    (bind, action),
                    (ViewBinding::PlaybackPosition, ViewAction::SeekAbsolute)
                        | (ViewBinding::PlaybackVolume, ViewAction::SetVolume)
                ) {
                    self.err(
                        path,
                        "invalid_range_action",
                        format!("range `{id}` requires `playback.position` with `seek_absolute` or `playback.volume` with `set_volume`"),
                    );
                } else {
                    self.scope.bindings.insert(*bind);
                    self.scope.actions.insert(*action);
                }
                if *action == ViewAction::SetVolume && !matches!(shape, RangeShape::Bar { .. }) {
                    self.err(path, "invalid_range_shape", "volume control requires a bar");
                }
                let max_step = if *action == ViewAction::SetVolume {
                    200.0
                } else {
                    3600.0
                };
                if !step.is_finite() || *step <= 0.0 || *step > max_step {
                    self.err(
                        path,
                        "invalid_geometry",
                        format!("range step must be finite and > 0 (<= {max_step})"),
                    );
                }
                self.validate_range_shape(path, shape);
                if let Some(hw) = hit_width
                    && !valid_pos_finite(*hw, MAX_STROKE_WIDTH)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "range hit_width must be finite and > 0",
                    );
                }
                self.check_opt_color(path, "track", track.as_ref());
                self.check_opt_color(path, "fill", fill.as_ref());
                if let Some(lbl) = label {
                    let lbl_path = format!("{path}.label");
                    self.check_text_spec(&lbl_path, lbl, vctx.collection);
                }
            }
            ViewNode::Button {
                id,
                action,
                target,
                label,
                image,
                shape,
                fill,
                foreground,
                icon,
                folder_target,
                subtitle,
                badge,
                show_progress,
                ..
            } => {
                if let Some(dest) = folder_target {
                    self.scope.uses_catalog = true;
                    if *action != ViewAction::OpenEntry
                        || vctx.collection != Some(ViewBinding::SourceEntries)
                    {
                        self.err(
                            path,
                            "folder_target",
                            "requires open_entry on a source entry",
                        );
                    }
                    self.validate_button_target(
                        path,
                        ViewAction::NavigateTo,
                        Some(dest),
                        vctx.enclosing_pages,
                    );
                }
                if subtitle.is_some() || badge.is_some() || *show_progress {
                    self.scope.uses_catalog = true;
                    if image.is_none() || vctx.collection != Some(ViewBinding::SourceEntries) {
                        self.err(path, "poster_context", "requires a source entry poster");
                    }
                    for text in [subtitle, badge].into_iter().flatten() {
                        self.check_text_spec(path, text, vctx.collection);
                    }
                }
                if *action == ViewAction::RunEntryAction {
                    self.scope.uses_catalog = true;
                    if label.is_some()
                        || self.ctx.role != WorkbenchRole::Main
                        || vctx.in_canvas
                        || target.as_deref().is_none_or(|t| !is_valid_id(t))
                    {
                        self.err(
                            path,
                            "entry_action",
                            "use a declared action id and its original label",
                        );
                    }
                }
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "interactive_in_region",
                        "interactive `button` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if *action == ViewAction::SeekAbsolute {
                    self.err(
                        path,
                        "button_seek_absolute",
                        "button cannot use `seek_absolute`; use `range` instead",
                    );
                } else if *action == ViewAction::SetVolume {
                    self.err(
                        path,
                        "button_set_volume",
                        "button cannot use `set_volume`, use a bar range",
                    );
                } else {
                    self.scope.actions.insert(*action);
                }
                if *action == ViewAction::InvokeComponentCommand {
                    if label.is_none() || shape.is_some() {
                        self.err(path, "component_button", "provide a labelled flow button");
                    }
                    self.component(
                        path,
                        vctx,
                        None,
                        Some((
                            target.as_deref().unwrap_or_default(),
                            ComponentOperation::Trigger,
                        )),
                    );
                } else {
                    self.validate_button_target(
                        path,
                        *action,
                        target.as_deref(),
                        vctx.enclosing_pages,
                    );
                }
                if let Some(lbl) = label {
                    let lbl_path = format!("{path}.label");
                    self.check_text_spec(&lbl_path, lbl, vctx.collection);
                }
                if let Some(img) = image {
                    self.validate_button_image(path, img, vctx.collection.is_some());
                }
                if let Some(btn_shape) = shape {
                    self.validate_button_shape(path, btn_shape);
                }
                self.check_opt_color(path, "fill", fill.as_ref());
                self.check_opt_color(path, "foreground", foreground.as_ref());
                if let Some(ic) = icon
                    && !is_valid_id(ic)
                {
                    self.err(path, "invalid_icon", format!("invalid button icon `{ic}`"));
                }
            }
            _ => unreachable!("visit_control only receives Range or Button"),
        }
    }

    fn validate_range_shape(&mut self, path: &str, shape: &RangeShape) {
        match shape {
            RangeShape::Arc {
                center,
                radius,
                start_deg,
                sweep_deg,
                width,
            } => {
                if !valid_point(*center)
                    || !valid_pos_finite(*radius, 2048.0)
                    || !start_deg.is_finite()
                    || start_deg.abs() > 720.0
                    || !sweep_deg.is_finite()
                    || *sweep_deg == 0.0
                    || sweep_deg.abs() > 360.0
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "range arc requires finite center, radius > 0, width > 0, and non-zero sweep_deg in -360..=360",
                    );
                }
            }
            RangeShape::Bar {
                width,
                height,
                radius,
            } => {
                if !valid_pos_finite(*width, MAX_CANVAS_EXTENT)
                    || !valid_pos_finite(*height, 512.0)
                    || radius.is_some_and(|r| !valid_non_neg_finite(r, 256.0))
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "range bar requires finite width > 0, height > 0, and radius >= 0",
                    );
                }
            }
        }
    }

    fn component(
        &mut self,
        path: &str,
        ctx: VisitCtx<'_>,
        field: Option<(&str, ComponentField)>,
        command: Option<(&str, ComponentOperation)>,
    ) {
        let WorkbenchRole::Component {
            commands,
            can_run,
            overlay,
        } = &self.ctx.role
        else {
            self.err(path, "component_role", "use a component slot view");
            return;
        };
        if ctx.collection.is_some() || ctx.in_region_fallback || ctx.in_canvas {
            self.err(
                path,
                "component_layout",
                "use ordinary component flow outside lists and decoration",
            );
            return;
        }
        if !can_run {
            self.err(
                path,
                "component_runtime",
                "declare API >= 0.1.2, a Wasm entry and component_use subscription",
            );
            return;
        }
        let mut contract = ComponentContract::default();
        if let Some((id, ty)) = field {
            if !is_valid_id(id) {
                self.err(
                    &format!("{path}.field"),
                    "component_field",
                    "use a local field ID",
                );
                return;
            }
            if ty == ComponentField::Bool && !overlay {
                self.err(
                    &format!("{path}.presentation"),
                    "component_overlay",
                    "declare ui_overlay permission",
                );
                return;
            }
            contract.fields.insert(id.to_owned(), ty);
        }
        if let Some((target, op)) = command {
            if !commands.contains(target) {
                self.err(
                    &format!("{path}.target"),
                    "component_command",
                    format!("declare local command {target:?} in commands"),
                );
                return;
            }
            contract.commands.insert(target.to_owned(), op);
        }
        if let Err(mut diagnostic) = self.scope.component.merge(&contract, self.file) {
            diagnostic.path = format!("{path}.{}", diagnostic.path);
            self.diagnostics.push(diagnostic);
        }
    }

    fn validate_button_target(
        &mut self,
        path: &str,
        action: ViewAction,
        target: Option<&str>,
        enclosing_pages: &[BTreeSet<String>],
    ) {
        match action {
            ViewAction::OpenAuxiliary => {
                if self.ctx.role != WorkbenchRole::Main {
                    self.err(
                        path,
                        "auxiliary_nested_open",
                        "`open_auxiliary` is forbidden inside auxiliary views",
                    );
                }
                match target {
                    Some(aux_id) if self.ctx.auxiliary_ids.contains(aux_id) => {
                        self.scope.auxiliary_targets.insert(aux_id.to_owned());
                    }
                    Some(aux_id) => {
                        self.err(
                            path,
                            "unknown_auxiliary_target",
                            format!(
                                "`open_auxiliary` target `{aux_id}` is not declared in workbench.auxiliary"
                            ),
                        );
                    }
                    None => {
                        self.err(
                            path,
                            "missing_auxiliary_target",
                            "`open_auxiliary` requires `target` referencing workbench.auxiliary",
                        );
                    }
                }
            }
            ViewAction::RunEntryAction => {}
            ViewAction::NavigateTo => match target {
                Some(page_id) if resolves_enclosing_page(enclosing_pages, page_id) => {}
                Some(page_id) => {
                    self.err(
                        path,
                        "unknown_page_target",
                        format!(
                            "`navigate_to` target `{page_id}` does not match any page in enclosing `pages`"
                        ),
                    );
                }
                None => {
                    self.err(
                        path,
                        "missing_page_target",
                        "`navigate_to` requires a `target` page id in enclosing `pages`",
                    );
                }
            },
            a if a.is_page_navigation() => {
                if let Some(page_id) = target
                    && !resolves_enclosing_page(enclosing_pages, page_id)
                {
                    self.err(
                        path,
                        "unknown_page_target",
                        format!(
                            "action target `{page_id}` does not match any page in enclosing `pages`"
                        ),
                    );
                }
            }
            _ => {
                if target.is_some() {
                    self.err(
                        path,
                        "unexpected_action_target",
                        "this button action does not accept a `target`",
                    );
                }
            }
        }
    }

    fn validate_button_image(&mut self, path: &str, img: &ImageBindSpec, in_item: bool) {
        let img_path = format!("{path}.image");
        if !img.bind.is_image() {
            self.err(
                &img_path,
                "invalid_image_binding",
                format!(
                    "image requires `item.thumbnail` binding, got `{}`",
                    img.bind.as_str()
                ),
            );
        } else if in_item != (img.bind == ViewBinding::ItemThumbnail) {
            self.err(
                &img_path,
                "item_binding_outside_template",
                "`item.thumbnail` is only valid inside `list.item` or `grid.item`",
            );
        } else {
            self.scope.uses_catalog |= img.bind == ViewBinding::SelectionThumbnail;
            self.scope.bindings.insert(img.bind);
        }
        if let Some([aw, ah]) = img.aspect
            && (aw == 0
                || ah == 0
                || aw > 4096
                || ah > 4096
                || u64::from(aw) > u64::from(ah) * 64
                || u64::from(ah) > u64::from(aw) * 64)
        {
            self.err(
                &img_path,
                "invalid_geometry",
                "image aspect ratio components must be in 1..=4096 with ratio <= 64:1",
            );
        }
    }

    fn validate_button_shape(&mut self, path: &str, btn_shape: &ButtonShape) {
        match btn_shape {
            ButtonShape::Circle { center, radius } => {
                if !valid_point(*center) || !valid_pos_finite(*radius, 2048.0) {
                    self.err(
                        path,
                        "invalid_geometry",
                        "circle button requires finite center and radius > 0",
                    );
                }
            }
            ButtonShape::Rect {
                width,
                height,
                radius,
            } => {
                if !valid_pos_finite(*width, MAX_CANVAS_EXTENT)
                    || !valid_pos_finite(*height, 2048.0)
                    || radius.is_some_and(|r| !valid_non_neg_finite(r, 256.0))
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "rect button requires finite width > 0, height > 0, and radius >= 0",
                    );
                }
            }
        }
    }

    fn visit_host_surface(
        &mut self,
        node: &ViewNode,
        path: &str,
        vctx: VisitCtx<'_>,
        page_ids: &mut BTreeSet<String>,
    ) -> usize {
        match node {
            ViewNode::Viewport { id } => {
                self.check_interactive_id(path, id, page_ids);
                if self.ctx.role != WorkbenchRole::Main {
                    self.err(
                        path,
                        "auxiliary_viewport_forbidden",
                        "auxiliary views cannot contain a `viewport`",
                    );
                    return 0;
                }
                if vctx.collection.is_some() {
                    self.err(
                        path,
                        "viewport_in_template",
                        "`viewport` is forbidden inside repeating `list.item` or `grid.item`",
                    );
                    return 0;
                }
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "viewport_in_region",
                        "`viewport` is forbidden inside decorative `region.fallback`",
                    );
                    return 0;
                }
                self.scope.has_viewport = true;
                1
            }
            ViewNode::ContentPanel { id } => {
                self.check_interactive_id(path, id, page_ids);
                if self.ctx.role != WorkbenchRole::Main
                    || vctx.in_region_fallback
                    || vctx.collection.is_some()
                {
                    self.err(
                        path,
                        "content_panel_forbidden",
                        "content panels require an interactive main layout",
                    );
                }
                if self.scope.has_content_panel {
                    self.err(
                        path,
                        "duplicate_content_panel",
                        "a main layout can contain one content panel",
                    );
                }
                self.scope.has_content_panel = true;
                0
            }
            ViewNode::Slot { id, accept } => {
                if self.ctx.role != WorkbenchRole::Main {
                    self.err(
                        path,
                        "auxiliary_slot_forbidden",
                        "`slot` is forbidden inside auxiliary or component-slot views",
                    );
                }
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "slot_in_region",
                        "`slot` is forbidden inside decorative `region.fallback`",
                    );
                }
                if vctx.collection.is_some() {
                    self.err(
                        path,
                        "slot_in_template",
                        "`slot` is forbidden inside repeating `list.item` or `grid.item`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if !is_valid_id(accept) {
                    self.err(
                        path,
                        "invalid_slot_accept",
                        format!("invalid slot accept contract `{accept}`"),
                    );
                } else if self.ctx.role == WorkbenchRole::Main
                    && !vctx.in_region_fallback
                    && vctx.collection.is_none()
                {
                    self.scope.slot_accepts.insert(accept.clone());
                }
                0
            }
            ViewNode::Region { id, fallback } => {
                if vctx.in_region_fallback {
                    self.err(
                        path,
                        "nested_region_forbidden",
                        "nested `region` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if is_valid_id(id) {
                    if !self.region_ids.insert(id.clone()) {
                        self.err(
                            path,
                            "duplicate_region_id",
                            format!("duplicate region id `{id}` across workbench view"),
                        );
                    } else {
                        self.scope.region_ids.insert(id.clone());
                    }
                }
                let fb_ctx = vctx.region_fallback_child();
                let mut viewports = 0usize;
                for (idx, child) in fallback.iter().enumerate() {
                    let fb_path = format!("{path}.fallback[{idx}]");
                    viewports += self.visit(child, &fb_path, fb_ctx, page_ids);
                }
                viewports
            }
            _ => unreachable!("visit_host_surface only receives Viewport, Slot, or Region"),
        }
    }

    fn visit_leaf(&mut self, node: &ViewNode, path: &str, vctx: VisitCtx<'_>) {
        match node {
            ViewNode::Text {
                id,
                bind,
                value,
                message_key,
                format,
                center,
                foreground,
                font_size,
            } => {
                self.check_opt_id(path, id.as_deref());
                if bind.is_none() && value.is_none() && message_key.is_none() {
                    self.err(
                        path,
                        "empty_text",
                        "text node must specify at least one of `bind`, `value`, or `message_key`",
                    );
                }
                if let Some(b) = bind {
                    self.check_text_binding(path, *b, vctx.collection);
                    if is_extended_playback_binding(b)
                        && !matches!(
                            (*b, *format),
                            (_, None | Some(TextFormat::Plain))
                                | (ViewBinding::PlaybackDuration, Some(TextFormat::Time))
                                | (ViewBinding::PlaybackVolume, Some(TextFormat::Percent))
                        )
                    {
                        self.err(
                            &format!("{path}.format"),
                            "invalid_playback_format",
                            format!("unsupported text format for `{}`", b.as_str()),
                        );
                    }
                }
                if let Some(v) = value {
                    self.check_text_literal(path, v);
                }
                if let Some(k) = message_key {
                    self.check_message_key(path, k);
                }
                if let Some(c) = center
                    && !valid_point(*c)
                {
                    self.err(path, "invalid_geometry", "text center must be finite");
                }
                self.check_opt_color(path, "foreground", foreground.as_ref());
                if let Some(sz) = font_size
                    && (!sz.is_finite() || !(6.0..=160.0).contains(sz))
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "text font_size must be finite and in 6..=160",
                    );
                }
            }
            ViewNode::SvgDecor {
                id,
                asset,
                center,
                size,
                tint,
                rotate_clock,
            } => {
                self.check_opt_id(path, id.as_deref());
                if !is_safe_asset_path(asset, ".svg") {
                    self.err(
                        path,
                        "unsafe_svg_asset",
                        format!("svg_decor asset `{asset}` must be a safe `assets/*.svg` path"),
                    );
                } else if let Some(available) = &self.ctx.available_assets
                    && !available.contains(asset)
                {
                    self.err(
                        path,
                        "missing_svg_asset",
                        format!("svg_decor asset `{asset}` does not exist in package"),
                    );
                }
                if let Some(c) = center
                    && !valid_point(*c)
                {
                    self.err(path, "invalid_geometry", "svg_decor center must be finite");
                }
                if let Some(s) = size
                    && (!valid_pos_finite(s[0], 2048.0) || !valid_pos_finite(s[1], 2048.0))
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "svg_decor size must be finite and > 0 (<= 2048)",
                    );
                }
                self.check_opt_color(path, "tint", tint.as_ref());
                if let Some(clock) = rotate_clock {
                    self.validate_decor_clock(path, clock);
                }
            }
            ViewNode::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
            } => {
                if !x1.is_finite()
                    || !y1.is_finite()
                    || !x2.is_finite()
                    || !y2.is_finite()
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "line coordinates must be finite and width > 0",
                    );
                }
                if !valid_color(color) {
                    self.err(path, "invalid_color", "invalid color in line");
                }
            }
            _ => unreachable!("visit_leaf only receives Text, SvgDecor, or Line"),
        }
    }

    fn validate_decor_clock(&mut self, path: &str, clock: &DecorClock) {
        match clock {
            DecorClock::Static => {}
            DecorClock::EffectivePlaybackTime { period_secs } => {
                if !valid_pos_finite(*period_secs, 86_400.0) {
                    self.err(
                        path,
                        "invalid_geometry",
                        "effective_playback_time period_secs must be finite and > 0",
                    );
                }
            }
            DecorClock::MediaPosition { start_deg, end_deg } => {
                if !start_deg.is_finite()
                    || !end_deg.is_finite()
                    || start_deg.abs() > 720.0
                    || end_deg.abs() > 720.0
                    || (end_deg - start_deg).abs() > 720.0
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "media_position clock degrees must be finite and bounded",
                    );
                }
            }
        }
    }
}

fn resolves_enclosing_page(enclosing_pages: &[BTreeSet<String>], page_id: &str) -> bool {
    enclosing_pages
        .iter()
        .rev()
        .any(|pages| pages.contains(page_id))
}

/// Canonical declarative workbench view validator (shared by host loader and packager CLI).
pub fn validate_workbench_view(
    file: &str,
    root: &ViewNode,
    ctx: &WorkbenchValidationContext,
) -> Result<DerivedWorkbenchScope, Vec<WorkbenchDiagnostic>> {
    let mut validator = Validator {
        file,
        ctx,
        diagnostics: Vec::new(),
        scope: DerivedWorkbenchScope::default(),
        region_ids: BTreeSet::new(),
        fixed_sources: BTreeSet::new(),
        reported_max_nodes: false,
    };
    let mut root_ids = BTreeSet::new();
    let root_ctx = VisitCtx {
        depth: 1,
        in_canvas: false,
        collection: None,
        in_region_fallback: false,
        enclosing_pages: &[],
    };
    validator.visit(root, "root", root_ctx, &mut root_ids);
    if validator.diagnostics.is_empty() {
        Ok(validator.scope)
    } else {
        Err(validator.diagnostics)
    }
}
