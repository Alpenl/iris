use super::*;
use std::time::Duration;

fn work(size: u64, reader: Reader) -> ViewerWork {
    ViewerWork::new(
        size,
        Instant::now() + Duration::from_secs(30),
        None,
        None,
        reader,
    )
    .unwrap()
}

#[test]
fn first_block_and_repeat_reads_both_consume_the_same_budget() {
    for (size, count, chunk) in [
        (1, VIEWER_MAX_READS, 1),
        (u64::MAX, VIEWER_MAX_BYTES / CHUNK_LIMIT, CHUNK_LIMIT),
    ] {
        let mut w = work(size, Box::new(|_, len| Ok(vec![0; len])));
        assert_eq!(w.input.offset.0, 0);
        assert_eq!(w.input.len as usize, chunk);
        for _ in 0..count {
            assert_eq!(w.read().unwrap().len(), chunk);
        }
        w.reader = Box::new(|_, _| panic!("read after budget exhausted"));
        assert_eq!(w.read(), Err(ErrorCode::QuotaExceeded));
        assert_eq!(w.calls, count);
        assert_eq!(w.bytes, count * chunk);
    }
}

#[test]
fn inexact_or_withdrawn_source_data_never_forms_a_blob() {
    for size in [0, 2] {
        assert_eq!(
            work(1, Box::new(move |_, _| Ok(vec![1; size]))).read(),
            Err(ErrorCode::RangeInvalid)
        );
    }
    for (source, code) in [
        (ReadError::Changed, ErrorCode::StaleHandle),
        (ReadError::Expired, ErrorCode::Cancelled),
        (ReadError::Revoked, ErrorCode::Cancelled),
        (ReadError::Denied, ErrorCode::Denied),
        (ReadError::InvalidRange, ErrorCode::RangeInvalid),
        (ReadError::LimitExceeded, ErrorCode::QuotaExceeded),
        (ReadError::InvalidResponse, ErrorCode::IoError),
        (ReadError::Transport, ErrorCode::IoError),
    ] {
        assert_eq!(work(1, Box::new(move |_, _| Err(source))).read(), Err(code));
    }
    assert!(matches!(
        ViewerWork::new(
            1,
            Instant::now(),
            None,
            None,
            Box::new(|_, _| unreachable!())
        ),
        Err(ErrorCode::Timeout)
    ));
}

fn reply(commands: Vec<HostCommand>) -> Vec<u8> {
    bounded_json::encode(&Reply::Ok { ok: commands }, MESSAGE_LIMIT).unwrap()
}

#[test]
fn only_the_current_request_and_exact_locator_can_complete() {
    let mut input = work(6, Box::new(|_, _| unreachable!())).input;
    input.locator = Some("line-2".into());
    let display = |request_id, locator: &str| HostCommand::ViewerResult {
        request_id,
        result: ViewerResult::Display {
            title: "Selection".into(),
            text: "second".into(),
            locator: locator.into(),
            previous: None,
            next: None,
        },
    };
    let current = || display(input.request_id, "line-2");
    let (other, other_blob) = ids().unwrap();
    assert_ne!(input.blob, other_blob);
    assert_eq!(continuation(&reply(vec![current()]), &input), Ok(None));
    assert_eq!(
        continuation(&reply(vec![display(other, "line-2")]), &input),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        continuation(&reply(vec![display(input.request_id, "line-1")]), &input),
        Err(ErrorCode::InvalidArgument)
    );
    for commands in [
        vec![],
        vec![current(), current()],
        vec![
            current(),
            HostCommand::ShowToast {
                message: "wrong channel".into(),
            },
        ],
    ] {
        assert_eq!(
            continuation(&reply(commands), &input),
            Err(ErrorCode::Denied)
        );
    }
    for (offset, len, expected) in [
        (0, 6, Ok(Some((WireU64(0), 6)))),
        (1, 6, Err(ErrorCode::RangeInvalid)),
        (0, 0, Err(ErrorCode::RangeInvalid)),
        (u64::MAX, 1, Err(ErrorCode::RangeInvalid)),
        (0, CHUNK_LIMIT as u32 + 1, Err(ErrorCode::QuotaExceeded)),
    ] {
        let bytes = reply(vec![HostCommand::ViewerResult {
            request_id: input.request_id,
            result: ViewerResult::Read {
                offset: WireU64(offset),
                len,
            },
        }]);
        assert_eq!(continuation(&bytes, &input), expected);
    }
}
