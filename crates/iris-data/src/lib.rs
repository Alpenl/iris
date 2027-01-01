//! Local storage. Only an explicitly selected, writable Next profile may publish data.

macro_rules! getters {
    ($($(#[$m:meta])* $v:vis fn $name:ident $(<$lt:lifetime>)? ($($args:tt)*) $(-> $ret:ty)? { $($body:tt)* })+) => {
        $($(#[$m])* $v fn $name $(<$lt>)? ($($args)*) $(-> $ret)? { $($body)* })+
    };
}
pub(crate) use getters;

pub mod annotations;
pub mod backup;
pub mod config;
pub mod db;
pub mod feedback;
pub mod import;
pub mod library;
pub mod playlist;
mod profile;

pub use iris_core::ProfileMode;
pub use profile::Profile;
