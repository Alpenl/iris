//! A native selection never grants a second leaf. Resolving and anchoring
//! the target does not create a file or issue a request.
use iris_base::{fs_util::new_file::NewFile, text::has_control_or_bidi};
use std::{
    io::{self, ErrorKind},
    path::Path,
};

pub(super) fn suggested(name: &str) -> &str {
    if name.len() > 240 || name.starts_with('.') || name.contains(" · ") || !valid_leaf(name) {
        "Iris-download.bin"
    } else {
        name
    }
}

pub(in crate::ui) fn is_reserved_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| {
            s.len() == 1 && s.as_bytes()[0].is_ascii_digit() || matches!(s, "¹" | "²" | "³")
        })
}

fn valid_leaf(name: &str) -> bool {
    !(is_reserved_device_name(name)
        || name.is_empty()
        || name != name.trim()
        || name.ends_with('.')
        || name.contains([
            '\\', '/', ':', '*', '?', '"', '<', '>', '|', '\u{2028}', '\u{2029}',
        ])
        || has_control_or_bidi(name)
        || Path::new(name).file_name().is_none_or(|n| n != name))
}

pub(super) fn capture(path: &Path) -> io::Result<(NewFile, String)> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(ErrorKind::InvalidInput)?;
    let folder = path.parent().ok_or(ErrorKind::InvalidInput)?;
    if !path.is_absolute()
        || !valid_leaf(name)
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        || path.as_os_str() != folder.join(name).as_os_str()
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let dir = crate::startup::resolve_local(folder).ok_or(ErrorKind::InvalidInput)?;
    let path = dir.join(name);
    let label = path
        .to_str()
        .filter(|s| !has_control_or_bidi(s) && !s.contains(['\u{2028}', '\u{2029}']))
        .ok_or(ErrorKind::InvalidInput)?
        .to_owned();
    Ok((NewFile::selected(&path)?, label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_label_is_never_authority_to_choose_another_destination() {
        for name in [
            "",
            ".",
            "..",
            "../../secret",
            "f:ads",
            "folder\\leaf",
            " .hidden",
            "a.",
            "a · forged.pdf",
            "CON.txt",
            "com1",
            "LPT¹.jpg",
            "x\u{202e}txt",
            "a\nb",
            &"界".repeat(100),
        ] {
            assert_eq!(suggested(name), "Iris-download.bin", "{name}");
        }
        assert_eq!(suggested("一本书.PDF"), "一本书.PDF");
        assert!(valid_leaf("用户命名 · 修订版.PDF"));
    }

    #[test]
    fn selection_anchors_one_new_name_without_writing_or_replacing() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("example");
        let (target, _) = capture(&path).unwrap();
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
        assert!(capture(&root.path().join("../other")).is_err());
        assert!(capture(&root.path().join("f:ads")).is_err());
        assert!(capture(Path::new("relative")).is_err());
        std::fs::write(&path, b"keep").unwrap();
        assert!(capture(&path).is_err());
        assert!(target.stage(5, None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }
}
