//! Lightweight zero-overhead builders for declarative plugin UI (`PluginModal`,
//! `SidebarPanel`, `SidebarSection`, `StatusBadge`, `Widget`, and common commands).

mod panels;
pub use crate::workbench_view::{
    DecorRegionBuilder, ScopedSubtitleTransferBuilder, clear_workbench_region,
    execute_scoped_subtitle_transfer, set_workbench_region, submit_translated_subtitle,
};
use iris_api::{
    ButtonSpec, Color, FieldCondition, ModalAction, ModalStatus, OverlayNode, PluginModal,
    RemoteResource, SelectOption, SidebarPanel, SidebarSection, StatusBadge, TextAlign,
    ToolbarButton, ViewTimer, Widget,
    v2::{HostCommand, LogLevel},
};
pub use panels::*;

pub use iris_api::content::{
    CollectionChange, CollectionRead, ContentAction, ContentOutcome, ContentScope, SubmitKeys,
    TextContent,
};

/// Reports availability only for a dependency in the caller’s manifest.
pub fn check_dependency(
    request_id: iris_api::v2::Id,
    dependency: impl Into<String>,
) -> HostCommand {
    HostCommand::CheckDependency {
        request_id,
        dependency: dependency.into(),
    }
}

/// Requires a user interaction. Never retry an unknown outcome automatically.
pub fn deliver_text(
    request_id: iris_api::v2::Id,
    dependency: impl Into<String>,
    text: impl Into<String>,
) -> HostCommand {
    HostCommand::DeliverText {
        request_id,
        dependency: dependency.into(),
        text: text.into(),
    }
}

pub fn resolve_delivery(
    delivery_id: iris_api::v2::Id,
    outcome: iris_api::v2::DeliveryOutcome,
) -> HostCommand {
    HostCommand::ResolveDelivery {
        delivery_id,
        outcome,
    }
}

pub fn rich_text(id: impl Into<String>, content: TextContent) -> Widget {
    Widget::RichText {
        id: id.into(),
        content,
        max_lines: None,
        expandable: false,
    }
}

pub fn markdown(id: impl Into<String>, text: impl Into<String>) -> Widget {
    rich_text(id, TextContent::markdown(text))
}

pub fn collection(
    id: impl Into<String>,
    data_key: impl Into<String>,
    scope: ContentScope,
) -> Widget {
    Widget::Collection {
        id: id.into(),
        data_key: data_key.into(),
        scope,
        follow: None,
    }
}

pub fn text_area(
    id: impl Into<String>,
    draft_key: impl Into<String>,
    submit_action: impl Into<String>,
) -> Widget {
    Widget::TextArea {
        id: id.into(),
        draft_key: draft_key.into(),
        submit_action: submit_action.into(),
        initial: String::new(),
        placeholder: String::new(),
        min_rows: 2,
        max_rows: 6,
        max_chars: 4096,
        submit_keys: SubmitKeys::CommandEnter,
        attachments: None,
    }
}

/// Reply to exactly this read. An empty, unchanged page retains the revision.
pub fn collection_batch(
    request: &CollectionRead,
    changes: Vec<CollectionChange>,
    before: bool,
    after: bool,
) -> HostCommand {
    let failure = || HostCommand::CollectionError {
        mount_id: request.mount_id,
        request_id: request.request_id,
        retryable: false,
    };
    let changed = !changes.is_empty() || request.before != before || request.after != after;
    let Some(revision) = request.base_revision.0.checked_add(u64::from(changed)) else {
        return failure();
    };
    let count = changes
        .iter()
        .map(|change| match change {
            CollectionChange::Reset { rows } | CollectionChange::Insert { rows, .. } => rows.len(),
            CollectionChange::Replace { .. } => 1,
            CollectionChange::Remove { .. } => 0,
        })
        .sum::<usize>();
    let limit = iris_api::content::COLLECTION_BATCH_ROWS;
    if count > limit || changes.len() > limit {
        return failure();
    }
    let reply = HostCommand::CollectionBatch {
        batch: iris_api::content::CollectionBatch {
            mount_id: request.mount_id,
            request_id: request.request_id,
            base_revision: request.base_revision,
            revision: iris_api::v2::WireU64(revision),
            changes,
            before,
            after,
        },
    };
    let envelope = iris_api::v2::Reply::Ok { ok: vec![&reply] };
    let budget = (request.byte_budget as usize).min(iris_api::v2::MESSAGE_LIMIT);
    if crate::json::encode(&envelope, budget).is_err() {
        failure()
    } else {
        reply
    }
}

pub fn content_result(
    action: &ContentAction,
    outcome: ContentOutcome,
    message: Option<String>,
) -> HostCommand {
    HostCommand::ContentResult {
        invocation_id: action.invocation_id,
        outcome,
        message,
    }
}

pub fn toast(message: impl Into<String>) -> HostCommand {
    HostCommand::ShowToast {
        message: message.into(),
    }
}

pub fn log(level: LogLevel, message: impl Into<String>) -> HostCommand {
    HostCommand::Log {
        level,
        message: message.into(),
    }
}

pub fn close_modal(id: Option<String>) -> HostCommand {
    HostCommand::CloseModal { id }
}

pub fn button_spec(
    label: impl Into<String>,
    action_id: impl Into<String>,
    accent: bool,
) -> ButtonSpec {
    ButtonSpec {
        label: label.into(),
        action_id: action_id.into(),
        icon: None,
        accent,
        color: None,
        disabled: false,
        tooltip: None,
    }
}

pub fn icon_button_spec(
    label: impl Into<String>,
    action_id: impl Into<String>,
    icon: impl Into<String>,
    accent: bool,
) -> ButtonSpec {
    ButtonSpec {
        label: label.into(),
        action_id: action_id.into(),
        icon: Some(icon.into()),
        accent,
        color: None,
        disabled: false,
        tooltip: None,
    }
}

pub fn set_statuses(badges: Vec<StatusBadge>) -> HostCommand {
    HostCommand::SetStatuses { badges }
}

pub fn set_toolbar(buttons: Vec<ToolbarButton>) -> HostCommand {
    HostCommand::SetToolbar { buttons }
}

pub fn select_option(value: impl Into<String>, label: impl Into<String>) -> SelectOption {
    SelectOption {
        value: value.into(),
        label: label.into(),
    }
}

/// Builder for a control-bar [`StatusBadge`].
pub struct StatusBadgeBuilder {
    badge: StatusBadge,
}

impl StatusBadgeBuilder {
    pub fn new(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            badge: StatusBadge {
                id: id.into(),
                text: text.into(),
                tooltip: None,
                accent: false,
                action_id: None,
                color: None,
            },
        }
    }

    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.badge.tooltip = Some(tooltip.into());
        self
    }

    pub fn accent(mut self, accent: bool) -> Self {
        self.badge.accent = accent;
        self
    }

    pub fn action(mut self, action_id: impl Into<String>) -> Self {
        self.badge.action_id = Some(action_id.into());
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.badge.color = Some(color);
        self
    }

    pub fn build(self) -> StatusBadge {
        self.badge
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::SetStatuses {
            badges: vec![self.badge],
        }
    }
}

/// Builder for a control-bar [`ToolbarButton`].
pub struct ToolbarButtonBuilder {
    button: ToolbarButton,
}

impl ToolbarButtonBuilder {
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        action_id: impl Into<String>,
    ) -> Self {
        Self {
            button: ToolbarButton {
                id: id.into(),
                portrait_rail: false,
                label: label.into(),
                icon: None,
                tooltip: None,
                active: false,
                accent: false,
                action_id: action_id.into(),
                color: None,
            },
        }
    }

    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.button.icon = Some(icon.into());
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.button.tooltip = Some(tooltip.into());
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.button.active = active;
        self
    }

    pub fn accent(mut self, accent: bool) -> Self {
        self.button.accent = accent;
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.button.color = Some(color);
        self
    }

    /// Prefer the portrait window's right edge while this source is playing (API 0.0.10).
    /// Buttons that do not fit remain accessible through the usual toolbar overflow.
    pub fn portrait_rail(mut self, enabled: bool) -> Self {
        self.button.portrait_rail = enabled;
        self
    }

    pub fn build(self) -> ToolbarButton {
        self.button
    }
}

/// Builder for a declarative vector/HUD [`OverlayNode`] list (`HostCommand::SetOverlay`).
#[derive(Default)]
pub struct OverlayBuilder {
    nodes: Vec<OverlayNode>,
}

impl OverlayBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn node(mut self, node: OverlayNode) -> Self {
        self.nodes.push(node);
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn rect(
        self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: Option<Color>,
        border: Option<Color>,
        opacity: f32,
    ) -> Self {
        self.node(OverlayNode::Box {
            x,
            y,
            w,
            h,
            fill,
            border,
            border_width: 1.0,
            radius: 0.0,
            opacity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn line(
        self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: Color,
        width: f32,
        opacity: f32,
    ) -> Self {
        self.node(OverlayNode::Line {
            x1,
            y1,
            x2,
            y2,
            color,
            width,
            opacity,
        })
    }

    pub fn grid(self, cols: u8, rows: u8, color: Color, opacity: f32) -> Self {
        self.node(OverlayNode::Grid {
            cols,
            rows,
            color,
            opacity,
        })
    }

    pub fn crosshair(self, x: f32, y: f32, size: f32, color: Color, opacity: f32) -> Self {
        self.node(OverlayNode::Crosshair {
            x,
            y,
            size,
            color,
            opacity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn text(
        self,
        x: f32,
        y: f32,
        text: impl Into<String>,
        size: f32,
        color: Color,
        bg: Option<Color>,
        mono: bool,
        align: TextAlign,
    ) -> Self {
        self.node(OverlayNode::Text {
            x,
            y,
            text: text.into(),
            size,
            color,
            bg,
            mono,
            align,
            opacity: 0.92,
            bold: false,
            border: None,
            bg_radius: None,
            padding: None,
            max_width: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bars(
        self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        values: Vec<f32>,
        color: Color,
        opacity: f32,
    ) -> Self {
        self.node(OverlayNode::Bars {
            x,
            y,
            w,
            h,
            values,
            color,
            opacity,
            gap: None,
            radius: None,
            bg: None,
        })
    }

    pub fn polyline(
        self,
        points: Vec<(f32, f32)>,
        color: Color,
        fill: Option<Color>,
        width: f32,
        closed: bool,
        opacity: f32,
    ) -> Self {
        self.node(OverlayNode::Polyline {
            points,
            color,
            fill,
            width,
            closed,
            opacity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn circle(
        self,
        x: f32,
        y: f32,
        r: f32,
        fill: Option<Color>,
        border: Option<Color>,
        border_width: f32,
        opacity: f32,
    ) -> Self {
        self.node(OverlayNode::Circle {
            x,
            y,
            r,
            fill,
            border,
            border_width,
            opacity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn button(
        self,
        id: impl Into<String>,
        x: f32,
        y: f32,
        label: impl Into<String>,
        action_id: impl Into<String>,
        icon: Option<String>,
        accent: bool,
    ) -> Self {
        self.node(OverlayNode::Button {
            id: id.into(),
            x,
            y,
            label: label.into(),
            icon,
            accent,
            action_id: action_id.into(),
            color: None,
            bg: None,
            border: None,
            opacity: None,
            radius: None,
            tooltip: None,
            align: TextAlign::Left,
        })
    }

    pub fn build(self) -> Vec<OverlayNode> {
        self.nodes
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::SetOverlay { nodes: self.nodes }
    }
}

macro_rules! impl_common_widget_methods {
    () => {
        pub fn label(self, text: impl Into<String>, muted: bool, mono: bool) -> Self {
            self.widget(Widget::Label {
                text: text.into(),
                muted,
                mono,
                color: None,
                size: None,
                bold: false,
                visible_when: None,
            })
        }

        pub fn stat(
            self,
            label: impl Into<String>,
            value: impl Into<String>,
            accent: bool,
        ) -> Self {
            self.widget(Widget::Stat {
                label: label.into(),
                value: value.into(),
                accent,
                color: None,
            })
        }

        pub fn progress(self, label: impl Into<String>, ratio: f32) -> Self {
            self.widget(Widget::Progress {
                label: label.into(),
                ratio,
                color: None,
                value_text: None,
                height: None,
            })
        }

        #[allow(clippy::too_many_arguments)]
        pub fn slider(
            self,
            id: impl Into<String>,
            label: impl Into<String>,
            value: f64,
            min: f64,
            max: f64,
            step: f64,
            unit: Option<String>,
            action_id: impl Into<String>,
        ) -> Self {
            self.widget(Widget::Slider {
                id: id.into(),
                label: label.into(),
                value,
                min,
                max,
                step,
                unit,
                action_id: action_id.into(),
            })
        }

        pub fn button(
            self,
            label: impl Into<String>,
            action_id: impl Into<String>,
            icon: Option<String>,
            accent: bool,
        ) -> Self {
            self.widget(Widget::Button {
                label: label.into(),
                action_id: action_id.into(),
                icon,
                accent,
                color: None,
                disabled: false,
                tooltip: None,
            })
        }

        pub fn button_group(self, buttons: Vec<ButtonSpec>) -> Self {
            self.widget(Widget::ButtonGroup { buttons })
        }

        pub fn toggle(
            self,
            id: impl Into<String>,
            label: impl Into<String>,
            checked: bool,
            action_id: Option<String>,
        ) -> Self {
            self.widget(Widget::Toggle {
                id: id.into(),
                label: label.into(),
                checked,
                action_id,
                visible_when: None,
            })
        }

        pub fn select(
            self,
            id: impl Into<String>,
            label: Option<String>,
            selected: impl Into<String>,
            options: Vec<SelectOption>,
            action_id: Option<String>,
        ) -> Self {
            self.widget(Widget::Select {
                id: id.into(),
                label,
                selected: selected.into(),
                options,
                action_id,
                visible_when: None,
            })
        }

        pub fn list_item(
            self,
            id: impl Into<String>,
            title: impl Into<String>,
            subtitle: Option<String>,
            badge: Option<String>,
            active: bool,
            action_id: impl Into<String>,
        ) -> Self {
            self.list_item_with_thumbnail(id, title, subtitle, badge, active, action_id, None)
        }

        #[allow(clippy::too_many_arguments)]
        pub fn list_item_with_thumbnail(
            self,
            id: impl Into<String>,
            title: impl Into<String>,
            subtitle: Option<String>,
            badge: Option<String>,
            active: bool,
            action_id: impl Into<String>,
            thumbnail: Option<RemoteResource>,
        ) -> Self {
            self.widget(Widget::ListItem {
                id: id.into(),
                title: title.into(),
                subtitle,
                badge,
                active,
                action_id: action_id.into(),
                thumbnail,
                badge_color: None,
                secondary_action: None,
            })
        }

        pub fn pixel_grid(
            self,
            label: impl Into<String>,
            rows: Vec<String>,
            copy_text: Option<String>,
            caption: Option<String>,
        ) -> Self {
            self.widget(Widget::PixelGrid {
                label: label.into(),
                rows,
                copy_text,
                caption,
            })
        }

        pub fn link(
            self,
            label: impl Into<String>,
            url: impl Into<String>,
            button_text: Option<String>,
        ) -> Self {
            self.widget(Widget::Link {
                label: label.into(),
                url: url.into(),
                button_text,
            })
        }

        pub fn row(self, children: Vec<Widget>, gap: Option<f32>, wrap: bool) -> Self {
            self.widget(Widget::Row {
                children,
                gap,
                wrap,
                visible_when: None,
            })
        }

        pub fn column(self, children: Vec<Widget>, gap: Option<f32>) -> Self {
            self.widget(Widget::Column {
                children,
                gap,
                visible_when: None,
            })
        }

        pub fn card(self, title: Option<String>, children: Vec<Widget>, accent: bool) -> Self {
            self.widget(Widget::Card {
                title,
                children,
                bg: None,
                border: None,
                accent,
                visible_when: None,
            })
        }

        pub fn badge(
            self,
            text: impl Into<String>,
            color: Option<Color>,
            bg: Option<Color>,
        ) -> Self {
            self.widget(Widget::Badge {
                text: text.into(),
                color,
                bg,
                icon: None,
                action_id: None,
            })
        }

        pub fn image_remote(self, remote: RemoteResource, caption: Option<String>) -> Self {
            self.widget(Widget::Image {
                remote: Some(remote),
                svg: None,
                width: None,
                height: None,
                aspect_ratio: None,
                radius: None,
                caption,
                action_id: None,
            })
        }

        pub fn image_svg(self, svg: impl Into<String>, caption: Option<String>) -> Self {
            self.widget(Widget::Image {
                remote: None,
                svg: Some(svg.into()),
                width: None,
                height: None,
                aspect_ratio: None,
                radius: None,
                caption,
                action_id: None,
            })
        }

        pub fn divider(self) -> Self {
            self.widget(Widget::Divider)
        }
    };
}

/// Builder for a declarative [`PluginModal`].
pub struct ModalBuilder {
    modal: PluginModal,
}

impl ModalBuilder {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            modal: PluginModal {
                id: id.into(),
                title: title.into(),
                subtitle: None,
                widgets: Vec::new(),
                submit_label: None,
                cancel_label: None,
                secondary_actions: Vec::new(),
                status: None,
                timer: None,
                width: None,
                max_height: None,
                hide_footer: false,
            },
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.modal.width = Some(width);
        self
    }

    pub fn max_height(mut self, max_height: f32) -> Self {
        self.modal.max_height = Some(max_height);
        self
    }

    pub fn hide_footer(mut self, hide: bool) -> Self {
        self.modal.hide_footer = hide;
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.modal.subtitle = Some(subtitle.into());
        self
    }

    pub fn submit_label(mut self, label: impl Into<String>) -> Self {
        self.modal.submit_label = Some(label.into());
        self
    }

    pub fn cancel_label(mut self, label: impl Into<String>) -> Self {
        self.modal.cancel_label = Some(label.into());
        self
    }

    pub fn secondary_action(mut self, id: impl Into<String>, label: impl Into<String>) -> Self {
        self.modal.secondary_actions.push(ModalAction {
            id: id.into(),
            label: label.into(),
        });
        self
    }

    pub fn status(mut self, text: impl Into<String>, color: Option<Color>) -> Self {
        self.modal.status = Some(ModalStatus {
            text: text.into(),
            color,
        });
        self
    }

    pub fn timer(mut self, interval_ms: u32, action_id: impl Into<String>) -> Self {
        self.modal.timer = Some(ViewTimer {
            interval_ms,
            action_id: action_id.into(),
        });
        self
    }

    pub fn widget(mut self, widget: Widget) -> Self {
        self.modal.widgets.push(widget);
        self
    }

    impl_common_widget_methods!();

    pub fn label_when(
        self,
        text: impl Into<String>,
        muted: bool,
        mono: bool,
        condition: FieldCondition,
    ) -> Self {
        self.widget(Widget::Label {
            text: text.into(),
            muted,
            mono,
            color: None,
            size: None,
            bold: false,
            visible_when: Some(condition),
        })
    }

    pub fn input(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> Self {
        self.widget(Widget::Input {
            id: id.into(),
            label: Some(label.into()),
            value: value.into(),
            placeholder: placeholder.into(),
            secret: false,
            action_id: None,
            visible_when: None,
        })
    }

    pub fn input_when(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
        placeholder: impl Into<String>,
        condition: FieldCondition,
    ) -> Self {
        self.widget(Widget::Input {
            id: id.into(),
            label: Some(label.into()),
            value: value.into(),
            placeholder: placeholder.into(),
            secret: false,
            action_id: None,
            visible_when: Some(condition),
        })
    }

    pub fn secret_input(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> Self {
        self.widget(Widget::Input {
            id: id.into(),
            label: Some(label.into()),
            value: String::new(),
            placeholder: placeholder.into(),
            secret: true,
            action_id: None,
            visible_when: None,
        })
    }

    pub fn secret_input_when(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        placeholder: impl Into<String>,
        condition: FieldCondition,
    ) -> Self {
        self.widget(Widget::Input {
            id: id.into(),
            label: Some(label.into()),
            value: String::new(),
            placeholder: placeholder.into(),
            secret: true,
            action_id: None,
            visible_when: Some(condition),
        })
    }

    pub fn toggle_when(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        checked: bool,
        action_id: Option<String>,
        condition: FieldCondition,
    ) -> Self {
        self.widget(Widget::Toggle {
            id: id.into(),
            label: label.into(),
            checked,
            action_id,
            visible_when: Some(condition),
        })
    }

    pub fn select_when(
        self,
        id: impl Into<String>,
        label: Option<String>,
        selected: impl Into<String>,
        options: Vec<SelectOption>,
        action_id: Option<String>,
        condition: FieldCondition,
    ) -> Self {
        self.widget(Widget::Select {
            id: id.into(),
            label,
            selected: selected.into(),
            options,
            action_id,
            visible_when: Some(condition),
        })
    }

    pub fn select_pairs<K, V>(
        self,
        id: impl Into<String>,
        label: Option<String>,
        selected: impl Into<String>,
        options: impl IntoIterator<Item = (K, V)>,
        action_id: Option<String>,
    ) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        let options = options
            .into_iter()
            .map(|(v, l)| select_option(v, l))
            .collect();
        self.select(id, label, selected, options, action_id)
    }

    pub fn column_when(
        self,
        children: Vec<Widget>,
        gap: Option<f32>,
        condition: FieldCondition,
    ) -> Self {
        self.widget(Widget::Column {
            children,
            gap,
            visible_when: Some(condition),
        })
    }

    pub fn build(self) -> PluginModal {
        self.modal
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::OpenModal {
            modal: Box::new(self.modal),
        }
    }
}

/// Builder for a [`SidebarSection`] inside [`SidebarBuilder`].
pub struct SectionBuilder {
    section: SidebarSection,
}

impl SectionBuilder {
    pub fn new(heading: impl Into<String>) -> Self {
        Self {
            section: SidebarSection {
                heading: heading.into(),
                widgets: Vec::new(),
                collapsible: false,
                collapsed: false,
            },
        }
    }

    pub fn collapsible(mut self, collapsible: bool) -> Self {
        self.section.collapsible = collapsible;
        self
    }

    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.section.collapsed = collapsed;
        self
    }

    pub fn widget(mut self, widget: Widget) -> Self {
        self.section.widgets.push(widget);
        self
    }

    impl_common_widget_methods!();

    pub fn input(
        self,
        id: impl Into<String>,
        label: Option<String>,
        value: impl Into<String>,
        placeholder: impl Into<String>,
        action_id: Option<String>,
    ) -> Self {
        self.widget(Widget::Input {
            id: id.into(),
            label,
            value: value.into(),
            placeholder: placeholder.into(),
            secret: false,
            action_id,
            visible_when: None,
        })
    }

    pub fn build(self) -> SidebarSection {
        self.section
    }
}

/// Typed command constructors for playback, queue, media source, enhancement, and workspace actions.
pub mod playback {
    use crate::client::Host;
    use iris_api::v2::{
        AspectMode, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, ErrorCode, Generation,
        HostCommand, Id, QueueOrder, SidebarTab,
        enhance::{EnhancementResource, SubtitleFormat},
        source::PlaylistEntry,
    };

    pub fn toggle_playback() -> HostCommand {
        HostCommand::TogglePlayback
    }

    pub fn set_paused(paused: bool) -> HostCommand {
        HostCommand::SetPaused { paused }
    }

    pub fn stop_playback() -> HostCommand {
        HostCommand::StopPlayback
    }

    pub fn seek_relative(seconds: f64) -> HostCommand {
        HostCommand::SeekRelative { seconds }
    }

    pub fn seek_absolute(seconds: f64) -> HostCommand {
        HostCommand::SeekAbsolute { seconds }
    }

    pub fn seek_percent(percent: f64) -> HostCommand {
        HostCommand::SeekPercent { percent }
    }

    pub fn frame_step() -> HostCommand {
        HostCommand::FrameStep
    }

    pub fn frame_back_step() -> HostCommand {
        HostCommand::FrameBackStep
    }

    pub fn next_chapter() -> HostCommand {
        HostCommand::NextChapter
    }

    pub fn prev_chapter() -> HostCommand {
        HostCommand::PrevChapter
    }

    pub fn select_chapter(index: u32) -> HostCommand {
        HostCommand::SelectChapter { index }
    }

    pub fn sub_seek_prev() -> HostCommand {
        HostCommand::SubSeekPrev
    }

    pub fn sub_seek_next() -> HostCommand {
        HostCommand::SubSeekNext
    }

    pub fn apply_auto_rule(
        rule_id: impl Into<String>,
        value: iris_api::v2::AutoRuleValue,
    ) -> HostCommand {
        HostCommand::ApplyAutoRule {
            rule_id: rule_id.into(),
            value,
        }
    }

    pub fn set_speed(speed: f64) -> HostCommand {
        HostCommand::SetSpeed { speed }
    }

    pub fn set_volume(volume: f64) -> HostCommand {
        HostCommand::SetVolume { volume }
    }

    pub fn toggle_mute() -> HostCommand {
        HostCommand::ToggleMute
    }

    pub fn set_loop(enabled: bool) -> HostCommand {
        HostCommand::SetLoop { enabled }
    }

    pub fn set_aspect(mode: AspectMode) -> HostCommand {
        HostCommand::SetAspect { mode }
    }

    pub fn set_audio_delay(seconds: f64) -> HostCommand {
        HostCommand::SetAudioDelay { seconds }
    }

    pub fn set_audio_eq_preset(preset: AudioEqPreset) -> HostCommand {
        HostCommand::SetAudioEqPreset { preset }
    }

    pub fn set_audio_channels(channels: AudioChannelsMode) -> HostCommand {
        HostCommand::SetAudioChannels { channels }
    }

    pub fn set_deinterlace(mode: DeinterlaceMode) -> HostCommand {
        HostCommand::SetDeinterlace { mode }
    }

    pub fn set_subtitle_position(pos: i64) -> HostCommand {
        HostCommand::SetSubtitlePosition { pos }
    }

    pub fn select_secondary_subtitle_track(id: Option<i64>) -> HostCommand {
        HostCommand::SelectSecondarySubtitleTrack { id }
    }

    pub fn toggle_secondary_subtitles() -> HostCommand {
        HostCommand::ToggleSecondarySubtitles
    }

    pub fn rotate_media(delta_deg: i32) -> HostCommand {
        HostCommand::RotateMedia { delta_deg }
    }

    pub fn toggle_hflip() -> HostCommand {
        HostCommand::ToggleHFlip
    }

    pub fn toggle_vflip() -> HostCommand {
        HostCommand::ToggleVFlip
    }

    pub fn set_video_eq(
        brightness: i32,
        contrast: i32,
        saturation: i32,
        gamma: i32,
    ) -> HostCommand {
        HostCommand::SetVideoEq {
            brightness,
            contrast,
            saturation,
            gamma,
        }
    }

    pub fn reset_video_eq() -> HostCommand {
        HostCommand::ResetVideoEq
    }

    /// Requests portrait playback or restores the previous window without switching presets.
    /// Requires manifest API 0.0.10, control_playback and a user-initiated event.
    pub fn set_portrait_window(enabled: bool) -> HostCommand {
        HostCommand::SetPortraitWindow { enabled }
    }

    /// Replace the optional video preloads for this window (API 0.0.10).
    /// Supply up to two immutable public HTTPS resources, in priority order.
    /// Empty cancels. A normal source resolution is always required.
    pub fn preload_videos(videos: Vec<iris_api::RemoteResource>) -> HostCommand {
        HostCommand::PreloadVideos {
            videos,
            swipe_targets: Default::default(),
        }
    }

    /// Give Iris the direction of each candidate up front (API 0.0.10).
    /// Use each declared vertical gesture at most once, in default priority order.
    pub fn preload_swipes(
        targets: impl IntoIterator<Item = (iris_api::v2::ViewportGesture, iris_api::RemoteResource)>,
    ) -> HostCommand {
        let mut videos = Vec::new();
        let mut swipe_targets = std::collections::BTreeMap::new();
        for (gesture, video) in targets {
            swipe_targets.insert(gesture, videos.len() as u8);
            videos.push(video);
        }
        HostCommand::PreloadVideos {
            videos,
            swipe_targets,
        }
    }

    /// Respond to VideoPreloaded. Use None for a directly playable prefix
    /// or supply the same RandomAccess source used for normal playback.
    pub fn predecode_video(
        preload_id: iris_api::v2::Id,
        gesture: iris_api::v2::ViewportGesture,
        source: Option<iris_api::v2::stream::StreamSource>,
    ) -> HostCommand {
        HostCommand::PredecodeVideo {
            preload_id,
            gesture,
            source: source.map(Box::new),
        }
    }

    pub fn set_always_on_top(enabled: bool) -> HostCommand {
        HostCommand::SetAlwaysOnTop { enabled }
    }

    pub fn open_source_entry(
        source_id: impl Into<String>,
        entry_id: impl Into<String>,
        variant: Option<String>,
        title: Option<String>,
    ) -> HostCommand {
        open_with_start(source_id, entry_id, variant, title, None)
    }

    /// Opens an owned media item with an explicit policy. Requires manifest 0.1.3.
    pub fn open_with_start(
        source_id: impl Into<String>,
        entry_id: impl Into<String>,
        variant: Option<String>,
        title: Option<String>,
        start: Option<iris_api::v2::source::PlaybackStart>,
    ) -> HostCommand {
        HostCommand::OpenSourceEntry {
            start,
            source_id: source_id.into(),
            entry_id: entry_id.into(),
            variant,
            title,
        }
    }

    pub fn open_source_folder(
        source_id: impl Into<String>,
        folder_id: Option<String>,
    ) -> HostCommand {
        HostCommand::OpenSourceFolder {
            source_id: source_id.into(),
            folder_id,
        }
    }

    pub fn queue_add(items: Vec<PlaylistEntry>, play_next: bool) -> HostCommand {
        HostCommand::QueueAdd { items, play_next }
    }

    /// Split additions into independent event replies, each with one command.
    /// Send them in the returned order (next-up inserts prepend each batch).
    /// This does not atomically replace the queue.
    pub fn queue_add_batches(
        items: impl IntoIterator<Item = PlaylistEntry>,
        play_next: bool,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        use iris_api::v2::MESSAGE_LIMIT;
        let envelope = crate::source::reply_len(queue_add(Vec::new(), play_next))?;
        let mut batches = Vec::new();
        let mut batch = Vec::new();
        let mut bytes = envelope;
        for item in items {
            let len = serde_json::to_vec(&item)
                .map_err(|_| ErrorCode::Internal)?
                .len();
            if envelope.saturating_add(len) > MESSAGE_LIMIT {
                return Err(ErrorCode::QuotaExceeded);
            }
            if batch.len() == 200 || bytes + 1 + len > MESSAGE_LIMIT && !batch.is_empty() {
                batches.push(queue_add(std::mem::take(&mut batch), play_next));
                bytes = envelope;
            }
            bytes += usize::from(!batch.is_empty()) + len;
            batch.push(item);
        }
        if !batch.is_empty() {
            batches.push(queue_add(batch, play_next));
        }
        if play_next {
            batches.reverse();
        }
        Ok(batches)
    }

    pub fn queue_remove(index: u32) -> HostCommand {
        HostCommand::QueueRemove { index }
    }

    pub fn queue_clear() -> HostCommand {
        HostCommand::QueueClear
    }

    pub fn queue_play_index(index: u32) -> HostCommand {
        HostCommand::QueuePlayIndex { index }
    }

    pub fn set_queue_order(order: QueueOrder) -> HostCommand {
        HostCommand::SetQueueOrder { order }
    }

    pub fn switch_variant(variant_id: impl Into<String>) -> HostCommand {
        HostCommand::SwitchVariant {
            variant_id: variant_id.into(),
        }
    }

    /// Transfer a complete track to the host, without requesting access to any other text.
    pub fn set_timed_text(
        host: &mut impl Host,
        media: Id,
        generation: Generation,
        track: impl Into<String>,
        revision: Id,
        rows: &[iris_api::v2::enhance::TimedTextSegment],
    ) -> Result<HostCommand, ErrorCode> {
        use iris_api::v2::enhance::{TIMED_TEXT_MAX_BYTES, TIMED_TEXT_MAX_SEGMENTS};
        let track = track.into();
        if rows.is_empty()
            || revision.0 == 0
            || !iris_api::is_valid_id(&track)
            || generation.media != media
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if rows.len() > TIMED_TEXT_MAX_SEGMENTS {
            return Err(ErrorCode::QuotaExceeded);
        }
        let bytes = serde_json::to_vec(rows).map_err(|_| ErrorCode::InvalidArgument)?;
        if bytes.len() > TIMED_TEXT_MAX_BYTES {
            return Err(ErrorCode::QuotaExceeded);
        }
        Ok(HostCommand::SetTimedText {
            media,
            generation,
            track,
            revision,
            segments: host.blob(&bytes)?,
        })
    }

    /// Allocates an inline UTF-8 subtitle blob and returns `HostCommand::AttachSubtitle`.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_subtitle_text(
        host: &mut impl Host,
        media: Id,
        generation: Generation,
        id: impl Into<String>,
        label: impl Into<String>,
        lang: Option<String>,
        format: SubtitleFormat,
        text: &str,
    ) -> Result<HostCommand, ErrorCode> {
        let blob = host.blob(text.as_bytes())?;
        Ok(HostCommand::AttachSubtitle {
            media,
            generation,
            id: id.into(),
            label: label.into(),
            lang,
            format,
            resource: EnhancementResource::Blob { blob },
        })
    }

    pub fn show_osd(message: impl Into<String>) -> HostCommand {
        HostCommand::ShowOsd {
            message: message.into(),
        }
    }

    pub fn focus_sidebar(open: Option<bool>, mode: Option<SidebarTab>) -> HostCommand {
        HostCommand::FocusSidebar { open, mode }
    }

    pub use crate::workbench_view::{execute_scoped_subtitle_transfer, submit_translated_subtitle};

    pub fn copy_to_clipboard(text: impl Into<String>) -> HostCommand {
        HostCommand::CopyToClipboard { text: text.into() }
    }
}

/// Builder for a declarative [`SidebarPanel`].
pub struct SidebarBuilder {
    panel: SidebarPanel,
}

impl SidebarBuilder {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            panel: SidebarPanel {
                title: title.into(),
                sections: Vec::new(),
                timer: None,
            },
        }
    }

    pub fn section(mut self, section: SectionBuilder) -> Self {
        self.panel.sections.push(section.build());
        self
    }

    pub fn timer(mut self, interval_ms: u32, action_id: impl Into<String>) -> Self {
        self.panel.timer = Some(ViewTimer {
            interval_ms,
            action_id: action_id.into(),
        });
        self
    }

    pub fn build(self) -> SidebarPanel {
        self.panel
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::SetSidebar {
            panel: Some(Box::new(self.panel)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ModalBuilder, SectionBuilder, SidebarBuilder, StatusBadgeBuilder, button_spec};
    use iris_api::{RemoteResource, Widget, v2::HostCommand};

    #[test]
    fn builders_emit_valid_widgets_including_list_item_thumbnails() {
        let thumb = RemoteResource {
            url: "https://img.example/thumb.jpg".into(),
            headers: Vec::new(),
            origin_grant: None,
        };
        let panel = SidebarBuilder::new("Demo")
            .section(
                SectionBuilder::new("Episodes")
                    .stat("Count", "2", true)
                    .button_group(vec![button_spec("Refresh", "refresh", false)])
                    .list_item_with_thumbnail(
                        "ep1",
                        "Episode 1",
                        Some("24:00".into()),
                        Some("HD".into()),
                        true,
                        "play.ep1",
                        Some(thumb.clone()),
                    ),
            )
            .build();
        assert_eq!(panel.sections.len(), 1);
        assert!(matches!(
            &panel.sections[0].widgets[2],
            Widget::ListItem { thumbnail: Some(t), .. } if t == &thumb
        ));

        let modal = ModalBuilder::new("cfg", "Config")
            .input("name", "Name", "", "NAS")
            .select_pairs(
                "auth",
                Some("Auth".into()),
                "basic",
                [("basic", "Basic"), ("none", "None")],
                None,
            )
            .secret_input_when(
                "pass",
                "Password",
                "Required",
                iris_api::FieldCondition::equals("auth", "basic"),
            )
            .label_when(
                "Stored in keychain",
                true,
                false,
                iris_api::FieldCondition::equals("auth", "basic"),
            )
            .list_item_with_thumbnail("row", "Row", None, None, false, "pick", Some(thumb))
            .secondary_action("test", "Test")
            .status("Connected", Some(iris_api::Color::Accent))
            .submit_label("Save")
            .into_command();
        assert!(matches!(
            modal,
            HostCommand::OpenModal { ref modal }
                if modal.secondary_actions.len() == 1
                    && modal.secondary_actions[0].id == "test"
                    && modal.status.as_ref().is_some_and(|s| s.text == "Connected")
                    && modal.widgets[2].visible_when().is_some()
        ));

        let status = StatusBadgeBuilder::new("b", "Ready")
            .tooltip("Tip")
            .accent(true)
            .color(iris_api::Color::Accent)
            .action("go")
            .into_command();
        assert!(matches!(status, HostCommand::SetStatuses { badges } if badges.len() == 1));

        let statuses = super::set_statuses(vec![StatusBadgeBuilder::new("s1", "OK").build()]);
        assert!(matches!(statuses, HostCommand::SetStatuses { badges } if badges.len() == 1));

        let toolbar = super::set_toolbar(vec![
            super::ToolbarButtonBuilder::new("tb1", "EQ", "open_eq")
                .icon("sliders")
                .tooltip("Equalizer")
                .active(true)
                .color(iris_api::Color::Accent)
                .build(),
        ]);
        assert!(matches!(toolbar, HostCommand::SetToolbar { buttons } if buttons.len() == 1));

        let overlay = super::OverlayBuilder::new()
            .polyline(
                vec![(0.1, 0.5), (0.9, 0.5)],
                iris_api::Color::Accent,
                None,
                2.0,
                false,
                0.8,
            )
            .circle(0.5, 0.5, 0.1, None, Some(iris_api::Color::White), 1.0, 0.9)
            .into_command();
        assert!(matches!(overlay, HostCommand::SetOverlay { nodes } if nodes.len() == 2));

        let modal_v2 = ModalBuilder::new("m2", "Sized")
            .width(640.0)
            .max_height(500.0)
            .hide_footer(true)
            .slider(
                "vol",
                "Volume",
                100.0,
                0.0,
                150.0,
                5.0,
                Some("%".into()),
                "set_vol",
            )
            .badge("HDR", Some(iris_api::Color::White), None)
            .build();
        assert_eq!(modal_v2.width, Some(640.0));
        assert!(modal_v2.hide_footer);

        let sec = SectionBuilder::new("QR")
            .collapsible(true)
            .collapsed(true)
            .pixel_grid("Scan", vec!["101".into()], None, None)
            .build();
        assert!(sec.collapsible && sec.collapsed);

        let mut host = crate::testing::MockHost::default();
        let sub_cmd = super::playback::attach_subtitle_text(
            &mut host,
            iris_api::v2::Id(1),
            iris_api::v2::Generation::default(),
            "s1",
            "EN",
            Some("en".into()),
            iris_api::v2::enhance::SubtitleFormat::SubRip,
            "1\n00:00:00,000 --> 00:00:01,000\nHi\n",
        )
        .unwrap();
        assert_eq!(sub_cmd.blobs().len(), 1);
        assert!(matches!(
            super::playback::set_paused(true),
            HostCommand::SetPaused { paused: true }
        ));
        assert!(matches!(
            super::playback::show_osd("Saved"),
            HostCommand::ShowOsd { .. }
        ));
        assert!(matches!(
            super::playback::copy_to_clipboard("abc"),
            HostCommand::CopyToClipboard { .. }
        ));
    }
}

#[cfg(test)]
mod content_tests {
    use super::*;
    use iris_api::{
        content::{CollectionReason, CollectionRow},
        v2::{Id, WireU64},
    };

    #[test]
    fn collection_replies_respect_escaped_wire_bytes_and_edge_revisions() {
        let mut read = CollectionRead {
            mount_id: Id(1),
            request_id: Id(2),
            id: "items".into(),
            data_key: "d".into(),
            base_revision: WireU64(4),
            before: false,
            after: true,
            reason: CollectionReason::After,
            anchor: Some("a".into()),
            byte_budget: 1024,
        };
        let revision = |command: HostCommand| match command {
            HostCommand::CollectionBatch { batch } => batch.revision.0,
            _ => panic!("invalid batch"),
        };
        assert_eq!(revision(collection_batch(&read, vec![], false, false)), 5);
        assert_eq!(revision(collection_batch(&read, vec![], false, true)), 4);
        let row = CollectionRow {
            key: "r".into(),
            revision: WireU64(1),
            widgets: vec![markdown("doc", "\n".repeat(540))],
        };
        let changes = vec![CollectionChange::Insert {
            after: read.anchor.clone(),
            rows: vec![row],
        }];
        assert!(matches!(
            collection_batch(&read, changes.clone(), false, false),
            HostCommand::CollectionError { .. }
        ));
        read.byte_budget = 2048;
        assert_eq!(revision(collection_batch(&read, changes, false, false)), 5);
    }
}
