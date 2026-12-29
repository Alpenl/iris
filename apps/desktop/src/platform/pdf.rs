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

use iris_base::rt::CancelToken;
#[cfg(target_os = "macos")]
use iris_base::rt::Deadline;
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

    /// A new document owns this child only. The installer can revoke every
    /// open window in one operation. Closing one window never retires a peer.
    pub(crate) fn window_token(&self) -> Option<CancelToken> {
        #[cfg(target_os = "macos")]
        {
            self.backend.as_ref()?.window_token()
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Authorization must never follow a replacement installation, even if
    /// the original launcher has not yet finished shutting down.
    pub(crate) fn current_in(&self, installed: &Self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.backend
                .as_ref()
                .zip(installed.backend.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b) && a.active())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = installed;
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
        let empty = PdfEngine::default();
        assert!(!empty.available());
        assert!(!empty.current_in(&empty));
        assert!(empty.window_token().is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn window_leases_are_independent_and_never_follow_a_replacement() {
        struct Deny(CancelToken);
        impl ApprovedPdfHost for Deny {
            fn revocation(&self) -> &CancelToken {
                &self.0
            }
            fn launch(&self, _: UnixStream, _: Deadline) -> io::Result<Child> {
                panic!("review must not launch a component");
            }
        }
        let first: Arc<dyn ApprovedPdfHost> = Arc::new(Deny(CancelToken::new()));
        let next: Arc<dyn ApprovedPdfHost> = Arc::new(Deny(CancelToken::new()));
        let engine = PdfEngine::from(first.clone());
        let replacement = PdfEngine::from(next);
        let left = engine.window_token().unwrap();
        let right = engine.clone().window_token().unwrap();
        assert!(!left.same_token(&right));
        assert!(engine.current_in(&engine.clone()));
        assert!(!engine.current_in(&replacement));
        left.cancel();
        assert!(!right.is_cancelled() && engine.available());
        first.revocation().cancel();
        assert!(right.is_cancelled());
        assert!(engine.window_token().is_none());
        assert!(!engine.current_in(&engine));
        assert!(replacement.available());
    }
}
