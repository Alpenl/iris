use super::{
    HttpCancel, MAX_BYTES, MAX_RANGE, MAX_REQUESTS, PREFIX, Photo, Sparse, detect_photo_format,
    finish_header, probe_remote, run_probe, sniff_remote_photo,
};
use crate::photo::probe_bytes;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

fn entry(tag: u16, ty: u16, count: u32, value: u32) -> Vec<u8> {
    [
        &tag.to_le_bytes()[..],
        &ty.to_le_bytes(),
        &count.to_le_bytes(),
        &value.to_le_bytes(),
    ]
    .concat()
}

fn small_exif() -> Vec<u8> {
    let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
    data.extend(entry(0x0110, 2, 4, u32::from_le_bytes(*b"ABC\0")));
    data.extend([0; 4]);
    data
}

fn p3_profile() -> Vec<u8> {
    rgb_profile(
        [(0.682, 0.3193), (0.2846, 0.6746), (0.1559, 0.0661)],
        b"curv\0\0\0\0\0\0\0\0",
    )
}

fn rgb_profile(xyz: [(f64, f64); 3], curve: &[u8]) -> Vec<u8> {
    let mut b = vec![0; 132 + 12 * 6];
    b[16..20].copy_from_slice(b"RGB ");
    b[36..40].copy_from_slice(b"acsp");
    b[128..132].copy_from_slice(&6u32.to_be_bytes());
    for (i, sig) in [b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC"]
        .into_iter()
        .enumerate()
    {
        let pos = b.len() as u32;
        let tag = 132 + 12 * i;
        b[tag..tag + 4].copy_from_slice(sig);
        b[tag + 4..tag + 8].copy_from_slice(&pos.to_be_bytes());
        if i < 3 {
            b[tag + 8..tag + 12].copy_from_slice(&20u32.to_be_bytes());
            b.extend(b"XYZ \0\0\0\0");
            let (x, y) = xyz[i];
            for v in [x, y, 1.0 - x - y] {
                b.extend(((v * 65536.0) as i32).to_be_bytes());
            }
        } else {
            b[tag + 8..tag + 12].copy_from_slice(&(curve.len() as u32).to_be_bytes());
            b.extend(curve);
        }
    }
    let len = b.len() as u32;
    b[..4].copy_from_slice(&len.to_be_bytes());
    b
}

fn sparse_photo(data: &[u8]) -> (Photo, Vec<(u64, usize)>) {
    let mut reads = Vec::new();
    let cancel = HttpCancel::default();
    let mut r = Sparse::open(
        |pos, len| {
            let end = (pos as usize + len).min(data.len());
            let body = &data[pos as usize..end];
            reads.push((pos, body.len()));
            Ok((body.to_vec(), Some(data.len() as u64)))
        },
        &cancel,
    )
    .unwrap();
    let format = detect_photo_format(&r.windows[0].1, None).unwrap();
    let photo = finish_header(run_probe(&mut r, format), format);
    (photo, reads)
}

#[test]
fn late_tiff_directories_and_disjoint_icc_use_bounded_ranges() {
    let first = 600_000u32;
    let sub = 1_100_000u32;
    let profile_pos = 2_000_000u32;
    let profile = p3_profile();
    let mut data = b"II*\0".to_vec();
    data.extend(first.to_le_bytes());
    data.resize(first as usize, 0);
    data.extend(5u16.to_le_bytes());
    data.extend(entry(256, 4, 1, 900));
    data.extend(entry(257, 3, 1, 300));
    data.extend(entry(0x0110, 2, 4, u32::from_le_bytes(*b"ABC\0")));
    data.extend(entry(0x8769, 4, 1, sub));
    data.extend(entry(34675, 7, profile.len() as u32, profile_pos));
    data.resize(sub as usize, 0);
    data.extend(1u16.to_le_bytes());
    data.extend(entry(0x8827, 3, 1, 400));
    data.resize(profile_pos as usize, 0);
    data.extend(profile);
    let (photo, reads) = sparse_photo(&data);
    assert_eq!(photo, probe_bytes(&data, None));
    assert_eq!(photo.size, Some((900, 300)));
    assert_eq!(photo.colour.unwrap().primaries, "display-p3");
    let exif = photo.exif.unwrap();
    assert_eq!(exif.camera.as_deref(), Some("ABC"));
    assert_eq!(exif.iso, Some(400));
    assert_eq!(
        reads.iter().map(|r| r.0).collect::<Vec<_>>(),
        [0, u64::from(first), u64::from(sub), u64::from(profile_pos)]
    );
    assert!(reads.iter().map(|r| r.1).sum::<usize>() < 400_000);
}

#[test]
fn bigtiff_seeks_beyond_four_gibibytes() {
    let offset = u64::from(u32::MAX) + 100;
    let mut first = b"MM\0+\0\x08\0\0".to_vec();
    first.extend(offset.to_be_bytes());
    first.resize(PREFIX, 0);
    let mut tail = 2u64.to_be_bytes().to_vec();
    for (tag, value) in [(256u16, 1200u64), (257, 800)] {
        tail.extend(tag.to_be_bytes());
        tail.extend(16u16.to_be_bytes());
        tail.extend(1u64.to_be_bytes());
        tail.extend(value.to_be_bytes());
    }
    let total = offset + tail.len() as u64;
    let cancel = HttpCancel::default();
    let mut r = Sparse::open(
        |pos, _| {
            if pos == 0 {
                Ok((first.clone(), Some(total)))
            } else {
                assert_eq!(pos, offset);
                Ok((tail.clone(), Some(total)))
            }
        },
        &cancel,
    )
    .unwrap();
    let fmt = detect_photo_format(&first, None).unwrap();
    assert_eq!(run_probe(&mut r, fmt).size, Some((1200, 800)));
}

fn atom(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&((8 + data.len()) as u32).to_be_bytes()[..], kind, data].concat()
}

#[test]
fn iso_bmff_photo_brands_are_distinct_from_mp4_video() {
    for brand in [
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
        b"avif", b"avis",
    ] {
        let mut bytes = vec![0, 0, 0, 24, b'f', b't', b'y', b'p'];
        bytes.extend_from_slice(brand);
        assert_eq!(
            detect_photo_format(&bytes, None),
            Some(super::PhotoFormat::Heif),
            "{brand:?}"
        );
    }
    for brand in [b"isom", b"iso2", b"mp41", b"mp42", b"M4V ", b"qt  "] {
        let mut bytes = vec![0, 0, 0, 24, b'f', b't', b'y', b'p'];
        bytes.extend_from_slice(brand);
        assert_eq!(detect_photo_format(&bytes, None), None, "{brand:?}");
    }
}

#[test]
fn remote_photo_sniff_uses_content_for_extensionless_endpoints() {
    fn sniff(body: &[u8]) -> bool {
        let body = body.to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            socket.write_all(&body).unwrap();
        });
        let result = sniff_remote_photo(
            &format!("http://{addr}/png"),
            &BTreeMap::new(),
            &HttpCancel::default(),
        );
        server.join().unwrap();
        result
    }
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0";
    assert!(sniff(png));
    assert!(sniff(b"\xff\xd8\xff\xe0\x00\x10JFIF\0"));
    assert!(!sniff(b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2avc1mp41"));
    assert!(!sniff(b"#EXTM3U\n#EXT-X-VERSION:3\n"));
    assert!(!sniff(b"not an image"));
}

#[test]
fn skip_stream_probe_only_for_local_still_avif_with_primary_av1_and_dimensions() {
    use crate::photo::{PhotoBackground, probe_for_open};
    let dir = crate::test_util::TestDir::new("still-avif");
    let path = dir.join("input.avif");
    let skips_probe = |p: Photo| {
        p.mpv_options(PhotoBackground::Dark)
            .contains(&("demuxer-lavf-probe-info", "no".into()))
    };
    let mut props = atom(b"ispe", &[0, 0, 0, 0, 0, 0, 30, 0, 0, 0, 16, 224]);
    props.extend(atom(b"av1C", &[0x81, 12, 12, 0]));
    for (brand, primary, indices, expected) in [
        (b"avif\0\0\0\0avif", 1, [1, 2], true),
        (b"heic\0\0\0\0heic", 1, [1, 2], false),
        (b"avis\0\0\0\0avif", 1, [1, 2], false),
        (b"avif\0\0\0\0avis", 1, [1, 2], false),
        (b"avif\0\0\0\0msf1", 1, [1, 2], false),
        (b"avif\0\0\0\0avif", 2, [1, 2], false),
        (b"avif\0\0\0\0avif", 1, [1, 0], false),
        (b"avif\0\0\0\0avif", 1, [0, 2], false),
    ] {
        let mut iprp = atom(b"ipco", &props);
        let mut ipma = vec![0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2];
        ipma.extend(indices);
        iprp.extend(atom(b"ipma", &ipma));
        let mut meta = vec![0; 4];
        meta.extend(atom(b"pitm", &[0, 0, 0, 0, 0, primary]));
        meta.extend(atom(b"iprp", &iprp));
        let mut bytes = atom(b"ftyp", brand);
        bytes.extend(atom(b"meta", &meta));
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(skips_probe(probe_for_open(&path).unwrap()), expected);
        assert!(!skips_probe(probe_bytes(&bytes, Some("remote.avif"))));
    }
}

fn heif_image(idat: bool) -> Vec<u8> {
    let mut f = atom(b"ftyp", b"mif1\0\0\0\0mif1");
    let mut item = b"\0\0\0\x06Exif\0\0".to_vec();
    item.extend(small_exif());
    let mut storage = vec![0; 800_000];
    let ends = [(400_000usize, &item[..15]), (600_000, &item[15..])];
    let origin = if idat { 0 } else { f.len() + 8 };
    let mut loc = vec![
        1,
        0,
        0,
        0,
        0x44,
        0,
        0,
        1,
        0,
        7,
        0,
        u8::from(idat),
        0,
        0,
        0,
        2,
    ];
    for (off, bytes) in ends {
        storage[off..off + bytes.len()].copy_from_slice(bytes);
        loc.extend(((origin + off) as u32).to_be_bytes());
        loc.extend((bytes.len() as u32).to_be_bytes());
    }
    if !idat {
        f.extend(atom(b"mdat", &storage));
    }
    let mut meta = vec![0; 4];
    meta.extend(atom(b"pitm", &[0, 0, 0, 0, 0, 3]));
    let mut iinf = vec![0, 0, 0, 0, 0, 3];
    iinf.extend(atom(b"infe", &[2, 0]));
    for id in [6, 7] {
        let mut info = vec![2, 0, 0, 0, 0, id, 0, 0];
        info.extend(b"Exif\0");
        iinf.extend(atom(b"infe", &info));
    }
    meta.extend(atom(b"iinf", &iinf));
    let mut iref = vec![0; 4];
    iref.extend(atom(b"cdsc", &[0, 6, 0, 1, 0, 4]));
    iref.extend(atom(b"cdsc", &[0, 7, 0, 1, 0, 3]));
    meta.extend(atom(b"iref", &iref));
    let mut ipco = atom(b"ispe", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2]);
    ipco.extend(atom(b"ispe", &[0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 2, 0]));
    ipco.extend(atom(b"irot", &[3]));
    ipco.extend(atom(b"imir", &[0]));
    let mut iprp = atom(b"ipco", &ipco);
    iprp.extend(atom(b"ipma", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 3, 3, 2, 3, 4]));
    meta.extend(atom(b"iprp", &iprp));
    meta.extend(atom(b"iloc", &loc));
    if idat {
        meta.extend(atom(b"idat", &storage));
    }
    f.extend(atom(b"meta", &meta));
    f
}

#[test]
fn heif_primary_properties_and_split_exif_extents_from_mdat_and_idat() {
    for idat in [false, true] {
        let bytes = heif_image(idat);
        let (photo, reads) = sparse_photo(&bytes);
        assert_eq!(photo, probe_bytes(&bytes, None));
        assert_eq!(photo.size, Some((768, 512)));
        assert_eq!(photo.rotate_cw, 270);
        assert_eq!(photo.mirror, Some(crate::photo::Mirror::Vertical));
        assert_eq!(photo.exif.unwrap().camera.as_deref(), Some("ABC"));
        assert!(reads.iter().map(|r| r.1).sum::<usize>() < bytes.len() / 2);
    }
}

fn webp_image() -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend(kind);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
    }
    let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
    chunk(&mut b, b"VP8X", &[0x28, 0, 0, 0, 63, 0, 0, 31, 0, 0]);
    chunk(&mut b, b"ICCP", &p3_profile());
    chunk(&mut b, b"VP8 ", &vec![0; 799_999]);
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend(small_exif());
    chunk(&mut b, b"EXIF", &exif);
    let size = (b.len() - 8) as u32;
    b[4..8].copy_from_slice(&size.to_le_bytes());
    b
}

#[test]
fn remote_webp_reads_tail_exif_and_preserves_size_and_icc_on_partial_responses() {
    enum Server {
        Ranges,
        Prefix,
        WrongRange,
    }
    for mode in [Server::Ranges, Server::Prefix, Server::WrongRange] {
        let image = webp_image();
        let expected = probe_bytes(&image, None);
        let ranges = matches!(mode, Server::Ranges);
        let prefix = matches!(mode, Server::Prefix);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut count = 0;
            loop {
                let (mut socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let mut requested = None;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("range")
                    {
                        let (lo, hi) = value
                            .trim()
                            .strip_prefix("bytes=")
                            .unwrap()
                            .split_once('-')
                            .unwrap();
                        requested =
                            Some((lo.parse::<usize>().unwrap(), hi.parse::<usize>().unwrap()));
                    }
                }
                let (lo, hi) = requested.unwrap();
                count += 1;
                if prefix {
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        image.len()
                    )
                    .unwrap();
                    let _ = socket.write_all(&image);
                } else {
                    let hi = hi.min(image.len() - 1);
                    let echoed_lo = if !ranges && lo != 0 { lo - 1 } else { lo };
                    write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {echoed_lo}-{hi}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", image.len(), hi+1-lo).unwrap();
                    let _ = socket.write_all(&image[lo..=hi]);
                }
            }
            count
        });
        let photo = probe_remote(
            &format!("http://{addr}/item"),
            &BTreeMap::new(),
            None,
            &HttpCancel::default(),
        );
        drop(TcpStream::connect(addr).unwrap());
        assert_eq!(server.join().unwrap(), if prefix { 1 } else { 2 });
        assert_eq!(photo.size, Some((64, 32)));
        assert_eq!(photo.colour.unwrap().primaries, "display-p3");
        if ranges {
            assert_eq!(photo, expected);
            assert_eq!(photo.exif.unwrap().camera.as_deref(), Some("ABC"));
        } else {
            assert!(photo.exif.is_none());
        }
    }
}

#[test]
fn sparse_reader_enforces_both_budgets_cancellation_and_consistent_lengths() {
    let end = 1u64 << 32;
    for large_reads in [false, true] {
        let cancel = HttpCancel::default();
        let (mut bytes, mut calls) = (0, 0);
        let mut reader = Sparse::open(
            |_, n| {
                bytes += n;
                calls += 1;
                Ok((vec![0; n], Some(end)))
            },
            &cancel,
        )
        .unwrap();
        let mut buf = vec![0; if large_reads { MAX_RANGE } else { 1 }];
        for i in 1..32 {
            reader.seek(SeekFrom::Start(i * 2_000_000)).unwrap();
            if reader.read(&mut buf).is_err() {
                break;
            }
        }
        assert!(bytes <= MAX_BYTES && calls <= MAX_REQUESTS);
        if large_reads {
            assert_eq!(bytes, MAX_BYTES);
        } else {
            assert_eq!(calls, MAX_REQUESTS);
        }
    }
    let cancel = HttpCancel::default();
    let mut calls = 0;
    let mut reader = Sparse::open(
        |pos, n| {
            calls += 1;
            Ok((vec![0; n], Some(end + u64::from(pos != 0))))
        },
        &cancel,
    )
    .unwrap();
    reader.seek(SeekFrom::Start(500_000)).unwrap();
    assert!(reader.read_exact(&mut [0]).is_err());
    assert!(reader.read_exact(&mut [0]).is_err());
    reader.seek(SeekFrom::Start(0)).unwrap();
    reader.read_exact(&mut [0]).unwrap();
    cancel.cancel();
    assert!(reader.read_exact(&mut [0]).is_err());
    assert_eq!(calls, 2);
    assert!(Sparse::open(|_, _| panic!("cancelled before first request"), &cancel).is_none());
}

#[test]
fn png_skips_duplicate_profiles_even_if_the_first_fails_to_inflate() {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(body);
        out.extend([0; 4]); // The header probe skips CRCs.
    }

    // ICC parametric curve type 3, with the sRGB transfer function.
    let mut curve = b"para\0\0\0\0\0\x03\0\0".to_vec();
    for value in [2.4, 1. / 1.055, 0.055 / 1.055, 1. / 12.92, 0.04045] {
        curve.extend(((value * 65536.) as i32).to_be_bytes());
    }
    let srgb = rgb_profile(
        [(0.6484, 0.3309), (0.3212, 0.5979), (0.1559, 0.0661)],
        &curve,
    );
    let mut profile = b"sRGB\0\0".to_vec();
    profile.extend(miniz_oxide::deflate::compress_to_vec_zlib(&srgb, 6));
    let mut exif = b"II*\0\x08\0\0\0\x01\0".to_vec();
    exif.extend(entry(0x0112, 3, 1, 6));
    exif.extend([0; 4]);

    for damaged in [false, true] {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(
            &mut png,
            b"IHDR",
            &[0, 0, 0, 32, 0, 0, 0, 16, 8, 2, 0, 0, 0],
        );
        if damaged {
            chunk(&mut png, b"iCCP", b"sRGB\0\0invalid zlib");
            // A second broken profile crosses the initial range. The remote
            // probe should seek past its body without downloading it.
            chunk(&mut png, b"iCCP", &vec![0; 2 * PREFIX]);
        }
        chunk(&mut png, b"iCCP", &profile);
        chunk(&mut png, b"eXIf", &exif);
        chunk(&mut png, b"IEND", &[]);

        let photo = probe_bytes(&png, None);
        assert_eq!(photo.size, Some((32, 16)));
        assert_eq!(photo.exif_orientation, Some(6));
        assert_eq!(photo.display_dimensions(0), Some((16, 32)));
        assert_eq!(
            photo.colour.map(|c| c.display_name()),
            (!damaged).then_some("sRGB")
        );
        let (remote, reads) = sparse_photo(&png);
        assert_eq!(remote, photo);
        assert!(reads.iter().map(|r| r.1).sum::<usize>() < 2 * PREFIX);
    }
}

#[test]
fn jpeg_requires_all_icc_segments_and_accepts_out_of_order_segments() {
    fn segment(out: &mut Vec<u8>, seq: u8, data: &[u8]) {
        out.extend([0xff, 0xe2]);
        out.extend(((data.len() + 16) as u16).to_be_bytes());
        out.extend(b"ICC_PROFILE\0");
        out.extend([seq, 2]);
        out.extend(data);
    }
    let profile = p3_profile();
    let mut incomplete = vec![0xff, 0xd8];
    // A usable ICC header in a segment advertising a missing continuation is still incomplete.
    segment(&mut incomplete, 1, &profile);
    assert!(probe_bytes(&incomplete, None).colour.is_none());
    let mut complete = vec![0xff, 0xd8];
    segment(&mut complete, 2, &profile[100..]);
    segment(&mut complete, 1, &profile[..100]);
    assert_eq!(
        probe_bytes(&complete, None).colour.unwrap().primaries,
        "display-p3"
    );
}

#[test]
fn heif_prefix_keeps_complete_primary_properties() {
    let data = heif_image(true);
    let photo = probe_bytes(&data[..PREFIX], None);
    assert_eq!(photo.size, Some((768, 512)));
    assert_eq!(photo.rotate_cw, 270);
    assert!(photo.exif.is_none());
}

#[test]
fn sparse_reads_short_contiguous_replies() {
    let bytes = b"abcdefghi";
    let cancel = HttpCancel::default();
    let mut reader = Sparse::open(
        |start, size| {
            let start = start as usize;
            let end = (start + size.min(3)).min(bytes.len());
            Ok((bytes[start..end].to_vec(), Some(bytes.len() as u64)))
        },
        &cancel,
    )
    .unwrap();
    let mut found = Vec::new();
    reader.read_to_end(&mut found).unwrap();
    assert_eq!(found, bytes);
}

#[test]
fn jpeg_fill_bytes_do_not_count_as_markers() {
    let mut data = vec![0xff, 0xd8];
    data.extend(std::iter::repeat_n(0xff, 5000));
    data.extend([0xc0, 0, 7, 8, 0, 9, 0, 16, 0xff, 0xd9]);
    assert_eq!(probe_bytes(&data, None).size, Some((16, 9)));
}

// IFD0 contains orientation and a file modification time. Put the variable
// values before the Exif IFD so their offsets don't depend on its entry count.
const EXIF_VALUE: u32 = 70;

fn exif_sample_bytes(values: &[u8], entries: &[Vec<u8>]) -> Vec<u8> {
    let mut data = b"II*\0\x08\0\0\0\x03\0".to_vec();
    data.extend(entry(0x0112, 3, 1, 6));
    data.extend(entry(0x0132, 2, 20, 50));
    data.extend(entry(0x8769, 4, 1, EXIF_VALUE + values.len() as u32));
    data.extend([0; 4]);
    data.extend(b"2026:12:12 12:34:56\0");
    assert_eq!(data.len(), EXIF_VALUE as usize);
    data.extend(values);
    data.extend((entries.len() as u16).to_le_bytes());
    data.extend(entries.concat());
    data.extend([0; 4]);
    data
}

fn exif_sample(values: &[u8], entries: &[Vec<u8>]) -> Photo {
    probe_bytes(&exif_sample_bytes(values, entries), None)
}

#[test]
fn bounded_local_sort_keys_use_original_time_offset_and_fraction() {
    let dir = crate::test_util::TestDir::new("capture-sort");
    let path = dir.join("photo.tif");
    let cancel = HttpCancel::new();
    let key = |stamp: &[u8], fraction: &[u8; 4]| {
        let mut values = stamp.to_vec();
        values.resize(80_000, 0); // The Exif IFD requires a second, noncontiguous read.
        let bytes = exif_sample_bytes(
            &values,
            &[
                entry(0x9003, 2, 20, EXIF_VALUE),
                entry(0x9011, 2, 7, EXIF_VALUE + 20),
                entry(0x9291, 2, 4, u32::from_le_bytes(*fraction)),
            ],
        );
        std::fs::write(&path, bytes).unwrap();
        let (time, version) = super::probe_capture_time(&path, &cancel).unwrap();
        assert_eq!(Some(version), crate::photo::FileVersion::read(&path));
        time
    };
    let leap = key(b"2024:02:29 23:00:00\0+00:00\0", b"300\0");
    assert_eq!(leap, key(b"2024:03:01 04:30:00\0+05:30\0", b"3\0\0\0"));
    assert!(leap > key(b"2024:02:29 19:00:00\0-04:00\0", b"299\0"));
    assert!(leap < key(b"2024:03:01 00:00:00\0+00:00\0", b"000\0"));
    cancel.cancel();
    assert!(super::probe_capture_time(&path, &cancel).is_none());
}

#[test]
fn only_a_valid_original_date_is_a_capture_time() {
    let edited = exif_sample(&[], &[]);
    assert_eq!(edited.exif_orientation, Some(6));
    assert!(edited.exif.is_none());
    let date = |tag, value: &[u8]| exif_sample(value, &[entry(tag, 2, 20, EXIF_VALUE)]).exif;
    let leap = b"2000:02:29 23:59:59\0";
    assert!(date(0x9004, leap).is_none()); // DateTimeDigitized
    assert_eq!(
        date(0x9003, leap).unwrap().date_taken.as_deref(),
        Some("2000:02:29 23:59:59")
    );
    for value in [
        b"0000:00:00 00:00:00\0",
        b"    :  :     :  :  \0",
        b"1900:02:29 12:34:56\0",
        b"2024:04:31 12:34:56\0",
        b"2024:02:29 24:00:00\0",
        b"2024:02:29 00:60:00\0",
        b"2024:02:29 00:00:60\0",
        b"2024:02:29\n00:00:00\0",
    ] {
        assert!(date(0x9003, value).is_none(), "{value:?}");
    }
}

#[test]
fn malformed_exif_values_do_not_hide_other_fields() {
    for (num, den, shutter) in [
        (0u32, 1u32, None),
        (1, 0, None),
        (0, 0, None),
        (1, 32_000, Some("1/32000s")),
    ] {
        let fraction = [num.to_le_bytes(), den.to_le_bytes()].concat();
        let photo = exif_sample(
            &fraction,
            &[
                entry(0x829a, 5, 1, EXIF_VALUE),
                entry(0x829d, 5, 1, EXIF_VALUE),
                entry(0x8827, 3, 1, 0),
                entry(0x920a, 5, 1, EXIF_VALUE),
                entry(0xa434, 2, 4, u32::from_le_bytes(*b"A\nB\0")),
            ],
        );
        assert_eq!(photo.exif_orientation, Some(6));
        assert_eq!(
            photo.exif,
            shutter.map(|s| crate::photo::ExifSummary {
                exposure: Some(s.to_owned()),
                ..Default::default()
            })
        );
    }
}

#[test]
fn reads_long_exif_iso_value_and_long_exposure() {
    let valid = [3600u32, 1, 28, 10, 85, 1].map(u32::to_le_bytes).concat();
    let photo = exif_sample(
        &valid,
        &[
            entry(0x829a, 5, 1, EXIF_VALUE),
            entry(0x829d, 5, 1, EXIF_VALUE + 8),
            entry(0x8827, 4, 1, 102_400),
            entry(0x920a, 5, 1, EXIF_VALUE + 16),
            entry(0xa434, 2, 4, u32::from_le_bytes(*b"A\xffB\0")),
        ],
    );
    let exif = photo.exif.unwrap();
    assert_eq!(exif.exposure.as_deref(), Some("3600.0s"));
    assert_eq!(exif.aperture.as_deref(), Some("f/2.8"));
    assert_eq!(exif.iso, Some(102_400));
    assert_eq!(exif.focal_length.as_deref(), Some("85mm"));
    assert!(exif.lens.is_none());
}

#[test]
fn saturated_short_sensitivity_is_not_an_exact_iso_speed() {
    let saturated = || entry(0x8827, 3, 1, 65_535);
    assert!(exif_sample(&[], &[saturated()]).exif.is_none());
    let photo = exif_sample(&[], &[saturated(), entry(0x8833, 4, 1, 102_400)]);
    assert_eq!(photo.exif.unwrap().iso, Some(102_400));
}

#[test]
fn exif_camera_details_preserve_the_recorded_values_and_original_timezone() {
    let mut values = [3u32, 10, 185, 100, 425, 100, (-1i32) as u32, 3]
        .map(u32::to_le_bytes)
        .concat();
    let mut fields = vec![
        entry(0x829a, 5, 1, EXIF_VALUE),
        entry(0x829d, 5, 1, EXIF_VALUE + 8),
        entry(0x920a, 5, 1, EXIF_VALUE + 16),
        entry(0x9204, 10, 1, EXIF_VALUE + 24),
        entry(0xa405, 3, 1, 26),
        entry(0x9291, 2, 4, u32::from_le_bytes(*b"003\0")),
    ];
    for (tag, ty, text) in [
        (0x9011, 2, "+05:30"),
        (0x9003, 2, "2024:02:29 00:05:03"),
        (0x9010, 2, "-03:00"), // file change, not capture time
        (0x9012, 2, "+01:00"), // digitization time
        (0xa434, 129, "光学 旅途 📷"),
        (0xa433, 2, "光学"),
    ] {
        fields.push(entry(
            tag,
            ty,
            text.len() as u32 + 1,
            EXIF_VALUE + values.len() as u32,
        ));
        values.extend(text.as_bytes());
        values.push(0);
    }
    let exif = exif_sample(&values, &fields).exif.unwrap();
    assert_eq!(exif.exposure.as_deref(), Some("0.3s"));
    assert_eq!(exif.aperture.as_deref(), Some("f/1.85"));
    assert_eq!(exif.focal_length.as_deref(), Some("4.25mm"));
    assert_eq!(exif.focal_length_35mm, Some(26));
    assert_eq!(exif.lens.as_deref(), Some("光学 旅途 📷"));
    assert_eq!(exif.exposure_bias.as_deref(), Some("-0.33"));
    assert_eq!(
        exif.date_taken.as_deref(),
        Some("2024:02:29 00:05:03.003 +05:30")
    );
}

#[test]
fn exif_bad_offsets_dates_and_lens_strings_are_rejected_independently() {
    for (zone, lens) in [
        (&b"+24:00\0"[..], &b"bad\xfflens\0"[..]),
        (b"-12:60\0", "lens\u{202e}text\0".as_bytes()),
        (b"+14:15\0", "line\u{2028}line\0".as_bytes()),
        (b"-03:xx\0", "lens\u{2066}id\0".as_bytes()),
    ] {
        let date = b"2020:02:29 23:59:00\0";
        let values = [&date[..], zone, lens].concat();
        let exif = exif_sample(
            &values,
            &[
                entry(0x9003, 2, 20, EXIF_VALUE),
                entry(0x9011, 2, 7, EXIF_VALUE + 20),
                entry(0x9291, 2, 4, u32::from_le_bytes(*b"2.4\0")),
                entry(0xa433, 2, u32::MAX, 0),
                entry(0xa434, 129, lens.len() as u32, EXIF_VALUE + 27),
                entry(0x9204, 10, 1, u32::MAX),
                entry(0x829a, 5, 1, 0),
                entry(0xa405, 3, 1, 0),
            ],
        )
        .exif
        .unwrap();
        assert_eq!(
            exif,
            crate::photo::ExifSummary {
                date_taken: Some("2020:02:29 23:59:00".into()),
                ..Default::default()
            }
        );
    }
}

#[test]
fn exif_apex_fallbacks_accept_zero_and_never_override_direct_measurements() {
    let mut bytes = [7u32, 1, 3, 1, 1, 250, 4, 1].map(u32::to_le_bytes).concat();
    let mut fields = vec![
        entry(0x9201, 10, 1, EXIF_VALUE),
        entry(0x9202, 5, 1, EXIF_VALUE + 8),
    ];
    let fallback = exif_sample(&bytes, &fields).exif.unwrap();
    assert_eq!(fallback.exposure.as_deref(), Some("1/128s"));
    assert_eq!(fallback.aperture.as_deref(), Some("f/2.8"));
    fields.push(entry(0x829a, 5, 1, EXIF_VALUE + 16));
    fields.push(entry(0x829d, 5, 1, EXIF_VALUE + 24));
    for _ in 0..2 {
        fields.reverse();
        let direct = exif_sample(&bytes, &fields).exif.unwrap();
        assert_eq!(direct.exposure.as_deref(), Some("1/250s"));
        assert_eq!(direct.aperture.as_deref(), Some("f/4.0"));
    }
    fields.truncate(2);
    bytes[..4].fill(0);
    bytes[8..12].fill(0);
    let zero = exif_sample(&bytes, &fields).exif.unwrap();
    assert_eq!(zero.exposure.as_deref(), Some("1.0s"));
    assert_eq!(zero.aperture.as_deref(), Some("f/1.0"));
}

#[test]
fn exif_signed_bias_is_read_in_big_endian_bigtiff_and_inline_values() {
    let mut bytes = b"MM\0+\0\x08\0\0".to_vec();
    bytes.extend(16u64.to_be_bytes());
    bytes.extend(1u64.to_be_bytes());
    let field = |tag: u16, ty: u16, value: [u8; 8]| {
        [
            &tag.to_be_bytes()[..],
            &ty.to_be_bytes(),
            &1u64.to_be_bytes(),
            &value,
        ]
        .concat()
    };
    bytes.extend(field(0x8769, 18, 52u64.to_be_bytes()));
    bytes.extend([0; 8]);
    assert_eq!(bytes.len(), 52);
    bytes.extend(3u64.to_be_bytes());
    bytes.extend(field(0x9201, 10, [255, 255, 255, 255, 0, 0, 0, 1]));
    bytes.extend(field(0x9204, 10, [0, 0, 0, 2, 0, 0, 0, 3]));
    bytes.extend(field(0xa405, 3, [0, 50, 0, 0, 0, 0, 0, 0]));
    bytes.extend([0; 8]);
    let exif = probe_bytes(&bytes, None).exif.unwrap();
    assert_eq!(exif.exposure.as_deref(), Some("2.0s"));
    assert_eq!(exif.exposure_bias.as_deref(), Some("+0.67"));
    assert_eq!(exif.focal_length_35mm, Some(50));
}

#[test]
fn exif_unusable_ratios_and_saturated_iso_do_not_invent_settings() {
    for (n, d) in [(1i32, 0i32), (i32::MIN, 1), (i32::MAX, 1)] {
        let bytes = [n.to_le_bytes(), d.to_le_bytes()].concat();
        assert!(
            exif_sample(
                &bytes,
                &[
                    entry(0x9201, 10, 1, EXIF_VALUE),
                    entry(0x9202, 5, 1, EXIF_VALUE),
                    entry(0x9204, 10, 1, EXIF_VALUE),
                ]
            )
            .exif
            .is_none()
        );
    }
    for (n, d, result) in [(1i32, -1i32, None), (0, 1, Some("0")), (6, 2, Some("+3"))] {
        let bytes = [n.to_le_bytes(), d.to_le_bytes()].concat();
        let exif = exif_sample(&bytes, &[entry(0x9204, 10, 1, EXIF_VALUE)]).exif;
        assert_eq!(exif.and_then(|e| e.exposure_bias).as_deref(), result);
    }
    for (kind, value) in [(1, Some(80_000)), (2, Some(102_400)), (3, None), (4, None)] {
        let exif = exif_sample(
            &[],
            &[
                entry(0x8827, 3, 1, 65_535),
                entry(0x8830, 3, 1, kind),
                entry(0x8831, 4, 1, 80_000),
                entry(0x8832, 4, 1, 102_400),
                entry(0x8833, 4, 1, u32::MAX),
            ],
        )
        .exif;
        assert_eq!(exif.and_then(|e| e.iso), value);
    }
}

#[test]
fn probe_capture_time_with_buf_matches_full_probe_skips_icc_and_reuses_scratch() {
    use super::{ProbeGoal, probe_capture_time, probe_capture_time_with_buf, run_probe_with_goal};
    use crate::test_util::TestDir;
    use iris_base::rt::CancelToken;

    // Build a valid TIFF EXIF payload containing Camera Model (IFD0) + DateTimeOriginal,
    // OffsetTimeOriginal, and SubSecTimeOriginal (SubIFD).
    let build_exif_tiff = |dt: &[u8; 20], offset: &[u8; 7], subsec: &[u8; 4]| -> Vec<u8> {
        let mut t = b"II*\0".to_vec();
        t.extend(8u32.to_le_bytes()); // IFD0 at 8
        t.extend(2u16.to_le_bytes()); // 2 entries in IFD0
        t.extend(entry(0x0110, 2, 4, u32::from_le_bytes(*b"CAM\0")));
        let sub_ifd = 8 + 2 + 2 * 12 + 4; // 38
        t.extend(entry(0x8769, 4, 1, sub_ifd));
        t.extend(0u32.to_le_bytes());
        assert_eq!(t.len(), sub_ifd as usize);

        t.extend(3u16.to_le_bytes()); // 3 entries in SubIFD
        let data_off = sub_ifd + 2 + 3 * 12 + 4; // 80
        let dt_off = data_off;
        let zone_off = dt_off + 20;
        t.extend(entry(0x9003, 2, 20, dt_off));
        t.extend(entry(0x9011, 2, 7, zone_off));
        t.extend(entry(0x9291, 2, 4, u32::from_le_bytes(*subsec)));
        t.extend(0u32.to_le_bytes());
        assert_eq!(t.len(), data_off as usize);
        t.extend_from_slice(dt);
        t.extend_from_slice(offset);
        t
    };

    let tiff = build_exif_tiff(b"2024:06:15 10:20:30\0", b"+02:00\0", b"123\0");
    let full_ct = run_probe(
        &mut std::io::Cursor::new(&tiff),
        detect_photo_format(&tiff, None).unwrap(),
    )
    .capture_time
    .expect("full probe capture time");

    let dir = TestDir::new("photo-capture-time-fast");

    // 1. JPEG with XMP APP1 preceding EXIF APP1 + APP2 ICC.
    let mut jpeg = vec![0xFF, 0xD8];
    let xmp = b"http://ns.adobe.com/xap/1.0/\0<xmp/>";
    jpeg.extend([0xFF, 0xE1]);
    jpeg.extend(((xmp.len() + 2) as u16).to_be_bytes());
    jpeg.extend_from_slice(xmp);
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    jpeg.extend([0xFF, 0xE1]);
    jpeg.extend(((app1.len() + 2) as u16).to_be_bytes());
    jpeg.extend_from_slice(&app1);
    jpeg.extend([0xFF, 0xDA, 0xFF, 0xD9]);
    let jpeg_path = dir.join("sample.jpg");
    std::fs::write(&jpeg_path, &jpeg).unwrap();

    // 2. PNG with large invalid iCCP chunk BEFORE eXIf — CaptureTimeOnly skips iCCP completely.
    let png_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend((body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend([0u8; 4]);
    };
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png_chunk(
        &mut png,
        b"IHDR",
        &[0, 0, 0, 16, 0, 0, 0, 16, 8, 2, 0, 0, 0],
    );
    let mut bad_iccp = b"bad\0\0".to_vec();
    bad_iccp.resize(2048, 0xFF);
    png_chunk(&mut png, b"iCCP", &bad_iccp);
    png_chunk(&mut png, b"eXIf", &tiff);
    png_chunk(&mut png, b"IEND", &[]);
    let png_path = dir.join("sample.png");
    std::fs::write(&png_path, &png).unwrap();

    // 3. WebP with >32 KiB VP8 payload BEFORE tail EXIF (exercises LocalSparse multi-range seek).
    let webp_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(kind);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
    };
    let mut webp = b"RIFF\0\0\0\0WEBP".to_vec();
    webp_chunk(&mut webp, b"VP8X", &[0x08, 0, 0, 0, 63, 0, 0, 31, 0, 0]);
    webp_chunk(&mut webp, b"VP8 ", &vec![0u8; 64 * 1024]);
    webp_chunk(&mut webp, b"EXIF", &app1);
    let riff_size = (webp.len() - 8) as u32;
    webp[4..8].copy_from_slice(&riff_size.to_le_bytes());
    let webp_path = dir.join("sample.webp");
    std::fs::write(&webp_path, &webp).unwrap();

    // 4. Raw TIFF.
    let tiff_path = dir.join("sample.tif");
    std::fs::write(&tiff_path, &tiff).unwrap();

    // 5. HEIF with `iprp` + `mdat` EXIF beyond 32 KiB.
    let mut heif = atom(b"ftyp", b"mif1\0\0\0\0mif1");
    let mut heif_exif = b"\0\0\0\x06Exif\0\0".to_vec();
    heif_exif.extend_from_slice(&tiff);
    let mut mdat_body = vec![0u8; 48 * 1024];
    let exif_offset_in_mdat = 40 * 1024usize;
    mdat_body[exif_offset_in_mdat..exif_offset_in_mdat + heif_exif.len()]
        .copy_from_slice(&heif_exif);
    let exif_abs_off = heif.len() + 8 + exif_offset_in_mdat;
    heif.extend(atom(b"mdat", &mdat_body));
    let mut meta = vec![0u8; 4];
    meta.extend(atom(b"pitm", &[0, 0, 0, 0, 0, 1]));
    let mut iinf = vec![0, 0, 0, 0, 0, 1];
    let mut infe = vec![2, 0, 0, 0, 0, 2, 0, 0];
    infe.extend_from_slice(b"Exif\0");
    iinf.extend(atom(b"infe", &infe));
    meta.extend(atom(b"iinf", &iinf));
    let mut iref = vec![0u8; 4];
    iref.extend(atom(b"cdsc", &[0, 2, 0, 1, 0, 1]));
    meta.extend(atom(b"iref", &iref));
    let mut loc = vec![1, 0, 0, 0, 0x44, 0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 1];
    loc.extend((exif_abs_off as u32).to_be_bytes());
    loc.extend((heif_exif.len() as u32).to_be_bytes());
    meta.extend(atom(b"iloc", &loc));
    heif.extend(atom(b"meta", &meta));
    let heif_path = dir.join("sample.heic");
    std::fs::write(&heif_path, &heif).unwrap();

    // 6. GIF has no EXIF -> None.
    let gif_path = dir.join("sample.gif");
    std::fs::write(&gif_path, b"GIF89a\x10\0\x08\0").unwrap();

    let cancel = CancelToken::new();
    let mut scratch = Vec::with_capacity(32 * 1024);
    let initial_ptr = scratch.as_ptr();
    let initial_cap = scratch.capacity();

    for path in [&jpeg_path, &png_path, &webp_path, &tiff_path, &heif_path] {
        let (ct, ver) =
            probe_capture_time_with_buf(path, &cancel, &mut scratch, true).expect("capture time");
        assert_eq!(ct, full_ct, "mismatch for {}", path.display());
        let (ct2, ver2) = probe_capture_time(path, &cancel).expect("probe_capture_time");
        assert_eq!(
            (ct, ver),
            (ct2, ver2),
            "parity mismatch for {}",
            path.display()
        );
        assert_eq!(scratch.as_ptr(), initial_ptr, "scratch reallocated");
        assert_eq!(scratch.capacity(), initial_cap, "scratch grew unexpectedly");
    }
    assert!(probe_capture_time_with_buf(&gif_path, &cancel, &mut scratch, true).is_none());

    // Verify CaptureTimeOnly skips non-date Header fields (colour/size/exif summary).
    let png_fast = run_probe_with_goal(
        &mut std::io::Cursor::new(&png),
        detect_photo_format(&png, None).unwrap(),
        ProbeGoal::CaptureTimeOnly,
    );
    assert_eq!(png_fast.capture_time, Some(full_ct));
    assert!(png_fast.size.is_none());
    assert!(png_fast.colour.is_none());
    assert!(png_fast.exif.is_none());
}
