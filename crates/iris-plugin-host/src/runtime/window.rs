use super::Control;
use crate::actor::Executor;
use crate::auth::BrowserOpen;
use crate::enhancement::AttachmentRegistry;
use crate::files::FileExecutor;
use crate::json_error;
use iris_api::v2::{ErrorCode, Generation, HostEvent, Id, source::PlaybackSnapshot};
use iris_base::net::http_client::HttpCancel;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// Per-plugin attached window state owned by [`Control`]; UI-facing presentation
/// and stream session lifecycles converge through [`crate::WindowSession`].
pub(crate) struct WindowState {
    pub generation: Generation,
    pub queue_revision: Arc<AtomicU64>,
    pub files: FileExecutor,
    pub media: HttpCancel,
    /// Only allocated when a candidate relay is prepared before releasing this media.
    pub next_media: std::sync::OnceLock<HttpCancel>,
    pub attachments: Arc<AttachmentRegistry>,
}

impl Drop for WindowState {
    fn drop(&mut self) {
        self.media.cancel();
        if let Some(next) = self.next_media.take() {
            next.cancel();
        }
    }
}

impl Control {
    /// Synchronously attaches a window to this control actor (no filesystem,
    /// compilation, or network waits; artifact directories are created lazily).
    pub(crate) fn attach_window(
        &mut self,
        window: Id,
        generation: Generation,
        snapshot: Option<PlaybackSnapshot>,
        queue_revision: Arc<AtomicU64>,
        browser: BrowserOpen,
    ) -> Result<(), ErrorCode> {
        self.live()?;
        if self.windows.contains_key(&window) {
            return Err(ErrorCode::BadState);
        }
        if self.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
            return Err(ErrorCode::QuotaExceeded);
        }
        let snapshot =
            snapshot.and_then(|snap| super::events::project_snapshot(snap, &self.installed.grants));
        let event = iris_core::bounded_json::encode(
            &HostEvent::<serde_json::Value>::WindowOpened { snapshot },
            iris_api::v2::MESSAGE_LIMIT - 512,
        )
        .map_err(json_error)?;
        let files = self.services.open_window(window, generation, browser)?;
        if let Some(actor) = &self.actor
            && let Err(error) = actor.open_window_with_trusted_event(
                window,
                generation,
                queue_revision.load(Ordering::Relaxed),
                event,
            )
        {
            self.services.window_changed(window, None);
            return Err(error);
        }
        self.windows.insert(
            window,
            WindowState {
                generation,
                queue_revision,
                files,
                media: HttpCancel::default(),
                next_media: Default::default(),
                attachments: Arc::new(AttachmentRegistry::default()),
            },
        );
        Ok(())
    }
}
