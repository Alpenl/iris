//! One explicit save per source dialog. The foreground owns the prompt,
//! progress and cancellation. No credentials, local paths or checkpoints
//! are logged, persisted to a profile or handed to a plugin.
mod target;
mod worker;

use super::{Action, Desktop, Mode, Panel, Phase, Target, message};
use gpui::{Context, PathPromptOptions, Task, Window};
use iris_app::{download::DownloadError, resources::ReadError};
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use std::io::ErrorKind;
use worker::{Command, Update};

pub(super) struct Save {
    token: CancelToken,
    name: String,
    stage: Stage,
    confirmed: u64,
    commands: Option<async_channel::Sender<Command>>,
    _watch: Option<Task<()>>,
}

enum Stage {
    Picking,
    Ready(NewFile),
    Writing { can_pause: bool },
    Pausing,
    Paused,
    Cancelling,
}

impl Drop for Save {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Save {
    fn stop(&self) {
        self.token.cancel();
        if let Some(commands) = &self.commands {
            commands.close();
        }
    }

    pub fn controls(&self, add: &mut impl FnMut(Action)) {
        if !matches!(self.stage, Stage::Cancelling) {
            add(Action::CancelSave);
        }
        match self.stage {
            Stage::Ready(_) => add(Action::ConfirmSave),
            Stage::Writing { can_pause: true } => add(Action::PauseSave),
            Stage::Paused => add(Action::ResumeSave),
            _ => {}
        }
    }

    pub fn target(&self) -> Option<&str> {
        matches!(self.stage, Stage::Picking | Stage::Ready(_)).then_some(&self.name)
    }

    pub fn description(&self, total: u64) -> String {
        let label = match self.stage {
            Stage::Picking => "请选择保存文件夹",
            Stage::Ready(_) => "确认后下载到此位置。只新建文件，不覆盖已有文件。",
            Stage::Writing { can_pause: true } => "正在另存，可在当前分段完成后暂停",
            Stage::Writing { can_pause: false } => "正在另存，尚无可用断点",
            Stage::Pausing => "当前分段完成后暂停",
            Stage::Paused => "已暂停，继续时会重新核对本地文件和来源版本",
            Stage::Cancelling => "正在停止并清理临时文件",
        };
        if matches!(self.stage, Stage::Picking | Stage::Ready(_)) {
            format!("{label} 共 {total} 字节。")
        } else {
            format!("{label}。已确认 {} / {total} 字节。", self.confirmed)
        }
    }

    fn command(&mut self, command: Command) {
        if !self
            .commands
            .as_ref()
            .is_some_and(|c| c.try_send(command).is_ok())
        {
            self.stop();
            self.stage = Stage::Cancelling;
        }
    }
}

fn failure(error: DownloadError) -> &'static str {
    match error {
        DownloadError::WaitingForNetwork => "网络暂不可用。恢复后可手动继续。",
        DownloadError::WaitingForSpace => "磁盘空间不足。请先释放空间。",
        DownloadError::Output(ErrorKind::AlreadyExists) => {
            "目标已存在或位置已改变。没有覆盖文件，请另选位置。"
        }
        DownloadError::Output(_) => "无法核对或写入目标。请重新选择有效的本地位置。",
        DownloadError::Read(ReadError::Changed | ReadError::InvalidResponse) => {
            "文件版本或范围无法核实。已停止，请刷新目录后重新选择。"
        }
        DownloadError::Read(ReadError::Expired | ReadError::Revoked | ReadError::Denied) => {
            "读取授权已失效，已停止另存。"
        }
        DownloadError::NotResumable => "无法保留此断点，临时文件已丢弃。请重新确认另存。",
        _ => "无法完成另存，未自动重试。",
    }
}

impl Desktop {
    fn saving(&mut self, token: &CancelToken) -> Option<&mut Panel> {
        let profile = self.source_profile();
        let panel = self.sources.as_mut()?;
        if panel.profile != profile
            || self.mode != Mode::Normal
            || self.player.phase() == Phase::Closed
            || panel
                .save
                .as_ref()
                .is_none_or(|s| !s.token.same_token(token))
        {
            return None;
        }
        Some(panel)
    }
}

impl Panel {
    pub(super) fn save_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let Some(index) = self.selected else { return };
        match action {
            Action::SaveAs => self.choose_target(index, window, cx),
            Action::ConfirmSave => {
                if let Err(reason) = self.start_save(index, window, cx) {
                    self.save = None;
                    self.notice = Some(reason);
                }
            }
            _ => {
                let Some(save) = &mut self.save else { return };
                match action {
                    Action::PauseSave => save.stage = Stage::Pausing,
                    Action::ResumeSave => {
                        save.stage = Stage::Writing { can_pause: false };
                        save.command(Command::Resume);
                    }
                    Action::CancelSave
                        if matches!(save.stage, Stage::Picking | Stage::Ready(_)) =>
                    {
                        self.save = None;
                        self.notice = Some("已取消，没有下载文件。");
                    }
                    Action::CancelSave => {
                        save.stop();
                        save.stage = Stage::Cancelling;
                    }
                    _ => return,
                }
            }
        }
        self.mount(window, cx);
    }

    fn choose_target(&mut self, index: usize, window: &mut Window, cx: &mut Context<Desktop>) {
        let Some(entry) = self.session.as_ref().and_then(|s| s.rows().get(index)) else {
            return;
        };
        if !matches!(
            entry.target,
            Target::File {
                size: Some(1..),
                etag: Some(_),
                ..
            }
        ) {
            return;
        }
        let name = target::suggested(&entry.name).to_owned();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择保存文件夹".into()),
        });
        let token = CancelToken::new();
        let watch = token.clone();
        let leaf = name.clone();
        let task = cx.spawn_in(window, async move |weak, cx| {
            let output = match picked.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 && !watch.is_cancelled() => cx
                    .background_executor()
                    .spawn(async move { target::capture(&paths[0], &leaf) })
                    .await
                    .map(Some),
                Ok(Ok(None)) => Ok(None),
                _ => Err(ErrorKind::InvalidInput.into()),
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(panel) = host.saving(&watch) else {
                    return;
                };
                match output {
                    Ok(Some((target, label))) => {
                        if let Some(save) = &mut panel.save {
                            save.name = label;
                            save.stage = Stage::Ready(target);
                        }
                    }
                    Ok(None) => panel.save = None,
                    Err(error) => {
                        panel.save = None;
                        panel.notice = Some(failure(error.into()));
                    }
                }
                panel.mount(window, cx);
            });
        });
        self.save = Some(Save {
            token,
            name,
            stage: Stage::Picking,
            confirmed: 0,
            commands: None,
            _watch: Some(task),
        });
    }

    fn start_save(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<(), &'static str> {
        const LOST: &str = "另存授权已失效，请重新选择。";
        let save = self.save.as_mut().ok_or(LOST)?;
        let Stage::Ready(target) =
            std::mem::replace(&mut save.stage, Stage::Writing { can_pause: false })
        else {
            return Err(LOST);
        };
        let file = self
            .session
            .as_mut()
            .ok_or(LOST)?
            .select(index)
            .map_err(message)?;
        file.source.revoke_with(&save.token).map_err(|_| LOST)?;
        let (commands, control) = async_channel::bounded(1);
        let (notify, events) = async_channel::bounded(1);
        // The worker remains responsible for staging cleanup even if the
        // window disappears before its last progress update.
        cx.background_executor()
            .spawn(async move {
                let result = worker::save(file, target, control, &notify).await;
                let _ = notify.send(Update::Finished(result)).await;
            })
            .detach();
        let token = save.token.clone();
        save.commands = Some(commands.clone());
        save._watch = Some(cx.spawn_in(window, async move |weak, cx| {
            loop {
                let event = events
                    .recv()
                    .await
                    .unwrap_or(Update::Finished(Err(DownloadError::Closed)));
                if !weak
                    .update_in(cx, |host, window, cx| {
                        host.saving(&token)
                            .is_some_and(|panel| panel.saved(event, index, window, cx))
                    })
                    .unwrap_or(false)
                {
                    commands.close();
                    break;
                }
            }
        }));
        Ok(())
    }

    fn saved(
        &mut self,
        event: Update,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> bool {
        let Some(save) = &mut self.save else {
            return false;
        };
        let cancelled = matches!(save.stage, Stage::Cancelling);
        match event {
            Update::Finished(result) => {
                self.save = None;
                self.notice = Some(match result {
                    Ok(()) => "已另存为独立文件。清理缓存或断开来源不会删除它。",
                    Err(_) if cancelled => "另存已停止，未提交的临时文件已丢弃。",
                    Err(error) => failure(error),
                });
                if result.is_ok() {
                    self.return_to_row(index, window, cx);
                } else {
                    self.mount(window, cx);
                }
                return false;
            }
            _ if cancelled => return true,
            Update::More {
                confirmed,
                can_pause,
            } => {
                save.confirmed = confirmed;
                let command = if matches!(save.stage, Stage::Pausing) {
                    Command::Pause
                } else {
                    Command::Continue
                };
                save.command(command);
                if matches!(save.stage,Stage::Writing{can_pause:old} if old!=can_pause) {
                    save.stage = Stage::Writing { can_pause };
                } else {
                    cx.notify();
                    return true;
                }
            }
            Update::Paused { confirmed, reason } => {
                save.confirmed = confirmed;
                save.stage = Stage::Paused;
                self.notice = reason.map(failure);
            }
        }
        self.mount(window, cx);
        true
    }
}
