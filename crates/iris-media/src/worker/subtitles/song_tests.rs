use super::*;
use iris_core::{Session, State};

fn active() -> (Session, Subtitles) {
    let mut session = Session::default();
    let id = session.begin().unwrap();
    assert!(session.observe(id, State::default()));
    (session, Subtitles::new(id, Default::default()))
}

fn action(session: &Session, operation: SubtitleAction) -> Command {
    session.command(Action::Subtitle(operation)).unwrap()
}

fn add(session: &Session, deck: &mut Subtitles, slot: SubtitleSlot, track: SubtitleTrack) -> bool {
    let command = action(session, SubtitleAction::Attach(slot));
    deck.input.enqueue(command, track, || Ok(())).unwrap();
    deck.apply(command)
}

#[test]
fn only_confirmed_audio_can_show_tags_lyrics_or_cover() {
    let (_, mut deck) = active();
    deck.metadata("metadata/by-key/title", Some("  合成样例  ".into()));
    deck.metadata("metadata/by-key/artist", Some("乐手".into()));
    deck.metadata("metadata/by-key/album", Some("唱片".into()));
    deck.metadata(
        "metadata/by-key/lyrics",
        Some("[00:01]词\n[00:02]句".into()),
    );
    deck.refresh_song(false, true);
    let first = deck.snapshot(Duration::ZERO);
    assert!(first.song.is_none());
    assert!(first.tracks.is_empty());
    assert!(deck.refresh_song(true, false));
    let snapshot = deck.snapshot(Duration::from_secs(1));
    assert!(!format!("{snapshot:?}").contains("合成样例"));
    let song = snapshot.song.unwrap();
    assert_eq!(song.title.as_deref(), Some("合成样例"));
    assert_eq!(song.artist.as_deref(), Some("乐手"));
    assert_eq!(song.album.as_deref(), Some("唱片"));
    assert!(!song.cover);
    assert_eq!(song.embedded, Some(1));
    assert!(song.rows[0].active);
    assert_eq!(song.rows[0].primary.as_deref(), Some("词"));
    assert!(!deck.refresh_song(true, false));
    assert!(deck.refresh_song(true, true));
    assert!(deck.snapshot(Duration::ZERO).song.unwrap().cover);
    assert!(deck.refresh_song(false, false));
    assert!(deck.snapshot(Duration::ZERO).song.is_none());
    assert!(deck.snapshot(Duration::ZERO).tracks.is_empty());
}

#[test]
fn no_words_and_hostile_or_absent_tags_leave_audio_playable() {
    let (_, mut deck) = active();
    for value in [
        "bad\nlabel",
        "\u{202e}title",
        "http://invalid/",
        "/private/path",
        " ",
    ] {
        deck.metadata("metadata/by-key/title", Some(value.into()));
    }
    deck.metadata("metadata/by-key/artist", Some("x".repeat(5000)));
    deck.metadata("metadata/by-key/album", Some("file://anywhere".into()));
    deck.metadata("metadata/by-key/lyrics", Some("x".repeat(66000)));
    assert!(deck.refresh_song(true, false));
    let song = deck.snapshot(Duration::ZERO).song.unwrap();
    assert!(song.title.is_none() && song.artist.is_none() && song.album.is_none());
    assert!(song.rows.is_empty() && song.plain == [None, None]);
    deck.metadata("metadata/by-key/title", Some("valid".into()));
    assert!(deck.refresh_song(true, false));
    assert_eq!(
        deck.snapshot(Duration::ZERO).song.unwrap().title.as_deref(),
        Some("valid")
    );
}

#[test]
fn plain_words_need_audio_and_embedded_text_does_not_reappear_after_removal() {
    let (session, mut deck) = active();
    let plain = || SubtitleTrack::parse("txt", "first\nsecond").unwrap();
    assert!(!add(&session, &mut deck, Primary, plain()));
    deck.metadata("metadata/by-key/lyrics", Some("unclocked text".into()));
    deck.refresh_song(true, false);
    let initial = deck.snapshot(Duration::ZERO).song.unwrap();
    assert_eq!(initial.plain[0].as_deref(), Some("unclocked text"));
    assert!(deck.apply(action(&session, SubtitleAction::Remove(1))));
    deck.metadata("metadata/by-key/lyrics", Some("unclocked text".into()));
    deck.refresh_song(true, false);
    assert!(deck.snapshot(Duration::ZERO).tracks.is_empty());
    assert!(add(&session, &mut deck, Primary, plain()));
    let now = deck.snapshot(Duration::from_secs(1));
    assert_eq!(now.song.unwrap().plain[0].as_deref(), Some("first\nsecond"));
    assert!(now.next.is_none() && now.previous.is_none());
}

#[test]
fn centered_rows_follow_selection_offset_and_translation() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let lyrics = "[00:01]1\n[00:02]2\n[00:03]3\n[00:04]4\n[00:05]5\n[00:06]6\n[00:07]7";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("lrc", lyrics).unwrap()
    ));
    assert!(add(
        &session,
        &mut deck,
        Secondary,
        SubtitleTrack::parse("lrc", "[00:04]四").unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(200))));
    let at = deck.snapshot(Duration::from_millis(4240)).song.unwrap();
    assert_eq!(at.rows.len(), 5);
    assert_eq!(at.rows[2].time, Duration::from_millis(4200));
    assert!(at.rows[2].active);
    assert_eq!(at.rows[2].primary.as_deref(), Some("4"));
    assert_eq!(at.rows[2].secondary.as_deref(), Some("四"));
    assert!(deck.apply(action(&session, SubtitleAction::Swap)));
    let swapped = deck.snapshot(Duration::from_millis(4240)).song.unwrap();
    assert_eq!(swapped.rows.len(), 1);
    assert_eq!(swapped.rows[0].primary.as_deref(), Some("四"));
    assert_eq!(swapped.rows[0].secondary.as_deref(), Some("4"));
}

#[test]
fn embedded_subrip_and_webvtt_share_the_same_verified_timeline() {
    for (key, words) in [
        ("lyrics-eng", "1\n00:00:01,000 --> 00:00:02,000\nLine"),
        (
            "unsyncedlyrics",
            "\u{feff}WEBVTT\n\n00:01.000 --> 00:02.000\nLine",
        ),
    ] {
        let (_, mut deck) = active();
        deck.metadata(&format!("metadata/by-key/{key}"), Some(words.into()));
        assert!(deck.refresh_song(true, false));
        let at = |ms| deck.snapshot(Duration::from_millis(ms));
        assert!(at(999).primary.is_none());
        assert_eq!(at(1000).primary.as_deref(), Some("Line"));
        assert!(at(2000).primary.is_none());
        assert!(!at(2000).song.unwrap().rows[0].active);
    }
}

#[test]
fn unknown_tags_do_not_supply_content_and_late_lyrics_respect_explicit_selection() {
    let (session, mut deck) = active();
    deck.metadata(
        "metadata/by-key/cover",
        Some("https://invalid/cover".into()),
    );
    deck.metadata("metadata/by-key/filename", Some("/unselected".into()));
    deck.refresh_song(true, false);
    let picked = SubtitleTrack::parse("lrc", "[00:00]picked").unwrap();
    assert!(add(&session, &mut deck, Primary, picked));
    let snapshot = deck.snapshot(Duration::ZERO).song.unwrap();
    assert!(snapshot.title.is_none());
    assert!(!snapshot.cover);
    deck.metadata("metadata/by-key/lyrics", Some("[00:00]embedded".into()));
    assert!(deck.refresh_song(true, false));
    let snapshot = deck.snapshot(Duration::ZERO);
    assert_eq!(snapshot.selected, [Some(1), None]);
    assert_eq!(snapshot.primary.as_deref(), Some("picked"));
    assert_eq!(snapshot.song.unwrap().embedded, Some(2));
}
