//! A selection is a bounded private byte snapshot. Its ID is minted on submit,
//! after the user has seen the normalized destination. No guest can read it.
use crate::{
    files::identity::PinnedFile,
    ledger::{Ledger, Resource},
    network::Snapshot,
};
use iris_api::v2::{ErrorCode, Id};
use iris_base::net::http_client::HttpCancel;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use url::Url;

const MAX_BYTES: u64 = 8 << 20;
const LIFETIME: Duration = Duration::from_secs(60);

pub struct SelectionPicker {
    pub(crate) plugin: String,
    pub(crate) media: Id,
    pub(crate) ledger: Ledger,
    pub(crate) installation: String,
    pub(crate) owner: String,
    pub(crate) target: iris_api::content::ContentTarget,
    pub(crate) url: Url,
}

pub struct SelectedFile {
    pub(crate) picker: SelectionPicker,
    pub(crate) name: String,
    pub(crate) data: Arc<Snapshot>,
}
impl SelectedFile {
    pub fn plugin(&self) -> &str {
        &self.picker.plugin
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn bytes(&self) -> usize {
        self.data.data.len()
    }
    pub fn destination(&self) -> String {
        self.data.url.origin().ascii_serialization()
    }
    pub fn target(&self) -> &iris_api::content::ContentTarget {
        &self.picker.target
    }
    pub fn owner(&self) -> &str {
        &self.picker.owner
    }
    pub fn cancel(&self) {
        self.data.cancel.cancel();
    }
}

impl SelectionPicker {
    /// Run on a background executor after a native file picker has returned.
    pub fn snapshot(self, path: &Path) -> Result<SelectedFile, ErrorCode> {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(ErrorCode::InvalidArgument)?;
        crate::validation::single_line(name, 255)?;
        let info = path.symlink_metadata().map_err(|_| ErrorCode::IoError)?;
        if !info.is_file() {
            return Err(ErrorCode::Denied);
        }
        let file = PinnedFile::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if file.initial.id != crate::files::identity::FileId(info.dev(), info.ino()) {
                return Err(ErrorCode::StaleHandle);
            }
        }
        let data = self.read_snapshot(&file)?;
        Ok(SelectedFile {
            picker: self,
            name: name.into(),
            data,
        })
    }

    fn read_snapshot(&self, file: &PinnedFile) -> Result<Arc<Snapshot>, ErrorCode> {
        let len = file.initial.size;
        if len == 0 || len > MAX_BYTES {
            return Err(ErrorCode::QuotaExceeded);
        }
        let lease = self.ledger.reserve(
            &self.installation,
            &[(Resource::HostBytes, len), (Resource::Handle, 1)],
        )?;
        let cancel = HttpCancel::default();
        let mut data = vec![0; len as usize];
        let mut offset = 0;
        // Each read checks the pinned file's identity and change stamp both
        // before and after copying, including edits that preserve its length.
        while offset < len {
            let read = file.read_at(offset, &mut data[offset as usize..], &cancel)?;
            if read == 0 {
                return Err(ErrorCode::IoError);
            }
            offset += read as u64;
        }
        if file.read_at(len, &mut [0], &cancel)? != 0 {
            return Err(ErrorCode::IoError);
        }
        Ok(Arc::new(Snapshot {
            data,
            url: self.url.clone(),
            cancel,
            _lease: lease,
        }))
    }
}

struct Ticket {
    window: Id,
    invocation: Id,
    expires: Instant,
    data: Weak<Snapshot>,
}

/// One store per running binding. The owner holds the only strong reference
/// until the service consumes the ticket, then cancellation reaches the socket.
#[derive(Clone, Default)]
pub(crate) struct Uploads(Arc<Mutex<BTreeMap<Id, Ticket>>>);

impl Uploads {
    pub(crate) fn publish(&self, id: Id, window: Id, invocation: Id, data: &Arc<Snapshot>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(
            id,
            Ticket {
                window,
                invocation,
                expires: Instant::now() + LIFETIME,
                data: Arc::downgrade(data),
            },
        );
    }
    pub(crate) fn revoke(&self, id: Id) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
    pub(crate) fn consume(
        &self,
        id: Id,
        window: Id,
        invocation: Id,
    ) -> Result<Arc<Snapshot>, ErrorCode> {
        let mut tickets = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let ticket = tickets.get(&id).ok_or(ErrorCode::StaleHandle)?;
        if ticket.window != window || ticket.invocation != invocation {
            return Err(ErrorCode::Denied);
        }
        let ticket = tickets.remove(&id).ok_or(ErrorCode::StaleHandle)?;
        let data = ticket.data.upgrade().ok_or(ErrorCode::StaleHandle)?;
        if Instant::now() >= ticket.expires || data.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::{
        content::ContentTarget,
        v2::{Capability, task::Task},
    };
    use std::collections::BTreeSet;

    fn picker() -> SelectionPicker {
        SelectionPicker {
            plugin: "demo".into(),
            media: Id(2),
            ledger: Ledger::default(),
            installation: "test.upload".into(),
            owner: "owner".into(),
            target: ContentTarget::Editor {
                id: "draft".into(),
                draft_key: "target".into(),
                modal_id: None,
            },
            url: Url::parse("https://upload.example.org/path").unwrap(),
        }
    }

    fn upload_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "iris-upload-{}-{}",
            std::process::id(),
            crate::instance::next_id().unwrap()
        ));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn upload_uses_the_approved_bytes_and_one_window_invocation_once() {
        let dir = upload_dir();
        let path = dir.join("data");
        std::fs::write(&path, b"approved").unwrap();
        let file = picker().snapshot(&path).unwrap();
        let ledger = file.picker.ledger.clone();
        assert_eq!(ledger.used(None, Resource::HostBytes), 8);
        std::fs::write(&path, b"replaced").unwrap();
        let uploads = Uploads::default();
        uploads.publish(Id(45), Id(1), Id(5), &file.data);
        assert!(matches!(
            uploads.consume(Id(45), Id(2), Id(5)),
            Err(ErrorCode::Denied)
        ));
        assert!(matches!(
            uploads.consume(Id(45), Id(1), Id(6)),
            Err(ErrorCode::Denied)
        ));
        assert_eq!(
            uploads.consume(Id(45), Id(1), Id(5)).unwrap().data,
            b"approved"
        );
        assert!(uploads.consume(Id(45), Id(1), Id(5)).is_err());
        uploads.publish(Id(46), Id(1), Id(6), &file.data);
        file.cancel();
        assert!(uploads.consume(Id(46), Id(1), Id(6)).is_err());
        drop(file);
        assert_eq!(ledger.used(None, Resource::HostBytes), 0);
        assert_eq!(ledger.used(None, Resource::Handle), 0);
        assert!(picker().snapshot(&dir).is_err());
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(matches!(
            picker().snapshot(&path),
            Err(ErrorCode::QuotaExceeded)
        ));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn changes_to_a_pinned_attachment_cannot_publish_mixed_bytes() {
        let dir = upload_dir();
        let path = dir.join("data");
        std::fs::write(&path, b"original").unwrap();
        let pinned = PinnedFile::open(&path).unwrap();
        #[cfg(unix)]
        {
            std::fs::write(&path, b"modified").unwrap();
            // Force distinct timestamps even on coarse filesystems.
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
                .unwrap();
            let candidate = picker();
            assert!(matches!(
                candidate.read_snapshot(&pinned),
                Err(ErrorCode::StaleHandle)
            ));
            assert_eq!(candidate.ledger.used(None, Resource::HostBytes), 0);
            assert_eq!(candidate.ledger.used(None, Resource::Handle), 0);
        }
        #[cfg(windows)]
        {
            assert!(std::fs::write(&path, b"modified").is_err());
            assert_eq!(picker().read_snapshot(&pinned).unwrap().data, b"original");
        }
        drop(pinned);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn attachment_rejects_links_including_parent_directories() {
        let dir = upload_dir();
        let path = dir.join("data");
        std::fs::write(&path, b"selected").unwrap();
        let parent_link = dir.join("alias");
        let leaf_link = dir.join("linked");
        std::os::unix::fs::symlink(&dir, &parent_link).unwrap();
        std::os::unix::fs::symlink(&path, &leaf_link).unwrap();
        for link in [parent_link.join("data"), leaf_link] {
            assert!(matches!(picker().snapshot(&link), Err(ErrorCode::Denied)));
        }
        assert_eq!(picker().snapshot(&path).unwrap().data.data, b"selected");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expired_and_revoked_tickets_cannot_retain_or_replay_the_snapshot() {
        let dir = upload_dir();
        let path = dir.join("data");
        std::fs::write(&path, b"selected").unwrap();
        let file = picker().snapshot(&path).unwrap();
        let uploads = Uploads::default();
        let ledger = file.picker.ledger.clone();
        for id in [Id(4), Id(5), Id(6)] {
            uploads.publish(id, Id(1), Id(2), &file.data);
        }
        uploads.0.lock().unwrap().get_mut(&Id(4)).unwrap().expires = Instant::now();
        assert!(matches!(
            uploads.consume(Id(4), Id(1), Id(2)),
            Err(ErrorCode::Cancelled)
        ));
        uploads.revoke(Id(5));
        drop(file);
        assert_eq!(ledger.used(None, Resource::HostBytes), 0);
        assert_eq!(ledger.used(None, Resource::Handle), 0);
        for id in [Id(4), Id(5), Id(6)] {
            assert!(matches!(
                uploads.consume(id, Id(1), Id(2)),
                Err(ErrorCode::StaleHandle)
            ));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn uploading_is_not_granted_by_network_access_or_stream_roles() {
        let task = Task::HttpWriteSelection {
            handle: Id(1),
            selection: Id(2),
            invocation_id: Id(3),
            finish: true,
        };
        assert!(!task.allowed_in_stream());
        assert!(!task.authorized(&BTreeSet::from([Capability::NetHttp])));
        assert!(!task.authorized(&BTreeSet::from([Capability::UploadSelection])));
        assert!(task.authorized(&BTreeSet::from([
            Capability::NetHttp,
            Capability::UploadSelection
        ])));
    }
}
