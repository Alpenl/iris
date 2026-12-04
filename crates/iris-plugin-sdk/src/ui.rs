//! Lightweight zero-overhead builders for declarative plugin UI (`PluginModal`,
//! `SidebarPanel`, `SidebarSection`, `StatusBadge`, `Widget`, and common commands).

use iris_api::{
    ButtonSpec, PluginModal, RemoteResource, SelectOption, SidebarPanel, SidebarSection,
    StatusBadge, ViewTimer, Widget,
    v2::{HostCommand, LogLevel},
};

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
    }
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

    pub fn build(self) -> StatusBadge {
        self.badge
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::SetStatus {
            badge: Some(Box::new(self.badge)),
        }
    }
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
                timer: None,
            },
        }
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

    pub fn label(self, text: impl Into<String>, muted: bool, mono: bool) -> Self {
        self.widget(Widget::Label {
            text: text.into(),
            muted,
            mono,
        })
    }

    pub fn stat(self, label: impl Into<String>, value: impl Into<String>, accent: bool) -> Self {
        self.widget(Widget::Stat {
            label: label.into(),
            value: value.into(),
            accent,
        })
    }

    pub fn progress(self, label: impl Into<String>, ratio: f32) -> Self {
        self.widget(Widget::Progress {
            label: label.into(),
            ratio,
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
        })
    }

    pub fn button_group(self, buttons: Vec<ButtonSpec>) -> Self {
        self.widget(Widget::ButtonGroup { buttons })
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
        })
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

    pub fn divider(self) -> Self {
        self.widget(Widget::Divider)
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
            },
        }
    }

    pub fn widget(mut self, widget: Widget) -> Self {
        self.section.widgets.push(widget);
        self
    }

    pub fn label(self, text: impl Into<String>, muted: bool, mono: bool) -> Self {
        self.widget(Widget::Label {
            text: text.into(),
            muted,
            mono,
        })
    }

    pub fn stat(self, label: impl Into<String>, value: impl Into<String>, accent: bool) -> Self {
        self.widget(Widget::Stat {
            label: label.into(),
            value: value.into(),
            accent,
        })
    }

    pub fn progress(self, label: impl Into<String>, ratio: f32) -> Self {
        self.widget(Widget::Progress {
            label: label.into(),
            ratio,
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
        })
    }

    pub fn button_group(self, buttons: Vec<ButtonSpec>) -> Self {
        self.widget(Widget::ButtonGroup { buttons })
    }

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
        })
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

    pub fn divider(self) -> Self {
        self.widget(Widget::Divider)
    }

    pub fn build(self) -> SidebarSection {
        self.section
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
            .secret_input("pass", "Password", "Required")
            .select_pairs(
                "auth",
                Some("Auth".into()),
                "none",
                [("none", "None")],
                None,
            )
            .list_item_with_thumbnail("row", "Row", None, None, false, "pick", Some(thumb))
            .submit_label("Save")
            .into_command();
        assert!(matches!(modal, HostCommand::OpenModal { .. }));

        let status = StatusBadgeBuilder::new("b", "Ready")
            .tooltip("Tip")
            .accent(true)
            .action("go")
            .into_command();
        assert!(matches!(status, HostCommand::SetStatus { badge: Some(_) }));
    }
}
