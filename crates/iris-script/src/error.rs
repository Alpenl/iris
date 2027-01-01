//! Structured error types for static validation, sandbox enforcement, and host calls.
use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};

/// One-based line and column location in script source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSpan {
    pub line: usize,
    pub column: usize,
}

impl SourceSpan {
    pub const fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

impl fmt::Display for SourceSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// Stable callback handle minted by a live [`crate::ScriptInstance`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CallbackId(pub u64);

impl fmt::Display for CallbackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cb:{}", self.0)
    }
}

/// Structured host bridge error returned to the sandboxed script engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostError {
    PermissionDenied(String),
    Cancelled,
    Timeout,
    LimitExceeded(String),
    InvalidArgument(String),
    Unavailable(String),
    Internal(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionDenied(msg) => write!(f, "permission denied: {msg}"),
            Self::Cancelled => f.write_str("host operation cancelled"),
            Self::Timeout => f.write_str("host operation timed out"),
            Self::LimitExceeded(msg) => write!(f, "host limit exceeded: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid host argument: {msg}"),
            Self::Unavailable(msg) => write!(f, "host capability unavailable: {msg}"),
            Self::Internal(msg) => write!(f, "host internal error: {msg}"),
        }
    }
}

impl std::error::Error for HostError {}

/// Failure returned by static compilation or sandboxed execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    SourceTooLarge {
        size: usize,
        limit: usize,
    },
    Syntax {
        message: String,
        span: SourceSpan,
    },
    ForbiddenSyntax {
        feature: String,
        span: SourceSpan,
    },
    ForbiddenGlobal {
        name: String,
        span: Option<SourceSpan>,
    },
    ForbiddenProperty {
        name: String,
        span: Option<SourceSpan>,
    },
    StepLimitExceeded {
        limit: u64,
    },
    CallDepthExceeded {
        limit: usize,
    },
    HeapLimitExceeded {
        limit: usize,
    },
    StringLimitExceeded {
        limit: usize,
    },
    CollectionLimitExceeded {
        limit: usize,
    },
    CommandLimitExceeded {
        limit: usize,
    },
    CallbackLimitExceeded {
        limit: usize,
    },
    Timeout {
        limit: Duration,
    },
    Cancelled,
    MissingExport {
        name: String,
    },
    InvalidControl {
        reason: String,
    },
    InvalidOutput {
        reason: String,
    },
    UnknownCallback {
        id: CallbackId,
    },
    Closed,
    Runtime {
        message: String,
        span: Option<SourceSpan>,
    },
    Thrown {
        message: String,
    },
    Host(HostError),
}

impl ScriptError {
    /// Only normal JS exceptions (`Thrown` and non-security `Runtime` errors) may be caught
    /// by script `try/catch` blocks. Sandbox limits, cancellation, timeouts, forbidden globals/
    /// properties, and host permission errors always unwind out of the script immediately.
    pub fn is_catchable(&self) -> bool {
        matches!(self, Self::Thrown { .. } | Self::Runtime { .. })
    }

    /// Source location if this error originated at a known token or AST node.
    pub fn span(&self) -> Option<SourceSpan> {
        match self {
            Self::Syntax { span, .. } | Self::ForbiddenSyntax { span, .. } => Some(*span),
            Self::ForbiddenGlobal { span, .. }
            | Self::ForbiddenProperty { span, .. }
            | Self::Runtime { span, .. } => *span,
            _ => None,
        }
    }

    pub(crate) fn from_host(err: HostError, timeout: Duration) -> Self {
        match err {
            HostError::Cancelled => Self::Cancelled,
            HostError::Timeout => Self::Timeout { limit: timeout },
            other => Self::Host(other),
        }
    }

    #[cold]
    pub(crate) fn syntax(message: impl Into<String>, span: SourceSpan) -> Self {
        Self::Syntax {
            message: message.into(),
            span,
        }
    }

    #[cold]
    pub(crate) fn runtime(message: impl Into<String>, span: Option<SourceSpan>) -> Self {
        Self::Runtime {
            message: message.into(),
            span,
        }
    }

    #[cold]
    pub(crate) fn forbidden_global(name: impl Into<String>, span: Option<SourceSpan>) -> Self {
        Self::ForbiddenGlobal {
            name: name.into(),
            span,
        }
    }

    #[cold]
    pub(crate) fn forbidden_prop(name: impl Into<String>, span: Option<SourceSpan>) -> Self {
        Self::ForbiddenProperty {
            name: name.into(),
            span,
        }
    }

    #[cold]
    pub(crate) fn invalid_control(reason: impl Into<String>) -> Self {
        Self::InvalidControl {
            reason: reason.into(),
        }
    }

    #[cold]
    pub(crate) fn invalid_output(reason: impl Into<String>) -> Self {
        Self::InvalidOutput {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceTooLarge { size, limit } => {
                write!(f, "script source size {size} exceeds limit {limit}")
            }
            Self::Syntax { message, span } => write!(f, "syntax error at {span}: {message}"),
            Self::ForbiddenSyntax { feature, span } => {
                write!(f, "forbidden syntax `{feature}` at {span}")
            }
            Self::ForbiddenGlobal { name, span } => match span {
                Some(s) => write!(f, "forbidden ambient global `{name}` at {s}"),
                None => write!(f, "forbidden ambient global `{name}`"),
            },
            Self::ForbiddenProperty { name, span } => match span {
                Some(s) => write!(f, "forbidden property `{name}` at {s}"),
                None => write!(f, "forbidden property `{name}`"),
            },
            Self::StepLimitExceeded { limit } => {
                write!(f, "script exceeded step budget ({limit} steps)")
            }
            Self::CallDepthExceeded { limit } => {
                write!(f, "script exceeded call depth limit ({limit})")
            }
            Self::HeapLimitExceeded { limit } => {
                write!(f, "script exceeded heap budget ({limit} bytes)")
            }
            Self::StringLimitExceeded { limit } => {
                write!(f, "script exceeded string length limit ({limit} bytes)")
            }
            Self::CollectionLimitExceeded { limit } => {
                write!(f, "script exceeded collection length limit ({limit})")
            }
            Self::CommandLimitExceeded { limit } => {
                write!(f, "script exceeded host command limit ({limit})")
            }
            Self::CallbackLimitExceeded { limit } => {
                write!(f, "script exceeded callback registration limit ({limit})")
            }
            Self::Timeout { limit } => {
                write!(
                    f,
                    "script execution timed out after {}ms",
                    limit.as_millis()
                )
            }
            Self::Cancelled => f.write_str("script execution cancelled"),
            Self::MissingExport { name } => write!(f, "missing required script export `{name}`"),
            Self::InvalidControl { reason } => write!(f, "invalid semantic control: {reason}"),
            Self::InvalidOutput { reason } => write!(f, "invalid script output: {reason}"),
            Self::UnknownCallback { id } => write!(f, "unknown or stale callback {id}"),
            Self::Closed => f.write_str("script instance is closed"),
            Self::Runtime { message, span } => match span {
                Some(s) => write!(f, "runtime error at {s}: {message}"),
                None => write!(f, "runtime error: {message}"),
            },
            Self::Thrown { message } => write!(f, "uncaught script exception: {message}"),
            Self::Host(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ScriptError {}
