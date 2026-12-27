//! One bounded TSV record per preference. Read the entire frame before touching
//! any file. Atomicity is per file. Report errors even after a partial commit.
use super::{EDGES, PanelLayout, edge_key};
use iris_base::fs_util;
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

const LIMIT: usize = 256;

fn decode(raw: &str) -> Option<(PanelLayout, Option<&str>)> {
    let row = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    if row.contains(['\n', '\r', '\0']) {
        return None;
    }
    let mut fields = row.splitn(4, '\t');
    let name = fields.next()?;
    let edge = EDGES.into_iter().find(|e| edge_key(*e) == name)?;
    let layout = PanelLayout {
        width: fields.next()?.parse().ok()?,
        height: fields.next()?.parse().ok()?,
        follows_default: false,
        ..PanelLayout::new(edge)
    };
    layout.valid_size().then(|| (layout, fields.next()))
}

pub(super) fn load(path: &Path) -> Option<PanelLayout> {
    let raw = fs_util::read_regular_utf8_bounded(path, LIMIT).ok()??;
    Some(decode(&raw)?.0)
}

#[derive(PartialEq, Eq)]
struct Edit {
    before: Option<String>,
    after: Option<String>,
}

pub(super) struct Batch(BTreeMap<PathBuf, Edit>);

impl Batch {
    /// None means restore defaults by removing a file. An extension may
    /// accompany its own record, but cannot survive deletion of that record.
    pub(super) fn prepare(
        changes: impl IntoIterator<Item = (Option<PathBuf>, Option<PanelLayout>)>,
    ) -> io::Result<Self> {
        let mut files = BTreeMap::<PathBuf, Edit>::new();
        for (path, layout) in changes {
            let path = path.ok_or(ErrorKind::NotFound)?;
            let before = fs_util::read_regular_utf8_bounded(&path, LIMIT)?;
            let tail = match &before {
                Some(raw) => decode(raw).ok_or(ErrorKind::InvalidData)?.1,
                None => None,
            };
            let after = match layout {
                Some(p) if p.valid_size() => {
                    let mut row = format!("{}\t{}\t{}", edge_key(p.edge), p.width, p.height);
                    if let Some(extra) = tail {
                        row.push('\t');
                        row.push_str(extra);
                    }
                    row.push('\n');
                    if row.len() > LIMIT {
                        return Err(ErrorKind::InvalidData.into());
                    }
                    Some(row)
                }
                None if tail.is_none() => None,
                _ => return Err(ErrorKind::InvalidData.into()),
            };
            let edit = Edit { before, after };
            // Several open media notes can share a single layout file.
            if files.get(&path).is_some_and(|other| *other != edit) {
                return Err(ErrorKind::InvalidInput.into());
            }
            files.insert(path, edit);
        }
        Ok(Self(files))
    }

    pub(super) fn commit(self) -> io::Result<()> {
        for (path, Edit { before, after }) in self.0 {
            let unchanged = || {
                if fs_util::read_regular_utf8_bounded(&path, LIMIT)? != before {
                    return Err(io::Error::from(ErrorKind::AlreadyExists));
                }
                Ok(())
            };
            if before == after {
                unchanged()?;
            } else if let Some(row) = after {
                fs_util::atomic_write_private_checked(&path, row, unchanged)?;
            } else {
                unchanged()?;
                std::fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::DockEdge::{Left, Right};
    use std::fs;

    fn directory(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("iris-panel-{label}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn layout_extensions_follow_their_record_and_block_destructive_reset() {
        let dir = directory("extensions");
        let path = dir.join("media.tsv");
        fs::write(&path, "left\t342\t248\t未来\t\tvalue  \t\r\n").unwrap();
        let mut p = load(&path).unwrap();
        assert_eq!(
            (p.edge, p.width, p.height, p.follows_default),
            (Left, 342., 248., false)
        );
        p.width = 257.;
        let update = (Some(path.clone()), Some(p));
        let batch = Batch::prepare([update.clone(), update]).unwrap();
        assert_eq!(batch.0.len(), 1);
        batch.commit().unwrap();
        assert_eq!(load(&path), Some(p));
        assert!(Batch::prepare([(Some(path.clone()), None)]).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "left\t257\t248\t未来\t\tvalue  \t\n"
        );

        let prefix = "left\t342\t248\t";
        let full = format!("{prefix}{}\n", "x".repeat(LIMIT - prefix.len() - 1));
        fs::write(&path, &full).unwrap();
        assert!(Batch::prepare([(Some(path.clone()), Some(PanelLayout::new(Right)))]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), full);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_layout_blocks_the_whole_frame_before_either_resize_or_reset() {
        let dir = directory("preflight");
        let first = dir.join("files.tsv");
        let second = dir.join("playlist.tsv");
        let before = b"left\t342\t248\n".as_slice();
        fs::write(&first, before).unwrap();
        let prepare = |layout| {
            Batch::prepare([
                (Some(first.clone()), layout),
                (Some(second.clone()), layout),
            ])
        };
        for bad in [
            b"left\tNaN\t248\n".as_slice(),
            b"left\t231\t248\n",
            b"left\t342\t961\n",
            b"left\t342\t248\nleft\t342\t248\n",
            b"left\t342\t248\tvalue\n\n",
            b"left\t342\t248\t\xff\n",
            b"right\t342\t248\t\0\n",
            &[b'x'; LIMIT + 1],
        ] {
            fs::write(&second, bad).unwrap();
            assert!(load(&second).is_none());
            assert!(prepare(Some(PanelLayout::new(Right))).is_err());
            assert!(prepare(None).is_err());
            assert_eq!(fs::read(&first).unwrap(), before);
            assert_eq!(fs::read(&second).unwrap(), bad);
        }
        fs::remove_file(&second).unwrap();
        fs::create_dir(&second).unwrap();
        assert!(prepare(None).is_err());
        assert_eq!(fs::read(&first).unwrap(), before);
        fs::remove_dir(&second).unwrap();
        prepare(None).unwrap().commit().unwrap();
        assert!(!first.exists() && !second.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn late_replacement_reports_partial_save_and_keeps_the_new_file() {
        let dir = directory("partial");
        let first = dir.join("files.tsv");
        let second = dir.join("playlist.tsv");
        let before = "left\t342\t248\n";
        for layout in [Some(PanelLayout::new(Right)), None] {
            fs::write(&first, before).unwrap();
            fs::write(&second, before).unwrap();
            let batch = Batch::prepare([
                (Some(first.clone()), layout),
                (Some(second.clone()), layout),
            ])
            .unwrap();
            fs::write(&second, "external replacement").unwrap();
            assert!(batch.commit().is_err());
            if layout.is_some() {
                assert_eq!(load(&first).unwrap().edge, Right);
            } else {
                assert!(!first.exists());
            }
            assert_eq!(fs::read_to_string(&second).unwrap(), "external replacement");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
