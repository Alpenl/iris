//! A separate, single-use user grant enters the same bounded installation lane.
use super::{
    Action, Binding, Deadline, ErrorCode, HostCommand, Installation, Invocation, MAX_TIME,
    ManifestIndex, Pending, Ready, Runner, Scope, SelectedRelease, Session, ViewerResult,
    ViewerSpec,
};
use crate::{
    catalog::viewers::{Input, Offer},
    manifest::{Manifest, PackageEntry},
    script::ScriptViewerReader,
    session::Call,
    wasm::ViewerWork,
};
use iris_base::rt::CancelToken;
use iris_core::resource::ReadError;

pub(super) fn link_viewer_input(
    session: &mut Session,
    input: &CancelToken,
    call: &Call,
) -> Result<(), ErrorCode> {
    if input.link(call.cancel_token()).is_err() {
        session.abort_unassigned(call);
        return Err(ErrorCode::Cancelled);
    }
    Ok(())
}

pub(super) fn validate_viewer_request<'a>(
    index: &'a ManifestIndex,
    session: &Session,
    selected: &SelectedRelease,
    offer: &'a Offer,
    input: &Input,
    binding: &Binding,
    extension: Option<&str>,
) -> Result<(&'a ViewerSpec, &'a Manifest), ErrorCode> {
    let spec = offer.viewer().ok_or(ErrorCode::Unsupported)?;
    let manifest = index.get(offer.owner()).ok_or(ErrorCode::StaleHandle)?;
    if !offer.current(index, selected, input)
        || !matches!(input.scope(), Scope::Normal { profile, window, view, .. }
            if profile == input.identity().profile && window != 0 && view != 0)
        || !session.is_enabled(offer.owner())
        || !session.holds(index, offer.access(), binding)
    {
        return Err(ErrorCode::Denied);
    }
    if input.size() == 0
        || input.size() < spec.prefix_len() as u64
        || (spec.prefix_len() == 0 && !spec.matches(extension, &[]))
    {
        return Err(ErrorCode::Unsupported);
    }
    Ok((spec, manifest))
}

/// The trusted application retains the source and must bind the closure to
/// this exact selection and revision. Recheck the source before and after
/// each read. Only the host sees the transport or the optional file suffix.
pub struct ViewerRequest<'a, F> {
    pub offer: &'a Offer,
    pub input: &'a Input,
    pub binding: &'a Binding,
    pub extension: Option<String>,
    pub locator: Option<String>,
    pub read: F,
}

impl Runner {
    pub fn submit_viewer<F>(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ViewerRequest<'_, F>,
    ) -> Result<Pending, ErrorCode>
    where
        F: FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send + 'static,
    {
        let ViewerRequest {
            offer,
            input,
            binding,
            extension,
            locator,
            read,
        } = request;
        session.expire();
        let (spec, manifest) = validate_viewer_request(
            index,
            session,
            &installation.1,
            offer,
            input,
            binding,
            extension.as_deref(),
        )?;
        let entry = PackageEntry::from_manifest(manifest).map_err(|_| ErrorCode::Unsupported)?;
        let existing = self.route(index, session, &installation, offer.owner())?;
        let deadline = Deadline::at(input.expires())
            .min_duration(MAX_TIME)
            .instant();
        let action = match entry {
            PackageEntry::Wasm => {
                let work =
                    ViewerWork::new(input.size(), deadline, extension, locator, Box::new(read))?;
                Action::Viewer(work, input.token().clone())
            }
            PackageEntry::Script => {
                let reader = ScriptViewerReader::new(
                    input.size(),
                    deadline,
                    extension,
                    locator,
                    spec.clone(),
                    Box::new(read),
                )?;
                Action::ScriptViewer(reader, input.token().clone())
            }
            PackageEntry::Declarative => return Err(ErrorCode::Unsupported),
        };
        if input.token().is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let invocation = Invocation::begin_viewer(
            session,
            index,
            offer.owner(),
            binding,
            input.scope(),
            offer.access(),
            deadline,
        )?;
        link_viewer_input(session, input.token(), invocation.call())?;
        self.enqueue(session, installation, existing, invocation, action)
    }
}

impl Ready {
    /// A delivery consumes this receipt. Raw Read continuations never leave
    /// the runner. The caller still owns the live window and selected source.
    pub fn finish_viewer(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        offer: &Offer,
        input: &Input,
    ) -> Result<ViewerResult, ErrorCode> {
        if !self
            .viewer_input
            .as_ref()
            .is_some_and(|t| t.same_token(input.token()))
            || offer.viewer().is_none()
            || !offer.current(index, current, input)
        {
            session.cancel(self.completion.call());
            return Err(ErrorCode::StaleHandle);
        }
        self.apply(
            index,
            session,
            current,
            input.scope(),
            offer.access(),
            |commands| {
                let [
                    HostCommand::ViewerResult {
                        result: result @ ViewerResult::Display { .. },
                        ..
                    },
                ] = commands
                else {
                    return Err(ErrorCode::Denied);
                };
                Ok(result.clone())
            },
        )?
    }
}
