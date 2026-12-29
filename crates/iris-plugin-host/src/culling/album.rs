//! A view of an already authorized directory. Never discover local files here,
//! update the player queue or store a second copy of a user's annotations.
use iris_core::library::MediaKey;
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct Photo {
    media: MediaKey,
    path: PathBuf,
}

impl Photo {
    pub fn media(&self) -> MediaKey {
        self.media
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Clone)]
pub struct Candidate {
    photo: Photo,
    mount: Arc<()>,
}

impl Candidate {
    pub fn photo(&self) -> &Photo {
        &self.photo
    }

    pub fn media(&self) -> MediaKey {
        self.photo.media()
    }
    pub fn path(&self) -> &Path {
        self.photo.path()
    }
}

pub struct Album {
    photos: Arc<[Photo]>,
    pinned: usize,
    offset: usize,
    mount: Arc<()>,
    zoom: usize,
}

const ZOOM: [f32; 7] = [1., 1.25, 1.5, 2., 3., 4., 8.];

impl Album {
    /// Supply only the photo rows from a single granted directory listing.
    /// The mounted directory and revisions are checked again at each read.
    pub fn new(
        directory: &Path,
        left: MediaKey,
        rows: impl IntoIterator<Item = (MediaKey, PathBuf)>,
    ) -> Option<Self> {
        if !directory.is_absolute()
            || directory
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
            || left.profile.0 == 0
        {
            return None;
        }
        let mut identities = HashSet::new();
        let mut photos = Vec::new();
        for (media, path) in rows {
            if path.parent() != Some(directory)
                || path.file_name().is_none()
                || media.profile != left.profile
                || media.content.0 == 0
                || !identities.insert(media.content)
            {
                return None;
            }
            photos.push(Photo { media, path });
        }
        let pinned = photos.iter().position(|photo| photo.media == left)?;
        let mut paths = HashSet::new();
        if photos.iter().any(|photo| !paths.insert(photo.path())) {
            return None;
        }
        (photos.len() > 1).then(|| Self {
            photos: photos.into(),
            pinned,
            offset: 1,
            mount: Arc::new(()),
            zoom: 0,
        })
    }

    pub fn left(&self) -> &Photo {
        &self.photos[self.pinned]
    }

    pub fn right(&self) -> Candidate {
        let index = (self.pinned + self.offset) % self.photos.len();
        Candidate {
            photo: self.photos[index].clone(),
            mount: self.mount.clone(),
        }
    }

    pub fn current(&self, candidate: &Candidate) -> bool {
        Arc::ptr_eq(&self.mount, &candidate.mount)
    }

    /// Take an immutable snapshot for work off the UI thread.
    pub fn photos(&self) -> Arc<[Photo]> {
        self.photos.clone()
    }
    pub fn keys(&self) -> impl Iterator<Item = MediaKey> + '_ {
        self.photos.iter().map(Photo::media)
    }

    /// One transform for the two fit-to-pane canvases.
    pub fn zoom(&self) -> f32 {
        ZOOM[self.zoom]
    }
    pub fn magnify(&mut self, increase: bool) {
        self.zoom = if increase {
            (self.zoom + 1).min(ZOOM.len() - 1)
        } else {
            self.zoom.saturating_sub(1)
        };
    }

    /// Only explicit navigation wraps. Even a round trip retires the earlier
    /// render and rating handles.
    pub fn step(&mut self, forward: bool) -> bool {
        let last = self.photos.len() - 1;
        if last == 1 {
            return false;
        }
        self.offset = if forward {
            self.offset % last + 1
        } else if self.offset == 1 {
            last
        } else {
            self.offset - 1
        };
        self.mount = Arc::new(());
        true
    }

    /// A failed write has no acknowledgement. At the end, leave the saved
    /// photo visible and wait for an explicit navigation request.
    pub fn saved(&mut self, candidate: &Candidate, saved: MediaKey) -> Option<bool> {
        if !self.current(candidate) || candidate.media() != saved {
            return None;
        }
        if self.offset + 1 == self.photos.len() {
            self.mount = Arc::new(());
            return Some(false);
        }
        Some(self.step(true))
    }
}

#[cfg(test)]
mod tests;
