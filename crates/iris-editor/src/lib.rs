//! A multi-cursor Markdown editor for GPUI.
//!
//! The crate knows nothing about Iris. The host passes colors, fonts and
//! labels in, tells the editor which text is a link, and gets events back.
macro_rules! getters {
    ($($(#[$m:meta])* $v:vis fn $name:ident ($($args:tt)*) $(-> $ret:ty)? { $($body:tt)* })+) => {
        $($(#[$m])* $v fn $name ($($args)*) $(-> $ret)? { $($body)* })+
    };
}
pub(crate) use getters;

mod markdown;
mod model;
mod view;

pub use markdown::{Link, links};
pub use model::Selection;
pub use view::{Editor, EditorEvent, FindLinks, Labels, Style};
