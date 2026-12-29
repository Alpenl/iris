use super::{Photo, pixels, source::active};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use iris_base::{
    fs_util::{FileStamp, new_file::NewFile},
    rt::CancelToken,
};
use std::io::{self, ErrorKind, Read};

pub(crate) fn png(
    source: &Photo,
    width: u32,
    height: u32,
    bgra: &[u8],
    cancel: &CancelToken,
) -> io::Result<Vec<u8>> {
    source.verify(cancel)?;
    let bytes = encode_png(width, height, bgra, cancel)?;
    source.verify(cancel)?;
    Ok(bytes)
}

pub(super) fn encode_png(
    width: u32,
    height: u32,
    bgra: &[u8],
    cancel: &CancelToken,
) -> io::Result<Vec<u8>> {
    active(cancel)?;
    let rgba = pixels::rgba(width, height, bgra)?;
    active(cancel)?;
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(io::Error::other)?;
    active(cancel)?;
    Ok(bytes)
}

impl Photo {
    /// Derive a single suggested leaf. Every attempt still requires a fresh
    /// picker response. Never enumerate the folder or choose another target
    /// while publishing a reviewed name.
    pub(crate) fn save_name(&self, pixels: bool, number: u32) -> String {
        let (stem, ext) = if pixels {
            ("Iris", "png")
        } else {
            ("Iris-original", self.extension())
        };
        if number > 1 {
            format!("{stem} ({number}).{ext}")
        } else {
            format!("{stem}.{ext}")
        }
    }

    pub(crate) fn save_pixels(
        &self,
        target: NewFile,
        bytes: &[u8],
        cancel: &CancelToken,
    ) -> io::Result<()> {
        self.verify(cancel)?;
        let mut pending = target.stage(bytes.len() as u64, None)?;
        for part in bytes.chunks(64 * 1024) {
            active(cancel)?;
            pending.append(part)?;
        }
        pending.publish(|| self.verify(cancel).is_ok())?;
        Ok(())
    }

    pub(crate) fn save_original(&self, target: NewFile, cancel: &CancelToken) -> io::Result<()> {
        let file = self.open(cancel)?;
        let size = self.revision().len();
        let mut pending = target.stage(size, None)?;
        let mut reader = (&file).take(size + 1);
        let mut buf = [0; 64 * 1024];
        loop {
            active(cancel)?;
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            pending.append(&buf[..n])?;
        }
        if FileStamp::from_file(&file, &file.metadata()?)? != self.revision() {
            return Err(ErrorKind::InvalidData.into());
        }
        drop(file);
        pending.publish(|| self.verify(cancel).is_ok())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const JPEG: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/iris-media/tests/clockwise.jpg"
    ));

    #[test]
    fn numbered_retries_require_a_fresh_target_and_preserve_every_occupied_name() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().canonicalize().unwrap();
        // The preferred filename can even be the very original.
        let original = folder.join("Iris-original.jpg");
        fs::write(&original, JPEG).unwrap();
        let stamp = FileStamp::read(&original).unwrap().unwrap();
        let source = Photo::decoded(&original, stamp).unwrap();
        let token = CancelToken::new();
        let encoded = png(&source, 1, 1, &[18, 32, 218, 255], &token).unwrap();
        fs::write(folder.join("Iris.png"), b"previous").unwrap();
        for (pixels, names) in [
            (
                false,
                [
                    "Iris-original.jpg",
                    "Iris-original (2).jpg",
                    "Iris-original (3).jpg",
                ],
            ),
            (true, ["Iris.png", "Iris (2).png", "Iris (3).png"]),
        ] {
            let save = |destination| {
                if pixels {
                    source.save_pixels(destination, &encoded, &token)
                } else {
                    source.save_original(destination, &token)
                }
            };
            let [first, second, third] = names.map(|name| folder.join(name));
            assert_eq!(source.save_name(pixels, 1), names[0]);
            assert!(
                matches!(NewFile::selected(&first), Err(e) if e.kind() == ErrorKind::AlreadyExists)
            );
            assert_eq!(source.save_name(pixels, 2), names[1]);
            let retry = NewFile::selected(&second).unwrap();
            fs::write(&second, b"late").unwrap();
            assert_eq!(save(retry).unwrap_err().kind(), ErrorKind::AlreadyExists);
            assert_eq!(source.save_name(pixels, 3), names[2]);
            assert!(!third.exists());
            save(NewFile::selected(&third).unwrap()).unwrap();
            assert_eq!(
                fs::read(&third).unwrap(),
                if pixels { encoded.as_slice() } else { JPEG }
            );
            assert_eq!(fs::read(&second).unwrap(), b"late");
            assert_eq!(fs::read(&original).unwrap(), JPEG);
            assert_eq!(fs::read(folder.join("Iris.png")).unwrap(), b"previous");
        }
        assert_eq!(folder.read_dir().unwrap().count(), 6);
        assert_eq!(FileStamp::read(&original).unwrap(), Some(stamp));
    }

    #[test]
    fn replacing_the_original_or_closing_the_picker_revokes_a_numbered_save() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().canonicalize().unwrap();
        let path = folder.join("source.JPEG");
        fs::write(&path, JPEG).unwrap();
        let source = Photo::decoded(&path, FileStamp::read(&path).unwrap().unwrap()).unwrap();
        let retry = folder.join(source.save_name(false, 2));
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(
            source
                .save_original(NewFile::selected(&retry).unwrap(), &cancelled)
                .is_err()
        );
        assert!(!retry.exists());
        let approved = NewFile::selected(&retry).unwrap();
        let previous = folder.join("old.JPEG");
        fs::rename(&path, &previous).unwrap();
        fs::write(&path, JPEG).unwrap();
        assert!(source.save_original(approved, &CancelToken::new()).is_err());
        assert!(!retry.exists());
        assert_eq!(fs::read(&previous).unwrap(), JPEG);
        assert_eq!(fs::read(&path).unwrap(), JPEG);
    }
}
