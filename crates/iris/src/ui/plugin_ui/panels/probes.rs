//! Painted hit targets for the disposable panel-state harness. Only control
//! identifiers and visible rectangles are recorded. Never include user text.
use super::*;
use gpui::Bounds;
use std::cell::RefCell;

pub(super) fn rect(b: Bounds<Pixels>) -> [f32; 4] {
    [
        b.origin.x.into(),
        b.origin.y.into(),
        b.size.width.into(),
        b.size.height.into(),
    ]
}

#[derive(Clone, Default)]
pub(in crate::ui::plugin_ui) struct Controls(Rc<RefCell<BTreeMap<String, [f32; 4]>>>);

impl Controls {
    pub(super) fn record(&self, key: impl Into<String>, bounds: Bounds<Pixels>, window: &Window) {
        let visible = bounds.intersect(&window.content_mask().bounds);
        if visible.size.width > px(0.) && visible.size.height > px(0.) {
            self.0.borrow_mut().insert(key.into(), rect(visible));
        }
    }

    pub(in crate::ui::plugin_ui) fn measure<T: ParentElement + Styled>(
        &self,
        key: impl Into<String>,
        element: T,
    ) -> T {
        let controls = self.clone();
        let key = key.into();
        element.relative().child(
            gpui::canvas(
                move |b, window, _| controls.record(key, b, window),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    }

    pub(super) fn clear(&self) {
        self.0.borrow_mut().clear();
    }
    pub(super) fn get(&self, key: &str) -> [f32; 4] {
        self.0.borrow().get(key).copied().unwrap_or_default()
    }
    pub(super) fn snapshot(&self) -> BTreeMap<String, [f32; 4]> {
        self.0.borrow().clone()
    }
    pub(super) fn json(&self) -> String {
        let fields = self
            .0
            .borrow()
            .iter()
            .map(|(key, bounds)| format!("{}:{bounds:?}", iris_app::debug_json_string(key)))
            .collect::<Vec<_>>();
        format!("{{{}}}", fields.join(","))
    }
}

impl PanelWorkspace {
    pub(in crate::ui::plugin_ui) fn bounds(&self, key: PanelKey) -> &Controls {
        match key {
            Native(mode) => &self.native_bounds[usize::from(mode == SidebarMode::Playlist)],
            Mounted(id) => &self.mounts[&id].bounds,
        }
    }
}
