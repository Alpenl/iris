use super::*;
use iris_core::resource::ReadError;
use std::cell::Cell;

const ONE: &[u8] = include_bytes!("../fixtures/test-0.ts");
const TWO: &[u8] = include_bytes!("../fixtures/test-1.ts");

fn verify(bytes: &[u8]) -> Result<()> {
    Transport::default().segment(bytes, || Ok(()))
}

#[test]
#[ignore]
fn bench_hls_ts_segment_5k() {
    let t0 = std::time::Instant::now();
    for _ in 0..5_000 {
        std::hint::black_box(verify(std::hint::black_box(ONE))).unwrap();
    }
    println!(
        "BENCH_HLS_TS_SEGMENT_5K: {:?} (bytes/seg={})",
        t0.elapsed(),
        ONE.len()
    );
}

#[test]
fn segments_require_program_tables_and_continuous_counters() {
    let mut transport = Transport::default();
    transport.segment(ONE, || Ok(())).unwrap();
    transport.segment(TWO, || Ok(())).unwrap();
    assert_eq!(transport.segment(TWO, || Ok(())), Err(Invalid));
    assert_eq!(verify(&ONE[3 * PACKET..]), Err(Invalid));
    assert_eq!(verify(&ONE[..3 * PACKET]), Err(Invalid));
    assert_eq!(verify(&ONE[..ONE.len() - 1]), Err(Invalid));
    // Cutting off two TS packets truncates the preceding declared AAC PES.
    // Losing a complete final PES is instead detected by the root digest.
    assert_eq!(verify(&TWO[..TWO.len() - 2 * PACKET]), Err(Invalid));
    let mut fake = vec![0x47; PACKET * 12];
    for packet in fake.as_chunks_mut::<PACKET>().0 {
        packet[..4].copy_from_slice(&[0x47, 0x1f, 0xff, 0x10]);
    }
    assert_eq!(verify(&fake), Err(Invalid));
}

#[test]
fn corrupted_tables_packets_or_media_headers_are_rejected() {
    for (position, mask) in [
        (0, 1),
        (PACKET + 17, 1),
        (2 * PACKET + 28, 1),
        (3 * PACKET + 1, 0x80),
        (3 * PACKET + 3, 0x80),
        (3 * PACKET + 4, 0xff),
        (4 * PACKET + 3, 1),
    ] {
        let mut damaged = ONE.to_vec();
        damaged[position] ^= mask;
        assert_eq!(verify(&damaged), Err(Invalid));
    }
    for prefix in [
        &[0, 0, 1, 0xe0],
        &[0, 0, 1, 0xc0],
        &[0xff, 0xf1, 0x4c, 0x40],
        &[0, 0, 1, 0x67],
    ] {
        let mut damaged = ONE.to_vec();
        let position = ONE.windows(4).position(|entry| entry == prefix).unwrap();
        damaged[position] ^= 1;
        assert_eq!(verify(&damaged), Err(Invalid));
    }
}

#[test]
fn withdrawal_during_validation_never_returns_a_playable_prefix() {
    let calls = Cell::new(0);
    let result = Transport::default().segment(ONE, || {
        let old = calls.replace(calls.get() + 1);
        if old == 0 {
            Ok(())
        } else {
            Err(ReadError::Revoked)
        }
    });
    assert_eq!(result, Err(ReadError::Revoked));
    assert_eq!(calls.get(), 2);
}

// Remove one elementary stream from the generated fixture. The two
// single-stream PMT checksums were computed independently of this parser.
#[test]
fn either_track_can_fill_a_single_program_but_an_undeclared_track_cannot() {
    for (pid, crc) in [
        (0x100, [0x15, 0xbd, 0x4d, 0x56]),
        (0x101, [0xec, 0xe2, 0xb0, 0x94]),
    ] {
        let mut segment = ONE[..3 * PACKET].to_vec();
        let pmt = &mut segment[2 * PACKET + 5..];
        pmt[2] = 0x12;
        pmt[9] = pid as u8;
        if pid == 0x101 {
            pmt.copy_within(17..22, 12);
        }
        pmt[17..21].copy_from_slice(&crc);
        pmt[21..].fill(0xff);
        if pid == 0x101 {
            // Carry the fixture's initial PCR on the audio PID, without
            // consuming the first audio payload's continuity counter.
            let mut packet = [0xff; PACKET];
            packet[..6].copy_from_slice(&[0x47, 1, 1, 0x2f, 183, 0x10]);
            packet[6..12].copy_from_slice(&ONE[3 * PACKET + 6..3 * PACKET + 12]);
            segment.extend_from_slice(&packet);
        }
        let mut other = None;
        for packet in ONE[3 * PACKET..].as_chunks::<PACKET>().0 {
            if word(packet, 1) & 0x1fff == pid {
                segment.extend_from_slice(packet);
            } else {
                other = Some(packet);
            }
        }
        verify(&segment).unwrap();
        segment.extend_from_slice(other.unwrap());
        assert_eq!(verify(&segment), Err(Invalid));
    }
}
