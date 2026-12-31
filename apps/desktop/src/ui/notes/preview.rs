//! Reading a note: its title, its outline, and a formatted view.
use crate::ui::kit::ThemeTokens;
use gpui::{AnyElement, App, RenderImage, Window, div, prelude::*};
use std::{collections::HashMap, rc::Rc, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Heading {
    pub level: u8,
    pub text: String,
    /// Byte offset of the line in the source.
    pub offset: usize,
}

#[derive(Clone)]
pub(super) enum Picture {
    Loading,
    Missing,
    Ready(Arc<RenderImage>),
}

/// The first heading, else the first line with text. Empty for an empty note.
pub(super) fn title(_markdown: &str) -> String {
    String::new()
}
pub(super) fn outline(_markdown: &str) -> Vec<Heading> {
    Vec::new()
}
/// Characters other than white space.
pub(super) fn count(markdown: &str) -> usize {
    markdown.chars().filter(|c| !c.is_whitespace()).count()
}

/// Parsed once per revision and kept by the view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Page {}

impl Page {
    pub fn parse(_markdown: &str) -> Self {
        Self::default()
    }
    /// Digests of attached pictures, in order.
    pub fn pictures(&self) -> Vec<String> {
        Vec::new()
    }
    pub fn render(
        &self,
        _pictures: &HashMap<String, Picture>,
        _t: ThemeTokens,
        _english: bool,
        _open: Rc<dyn Fn(&str, &mut Window, &mut App)>,
    ) -> AnyElement {
        div().into_any_element()
    }
}
