use super::*;

#[test]
fn two_interrupted_ordinary_starts_offer_recovery_on_the_third_launch() {
    let mut state = Record::decode(None).unwrap();
    for expected in [b"iris-next-start-v1\n1\n", b"iris-next-start-v1\n2\n"] {
        assert!(!state.offer());
        // Another process reads only the bytes published before initialization.
        let interrupted = state.begin();
        assert_eq!(interrupted.bytes(), expected);
        state = Record::decode(Some(expected)).unwrap();
    }
    assert!(state.offer());
    for _ in 0..8 {
        state = state.begin();
        assert_eq!(state.bytes(), b"iris-next-start-v1\n2\n");
        assert!(state.offer());
    }
}

#[test]
fn ready_is_a_new_streak_even_if_the_process_later_crashes() {
    let ready = Record::decode(Some(b"iris-next-start-v1\n0\n")).unwrap();
    assert_eq!(ready, Record::Ready);
    assert!(!ready.offer());
    assert!(!ready.begin().offer());
    assert!(ready.begin().begin().offer());
}

#[test]
fn broken_or_foreign_records_are_never_treated_as_success() {
    for bytes in [
        b"".as_slice(),
        b"0",
        b"iris-next-start-v1\n0",
        b"iris-next-start-v1\n0\n\0",
        b"iris-next-start-v1\n3\n",
        b"iris-next-start-v1\n-1\n",
        b"iris-next-start-v2\n0\n",
        b"{\"failures\":0}",
    ] {
        assert_eq!(Record::decode(Some(bytes)), None);
    }
}
