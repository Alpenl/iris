//! Official composition guides, running through the public Wasm SDK.
mod view;
use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, HostCommand, HostEvent, SidebarTab,
        task::Task,
        task_result::{StoreRead, StoreWrite},
    },
    client::{Host, completed},
    ops::PendingOps,
    serde_json::Value,
    ui::toast,
    window::WindowMap,
};
use view::{GuideMode, GuidesView};

struct PendingWrite {
    value: String,
    tries: u8,
}
enum Pending {
    Read { tries: u8 },
    Write(PendingWrite),
}
#[derive(Default)]
struct WindowState {
    view: GuidesView,
    read_done: bool,
    read_tries: u8,
    changed: bool,
    ops: PendingOps<Pending>,
    desired: Option<PendingWrite>,
}
#[derive(Default)]
pub struct Guides {
    windows: WindowMap<WindowState>,
}
impl Guides {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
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
                    |state, old, next| {
                        // Control storage tasks survive media/seek-only advances; the host
                        // revokes them only when the window context generation changes.
                        if old.context != next.context {
                            for pending in state.ops.clear_revoked() {
                                if let Pending::Write(PendingWrite { value, .. }) = pending
                                    && state.desired.is_none()
                                {
                                    state.desired = Some(PendingWrite { value, tries: 0 });
                                }
                            }
                        }
                    },
                    |state| state.event(*body, host),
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
            _ => Ok(Vec::new()),
        }
    }
}
impl WindowState {
    fn submit_initial_read(&mut self, host: &mut impl Host, commands: &mut Vec<HostCommand>) {
        if self.read_done || self.changed || !self.ops.is_empty() {
            return;
        }
        match self.ops.submit(
            host,
            &Task::StateRead { key: "mode".into() },
            Pending::Read {
                tries: self.read_tries,
            },
        ) {
            Ok(_) => {}
            Err(ErrorCode::Backpressure) if self.read_tries < 3 => {
                self.read_tries += 1;
            }
            Err(_) => {
                self.read_done = true;
                commands.push(toast("辅助线配置未读取，当前使用关闭状态"));
            }
        }
    }

    fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let mut commands = Vec::new();
        match event {
            HostEvent::WindowOpened { .. } => {
                commands = self.view.sync_ui(false);
                self.submit_initial_read(host, &mut commands);
            }
            HostEvent::Command { id, .. } | HostEvent::Action { id, .. } if id == "settings" => {
                commands = self.view.sync_ui(false);
                commands.push(HostCommand::FocusSidebar {
                    open: Some(true),
                    mode: Some(SidebarTab::Browse),
                });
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
                self.desired = Some(PendingWrite {
                    value: mode.as_key().into(),
                    tries: 0,
                });
                commands = self.view.sync_ui(true);
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => {
                let Some(pending) = self.ops.take(operation_id) else {
                    self.submit_initial_read(host, &mut commands);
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
                            self.read_tries = tries + 1;
                            self.submit_initial_read(host, &mut commands);
                        }
                        Err(_) => {
                            self.read_done = true;
                            commands.push(toast("辅助线配置未读取，当前使用关闭状态"));
                        }
                    },
                    Pending::Write(PendingWrite { value, tries }) => {
                        match completed::<StoreWrite>(result) {
                            Ok(_) => {}
                            Err(ErrorCode::Backpressure) if tries < 3 && self.desired.is_none() => {
                                self.desired = Some(PendingWrite {
                                    value,
                                    tries: tries + 1,
                                });
                            }
                            Err(_) if self.desired.is_none() => {
                                commands.push(toast("辅助线模式已切换，但配置尚未保存"))
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
            _ => self.submit_initial_read(host, &mut commands),
        }
        if self.ops.is_empty()
            && let Some(desired) = self.desired.take()
        {
            let task = Task::StateWrite {
                key: "mode".into(),
                value: Some(desired.value.clone()),
            };
            match self.ops.submit(
                host,
                &task,
                Pending::Write(PendingWrite {
                    value: desired.value.clone(),
                    tries: desired.tries,
                }),
            ) {
                Ok(_) => {}
                Err(ErrorCode::Backpressure) if desired.tries < 3 => {
                    self.desired = Some(PendingWrite {
                        value: desired.value,
                        tries: desired.tries + 1,
                    });
                }
                Err(_) => {
                    commands.push(toast("辅助线模式已切换，但配置尚未保存"));
                }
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
