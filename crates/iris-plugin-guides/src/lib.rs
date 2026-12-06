//! Official composition guides, running through the public Wasm SDK.
mod view;
use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, HostCommand, HostEvent, SidebarTab,
        task::Task,
        task_result::{StoreRead, StoreWrite},
    },
    client::{Host, Init, completed},
    ops::PendingOps,
    serde_json::Value,
    ui::toast,
    window::WindowMap,
};
use view::{GuideMode, GuidesView};

enum Pending {
    Read { tries: u8 },
    Write { value: String, tries: u8 },
}
#[derive(Default)]
struct WindowState {
    view: GuidesView,
    read_done: bool,
    changed: bool,
    ops: PendingOps<Pending>,
    desired: Option<String>,
}
#[derive(Default)]
pub struct Guides {
    windows: WindowMap<WindowState>,
    can_focus_sidebar: bool,
}
impl Guides {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let can_focus_sidebar = self.can_focus_sidebar;
        match event {
            HostEvent::Window {
                window,
                generation,
                body,
            } => self
                .windows
                .route(
                    window,
                    generation,
                    |state, _, _| {
                        // The host has already revoked old scoped operations. Do not
                        // call close in the new scope using an old scope's handles.
                        for pending in state.ops.clear_revoked() {
                            if let Pending::Write { value, .. } = pending
                                && state.desired.is_none()
                            {
                                state.desired = Some(value);
                            }
                        }
                    },
                    |state| state.event(*body, host, can_focus_sidebar),
                )
                .unwrap_or_else(|| Ok(Vec::new())),
            HostEvent::WindowClosed { window } => {
                self.windows.remove(window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.windows.clear();
                Ok(Vec::new())
            }
            event @ HostEvent::Init { .. } => {
                if let Some(init) = Init::from_event(&event) {
                    self.can_focus_sidebar =
                        init.has_feature("settings_command") || init.has_feature("playback_v2");
                }
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }
}
impl WindowState {
    fn queue_initial_read(&mut self, host: &mut impl Host) {
        if !self.read_done && !self.changed && self.ops.is_empty() {
            let _ = self.ops.submit(
                host,
                &Task::StateRead { key: "mode".into() },
                Pending::Read { tries: 0 },
            );
        }
    }

    fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
        can_focus_sidebar: bool,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let mut commands = Vec::new();
        match event {
            HostEvent::WindowOpened { .. } => {
                let _ = self.ops.submit(
                    host,
                    &Task::StateRead { key: "mode".into() },
                    Pending::Read { tries: 0 },
                );
                commands = self.view.sync_ui(false);
            }
            HostEvent::Command { id, .. } | HostEvent::Action { id, .. } if id == "settings" => {
                commands = self.view.sync_ui(false);
                if can_focus_sidebar {
                    commands.push(HostCommand::FocusSidebar {
                        open: Some(true),
                        mode: Some(SidebarTab::Plugins),
                    });
                }
            }
            HostEvent::Command { id, .. } | HostEvent::Action { id, .. } => {
                let mode = if id == "cycle" {
                    self.view.mode.next()
                } else {
                    let Some(mode) = GuideMode::from_key(&id) else {
                        return Ok(commands);
                    };
                    mode
                };
                self.view.mode = mode;
                self.changed = true;
                self.read_done = true;
                self.desired = Some(mode.as_key().into());
                commands = self.view.sync_ui(true);
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => {
                let Some(pending) = self.ops.take(operation_id) else {
                    self.queue_initial_read(host);
                    return Ok(commands);
                };
                match pending {
                    Pending::Read { tries } => match completed::<StoreRead>(result) {
                        Ok(read) if !self.changed => {
                            self.read_done = true;
                            self.view.mode = read
                                .store_value
                                .as_deref()
                                .and_then(GuideMode::from_key)
                                .unwrap_or_default();
                            commands = self.view.sync_ui(false);
                        }
                        Ok(_) => self.read_done = true,
                        Err(ErrorCode::Backpressure) if tries < 3 => {
                            let _ = self.ops.submit(
                                host,
                                &Task::StateRead { key: "mode".into() },
                                Pending::Read { tries: tries + 1 },
                            );
                        }
                        Err(_) => {
                            self.read_done = true;
                            commands.push(toast("辅助线配置未读取，当前使用关闭状态"));
                        }
                    },
                    Pending::Write { value, tries } => match completed::<StoreWrite>(result) {
                        Ok(_) => {}
                        Err(ErrorCode::Backpressure) if tries < 3 && self.desired.is_none() => {
                            let task = Task::StateWrite {
                                key: "mode".into(),
                                value: Some(value.clone()),
                            };
                            if self
                                .ops
                                .submit(
                                    host,
                                    &task,
                                    Pending::Write {
                                        value: value.clone(),
                                        tries: tries + 1,
                                    },
                                )
                                .is_err()
                            {
                                self.desired = Some(value);
                            }
                        }
                        Err(_) if self.desired.is_none() => {
                            commands.push(toast("辅助线模式已切换，但配置尚未保存"))
                        }
                        Err(_) => {}
                    },
                }
            }
            _ => self.queue_initial_read(host),
        }
        if self.ops.is_empty()
            && let Some(value) = self.desired.take()
        {
            let task = Task::StateWrite {
                key: "mode".into(),
                value: Some(value.clone()),
            };
            if self
                .ops
                .submit(host, &task, Pending::Write { value, tries: 0 })
                .is_err()
            {
                commands.push(toast("辅助线模式已切换，但配置尚未保存"));
            }
        }
        Ok(commands)
    }
}

iris_plugin_sdk::export_typed_plugin!(Guides, |plugin, event| {
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests;
