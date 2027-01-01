//! A multi-cursor Markdown editor for GPUI.
//!
//! The crate knows nothing about Iris. The host passes colors, fonts and
//! labels in, tells the editor which text is a link, and gets events back.
mod markdown;
mod model;
mod view;

pub use markdown::{Link, link_destination, links};
pub use model::Selection;
pub use view::{Editor, EditorEvent, FindLinks, Labels, Style};
