//! A listing is not a read grant. Only the explicit gallery action
//! captures these strong revisions. Titles and source IDs stay in memory.
use super::{Error, Session, Target, session::Selection};
use iris_app::resources::{ReadError, ReadHandle, ReadPurpose, strong_http_revision};
use std::{rc::Rc, time::Instant};

pub(in crate::ui) const MAX_REMOTE_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;

pub(in crate::ui) struct Album {
    session: Session,
    profile: (u64, u64),
    photos: Vec<Rc<Selection>>,
    pub(in crate::ui) deadline: Option<gpui::Task<()>>,
}

pub(super) fn is_album_photo(url: &url::Url, size: u64) -> bool {
    (1..=MAX_REMOTE_THUMBNAIL_BYTES).contains(&size)
        && url.path().rsplit_once('.').is_some_and(|(_, ext)| {
            ["jpg", "jpeg", "png", "webp"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}

impl Album {
    fn candidates(session: &Session) -> impl Iterator<Item = usize> + '_ {
        session.rows().iter().enumerate().filter_map(|(i, entry)| {
            let Target::File {
                url,
                size: Some(size),
                etag: Some(tag),
            } = &entry.target
            else {
                return None;
            };
            (strong_http_revision(tag) && is_album_photo(url, *size)).then_some(i)
        })
    }

    pub(super) fn offered(session: &Session) -> bool {
        session.index.has_album_photo
    }

    pub(super) fn new(mut session: Session, profile: (u64, u64)) -> Result<Self, Error> {
        let indices: Vec<_> = Self::candidates(&session).collect();
        if indices.is_empty() {
            return Err(Error::Response);
        }
        let mut photos = Vec::with_capacity(indices.len());
        for index in indices {
            let photo = session.open(index)?;
            if photo.source.identity().profile != profile.0
                || photo.source.identity().source != session.id()
            {
                return Err(Error::Denied);
            }
            photos.push(Rc::new(photo));
        }
        Ok(Self {
            session,
            profile,
            photos,
            deadline: None,
        })
    }

    pub(in crate::ui) fn len(&self) -> usize {
        self.photos.len()
    }
    pub(in crate::ui) fn id(&self) -> u64 {
        self.session.id()
    }
    pub(in crate::ui) fn expires(&self) -> Instant {
        self.session.expires
    }
    pub(in crate::ui) fn current(&self, profile: Option<(u64, u64)>) -> bool {
        profile == Some(self.profile) && Instant::now() < self.expires()
    }
    pub(in crate::ui) fn title(&self, slot: usize) -> Option<&str> {
        self.photos.get(slot).map(|p| p.title.as_str())
    }
    pub(in crate::ui) fn grant(&self, slot: usize) -> Result<ReadHandle, ReadError> {
        let file = self.photos.get(slot).ok_or(ReadError::Denied)?;
        file.source
            .grant(ReadPurpose::Open, 0..file.size, file.expires)
    }
    pub(super) fn photo(&self, slot: usize) -> Option<Rc<Selection>> {
        self.photos.get(slot).cloned()
    }
}

#[cfg(test)]
pub(in crate::ui) mod tests {
    use super::*;
    use crate::{
        startup::Scope,
        ui::sources::{
            Mode, SourceRoot,
            media::prepare_photo,
            session::tests::{exchange_series, listener, seed_propfind},
        },
    };
    use std::{fs, io::ErrorKind, net::TcpListener};

    pub(in crate::ui) fn loopback_album(files: &[(&str, usize, &str)]) -> (TcpListener, Album) {
        let (server, review) = listener();
        let mut session = review.approve(7).unwrap();
        let items: Vec<_> = files.iter().map(|&(n, sz, t)| (n, sz as u64, t)).collect();
        seed_propfind(&server, &mut session, &items);
        assert!(Album::offered(&session));
        let album = Album::new(session, (7, 1)).unwrap();
        (server, album)
    }

    #[test]
    fn disconnecting_an_album_cancels_in_flight_full_photo_get_and_blocks_old_session_reads() {
        let scope = Scope::acquire(Mode::Normal).unwrap();
        let root = SourceRoot::capture(&scope)
            .for_window(Mode::Normal)
            .unwrap();
        let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
        let before = count();

        let (server, album) = loopback_album(&[
            ("photo-00.png", 1024, "\"v1\""),
            ("photo-01.jpg", 512, "\"v1\""),
            (
                "huge.png",
                MAX_REMOTE_THUMBNAIL_BYTES as usize + 1,
                "\"v1\"",
            ),
            ("weak.png", 256, "W/\"v1\""),
            ("clip.mp4", 1024, "\"v1\""),
        ]);
        assert_eq!(album.len(), 2);
        assert_eq!(album.title(0), Some("photo-00.png"));
        assert_eq!(album.title(1), Some("photo-01.jpg"));

        let in_flight = album.grant(0).unwrap();
        let retained = album.grant(1).unwrap();
        let mut live = Some(album);

        // Server accepts the GET and stalls; dropping Album (disconnect) must
        // cancel the in-flight HTTP GET immediately without waiting for timeout.
        let result = exchange_series(
            &server,
            &[("photo-00.png", "0-1023", b"")],
            || drop(live.take()),
            || prepare_photo(root, in_flight),
        );
        assert!(result.is_err());
        assert_eq!(count(), before);

        // Any previously minted handle from the disconnected album session is
        // revoked and must never issue another HTTP request.
        assert_eq!(retained.check(), Err(ReadError::Revoked));
        assert_eq!(retained.read_at(0, 16), Err(ReadError::Revoked));
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        scope.finish().unwrap();
    }
}
