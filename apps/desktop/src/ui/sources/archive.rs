//! Read-only ZIP / CBZ in the existing source dialog. The host chooses
//! the file, the user approves the index and then one exact member at a
//! time. A close never leaves a detached permission or an exported copy.
pub(super) mod display;
mod limits;
mod page;
#[cfg(test)]
mod tests;
mod worker;

use super::{Desktop, Mode, PAGE, Panel, Phase, Target, message, session};
use gpui::{Context, PathPromptOptions, Task, Window};
use iris_app::resources::{ReadError, ReadPurpose};
use iris_base::rt::CancelToken;
use page::Page;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Pick,
    #[cfg(feature = "devtools")]
    Probe,
    Browse,
    Approve,
    Row(usize),
    Next,
    Previous,
    Preview,
    #[cfg(feature = "devtools")]
    Play,
    Back,
    Exit,
}

pub(super) struct Browser {
    owner: CancelToken,
    selection: Option<session::SelectionKey>,
    expires: Instant,
    stage: Stage,
    work: Option<Task<()>>,
    _deadline: Task<()>,
}

enum Stage {
    Picking,
    #[cfg(feature = "devtools")]
    Probing,
    Review(session::Selection),
    Book(Book),
}

impl Stage {
    fn retry_notice(&self) -> Option<&'static str> {
        match self {
            Self::Review(_) => Some("目录读取中断。可重新允许只读目录，或退出压缩包。"),
            Self::Book(book)
                if book.directory.archive.is_active()
                    && book.row().is_some()
                    && book.preview.is_none() =>
            {
                Some("连接中断，未显示部分内容。可重新允许预览此项，或返回目录。")
            }
            _ => None,
        }
    }
}

struct Book {
    directory: worker::Directory,
    page: Page,
    selected: Option<usize>,
    preview: Option<display::Preview>,
}

impl Book {
    fn new(directory: worker::Directory) -> Self {
        Self {
            page: Page::new(&directory.rows, ""),
            directory,
            selected: None,
            preview: None,
        }
    }

    fn choose(&mut self, index: usize) -> Result<(), ReadError> {
        if self.selected.is_some() || !self.page.visible().contains(&index) {
            return Err(ReadError::Denied);
        }
        let rows = &self.directory.rows;
        if let Some(folder) = self.page.folder(&rows[index].name) {
            self.page = Page::new(rows, folder);
        } else {
            self.selected = Some(index);
        }
        Ok(())
    }

    fn back(&mut self) -> Result<(), ReadError> {
        if self.selected.take().is_some() {
            self.preview = None;
        } else {
            self.page = self
                .page
                .parent(&self.directory.rows)
                .ok_or(ReadError::Denied)?;
        }
        Ok(())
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
        ReadError::Changed => "压缩包版本已改变，请重新选择文件。",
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

pub(super) struct RowDisplay {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub eligible: bool,
}

impl Browser {
    #[cfg(feature = "devtools")]
    pub(super) fn package(&self) -> Option<std::sync::Arc<iris_app::resources::archive::Archive>> {
        let Stage::Book(book) = &self.stage else {
            return None;
        };
        let directory = &book.directory;
        if !self.live()
            || book.selected.is_some()
            || !book.page.prefix.is_empty()
            || !iris_app::resources::hls::offline::is_index(
                &directory.archive,
                &directory.rows.first()?.name,
            )
        {
            return None;
        }
        Some(directory.archive.clone())
    }

    #[cfg(feature = "devtools")]
    pub(super) fn playback_scope(&self) -> (CancelToken, Instant) {
        (self.owner.clone(), self.expires)
    }

    #[cfg(feature = "devtools")]
    pub(super) fn playback_work(&mut self, task: Option<Task<()>>) {
        self.work = task;
    }

    /// The first entry shown, how many are, and how many there are.
    pub(super) fn position(&self) -> Option<(usize, usize, usize)> {
        let Stage::Book(book) = &self.stage else {
            return None;
        };
        let page = &book.page;
        Some((page.offset, page.visible().len(), page.len()))
    }

    pub(super) fn row_display(&self, index: usize) -> Option<RowDisplay> {
        let Stage::Book(book) = &self.stage else {
            return None;
        };
        if !self.live() {
            return None;
        }
        if !book.page.visible().contains(&index) {
            return None;
        }
        let row = book.directory.rows.get(index)?;
        let name = row.name.strip_prefix(&book.page.prefix)?;
        if let Some((folder, _)) = name.split_once('/') {
            return Some(RowDisplay {
                name: folder.to_owned(),
                folder: true,
                size: 0,
                eligible: true,
            });
        }
        Some(RowDisplay {
            name: name.to_owned(),
            folder: false,
            size: row.size,
            eligible: row.eligible(),
        })
    }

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
            selection: None,
            expires,
            stage: Stage::Picking,
            work: None,
            _deadline: deadline,
        }
    }

    fn matches(&self, session: Option<&session::Session>, selected: Option<usize>) -> bool {
        match self.selection {
            Some(selection) => selection.current(session, selected),
            None => session.is_none() && selected.is_none(),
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
            && matches!(&self.stage, Stage::Book(book) if book.selected.is_some() || !book.page.prefix.is_empty())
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
                        #[cfg(feature = "devtools")]
                        if self.package().is_some() {
                            add(Action::Play);
                        }
                        for &i in book.page.visible() {
                            add(Action::Row(i));
                        }
                        if book.page.offset > 0 {
                            add(Action::Previous);
                        }
                        if book.page.offset + PAGE < book.page.len() {
                            add(Action::Next);
                        }
                        if !book.page.prefix.is_empty() {
                            add(Action::Back);
                        }
                    }
                }
                Stage::Picking => {}
                #[cfg(feature = "devtools")]
                Stage::Probing => {}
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

    #[cfg(feature = "devtools")]
    fn probe(
        &mut self,
        review: super::http_url::DirectReview,
        profile: u64,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.stage = Stage::Probing;
        let owner = self.owner.clone();
        let cancel = owner.clone();
        let expires = self.expires;
        let work = cx.background_executor().spawn(async move {
            review
                .archive(profile, cancel, expires)
                .map(Reply::Selected)
        });
        self.work = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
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
                // Keep the original review while the one authorized request
                // runs. A temporary failure can return to this decision
                // without reopening the source or automatically retrying.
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
            (Action::Back, Stage::Book(book)) => return book.back(),
            (Action::Row(index), Stage::Book(book)) => return book.choose(index),
            (Action::Previous, Stage::Book(book))
                if book.selected.is_none() && book.page.offset > 0 =>
            {
                book.page.offset -= PAGE;
                return Ok(());
            }
            (Action::Next, Stage::Book(book))
                if book.selected.is_none() && book.page.offset + PAGE < book.page.len() =>
            {
                book.page.offset += PAGE;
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
    pub(super) fn archive_profile(&self) -> Option<u64> {
        self.profile
            .filter(|&(id, session)| id != 0 && session != 0)
            .map(|(id, _)| id)
    }

    pub(super) fn archive_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let Some(profile) = self.archive_profile() else {
            self.archive = None;
            self.mount(window, cx);
            return;
        };
        let restore = match (action, self.archive.as_ref().map(|b| &b.stage)) {
            (Action::Back, Some(Stage::Book(book))) => book
                .selected
                .or_else(|| book.page.anchor())
                .map(Action::Row),
            #[cfg(feature = "devtools")]
            (Action::Exit, _) if self.direct_review.is_some() => Some(Action::Probe),
            (Action::Exit, _) if self.session.is_some() => Some(Action::Browse),
            (Action::Exit, _) => Some(Action::Pick),
            _ => None,
        };
        let result = match action {
            Action::Pick if self.editing() => {
                let expires = Instant::now() + Duration::from_secs(30 * 60);
                let mut browser = Browser::new(expires, window, cx);
                browser.pick(profile, window, cx);
                self.archive = Some(browser);
                Ok(())
            }
            #[cfg(feature = "devtools")]
            Action::Probe if self.archive.is_none() => {
                let Some(review) = self.direct_review.as_ref().filter(|r| r.allows_archive())
                else {
                    return;
                };
                let expires = Instant::now() + Duration::from_secs(30 * 60);
                let mut browser = Browser::new(expires, window, cx);
                browser.probe(review.clone(), profile, window, cx);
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
                        browser.selection = Some(session.selection_key(index));
                        browser.review(file).map(|()| self.archive = Some(browser))
                    }
                    Err(e) => {
                        self.notice = Some(message(e, false));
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
                if browser.matches(self.session.as_ref(), self.selected) {
                    browser.command(action, window, cx)
                } else {
                    Err(ReadError::Revoked)
                }
            }
        };
        if let Err(e) = result {
            self.archive = None;
            self.notice = Some(error(e));
        }
        if let Some(target) = restore {
            self.focus_action(super::Action::Archive(target), window, cx);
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
                panel.archive_profile().is_some()
                    && panel.profile == self.source_profile()
                    && panel.archive.as_ref().is_some_and(|browser| {
                        browser.owner.same_token(owner)
                            && !browser.owner.is_cancelled()
                            && Instant::now() < browser.expires
                            && browser.matches(panel.session.as_ref(), panel.selected)
                    })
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
        // The owner and selected listing must still match even for errors.
        // A changed ETag revokes the reader first, so its liveness alone
        // cannot distinguish that case from a late reply on another page.
        if !current {
            panel.archive = None;
            let _ = panel.rebuild(cx);
            cx.notify();
            return;
        }
        if matches!(result, Err(ReadError::Changed))
            && let Some(selection) = browser.selection
        {
            panel.archive = None;
            panel.selection_changed(selection, window, cx);
            return;
        }
        let result = result.and_then(|reply| {
            if !browser.live() {
                return Err(ReadError::Revoked);
            }
            match reply {
                Reply::Cancelled => return Ok(false),
                Reply::Selected(file) if matches!(browser.stage, Stage::Picking) => {
                    browser.review(file)?
                }
                #[cfg(feature = "devtools")]
                Reply::Selected(file) if matches!(browser.stage, Stage::Probing) => {
                    browser.review(file)?
                }
                Reply::Listed(directory)
                    if matches!(browser.stage, Stage::Review(_))
                        && directory.archive.is_active() =>
                {
                    browser.stage = Stage::Book(Book::new(directory));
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
                panel.focus_action(super::Action::Archive(Action::Pick), window, cx);
                return;
            }
            Err(e) => {
                if e == ReadError::Transport
                    && (browser.selection.is_some() || panel.direct_review.is_some())
                    && let Some(notice) = browser.stage.retry_notice()
                {
                    panel.notice = Some(notice);
                } else {
                    panel.archive = None;
                    panel.notice = Some(error(e));
                }
            }
        }
        panel.mount(window, cx);
    }
}
