//! One explicit save per source dialog. The foreground owns the prompt,
//! progress and cancellation. A separate gesture can keep an opaque receipt
//! for the selected file. No path, URL or credential is logged or persisted.
mod checkpoint;
#[cfg(test)]
mod recovery;
mod target;
mod worker;

use super::{Action, Desktop, Mode, Panel, Phase, Target, message};
use crate::profile::ProfileClient;
use checkpoint::Slot;
use gpui::{Context, Task, Window};
use iris_app::{download::DownloadError, resources::ReadError};
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use std::{io::ErrorKind, path::Path};
use worker::{Command, Outcome, Start, Update};

pub(super) struct Save {
    token: CancelToken,
    name: String,
    stage: Stage,
    slot: Option<Slot>,
    restore_matches: bool,
    confirmed: u64,
    commands: Option<async_channel::Sender<Command>>,
    _watch: Option<Task<()>>,
}

enum Stage {
    Picking,
    Ready(NewFile),
    Writing { can_pause: bool },
    Pausing,
    Paused { can_retain: bool },
    Keeping,
    Discarding,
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
        if !matches!(
            self.stage,
            Stage::Cancelling | Stage::Keeping | Stage::Discarding
        ) {
            add(Action::CancelSave);
        }
        match self.stage {
            Stage::Ready(_) if self.slot.as_ref().and_then(Slot::saved).is_some() => {
                if self.restore_matches {
                    add(Action::RestoreSave);
                }
                add(Action::DiscardSave);
            }
            Stage::Ready(_) => add(Action::ConfirmSave),
            Stage::Writing { can_pause: true } => add(Action::PauseSave),
            Stage::Paused { can_retain } => {
                add(Action::ResumeSave);
                if can_retain {
                    add(Action::KeepSave);
                }
            }
            _ => {}
        }
    }

    pub fn target(&self) -> Option<&str> {
        matches!(self.stage, Stage::Picking | Stage::Ready(_)).then_some(&self.name)
    }

    pub fn description(&self, total: u64) -> String {
        let label = match self.stage {
            Stage::Picking => "请选择文件名和保存位置",
            Stage::Ready(_) => {
                if let Some(receipt) = self.slot.as_ref().and_then(Slot::saved) {
                    if !self.restore_matches {
                        return "此位置有其他来源或版本的断点，无法恢复。请选择原文件，或丢弃断点后重新下载。".to_owned();
                    }
                    return format!(
                        "此位置有上次保留的 {} 字节，当前文件共 {total} 字节。确认恢复会重新核对来源、版本和临时文件。丢弃只清除此断点。",
                        receipt.confirmed()
                    );
                }
                "确认后下载到此位置。只新建文件，不覆盖已有文件。"
            }
            Stage::Writing { can_pause: true } => {
                "正在另存，可申请在本段结束后暂停。来源拒绝保留时将停止下载"
            }
            Stage::Writing { can_pause: false } => "正在另存，尚无可用断点",
            Stage::Pausing => "当前分段完成后暂停",
            Stage::Paused { can_retain: true } => {
                "已暂停。保留断点会将临时文件留在此位置，并在本机资料中保存核对记录。下次需重新授权并选择相同文件与位置"
            }
            Stage::Paused { can_retain: false } => "已暂停，继续时会重新核对本地文件和来源版本",
            Stage::Keeping => "正在核对并保留断点",
            Stage::Discarding => "正在核对并清理上次保留的断点",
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
        DownloadError::NotResumable => "此来源不允许沿用断点。请重新确认另存。",
        DownloadError::CheckpointUnavailable => {
            "无法更新本机断点，可能有其他窗口正在操作。请重新核对。"
        }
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
        {
            panel.disconnect();
            return None;
        }
        if panel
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
        client: Option<ProfileClient>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let Some(index) = self.selected else { return };
        match action {
            Action::SaveAs => self.choose_target(index, client, window, cx),
            Action::ConfirmSave | Action::RestoreSave | Action::DiscardSave => {
                let start = match action {
                    Action::RestoreSave => Start::Restore,
                    Action::DiscardSave => Start::Discard,
                    _ => Start::New,
                };
                if let Err(reason) = self.start_save(index, start, window, cx) {
                    self.save = None;
                    self.notice = Some(reason);
                }
            }
            _ => {
                let Some(save) = &mut self.save else { return };
                match action {
                    Action::PauseSave => save.stage = Stage::Pausing,
                    Action::KeepSave => {
                        save.stage = Stage::Keeping;
                        save.command(Command::Keep);
                    }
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

    fn choose_target(
        &mut self,
        index: usize,
        client: Option<ProfileClient>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let expires = session.expires;
        let Some(entry) = session.rows().get(index) else {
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
        // Supply only an editable suggestion, never a directory from the
        // remote endpoint, the current profile, or a previous save.
        let picked = cx.prompt_for_new_path(Path::new(""), Some(&name));
        let token = CancelToken::new();
        let watch = token.clone();
        let task = cx.spawn_in(window, async move |weak, cx| {
            let output = match picked.await {
                Ok(Ok(Some(path))) if !watch.is_cancelled() => cx
                    .background_executor()
                    .spawn(async move { target::capture(&path) })
                    .await
                    .map(Some),
                Ok(Ok(None)) => Ok(None),
                _ => Err(ErrorKind::InvalidInput.into()),
            };
            let slot = match (client, &output) {
                (Some(client), Ok(Some((target, _)))) => {
                    Some(Slot::load(client, target, watch.clone(), expires).await)
                }
                _ => None,
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(panel) = host.saving(&watch) else {
                    return;
                };
                match output {
                    Ok(Some((target, label))) => {
                        if let Some(save) = &mut panel.save {
                            save.name = label;
                            match slot {
                                Some(Ok(found)) => {
                                    if let Some(receipt) = found.saved() {
                                        save.restore_matches = panel
                                            .session
                                            .as_mut()
                                            .and_then(|session| session.select(index).ok())
                                            .is_some_and(|file| {
                                                iris_app::download::Download::matches_checkpoint(
                                                    &file.source,
                                                    &target,
                                                    receipt,
                                                )
                                            });
                                    }
                                    save.slot = Some(found);
                                }
                                Some(Err(_)) => {
                                    panel.notice =
                                        Some("无法核对上次断点。新下载仅可在当前会话中暂停。")
                                }
                                None => {}
                            }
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
            slot: None,
            restore_matches: false,
            confirmed: 0,
            commands: None,
            _watch: Some(task),
        });
    }

    fn start_save(
        &mut self,
        index: usize,
        start: Start,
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
        if start == Start::Discard {
            save.stage = Stage::Discarding;
        }
        let slot = save.slot.take();
        let file = self
            .session
            .as_mut()
            .ok_or(LOST)?
            .select(index)
            .map_err(message)?;
        file.source.revoke_with(&save.token).map_err(|_| LOST)?;
        if start != Start::Discard {
            save.confirmed = slot
                .as_ref()
                .and_then(Slot::saved)
                .map_or(0, |saved| saved.confirmed());
            // Accept a pause during the first request, including two-segment
            // files. The response itself still decides whether bytes may stay.
            save.stage = Stage::Writing {
                can_pause: file.size.saturating_sub(save.confirmed)
                    > iris_app::resources::MAX_READ_BYTES as u64,
            };
        }
        let (commands, control) = async_channel::bounded(1);
        let (notify, events) = async_channel::bounded(1);
        // The worker remains responsible for staging cleanup even if the
        // window disappears before its last progress update.
        cx.background_executor()
            .spawn(async move {
                let result = worker::save(file, target, start, slot, control, &notify).await;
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
                    Ok(Outcome::Saved) => "已另存为独立文件。清理缓存或断开来源不会删除它。",
                    Ok(Outcome::Retained) => {
                        "已保留本机断点并断开。下次请重新授权相同来源，选择原文件并另存到同一位置。"
                    }
                    Ok(Outcome::Discarded) => "已丢弃上次保留的断点。没有下载新文件。",
                    Err(_) if cancelled => "已取消本次另存，尚未接管的旧断点会保留。",
                    Err(error) => failure(error),
                });
                if result == Ok(Outcome::Retained) {
                    self.disconnect();
                }
                if result == Ok(Outcome::Saved) {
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
            Update::Paused {
                confirmed,
                reason,
                can_retain,
            } => {
                save.confirmed = confirmed;
                save.stage = Stage::Paused { can_retain };
                self.notice = reason.map(failure);
            }
        }
        self.mount(window, cx);
        true
    }
}
