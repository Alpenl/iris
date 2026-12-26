//! Only an explicit visit to the account page can request an OS credential.
//! The lifetime of an OAuth attempt spans windows, just like the shared updater.

use gpui::App;
use iris_app::account::{Account, AccountError, Action, Provider, Step};
use iris_app::telemetry::Telemetry;

use super::WindowManager;

impl WindowManager {
    pub(in crate::ui) fn account(cx: &App) -> Option<&Account> {
        cx.try_global::<Self>()?.account.as_ref()
    }

    fn notify_settings(cx: &mut App) {
        for win in Self::live_windows(cx) {
            if let Some(root) = win.root.upgrade() {
                cx.notify(root.entity_id());
            }
        }
    }

    pub(in crate::ui) fn account_action(action: Action, cx: &mut App) {
        if Self::account(cx).is_none() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let Some(job) = cx
            .global_mut::<Self>()
            .account
            .as_mut()
            .and_then(|a| a.begin(action))
        else {
            return;
        };
        Self::notify_settings(cx);
        cx.spawn(async move |cx| {
            let executor = cx.background_executor().clone();
            let result = match executor.spawn(async move { job.run() }).await {
                Ok(Step::Browser(browser)) => {
                    if let Some(url) = browser.url() {
                        cx.update(|cx| cx.open_url(url));
                    }
                    let timer = executor.clone();
                    let grant =
                        executor
                            .spawn(async move {
                                browser.wait(move |duration| timer.timer(duration)).await
                            })
                            .await;
                    match grant {
                        Ok(grant) => {
                            let ready = cx.update(|cx| {
                                let ready = cx
                                    .global_mut::<Self>()
                                    .account
                                    .as_mut()
                                    .is_some_and(|account| account.begin_exchange(&grant));
                                Self::notify_settings(cx);
                                ready
                            });
                            if ready {
                                executor.spawn(async move { grant.exchange() }).await
                            } else {
                                Err(AccountError::Cancelled)
                            }
                        }
                        Err(error) => Err(error),
                    }
                }
                Ok(Step::Done(completion)) => Ok(completion),
                Err(error) => Err(error),
            };
            cx.update(|cx| {
                if let Some(account) = cx.global_mut::<Self>().account.as_mut() {
                    let discover = result.is_ok()
                        && (matches!(
                            action,
                            Action::Login(Provider::Github)
                                | Action::Link(Provider::Github)
                                | Action::AuthorizeGithub
                        ) || (action == Action::Restore && account.unchecked()));
                    account.finish(result);
                    let remaining = account.github_access_remaining();
                    // Also repaint a settings page left open past the token's
                    // deadline. Replacing this task cancels the previous timer.
                    let expiry = remaining.map(|delay| {
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(delay).await;
                            cx.update(Self::notify_settings);
                        })
                    });
                    cx.global_mut::<Self>().github_expiry = expiry;
                    if discover && remaining.is_some() {
                        Self::account_action(Action::Discover, cx);
                    } else {
                        Self::notify_settings(cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn telemetry(cx: &App) -> Option<&std::sync::Arc<Telemetry>> {
        cx.try_global::<Self>()?
            .telemetry
            .as_ref()
            .map(|(sink, _)| sink)
    }

    pub(in crate::ui) fn upload_diagnostics(cx: &mut App) -> bool {
        let Some(upload) = Self::telemetry(cx).and_then(|sink| sink.begin_upload()) else {
            return false;
        };
        Self::notify_settings(cx);
        cx.spawn(async move |cx| {
            cx.background_executor()
                .spawn(async move {
                    upload.send();
                })
                .await;
            cx.update(Self::notify_settings);
        })
        .detach();
        true
    }

    pub(super) fn start_telemetry(cx: &mut App) {
        if Self::account(cx).is_none() {
            return;
        }
        let Some(shell) = Self::live_windows(cx)
            .first()
            .and_then(|w| w.shell.upgrade())
        else {
            return;
        };
        let telemetry = Telemetry::install();
        telemetry.configure(shell.read(cx).app.telemetry_policy());
        let sink = telemetry.clone();
        let executor = cx.background_executor().clone();
        let worker = cx.background_executor().spawn(async move {
            sink.run(|delay| executor.timer(delay)).await;
        });
        cx.global_mut::<Self>().telemetry = Some((telemetry, worker));
    }
}
