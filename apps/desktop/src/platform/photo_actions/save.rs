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
