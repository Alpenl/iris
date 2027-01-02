//! Explicit author samples are immutable for one dev/test session. The bridge
//! exposes only an independent, bounded UTF-8 cursor during each open(view).
use crate::{Diagnostic, input, screen};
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
        let bytes = input::read_sample(&self.path, VIEWER_MAX_BYTES).map_err(|err| {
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
        if self.offset >= self.bytes.len() {
            return Ok(String::new());
        }
        let budget = VIEWER_MAX_BYTES - self.charged;
        if budget == 0 {
            return Err(HostError::LimitExceeded(
                "viewer read budget exhausted".into(),
            ));
        }
        let len = max_bytes.min(budget).min(self.bytes.len() - self.offset);
        self.reads += len.div_ceil(CHUNK_LIMIT);
        if self.reads > VIEWER_MAX_READS {
            return Err(HostError::LimitExceeded(
                "viewer read budget exhausted".into(),
            ));
        }
        if self.offset == 0 && len < self.prefix_len {
            return Err(HostError::PermissionDenied(
                "selected resource header does not match viewer declaration".into(),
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
        if !screen::is_valid_token_str(&block.kind) {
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
        || !output
            .title
            .as_deref()
            .is_none_or(|t| screen::is_valid_single_line(t, 120))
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

#[cfg(test)]
mod tests {
    use super::*;
    use iris_script::ViewerBlock;
    use serde_json::json;

    #[test]
    fn validate_page_rejects_line_separators_and_blank_titles_and_short_magic_denies() {
        let ok = ViewerOutput {
            title: Some("Captions".into()),
            blocks: vec![ViewerBlock {
                kind: "text".into(),
                text: "line 1\nline 2".into(),
            }],
            controls: Vec::new(),
        };
        assert!(validate_page("plugin.js", "Fallback", &ok).is_ok());

        for bad in [
            ViewerOutput {
                title: Some("   ".into()),
                ..ok.clone()
            },
            ViewerOutput {
                title: Some("Title\u{2028}Break".into()),
                ..ok.clone()
            },
            ViewerOutput {
                title: Some("Title\u{2029}Para".into()),
                ..ok.clone()
            },
            ViewerOutput {
                blocks: vec![ViewerBlock {
                    kind: "text\u{2028}".into(),
                    text: "ok".into(),
                }],
                ..ok.clone()
            },
            ViewerOutput {
                blocks: vec![ViewerBlock {
                    kind: " text ".into(),
                    text: "ok".into(),
                }],
                ..ok
            },
        ] {
            assert!(
                validate_page("plugin.js", "Fallback", &bad).is_err(),
                "expected validate_page rejection for {bad:?}"
            );
        }

        let manifest = json!({
            "viewer": { "experiment": 1, "extensions": ["srt"], "magic_hex": "310a3030" }
        });
        let mut cursor = Cursor::select(&manifest, None).unwrap();
        assert!(matches!(
            cursor.read_text(3),
            Err(HostError::PermissionDenied(_))
        ));
        assert!(cursor.read_text(4).is_ok());
    }

    #[test]
    fn cursor_eof_at_exact_4_mib_and_default_read_loop_over_2_5_mib_succeed() {
        let mut cursor = Cursor {
            bytes: Rc::from(vec![b'a'; VIEWER_MAX_BYTES]),
            prefix_len: 0,
            offset: 0,
            reads: 0,
            charged: 0,
        };
        for _ in 0..4 {
            assert_eq!(cursor.read_text(CHUNK_LIMIT).unwrap().len(), CHUNK_LIMIT);
        }
        assert_eq!(
            cursor.read_text(16_384),
            Ok(String::new()),
            "EOF probe at exact VIEWER_MAX_BYTES must return empty string, not LimitExceeded"
        );

        // Control: reading past VIEWER_MAX_BYTES when bytes remain still hits LimitExceeded.
        let mut larger = Cursor {
            bytes: Rc::from(vec![b'a'; VIEWER_MAX_BYTES + 16]),
            prefix_len: 0,
            offset: 0,
            reads: 0,
            charged: 0,
        };
        for _ in 0..4 {
            assert_eq!(larger.read_text(CHUNK_LIMIT).unwrap().len(), CHUNK_LIMIT);
        }
        assert!(matches!(
            larger.read_text(16),
            Err(HostError::LimitExceeded(_))
        ));

        // End-to-end default-Limits script loop over 2.5 MiB and exact 4.0 MiB samples.
        let dir = std::env::temp_dir().join(format!("iris-cli-viewer-eof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        let dir = dir.canonicalize().unwrap();
        let manifest = json!({
            "id": "demo.bigviewer", "name": "BigViewer", "version": "0.0.1",
            "protocol": 2, "abi": 2, "api_version": "0.0.10", "entry": "plugin.js",
            "permissions": ["read_selected_resource"],
            "viewer": { "experiment": 1, "extensions": ["srt"] }
        });
        let loop_js = r#"export function open(view) {
            let total = 0;
            while (true) {
                const chunk = view.resource.readText();
                if (!chunk) break;
                total += chunk.length;
            }
            return { title: "Read", blocks: [{ kind: "text", text: "bytes=" + total }], controls: [] };
        }"#;
        for size in [2_621_440usize, VIEWER_MAX_BYTES] {
            let path = dir.join(format!("sample-{size}.srt"));
            std::fs::write(&path, vec![b'x'; size]).unwrap();
            let sample = SampleFile::new(path);
            let report = crate::sandbox::run_script_tests(
                "plugin.js",
                &manifest,
                loop_js,
                None,
                Some(&sample),
            )
            .unwrap_or_else(|e| panic!("loop read over {size} bytes must succeed: {e:?}"));
            assert_eq!(
                report["checks"]["semantic_controls_and_execution"]["viewer_blocks"][0]["text"],
                format!("bytes={size}")
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
