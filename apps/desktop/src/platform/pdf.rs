//! A host-approved offline PDF component, never an in-process parser.
//! Only the host can supply a verified, isolated launcher. A missing launcher,
//! a revoked installation or an unsupported platform disables this operation.
use iris_app::document::{DocumentError, PageRequest, RenderedPage};

#[cfg(target_os = "macos")]
#[path = "pdf/record.rs"]
mod record;
#[cfg(target_os = "macos")]
#[path = "pdf/session.rs"]
mod session;

#[cfg(target_os = "macos")]
pub(crate) use record::MAX_INPUT_BYTES;
#[cfg(not(target_os = "macos"))]
pub(crate) const MAX_INPUT_BYTES: u64 = 64 << 20;

#[cfg(target_os = "macos")]
use iris_base::rt::{CancelToken, Deadline};
#[cfg(target_os = "macos")]
use std::{io, os::unix::net::UnixStream, process::Child, sync::Arc};

/// The installation service owns verification, updates and process isolation.
/// The endpoint is anonymous, single-use and initially empty. The implementation
/// must verify a live grant, launch within the deadline, and deny child processes,
/// network and user files. No executable name comes from a viewer or a document.
#[cfg(target_os = "macos")]
pub(crate) trait ApprovedPdfHost: Send + Sync {
    /// Tied to one immutable, verified installation. Revoke on removal or upgrade.
    fn revocation(&self) -> &CancelToken;
    fn launch(&self, channel: UnixStream, deadline: Deadline) -> io::Result<Child>;
}

#[derive(Clone, Default)]
pub(crate) struct PdfEngine {
    #[cfg(target_os = "macos")]
    backend: Option<Arc<session::Backend>>,
}

#[cfg(target_os = "macos")]
impl From<Arc<dyn ApprovedPdfHost>> for PdfEngine {
    fn from(host: Arc<dyn ApprovedPdfHost>) -> Self {
        Self {
            backend: Some(Arc::new(session::Backend::new(host))),
        }
    }
}

impl PdfEngine {
    pub(crate) fn available(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.backend
                .as_ref()
                .is_some_and(|backend| backend.active())
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Worker-only. Call only after an explicit whole-input approval.
    /// The caller must finish and commit the result through the original view.
    pub(crate) fn render(&self, request: &PageRequest) -> Result<RenderedPage, DocumentError> {
        if !self.available() {
            return Err(DocumentError::Render);
        }
        request.check()?;
        if !(1..=MAX_INPUT_BYTES).contains(&request.size()) {
            return Err(DocumentError::Size);
        }
        #[cfg(target_os = "macos")]
        {
            self.backend
                .as_ref()
                .ok_or(DocumentError::Render)?
                .render(request)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(DocumentError::Render)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_unverified_host_is_activated_by_default() {
        fn worker_safe<T: Clone + Send + Sync + 'static>() {}
        worker_safe::<PdfEngine>();
        assert!(!PdfEngine::default().available());
    }
}
