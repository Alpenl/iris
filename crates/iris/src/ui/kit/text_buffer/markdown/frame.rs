use super::*;

/// Edges in ten-thousandths of the original JPEG, never screen pixels.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(in crate::ui) struct Crop(pub [u16; 4]);
impl Default for Crop {
    fn default() -> Self {
        Self([0, 0, 10000, 10000])
    }
}
impl Crop {
    pub fn ratio(self) -> f32 {
        let [l, t, r, b] = self.0;
        (b - t) as f32 / (r - l) as f32
    }
    pub fn apply(self, image: image::DynamicImage) -> image::DynamicImage {
        if self == Self::default() {
            return image;
        }
        let [l, t, r, b] = self.0;
        let w = image.width();
        let h = image.height();
        let x = w * u32::from(l) / 10000;
        let y = h * u32::from(t) / 10000;
        image.crop_imm(
            x,
            y,
            (w * u32::from(r) / 10000 - x).max(1),
            (h * u32::from(b) / 10000 - y).max(1),
        )
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(in crate::ui) enum Align {
    Left,
    #[default]
    Center,
    Right,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::ui) struct Picture {
    pub percent: u8,
    pub align: Align,
    pub crop: Crop,
}
impl Default for Picture {
    fn default() -> Self {
        Self {
            percent: 100,
            align: Align::Center,
            crop: Crop::default(),
        }
    }
}
impl Picture {
    pub fn parse(title: &str) -> Option<Self> {
        if title.is_empty() {
            return Some(Self::default());
        }
        let mut parts = title.split(' ');
        let percent = parts.next()?.strip_suffix('%')?.parse().ok()?;
        if !(10..=100).contains(&percent) {
            return None;
        }
        let align = match parts.next() {
            None | Some("center") => Align::Center,
            Some("left") => Align::Left,
            Some("right") => Align::Right,
            _ => return None,
        };
        let mut crop = Crop::default();
        if let Some(edges) = parts.next() {
            let mut values = edges.split(',');
            for v in &mut crop.0 {
                *v = values.next()?.parse().ok()?;
            }
            let [l, t, r, b] = crop.0;
            if values.next().is_some()
                || r > 10000
                || b > 10000
                || r.saturating_sub(l) < 300
                || b.saturating_sub(t) < 300
            {
                return None;
            }
        }
        parts.next().is_none().then_some(Self {
            percent,
            align,
            crop,
        })
    }
    fn title(self) -> String {
        if self == Self::default() {
            return String::new();
        }
        let mut s = format!("{}%", self.percent);
        if self.align != Align::Center || self.crop != Crop::default() {
            s.push_str(match self.align {
                Align::Left => " left",
                Align::Right => " right",
                Align::Center => " center",
            });
        }
        if self.crop != Crop::default() {
            let [x, y, r, b] = self.crop.0;
            s.push_str(&format!(" {x},{y},{r},{b}"));
        }
        format!(" \"{s}\"")
    }
}
#[derive(Clone)]
pub(in crate::ui) struct Frame {
    pub offset: usize,
    pub digest: String,
    pub picture: Picture,
    pub caption: String,
}
impl Frame {
    pub(super) fn parse(raw: &str, dest: &str, title: &str, offset: usize) -> Option<Self> {
        let digest = dest
            .strip_prefix("attachment:")
            .filter(|s| valid_digest(s))?;
        let picture = Picture::parse(title)?;
        let alt = raw
            .strip_prefix("![")?
            .strip_suffix(&format!("]({dest}{})", picture.title()))?;
        let mut caption = String::new();
        if alt != "视频帧" {
            let mut chars = alt.chars();
            while let Some(c) = chars.next() {
                caption.push(if c == '\\' { chars.next()? } else { c });
            }
        }
        let frame = Self {
            offset,
            digest: digest.to_owned(),
            picture,
            caption,
        };
        (!frame.caption.contains(['\n', '\r']) && frame.markup() == raw).then_some(frame)
    }
    fn markup(&self) -> String {
        let mut alt = String::new();
        if self.caption.is_empty() {
            alt.push_str("视频帧")
        }
        for c in self.caption.chars() {
            if c.is_ascii_punctuation() {
                alt.push('\\')
            }
            alt.push(c);
        }
        format!(
            "![{alt}](attachment:{}{})",
            self.digest,
            self.picture.title()
        )
    }
}
impl TextInputState {
    /// None leaves the key to the editor. A handled crop only needs an edit
    /// notification if it actually changed the selected picture.
    pub(in crate::ui) fn crop_key(&mut self, key: &str) -> Option<bool> {
        self.finish_crop(match key {
            "enter" => true,
            "escape" => false,
            _ => return None,
        })
    }

    pub(in crate::ui) fn finish_crop(&mut self, apply: bool) -> Option<bool> {
        let (offset, crop) = self.area.as_ref()?.crop?;
        if apply
            && self
                .selected_frame()
                .is_some_and(|f| f.offset == offset && f.picture.crop != crop)
        {
            // A successful document edit clears the crop. Keep it on quota
            // failure so a second Enter cannot replace the image with a newline.
            return Some(self.edit_frame(|f| f.picture.crop = crop));
        }
        self.area.as_mut()?.crop = None;
        Some(false)
    }

    pub(in crate::ui) fn edit_frame(&mut self, update: impl FnOnce(&mut Frame)) -> bool {
        let Some(mut frame) = self.selected_frame().cloned() else {
            return false;
        };
        update(&mut frame);
        let value = frame.markup();
        let range = self.selected_range.clone();
        if self.content[range.clone()] == value {
            return true;
        }
        if !self.permits(self.content.len() - range.len() + value.len()) {
            return false;
        }
        self.replace_utf8(range.clone(), &value);
        self.selected_range = range.start..range.start + value.len();
        true
    }
}
pub(in crate::ui) fn read_jpeg(path: &std::path::Path, id: &str) -> Option<Vec<u8>> {
    if !valid_digest(id) {
        return None;
    }
    let bytes = iris_base::fs_util::read_regular_file_bounded(path, 4 * 1024 * 1024).ok()??;
    if digest(&bytes) != id {
        return None;
    }
    let (w, h) =
        image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Jpeg)
            .into_dimensions()
            .ok()?;
    (w > 0 && h > 0 && w <= 1600 && h <= 1000).then_some(bytes)
}
pub(in crate::ui) fn image_bytes(bytes: Vec<u8>, crop: Crop) -> Option<gpui::Image> {
    if crop == Crop::default() {
        return Some(gpui::Image::from_bytes(gpui::ImageFormat::Jpeg, bytes));
    }
    let image =
        crop.apply(image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?);
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        png.into_inner(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_round_trip_preserves_anchor_and_original() {
        let hash = "f".repeat(64);
        let source = format!("[00:01](#t=1000)\n![视频帧](attachment:{hash})");
        let mut s = TextInputState::document(source.clone(), false, 2048);
        s.area.as_mut().unwrap().markdown = true;
        let view = s.projection().cloned();
        s.select_word_at_display(6, view.as_deref());
        let p = Picture {
            percent: 68,
            align: Align::Right,
            crop: Crop([1234, 789, 9000, 10000]),
        };
        let caption = "重点 [1] **语法** \\a & <x>";
        assert!(s.edit_frame(|f| {
            f.caption = caption.into();
            f.picture = p;
        }));
        let selected = s.selected_frame().unwrap();
        assert_eq!(selected.picture, p);
        assert_eq!(selected.caption, caption);
        assert_eq!(selected.digest, hash);
        assert_eq!(s.timestamp_at(6), Some((1000, None)));
        assert!(s.undo());
        assert_eq!(s.text(), source);
        assert!(s.redo());
        assert_eq!(s.selected_frame().unwrap().picture, p);
    }
    #[test]
    fn rejects_invalid_dimensions_and_crop_bounds() {
        for title in [
            "0%",
            "101%",
            "30% auto",
            "25% left 1,1,0,0",
            "50% center 0,0,10001,10000",
            "70% right 0,0,1,1",
            "75% center 1,2,3,4,5",
        ] {
            assert!(Picture::parse(title).is_none(), "{title}");
        }
    }
    #[test]
    fn cropped_clipboard_pixels_match_original_region() {
        let mut rgb = image::RgbImage::new(80, 40);
        for (x, y, p) in rgb.enumerate_pixels_mut() {
            *p = image::Rgb([x as u8, y as u8, 195]);
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        rgb.write_to(&mut bytes, image::ImageFormat::Jpeg).unwrap();
        let original = image::load_from_memory(bytes.get_ref()).unwrap().to_rgb8();
        let cropped = image_bytes(bytes.into_inner(), Crop([2500, 2500, 7500, 10000])).unwrap();
        let decoded = image::load_from_memory(&cropped.bytes).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (40, 30));
        assert_eq!(decoded.get_pixel(0, 0), original.get_pixel(20, 10));
        assert_eq!(decoded.get_pixel(39, 29), original.get_pixel(59, 39));
    }
}
