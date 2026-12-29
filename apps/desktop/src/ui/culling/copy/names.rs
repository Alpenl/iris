//! The entire batch is named during review. Publishing may fail on a
//! late collision but may never silently pick a different target.
use iris_base::text::has_control_or_bidi;
use std::{
    collections::HashSet,
    io,
    path::{Component, Path},
};

#[derive(Default)]
pub(super) struct Names(HashSet<String>);

impl Names {
    pub(super) fn select<T>(
        &mut self,
        original: &str,
        mut reserve: impl FnMut(&str) -> io::Result<Option<T>>,
    ) -> io::Result<(String, T)> {
        let path = Path::new(original);
        if has_control_or_bidi(original)
            || original.contains(['/', '\\', ':'])
            || original.ends_with([' ', '.'])
            || !matches!(path.components().next(), Some(Component::Normal(_)))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or(io::ErrorKind::InvalidInput)?;
        let suffix = &original[stem.len()..];
        let mut attempt = 1usize;
        loop {
            let name = if attempt == 1 {
                original.to_owned()
            } else {
                format!("{stem} ({attempt}){suffix}")
            };
            let folded = name.to_lowercase();
            if !self.0.contains(&folded)
                && let Some(result) = reserve(&name)?
            {
                self.0.insert(folded);
                return Ok((name, result));
            }
            attempt = attempt.checked_add(1).ok_or(io::ErrorKind::AlreadyExists)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_on_disk_and_in_batch_without_mutating_the_source() {
        let mut names = Names::default();
        let reserve = |name: &str| {
            Ok((!["photo.raw.jpg", "photo.raw (2).jpg"].contains(&name)).then_some(()))
        };
        let first = names.select("photo.raw.jpg", reserve).unwrap();
        assert_eq!(first.0, "photo.raw (3).jpg");
        assert_eq!(
            names.select("photo.raw.jpg", reserve).unwrap().0,
            "photo.raw (4).jpg"
        );
        assert_eq!(
            names.select("PHOTO.RAW (3).JPG", reserve).unwrap().0,
            "PHOTO.RAW (3) (2).JPG"
        );
        assert_eq!(names.select("中文", reserve).unwrap().0, "中文");
        assert_eq!(names.select("中文", reserve).unwrap().0, "中文 (2)");
    }

    #[test]
    fn unsafe_leaves_and_unreadable_destinations_do_not_get_a_retry() {
        let mut names = Names::default();
        for name in [
            "",
            "..",
            "a/b",
            "a\\b",
            "a:stream",
            "trailing.",
            "a\nb",
            "a\u{202e}b",
        ] {
            assert!(
                names
                    .select::<()>(name, |_| panic!("unsafe name was used"))
                    .is_err()
            );
        }
        let mut attempts = 0;
        let err = names
            .select::<()>("a.jpg", |_| {
                attempts += 1;
                Err(io::ErrorKind::PermissionDenied.into())
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(attempts, 1);
    }
}
