//! This panel owns an offline lease only while it displays the review.
//! Never construct a profile writer, plugin center or guest in safe mode.
use super::{
    Candidate, Desktop, Item, Page,
    maintenance::Choice,
    prompt::{Intent, Transfer},
};
use crate::startup::safe::RepairTarget;
use gpui::{Context, Window};
use iris_base::rt::CancelToken;
use iris_data::{Profile, config::DamagedFile};
use iris_plugin_host::{
    ProfileMode,
    install::{InstallError, InstallStore, SelectedRelease},
};
use std::io;

enum Action {
    Preserve(DamagedFile),
    Suspend(SelectedRelease),
    Uninstall(SelectedRelease),
}

impl Action {
    fn verbs(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Preserve(_) => None,
            Self::Suspend(s) if s.suspended() => Some(("解除停用", "Lift suspension on")),
            Self::Suspend(_) => Some(("停用", "Suspend")),
            Self::Uninstall(_) => Some(("保留数据卸载", "Uninstall and keep data for")),
        }
    }

    fn label(&self, en: bool) -> String {
        if let Self::Preserve(file) = self {
            return if en {
                format!("Set aside damaged {}", file.name())
            } else {
                format!("隔离损坏的 {}", file.name())
            };
        }
        let (zh, eng) = self.verbs().expect("release action has verbs");
        let verb = if en { eng } else { zh };
        let (Self::Suspend(s) | Self::Uninstall(s)) = self else {
            unreachable!()
        };
        if crate::ui::plugins::short_release(s.version()) {
            format!("{verb} {} {}", s.id(), s.version())
        } else {
            format!(
                "{verb} {} · SHA-256 {}",
                s.id(),
                iris_base::text::hex_encode(&s.sha256()[..8])
            )
        }
    }

    fn matches_term(&self, term: &super::catalog::QueryTerm) -> bool {
        match self {
            Self::Preserve(file) => {
                term.matches("隔离损坏的 Set aside damaged") || term.matches(file.name())
            }
            Self::Suspend(s) | Self::Uninstall(s) => {
                let (zh, en) = self.verbs().unwrap_or_default();
                if term.matches(zh) || term.matches(en) || term.matches(s.id()) {
                    return true;
                }
                if crate::ui::plugins::short_release(s.version()) {
                    term.matches(s.version())
                } else {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    let mut buf = [0u8; 16];
                    for (i, &b) in s.sha256()[..8].iter().enumerate() {
                        buf[i * 2] = HEX[(b >> 4) as usize];
                        buf[i * 2 + 1] = HEX[(b & 0x0f) as usize];
                    }
                    term.matches("· sha-256")
                        || std::str::from_utf8(&buf).is_ok_and(|h| term.matches(h))
                }
            }
        }
    }

    fn body(&self, en: bool) -> String {
        macro_rules! msg {
            ($($pat:pat $(if $g:expr)? => ($zh:literal, $eng:literal);)+) => {
                match self { $($pat $(if $g)? => if en { $eng } else { $zh },)+ }
            };
        }
        let detail = msg! {
            Self::Preserve(_) => ("原文件原样移入资料内新建的 recovery- 文件夹，下次启动将使用默认值。不会改动作品或数据库。", "The original will move intact to a new recovery- folder inside this profile. The next launch will use defaults. No work or database will change.");
            Self::Suspend(s) if s.suspended() => ("仅解除这个版本的停用状态。仍需独立信任与授权，已撤销版本仍不能运行。", "Only this suspension is lifted. Trust and grants remain separate. Revoked versions stay blocked.");
            Self::Suspend(_) => ("下次普通启动会跳过该版本。稍后可从此处解除停用。保留插件包和作品。", "Normal startup will skip this version. Return here to lift the suspension. Packages and work are retained.");
            Self::Uninstall(_) => ("移除安装选择，保留原始包和全部作品。再次使用需要重新核对安装。", "Remove this installation but retain packages and all work. A new installation review is required to use it again.");
        };
        format!("{}\n\n{detail}", self.label(en))
    }
}

pub(super) struct Review {
    profile: Profile,
    store: Option<InstallStore>,
    actions: Vec<Action>,
    incomplete: bool,
}

impl Review {
    fn scan(target: &RepairTarget, token: &CancelToken) -> Result<Self, ()> {
        if token.is_cancelled() {
            return Err(());
        }
        let profile = target.acquire().map_err(|_| ())?;
        let mut actions = Vec::new();
        let mut incomplete = false;
        for damaged in [
            DamagedFile::settings(&profile),
            crate::ui::devices::Controls::damaged(&profile),
            crate::ui::window_placement::Layout::damaged(&profile),
            RepairTarget::damaged_startup(&profile),
        ] {
            match damaged {
                Ok(Some(file)) => actions.push(Action::Preserve(file)),
                Ok(None) => (),
                Err(_) => incomplete = true,
            }
        }
        let path = profile.root().map_err(|_| ())?.join("plugins");
        let store = match InstallStore::open(&path, ProfileMode::Normal) {
            Ok(store) => {
                match store.repair_selections() {
                    Ok((all, unreadable)) => {
                        incomplete |= unreadable != 0;
                        for release in all {
                            if token.is_cancelled() {
                                return Err(());
                            }
                            actions.push(Action::Suspend(release.clone()));
                            actions.push(Action::Uninstall(release));
                        }
                    }
                    Err(_) => incomplete = true,
                }
                Some(store)
            }
            Err(InstallError::Io(io::ErrorKind::NotFound)) => None,
            Err(_) => {
                incomplete = true;
                None
            }
        };
        profile.root().map_err(|_| ())?;
        Ok(Self {
            profile,
            store,
            actions,
            incomplete,
        })
    }

    pub(super) fn rows<'a>(
        &'a self,
        en: bool,
        query: &'a str,
    ) -> impl Iterator<Item = Candidate> + 'a {
        let terms = super::catalog::query_terms(query);
        self.actions
            .iter()
            .enumerate()
            .filter(move |(_, action)| {
                terms.is_empty() || terms.all(|term| action.matches_term(term))
            })
            .map(move |(i, action)| Candidate {
                item: Item::Repair(i),
                name: action.label(en),
                hint: if en { "Review" } else { "核对后应用" }.into(),
                shortcuts: Default::default(),
            })
    }

    fn commit(mut self, index: usize) -> Result<(), ()> {
        if index >= self.actions.len() {
            return Err(());
        }
        let root = self.profile.root().map_err(|_| ())?;
        let store = self.store.filter(|s| s.belongs_to(&root.join("plugins")));
        match self.actions.swap_remove(index) {
            Action::Preserve(file) => file.preserve(&self.profile).map(|_| ()).map_err(|_| ()),
            Action::Suspend(s) => store
                .ok_or(())?
                .set_suspended(&s, !s.suspended())
                .map_err(|_| ()),
            Action::Uninstall(s) => store.ok_or(())?.uninstall(&s).map_err(|_| ()),
        }
    }
}

impl Desktop {
    pub(super) fn scan_repairs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.repair_target(cx) else {
            return;
        };
        let token = CancelToken::new();
        let guard = token.clone();
        let title = self
            .appearance
            .label("检查并修复启动问题", "Check and repair startup");
        // Loading and the actionable list are different accessible dialogs.
        // Never announce the list before its owned controls exist.
        self.present_prompt(
            self.appearance.label("正在检查资料", "Checking profile"),
            self.appearance
                .label(
                    "仅检查偏好、设备和手势、布局、启动记录和安装选择…",
                    "Checking settings, devices and gestures, layout, startup record and selections only…",
                )
                .into(),
            Intent::Transfer(Transfer(token.clone())),
            window,
            cx,
        );
        let job = cx
            .background_executor()
            .spawn(async move { Review::scan(&target, &guard) });
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.still_picking(&token, window, cx) || view.repair_target(cx).is_none() {
                    return;
                }
                let a = view.appearance;
                let Ok(review) = result else {
                    let body = a.label(
                        "资料被占用或无法安全读取。请关闭普通窗口并检查资料目录。",
                        "Profile busy or unreadable. Close normal windows and check the profile directory.",
                    );
                    view.present_prompt(title, body.into(), Intent::Maintenance, window, cx);
                    return;
                };
                let warning = a.label(
                    "部分记录无法安全读取，已保留原件。",
                    "Some records could not be safely read. Originals were retained.",
                );
                if review.actions.is_empty() {
                    let body = if review.incomplete { warning } else {
                        a.label(
                            "未发现可隔离的损坏文件或已安装插件。",
                            "No damaged files or installed plugins found.",
                        )
                    };
                    view.present_prompt(title, body.into(), Intent::Maintenance, window, cx);
                    return;
                }
                let incomplete = review.incomplete;
                view.end_prompt(false, None, window, cx);
                if let Some(panel) = view.palette.as_mut() {
                    panel.nav.repairs = Some(review);
                    view.palette_page(Page::Repairs, window, cx);
                    if incomplete && let Some(panel) = view.palette.as_mut() {
                        panel.status = Some(warning);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn review_repair(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = self
            .palette
            .as_ref()
            .filter(|p| p.page == Page::Repairs)
            .and_then(|p| p.nav.repairs.as_ref())
            .and_then(|r| r.actions.get(index))
        else {
            return;
        };
        self.present_prompt(
            self.appearance.label("核对修复", "Review repair"),
            action.body(self.appearance.english()),
            Intent::MaintenanceAction(Some(Box::new(Choice::Repair(index)))),
            window,
            cx,
        );
    }

    pub(super) fn commit_repair(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repair_target(cx).is_none() {
            return;
        }
        let Some(review) = self
            .palette
            .as_mut()
            .filter(|p| p.page == Page::Repairs)
            .and_then(|p| p.nav.repairs.take())
        else {
            return;
        };
        // Confirmation is the commit boundary. Dismissing a cancellable
        // progress UI could hide a write after the last validation.
        let ticket = std::rc::Rc::new(());
        self.present_prompt(
            self.appearance.label("修复启动", "Repair startup"),
            self.appearance
                .label(
                    "正在应用修复，此步骤无法取消。",
                    "Applying repair. This step cannot be cancelled.",
                )
                .into(),
            Intent::ApplyingMaintenance {
                ticket: ticket.clone(),
                _cancel: None,
            },
            window,
            cx,
        );
        let job = cx
            .background_executor()
            .spawn(async move { review.commit(index) });
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !matches!(
                    view.palette.as_ref().and_then(|p| p.prompt.as_ref()).map(|p| &p.intent),
                    Some(Intent::ApplyingMaintenance { ticket: current, .. }) if std::rc::Rc::ptr_eq(current, &ticket)
                ) {
                    return;
                }
                let a = view.appearance;
                let message = if result.is_ok() {
                    a.label(
                        "已修复。请退出后正常启动。",
                        "Repair applied. Quit and restart normally.",
                    )
                } else {
                    a.label(
                        "修复未完成。请重新检查资料。",
                        "Repair incomplete. Check this profile again.",
                    )
                };
                view.dismiss_palette(window, cx);
                view.message = Some(message);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests;
