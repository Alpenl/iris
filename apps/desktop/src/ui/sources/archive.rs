//! Read-only ZIP / CBZ in the existing source dialog. The host chooses
//! the file, the user approves the index and then one exact member at a
//! time. A close never leaves a detached permission or an exported copy.
mod display;
mod limits;
#[cfg(test)]
mod tests;
mod worker;

use super::{Desktop, Mode, PAGE, Panel, Phase, Target, message, session};
use gpui::{Context, PathPromptOptions, Task, Window};
use iris_app::resources::{ReadError, ReadPurpose};
use iris_base::rt::CancelToken;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Pick,
    Browse,
    Approve,
    Row(usize),
    Next,
    Previous,
    Preview,
    Back,
    Exit,
}

pub(super) struct Browser {
    owner: CancelToken,
    expires: Instant,
    stage: Stage,
    work: Option<Task<()>>,
    _deadline: Task<()>,
}

enum Stage {
    Picking,
    Review(session::Selection),
    Listing,
    Book(Book),
}

struct Book {
    directory: worker::Directory,
    offset: usize,
    selected: Option<usize>,
    preview: Option<display::Preview>,
}

impl Book {
    fn visible(&self) -> std::ops::Range<usize> {
        self.offset..(self.offset + PAGE).min(self.directory.rows.len())
    }

    fn row(&self) -> Option<&worker::Row> {
        self.directory.rows.get(self.selected?)
    }
}

enum Reply {
    Cancelled,
    Selected(session::Selection),
    Listed(worker::Directory),
    Preview(usize, Option<worker::Preview>),
}

fn error(reason: ReadError) -> &'static str {
    match reason {
        ReadError::Expired | ReadError::Revoked => "压缩包读取授权已失效，请重新选择。",
        ReadError::Changed => "压缩包版本已改变。请刷新目录并重新选择。",
        ReadError::Transport => "读取失败。请检查连接，未尝试整包下载。",
        ReadError::LimitExceeded => "压缩包目录、条目或解压大小超过限制，已停止读取。",
        ReadError::Denied => "无权读取，或文件包含不支持的条目、链接或加密内容。",
        ReadError::InvalidRange | ReadError::InvalidResponse => {
            "无法核对 ZIP / CBZ 结构、修订或精确范围。已停止读取，不会改为下载整包。"
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.owner.cancel();
        if let Stage::Book(book) = &self.stage {
            book.directory.archive.cancel();
        }
    }
}

impl Browser {
    fn new(expires: Instant, window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let owner = CancelToken::new();
        let token = owner.clone();
        let timeout = cx
            .background_executor()
            .timer(expires.saturating_duration_since(Instant::now()));
        let deadline = cx.spawn_in(window, async move |weak, cx| {
            timeout.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                if let Some(panel) = &mut host.sources
                    && panel
                        .archive
                        .as_ref()
                        .is_some_and(|b| b.owner.same_token(&token))
                {
                    panel.archive = None;
                    panel.notice = Some(error(ReadError::Expired));
                    panel.mount(window, cx);
                }
            });
        });
        Self {
            owner,
            expires,
            stage: Stage::Picking,
            work: None,
            _deadline: deadline,
        }
    }

    fn live(&self) -> bool {
        !self.owner.is_cancelled()
            && Instant::now() < self.expires
            && match &self.stage {
                Stage::Book(book) => book.directory.archive.is_active(),
                _ => true,
            }
    }

    fn review(&mut self, file: session::Selection) -> Result<(), ReadError> {
        if file.size > u64::from(u32::MAX) {
            return Err(ReadError::LimitExceeded);
        }
        if file.size < 22 || file.size != file.source.size() || file.expires != self.expires {
            return Err(ReadError::InvalidResponse);
        }
        file.source.revoke_with(&self.owner)?;
        self.stage = Stage::Review(file);
        Ok(())
    }

    pub(super) fn escape(&self) -> Action {
        if self.work.is_none()
            && matches!(&self.stage, Stage::Book(book) if book.selected.is_some())
        {
            Action::Back
        } else {
            Action::Exit
        }
    }

    pub(super) fn controls(&self, mut add: impl FnMut(Action)) {
        if self.work.is_none() && self.live() {
            match &self.stage {
                Stage::Review(_) => {
                    add(Action::Exit);
                    add(Action::Approve);
                    return;
                }
                Stage::Book(book) => {
                    if let Some(row) = book.row() {
                        add(Action::Back);
                        if book.preview.is_none() && row.eligible() {
                            add(Action::Preview);
                        }
                    } else {
                        for i in book.visible() {
                            add(Action::Row(i));
                        }
                        if book.offset > 0 {
                            add(Action::Previous);
                        }
                        if book.visible().end < book.directory.rows.len() {
                            add(Action::Next);
                        }
                    }
                }
                Stage::Picking | Stage::Listing => {}
            }
        }
        add(Action::Exit);
    }

    fn pick(&mut self, profile: u64, window: &mut Window, cx: &mut Context<Desktop>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择单个 ZIP 或 CBZ".into()),
        });
        let owner = self.owner.clone();
        let expires = self.expires;
        self.work = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths)))
                    if paths.len() == 1
                        && weak
                            .update(cx, |host, _| host.owns_archive(&owner))
                            .unwrap_or(false) =>
                {
                    let token = owner.clone();
                    cx.background_executor()
                        .spawn(async move {
                            worker::local(&paths[0], profile, &token, expires).map(Reply::Selected)
                        })
                        .await
                }
                Ok(Ok(None)) => Ok(Reply::Cancelled),
                _ => Err(ReadError::Denied),
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                host.archive_result(&owner, result, window, cx);
            });
        }));
    }

    fn command(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<(), ReadError> {
        if !self.live() || self.work.is_some() {
            return Err(ReadError::Revoked);
        }
        let work = match (action, &mut self.stage) {
            (Action::Approve, Stage::Review(file)) => {
                let grant = file
                    .source
                    .grant(ReadPurpose::Open, 0..file.size, self.expires)?;
                self.stage = Stage::Listing;
                cx.background_executor()
                    .spawn(async move { worker::list(grant).map(Reply::Listed) })
            }
            (Action::Preview, Stage::Book(book)) if book.preview.is_none() => {
                let index = book
                    .selected
                    .filter(|_| book.row().is_some_and(worker::Row::eligible))
                    .ok_or(ReadError::Denied)?;
                let archive = book.directory.archive.clone();
                cx.background_executor().spawn(async move {
                    worker::preview(&archive, index).map(|view| Reply::Preview(index, view))
                })
            }
            (Action::Back, Stage::Book(book)) => {
                book.preview = None;
                book.selected = None;
                return Ok(());
            }
            (Action::Row(index), Stage::Book(book))
                if book.selected.is_none() && book.visible().contains(&index) =>
            {
                book.selected = Some(index);
                return Ok(());
            }
            (Action::Previous, Stage::Book(book)) if book.selected.is_none() && book.offset > 0 => {
                book.offset -= PAGE;
                return Ok(());
            }
            (Action::Next, Stage::Book(book))
                if book.selected.is_none() && book.visible().end < book.directory.rows.len() =>
            {
                book.offset += PAGE;
                return Ok(());
            }
            _ => return Err(ReadError::Denied),
        };
        let owner = self.owner.clone();
        self.work = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                host.archive_result(&owner, result, window, cx);
            });
        }));
        Ok(())
    }
}

impl Panel {
    fn focus_archive(&mut self, target: Action, window: &mut Window, cx: &mut Context<Desktop>) {
        let fallback = self.rebuild(cx);
        let focus = self
            .controls
            .iter()
            .find(|(key, _)| *key == super::Action::Archive(target))
            .map_or(&fallback, |(_, handle)| handle);
        window.focus(focus, cx);
        cx.notify();
    }

    pub(super) fn archive_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let restore = match (action, self.archive.as_ref().map(|b| &b.stage)) {
            (Action::Back, Some(Stage::Book(book))) => book.selected.map(Action::Row),
            (Action::Exit, _) if self.session.is_some() => Some(Action::Browse),
            (Action::Exit, _) => Some(Action::Pick),
            _ => None,
        };
        let result = match action {
            Action::Pick if self.editing() => {
                let expires = Instant::now() + Duration::from_secs(30 * 60);
                let mut browser = Browser::new(expires, window, cx);
                browser.pick(self.profile.map_or(0, |p| p.0), window, cx);
                self.archive = Some(browser);
                Ok(())
            }
            Action::Browse if self.archive.is_none() => {
                let (Some(session), Some(index)) = (&mut self.session, self.selected) else {
                    return;
                };
                let title = match session.rows().get(index).map(|row| &row.target) {
                    Some(Target::File { url, .. }) => url.as_str().to_owned(),
                    _ => return,
                };
                match session.open(index) {
                    Ok(mut file) => {
                        file.title = title;
                        let mut browser = Browser::new(file.expires, window, cx);
                        browser.review(file).map(|()| self.archive = Some(browser))
                    }
                    Err(e) => {
                        self.notice = Some(message(e));
                        cx.notify();
                        return;
                    }
                }
            }
            Action::Exit => {
                self.archive = None;
                Ok(())
            }
            _ => {
                let Some(browser) = &mut self.archive else {
                    return;
                };
                browser.command(action, window, cx)
            }
        };
        if let Err(e) = result {
            self.archive = None;
            self.notice = Some(error(e));
        }
        if let Some(target) = restore {
            self.focus_archive(target, window, cx);
        } else {
            self.mount(window, cx);
        }
    }
}

impl Desktop {
    fn owns_archive(&self, owner: &CancelToken) -> bool {
        self.mode == Mode::Normal
            && self.player.phase() != Phase::Closed
            && self.sources.as_ref().is_some_and(|panel| {
                panel.profile == self.source_profile()
                    && panel
                        .archive
                        .as_ref()
                        .is_some_and(|browser| browser.owner.same_token(owner) && browser.live())
            })
    }

    fn archive_result(
        &mut self,
        owner: &CancelToken,
        result: Result<Reply, ReadError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.owns_archive(owner);
        let Some(panel) = &mut self.sources else {
            return;
        };
        let Some(browser) = &mut panel.archive else {
            return;
        };
        if !browser.owner.same_token(owner) || browser.work.take().is_none() {
            return;
        }
        let result = result.and_then(|reply| {
            if !current {
                return Err(ReadError::Revoked);
            }
            match reply {
                Reply::Cancelled => return Ok(false),
                Reply::Selected(file) if matches!(browser.stage, Stage::Picking) => {
                    browser.review(file)?
                }
                Reply::Listed(directory)
                    if matches!(browser.stage, Stage::Listing) && directory.archive.is_active() =>
                {
                    browser.stage = Stage::Book(Book {
                        directory,
                        offset: 0,
                        selected: None,
                        preview: None,
                    });
                }
                Reply::Preview(index, preview) => {
                    let Stage::Book(book) = &mut browser.stage else {
                        return Err(ReadError::Denied);
                    };
                    if book.selected != Some(index) {
                        return Err(ReadError::Denied);
                    }
                    book.preview = preview.map(|p| display::Preview::mount(p, window, cx));
                    if book.preview.is_none() {
                        panel.notice = Some("内容不受支持或超过预览限制，请返回选择其他条目。");
                    }
                }
                _ => return Err(ReadError::Revoked),
            }
            Ok(true)
        });
        match result {
            Ok(true) => {}
            Ok(false) => {
                panel.archive = None;
                panel.focus_archive(Action::Pick, window, cx);
                return;
            }
            Err(e) => {
                panel.archive = None;
                panel.notice = Some(error(e));
            }
        }
        panel.mount(window, cx);
    }
}
