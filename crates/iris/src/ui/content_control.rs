//! Resolve controls against this shell's displayed content before consulting the
//! relevant collection. A blocked operation never tries another collection.
use gpui::{Context, ElementId, ImageId, Window};
use iris_app::PhotoFilter;
use iris_core::{
    keymap::{Keymap, SCOPE_DOCUMENT},
    library::Kind,
    locale::UiLocale,
};

use super::WindowShell;
use super::actions::{CONTENT_ACTIONS, PhotoPrimaryAction, photo_primary_action};
use super::kit::stable_element_id;
use super::strings::feedback;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepButtonMode {
    Photo,
    Media,
}

/// Directory browsing and culling stay photo-only. An unfiltered active queue
/// follows the whole list, which can contain both photos and videos.
pub(super) const fn step_button_mode(
    kind: Option<Kind>,
    queue_active: bool,
    photo_filter_active: bool,
) -> StepButtonMode {
    if matches!(kind, Some(Kind::Photo)) && (!queue_active || photo_filter_active) {
        StepButtonMode::Photo
    } else {
        StepButtonMode::Media
    }
}

/// The two explicit list commands stay separate. A generic step button chooses
/// which one to offer. A document owns the viewport's list keys while open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ContentIntent {
    StepMedia(isize),
    StepPhoto(isize),
    Pause,
    PhotoAdvance,
    Slideshow,
}

impl ContentIntent {
    pub(super) fn for_action(id: &str) -> Option<Self> {
        CONTENT_ACTIONS
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, intent)| *intent)
    }

    /// Raw navigation is lower priority than any bound command, including
    /// commands the companion window cannot execute.
    pub(super) fn document_key(keys: &Keymap, key: &str) -> Option<Self> {
        let intent = match key {
            "left" => Self::StepMedia(-1),
            "right" => Self::StepMedia(1),
            "pageup" if !keys.is_overridden("open_prev") => Self::StepMedia(-1),
            "pagedown" if !keys.is_overridden("open_next") => Self::StepMedia(1),
            _ => return None,
        };
        let claimed = keys
            .overrides
            .keys()
            .chain(keys.extra_bindings.keys())
            .any(|id| {
                keys.effective_keys_in_scope(id, SCOPE_DOCUMENT)
                    .iter()
                    .any(|binding| binding == key)
            });
        (!claimed).then_some(intent)
    }

    fn id(self) -> &'static str {
        CONTENT_ACTIONS
            .iter()
            .find(|(_, intent)| *intent == self)
            .expect("registered content action")
            .0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Content {
    Document {
        index: usize,
        count: usize,
        loading: bool,
        playing: bool,
    },
    Photo {
        mode: StepButtonMode,
        slideshow: bool,
        animated: bool,
    },
    Media {
        playable: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Operation {
    Page(usize),
    Autoplay,
    Media(isize),
    Playback,
    Photo(isize),
    Animation,
    Slideshow,
}

impl Content {
    fn step(self, delta: isize) -> ContentIntent {
        match self {
            Self::Photo {
                mode: StepButtonMode::Photo,
                ..
            } => ContentIntent::StepPhoto(delta),
            _ => ContentIntent::StepMedia(delta),
        }
    }

    fn resolve(
        self,
        intent: ContentIntent,
        can_step: impl Fn(StepButtonMode, isize) -> bool,
    ) -> Option<Operation> {
        use ContentIntent::*;
        use StepButtonMode::{Media, Photo};
        let photo = |delta| can_step(Photo, delta).then_some(Operation::Photo(delta));
        match (self, intent) {
            (
                Self::Document {
                    index,
                    count,
                    loading: false,
                    ..
                },
                StepMedia(delta),
            ) => {
                let target = index.checked_add_signed(delta)?;
                (target < count).then_some(Operation::Page(target))
            }
            (
                Self::Document {
                    count,
                    loading,
                    playing,
                    ..
                },
                Pause,
            ) => (count > 1 && (!loading || playing)).then_some(Operation::Autoplay),
            (Self::Document { .. }, _) => None,
            (_, StepMedia(delta)) => can_step(Media, delta).then_some(Operation::Media(delta)),
            (Self::Photo { .. }, StepPhoto(delta)) => photo(delta),
            (
                Self::Photo {
                    slideshow,
                    animated,
                    ..
                },
                PhotoAdvance,
            ) => match photo_primary_action(slideshow, animated) {
                PhotoPrimaryAction::StopSlideshow => Some(Operation::Slideshow),
                PhotoPrimaryAction::ToggleAnimation => Some(Operation::Animation),
                PhotoPrimaryAction::Next => photo(1),
            },
            (Self::Photo { animated: true, .. }, Pause) => Some(Operation::Animation),
            (Self::Photo { slideshow, .. }, Pause | Slideshow) => {
                (slideshow || can_step(Photo, 1)).then_some(Operation::Slideshow)
            }
            (Self::Media { playable: true }, Pause) => Some(Operation::Playback),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ListRevision {
    queue: u64,
    source: u64,
    playlist: u64,
    directory: Option<u64>,
}

/// An event from a painted button must still concern the same page or media
/// and the same list. This is a short-lived value, never window state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContentControl {
    intent: ContentIntent,
    operation: Option<Operation>,
    generation: u64,
    page: Option<ImageId>,
    list: Option<ListRevision>,
    filter: PhotoFilter,
}

impl ContentControl {
    fn accepts(self, current: Self, editing: bool) -> bool {
        !editing && self.enabled() && self == current
    }

    pub(super) fn enabled(self) -> bool {
        self.operation.is_some()
    }

    pub(super) fn is_photo_step(self) -> bool {
        matches!(self.intent, ContentIntent::StepPhoto(_))
    }

    pub(super) fn paused(self, shell: &WindowShell) -> bool {
        match self.operation {
            Some(Operation::Playback) => shell.playback_view().state().paused,
            Some(Operation::Autoplay) => !shell.document_viewer.playing(),
            Some(Operation::Animation) => shell.photo_animation_paused(),
            Some(Operation::Slideshow) => !shell.catalog_ui.slideshow.is_active(),
            _ => true,
        }
    }

    pub(super) fn plays_animation(self) -> bool {
        self.operation == Some(Operation::Animation)
    }

    pub(super) fn hint_id(self) -> &'static str {
        if self.operation == Some(Operation::Slideshow) {
            ContentIntent::Slideshow.id()
        } else {
            self.intent.id()
        }
    }

    pub(super) fn step_label(self, loc: UiLocale) -> &'static str {
        let prev = matches!(
            self.intent,
            ContentIntent::StepMedia(-1) | ContentIntent::StepPhoto(-1)
        );
        match (self.page.is_some(), self.is_photo_step(), prev) {
            (true, _, true) => loc.pick("上一页", "Previous Page"),
            (true, _, false) => loc.pick("下一页", "Next Page"),
            (_, true, true) => loc.pick("上一张", "Previous Photo"),
            (_, true, false) => loc.pick("下一张", "Next Photo"),
            (_, _, true) => loc.pick("上一个", "Previous"),
            (_, _, false) => loc.pick("下一个", "Next"),
        }
    }

    // GPUI keeps a visible tooltip while its ID stays mounted.
    pub(super) fn play_id(self, prefix: &'static str, paused: bool) -> ElementId {
        stable_element_id(prefix, (self.element_id(prefix), paused))
    }

    pub(super) fn element_id(self, prefix: &'static str) -> ElementId {
        stable_element_id(
            prefix,
            (
                self.intent,
                self.operation,
                self.generation,
                self.page,
                self.list,
                self.filter.active(),
            ),
        )
    }
}

impl WindowShell {
    fn content(&self) -> Content {
        if let Some(document) = self.document_viewer.controls() {
            return document;
        }
        let kind = self.viewport_media_kind();
        if kind == Some(Kind::Photo) {
            Content::Photo {
                mode: step_button_mode(
                    kind,
                    self.app.photo_queue_active(),
                    self.catalog().photo_filter().active(),
                ),
                slideshow: self.catalog_ui.slideshow.is_active(),
                animated: self.photo_animated() && self.photo_ready(),
            }
        } else {
            Content::Media {
                playable: kind.is_some() && !self.playback_view().is_failed(),
            }
        }
    }

    pub(super) fn content_step(&self, delta: isize) -> ContentControl {
        let content = self.content();
        self.resolve_control(content, content.step(delta))
    }

    pub(super) fn content_control(&self, intent: ContentIntent) -> ContentControl {
        self.resolve_control(self.content(), intent)
    }

    fn resolve_control(&self, content: Content, intent: ContentIntent) -> ContentControl {
        let operation = content.resolve(intent, |mode, delta| match mode {
            StepButtonMode::Media => self.app.can_step_media(delta),
            StepButtonMode::Photo => self.can_step_photo(delta),
        });
        let photos = matches!(operation, Some(Operation::Photo(_) | Operation::Slideshow));
        let list = (photos || matches!(operation, Some(Operation::Media(_)))).then(|| {
            // Browsing another directory must not invalidate an active play source.
            // Read its revision without constructing or enumerating playlist rows.
            let catalog = self.catalog();
            let directory = if photos {
                !self.app.photo_queue_active()
            } else {
                catalog.play_source_view(None).is_none()
                    && self.plugins().playlist().is_empty()
                    && !self.app.is_queue_active_for_current()
            };
            ListRevision {
                queue: catalog.queue().revision(),
                source: catalog.play_source_revision(),
                playlist: self.plugins().playlist_revision(),
                directory: directory.then(|| catalog.dir_generation()),
            }
        });
        ContentControl {
            intent,
            operation,
            generation: self.playback().load_generation(),
            page: self.document_viewer.image().map(|image| image.id),
            list,
            filter: if photos {
                self.catalog().photo_filter()
            } else {
                PhotoFilter::default()
            },
        }
    }

    pub(super) fn activate_control(
        &mut self,
        control: ContentControl,
        window: &Window,
        show_osd: bool,
        cx: &mut Context<Self>,
    ) {
        let current = match control.intent {
            ContentIntent::StepMedia(delta) | ContentIntent::StepPhoto(delta) => {
                self.content_step(delta)
            }
            intent => self.content_control(intent),
        };
        if control.accepts(current, self.text_inputs.is_any_focused(window)) {
            self.execute_content(control, show_osd, cx);
        }
    }

    pub(super) fn run_content(
        &mut self,
        intent: ContentIntent,
        show_osd: bool,
        cx: &mut Context<Self>,
    ) {
        self.execute_content(self.content_control(intent), show_osd, cx);
    }

    fn execute_content(&mut self, control: ContentControl, show_osd: bool, cx: &mut Context<Self>) {
        if self.has_blocking_overlay() {
            return;
        }
        let Some(operation) = control.operation else {
            if show_osd && control.intent == ContentIntent::Slideshow {
                let loc = self.ui_locale();
                let reason = if matches!(self.content(), Content::Photo { .. }) {
                    feedback::no_more_photos(loc)
                } else {
                    feedback::slideshow_needs_photo(loc)
                };
                self.show_toast(reason, cx);
            }
            return;
        };
        if control.intent == ContentIntent::Pause {
            // Explicit play/pause supersedes a pending single-click viewport debounce.
            self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            {
                self.pause_dispatches += 1;
            }
        }
        match operation {
            Operation::Page(target) => self.select_document_page(target, cx),
            Operation::Autoplay => self.toggle_document_playback(cx),
            Operation::Photo(delta) => {
                self.step_photo(delta, cx);
            }
            Operation::Media(delta) => self.step(delta, true, cx),
            Operation::Playback => {
                let out = self.app.playback_mut().toggle_pause();
                self.apply_playback_action_inner(out, show_osd, cx);
            }
            Operation::Animation => self.toggle_photo_animation(cx),
            Operation::Slideshow => self.toggle_slideshow(show_osd, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::presenter_control::{PresenterNavKey, presenter_nav_key};
    use super::*;
    use gpui::Keystroke;
    use iris_core::keymap::{SCOPE_AUDIO, SCOPE_IMAGE, SCOPE_VIDEO};

    fn page(index: usize) -> Content {
        Content::Document {
            index,
            count: 3,
            loading: false,
            playing: false,
        }
    }

    fn photo(queue: bool, filter: bool, animated: bool, slideshow: bool) -> Content {
        Content::Photo {
            mode: step_button_mode(Some(Kind::Photo), queue, filter),
            animated,
            slideshow,
        }
    }

    fn companion(keys: &Keymap, scope: u8, key: &'static str) -> Option<ContentIntent> {
        match presenter_nav_key(keys, scope, &Keystroke::parse(key).unwrap()) {
            Some(PresenterNavKey::Control(intent)) => Some(intent),
            _ => None,
        }
    }

    #[test]
    fn content_steps_match_button_command_and_companion_in_both_directions() {
        use Operation::*;
        let keys = Keymap::default();
        let media = Content::Media { playable: true };
        // Hand-written outcomes. Both collections are available, including
        // when neither is allowed to take over from the document.
        for (content, scope, expected) in [
            (page(0), SCOPE_DOCUMENT, [None, Some(Page(1))]),
            (page(1), SCOPE_DOCUMENT, [Some(Page(0)), Some(Page(2))]),
            (page(2), SCOPE_DOCUMENT, [Some(Page(1)), None]),
            (media, SCOPE_VIDEO, [Some(Media(-1)), Some(Media(1))]),
            (media, SCOPE_AUDIO, [Some(Media(-1)), Some(Media(1))]),
            (
                photo(false, false, false, false),
                SCOPE_IMAGE,
                [Some(Photo(-1)), Some(Photo(1))],
            ),
            (
                photo(true, false, false, false),
                SCOPE_IMAGE,
                [Some(Media(-1)), Some(Media(1))],
            ),
            (
                photo(true, true, false, false),
                SCOPE_IMAGE,
                [Some(Photo(-1)), Some(Photo(1))],
            ),
        ] {
            for (i, delta) in [-1, 1].into_iter().enumerate() {
                let (command, key) = match expected[i] {
                    Some(Photo(-1)) => ("photo_prev", "left"),
                    Some(Photo(1)) => ("photo_next", "right"),
                    _ if delta < 0 => ("open_prev", "pageup"),
                    _ => ("open_next", "pagedown"),
                };
                let button = content.step(delta);
                assert_eq!(button.id(), command);
                for intent in [
                    button,
                    ContentIntent::for_action(command).unwrap(),
                    companion(&keys, scope, key).unwrap(),
                ] {
                    assert_eq!(
                        content.resolve(intent, |_, _| true),
                        expected[i],
                        "{content:?} {intent:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn content_boundaries_never_fall_through_to_a_different_collection() {
        use ContentIntent::*;
        let filtered = photo(true, true, false, false);
        let media_only = |mode, _| mode == StepButtonMode::Media;
        for delta in [-1, 1] {
            assert_eq!(filtered.resolve(filtered.step(delta), media_only), None);
            assert_eq!(filtered.resolve(StepPhoto(delta), media_only), None);
            assert_eq!(
                filtered.resolve(StepMedia(delta), media_only),
                Some(Operation::Media(delta))
            );
            assert_eq!(page(1).resolve(StepPhoto(delta), |_, _| true), None);
        }
        assert_eq!(filtered.resolve(PhotoAdvance, media_only), None);
        assert_eq!(filtered.resolve(Pause, media_only), None);
        assert_eq!(
            Content::Media { playable: false }.resolve(Pause, media_only),
            None
        );
        for (count, loading, playing, pause) in [
            (0, true, false, None),
            (1, false, false, None),
            (3, true, false, None),
            (3, true, true, Some(Operation::Autoplay)),
        ] {
            let doc = Content::Document {
                index: 0,
                count,
                loading,
                playing,
            };
            for (intent, expected) in [(StepMedia(1), None), (StepMedia(-1), None), (Pause, pause)]
            {
                assert_eq!(
                    doc.resolve(intent, |_, _| panic!("unexpected list query")),
                    expected
                );
            }
        }
    }

    #[test]
    fn content_selection_distinguishes_queue_neighbors_from_album_neighbors() {
        use iris_core::{
            catalog::{PlayQueue, QueueItem},
            media_uri::MediaUri,
        };
        let mut queue = PlayQueue::new();
        let uri = |name: &str| MediaUri::Local(name.into());
        for (name, kind) in [
            ("a.jpg", Kind::Photo),
            ("b.wav", Kind::Audio),
            ("c.jpg", Kind::Photo),
            ("d.mp4", Kind::Video),
            ("e.jpg", Kind::Photo),
        ] {
            queue.push(QueueItem::new(uri(name), name, kind));
        }
        let current = uri("c.jpg");
        let observe = |content: Content, delta| {
            let item = match content.resolve(content.step(delta), |_, _| true) {
                Some(Operation::Media(d)) => queue.step(&current, d, true),
                Some(Operation::Photo(d)) => queue.step_photo(&current, d),
                _ => None,
            };
            item.map(|item| &item.uri)
        };
        for (delta, mixed, album) in [(-1, "b.wav", "a.jpg"), (1, "d.mp4", "e.jpg")] {
            assert_eq!(
                observe(photo(true, false, false, false), delta),
                Some(&uri(mixed))
            );
            assert_eq!(
                observe(photo(true, true, false, false), delta),
                Some(&uri(album))
            );
            assert_eq!(observe(page(1), delta), None);
        }
        assert_eq!(queue.len(), 5);
    }

    #[test]
    fn content_transport_preserves_custom_claims_and_photo_primary_semantics() {
        use Operation::*;
        let mut keys = Keymap::default();
        keys.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"toggle_pause":"f8","open_next":"alt-n","toggle_info":"left"},
            "extra_bindings":{"toggle_pause":["alt-p"]}
        }"#,
        )
        .unwrap();
        for key in ["space", "pagedown", "left"] {
            assert_eq!(companion(&keys, SCOPE_DOCUMENT, key), None);
            assert_eq!(ContentIntent::document_key(&keys, key), None);
        }
        for key in ["alt-n", "right"] {
            let intent = companion(&keys, SCOPE_DOCUMENT, key).unwrap();
            assert_eq!(page(1).resolve(intent, |_, _| true), Some(Page(2)));
        }
        for (content, scope, key, expected) in [
            (page(2), SCOPE_DOCUMENT, "f8", Autoplay),
            (page(1), SCOPE_DOCUMENT, "alt-p", Autoplay),
            (
                Content::Media { playable: true },
                SCOPE_AUDIO,
                "f8",
                Playback,
            ),
            (
                photo(false, false, true, true),
                SCOPE_IMAGE,
                "space",
                Slideshow,
            ),
            (
                photo(false, false, true, false),
                SCOPE_IMAGE,
                "space",
                Animation,
            ),
            (
                photo(false, false, false, false),
                SCOPE_IMAGE,
                "space",
                Photo(1),
            ),
        ] {
            let intent = companion(&keys, scope, key).unwrap();
            assert_eq!(content.resolve(intent, |_, _| true), Some(expected));
        }
        assert_eq!(
            photo(false, false, true, true).resolve(ContentIntent::Pause, |_, _| true),
            Some(Animation)
        );
        assert_eq!(
            photo(false, false, false, false).resolve(ContentIntent::Pause, |_, _| true),
            Some(Slideshow)
        );
    }

    #[test]
    fn painted_control_rejects_another_content_source_or_editor_but_fresh_input_works() {
        let list = ListRevision {
            queue: 4,
            source: 12,
            playlist: 3,
            directory: None,
        };
        let item = ContentControl {
            intent: ContentIntent::StepMedia(1),
            operation: Some(Operation::Media(1)),
            generation: 7,
            page: None,
            list: Some(list),
            filter: PhotoFilter::default(),
        };
        let doc = ContentControl {
            operation: Some(Operation::Page(1)),
            page: Some(ImageId(41)),
            list: None,
            ..item
        };
        assert!(!item.accepts(item, true));
        assert!(!doc.accepts(item, false));
        assert!(!item.accepts(doc, false));
        assert!(!doc.accepts(
            ContentControl {
                page: Some(ImageId(42)),
                ..doc
            },
            false
        ));
        assert!(!item.accepts(
            ContentControl {
                generation: 8,
                ..item
            },
            false
        ));
        for changed in [
            ListRevision { queue: 5, ..list },
            ListRevision { source: 13, ..list },
            ListRevision {
                playlist: 4,
                ..list
            },
        ] {
            let fresh = ContentControl {
                list: Some(changed),
                ..item
            };
            assert!(!item.accepts(fresh, false));
            assert_ne!(item.element_id("next"), fresh.element_id("next"));
            assert!(fresh.accepts(fresh, false));
        }
        assert!(doc.accepts(doc, false));
    }
}
