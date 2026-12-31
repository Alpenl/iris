//! Pictures of the note in the preview, loaded one at a time.
use super::super::{
    preview::{Page, Picture},
    store,
};
use super::{NotesView, ask};
use gpui::{App, Context, RenderImage, Task};
use image::RgbaImage;
use std::{collections::HashMap, sync::Arc};

/// Enough for the preview column. An open note keeps all of its pictures.
const WIDTH: u32 = 960;

#[derive(Default)]
pub(super) struct Pictures {
    tab: Option<u64>,
    pub ready: HashMap<String, Picture>,
    loading: Option<Task<()>>,
}

impl Pictures {
    pub fn clear(&mut self, cx: &mut App) {
        for picture in std::mem::take(&mut self.ready).into_values() {
            release(picture, cx);
        }
    }

    pub fn forget(&mut self, digest: &str, cx: &mut App) {
        if let Some(picture) = self.ready.remove(digest) {
            release(picture, cx);
        }
    }
}

fn release(picture: Picture, cx: &mut App) {
    if let Picture::Ready(image) = picture {
        cx.drop_image(image, None);
    }
}

fn shrink(image: RgbaImage) -> RgbaImage {
    let (w, h) = image.dimensions();
    if w <= WIDTH {
        return image;
    }
    let height = (u64::from(h) * u64::from(WIDTH) / u64::from(w)).max(1) as u32;
    image::imageops::thumbnail(&image, WIDTH, height)
}

impl NotesView {
    /// Read the open note again for its pictures and the preview.
    pub(super) fn sync_page(&mut self, cx: &mut Context<Self>) {
        self.page = match self.active() {
            Some(tab) => tab.page(cx),
            None => Page::default(),
        };
        self.sync_pictures(cx);
    }

    pub(super) fn sync_pictures(&mut self, cx: &mut Context<Self>) {
        let tab = self.active;
        if self.pictures.tab != tab {
            self.pictures.clear(cx);
            self.pictures.tab = tab;
        }
        let wanted = self.page.pictures();
        let gone = self
            .pictures
            .ready
            .keys()
            .filter(|digest| !wanted.contains(digest))
            .cloned()
            .collect::<Vec<_>>();
        for digest in gone {
            self.pictures.forget(&digest, cx);
        }
        for digest in wanted {
            self.pictures
                .ready
                .entry(digest)
                .or_insert(Picture::Loading);
        }
        self.show_pictures(cx);
        self.load_picture(cx);
    }

    /// Only the open note holds on to its pictures.
    fn show_pictures(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let mut ready = HashMap::new();
            if Some(tab.id) == self.active {
                for (digest, picture) in &self.pictures.ready {
                    if let Picture::Ready(image) = picture {
                        ready.insert(format!("attachment:{digest}"), image.clone());
                    }
                }
            }
            tab.editor
                .update(cx, |editor, cx| editor.set_pictures(ready, cx));
        }
    }

    fn load_picture(&mut self, cx: &mut Context<Self>) {
        if self.pictures.loading.is_some() {
            return;
        }
        let Some(tab) = self.active() else { return };
        let (id, work, profile) = (tab.id, tab.work.clone(), self.profile.clone());
        let Some(digest) = self
            .page
            .pictures()
            .into_iter()
            .find(|digest| matches!(self.pictures.ready.get(digest), Some(Picture::Loading)))
        else {
            return;
        };
        self.pictures.loading = Some(cx.spawn(async move |this, cx| {
            let wanted = digest.clone();
            let found = ask(&profile, cx, move |db| store::picture(db, &work, &wanted)).await;
            let picture = match found {
                Ok(Some(image)) => {
                    let image = cx
                        .background_executor()
                        .spawn(async move { shrink(image) })
                        .await;
                    Picture::Ready(Arc::new(RenderImage::new([image::Frame::new(image)])))
                }
                Ok(None) | Err(_) => Picture::Missing,
            };
            let _ = this.update(cx, |view, cx| {
                view.pictures.loading = None;
                if view.pictures.tab == Some(id)
                    && let Some(slot) = view.pictures.ready.get_mut(&digest)
                {
                    *slot = picture;
                }
                view.show_pictures(cx);
                view.load_picture(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn set_split(&mut self, on: bool, cx: &mut Context<Self>) {
        self.split = on;
        cx.notify();
    }
}
