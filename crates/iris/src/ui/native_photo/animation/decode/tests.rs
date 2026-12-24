use super::*;
use image::ImageEncoder;
use std::borrow::Cow;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 128];
const BLUE: [u8; 4] = [0, 0, 255, 128];

fn gif_file(count: usize) -> Vec<u8> {
    let mut data = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut data, 2, 1, &[255, 0, 0, 0, 255, 0]).unwrap();
        for i in 0..count {
            encoder
                .write_frame(&gif::Frame {
                    width: 2,
                    height: 1,
                    delay: if i == 0 { 0 } else { 12 },
                    buffer: Cow::Owned(vec![(i % 2) as u8; 2]),
                    ..Default::default()
                })
                .unwrap();
        }
    }
    data
}

#[test]
fn gif_rewinds_only_real_sequences_and_bounds_the_delay() {
    let mut single = Frames::new(gif_file(1).into(), (2, 1)).unwrap();
    assert!(single.advance().is_none());
    let mut frames = Frames::new(gif_file(2).into(), (2, 1)).unwrap();
    for _ in 0..3 {
        let (red, duration) = frames.advance().unwrap();
        assert_eq!(red.get_pixel(0, 0).0, RED);
        assert_eq!(duration, Duration::from_millis(100));
        let (green, duration) = frames.advance().unwrap();
        assert_eq!(green.get_pixel(0, 0).0, [0, 255, 0, 255]);
        assert_eq!(duration, Duration::from_millis(120));
    }
}

#[test]
fn apng_skips_the_poster_and_restores_the_disposed_canvas() {
    let mut data = Vec::new();
    let mut enc = png::Encoder::new(&mut data, 2, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_animated(3, 1).unwrap();
    enc.set_sep_def_img(true).unwrap();
    let mut writer = enc.write_header().unwrap();
    writer.write_image_data(&[127; 8]).unwrap();
    writer.set_dispose_op(DisposeOp::Background).unwrap();
    writer.set_frame_delay(1, 5).unwrap();
    writer.write_image_data(&RED.repeat(2)).unwrap();
    writer.set_frame_dimension(1, 1).unwrap();
    writer.set_dispose_op(DisposeOp::Previous).unwrap();
    writer.set_blend_op(BlendOp::Over).unwrap();
    writer.write_image_data(&GREEN).unwrap();
    writer.set_frame_position(1, 0).unwrap();
    writer.write_image_data(&BLUE).unwrap();
    writer.finish().unwrap();
    let mut frames = Frames::new(data.into(), (2, 1)).unwrap();
    for _ in 0..2 {
        let (red, hold) = frames.advance().unwrap();
        assert_eq!(red.into_raw(), RED.repeat(2));
        assert_eq!(hold, Duration::from_millis(200));
        assert_eq!(
            frames.advance().unwrap().0.into_raw(),
            [GREEN, [0; 4]].concat()
        );
        assert_eq!(
            frames.advance().unwrap().0.into_raw(),
            [[0; 4], BLUE].concat()
        );
    }
}

fn webp_file() -> Vec<u8> {
    let mut data =
        b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\x03\0\0\0\0\0ANIM\x06\0\0\0\0\0\0\0\x01\0"
            .to_vec();
    for (color, width, flags) in [(RED, 4_u32, 2_u8), (GREEN, 2, 1), (BLUE, 4, 0)] {
        let mut still = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut still)
            .write_image(
                &color.repeat(width as usize),
                width,
                1,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let len = 16 + still.len() - 12;
        data.extend(b"ANMF");
        data.extend((len as u32).to_le_bytes());
        data.extend([
            0,
            0,
            0,
            0,
            0,
            0,
            (width - 1) as u8,
            0,
            0,
            0,
            0,
            0,
            180,
            0,
            0,
            flags,
        ]);
        data.extend(&still[12..]);
    }
    let len = data.len() - 8;
    data[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    data
}

#[test]
fn translucent_webp_frame_clears_only_the_disposed_rectangle() {
    let mut frames = Frames::new(webp_file().into(), (4, 1)).unwrap();
    for _ in 0..2 {
        assert_eq!(frames.advance().unwrap().0.into_raw(), RED.repeat(4));
        let (green, hold) = frames.advance().unwrap();
        assert_eq!(hold, Duration::from_millis(180));
        assert_eq!(green.get_pixel(0, 0).0, [127, 128, 0, 255]);
        assert_eq!(green.get_pixel(3, 0).0, RED);
        let (blue, _) = frames.advance().unwrap();
        assert_eq!(blue.get_pixel(0, 0).0, BLUE);
        assert_eq!(blue.get_pixel(3, 0).0, [127, 0, 128, 255]);
    }
}

#[test]
fn invalid_lengths_dimensions_and_frame_counts_never_rewind() {
    assert!(workspace((4096, 2049), 10).is_none());
    assert!(workspace((4097, 1), 10).is_none());
    assert!(workspace((1, 1), MAX_INPUT + 1).is_none());
    let mut data = webp_file();
    assert!(Frames::new(data[..data.len() - 1].into(), (4, 1)).is_none());
    let frame = data.windows(4).position(|w| w == b"ANMF").unwrap();
    data[frame + 14] = 1; // Outer width disagrees with the VP8L bitstream.
    assert!(
        Frames::new(data.into(), (4, 1))
            .unwrap()
            .advance()
            .is_none()
    );
    let mut frames = Frames::new(gif_file(2).into(), (2, 1)).unwrap();
    frames.index = MAX_FRAMES;
    assert!(frames.advance().is_none());
}

#[test]
fn animated_webp_detects_iccp_chunk_even_without_vp8x_icc_flag() {
    let base = webp_file();
    assert!(
        !Frames::new(base.clone().into(), (4, 1))
            .unwrap()
            .has_profile()
    );

    // Splice an `ICCP` chunk before `ANIM` while leaving VP8X's ICC flag (0x20) cleared.
    let anim_pos = base.windows(4).position(|w| w == b"ANIM").unwrap();
    let mut with_iccp = Vec::with_capacity(base.len() + 12);
    with_iccp.extend_from_slice(&base[..anim_pos]);
    with_iccp.extend_from_slice(b"ICCP\x03\0\0\0\x01\x02\x03\0"); // 3 bytes + 1 pad byte
    with_iccp.extend_from_slice(&base[anim_pos..]);
    let riff_len = (with_iccp.len() - 8) as u32;
    with_iccp[4..8].copy_from_slice(&riff_len.to_le_bytes());
    assert_eq!(with_iccp[20] & 0x20, 0);

    let frames = Frames::new(with_iccp.into(), (4, 1)).unwrap();
    assert!(
        frames.has_profile(),
        "unflagged ICCP chunk must be detected via shared platform::webp_metadata"
    );
}
