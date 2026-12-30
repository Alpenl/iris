use super::*;
use std::io::Cursor;

fn playable(data: &[u8]) -> bool {
    header(data) && supported(&mut Cursor::new(data), data.len() as u64)
}

#[test]
fn wave_is_complete_pcm_not_a_playlist_or_another_riff_type() {
    let mut pcm = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0".to_vec();
    assert!(playable(&pcm));
    for end in 0..pcm.len() {
        assert!(!playable(&pcm[..end]));
    }
    for at in [0, 4, 8, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
        pcm[at] ^= 1;
        assert!(!playable(&pcm));
        pcm[at] ^= 1;
    }
    pcm.extend_from_slice(b"#EXTM3U\nfile:///sibling.wav\n");
    assert!(!playable(&pcm));
    for bytes in [
        b"#EXTM3U\nhttps://host/a\n".as_slice(),
        b"# mpv EDL v0\nfile:///sibling\n",
        b"RIFF\x26\0\0\0AVI ",
        b"<asx><entry href='https://host/'/></asx>",
        b"\0\0\0\x18ftypdash",
    ] {
        assert!(!playable(bytes));
    }
}

fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let length = (body.len() as u32 + 8).to_be_bytes();
    [length.as_slice(), name, body].concat()
}

fn movie(reference: &[u8], handler: &[u8; 4], codec: &[u8; 4], index: u8) -> Vec<u8> {
    let mut sample = [0; 28];
    sample[7] = index;
    let entry = atom(codec, &sample);
    let single = b"\0\0\0\0\0\0\0\x01";
    let stsd = atom(b"stsd", &[single.as_slice(), &entry].concat());
    let dref = atom(b"dref", &[single.as_slice(), reference].concat());
    let minf = atom(
        b"minf",
        &[atom(b"dinf", &dref), atom(b"stbl", &stsd)].concat(),
    );
    let hdlr = atom(b"hdlr", &[&[0u8; 8][..], handler].concat());
    let trak = atom(b"trak", &atom(b"mdia", &[hdlr, minf].concat()));
    [
        atom(b"ftyp", b"isom\0\0\0\x01mp42"),
        atom(b"mdat", &[0; 16]),
        atom(b"moov", &trak),
    ]
    .concat()
}

#[test]
fn only_single_local_data_references_are_eligible_for_the_decoder() {
    let local = atom(b"url ", &[0, 0, 0, 1]);
    let mp4 = movie(&local, b"vide", b"avc1", 1);
    assert!(playable(&mp4));
    assert!(playable(&movie(&local, b"soun", b"mp4a", 1)));
    for end in 0..mp4.len() {
        assert!(!playable(&mp4[..end]));
    }
    for other in [
        atom(b"url ", b"\0\0\0\0file:///other\0"),
        atom(b"url ", b"\0\0\0\x01https://host/a\0"),
        atom(b"urn ", b"\0\0\0\x01"),
        [local.clone(), local.clone()].concat(),
    ] {
        assert!(!playable(&movie(&other, b"vide", b"avc1", 1)));
    }
    assert!(!playable(&movie(&local, b"vide", b"avc1", 2)));
    assert!(!playable(&movie(&local, b"vide", b"mp4a", 1)));
    assert!(!playable(&movie(&local, b"text", b"tx3g", 1)));
    for name in [b"moof", b"rmra", b"ftyp", b"moov", b"uuid"] {
        assert!(!playable(&[mp4.clone(), atom(name, &[])].concat()));
    }
    for offset in [0, 20, 44, 52] {
        for len in [0u32, 1, 7, u32::MAX] {
            let mut bad = mp4.clone();
            bad[offset..offset + 4].copy_from_slice(&len.to_be_bytes());
            assert!(!playable(&bad));
        }
    }
}

#[test]
fn both_tracks_of_the_repository_silent_aac_fixture_must_be_local() {
    let clip = include_bytes!("../../../../../../../scripts/release/fixtures/audio-switch.m4a");
    assert!(playable(clip));
    let references = clip
        .windows(8)
        .enumerate()
        .filter(|(_, bytes)| *bytes == b"url \0\0\0\x01")
        .map(|(at, _)| at)
        .collect::<Vec<_>>();
    assert_eq!(references.len(), 2);
    for at in references {
        let mut changed = clip.to_vec();
        changed[at + 7] = 0;
        assert!(!playable(&changed));
    }
}

#[test]
fn split_stages_are_single_track_and_are_retired_as_a_pair() {
    use super::super::input::{Failure, Grant, prepare_split};
    use iris_app::resources::{ReadError, ReadPurpose, ReadSource, ResourceId, hls::SplitTracks};
    use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
    use std::time::{Duration, Instant};
    let (scope, root) = super::super::tests::scratch();
    let local = atom(b"url ", &[0, 0, 0, 1]);
    let make = |object, bytes: Vec<u8>| {
        let digest = hex_encode(&content_sha256(&bytes));
        let id = ResourceId {
            profile: 7,
            source: 4,
            object,
            revision: 1,
            account: 0,
            representation: 0,
        };
        (ReadSource::from_bytes(id, bytes.into()).no_store(), digest)
    };
    let grant = |file: &ReadSource| {
        file.grant(
            ReadPurpose::Open,
            0..file.size(),
            Instant::now() + Duration::from_secs(20),
        )
        .unwrap()
    };
    let (video, vd) = make(10, movie(&local, b"vide", b"avc1", 1));
    let (audio, ad) = make(11, movie(&local, b"soun", b"mp4a", 1));
    let together = SplitTracks::approve(grant(&audio), grant(&video)).unwrap();
    assert_eq!(
        prepare_split(root.clone(), together, ad.clone(), vd.clone()).err(),
        Some(Failure::Split)
    );
    let together = SplitTracks::approve(grant(&video), grant(&audio)).unwrap();
    let input = prepare_split(root, together, vd, ad).unwrap();
    let Grant::Split(pair) = &input.grant else {
        panic!()
    };
    let a = pair.audio.clone();
    let v = input.path.clone();
    assert!(a.is_file() && v.is_file() && a != v);
    let (tx, rx) = std::sync::mpsc::channel();
    let _wake = pair
        .tracks
        .on_revoke(move || {
            let _ = tx.send(());
        })
        .unwrap();
    audio.revoke_all();
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(input.check(), Err(Failure::Read(ReadError::Revoked)));
    drop(input);
    assert!(!a.exists() && !v.exists());
    scope.finish().unwrap();
}
