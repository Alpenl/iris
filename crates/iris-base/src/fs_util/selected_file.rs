//! Read-only positional access to one descriptor supplied by a trusted picker.
//! There is no path constructor, navigation, write operation or raw file escape.
use super::{FileStamp, is_symlink_or_reparse};
use std::{
    fs::File,
    io::{self, ErrorKind},
};

pub struct SelectedFile {
    file: File,
    stamp: FileStamp,
}

impl SelectedFile {
    pub fn new(file: File) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() || is_symlink_or_reparse(&meta) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let stamp = FileStamp::from_file(&file, &meta)?;
        Ok(Self { file, stamp })
    }

    pub fn stamp(&self) -> FileStamp {
        self.stamp
    }

    pub fn verify(&self) -> io::Result<()> {
        if FileStamp::from_file(&self.file, &self.file.metadata()?)? != self.stamp {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    /// The caller supplies its bounded buffer. On failure, discard it in full.
    pub fn read_exact_at(&self, mut offset: u64, mut out: &mut [u8]) -> io::Result<()> {
        if offset
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.stamp.len())
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.verify()?;
        while !out.is_empty() {
            #[cfg(unix)]
            let count = std::os::unix::fs::FileExt::read_at(&self.file, out, offset)?;
            #[cfg(windows)]
            let count = std::os::windows::fs::FileExt::seek_read(&self.file, out, offset)?;
            if count == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            out = &mut out[count..];
            offset += count as u64;
        }
        self.verify()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn bounded_reads_use_only_the_original_object_and_require_the_original_revision() {
        let mut original = tempfile::tempfile().unwrap();
        original.write_all(b"abcdef").unwrap();
        let selected = SelectedFile::new(original.try_clone().unwrap()).unwrap();
        let mut bytes = [0; 3];
        selected.read_exact_at(2, &mut bytes).unwrap();
        assert_eq!(&bytes, b"cde");
        for offset in [4, u64::MAX] {
            assert_eq!(
                selected
                    .read_exact_at(offset, &mut bytes)
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidInput
            );
        }
        original.set_len(3).unwrap();
        assert!(selected.verify().is_err());
        assert!(selected.read_exact_at(0, &mut bytes).is_err());
    }
}
