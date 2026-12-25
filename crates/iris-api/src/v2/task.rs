use super::{Capability, Id, WireU64};
use serde::{Deserialize, Serialize};

/// Longest segment accepted by [`Task::ReadMediaAudio`].
pub const MEDIA_AUDIO_MAX_MS: u32 = 15_000;
/// Largest file [`Task::ReadLocalFile`] returns.
pub const LOCAL_FILE_MAX_BYTES: usize = 256 * 1024;
/// Sample rate of the PCM returned by [`Task::ReadMediaAudio`].
pub const MEDIA_AUDIO_SAMPLE_RATE: u32 = 16_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Task {
    /// Looks up an already confirmed host Origin; never creates authority.
    OriginLookup {
        origin: String,
    },
    StateRead {
        key: String,
    },
    StateWrite {
        key: String,
        value: Option<String>,
    },
    StateList {
        #[serde(default)]
        prefix: Option<String>,
    },
    SecretRead {
        bucket: CredentialBucket,
        key: String,
    },
    SecretWrite {
        bucket: CredentialBucket,
        key: String,
        value: Option<String>,
    },
    HttpStart {
        method: String,
        url: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
        body_handle: Option<Id>,
        #[serde(default)]
        stream_body: bool,
        #[serde(default)]
        follow_redirects: bool,
        timeout_ms: Option<u32>,
        origin_grant: Option<Id>,
    },
    HttpRead {
        handle: Id,
        len: u32,
    },
    /// Append a user-approved snapshot to this window's streaming HTTP request.
    HttpWriteSelection {
        handle: Id,
        selection: Id,
        invocation_id: Id,
        finish: bool,
    },
    HttpWrite {
        handle: Id,
        blob: Id,
        finish: bool,
    },
    WsConnect {
        url: String,
        headers: Vec<(String, String)>,
        origin_grant: Option<Id>,
    },
    WsRead {
        handle: Id,
    },
    WsWrite {
        handle: Id,
        blob: Id,
        text: bool,
    },
    TcpConnect {
        host: String,
        port: u16,
        tls: bool,
        origin_grant: Option<Id>,
    },
    TcpRead {
        handle: Id,
        len: u32,
    },
    TcpWrite {
        handle: Id,
        blob: Id,
    },
    BeginAuth {
        callback_path: String,
        issuer: Option<String>,
    },
    OpenAuth {
        transaction: Id,
        url: String,
        origin_grant: Option<Id>,
    },
    HashCurrentMedia {
        media: Id,
        algorithm: FileHash,
    },
    /// Decodes a segment of the current local file as 16 kHz mono s16le PCM and
    /// completes with a [`super::task_result::ReadResult`]. `track` must be the
    /// selected embedded audio track. Seeking does not interrupt the read; changing
    /// media or track, or entering privacy mode, fails it with `StaleHandle`. Without a
    /// readable track it fails with `BadState`, and starting past the end with `IoError`.
    ReadMediaAudio {
        media: Id,
        track: i64,
        start_ms: WireU64,
        /// 1 to [`MEDIA_AUDIO_MAX_MS`].
        duration_ms: u32,
    },
    /// Reads one file listed in the manifest's `local_files`, spelled exactly as there,
    /// and completes with a [`super::task_result::ReadResult`]. A missing or unreadable
    /// file fails with `IoError`, a link or directory with `Unsupported`, and one over
    /// [`LOCAL_FILE_MAX_BYTES`] with `QuotaExceeded`.
    ReadLocalFile {
        path: String,
    },
    ArtifactRead {
        handle: Id,
        offset: WireU64,
        len: u32,
    },
    ArtifactBegin {
        format: ArtifactFormat,
    },
    ArtifactWrite {
        handle: Id,
        blob: Id,
        finish: bool,
    },
}

impl Task {
    fn capability(&self) -> Option<Capability> {
        Some(match self {
            Self::StateRead { .. } | Self::StateWrite { .. } | Self::StateList { .. } => {
                return None;
            }
            Self::SecretRead { .. } | Self::SecretWrite { .. } => Capability::Secrets,
            Self::HttpWriteSelection { .. } => Capability::UploadSelection,
            Self::OriginLookup { .. }
            | Self::HttpStart { .. }
            | Self::HttpRead { .. }
            | Self::HttpWrite { .. } => Capability::NetHttp,
            Self::WsConnect { .. } | Self::WsRead { .. } | Self::WsWrite { .. } => {
                Capability::NetWs
            }
            Self::TcpConnect { .. } | Self::TcpRead { .. } | Self::TcpWrite { .. } => {
                Capability::NetTcp
            }
            Self::BeginAuth { .. } | Self::OpenAuth { .. } => Capability::UiModal,
            Self::HashCurrentMedia { .. } => Capability::ReadState,
            Self::ReadMediaAudio { .. } => Capability::ReadMediaAudio,
            Self::ReadLocalFile { .. } => Capability::ReadLocalFiles,
            Self::ArtifactRead { .. } | Self::ArtifactBegin { .. } | Self::ArtifactWrite { .. } => {
                Capability::MediaEnhance
            }
        })
    }
    pub fn authorized(&self, grants: &std::collections::BTreeSet<Capability>) -> bool {
        if matches!(self, Self::HttpWriteSelection { .. }) {
            grants.contains(&Capability::UploadSelection) && grants.contains(&Capability::NetHttp)
        } else if matches!(self, Self::SecretRead { .. } | Self::SecretWrite { .. }) {
            grants.contains(&Capability::Secrets) || grants.contains(&Capability::MediaSource)
        } else if matches!(self, Self::OriginLookup { .. }) {
            grants.contains(&Capability::NetHttp)
                || grants.contains(&Capability::NetWs)
                || grants.contains(&Capability::NetTcp)
        } else if matches!(self, Self::BeginAuth { .. } | Self::OpenAuth { .. }) {
            grants.contains(&Capability::NetHttp) || grants.contains(&Capability::UiModal)
        } else {
            self.capability().is_none_or(|cap| grants.contains(&cap))
        }
    }

    pub fn allowed_in_stream(&self) -> bool {
        !matches!(self, Self::OriginLookup { .. })
            && matches!(
                self.capability(),
                Some(Capability::NetHttp | Capability::NetWs | Capability::NetTcp)
            )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialBucket {
    Plugin,
    Origin { origin_grant: Id },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactFormat {
    Wav,
    Flac,
    M4a,
    Ogg,
    SubRip,
    WebVtt,
    Ass,
    Cube,
    Text,
    Csv,
    Edl,
    Xmp,
}
impl ArtifactFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
            Self::SubRip => "srt",
            Self::WebVtt => "vtt",
            Self::Ass => "ass",
            Self::Cube => "cube",
            Self::Text => "txt",
            Self::Csv => "csv",
            Self::Edl => "edl",
            Self::Xmp => "xmp",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileHash {
    FullMd5,
    FullSha256,
    SparseSha256V1,
}

#[cfg(test)]
mod tests {
    use super::Task;
    use crate::v2::Capability;
    use std::collections::BTreeSet;

    #[test]
    fn origin_lookup_accepts_net_http_net_ws_or_net_tcp() {
        let task = Task::OriginLookup {
            origin: "wss://chat.example".into(),
        };
        assert!(task.authorized(&BTreeSet::from([Capability::NetHttp])));
        assert!(task.authorized(&BTreeSet::from([Capability::NetWs])));
        assert!(task.authorized(&BTreeSet::from([Capability::NetTcp])));
        assert!(!task.authorized(&BTreeSet::from([Capability::UiModal])));
        assert!(!task.allowed_in_stream());
    }

    #[test]
    fn media_audio_needs_its_own_grant_and_stays_out_of_streams() {
        let task: Task = serde_json::from_str(
            r#"{"operation":"read_media_audio","media":"1","track":2,"start_ms":"0","duration_ms":500}"#,
        )
        .unwrap();
        assert!(!task.authorized(&BTreeSet::from([Capability::ReadState])));
        assert!(task.authorized(&BTreeSet::from([Capability::ReadMediaAudio])));
        assert!(!task.allowed_in_stream());
    }

    #[test]
    fn local_files_need_their_own_grant_and_stay_out_of_streams() {
        let task: Task =
            serde_json::from_str(r#"{"operation":"read_local_file","path":"~/.demo/auth.json"}"#)
                .unwrap();
        assert!(!task.authorized(&BTreeSet::from([Capability::ReadState])));
        assert!(task.authorized(&BTreeSet::from([Capability::ReadLocalFiles])));
        assert!(!task.allowed_in_stream());
    }

    #[test]
    fn auth_tasks_allow_net_http_or_ui_modal_and_state_list_needs_no_capability() {
        let begin = Task::BeginAuth {
            callback_path: "/cb".into(),
            issuer: None,
        };
        let open = Task::OpenAuth {
            transaction: crate::v2::Id(1),
            url: "https://auth.example/authorize".into(),
            origin_grant: None,
        };
        for task in [&begin, &open] {
            assert!(task.authorized(&BTreeSet::from([Capability::NetHttp])));
            assert!(task.authorized(&BTreeSet::from([Capability::UiModal])));
            assert!(!task.authorized(&BTreeSet::from([Capability::ReadState])));
            assert!(!task.allowed_in_stream());
        }

        let list: Task = serde_json::from_str(r#"{"operation":"state_list"}"#).unwrap();
        assert!(matches!(list, Task::StateList { prefix: None }));
        assert!(list.authorized(&BTreeSet::new()));
        assert!(!list.allowed_in_stream());
    }
}
