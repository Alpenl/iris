//! Pictures of the note in the preview, loaded one at a time.
use super::super::{
    preview::{Page, Picture},
    store,
};
use super::{NotesView, ask};
use gpui::{App, Context, RenderImage, Task};
use image::RgbaImage;
use iris_base::rt::CancelToken;
use iris_data::db::DbError;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

const WIDTH: u32 = 1440;

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Default)]
pub(super) struct Pictures {
    pub page: Page,
    page_rev: Option<(u64, u64)>,
    tab: Option<u64>,
    pub ready: HashMap<String, Picture>,
    loading: Option<(String, CancelOnDrop, Task<()>)>,
    dirty: bool,
    shown_tab: Option<u64>,
}

impl Pictures {
    pub fn clear(&mut self, cx: &mut App) {
        self.loading = None;
        for picture in std::mem::take(&mut self.ready).into_values() {
            release(picture, cx);
        }
        self.dirty = true;
    }

    pub fn forget(&mut self, digest: &str, cx: &mut App) {
        if self.loading.as_ref().is_some_and(|(d, _, _)| d == digest) {
            self.loading = None;
        }
        if let Some(picture) = self.ready.remove(digest) {
            self.dirty |= matches!(picture, Picture::Ready(_));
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
    pub(super) fn sync_page(&mut self, cx: &mut Context<Self>) {
        let next = self.active().filter(|_| self.split).map(|tab| {
            let e = tab.editor.read(cx);
            ((tab.id, e.revision()), e)
        });
        match next {
            Some((key, editor)) if self.pictures.page_rev != Some(key) => {
                self.pictures.page = Page::parse(&editor.committed_text());
                self.pictures.page_rev = Some(key);
            }
            Some(_) => {}
            None => (self.pictures.page, self.pictures.page_rev) = (Page::default(), None),
        }
        self.sync_pictures(cx);
    }

    pub(super) fn sync_pictures(&mut self, cx: &mut Context<Self>) {
        if self.pictures.tab != self.active {
            self.pictures.clear(cx);
            self.pictures.tab = self.active;
        }
        let wanted = if self.split {
            self.pictures.page.pictures()
        } else {
            self.active()
                .map_or_else(Vec::new, |t| t.reading.frames.clone())
        };
        if wanted.is_empty() {
            if !self.pictures.ready.is_empty() {
                self.pictures.clear(cx);
            }
            return self.show_pictures(cx);
        }
        if !self.pictures.ready.is_empty() {
            let keep: HashSet<&str> = wanted.iter().map(String::as_str).collect();
            let gone: Vec<_> = self
                .pictures
                .ready
                .keys()
                .filter(|d| !keep.contains(d.as_str()))
                .cloned()
                .collect();
            gone.iter().for_each(|d| self.pictures.forget(d, cx));
        }
        for d in wanted.iter() {
            if !self.pictures.ready.contains_key(d) {
                self.pictures.ready.insert(d.clone(), Picture::Loading);
            }
        }
        self.show_pictures(cx);
        self.load_picture(cx);
    }

    fn show_pictures(&mut self, cx: &mut Context<Self>) {
        if !self.pictures.dirty
            && (self.pictures.shown_tab.is_none() || self.pictures.shown_tab == self.active)
        {
            return;
        }
        self.pictures.dirty = false;
        let ready: HashMap<_, _> = self
            .pictures
            .ready
            .iter()
            .filter_map(|(d, p)| match p {
                Picture::Ready(img) => Some((format!("attachment:{d}"), img.clone())),
                _ => None,
            })
            .collect();
        let next = (!ready.is_empty()).then_some(self.active).flatten();
        if let Some(tab) = self
            .pictures
            .shown_tab
            .filter(|&id| Some(id) != next)
            .and_then(|id| self.tab(id))
        {
            tab.editor
                .update(cx, |e, cx| e.set_pictures(HashMap::new(), cx));
        }
        if let Some(tab) = next.and_then(|id| self.tab(id)) {
            tab.editor.update(cx, |e, cx| e.set_pictures(ready, cx));
        }
        self.pictures.shown_tab = next;
    }

    fn load_picture(&mut self, cx: &mut Context<Self>) {
        if self.pictures.loading.is_some() {
            return;
        }
        let Some(tab) = self.active() else { return };
        let (id, work, profile) = (tab.id, tab.work.clone(), self.profile.clone());
        let list = if self.split {
            self.pictures.page.pictures()
        } else {
            tab.reading.frames.clone()
        };
        let Some(digest) = list
            .into_iter()
            .find(|d| matches!(self.pictures.ready.get(d.as_str()), Some(Picture::Loading)))
        else {
            return;
        };
        let key = digest.clone();
        let cancel = CancelToken::new();
        let guard = CancelOnDrop(cancel.clone());
        let task = cx.spawn(async move |this, cx| {
            let wanted = digest.clone();
            let picture = match ask(&profile, cx, move |db| {
                store::prepare_picture(db, &work, &wanted)
            })
            .await
            {
                Ok(prepared) => {
                    let decode_cancel = cancel.clone();
                    match cx
                        .background_executor()
                        .spawn(async move {
                            Ok::<_, DbError>(
                                store::decode_picture(prepared, &decode_cancel)?.map(shrink),
                            )
                        })
                        .await
                    {
                        Ok(Some(img)) => {
                            Picture::Ready(Arc::new(RenderImage::new([image::Frame::new(img)])))
                        }
                        _ => Picture::Missing,
                    }
                }
                _ => Picture::Missing,
            };
            _ = this.update(cx, |v, cx| {
                v.pictures.loading = None;
                if v.pictures.tab == Some(id)
                    && let Some(slot) = v.pictures.ready.get_mut(&digest)
                {
                    v.pictures.dirty |=
                        matches!(picture, Picture::Ready(_)) || matches!(slot, Picture::Ready(_));
                    release(std::mem::replace(slot, picture), cx);
                } else {
                    release(picture, cx);
                }
                v.show_pictures(cx);
                v.load_picture(cx);
                cx.notify();
            });
        });
        self.pictures.loading = Some((key, guard, task));
    }

    pub(super) fn set_split(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.split != on {
            self.split = on;
            self.sync_page(cx);
            cx.notify();
        }
    }
}
