//! Shared managed runtime (`rt`: cancellation, deadlines, thread registry and budgets),
//! domain-free utilities (`bounded_json`, `fs_util`, `semver`, `text`), and domain-free networking
//! (`net`: HTTP/1.1 + rustls, system DNS, loopback HTTP, and parser fuzz entry points) for Iris.

pub mod bounded_json;
pub mod fs_util;
pub mod net;
pub mod rt;
pub mod semver;
pub mod text;
