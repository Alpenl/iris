//! Declarative custom workbench view renderer (`ViewNode` 13 variants + `DecorNode` regions),
//! trusted host `"graphite"` consent modals, and auxiliary tool windows (Issue #269).
//!
//! Architectural invariants:
//! - ZERO per-frame Wasm calls: `SvgDecor` rotation is driven purely by host `DecorClock`,
//!   requesting animation frames ONLY while actively playing and visible.
//! - Shared `CanvasTransform` drives both vector painting (`PathBuilder::arc_to`,
//!   `window.paint_path`, `window.paint_svg`) and inverse-transform pointer hit-testing.
//! - Trusted host consent dialogs (`WorkbenchConsentPrompt`, `SubtitleTransferPromptState`,
//!   `PresetStreamGuard`) ALWAYS resolve `"graphite"` tokens (`ThemeTokens::resolve_scaled("graphite", None, ...)`),
//!   so plugin themes can never disguise or spoof security boundaries.
//! - `AuxiliaryWorkbenchWindow` reads live state exclusively from its parent `IrisWindow`'s
//!   `PlaybackView` — ZERO new `Session` or `PluginHost` window sessions.

mod auxiliary;
mod bidi;
mod canvas;
mod layout;
mod media;

pub(in crate::ui) use auxiliary::AuxiliaryWorkbenchWindow;
pub(in crate::ui) use layout::{
    TrustedModal, TrustedModalKind, TrustedModalStack, render_trusted_workbench_modals,
    render_workbench_header,
};

use crate::ui::strings::feedback;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

use gpui::prelude::FluentBuilder;
use gpui::{
    AccessibleAction, AnyElement, App, Context, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement, Pixels, Point, Rgba,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_api::v2::{Id, SubtitleTransferMode, enhance::SubtitleFormat};
use iris_api::{Color, TextFormat, TextSpec, ViewAction, ViewBinding, ViewNode};
use iris_app::{
    ActiveCustomWorkbench, AuxiliaryAction, ButtonMeaning, ButtonReleaseOutcome, CatalogEntryKey,
    CatalogVisit, CatalogVisitEntry, DialCancelReason, DialReleaseOutcome, DialStepOutcome,
    WorkbenchExitReason, WorkbenchNavigation as Nav, WorkbenchPageMount, WorkbenchPageState,
    WorkbenchPageTarget, WorkbenchPages, format_workbench_numeric_binding, resolve_workbench_text,
};
use iris_plugin_host::{
    BeginSubtitleTranslationParams, SUBTITLE_TRANSFER_MAX_BYTES, ValidatedWorkbenchBundle,
};

use super::kit::stable_ui_hash;
use super::state::PopoverKind;
use super::views::model_listener;
use super::window_manager::WindowManager;
use super::{IrisWindow, WindowShell};
use crate::theme::{ThemeFonts, ThemeTokens};

/// Default amber progress accent (`#F3B85F`) when a `Range` node omits explicit `fill`.
pub(super) const DEFAULT_RANGE_FILL: u32 = 0xF3B85FFF;
/// Default charcoal arc track (`#374049`) when a `Range` node omits explicit `track`.
pub(super) const DEFAULT_RANGE_TRACK: u32 = 0x374049FF;

/// Trusted host-owned state for the single-use subtitle transfer consent modal.
#[derive(Clone, Debug)]
pub(in crate::ui) struct SubtitleTransferPromptState {
    pub(in crate::ui) track: iris_core::player::Track,
    pub(in crate::ui) track_label: String,
    pub(in crate::ui) track_revision: u64,
    pub(in crate::ui) generation: iris_api::v2::Generation,
    pub(in crate::ui) source_lang: Option<String>,
    picker: Option<SubtitlePicker>,
    pub(super) target_lang: Option<&'static str>,
    pub(super) routes: Vec<TranslationRoute>,
    pub(super) selected: Option<usize>,
    pub(in crate::ui) workbench_instance_id: Option<Id>,
}

const TARGET_LANGUAGES: [(&str, &str); 15] = [
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁體中文"),
    ("en", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("pt", "Português"),
    ("it", "Italiano"),
    ("ru", "Русский"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubtitlePicker {
    Translator,
    Language,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct TranslationRoute {
    pub(in crate::ui) plugin_id: String,
    pub(in crate::ui) name: String,
    pub(super) installation_id: String,
    pub(super) digest: [u8; 32],
    pub(super) max_bytes: usize,
    pub(in crate::ui) mode: SubtitleTransferMode,
    pub(in crate::ui) destination: Option<String>,
    pub(in crate::ui) disclosure: Option<String>,
}

impl SubtitleTransferPromptState {
    pub(super) fn route(&self) -> Option<&TranslationRoute> {
        self.routes.get(self.selected?)
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn routes(&self) -> &[TranslationRoute] {
        &self.routes
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn target_lang(&self) -> Option<&'static str> {
        self.target_lang
    }

    pub(in crate::ui) fn involves_any(&self, mut pred: impl FnMut(&str) -> bool) -> bool {
        self.routes.iter().any(|route| pred(&route.plugin_id))
    }

    pub(in crate::ui) fn all_routes_match(
        &self,
        mut pred: impl FnMut(&str, &str, [u8; 32]) -> bool,
    ) -> bool {
        !self.routes.is_empty()
            && self
                .routes
                .iter()
                .all(|route| pred(&route.plugin_id, &route.installation_id, route.digest))
    }

    #[cfg(test)]
    pub(in crate::ui) fn test_for_plugin(plugin_id: &str) -> Self {
        Self {
            track: iris_core::player::Track {
                id: 1,
                kind: iris_core::player::TrackKind::Sub,
                title: String::new(),
                lang: "en".into(),
                codec: "srt".into(),
                selected: true,
                external: true,
                external_path: None,
                is_text_codec: true,
            },
            track_label: String::new(),
            track_revision: 1,
            generation: Default::default(),
            source_lang: Some("en".into()),
            workbench_instance_id: Some(Id(1)),
            picker: None,
            target_lang: Some("zh-Hans"),
            selected: Some(0),
            routes: vec![TranslationRoute {
                plugin_id: plugin_id.to_owned(),
                name: "Translate".into(),
                installation_id: format!("install-{plugin_id}"),
                digest: [7; 32],
                max_bytes: 1024,
                mode: SubtitleTransferMode::LocalOnly,
                destination: None,
                disclosure: None,
            }],
        }
    }

    pub(in crate::ui) fn can_submit(&self) -> bool {
        self.picker.is_none()
            && self.route().is_some_and(|route| match route.mode {
                SubtitleTransferMode::LocalOnly => route.destination.is_none(),
                SubtitleTransferMode::HostMediated => route
                    .destination
                    .as_deref()
                    .is_some_and(|url| !url.is_empty()),
            })
            && TARGET_LANGUAGES
                .iter()
                .any(|&(code, _)| Some(code) == self.target_lang)
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug)]
pub(in crate::ui) struct WorkbenchButtonProbe {
    pub(in crate::ui) plugin_id: String,
    pub(in crate::ui) node_id: String,
    pub(in crate::ui) action: &'static str,
    pub(in crate::ui) in_slot: bool,
    pub(in crate::ui) disabled: bool,
    pub(in crate::ui) bounds: gpui::Bounds<Pixels>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct ModalChipProbe<K> {
    pub(in crate::ui) key: K,
    pub(in crate::ui) selected: bool,
    pub(in crate::ui) bounds: gpui::Bounds<Pixels>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Default)]
pub(in crate::ui) struct WorkbenchDevtoolsProbes {
    pub(in crate::ui) content: std::rc::Rc<RefCell<super::plugin_ui::content::Probes>>,
    pub(in crate::ui) components:
        std::rc::Rc<RefCell<Vec<(String, iris_plugin_host::ComponentView)>>>,
    pub(in crate::ui) buttons: std::rc::Rc<std::cell::RefCell<Vec<WorkbenchButtonProbe>>>,
    pub(in crate::ui) volume_bars: std::rc::Rc<RefCell<Vec<gpui::Bounds<Pixels>>>>,
    pub(in crate::ui) modal_colors: std::rc::Rc<std::cell::RefCell<Option<(String, String)>>>,
    pub(in crate::ui) modal_routes: std::rc::Rc<std::cell::RefCell<Vec<ModalChipProbe<usize>>>>,
    pub(in crate::ui) modal_languages:
        std::rc::Rc<std::cell::RefCell<Vec<ModalChipProbe<&'static str>>>>,
    pub(in crate::ui) modal_cancel: super::kit::modal::ModalBoundsProbe,
    pub(in crate::ui) modal_submit: super::kit::modal::ModalSubmitProbe,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl WorkbenchDevtoolsProbes {
    fn button(
        &self,
        plugin_id: &str,
        node_id: String,
        action: &'static str,
        in_slot: bool,
        disabled: bool,
    ) -> impl IntoElement + use<> {
        let probes = self.buttons.clone();
        let plugin_id = plugin_id.to_owned();
        gpui::canvas(
            move |rect, window, _| {
                let bounds = rect.intersect(&window.content_mask().bounds);
                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                    probes.borrow_mut().push(WorkbenchButtonProbe {
                        plugin_id,
                        node_id,
                        action,
                        in_slot,
                        disabled,
                        bounds,
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    pub(in crate::ui) fn reset_frame(&self) {
        self.content.replace(Default::default());
        self.components.borrow_mut().clear();
        self.buttons.borrow_mut().clear();
        self.volume_bars.borrow_mut().clear();
        *self.modal_colors.borrow_mut() = None;
        self.modal_routes.borrow_mut().clear();
        self.modal_languages.borrow_mut().clear();
        self.modal_cancel.set(None);
        self.modal_submit.set(None);
    }
}

#[derive(Clone, Debug)]
struct RegionStamp {
    instance: Id,
    media: Id,
    duration_ms: u64,
    chapters: Arc<[iris_core::player::Chapter]>,
}
impl PartialEq for RegionStamp {
    fn eq(&self, other: &Self) -> bool {
        self.instance == other.instance
            && self.media == other.media
            && self.duration_ms == other.duration_ms
            && (Arc::ptr_eq(&self.chapters, &other.chapters) || self.chapters == other.chapters)
    }
}

type EpisodeCache = Option<((u64, u64, usize), Rc<layout::EpisodeIndex>)>;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct VolumeArcDrag {
    pub(in crate::ui) target_id: String,
    pub(in crate::ui) arc: iris_api::ArcSpec,
    pub(in crate::ui) locked_edge: Option<iris_api::ArcEdge>,
}

#[derive(Default)]
struct CollectionScroll {
    handle: ScrollHandle,
    columns: Option<usize>,
}

struct CatalogRowFocus {
    visit: u64,
    key: CatalogEntryKey,
    handle: gpui::FocusHandle,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    position: Cell<Option<usize>>,
}

// The same plugin ID can reappear in a different workbench or session.
type ContentProvider = (Id, String, String);

/// Lightweight window-local UI state supporting custom declarative workbenches without
/// polluting `iris_app::AppModel` with GPUI handles or per-frame paint caches.
#[derive(Default)]
pub(in crate::ui) struct WorkbenchUiState {
    last_submission: Option<(
        iris_app::CatalogEntryTarget,
        ViewAction,
        Option<String>,
        Instant,
    )>,
    catalog_picker: Option<SharedString>,
    tools: layout::ToolChoices,
    media: RefCell<media::Surfaces>,
    content_provider: Option<ContentProvider>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) seek_dispatches: u64,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) arc_geometry: std::rc::Rc<Cell<Option<[f32; 5]>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) probes: WorkbenchDevtoolsProbes,
    pub(in crate::ui) startup_settled_notified: bool,
    pub(in crate::ui) entry_menu: Option<EntryPopup>,
    pub(in crate::ui) last_pre_enter_normal_size: Option<(u32, u32)>,
    pub(in crate::ui) volume_arc: Option<VolumeArcDrag>,
    episode_index: RefCell<EpisodeCache>,
    // Per visit, the generation and row count at the last automatic request.
    // An opaque cursor can advance without adding any rows.
    last_fetch: BTreeMap<u64, (u64, usize)>,
    collections: RefCell<BTreeMap<(SharedString, Option<u64>), CollectionScroll>>,
    catalog_focus: Option<CatalogRowFocus>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    page_scroll: RefCell<Option<ScrollHandle>>,
    last_region_sync: Option<RegionStamp>,
    region_retry: Option<(RegionStamp, u8, Instant)>,
    pub(super) decor_effective_secs: Cell<f64>,
    pub(super) decor_last_instant: Cell<Option<Instant>>,
}

impl WorkbenchUiState {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn catalog_focus_position(&self, window: &Window) -> Option<(u64, usize)> {
        let row = self.catalog_focus.as_ref()?;
        row.handle
            .is_focused(window)
            .then_some((row.visit, row.position.get()?))
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn page_scroll_y(&self) -> Option<f32> {
        Some(-f32::from(self.page_scroll.borrow().as_ref()?.offset().y))
    }

    fn admit_submission(
        &mut self,
        row: &iris_app::CatalogEntryTarget,
        action: ViewAction,
        choice: Option<&str>,
        now: Instant,
    ) -> bool {
        if self
            .last_submission
            .as_ref()
            .is_some_and(|(target, last, id, time)| {
                target == row
                    && *last == action
                    && id.as_deref() == choice
                    && now.saturating_duration_since(*time) < std::time::Duration::from_millis(400)
            })
        {
            return false;
        }
        self.last_submission = Some((row.clone(), action, choice.map(str::to_owned), now));
        true
    }

    // Element IDs include the instance, component slot and page. A page can occur
    // multiple times in navigation history, once for each live catalog visit.
    fn collection_scroll(
        &self,
        element: SharedString,
        visit: Option<u64>,
        columns: Option<usize>,
        visits: &iris_app::CatalogVisitManager,
    ) -> (ScrollHandle, bool) {
        let mut collections = self.collections.borrow_mut();
        collections.retain(|(_, id), _| id.is_none_or(|id| visits.visit(id).is_some()));
        let state = collections.entry((element, visit)).or_default();
        let reflow = state
            .columns
            .zip(columns)
            .is_some_and(|(old, new)| old != new);
        state.columns = columns;
        (state.handle.clone(), reflow)
    }

    /// Advances the host-owned monotonic `EffectivePlaybackTime` clock strictly while
    /// actively playing; freezes cleanly on pause/buffering/stop with zero jumps.
    pub(super) fn sample_effective_playback_secs(
        &self,
        playing: bool,
        speed: f64,
        now: Instant,
    ) -> f64 {
        let current = self.decor_effective_secs.get();
        if !playing {
            self.decor_last_instant.set(None);
            return current;
        }
        let next = match self.decor_last_instant.get() {
            Some(prev) => {
                let dt = now.saturating_duration_since(prev).as_secs_f64().min(0.25);
                let rate = if speed.is_finite() && speed > 0.0 {
                    speed
                } else {
                    1.0
                };
                current + dt * rate
            }
            None => current,
        };
        self.decor_effective_secs.set(next);
        self.decor_last_instant.set(Some(now));
        next
    }

    pub(super) fn is_dragging_volume_arc(&self, target_id: &str) -> bool {
        self.volume_arc
            .as_ref()
            .is_some_and(|v| v.target_id == target_id)
    }

    pub(in crate::ui) fn reset_on_exit(&mut self) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.arc_geometry.set(None);
            self.probes.reset_frame();
            self.page_scroll.get_mut().take();
        }
        self.content_provider = None;
        self.tools.close_picker();
        self.entry_menu = None;
        self.last_pre_enter_normal_size = None;
        self.volume_arc = None;
        self.episode_index.get_mut().take();
        self.last_fetch.clear();
        self.catalog_picker = None;
        self.last_region_sync = None;
        self.region_retry = None;
        self.decor_effective_secs.set(0.0);
        self.decor_last_instant.set(None);
        self.catalog_focus = None;
        self.collections.get_mut().clear();
    }
}

/// Item-scoped binding context populated while rendering `List` or `Grid` templates.
#[derive(Clone, Debug)]
pub(super) struct ItemBindContext {
    pub(super) visit_id: Option<u64>,
    pub(super) item_name: SharedString,
    pub(super) source_plugin_id: SharedString,
    pub(super) source_id: SharedString,
    pub(super) source_installation_id: Option<SharedString>,
    pub(super) entry_key: Option<CatalogEntryKey>,
    pub(super) is_folder: bool,
}

impl ItemBindContext {
    /// The row and its press must agree even after a provider reinstall or
    /// when two fixed folders share a source. Labels can change independently.
    fn stable_key(&self) -> String {
        if let Some(key) = &self.entry_key {
            format!("wb-entry-{}", stable_ui_hash((self.visit_id, key)))
        } else {
            format!(
                "wb-src-{}:{}:{}:{:?}",
                self.source_installation_id.as_deref().unwrap_or_default(),
                self.source_plugin_id,
                self.source_id,
                self.visit_id
            )
        }
    }
}

pub(in crate::ui) struct EntryPopup {
    session: u64,
    menu: EntryMenu,
    pages: PageTarget,
    item: Option<ItemBindContext>,
    anchor: Point<Pixels>,
    scroll: ScrollHandle,
    focus: gpui::FocusHandle,
}

/// Bind the visible choices to the catalog row the user actually opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct EntryMenu {
    workbench_id: Id,
    target: iris_app::CatalogEntryTarget,
    pub(super) plugin_id: String,
    digest: [u8; 32],
    folder_id: Option<String>,
    pub(super) name: String,
    pub(super) choices: Vec<iris_api::v2::source::EntryActionSpec>,
    pub(super) selected: Option<usize>,
}

impl EntryMenu {
    fn confirmed_action(&self, current: Option<Self>) -> Option<&str> {
        let mut current = current?;
        current.selected = self.selected;
        (current == *self).then_some(())?;
        Some(&self.choices.get(self.selected?)?.id)
    }
}

/// Function pointer rendering the window's native viewport inside a custom workbench
/// without creating a static `workbench_view -> viewport` module cycle.
pub(in crate::ui) type ViewportRenderer =
    fn(&Entity<WindowShell>, &Window, &mut Context<IrisWindow>) -> AnyElement;

/// A mounted component owns its history for exactly the lifetime of its GPUI
/// keyed state. Callbacks retain a weak reference so an unmounted component
/// can never redirect a late action into the main workbench.
#[derive(Clone)]
pub(super) struct SlotMount {
    component: Option<iris_plugin_host::ComponentKey>,
    generation: u64,
    pages: Weak<RefCell<WorkbenchPages>>,
    host_path: String,
}

#[derive(Clone)]
pub(super) struct PageTarget {
    instance: Id,
    mount: Option<Rc<SlotMount>>,
    path: Option<SharedString>,
    page_id: Option<SharedString>,
}

impl PageTarget {
    fn component_input(
        &self,
        shell: &WindowShell,
        target: &str,
    ) -> Option<iris_api::v2::ComponentInput> {
        use iris_api::{
            ComponentOperation,
            v2::{ComponentInput, ComponentValue},
        };
        let mount = self.mount.as_ref()?;
        let key = mount.component.as_ref()?;
        let view = shell
            .plugins()
            .window()
            .component_view(mount.generation, key)?;
        if matches!(
            view.status,
            iris_plugin_host::ComponentStatus::Loading
                | iris_plugin_host::ComponentStatus::Pending
                | iris_plugin_host::ComponentStatus::Unavailable
        ) {
            return None;
        }
        let bundle = shell.plugins().window().workbench_bundle(&key.plugin)?;
        match bundle
            .component_scopes
            .get(&key.contribution)?
            .component
            .commands
            .get(target)?
        {
            ComponentOperation::Trigger => Some(ComponentInput::Trigger),
            ComponentOperation::SetBool { field } => {
                if view.preset {
                    return None;
                }
                let ComponentValue::Bool(expected) = *view.values.get(field)? else {
                    return None;
                };
                Some(ComponentInput::SetBool {
                    field: field.clone(),
                    expected,
                    desired: !expected,
                })
            }
        }
    }

    pub(super) fn main(instance: Id) -> Self {
        Self {
            instance,
            mount: None,
            path: None,
            page_id: None,
        }
    }

    fn read<T>(
        &self,
        wb: &ActiveCustomWorkbench,
        f: impl FnOnce(&WorkbenchPageState) -> T,
    ) -> Option<T> {
        if wb.workbench_instance_id != self.instance {
            return None;
        }
        let read = |pages: &WorkbenchPages| {
            if let Some(path) = &self.path {
                if !pages.is_visible(path) {
                    return None;
                }
                let page = pages.get(path)?;
                if self
                    .page_id
                    .as_deref()
                    .is_some_and(|id| page.current_page_id() != Some(id))
                {
                    return None;
                }
                Some(f(page))
            } else {
                Some(f(&WorkbenchPageState::default()))
            }
        };
        match &self.mount {
            Some(slot) => {
                if !wb.pages.is_visible(&slot.host_path) {
                    return None;
                }
                read(&slot.pages.upgrade()?.borrow())
            }
            None => read(&wb.pages),
        }
    }

    fn request(
        &self,
        shell: &mut WindowShell,
        action: Nav<'_>,
        window: Option<&mut Window>,
        cx: &mut Context<WindowShell>,
    ) -> bool {
        let target = WorkbenchPageTarget {
            instance: self.instance,
            path: self.path.as_deref(),
            page: self.page_id.as_deref(),
            mount: None,
        };
        let result = match &self.mount {
            Some(slot) => {
                let Some(pages) = slot.pages.upgrade() else {
                    return false;
                };
                let mount = WorkbenchPageMount {
                    generation: slot.generation,
                    host_path: &slot.host_path,
                    pages: &mut pages.borrow_mut(),
                };
                shell.app.navigate_workbench(
                    WorkbenchPageTarget {
                        mount: Some(mount),
                        ..target
                    },
                    action,
                    Instant::now(),
                )
            }
            None => shell.app.navigate_workbench(target, action, Instant::now()),
        };
        let Some(result) = result else { return false };
        if let Some(window) = window {
            if result.page_changed {
                shell.workbench_page_changed(window, cx);
            }
            if let Some((visit, key)) = result.focus
                && !shell.has_blocking_overlay()
            {
                let handle = cx.focus_handle();
                handle.focus(window, cx);
                shell.workbench_ui.catalog_focus = Some(CatalogRowFocus {
                    visit,
                    key,
                    handle,
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    position: Cell::new(None),
                });
            }
        }
        shell.apply_plugin_outcome(result.plugins, None, cx);
        shell.notify_ui(cx);
        true
    }

    fn bound_visit<'a>(
        &self,
        wb: &ActiveCustomWorkbench,
        visits: &'a iris_app::CatalogVisitManager,
    ) -> Option<&'a CatalogVisit> {
        let bound = self.read(wb, |p| p.current().and_then(|entry| entry.visit_id))?;
        visits.visit(bound?)
    }

    fn visit<'a>(&self, shell: &'a WindowShell) -> Option<&'a CatalogVisit> {
        let visit = self.bound_visit(
            shell.app.active_custom_workbench()?,
            shell.plugins().catalog_visits(),
        )?;
        shell.plugins().live_catalog_visit(visit.visit_id)
    }

    fn selected_entry<'a>(
        &self,
        shell: &WindowShell,
        visit: &'a CatalogVisit,
    ) -> Option<&'a CatalogVisitEntry> {
        self.current(shell, |page| {
            let key = page
                .selected_entry
                .as_ref()
                .or(visit.selected_entry_id.as_ref())?;
            visit.find_entry(key)
        })?
    }

    fn item_visit<'a>(
        &self,
        shell: &'a WindowShell,
        item: Option<&ItemBindContext>,
    ) -> Option<&'a CatalogVisit> {
        if let Some(id) = item.and_then(|it| it.visit_id)
            && let Some(v) = shell.plugins().live_catalog_visit(id)
            && let Some(source) = &v.fixed
        {
            let wb = shell.app.active_custom_workbench()?;
            self.read(wb, |_| ())?;
            return shell
                .plugins()
                .catalog_visits()
                .fixed_visit(
                    &v.plugin_id,
                    source,
                    self.mount.as_ref().map(|m| m.generation),
                    self.path.as_deref(),
                    self.page_id.as_deref(),
                )
                .filter(|visit| visit.visit_id == id);
        }
        self.visit(shell)
            .filter(|visit| item.is_none_or(|it| it.visit_id == Some(visit.visit_id)))
    }

    fn row<'a>(
        &self,
        shell: &'a WindowShell,
        item: Option<&ItemBindContext>,
    ) -> Option<(&'a CatalogVisit, &'a CatalogVisitEntry)> {
        let visit = self.item_visit(shell, item)?;
        let row = match item {
            Some(it) => visit.find_entry(it.entry_key.as_ref()?),
            None => self.selected_entry(shell, visit),
        }?;
        Some((visit, row))
    }

    fn entry_target(
        &self,
        shell: &WindowShell,
        item: Option<&ItemBindContext>,
    ) -> Option<iris_app::CatalogEntryTarget> {
        let visit = self.item_visit(shell, item)?;
        let key = match item {
            Some(it) => it.entry_key.clone()?,
            None => self.selected_entry(shell, visit)?.key.clone(),
        };
        Some(visit.entry_target(key))
    }

    fn current<T>(
        &self,
        shell: &WindowShell,
        read: impl FnOnce(&iris_app::WorkbenchPageEntry) -> T,
    ) -> Option<T> {
        self.read(shell.app.active_custom_workbench()?, |pages| {
            pages.current().map(read)
        })?
    }
}

/// Input callbacks keep the originating mount and page, not just an authored id.
#[derive(Clone)]
pub(super) struct RangeTarget {
    pages: PageTarget,
    action: ViewAction,
    media: Id,
    key: String,
}

impl RangeTarget {
    fn is_live(&self, wb: &ActiveCustomWorkbench, media: Id) -> bool {
        self.media == media && self.pages.read(wb, |_| ()).is_some()
    }
}

/// Shared render context threaded through recursive declarative view rendering.
#[derive(Clone)]
pub(super) struct WorkbenchRenderCtx {
    pub(super) plugin_id: String,
    pub(super) digest_hex: String,
    pub(super) pages: PageTarget,
    pub(super) bundle: Arc<ValidatedWorkbenchBundle>,
    pub(super) active_locale: String,
    pub(super) tokens: ThemeTokens,
    pub(super) fonts: ThemeFonts,
    pub(super) layout_direction: iris_api::LayoutDirection,
    pub(super) slot_scope: Option<String>,
    pub(super) render_viewport: Option<ViewportRenderer>,
}

impl WorkbenchRenderCtx {
    pub(super) fn from_workbench(
        shell: &WindowShell,
        wb: &ActiveCustomWorkbench,
        base_tokens: ThemeTokens,
        slot_scope: Option<String>,
        render_viewport: Option<ViewportRenderer>,
    ) -> Self {
        #[cfg(feature = "devtools")]
        let (devtools_dir, devtools_locale, devtools_theme) = (
            shell.mock_scenario.direction_override,
            shell.mock_scenario.locale_override.as_deref(),
            shell.mock_scenario.theme_override.as_deref(),
        );
        #[cfg(not(feature = "devtools"))]
        let (devtools_dir, devtools_locale, devtools_theme) = (
            None::<iris_api::LayoutDirection>,
            None::<&str>,
            None::<&str>,
        );
        let tokens = match devtools_theme {
            Some(theme_id) => ThemeTokens::resolve_scaled(theme_id, None, shell.settings().ui_size),
            None => base_tokens,
        };
        let active_locale = match devtools_locale {
            Some(tag) => wb
                .bundle
                .resolve_locale_tag(Some(tag), &[])
                .unwrap_or_else(|| tag.to_owned()),
            None => wb.active_locale.clone(),
        };
        let layout_direction = bidi::resolve_workbench_direction(
            devtools_dir,
            wb.spec.direction,
            shell.app.active_plugin_theme_direction(),
            &active_locale,
        );
        Self {
            plugin_id: wb.plugin_id.clone(),
            digest_hex: crate::assets::format_digest_hex(&wb.content_digest),
            pages: PageTarget::main(wb.workbench_instance_id),
            bundle: Arc::clone(&wb.bundle),
            active_locale,
            tokens,
            fonts: shell.effective_workbench_fonts(),
            layout_direction,
            slot_scope,
            render_viewport,
        }
    }

    fn with_direction(&self, direction: iris_api::LayoutDirection) -> Cow<'_, Self> {
        let mut ctx = Cow::Borrowed(self);
        if direction != self.layout_direction {
            ctx.to_mut().layout_direction = direction;
        }
        ctx
    }

    pub(super) fn in_slot(&self) -> bool {
        self.slot_scope.is_some()
    }

    /// Derives a child context for rendering a component slot view.
    /// Returns `None` if already inside a component slot, enforcing non-reentrant slot expansion.
    pub(super) fn enter_slot(
        &self,
        slot_id: &str,
        plugin_id: String,
        slot_view_id: &str,
        digest_hex: String,
        bundle: Arc<ValidatedWorkbenchBundle>,
    ) -> Option<Self> {
        if self.slot_scope.is_some() {
            return None;
        }
        let scope = format!("{slot_id}:{plugin_id}:{slot_view_id}");
        // A mounted component may offer different catalogs from its host.
        let active_locale = bundle
            .resolve_locale_tag(Some(&self.active_locale), &[])
            .unwrap_or_else(|| self.active_locale.clone());
        Some(Self {
            plugin_id,
            digest_hex,
            pages: PageTarget::main(self.pages.instance),
            bundle,
            active_locale,
            tokens: self.tokens,
            fonts: self.fonts.clone(),
            layout_direction: self.layout_direction,
            slot_scope: Some(scope),
            render_viewport: self.render_viewport,
        })
    }

    /// Allocates a collision-free GPUI element ID scoped by workbench instance and,
    /// when inside a component slot, by `(slot_id, plugin_id, slot_view_id)`.
    pub(super) fn element_id(&self, kind: &str, node_id: &str) -> SharedString {
        let instance = self.pages.instance.0;
        let scope = self.slot_scope.as_deref().unwrap_or("");
        let path = self.pages.path.as_deref().unwrap_or("");
        let page = self.pages.page_id.as_deref().unwrap_or("");
        format!("wb-{kind}-{instance}:{scope}:{path}:{page}:{node_id}").into()
    }

    /// Returns a slot-scoped button node ID so button press/release polarity can never
    /// cross between the host workbench and a mounted component slot with the same `id`.
    pub(super) fn scoped_node_id(&self, node_id: &str) -> String {
        let id = self.element_id("input", node_id);
        match &self.pages.mount {
            Some(mount) => format!("mount-{}/{id}", mount.generation),
            None => id.to_string(),
        }
    }
}

/// Resolves a declarative [`Color`] against host [`ThemeTokens`] or `#RRGGBB[AA]`.
pub(super) use super::plugin_ui::overlay::resolve_plugin_color as resolve_view_color;

/// Resolves a declarative [`Color`] scaled by `opacity` (`0.0..=1.0`).
pub(super) fn resolve_decor_color(color: &Color, opacity: f32, t: ThemeTokens) -> Rgba {
    super::plugin_ui::overlay::resolve_plugin_color_alpha(color, opacity, 1.0, t)
}

/// Single source of truth resolving displayed playback `(seconds, ratio)` across
/// active linear bar drag, radial dial drag/confirm hold, and live playback state.
pub(super) fn resolve_displayed_playback(shell: &WindowShell, now: Instant) -> (f64, f64) {
    #[cfg(feature = "devtools")]
    if let Some(mock) = shell.mock_scenario.playback.as_ref() {
        return (mock.clamped_pos(), mock.ratio());
    }
    let view = shell.playback_view();
    let st = view.state();
    let media_gen = shell.plugins().generation().media;
    if let Some(wb) = shell.app.active_custom_workbench() {
        wb.displayed_position(st.time_pos, st.duration, media_gen, now)
    } else if view.is_loaded()
        && !st.is_live
        && st.duration.is_finite()
        && st.duration > 0.0
        && st.time_pos.is_finite()
    {
        let pos = st.time_pos.clamp(0.0, st.duration);
        (pos, (pos / st.duration).clamp(0.0, 1.0))
    } else {
        (0.0, 0.0)
    }
}

struct PlaybackScalarSample {
    pos: (f64, f64, f64),
    dur: Option<f64>,
    paused: bool,
    buffering: bool,
    seekable: bool,
    vol: f64,
    muted: bool,
}

fn format_playback_scalar_binding(
    loc: iris_core::locale::UiLocale,
    binding: ViewBinding,
    format: Option<TextFormat>,
    s: PlaybackScalarSample,
) -> Option<String> {
    Some(match binding {
        ViewBinding::PlaybackPosition => {
            let fmt = format.unwrap_or(TextFormat::Time);
            let val = match fmt {
                TextFormat::Time | TextFormat::Plain => s.pos.0,
                TextFormat::Percent => s.pos.1,
                TextFormat::Speed => s.pos.2,
            };
            format_workbench_numeric_binding(fmt, val)
        }
        ViewBinding::PlaybackDuration => {
            format_workbench_numeric_binding(format.unwrap_or(TextFormat::Time), s.dur?)
        }
        ViewBinding::PlaybackPaused => loc
            .pick(
                if s.paused { "已暂停" } else { "播放中" },
                if s.paused { "Paused" } else { "Playing" },
            )
            .to_owned(),
        ViewBinding::PlaybackBuffering => loc
            .pick(
                if s.buffering {
                    "缓冲中"
                } else {
                    "已就绪"
                },
                if s.buffering { "Buffering" } else { "Ready" },
            )
            .to_owned(),
        ViewBinding::PlaybackSeekable => loc
            .pick(
                if s.seekable {
                    "可定位"
                } else {
                    "不可定位"
                },
                if s.seekable {
                    "Seekable"
                } else {
                    "Not seekable"
                },
            )
            .to_owned(),
        ViewBinding::PlaybackVolume => {
            // Host volume is already in percentage points and can exceed 100.
            if format == Some(TextFormat::Plain) {
                format_workbench_numeric_binding(TextFormat::Plain, s.vol)
            } else {
                format!("{:.0}%", s.vol)
            }
        }
        ViewBinding::PlaybackMuted => loc
            .pick(
                if s.muted { "已静音" } else { "未静音" },
                if s.muted { "Muted" } else { "Unmuted" },
            )
            .to_owned(),
        _ => return None,
    })
}

/// Resolve only the binding declared by this node. A locale placeholder must
/// not grant access to other values omitted from the bundle's consent scope.
fn workbench_binding(
    shell: &WindowShell,
    pages: &PageTarget,
    item: Option<&ItemBindContext>,
    binding: ViewBinding,
    format: Option<TextFormat>,
) -> Option<String> {
    use super::strings::settings::media::on_eof_label;

    let view = shell.playback_view();
    let st = view.state();
    let loc = shell.ui_locale();
    #[cfg(feature = "devtools")]
    if let Some(mock) = shell.mock_scenario.playback.as_ref() {
        let mocked = match binding {
            ViewBinding::MediaTitle => Some(mock.title.clone()),
            ViewBinding::LyricsCurrentLine => Some(mock.subtitle_line.clone()),
            _ => format_playback_scalar_binding(
                loc,
                binding,
                format,
                PlaybackScalarSample {
                    pos: (mock.clamped_pos(), mock.ratio(), mock.speed),
                    dur: (!mock.is_live && mock.duration > 0.0).then_some(mock.duration),
                    paused: mock.paused,
                    buffering: mock.buffering,
                    seekable: !mock.is_live && mock.duration > 0.0,
                    vol: mock.volume,
                    muted: mock.muted,
                },
            ),
        };
        if let Some(val) = mocked {
            return Some(val);
        }
    }
    let value = match binding {
        ViewBinding::MediaTitle => view
            .current_title()
            .map(str::to_owned)
            .or_else(|| {
                view.current()?
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| loc.pick("未打开媒体", "No Media").to_owned()),
        ViewBinding::LyricsCurrentLine => view.current_sub_text().unwrap_or("").to_owned(),
        ViewBinding::ItemName => item?.item_name.to_string(),
        ViewBinding::SelectionThumbnail => return None,
        ViewBinding::ItemSubtitle
        | ViewBinding::ItemBadge
        | ViewBinding::ItemDescription
        | ViewBinding::SelectionName
        | ViewBinding::SelectionSubtitle
        | ViewBinding::SelectionBadge
        | ViewBinding::SelectionDescription => {
            let (_, row) = pages.row(shell, item.filter(|_| binding.is_item_scoped()))?;
            let e = &row.entry;
            match binding {
                ViewBinding::SelectionName => e.name.clone(),
                ViewBinding::ItemSubtitle | ViewBinding::SelectionSubtitle => e.subtitle.clone()?,
                ViewBinding::ItemBadge | ViewBinding::SelectionBadge => e.badge.clone()?,
                _ => e.description.clone()?,
            }
        }
        ViewBinding::ItemCreator
        | ViewBinding::ItemCollection
        | ViewBinding::ItemUnavailableReason => {
            let (_, row) = pages.row(shell, Some(item?))?;
            let details = row.entry.details.as_ref()?;
            match binding {
                ViewBinding::ItemCreator => details.creator.clone()?,
                ViewBinding::ItemCollection => details.collection.clone()?,
                _ => details.unavailable_reason.clone()?,
            }
        }
        ViewBinding::GroupProgress => shell.plugins().playback_group_progress()?.to_string(),
        ViewBinding::PlaybackList
        | ViewBinding::MediaCover
        | ViewBinding::AudioLevels
        | ViewBinding::AudioSpectrum
        | ViewBinding::TimedText
        | ViewBinding::MediaSources
        | ViewBinding::SourceEntries
        | ViewBinding::ItemThumbnail => return None,
        ViewBinding::AudioCodec
        | ViewBinding::AudioSampleRate
        | ViewBinding::AudioChannels
        | ViewBinding::AudioBitDepth
        | ViewBinding::AudioFormat
        | ViewBinding::AudioBitrate => {
            if !shell.workbench_media_ready() {
                return None;
            }
            let p = &st.audio_parameters;
            match binding {
                ViewBinding::AudioCodec => p.codec.clone()?,
                ViewBinding::AudioSampleRate => format!("{} Hz", p.sample_rate?),
                ViewBinding::AudioChannels => p
                    .channels
                    .clone()
                    .or_else(|| p.channel_count.map(|n| format!("{n} ch")))?,
                ViewBinding::AudioFormat => p.format.clone()?,
                ViewBinding::AudioBitDepth => format!("{} bit", p.bit_depth?),
                _ => format!("{} kb/s", p.bitrate? / 1000),
            }
        }
        ViewBinding::MediaCreator | ViewBinding::MediaCollection => {
            if shell.settings().privacy_mode || !shell.workbench_media_ready() {
                return None;
            }
            let details = shell.plugins().active_stream_meta()?.details.as_ref()?;
            if binding == ViewBinding::MediaCreator {
                details.creator.clone()?
            } else {
                details.collection.clone()?
            }
        }
        ViewBinding::PlaybackVariant => {
            if !shell.workbench_media_ready() {
                return None;
            }
            let meta = shell.plugins().active_stream_meta()?;
            meta.variants[meta.reported_variant_index()?].label.clone()
        }
        ViewBinding::PlaybackPosition
        | ViewBinding::PlaybackDuration
        | ViewBinding::PlaybackPaused
        | ViewBinding::PlaybackBuffering
        | ViewBinding::PlaybackSeekable
        | ViewBinding::PlaybackVolume
        | ViewBinding::PlaybackMuted => {
            if binding != ViewBinding::PlaybackPosition && !shell.workbench_media_ready() {
                return None;
            }
            let (secs, ratio) = resolve_displayed_playback(shell, Instant::now());
            return format_playback_scalar_binding(
                loc,
                binding,
                format,
                PlaybackScalarSample {
                    pos: (secs, ratio, st.speed),
                    dur: (!st.is_live && st.duration.is_finite() && st.duration > 0.0)
                        .then_some(st.duration),
                    paused: st.paused,
                    buffering: st.buffering,
                    seekable: shell.workbench_seekable(),
                    vol: shell.displayed_workbench_volume(),
                    muted: st.muted,
                },
            );
        }
        ViewBinding::PlaybackMode => {
            if !shell.workbench_media_ready() || st.is_live {
                return None;
            }
            on_eof_label(loc, shell.app.effective_playback_mode()).to_owned()
        }
    };
    Some(value)
}

pub(super) fn resolve_localized_text(
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    spec: &TextSpec,
    item: Option<&ItemBindContext>,
    format: Option<TextFormat>,
) -> String {
    let value = spec
        .bind
        .and_then(|binding| workbench_binding(shell, &rctx.pages, item, binding, format));
    resolve_workbench_text(&rctx.bundle, &rctx.active_locale, spec, value)
}

/// Resolves a button icon ID against the active workbench's scoped plugin asset lease first,
/// falling back cleanly to host icons (and switching `"play"` -> `"pause"` when playing).
pub(super) fn resolve_button_icon_uri(
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    icon_id: &str,
    action: ViewAction,
) -> Option<SharedString> {
    let view = shell.playback_view();
    let st = view.state();
    let effective_id = if action == ViewAction::TogglePlayback
        && icon_id == "play"
        && view.is_loaded()
        && !st.paused
    {
        "pause"
    } else {
        icon_id
    };
    let lookup_plugin_icon = |key: &str| -> Option<SharedString> {
        let lease = shell.workbench_assets.as_ref()?;
        let asset_path = if let Some(wb) = shell.app.active_custom_workbench()
            && wb.plugin_id == rctx.plugin_id
        {
            wb.spec.icons.get(key).map(String::as_str)
        } else {
            shell
                .plugins()
                .list()
                .iter()
                .find(|p| p.id == rctx.plugin_id)
                .and_then(|info| info.manifest.as_ref())
                .and_then(|m| m.workbench.as_ref())
                .and_then(|w| w.icons.get(key))
                .map(String::as_str)
        }?;
        lease.path(&rctx.digest_hex, asset_path)
    };
    if let Some(uri) = lookup_plugin_icon(effective_id) {
        return Some(uri);
    }
    if let Some(path) = crate::assets::custom_icon_path(effective_id) {
        return Some(path);
    }
    if effective_id != icon_id
        && let Some(uri) = lookup_plugin_icon(icon_id)
    {
        return Some(uri);
    }
    crate::assets::custom_icon_path(icon_id)
}

/// Resolves a `SvgDecor` asset path strictly through the current window's scoped asset lease.
pub(super) fn resolve_decor_svg_uri(
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    asset_path: &str,
) -> Option<SharedString> {
    shell
        .workbench_assets
        .as_ref()
        .and_then(|lease| lease.path(&rctx.digest_hex, asset_path))
}

/// Stable target of the painted control, shared by all input paths.
fn button_target(
    shell: &WindowShell,
    pages: &PageTarget,
    node_id: &str,
    action: ViewAction,
    target: Option<&str>,
    item: Option<&ItemBindContext>,
) -> ButtonMeaning {
    let mut entry = None;
    let semantic_token = match action {
        ViewAction::InvokeComponentCommand => format!(
            "{:?}",
            target.and_then(|name| pages.component_input(shell, name))
        ),
        ViewAction::TogglePlayback
        | ViewAction::ToggleMute
        | ViewAction::CyclePlaybackMode
        | ViewAction::ToggleFullscreen
        | ViewAction::ChooseSubtitle => String::new(),
        ViewAction::OpenPrevious
        | ViewAction::OpenNext
        | ViewAction::QueueNext
        | ViewAction::ReplaceQueue => {
            if action == ViewAction::QueueNext {
                entry = pages.entry_target(shell, item);
            }
            let queue = shell.catalog().queue().revision();
            let playlist = shell.plugins().playlist_revision();
            // Replace acts on the whole visit. A single-row operation already
            // carries its visit and generation in the typed entry target.
            if action == ViewAction::ReplaceQueue
                && let Some(visit) = pages.visit(shell)
            {
                format!(
                    "{queue}:{playlist}:{}:{}",
                    visit.visit_id,
                    visit.page_generation()
                )
            } else {
                format!("{queue}:{playlist}")
            }
        }
        ViewAction::ChoosePlaybackMode
        | ViewAction::ChooseVariant
        | ViewAction::RetryStream
        | ViewAction::CancelGroup => action.as_str().to_owned(),
        ViewAction::BrowseSource => item.map(ItemBindContext::stable_key).unwrap_or_default(),
        ViewAction::OpenEntry
        | ViewAction::PlayEntry
        | ViewAction::ResumeEntry
        | ViewAction::PlayFromBeginning
        | ViewAction::PlayGroup
        | ViewAction::RunEntryAction
        | ViewAction::EntryActions => {
            entry = pages.entry_target(shell, item);
            action.as_str().to_owned()
        }
        ViewAction::TranslateTrack => {
            let tracks = shell.playback().readable_subtitle_tracks();
            let translators = shell.plugins().window().subtitle_translators();
            let track_sig = tracks
                .iter()
                .find(|t| t.track.selected)
                .map(|t| format!("{}:{}", t.track.id, t.content_revision))
                .unwrap_or_else(|| "none".to_owned());
            format!("translate:{track_sig}:{}", translators.len())
        }
        ViewAction::OpenAuxiliary => format!("aux:{}", target.unwrap_or("")),
        ViewAction::NavigateBack => {
            let cur = pages
                .current(shell, |entry| entry.page_id.clone())
                .unwrap_or_default();
            format!("back:{cur}")
        }
        ViewAction::NavigateTo => format!("nav:{}", target.unwrap_or("")),
        ViewAction::SeekAbsolute | ViewAction::SetVolume => action.as_str().to_owned(),
    };
    // Re-rendering can replace the mouse-up handler between press and release.
    // A different media generation, retry or collection cannot inherit a press.
    let semantic_token = match button_scope(shell, action) {
        Some(media) => format!("{}:{semantic_token}", media.0),
        None => semantic_token,
    };
    ButtonMeaning {
        node_id: node_id.to_owned(),
        action,
        target: target.map(str::to_owned),
        entry,
        semantic_token,
    }
}

// A second click can arrive after the player changed but before the next
// paint. Only a polarity change *during* the gesture cancels that click.
fn pointer_meaning(shell: &WindowShell, target: &ButtonMeaning) -> ButtonMeaning {
    let mut meaning = target.clone();
    let view = shell.playback_view();
    let state = view.state();
    let token = &mut meaning.semantic_token;
    match target.action {
        ViewAction::TogglePlayback => token.push_str(if view.is_loaded() && !state.paused {
            "pause"
        } else {
            "play"
        }),
        ViewAction::ToggleMute => token.push_str(if state.muted { "unmute" } else { "mute" }),
        ViewAction::CyclePlaybackMode => {
            token.push_str(&format!("{:?}", shell.app.effective_playback_mode()))
        }
        ViewAction::ToggleFullscreen => token.push_str(if shell.is_fullscreen() {
            "exit"
        } else {
            "enter"
        }),
        ViewAction::ChooseSubtitle => token.push_str(if state.subs_visible {
            "visible"
        } else {
            "hidden"
        }),
        _ => {}
    }
    meaning
}

fn button_scope(shell: &WindowShell, action: ViewAction) -> Option<Id> {
    match action {
        ViewAction::TogglePlayback
        | ViewAction::OpenPrevious
        | ViewAction::OpenNext
        | ViewAction::ToggleMute
        | ViewAction::ChooseVariant
        | ViewAction::ChoosePlaybackMode
        | ViewAction::CyclePlaybackMode => Some(shell.plugins().generation().media),
        ViewAction::CancelGroup => shell.plugins().playback_group_view(),
        ViewAction::RetryStream => shell.plugins().retry_stream_request(),
        _ => None,
    }
}

impl WindowShell {
    fn workbench_button_enabled(&self, action: ViewAction) -> bool {
        match action {
            ViewAction::TogglePlayback => self.workbench_media_ready() || self.photo_animated(),
            ViewAction::OpenPrevious => self.workbench_media_ready() && self.app.can_step_media(-1),
            ViewAction::OpenNext => self.workbench_media_ready() && self.app.can_step_media(1),
            ViewAction::ToggleMute => self.workbench_media_ready(),
            ViewAction::ChooseVariant => {
                self.workbench_media_ready() && self.app.switchable_stream().is_some()
            }
            ViewAction::RetryStream => self.plugins().can_retry_stream(),
            ViewAction::CancelGroup => self.plugins().playback_group_progress().is_some(),
            ViewAction::ChoosePlaybackMode | ViewAction::CyclePlaybackMode => {
                self.workbench_media_ready() && !self.playback_view().state().is_live
            }
            ViewAction::SetVolume | ViewAction::SeekAbsolute => false,
            _ => true,
        }
    }
}

/// Shared declarative button interaction metadata for both Canvas and Flow workbench buttons.
pub(super) struct WorkbenchButtonSpec<'a> {
    pub(super) node_id: &'a str,
    pub(super) action: ViewAction,
    pub(super) target: Option<&'a str>,
    pub(super) item: Option<&'a ItemBindContext>,
}

/// Pointer, keyboard and AccessKit use the same painted target and page.
struct WorkbenchButton {
    painted: ButtonMeaning,
    pages: PageTarget,
    item: Option<ItemBindContext>,
}

impl WorkbenchButton {
    fn activate(
        &self,
        shell: &mut WindowShell,
        window: &mut Window,
        cx: &mut Context<WindowShell>,
    ) {
        let action = self.painted.action;
        let target = self.painted.target.as_deref();
        let item = self.item.as_ref();
        // A page can change before repaint while the old handler is installed.
        if self.painted
            == button_target(
                shell,
                &self.pages,
                &self.painted.node_id,
                action,
                target,
                item,
            )
        {
            shell.execute_workbench_action(&self.pages, action, target, item, window, cx);
        }
    }
}

/// Wires focus, AccessKit activation, polarity-checked press/release, and keyboard (`Enter`/`Space`)
/// handlers consistently across Canvas and Flow custom-workbench buttons.
pub(super) fn bind_workbench_button_interactions<F>(
    btn: gpui::Stateful<gpui::Div>,
    model: &Entity<WindowShell>,
    cx: &App,
    rctx: &WorkbenchRenderCtx,
    spec: WorkbenchButtonSpec<'_>,
    hit_test: F,
) -> gpui::Stateful<gpui::Div>
where
    F: Fn(Point<Pixels>) -> bool + Clone + 'static,
{
    let shell = model.read(cx);
    let action = spec.action;
    if !shell.workbench_button_enabled(action) {
        return btn.opacity(0.5);
    }
    let t = rctx.tokens;
    let wb_id = rctx.pages.instance;
    let pages = rctx.pages.clone();
    let button = Rc::new(WorkbenchButton {
        painted: button_target(
            shell,
            &pages,
            &rctx.scoped_node_id(spec.node_id),
            action,
            spec.target,
            spec.item,
        ),
        pages,
        item: spec.item.cloned(),
    });
    let btn = if let Some(item) = spec.item
        && let Some(row) = &shell.workbench_ui.catalog_focus
        && item.visit_id == Some(row.visit)
        && item.entry_key.as_ref() == Some(&row.key)
        && action.is_page_navigation()
    {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        row.position.set(
            shell
                .plugins()
                .live_catalog_visit(row.visit)
                .and_then(|v| v.entry_index(&row.key)),
        );
        btn.track_focus(&row.handle)
    } else {
        btn
    };
    let down = button.clone();
    let up = button.clone();
    let a11y = button.clone();
    let hit_down = hit_test.clone();
    let hit_up = hit_test;
    let weak_a11y = model.downgrade();

    btn.cursor_pointer()
        .focusable()
        .tab_stop(true)
        .key_context("WorkbenchButton")
        .focus_visible(|s| s.border_1().border_color(t.accent))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let _ = weak_a11y.update(cx, |shell, cx| a11y.activate(shell, window, cx));
        })
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseDownEvent, _, cx| {
                if shell.has_active_modal()
                    || !hit_down(ev.position)
                    || !shell.workbench_button_enabled(action)
                {
                    return;
                }
                let meaning = pointer_meaning(shell, &down.painted);
                if let Some(wb) = shell.app.active_custom_workbench_mut()
                    && wb.workbench_instance_id == wb_id
                {
                    wb.button.press(meaning);
                    shell.notify_ui(cx);
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseUpEvent, window, cx| {
                let inside = hit_up(ev.position);
                let meaning = pointer_meaning(shell, &up.painted);
                let outcome = shell
                    .app
                    .active_custom_workbench_mut()
                    .filter(|wb| wb.workbench_instance_id == wb_id)
                    .map(|wb| wb.button.release(&meaning, inside))
                    .unwrap_or(ButtonReleaseOutcome::Idle);
                if let ButtonReleaseOutcome::Execute(_) = outcome {
                    cx.stop_propagation();
                    up.activate(shell, window, cx);
                }
            }),
        )
        .on_key_down(model_listener(
            model,
            move |shell, ev: &KeyDownEvent, window, cx| {
                if shell.has_active_modal() {
                    return;
                }
                let mods = ev.keystroke.modifiers;
                if mods.alt || mods.control || mods.platform {
                    return;
                }
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    if ev.is_held {
                        return;
                    }
                    button.activate(shell, window, cx);
                }
            },
        ))
}

impl WindowShell {
    /// The picker also depends on the current panel set. Repaint it when a
    /// provider appears or disappears, including while playback is paused.
    pub(in crate::ui) fn workbench_content_panel_visible(&self) -> bool {
        self.app
            .active_custom_workbench()
            .is_some_and(|wb| wb.pages.content_panel_visible())
    }

    fn content_provider_available(&self, (instance, pid, owner): &ContentProvider) -> bool {
        self.app.active_custom_workbench().is_some_and(|wb| {
            wb.workbench_instance_id == *instance && wb.pages.content_panel_visible()
        }) && self.plugins().window().content_owner(pid).as_ref() == Some(owner)
            && self.visible_sidebar_panels().any(|(p, _, _)| p == pid)
    }

    fn selected_content_provider(&self) -> Option<&ContentProvider> {
        self.workbench_ui
            .content_provider
            .as_ref()
            .filter(|p| self.content_provider_available(p))
    }

    pub(in crate::ui) fn workbench_content_provider(&self) -> Option<&str> {
        self.selected_content_provider()
            .map(|(_, pid, _)| pid.as_str())
    }

    pub(in crate::ui) fn workbench_content_visible(&self, pid: &str) -> bool {
        self.workbench_content_provider() == Some(pid)
    }
}

/// Finds the declared canvas size enclosing `region_id`, defaulting to `[240.0, 240.0]`.
fn find_region_canvas_size(
    node: &ViewNode,
    region_id: &str,
    current_canvas: [f32; 2],
) -> Option<[f32; 2]> {
    match node {
        ViewNode::Canvas { size, children, .. } => children
            .iter()
            .find_map(|c| find_region_canvas_size(c, region_id, *size)),
        ViewNode::Flow { children, .. } | ViewNode::Pages { children, .. } => children
            .iter()
            .find_map(|c| find_region_canvas_size(c, region_id, current_canvas)),
        ViewNode::Region { id, .. } if id == region_id => Some(current_canvas),
        _ => None,
    }
}

/// Renders the active custom declarative workbench inside `IrisWindow`'s main content area.
pub(in crate::ui) fn render_custom_workbench(
    model: &Entity<WindowShell>,
    render_viewport: ViewportRenderer,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let base_tokens = ThemeTokens::of(cx);
    let (rctx, has_visible_viewport, needs_region_sync, mock_viewport) = {
        let m = model.read(cx);
        let Some(wb) = m.app.active_custom_workbench() else {
            return div().flex_1().size_full().into_any_element();
        };
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            m.workbench_ui.arc_geometry.set(None);
            m.workbench_ui.page_scroll.borrow_mut().take();
            if let Some(row) = &m.workbench_ui.catalog_focus {
                row.position.set(None);
            }
        }
        #[cfg(feature = "devtools")]
        let devtools_vp = m.mock_scenario.viewport_size_override;
        #[cfg(not(feature = "devtools"))]
        let devtools_vp = None::<[f32; 2]>;

        let rctx =
            WorkbenchRenderCtx::from_workbench(m, wb, base_tokens, None, Some(render_viewport));
        (
            rctx,
            wb.pages.viewport_visible_in(""),
            m.pending_region_sync(wb).map(|stamp| stamp.instance),
            devtools_vp,
        )
    };
    let t = rctx.tokens;

    // Hide/show the window's single native VideoSurface WITHOUT unloading media when switching
    // between non-player and player pages. Only mutate when visibility actually flips.
    let want_hidden = !has_visible_viewport;
    if model.read(cx).active().is_hidden_for_workbench() != want_hidden {
        model.update(cx, |shell, _| {
            shell.active_mut().set_hidden_for_workbench(want_hidden);
        });
    }

    // Request Wasm decorative region updates on demand (ZERO per-frame Wasm calls!).
    if let Some(instance) = needs_region_sync {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.request_workbench_regions(instance, cx);
            });
        });
    }

    let vp = window.viewport_size();
    let titlebar_h =
        if model.read(cx).shell_presentation().titlebar == super::chrome::TitlebarState::Docked {
            f32::from(t.titlebar_h)
        } else {
            0.0
        };
    let window_w = f32::from(vp.width).max(1.0);
    let shell = model.read(cx);
    let player_h = (f32::from(t.control_h_md) + 12.).max(42.);
    let player = shell
        .hidden_playback_page()
        .map(|_| layout::now_playing(model, shell, t, player_h, window_w));
    let header = (titlebar_h == 0.)
        .then(|| render_workbench_header(model, cx))
        .flatten()
        .map(|controls| {
            div()
                .flex()
                .w_full()
                .flex_none()
                .h(t.titlebar_h)
                .bg(t.window_bg)
                .border_b_1()
                .border_color(t.line)
                .child(controls)
        });
    let header_h = if header.is_some() {
        f32::from(t.titlebar_h)
    } else {
        0.
    };
    let window_h = (f32::from(vp.height)
        - titlebar_h
        - header_h
        - if player.is_some() { player_h } else { 0. })
    .max(1.0);
    let (allocated_w, allocated_h) = match mock_viewport {
        Some([mw, mh]) => (mw.min(window_w).max(1.0), mh.min(window_h).max(1.0)),
        None => (window_w, window_h),
    };

    let content = match &rctx.bundle.main_view {
        Some(doc) => layout::render_view_node(
            &layout::LayoutNodeCtx::root(model, &rctx, allocated_w, allocated_h),
            &doc.root,
            window,
            cx,
        ),
        None => layout::render_empty_workbench_fallback(model, t, cx),
    };
    let content = if let Some([_, _]) = mock_viewport {
        div()
            .flex_1()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(base_tokens.window_bg)
            .child(
                div()
                    .w(px(allocated_w))
                    .h(px(allocated_h))
                    .overflow_hidden()
                    .border_1()
                    .border_color(t.accent)
                    .bg(t.window_bg)
                    .flex()
                    .flex_col()
                    .child(content),
            )
            .into_any_element()
    } else {
        content
    };

    let undo = workbench_queue_undo(
        super::sidebar::playlist::queue_undo_bar(model, base_tokens, cx),
        player.as_ref().map(|_| player_h),
        base_tokens,
    );
    div()
        .id("custom-workbench-root")
        .relative()
        .font_family(rctx.fonts.ui.clone())
        // A focused range is a sibling of the viewport, not its descendant.
        // Put playback bindings on their common ancestor. Focused controls
        // still consume their own keys before workspace actions.
        .key_context(model.read(cx).surface_key_context(window))
        .when(!has_visible_viewport, |root| {
            root.child(
                div()
                    .absolute()
                    .size(px(0.))
                    .track_focus(&model.read(cx).focus),
            )
        })
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .children(header)
        .child(content)
        .children(player)
        .children(undo)
        .into_any_element()
}

// The undo action belongs to the host and stays outside the plugin's scroll
// and viewport clips. No player or active sidebar is required.
fn workbench_queue_undo(
    bar: Option<gpui::Div>,
    now_playing_height: Option<f32>,
    t: ThemeTokens,
) -> Option<gpui::Div> {
    let bar = bar?;
    Some(
        div()
            .absolute()
            .left(px(12.))
            .right(px(12.))
            .bottom(px(12. + now_playing_height.unwrap_or_default()))
            .flex()
            .justify_center()
            .child(bar.occlude().border_1().border_color(t.line_strong)),
    )
}

#[test]
fn workbench_undo_is_visible_with_or_without_the_playback_strip() {
    let t = ThemeTokens::default();
    assert!(workbench_queue_undo(None, None, t).is_none());
    for (strip, offset) in [(None, 12.), (Some(48.), 60.)] {
        let mut layer = workbench_queue_undo(Some(div()), strip, t).unwrap();
        assert_eq!(layer.style().position, Some(gpui::Position::Absolute));
        assert_eq!(layer.style().inset.bottom, Some(px(offset).into()));
    }
}

impl WindowShell {
    fn pending_region_sync(&self, wb: &ActiveCustomWorkbench) -> Option<RegionStamp> {
        if wb.bundle.derived_scope.region_ids.is_empty() {
            return None;
        }
        let plugin = self
            .plugins()
            .list()
            .iter()
            .find(|p| p.id == wb.plugin_id)?;
        plugin.manifest.as_ref()?.entry.as_ref()?;
        let st = self.playback_view().state();
        let dur_ms = if st.duration.is_finite() && st.duration > 0.0 {
            (st.duration * 1000.0).round() as u64
        } else {
            0
        };
        let stamp = RegionStamp {
            instance: wb.workbench_instance_id,
            media: self.plugins().generation().media,
            duration_ms: dur_ms,
            chapters: if plugin.has_capability(iris_api::v2::Capability::ReadChapters) {
                Arc::clone(&st.chapters)
            } else {
                Arc::default()
            },
        };
        (self.workbench_ui.last_region_sync.as_ref() != Some(&stamp)
            && self
                .workbench_ui
                .region_retry
                .as_ref()
                .is_none_or(|(key, count, time)| {
                    key != &stamp || (*count < 4 && Instant::now() >= *time)
                }))
        .then_some(stamp)
    }

    fn request_workbench_regions(&mut self, instance: Id, cx: &mut Context<Self>) {
        // Geometry and playback can change before on_next_frame. Only mark
        // the current payload as sent, and never target a replacement workbench.
        let Some(wb) = self
            .app
            .active_custom_workbench()
            .filter(|w| w.workbench_instance_id == instance)
        else {
            return;
        };
        let Some(stamp) = self.pending_region_sync(wb) else {
            return;
        };
        let plugin_id = wb.plugin_id.clone();
        let bundle = Arc::clone(&wb.bundle);
        let duration = self.playback_view().state().duration;
        let duration = if duration.is_finite() {
            duration.max(0.)
        } else {
            0.
        };
        let chapters = iris_app::PluginController::api_chapters(&stamp.chapters);
        let mut accepted = true;
        for region_id in &bundle.derived_scope.region_ids {
            let Some(canvas_size) = bundle
                .main_view
                .as_ref()
                .and_then(|doc| find_region_canvas_size(&doc.root, region_id, [240.0, 240.0]))
            else {
                continue;
            };
            if matches!(
                self.app.request_workbench_region(
                    &plugin_id,
                    region_id,
                    canvas_size,
                    duration,
                    &chapters
                ),
                Err(iris_api::v2::ErrorCode::Backpressure)
            ) {
                accepted = false;
            }
        }
        if accepted {
            self.workbench_ui.last_region_sync = Some(stamp);
            self.workbench_ui.region_retry = None;
            self.notify_ui(cx);
        } else {
            let attempt = self
                .workbench_ui
                .region_retry
                .as_ref()
                .filter(|(key, _, _)| key == &stamp)
                .map_or(1, |(_, n, _)| n.saturating_add(1));
            let delay = std::time::Duration::from_millis(100 * u64::from(attempt));
            self.workbench_ui.region_retry = Some((stamp, attempt, Instant::now() + delay));
            if attempt < 4 {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update(cx, |this, cx| this.notify_ui(cx));
                })
                .detach();
            }
        }
    }

    /// Cancels any active workbench dial/bar drag or pressed button with ZERO seeks.
    pub(in crate::ui) fn cancel_workbench_interactions(
        &mut self,
        reason: DialCancelReason,
        cx: &mut Context<Self>,
    ) -> bool {
        let had_vol_arc = self.workbench_ui.volume_arc.take().is_some();
        let changed = self
            .app
            .active_custom_workbench_mut()
            .is_some_and(|wb| wb.cancel_interactions(reason))
            || had_vol_arc;
        if changed {
            self.notify_ui(cx);
        }
        changed
    }

    /// Commits a single verified `seek_absolute` from dial drag release, bar release, or discrete step.
    pub(in crate::ui) fn commit_workbench_seek(&mut self, seconds: f64, cx: &mut Context<Self>) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.workbench_ui.seek_dispatches += 1;
        }
        let out = self.app.seek_absolute(seconds);
        if out.error.is_some()
            && let Some(wb) = self.app.active_custom_workbench_mut()
        {
            wb.range.on_seek_error();
        }
        self.apply_playback_action(out, cx);
        self.notify_ui(cx);
    }

    fn workbench_media_ready(&self) -> bool {
        use iris_core::library::Kind;
        let view = self.playback_view();
        !self.media_load_pending()
            && view.is_loaded()
            && matches!(view.kind(), Some(Kind::Audio | Kind::Video))
    }

    pub(in crate::ui) fn workbench_seekable(&self) -> bool {
        let view = self.playback_view();
        let st = view.state();
        self.workbench_media_ready()
            && view.seekable() != Some(false)
            && !st.is_live
            && st.duration.is_finite()
            && st.duration > 0.0
    }

    fn workbench_range_scale(&self, action: ViewAction) -> Option<iris_app::RangeScale> {
        match action {
            ViewAction::SetVolume if self.workbench_media_ready() => {
                Some(iris_app::RangeScale::Volume(self.settings().max_volume()))
            }
            ViewAction::SeekAbsolute if self.workbench_seekable() => Some(
                iris_app::RangeScale::Seek(self.playback_view().state().duration),
            ),
            _ => None,
        }
    }

    fn displayed_workbench_volume(&self) -> f64 {
        let maximum = self.settings().max_volume();
        let media = self.plugins().generation().media;
        self.app
            .active_custom_workbench()
            .and_then(|wb| wb.range.volume_preview_ratio(media, maximum))
            .map(|ratio| super::volume::volume_from_bar_ratio(ratio, maximum))
            .unwrap_or_else(|| self.playback_view().state().volume.clamp(0.0, maximum))
    }

    fn accepts_range_input(&self, target: &RangeTarget) -> bool {
        !self.has_active_modal()
            && self
                .app
                .active_custom_workbench()
                .is_some_and(|wb| target.is_live(wb, self.plugins().generation().media))
    }

    fn adjust_workbench_range(
        &mut self,
        target: &RangeTarget,
        adjustment: iris_app::DialAdjustment,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_range_input(target)
            || self
                .app
                .active_custom_workbench()
                .is_some_and(|wb| wb.range.is_dragging())
        {
            return;
        }
        match self.workbench_range_scale(target.action) {
            Some(iris_app::RangeScale::Volume(maximum)) => {
                let current = self.playback_view().state().volume;
                if let Some(value) = adjustment.value(current, maximum)
                    && (value - current).abs() > 1e-6
                {
                    self.set_user_volume(value, cx);
                }
            }
            Some(iris_app::RangeScale::Seek(duration)) => {
                let pos = self.playback_view().state().time_pos;
                if let Some(wb) = self.app.active_custom_workbench_mut()
                    && let DialStepOutcome::SeekAbsolute(seconds) = wb.range.adjust_range(
                        &target.key,
                        adjustment,
                        pos,
                        duration,
                        true,
                        target.media,
                        Instant::now(),
                    )
                {
                    self.commit_workbench_seek(seconds, cx);
                }
            }
            None => {}
        }
    }

    pub(super) fn is_dragging_workbench_arc(&self, target: &RangeTarget) -> bool {
        if !self.accepts_range_input(target) {
            return false;
        }
        let Some(wb) = self.app.active_custom_workbench() else {
            return false;
        };
        let Some(drag) = wb.range.dragging() else {
            return false;
        };
        drag.target_id == target.key
            && (drag.is_arc()
                || (drag.is_bar() && self.workbench_ui.is_dragging_volume_arc(&target.key)))
    }

    pub(super) fn press_workbench_arc(
        &mut self,
        target: &RangeTarget,
        arc: iris_api::ArcSpec,
        hit_width: f32,
        point: [f32; 2],
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_range_input(target) {
            return;
        }
        let scale = self.workbench_range_scale(target.action);
        let st = self.playback_view().state();
        let (pos, vol) = (st.time_pos, st.volume);
        let mut volume_arc = self.workbench_ui.volume_arc.take();
        let started = self
            .app
            .active_custom_workbench_mut()
            .filter(|wb| wb.workbench_instance_id == target.pages.instance)
            .is_some_and(|wb| {
                press_arc_with_scale(
                    &mut wb.range,
                    &mut volume_arc,
                    &target.key,
                    arc,
                    hit_width,
                    point,
                    scale,
                    pos,
                    vol,
                    target.media,
                )
            });
        self.workbench_ui.volume_arc = volume_arc;
        if started {
            self.notify_ui(cx);
        }
    }

    pub(super) fn move_workbench_arc(
        &mut self,
        target: &RangeTarget,
        point: [f32; 2],
        cx: &mut Context<Self>,
    ) {
        let mut volume_arc = self.workbench_ui.volume_arc.take();
        let updated = self
            .app
            .active_custom_workbench_mut()
            .filter(|wb| wb.workbench_instance_id == target.pages.instance)
            .is_some_and(|wb| {
                move_arc_with_scale(&mut wb.range, &mut volume_arc, &target.key, point)
            });
        self.workbench_ui.volume_arc = volume_arc;
        if updated {
            self.notify_ui(cx);
        }
    }

    /// Completes a dial release after re-verifying live workbench instance & media generation.
    pub(super) fn release_workbench_dial(
        &mut self,
        target: &RangeTarget,
        release_point: Option<[f32; 2]>,
        cx: &mut Context<Self>,
    ) {
        let media_gen = self.plugins().generation().media;
        let scale = self
            .accepts_range_input(target)
            .then(|| self.workbench_range_scale(target.action))
            .flatten();
        let mut volume_arc = self.workbench_ui.volume_arc.take();
        let outcome = {
            let Some(wb) = self.app.active_custom_workbench_mut() else {
                self.workbench_ui.volume_arc = volume_arc;
                return;
            };
            if wb.workbench_instance_id != target.pages.instance {
                self.workbench_ui.volume_arc = volume_arc;
                return;
            }
            release_arc_with_scale(
                &mut wb.range,
                &mut volume_arc,
                media_gen,
                &target.key,
                release_point,
                scale,
                Instant::now(),
            )
        };
        self.workbench_ui.volume_arc = volume_arc;
        if let Some(outcome) = outcome {
            self.finish_workbench_range(outcome, cx);
        }
    }

    fn finish_workbench_range(&mut self, outcome: DialReleaseOutcome, cx: &mut Context<Self>) {
        match outcome {
            DialReleaseOutcome::SetVolumeRatio(ratio) => {
                let volume =
                    super::volume::volume_from_bar_ratio(ratio, self.settings().max_volume());
                self.set_user_volume(volume, cx);
            }
            DialReleaseOutcome::SeekAbsolute(target_secs) => {
                self.commit_workbench_seek(target_secs, cx);
            }
            DialReleaseOutcome::Cancelled | DialReleaseOutcome::Idle => {
                self.notify_ui(cx);
            }
        }
    }

    /// Executes a fixed host-owned declarative [`ViewAction`] triggered by direct user interaction.
    pub(super) fn execute_workbench_action(
        &mut self,
        pages: &PageTarget,
        action: ViewAction,
        target: Option<&str>,
        item: Option<&ItemBindContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        let Some(wb) = self.app.active_custom_workbench() else {
            return;
        };
        if pages.read(wb, |_| ()).is_none() || !self.workbench_button_enabled(action) {
            return;
        }
        match action {
            ViewAction::InvokeComponentCommand => {
                let Some(mount) = &pages.mount else {
                    return;
                };
                let (Some(key), Some(command)) = (&mount.component, target) else {
                    return;
                };
                let Some(input) = pages.component_input(self, command) else {
                    return;
                };
                if let Err(code) = self
                    .app
                    .invoke_component(mount.generation, key, command, input)
                {
                    self.show_error_toast(
                        iris_app::error_code_label(self.ui_locale(), code).to_owned(),
                        cx,
                    );
                }
                self.notify_ui(cx);
            }
            ViewAction::TogglePlayback => {
                self.dispatch_action_id("toggle_pause", window, cx);
            }
            ViewAction::OpenPrevious => {
                self.dispatch_action_id("open_prev", window, cx);
            }
            ViewAction::OpenNext => {
                self.dispatch_action_id("open_next", window, cx);
            }
            ViewAction::ToggleMute => {
                self.dispatch_action_id("toggle_mute", window, cx);
            }
            ViewAction::CyclePlaybackMode => {
                self.dispatch_action_id("cycle_playback_mode", window, cx);
            }
            ViewAction::ToggleFullscreen => {
                self.dispatch_action_id("toggle_fullscreen", window, cx);
            }
            ViewAction::OpenAuxiliary => {
                let Some(target_id) = target else {
                    return;
                };
                let Some(workbench_id) = self
                    .app
                    .active_custom_workbench()
                    .map(|wb| wb.workbench_instance_id)
                else {
                    return;
                };
                match self.app.open_auxiliary_window(target_id) {
                    AuxiliaryAction::OpenNew { target_id, .. }
                    | AuxiliaryAction::FocusExisting { target_id } => {
                        WindowManager::open_or_focus_auxiliary_window(
                            self.window_id,
                            workbench_id,
                            target_id,
                            cx,
                        );
                    }
                    AuxiliaryAction::BudgetExceeded { max_open } => {
                        let loc = self.ui_locale();
                        let msg = match loc {
                            iris_core::locale::UiLocale::ZhHans => {
                                format!("最多开 {max_open} 个小窗口，先关掉一个")
                            }
                            iris_core::locale::UiLocale::En => {
                                format!("Up to {max_open} windows can be open. Close one first.")
                            }
                        };
                        self.show_toast(msg, cx);
                    }
                    AuxiliaryAction::UnknownTarget | AuxiliaryAction::NoActiveWorkbench => {}
                }
            }
            ViewAction::BrowseSource => {
                let Some(it) = item else { return };
                let Some(installation) = it.source_installation_id.as_deref() else {
                    return;
                };
                pages.request(
                    self,
                    Nav::Browse {
                        plugin: &it.source_plugin_id,
                        source: &it.source_id,
                        installation,
                        fixed: it.visit_id,
                        destination: target.unwrap_or("catalog"),
                    },
                    Some(window),
                    cx,
                );
            }
            ViewAction::OpenEntry => {
                let Some(row) = pages.entry_target(self, item) else {
                    return;
                };
                pages.request(
                    self,
                    Nav::OpenEntry {
                        row: &row,
                        destination: target,
                    },
                    Some(window),
                    cx,
                );
            }
            ViewAction::ChooseVariant => self.toggle_popover(PopoverKind::Variants, window, cx),
            ViewAction::ChoosePlaybackMode => {
                self.toggle_popover(PopoverKind::PlaybackMode, window, cx)
            }
            ViewAction::RetryStream => {
                if let Some(out) = self.app.retry_stream(Instant::now()) {
                    self.apply_plugin_outcome(out, None, cx);
                    self.notify_ui(cx);
                }
            }
            ViewAction::CancelGroup => {
                if self.app.cancel_playback_group() {
                    self.notify_ui(cx);
                }
            }
            ViewAction::ReplaceQueue => {
                let Some(visit) = pages.visit(self).filter(|v| v.can_use_entries()) else {
                    return;
                };
                let visit_id = visit.visit_id;
                let revision = self.catalog().queue().revision();
                let (out, undo) = self.app.replace_queue_from_visit(visit_id, revision);
                if let Some(token) = undo {
                    self.clamp_playlist_focus();
                    self.schedule_queue_undo_expiry(token, cx);
                }
                self.apply_plugin_outcome(out, Some(window), cx);
                self.notify_ui(cx);
            }
            ViewAction::PlayEntry
            | ViewAction::ResumeEntry
            | ViewAction::PlayFromBeginning
            | ViewAction::PlayGroup
            | ViewAction::QueueNext => {
                let Some(visit) = pages.item_visit(self, item) else {
                    return;
                };
                if !visit.can_use_entries() {
                    return;
                }
                let Some(row_target) = pages.entry_target(self, item) else {
                    return;
                };
                let key = &row_target.key;
                if !visit
                    .find_entry(key)
                    .is_some_and(|row| row.entry.is_playable())
                {
                    return;
                }
                let visit_id = visit.visit_id;
                if action == ViewAction::QueueNext {
                    let out = self.app.queue_visit_entry(visit_id, key, true);
                    self.apply_plugin_outcome(out, None, cx);
                    self.notify_ui(cx);
                    return;
                }
                if !self
                    .workbench_ui
                    .admit_submission(&row_target, action, None, Instant::now())
                {
                    return;
                }
                if action == ViewAction::PlayGroup {
                    self.cancel_media_loads();
                    let out = self
                        .app
                        .begin_playback_group(visit_id, key, None, Instant::now());
                    self.apply_plugin_outcome(out, None, cx);
                    if let Some(dest) = target {
                        pages.request(
                            self,
                            Nav::ShowEntry {
                                row: &row_target,
                                destination: dest,
                            },
                            Some(window),
                            cx,
                        );
                    }
                    self.notify_ui(cx);
                    return;
                }
                use iris_api::v2::source::PlaybackStart;
                let start = match action {
                    ViewAction::ResumeEntry => Some(PlaybackStart::Resume),
                    ViewAction::PlayFromBeginning => Some(PlaybackStart::Beginning),
                    _ => None,
                };
                let Some(out) = self
                    .app
                    .resolve_visit_entry(&row_target, start, Instant::now())
                else {
                    return;
                };
                self.clear_media_load_ui();
                self.end_photo_peek(None, cx);
                if let Some(dest) = target {
                    pages.request(
                        self,
                        Nav::ShowEntry {
                            row: &row_target,
                            destination: dest,
                        },
                        Some(window),
                        cx,
                    );
                }
                self.apply_plugin_outcome(out, None, cx);
                self.notify_ui(cx);
            }
            ViewAction::RunEntryAction => {
                if let Some(menu) = self.entry_menu(pages, item)
                    && menu.plugin_id == wb.plugin_id
                    && let Some(choice) =
                        menu.choices.iter().find(|c| Some(c.id.as_str()) == target)
                    && self.workbench_ui.admit_submission(
                        &menu.target,
                        action,
                        Some(&choice.id),
                        Instant::now(),
                    )
                {
                    self.invoke_plugin_source_entry_action(
                        &menu.plugin_id,
                        &menu.target.key.source_id,
                        menu.folder_id,
                        &menu.target.key.entry_id,
                        &choice.id,
                        window,
                        cx,
                    );
                }
            }
            ViewAction::EntryActions => {
                let Some(menu) = self.entry_menu(pages, item) else {
                    return;
                };
                self.cancel_workbench_interactions(DialCancelReason::ModalOpened, cx);
                let focus = cx.focus_handle();
                self.workbench_ui.entry_menu = Some(EntryPopup {
                    session: self.trusted_modals.next_session(),
                    menu,
                    pages: pages.clone(),
                    item: item.cloned(),
                    anchor: window.mouse_position(),
                    scroll: ScrollHandle::new(),
                    focus: focus.clone(),
                });
                self.reconcile_input_focus(window, cx);
                focus.focus(window, cx);
                self.notify_ui(cx);
            }
            ViewAction::ChooseSubtitle => {
                self.toggle_popover(PopoverKind::Subtitles, window, cx);
            }
            ViewAction::TranslateTrack => {
                self.open_subtitle_transfer_prompt(window, cx);
            }
            ViewAction::NavigateBack => {
                pages.request(self, Nav::Back, Some(window), cx);
            }
            ViewAction::NavigateTo => {
                if let Some(dest) = target {
                    pages.request(self, Nav::Page(dest), Some(window), cx);
                }
            }
            ViewAction::SeekAbsolute | ViewAction::SetVolume => {}
        }
    }

    fn entry_menu(&self, pages: &PageTarget, item: Option<&ItemBindContext>) -> Option<EntryMenu> {
        let target = pages.entry_target(self, item)?;
        self.entry_menu_for(target.visit_id, target.key)
    }

    fn entry_action_digest(
        &self,
        visit: &CatalogVisit,
        row: &CatalogVisitEntry,
    ) -> Option<[u8; 32]> {
        let (installation, digest) = self.plugins().plugin_identity(&visit.plugin_id)?;
        (row.key.provider_installation_id == installation
            && visit.provider_installation_id == installation
            && row.key.source_id == visit.source_id
            && visit.can_use_entries()
            && !row.entry.actions.is_empty())
        .then_some(digest)
    }

    fn entry_menu_for(&self, visit_id: u64, key: CatalogEntryKey) -> Option<EntryMenu> {
        let wb = self.app.active_custom_workbench()?;
        let visit = self.plugins().live_catalog_visit(visit_id)?;
        let row = visit.find_entry(&key)?;
        let digest = self.entry_action_digest(visit, row)?;
        let entry = &row.entry;
        Some(EntryMenu {
            workbench_id: wb.workbench_instance_id,
            target: visit.entry_target(key),
            plugin_id: visit.plugin_id.clone(),
            digest,
            folder_id: visit.folder_id.clone(),
            name: entry.name.clone(),
            choices: entry.actions.clone(),
            selected: None,
        })
    }

    pub(in crate::ui) fn close_entry_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = self.workbench_ui.entry_menu.take() {
            if popup.focus.is_focused(window) {
                self.text_inputs.overlay_focus.focus(window, cx);
            }
            self.reconcile_input_focus(window, cx);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn confirm_entry_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.top_overlay_layer() != Some(super::state::ActiveOverlayLayer::WorkbenchEntryMenu) {
            return;
        }
        let Some(popup) = self
            .workbench_ui
            .entry_menu
            .as_ref()
            .filter(|p| p.menu.selected.is_some())
        else {
            return;
        };
        let menu = popup.menu.clone();
        let current = self.entry_menu(&popup.pages, popup.item.as_ref());
        self.close_entry_menu(window, cx);
        let Some(action) = menu.confirmed_action(current) else {
            self.show_toast(feedback::entry_changed(self.ui_locale()), cx);
            return;
        };
        if !self.workbench_ui.admit_submission(
            &menu.target,
            ViewAction::RunEntryAction,
            Some(action),
            Instant::now(),
        ) {
            return;
        }
        self.invoke_plugin_source_entry_action(
            &menu.plugin_id,
            &menu.target.key.source_id,
            menu.folder_id.clone(),
            &menu.target.key.entry_id,
            action,
            window,
            cx,
        );
    }

    // Only a single declared viewport page gives the host an unambiguous
    // destination. Activation and history navigation never start a load.
    fn hidden_playback_page(&self) -> Option<&str> {
        let wb = self.app.active_custom_workbench()?;
        self.playback_view().kind()?;
        wb.pages.hidden_viewport()
    }

    fn show_workbench_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hidden_playback_page().is_some()
            && let Some(wb) = self.app.active_custom_workbench()
        {
            PageTarget::main(wb.workbench_instance_id).request(
                self,
                Nav::RevealViewport,
                Some(window),
                cx,
            );
        }
    }

    pub(in crate::ui) fn reveal_local_workbench_media(&self, cx: &mut Context<Self>) {
        let Some(wb) = self.app.active_custom_workbench() else {
            return;
        };
        if !wb.bundle.derived_scope.has_viewport || wb.pages.is_empty() {
            return;
        }
        let instance = wb.workbench_instance_id;
        let generation = self.playback().load_generation();
        let handle = self.window_handle;
        let weak = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |shell, cx| {
                    if shell.playback().load_generation() == generation
                        && shell
                            .app
                            .active_custom_workbench()
                            .is_some_and(|wb| wb.workbench_instance_id == instance)
                    {
                        shell.show_workbench_playback(window, cx);
                    }
                });
            });
        });
    }

    fn workbench_page_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workbench_ui.catalog_picker = None;
        self.workbench_ui.catalog_focus = None;
        // The activating button disappears with its page. Keep shortcuts on
        // the live dispatch path and discard pointer state from the old page.
        self.cancel_workbench_interactions(DialCancelReason::TargetReplaced, cx);
        self.sync_view_timer(cx);
        self.focus_surface(window, cx);
    }

    /// Opens the host-owned trusted `"graphite"` subtitle transfer consent prompt.
    pub(in crate::ui) fn open_subtitle_transfer_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let mut routes = Vec::new();
        for (id, name, spec) in self.plugins().window().subtitle_translators() {
            let Some((installation_id, digest)) = self.plugins().plugin_identity(id) else {
                continue;
            };
            let mut offer = |destination| {
                routes.push(TranslationRoute {
                    plugin_id: id.to_owned(),
                    name: name.to_owned(),
                    installation_id: installation_id.to_owned(),
                    digest,
                    max_bytes: spec
                        .max_payload_bytes
                        .map_or(SUBTITLE_TRANSFER_MAX_BYTES, |n| n as usize)
                        .min(SUBTITLE_TRANSFER_MAX_BYTES),
                    mode: spec.mode,
                    destination,
                    disclosure: spec.disclosure.clone(),
                })
            };
            match spec.mode {
                SubtitleTransferMode::LocalOnly => offer(None),
                SubtitleTransferMode::HostMediated => {
                    for endpoint in &spec.endpoints {
                        offer(Some(endpoint.clone()));
                    }
                }
            }
        }
        if routes.is_empty() {
            self.show_toast(feedback::translator_unavailable(loc), cx);
            return;
        };
        let tracks = self.playback().readable_subtitle_tracks();
        let Some(selected) = tracks.iter().find(|t| t.track.selected).cloned() else {
            self.show_toast(feedback::select_subtitle(loc), cx);
            return;
        };
        if !selected.track.external
            || selected
                .track
                .external_path
                .as_deref()
                .is_none_or(str::is_empty)
        {
            self.show_toast(feedback::unsupported_subtitle(loc), cx);
            return;
        }
        let track_label = super::strings::chrome::track_name(loc, &selected.track);
        let source_lang =
            (!selected.track.lang.trim().is_empty()).then(|| selected.track.lang.trim().to_owned());
        let workbench_instance_id = self
            .app
            .active_custom_workbench()
            .map(|wb| wb.workbench_instance_id);

        let captured_generation = self.plugins().generation();
        self.cancel_workbench_interactions(DialCancelReason::ModalOpened, cx);
        self.trusted_modals.push(TrustedModal::SubtitleTransfer(
            SubtitleTransferPromptState {
                track: selected.track,
                track_label,
                track_revision: selected.content_revision,
                generation: captured_generation,
                source_lang,
                picker: None,
                target_lang: None,
                selected: (routes.len() == 1).then_some(0),
                routes,
                workbench_instance_id,
            },
        ));
        self.reconcile_input_focus(window, cx);
        self.notify_ui(cx);
    }

    fn subtitle_prompt_live(&self, prompt: &SubtitleTransferPromptState) -> bool {
        let Some(route) = prompt.route() else {
            return false;
        };
        self.plugins().generation().media == prompt.generation.media
            && self
                .app
                .active_custom_workbench()
                .map(|wb| wb.workbench_instance_id)
                == prompt.workbench_instance_id
            && self.plugins().plugin_identity(&route.plugin_id)
                == Some((route.installation_id.as_str(), route.digest))
            && self
                .plugins()
                .window()
                .subtitle_translators()
                .iter()
                .any(|(id, _, spec)| {
                    *id == route.plugin_id
                        && spec.mode == route.mode
                        && match &route.destination {
                            Some(endpoint) => spec.endpoints.contains(endpoint),
                            None => spec.mode == SubtitleTransferMode::LocalOnly,
                        }
                })
            && self
                .playback()
                .readable_subtitle_tracks()
                .iter()
                .any(|t| t.track == prompt.track && t.content_revision == prompt.track_revision)
    }

    /// Approves the pending subtitle transfer prompt and submits a single-use translation request.
    pub(in crate::ui) fn confirm_subtitle_transfer_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .trusted_modals
            .subtitle_transfer()
            .is_some_and(SubtitleTransferPromptState::can_submit)
        {
            return;
        }
        let Some(prompt) = self.trusted_modals.take_subtitle_transfer() else {
            return;
        };
        self.reconcile_input_focus(window, cx);
        let loc = self.ui_locale();
        self.notify_ui(cx);
        if !self.subtitle_prompt_live(&prompt) {
            self.show_toast(feedback::translation_changed(loc), cx);
            return;
        }
        // Do not reopen local files before consent or use a single mpv cue as a whole track.
        let task = cx.background_executor().spawn(async move {
            let content = read_subtitle_document(
                prompt.track.external_path.as_deref()?,
                prompt.route()?.max_bytes,
            )?;
            Some((prompt, content))
        });
        cx.spawn_in(window, async move |this, cx| {
            let loaded = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                let Some((prompt, (format, source_text))) = loaded else {
                    this.show_toast(feedback::subtitle_read_failed(loc), cx);
                    return;
                };
                if !this.subtitle_prompt_live(&prompt) {
                    this.show_toast(feedback::translation_cancelled(loc), cx);
                    return;
                }
                this.submit_subtitle_translation(prompt, format, source_text, cx);
            });
        })
        .detach();
    }

    fn submit_subtitle_translation(
        &mut self,
        prompt: SubtitleTransferPromptState,
        format: SubtitleFormat,
        source_text: String,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let (Some(route), Some(target_lang)) = (prompt.route(), prompt.target_lang) else {
            return;
        };
        let params = BeginSubtitleTranslationParams {
            plugin_id: route.plugin_id.clone(),
            session_id: Id(0),
            media_id: prompt.generation.media,
            generation: prompt.generation,
            track_id: prompt.track.id,
            track_revision: prompt.track_revision,
            source_lang: prompt.source_lang.clone(),
            target_lang: target_lang.to_owned(),
            format,
            source_text,
            approved_destination: route.destination.clone(),
            workbench_instance_id: prompt.workbench_instance_id,
        };
        match self
            .app
            .plugins_mut()
            .request_subtitle_translation(params, Instant::now())
        {
            Ok(Some(_grant)) => {
                self.show_toast(feedback::translation_submitted(loc), cx);
            }
            Ok(None) => {
                self.show_toast(feedback::activating_translator(loc), cx);
            }
            Err(code) => {
                let err_label = iris_app::i18n::error_code_label(loc, code);
                let msg = match (loc, code) {
                    (_, iris_api::v2::ErrorCode::Timeout) => loc
                        .pick(
                            "没翻译成，服务没有回应",
                            "Translation failed. The service didn’t respond.",
                        )
                        .to_owned(),
                    (iris_core::locale::UiLocale::ZhHans, _) => format!("没翻译成，{err_label}"),
                    (iris_core::locale::UiLocale::En, _) => {
                        format!("Translation failed. {err_label}")
                    }
                };
                self.show_error_toast(msg, cx);
            }
        }
        self.notify_ui(cx);
    }

    /// Cancels the pending subtitle transfer consent modal without sending any subtitle text.
    pub(in crate::ui) fn cancel_subtitle_transfer_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.trusted_modals.take_subtitle_transfer().is_some() {
            self.reconcile_input_focus(window, cx);
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
    }

    /// Triggers the host `OpenFile` picker from a workbench fallback bar.
    pub(super) fn trigger_workbench_open_local_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file(window, cx);
    }

    /// Triggers exit from the custom workbench from a workbench fallback bar.
    pub(super) fn trigger_workbench_exit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, window, cx);
    }
}

fn read_subtitle_document(source: &str, limit: usize) -> Option<(SubtitleFormat, String)> {
    use std::io::Read as _;
    use std::path::Path;
    let limit = limit.min(SUBTITLE_TRANSFER_MAX_BYTES);
    let text = if let Some(text) = source.strip_prefix("memory://") {
        if text.len() > limit {
            return None;
        }
        text.to_owned()
    } else {
        let path = Path::new(source);
        let ext = path.extension()?.to_str()?;
        if !path.is_absolute()
            || source.starts_with(r"\\")
            || source.starts_with("//")
            || !(ext.eq_ignore_ascii_case("vtt") || ext.eq_ignore_ascii_case("srt"))
            || !path.is_file()
        {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > limit as u64 {
            return None;
        }
        let mut text = String::new();
        file.take(limit as u64 + 1).read_to_string(&mut text).ok()?;
        if text.len() > limit {
            return None;
        }
        text
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if text.contains('\0') || !trimmed.contains("-->") {
        return None;
    }
    let format = if trimmed.starts_with("WEBVTT") {
        SubtitleFormat::WebVtt
    } else if trimmed.lines().next()?.trim().parse::<u32>().is_ok() {
        SubtitleFormat::SubRip
    } else {
        return None;
    };
    Some((format, text))
}

#[allow(clippy::too_many_arguments)]
fn press_arc_with_scale(
    range: &mut iris_app::WorkbenchRangeState,
    volume_arc: &mut Option<VolumeArcDrag>,
    target_id: &str,
    arc: iris_api::ArcSpec,
    hit_width: f32,
    point: [f32; 2],
    scale: Option<iris_app::RangeScale>,
    current_secs: f64,
    current_volume: f64,
    media_generation: Id,
) -> bool {
    match scale {
        Some(iris_app::RangeScale::Seek(duration)) => {
            *volume_arc = None;
            range.press_arc(
                target_id,
                arc,
                hit_width,
                point,
                current_secs,
                duration,
                true,
                media_generation,
            )
        }
        Some(iris_app::RangeScale::Volume(maximum)) => {
            if !arc.hit_test(point, hit_width) {
                return false;
            }
            let initial_ratio =
                super::volume::volume_to_bar_ratio(current_volume.clamp(0.0, maximum), maximum);
            let sample = arc.sample_drag(point, initial_ratio, None);
            let started = range.press_bar(
                target_id,
                sample.ratio,
                Some(iris_app::RangeScale::Volume(maximum)),
                media_generation,
            );
            if started {
                *volume_arc = Some(VolumeArcDrag {
                    target_id: target_id.to_owned(),
                    arc,
                    locked_edge: sample.locked_edge,
                });
            }
            started
        }
        None => false,
    }
}

fn move_arc_with_scale(
    range: &mut iris_app::WorkbenchRangeState,
    volume_arc: &mut Option<VolumeArcDrag>,
    target_id: &str,
    point: [f32; 2],
) -> bool {
    if range
        .dragging()
        .is_some_and(|d| d.is_arc() && d.target_id == target_id)
    {
        range.move_arc_pointer(point).is_some()
    } else if let Some(vol_arc) = volume_arc.as_mut().filter(|v| v.target_id == target_id)
        && let Some(prev) = range
            .dragging()
            .filter(|d| d.is_bar() && d.target_id == target_id)
            .map(|d| d.preview_ratio)
    {
        let sample = vol_arc.arc.sample_drag(point, prev, vol_arc.locked_edge);
        vol_arc.locked_edge = sample.locked_edge;
        range.update_bar_ratio(target_id, sample.ratio).is_some()
    } else {
        false
    }
}

fn release_arc_with_scale(
    range: &mut iris_app::WorkbenchRangeState,
    volume_arc: &mut Option<VolumeArcDrag>,
    media_gen: Id,
    target_id: &str,
    release_point: Option<[f32; 2]>,
    scale: Option<iris_app::RangeScale>,
    now: Instant,
) -> Option<DialReleaseOutcome> {
    if range
        .dragging()
        .is_some_and(|d| d.is_arc() && d.target_id == target_id)
    {
        let Some(point) = release_point else {
            range.cancel(DialCancelReason::LayoutDiscontinuity);
            return Some(DialReleaseOutcome::Cancelled);
        };
        range.move_arc_pointer(point);
        let (seekable, duration) = match scale {
            Some(iris_app::RangeScale::Seek(d)) => (true, d),
            _ => (false, 0.0),
        };
        Some(range.release_arc(media_gen, target_id, seekable, duration, now))
    } else if volume_arc
        .as_ref()
        .is_some_and(|v| v.target_id == target_id)
        && range
            .dragging()
            .is_some_and(|d| d.is_bar() && d.target_id == target_id)
    {
        let vol_arc = volume_arc.take().unwrap();
        let Some(point) = release_point else {
            range.cancel(DialCancelReason::LayoutDiscontinuity);
            return Some(DialReleaseOutcome::Cancelled);
        };
        let prev = range.dragging().map_or(0.0, |d| d.preview_ratio);
        let sample = vol_arc.arc.sample_drag(point, prev, vol_arc.locked_edge);
        Some(range.release_bar(media_gen, target_id, Some(sample.ratio), scale, now))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::FlowDirection;

    fn workbench(root: ViewNode) -> ActiveCustomWorkbench {
        let pages = WorkbenchPages::from_view(&root);
        ActiveCustomWorkbench {
            plugin_id: "demo.cinema".into(),
            installation_id: "inst".into(),
            content_digest: [1; 32],
            workbench_instance_id: Id(1),
            spec: iris_api::WorkbenchSpec {
                view: "assets/cinema.json".into(),
                window: None,
                icons: Default::default(),
                fonts: Default::default(),
                direction: None,
                auxiliary: vec![],
            },
            bundle: Arc::new(ValidatedWorkbenchBundle {
                main_view: Some(iris_api::WorkbenchViewDoc::new(root)),
                auxiliary_views: Default::default(),
                derived_scope: Default::default(),
                locales: Default::default(),
                default_locale: None,
                icon_svgs: Default::default(),
                decor_svgs: Default::default(),
                font_assets: Default::default(),
                component_scopes: Default::default(),
                component_slot_views: Default::default(),
            }),
            pre_enter_normal_size: None,
            initial_size_applied: false,
            frame_override: None,
            active_locale: "en".into(),
            pages,
            auxiliary_open: Default::default(),
            range: Default::default(),
            button: Default::default(),
        }
    }

    #[test]
    fn slot_history_is_local_even_for_shared_page_names_and_stale_callbacks() {
        use std::rc::Rc;
        let view = |start: &str, names: &[&str]| ViewNode::Pages {
            id: Some("pages".into()),
            start: start.to_owned(),
            children: names
                .iter()
                .map(|id| ViewNode::Canvas {
                    id: Some((*id).into()),
                    size: [120., 80.],
                    background: None,
                    children: vec![],
                })
                .collect(),
        };
        let outer = view("player", &["player", "detail"]);
        let slot = view("tools", &["tools", "detail", "tool_options"]);
        let mut wb = workbench(outer);
        let siblings = ViewNode::Canvas {
            id: None,
            size: [320., 240.],
            background: None,
            children: vec![slot, view("second", &["second", "second_detail"])],
        };
        assert_eq!(wb.navigation_path(), Some(""));
        assert_eq!(workbench(siblings.clone()).navigation_path(), None);
        let mounted = Rc::new(RefCell::new(WorkbenchPages::from_view(&siblings)));
        let target = PageTarget {
            instance: Id(1),
            mount: Some(Rc::new(SlotMount {
                component: None,
                generation: 1,
                pages: Rc::downgrade(&mounted),
                host_path: String::new(),
            })),
            page_id: None,
            path: Some("/0".into()),
        };
        let second = PageTarget {
            path: Some("/1".into()),
            ..target.clone()
        };
        let mut visits = iris_app::CatalogVisitManager::new();
        let mut open = |id: &str| {
            visits.open_visit(iris_app::NewCatalogVisit {
                plugin_id: id.into(),
                provider_installation_id: format!("inst-{id}"),
                source_id: "shared".into(),
                ..Default::default()
            })
        };
        let a = open("plugin.a");
        let b = open("plugin.b");
        assert!(
            mounted
                .borrow_mut()
                .navigate_to("/0", "detail", Some(a), None)
        );
        assert!(
            mounted
                .borrow_mut()
                .navigate_to("/1", "second_detail", Some(b), None)
        );
        assert_eq!(
            target.bound_visit(&wb, &visits).unwrap().plugin_id,
            "plugin.a"
        );
        assert_eq!(
            second.bound_visit(&wb, &visits).unwrap().plugin_id,
            "plugin.b"
        );
        assert!(visits.close_visit(a));
        assert!(target.bound_visit(&wb, &visits).is_none());
        assert_eq!(
            second.bound_visit(&wb, &visits).unwrap().plugin_id,
            "plugin.b"
        );
        for page in ["detail", "tool_options"] {
            assert!(mounted.borrow_mut().navigate_to("/0", page, Some(4), None));
        }
        assert!(
            mounted
                .borrow_mut()
                .navigate_to("/1", "second_detail", None, None)
        );
        assert!(!mounted.borrow_mut().navigate_to("/0", "player", None, None));
        assert!(!mounted.borrow_mut().navigate_to("/1", "tools", None, None));
        assert_eq!(
            mounted
                .borrow_mut()
                .get_mut("/0")
                .unwrap()
                .navigate_back()
                .unwrap()
                .page_id,
            "detail"
        );
        assert_eq!(
            mounted
                .borrow_mut()
                .get_mut("/0")
                .unwrap()
                .navigate_forward()
                .unwrap()
                .page_id,
            "tool_options"
        );
        assert_eq!(
            second
                .read(&wb, |s| s.current_page_id().unwrap().to_owned())
                .unwrap(),
            "second_detail"
        );
        assert_eq!(wb.pages.single_visible_page(), Some("player"));
        let range = RangeTarget {
            action: ViewAction::SetVolume,
            pages: PageTarget {
                page_id: Some("tool_options".into()),
                ..target.clone()
            },
            key: "slot-range".into(),
            media: Id(5),
        };
        assert!(range.is_live(&wb, Id(5)));
        assert!(!range.is_live(&wb, Id(6)));
        assert!(mounted.borrow_mut().navigate_to("/0", "tools", None, None));
        assert!(!range.is_live(&wb, Id(5)));
        assert!(
            mounted
                .borrow_mut()
                .get_mut("/0")
                .unwrap()
                .navigate_back()
                .is_some()
        );
        assert!(range.is_live(&wb, Id(5)));
        let mut hidden = range.clone();
        Rc::make_mut(hidden.pages.mount.as_mut().unwrap()).host_path = "/page:detail/0".into();
        assert!(!hidden.is_live(&wb, Id(5)));
        drop(mounted);
        assert!(!range.is_live(&wb, Id(5)));
        assert!(target.read(&wb, |_| ()).is_none());
        wb.pages = WorkbenchPages::from_view(&siblings);
        for path in ["/0", "/1"] {
            let main = PageTarget {
                path: Some(path.into()),
                ..PageTarget::main(Id(1))
            };
            let dest = if path == "/0" {
                "tool_options"
            } else {
                "second_detail"
            };
            assert!(wb.pages.navigate_to(path, dest, None, None));
            assert_eq!(
                main.read(&wb, |state| state.current_page_id() == Some(dest)),
                Some(true)
            );
        }
        assert_eq!(
            wb.pages.get("/0").unwrap().current_page_id(),
            Some("tool_options")
        );
        assert_eq!(
            wb.pages.get("/1").unwrap().current_page_id(),
            Some("second_detail")
        );
        assert!(PageTarget::main(Id(2)).read(&wb, |_| ()).is_none());
    }

    #[test]
    fn content_panel_visibility_tracks_page_selection_including_history() {
        let pages = ViewNode::Pages {
            id: None,
            start: "home".into(),
            children: vec![
                ViewNode::Canvas {
                    id: Some("home".into()),
                    size: [100., 100.],
                    background: None,
                    children: vec![ViewNode::Viewport { id: "video".into() }],
                },
                ViewNode::Pages {
                    id: Some("detail".into()),
                    start: "discussion".into(),
                    children: vec![
                        ViewNode::ContentPanel {
                            id: "discussion".into(),
                        },
                        ViewNode::Viewport {
                            id: "player".into(),
                        },
                    ],
                },
            ],
        };
        iris_api::validate_workbench_view("main.json", &pages, &Default::default()).unwrap();
        let mut state = WorkbenchPages::from_view(&pages);
        assert!(!state.content_panel_visible());
        assert!(state.viewport_visible_in(""));
        assert!(state.navigate_to("", "detail", None, None));
        assert!(state.content_panel_visible());
        assert!(!state.viewport_visible_in(""));
        assert!(state.get_mut("").unwrap().navigate_back().is_some());
        assert!(!state.content_panel_visible());
        assert!(state.viewport_visible_in(""));
        let detail = WorkbenchPages::page_path("", "detail");
        assert!(!state.navigate_to(&detail, "player", None, None));
        assert!(state.get_mut("").unwrap().navigate_forward().is_some());
        assert!(state.content_panel_visible());
        assert!(state.navigate_to(&detail, "player", None, None));
        assert!(!state.content_panel_visible());
        assert!(state.viewport_visible_in(""));
        assert!(state.viewport_visible_in(&detail));
        assert!(!state.viewport_visible_in("/page:det"));
        assert!(!state.viewport_visible_in("/page:home"));
    }

    #[test]
    fn inactive_pages_cannot_receive_range_adjustments() {
        let page = |id: &str| ViewNode::Canvas {
            id: Some(id.into()),
            size: [100., 100.],
            background: None,
            children: vec![ViewNode::Range {
                id: format!("{id}-slider"),
                bind: ViewBinding::PlaybackPosition,
                action: ViewAction::SeekAbsolute,
                step: 5.,
                shape: iris_api::RangeShape::Bar {
                    width: 80.,
                    height: 12.,
                    radius: None,
                },
                hit_width: None,
                track: None,
                fill: None,
                label: None,
            }],
        };
        let pages = ViewNode::Pages {
            id: None,
            start: "first".into(),
            children: vec![page("first"), page("second")],
        };
        let mut wb = workbench(pages);
        let first = RangeTarget {
            action: ViewAction::SeekAbsolute,
            pages: PageTarget {
                path: Some(SharedString::default()),
                page_id: Some("first".into()),
                ..PageTarget::main(wb.workbench_instance_id)
            },
            key: "first-slider".into(),
            media: Id(5),
        };
        assert!(first.is_live(&wb, Id(5)));
        assert!(wb.pages.navigate_to("", "second", None, None));
        assert!(!first.is_live(&wb, Id(5)));
    }

    #[test]
    fn repeated_submissions_are_scoped_to_the_exact_row_and_action() {
        let mut state = WorkbenchUiState::default();
        let mut row = iris_app::CatalogEntryTarget {
            visit_id: 5,
            page_generation: 3,
            key: CatalogEntryKey::new("installation", "movies", "one"),
        };
        let now = Instant::now();
        for (action, choice) in [
            (ViewAction::PlayEntry, None),
            (ViewAction::PlayGroup, None),
            (ViewAction::RunEntryAction, Some("save")),
            (ViewAction::RunEntryAction, Some("remove")),
        ] {
            assert!(state.admit_submission(&row, action, choice, now));
            assert!(!state.admit_submission(
                &row,
                action,
                choice,
                now + std::time::Duration::from_millis(120)
            ));
        }
        row.page_generation += 1;
        assert!(state.admit_submission(&row, ViewAction::RunEntryAction, Some("remove"), now));
    }

    #[test]
    fn direct_menu_action_is_bound_to_the_visible_row_and_exact_choices() {
        let current = EntryMenu {
            workbench_id: Id(4),
            target: iris_app::CatalogEntryTarget {
                visit_id: 5,
                page_generation: 3,
                key: CatalogEntryKey::new("installation", "movies", "one"),
            },
            plugin_id: "vendor.films".into(),
            digest: [1; 32],
            folder_id: None,
            name: "Movie".into(),
            choices: ["details", "save"]
                .map(|value| iris_api::v2::source::EntryActionSpec {
                    id: value.into(),
                    label: value.into(),
                    icon: None,
                })
                .into(),
            selected: None,
        };
        assert!(current.confirmed_action(Some(current.clone())).is_none());
        let chosen = EntryMenu {
            selected: Some(1),
            ..current.clone()
        };
        assert_eq!(chosen.confirmed_action(Some(current.clone())), Some("save"));
        assert!(chosen.confirmed_action(None).is_none());
        let invalid = EntryMenu {
            selected: Some(2),
            ..current.clone()
        };
        assert!(invalid.confirmed_action(Some(current.clone())).is_none());
        for changed in [
            EntryMenu {
                plugin_id: "vendor.other".into(),
                ..current.clone()
            },
            EntryMenu {
                folder_id: Some("another-folder".into()),
                ..current.clone()
            },
            EntryMenu {
                target: iris_app::CatalogEntryTarget {
                    visit_id: 6,
                    ..current.target.clone()
                },
                ..current.clone()
            },
            // A retry can replace the first page with another media item
            // that reuses the row key, title and exact same actions.
            EntryMenu {
                target: iris_app::CatalogEntryTarget {
                    page_generation: 4,
                    ..current.target.clone()
                },
                ..current.clone()
            },
            EntryMenu {
                workbench_id: Id(9),
                ..current.clone()
            },
            EntryMenu {
                digest: [2; 32],
                ..current.clone()
            },
            EntryMenu {
                target: iris_app::CatalogEntryTarget {
                    key: CatalogEntryKey::new("other", "movies", "one"),
                    ..current.target.clone()
                },
                ..current.clone()
            },
            EntryMenu {
                choices: current.choices.iter().rev().cloned().collect(),
                ..current.clone()
            },
        ] {
            assert!(chosen.confirmed_action(Some(changed)).is_none());
        }
    }

    #[test]
    fn subtitle_confirmation_needs_an_explicit_language_and_valid_route() {
        let mut prompt = SubtitleTransferPromptState {
            track: iris_core::player::Track {
                id: 1,
                kind: iris_core::player::TrackKind::Sub,
                title: String::new(),
                lang: "ja".into(),
                codec: "srt".into(),
                selected: true,
                external: true,
                external_path: None,
                is_text_codec: true,
            },
            track_label: String::new(),
            track_revision: 1,
            generation: Default::default(),
            source_lang: Some("ja".into()),
            workbench_instance_id: Some(Id(1)),
            picker: None,
            target_lang: None,
            selected: None,
            routes: ["a", "b"]
                .map(|id| TranslationRoute {
                    plugin_id: id.into(),
                    name: "Translate".into(),
                    installation_id: format!("install-{id}"),
                    digest: [1; 32],
                    max_bytes: 1024,
                    mode: SubtitleTransferMode::HostMediated,
                    destination: Some(format!("https://{id}.example/translate")),
                    disclosure: None,
                })
                .into(),
        };
        prompt.selected = Some(1);
        assert!(!prompt.can_submit());
        prompt.target_lang = Some("unknown-language");
        assert!(!prompt.can_submit());
        prompt.target_lang = Some("zh-Hans");
        assert!(prompt.can_submit());
        assert_eq!(
            prompt.route().unwrap().destination.as_deref(),
            Some("https://b.example/translate")
        );
        for picker in [SubtitlePicker::Language, SubtitlePicker::Translator] {
            prompt.picker = Some(picker);
            assert!(!prompt.can_submit());
        }
        prompt.picker = None;
        prompt.routes[1].destination = None;
        assert!(!prompt.can_submit());
        prompt.routes[1].mode = SubtitleTransferMode::LocalOnly;
        assert!(prompt.can_submit());
        prompt.routes[1].destination = Some("https://unexpected.example".into());
        assert!(!prompt.can_submit());
        prompt.selected = None;
        assert!(!prompt.can_submit());
        prompt.selected = Some(2);
        assert!(!prompt.can_submit());
    }

    #[test]
    fn translation_requires_a_complete_bounded_document() {
        let cue = "WEBVTT\n\n00:00:10.000 --> 00:00:17.000\nLine one\n";
        let src = format!("memory://{cue}");
        assert_eq!(
            read_subtitle_document(&src, cue.len()),
            Some((SubtitleFormat::WebVtt, cue.to_owned()))
        );
        assert!(read_subtitle_document(&src, cue.len() - 1).is_none());
        for invalid in [
            "memory://just the current cue",
            "https://example.org/demo.srt",
            "local.srt",
            "memory://[Script Info]",
        ] {
            assert!(read_subtitle_document(invalid, 512).is_none());
        }
    }

    #[test]
    fn flow_compact_below_switches_strictly_below_threshold() {
        assert_eq!(
            layout::effective_flow_direction(FlowDirection::Row, Some(560.0), 560.0),
            FlowDirection::Row
        );
        assert_eq!(
            layout::effective_flow_direction(FlowDirection::Row, Some(560.0), 559.0),
            FlowDirection::Column
        );
        assert_eq!(
            layout::effective_flow_direction(FlowDirection::Row, Some(560.0), 561.0),
            FlowDirection::Row
        );
        assert_eq!(
            layout::effective_flow_direction(FlowDirection::Column, Some(560.0), 1200.0),
            FlowDirection::Column
        );
    }

    #[test]
    fn region_stamp_tracks_payload_changes_without_count_change() {
        let original = RegionStamp {
            instance: Id(1),
            media: Id(2),
            duration_ms: 3000,
            chapters: vec![iris_core::player::Chapter {
                title: "Intro".into(),
                time: 0.,
            }]
            .into(),
        };
        let mut current = original.clone();
        assert_eq!(current, original);
        let title = &mut Arc::make_mut(&mut current.chapters)[0].title;
        *title = "Opening".into();
        assert_ne!(current, original);
        Arc::make_mut(&mut current.chapters)[0].title = "Intro".into();
        assert_eq!(current, original);
        Arc::make_mut(&mut current.chapters)[0].time = 12.5;
        assert_ne!(current, original);
    }

    #[test]
    fn canvas_transform_fits_centered_and_inverts_cleanly() {
        let bounds = gpui::Bounds::new(
            gpui::point(px(10.0), px(20.0)),
            gpui::size(px(480.0), px(240.0)),
        );
        let tx = canvas::CanvasTransform::fit(bounds, [240.0, 240.0]);
        assert!((tx.scale - 1.0).abs() < 1e-5);
        assert!((tx.origin_x - 130.0).abs() < 1e-5);
        assert!((tx.origin_y - 20.0).abs() < 1e-5);

        let screen = tx.to_screen([120.0, 120.0]);
        assert!((f32::from(screen.x) - 250.0).abs() < 1e-4);
        assert!((f32::from(screen.y) - 140.0).abs() < 1e-4);

        let back = tx.to_logical(screen).expect("invertible");
        assert!((back[0] - 120.0).abs() < 1e-4);
        assert!((back[1] - 120.0).abs() < 1e-4);
    }

    #[test]
    fn canvas_transform_rejects_non_finite_bounds_and_pointer_coordinates() {
        let bounds = gpui::Bounds::new(
            gpui::point(px(f32::NAN), px(f32::INFINITY)),
            gpui::size(px(f32::NAN), px(f32::INFINITY)),
        );
        let tx = canvas::CanvasTransform::fit(bounds, [f32::NAN, f32::INFINITY]);
        assert!(tx.origin_x.is_finite());
        assert!(tx.origin_y.is_finite());
        assert!(tx.scale.is_finite());
        assert!(tx.logical_size.iter().all(|value| value.is_finite()));
        assert!(tx.to_logical(gpui::point(px(f32::NAN), px(20.0))).is_none());
        assert!(
            tx.to_logical(gpui::point(px(20.0), px(f32::INFINITY)))
                .is_none()
        );
    }

    #[test]
    fn decor_clock_freezes_when_paused_and_advances_while_playing() {
        let state = WorkbenchUiState::default();
        let t0 = Instant::now();
        assert_eq!(state.sample_effective_playback_secs(false, 1.0, t0), 0.0);
        // First playing sample sets anchor without jumping.
        let s0 = state.sample_effective_playback_secs(true, 1.0, t0);
        assert_eq!(s0, 0.0);
        let s1 = state.sample_effective_playback_secs(
            true,
            1.5,
            t0 + std::time::Duration::from_millis(100),
        );
        assert!((s1 - 0.15).abs() < 1e-4);
        // Pausing freezes position cleanly.
        let s2 = state.sample_effective_playback_secs(
            false,
            1.5,
            t0 + std::time::Duration::from_millis(500),
        );
        assert!((s2 - 0.15).abs() < 1e-4);
        // Resuming continues seamlessly without jumping across paused gap.
        let s3 = state.sample_effective_playback_secs(
            true,
            1.0,
            t0 + std::time::Duration::from_millis(900),
        );
        assert!((s3 - 0.15).abs() < 1e-4);
    }

    #[test]
    fn grid_metrics_reflows_from_six_columns_at_1140_to_three_at_564() {
        let wide = iris_api::GridMetrics::compute(1140.0, 180.0, 12.0, 3, 1);
        assert_eq!(wide.columns, 6);
        let narrow = iris_api::GridMetrics::compute(564.0, 180.0, 12.0, 3, 1);
        assert_eq!(narrow.columns, 3);
    }

    #[test]
    fn workbench_ui_reset_on_exit_clears_decor_clock_and_scroll_state() {
        let mut state = WorkbenchUiState::default();
        let t0 = Instant::now();
        let _ = state.sample_effective_playback_secs(true, 1.0, t0);
        let advanced = state.sample_effective_playback_secs(
            true,
            1.0,
            t0 + std::time::Duration::from_millis(200),
        );
        assert!(advanced > 0.1);
        state.catalog_picker = Some("seasons".into());
        state.last_pre_enter_normal_size = Some((1280, 720));
        state.last_region_sync = Some(RegionStamp {
            instance: Id(1),
            media: Id(2),
            duration_ms: 4,
            chapters: Arc::default(),
        });
        let visits = iris_app::CatalogVisitManager::default();
        let (first, _) = state.collection_scroll("grid-a".into(), None, Some(6), &visits);
        first.set_offset(gpui::point(px(0.), px(-240.)));
        let (second, reflow) = state.collection_scroll("grid-b".into(), None, Some(2), &visits);
        assert!(!reflow);
        assert_eq!(second.offset().y, px(0.));
        let (again, reflow) = state.collection_scroll("grid-a".into(), None, Some(3), &visits);
        assert!(reflow);
        assert_eq!(again.offset().y, px(-240.));
        assert!(
            !state
                .collection_scroll("grid-b".into(), None, Some(2), &visits)
                .1
        );

        state.reset_on_exit();

        assert!(state.entry_menu.is_none());
        assert!(state.catalog_picker.is_none());
        assert!(state.last_pre_enter_normal_size.is_none());
        assert!(state.last_region_sync.is_none());
        assert_eq!(state.decor_effective_secs.get(), 0.0);
        assert!(state.decor_last_instant.get().is_none());
        assert!(state.collections.borrow().is_empty());
        assert!(state.volume_arc.is_none());
    }

    #[test]
    fn rotary_volume_arc_updates_volume_ratio_and_commits_on_unseekable_live_streams() {
        let arc = iris_api::ArcSpec {
            center: [120.0, 120.0],
            radius: 96.0,
            start_deg: 135.0,
            sweep_deg: 270.0,
            width: 8.0,
        };
        let pt_at_ratio = |ratio: f64| -> [f32; 2] {
            let rad = arc.ratio_to_deg(ratio).to_radians();
            [
                arc.center[0] + arc.radius * rad.cos(),
                arc.center[1] + arc.radius * rad.sin(),
            ]
        };

        let mut range = iris_app::WorkbenchRangeState::default();
        let mut volume_arc = None;
        let media = Id(77);
        let now = Instant::now();
        let vol_scale = Some(iris_app::RangeScale::Volume(100.0));

        // Unseekable live stream (`duration = 0.0`, `seekable = false`) rejects a Seek arc
        // (`scale = None`), but accepts a rotary Volume arc (`RangeScale::Volume(100.0)`).
        assert!(!press_arc_with_scale(
            &mut range,
            &mut volume_arc,
            "seek-arc",
            arc,
            24.0,
            pt_at_ratio(0.5),
            None,
            0.0,
            40.0,
            media,
        ));
        assert!(press_arc_with_scale(
            &mut range,
            &mut volume_arc,
            "vol-knob",
            arc,
            24.0,
            pt_at_ratio(0.25),
            vol_scale,
            0.0,
            40.0,
            media,
        ));
        assert!(volume_arc.is_some());
        assert!((range.volume_preview_ratio(media, 100.0).unwrap() - 0.25).abs() < 1e-4);
        assert_eq!(range.effective_seek_override(media, now), None);

        // Dragging smoothly updates `volume_preview_ratio` and locks at the endpoint gap.
        assert!(move_arc_with_scale(
            &mut range,
            &mut volume_arc,
            "vol-knob",
            pt_at_ratio(0.8),
        ));
        let preview = range.volume_preview_ratio(media, 100.0).unwrap();
        assert!((preview - 0.8).abs() < 1e-4);
        let displayed_vol = crate::ui::volume::volume_from_bar_ratio(preview, 100.0);
        let roundtrip_ratio = crate::ui::volume::volume_to_bar_ratio(displayed_vol, 100.0);
        assert!((roundtrip_ratio - 0.8).abs() < 1e-4);

        // Releasing commits `DialReleaseOutcome::SetVolumeRatio` with ZERO timeline seeks.
        let outcome = release_arc_with_scale(
            &mut range,
            &mut volume_arc,
            media,
            "vol-knob",
            Some(pt_at_ratio(0.65)),
            vol_scale,
            now,
        );
        match outcome {
            Some(DialReleaseOutcome::SetVolumeRatio(r)) => assert!((r - 0.65).abs() < 1e-4),
            other => panic!("expected SetVolumeRatio(0.65), got {other:?}"),
        }
        assert!(volume_arc.is_none());
        assert!(range.pending_confirm().is_none());
    }
}
