//! The viewport owns no plugin runtime. It reads the latest immutable layer
//! only while the exact window, installation, media load and grant are live.
mod paint;

use super::{Action, CHANGED, Desktop, Offer, Page, Purpose, Review, runner};
use crate::ui::kit::Appearance;
use gpui::{Context, IntoElement, Role, Window, canvas, div, prelude::*};
use iris_app::shortcuts::Content;
use std::rc::Rc;

pub(super) struct Layer {
    label: String,
    nodes: Rc<[runner::OverlayNode]>,
}

impl Desktop {
    pub(super) fn overlay_target(&self) -> bool {
        self.command_owner().is_some()
            && matches!(self.shortcut_content(), Content::Video | Content::Image)
    }

    pub(in crate::ui) fn reset_plugin_overlay(&mut self, cx: &mut Context<Self>) {
        if self
            .contributions
            .active
            .as_ref()
            .is_some_and(|a| a.purpose == Purpose::Overlay)
        {
            self.release_contributions(cx);
            cx.notify();
        }
    }

    /// A user may select another command on an already displayed layer.
    /// Keep its original expiry, guest state and grant. Another installation
    /// or load must go through the full activation path.
    pub(super) fn update_overlay(
        &mut self,
        page: &Page,
        review: &Review,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        let Some(active) = self.current_contribution(cx).filter(|active| {
            active.purpose == Purpose::Overlay
                && active.overlay.is_some()
                && active.cancel.is_none()
                && active.context == review.context
                && page.snapshot.current().and_then(|i| i.owner.registration())
                    == Some(&active.lease.owner)
        }) else {
            return Ok(false);
        };
        let lease = active.lease.clone();
        let pending = self.plugin_center.update(cx, |center, _| {
            center.submit_overlay(review.context.profile, &lease, None, &review.offer.command)
        })?;
        self.contributions.active.as_mut().ok_or(CHANGED)?.cancel = Some(pending.cancel_token());
        self.wait_overlay(page, &review.offer, pending, window, cx);
        Ok(true)
    }

    pub(super) fn wait_overlay(
        &mut self,
        page: &Page,
        offer: &Offer,
        pending: runner::Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = offer.title.clone();
        self.spawn_waiting_contribution(
            page,
            "正在等待插件返回画面叠层，可随时取消。",
            async move { pending.recv().await },
            move |view, waiting, lease, profile, valid, result, window, cx| {
                let layer = if valid
                    && view.overlay_target()
                    && window.is_window_active()
                    && window.is_visible()
                {
                    result
                        .map_err(|_| "叠层命令已停止，请核对安装状态和授权。")
                        .and_then(|ready| {
                            view.plugin_center.update(cx, |center, _| {
                                center.finish_overlay(profile, &lease, ready)
                            })
                        })
                } else {
                    Err(CHANGED)
                };
                let nodes = match layer {
                    Ok(nodes) => nodes,
                    Err(message) => {
                        return view.finish_waiting_notification(
                            waiting,
                            &lease.owner,
                            message,
                            window,
                            cx,
                        );
                    }
                };
                if nodes.is_empty() {
                    view.release_contributions(cx);
                } else if let Some(active) = view.contributions.active.as_mut() {
                    active.cancel = None;
                    active.overlay = Some(Layer {
                        label: format!("插件画面叠层 · {} · {title}", lease.owner.id()),
                        nodes: nodes.into(),
                    });
                }
                view.plugin_action(waiting, Action::Close, window, cx);
                view.message = None;
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn plugin_overlay(
        &self,
        appearance: Appearance,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let layer = self.contributions.active.as_ref()?.overlay.as_ref()?;
        if self.modal_open() || self.choosing || !self.overlay_target() {
            return None;
        }
        let active = self.current_contribution(cx)?;
        if active.cancel.is_some() || !self.active_session_holds(active, cx, |_, _| true) {
            return None;
        }
        let nodes = layer.nodes.clone();
        Some(
            div()
                .id("plugin-static-overlay")
                .accessibility_id("plugin-static-overlay")
                .role(Role::Image)
                .aria_label(layer.label.clone())
                .absolute()
                .inset_0()
                .overflow_hidden()
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            paint::draw(&nodes, appearance, bounds, window, cx);
                        },
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
    }
}

#[cfg(test)]
mod tests;
