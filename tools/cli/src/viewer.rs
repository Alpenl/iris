//! Explicit author samples are immutable for one dev/test session. The bridge
//! exposes only an independent, bounded UTF-8 cursor during each open(view).
use crate::{Diagnostic, input, starter};
use iris_api::v2::{
    CHUNK_LIMIT, HostCommand, Id, MESSAGE_LIMIT, Reply, VIEWER_MAX_BYTES, VIEWER_MAX_READS,
    ViewerResult, ViewerSpec,
};
use iris_script::{HostError, ViewerOutput};
use serde_json::Value;
use std::{cell::OnceCell, path::PathBuf, rc::Rc};

const CAPTIONS: &[u8] = b"1\n00:00:01,000 --> 00:00:02,000\nFirst caption\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond caption\n";

#[derive(Debug)]
pub(crate) struct SampleFile {
    path: PathBuf,
    bytes: OnceCell<Rc<[u8]>>,
}

impl SampleFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            bytes: OnceCell::new(),
        }
    }

    fn snapshot(&self) -> Result<Rc<[u8]>, Diagnostic> {
        if let Some(bytes) = self.bytes.get() {
            return Ok(bytes.clone());
        }
        let bytes = input::metadata(starter::parent(&self.path))
            .and_then(|_| input::read(&self.path, VIEWER_MAX_BYTES))
            .map_err(|err| {
                let mut issue = Diagnostic::input("sample", "sample_file", err);
                issue.hint = "Select a readable, unlinked local sample of at most 4 MiB.";
                issue
            })?;
        Ok(self.bytes.get_or_init(|| bytes.into()).clone())
    }
}

pub(crate) fn wrong_target() -> Diagnostic {
    Diagnostic::new(
        "sample",
        "sample_file",
        "IRIS-PLUGIN-001",
        "--sample-file requires a declared script viewer",
        "Select a script with open(view), a viewer declaration and read_selected_resource.",
    )
}

#[derive(Clone)]
pub(crate) struct Cursor {
    bytes: Rc<[u8]>,
    prefix_len: usize,
    offset: usize,
    reads: usize,
    charged: usize,
}

impl Cursor {
    pub(crate) fn select(
        manifest: &Value,
        sample: Option<&SampleFile>,
    ) -> Result<Self, Diagnostic> {
        let spec: ViewerSpec =
            serde_json::from_value(manifest["viewer"].clone()).map_err(|_| wrong_target())?;
        let (bytes, extension) = match sample {
            Some(file) => (
                file.snapshot()?,
                file.path.extension().and_then(|e| e.to_str()),
            ),
            None => (Rc::from(CAPTIONS), Some("srt")),
        };
        if bytes.is_empty() || !spec.matches(extension, &bytes) {
            return Err(Diagnostic::new(
                "sample",
                "sample_file",
                "IRIS-PLUGIN-001",
                "empty sample or viewer selector mismatch",
                "Pass --sample-file with the declared magic bytes or, without magic_hex, a matching extension. The built-in sample is SRT.",
            ));
        }
        Ok(Self {
            bytes,
            prefix_len: spec.prefix_len(),
            offset: 0,
            reads: 0,
            charged: 0,
        })
    }

    pub(crate) fn was_read(&self) -> bool {
        self.offset > 0
    }

    pub(crate) fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError> {
        if max_bytes == 0 {
            return Err(HostError::InvalidArgument(
                "maxBytes must be positive".into(),
            ));
        }
        let budget = VIEWER_MAX_BYTES - self.charged;
        let len = max_bytes.min(budget).min(self.bytes.len() - self.offset);
        self.reads += len.div_ceil(CHUNK_LIMIT);
        if budget == 0 || self.reads > VIEWER_MAX_READS {
            return Err(HostError::LimitExceeded(
                "viewer read budget exhausted".into(),
            ));
        }
        if self.offset == 0 && len < self.prefix_len {
            return Err(HostError::InvalidArgument(
                "first read must include magic_hex".into(),
            ));
        }
        self.charged += len;
        let end = self.offset + len;
        let bytes = &self.bytes[self.offset..end];
        // Like the host, charge the entire request but leave a split scalar
        // for the next call. Invalid bytes and zero-progress reads fail.
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(err)
                if end < self.bytes.len() && err.error_len().is_none() && err.valid_up_to() > 0 =>
            {
                std::str::from_utf8(&bytes[..err.valid_up_to()]).expect("validated UTF-8 prefix")
            }
            Err(_) => {
                return Err(HostError::InvalidArgument(
                    "invalid UTF-8 sample range".into(),
                ));
            }
        };
        self.offset += text.len();
        Ok(text.to_owned())
    }
}

/// Project the same literal page as the desktop's script viewer. A VM output
/// alone does not prove that the public ViewerResult and encoded reply fit.
pub(crate) fn validate_page(
    file: &str,
    fallback: &str,
    output: &ViewerOutput,
) -> Result<(), Diagnostic> {
    let invalid = || {
        Diagnostic::new(
            file,
            "viewer.blocks",
            "IRIS-UI-002",
            "viewer output cannot be delivered as a read-only text page",
            "Read the selected sample, then return a nonblank title and text within host limits. Use a panel for interactive controls.",
        )
    };
    let mut text = String::new();
    for (index, block) in output.blocks.iter().enumerate() {
        if block.kind.trim().is_empty()
            || block.kind.trim() != block.kind
            || block.kind.chars().count() > 80
            || iris_api::validate_single_line(&block.kind, usize::MAX).is_err()
        {
            return Err(invalid());
        }
        if index != 0 {
            text.push_str("\n\n");
        }
        if block.text.len() > MESSAGE_LIMIT.saturating_sub(text.len()) {
            return Err(invalid());
        }
        text.push_str(&block.text);
    }
    let result = ViewerResult::Display {
        title: output.title.as_deref().unwrap_or(fallback).to_owned(),
        text,
        locator: "page-1".into(),
        previous: None,
        next: None,
    };
    if !output.controls.is_empty()
        || output
            .title
            .as_ref()
            .is_some_and(|t| t.chars().count() > 120)
        || result.validate().is_err()
    {
        return Err(invalid());
    }
    let reply = Reply::Ok {
        ok: vec![HostCommand::ViewerResult {
            request_id: Id(1),
            result,
        }],
    };
    if !serde_json::to_vec(&reply).is_ok_and(|bytes| bytes.len() <= MESSAGE_LIMIT) {
        return Err(invalid());
    }
    Ok(())
}
