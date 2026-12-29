//! Generated SPS, PPS and two IDR units for Annex B and Matroska.
pub(super) fn units(vui: [u8; 4], [left, right]: [u8; 2]) -> [Vec<u8>; 4] {
    // Baseline 32x16, progressive 25 Hz. The end of video_signal_type
    // and its three 8-bit colour description values cross byte boundaries.
    let mut sps = vec![0x67, 0x42, 0xc0, 0x0a, 0xda, 0x2e];
    sps.extend(vui);
    sps.extend([0xa0, 0, 0, 3, 0, 0x20, 0, 0, 6, 0x50, 0x80]);
    let pps = vec![0x68, 0xce, 0x38, 0x80];
    // Two I_PCM macroblocks per IDR picture. Track-specific luma,
    // neutral chroma. Alternate idr_pic_id in successive pictures.
    let [a, b] = [[0x48, 0x68], [0x22, 0x1a]].map(|header| {
        let mut data = vec![0x65, 0xb8];
        data.extend(header);
        data.extend([left; 256]);
        data.extend([128; 128]);
        data.extend([0x0d, 0]);
        data.extend([right; 256]);
        data.extend([128; 128]);
        data.push(0x80);
        data
    });
    [sps, pps, a, b]
}
