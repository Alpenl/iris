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

#[test]
fn advanced_lyrics_keep_one_reachable_zero_target_and_the_actual_translation() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let main = "[00:00.0]over\n[00:00.4]first\n[00:01.5]second\n[00:02.0]third";
    let other = "[00:00.0]old translation\n[00:00.8]match\n[00:01.6]next";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("lrc", main).unwrap()
    ));
    assert!(add(
        &session,
        &mut deck,
        Secondary,
        SubtitleTrack::parse("lrc", other).unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(-1000))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    let initial = at(0);
    assert_eq!(initial.primary.as_deref(), Some("first"));
    assert_eq!(initial.secondary.as_deref(), Some("match"));
    let rows = at(750).song.unwrap().rows;
    let times: Vec<_> = rows.iter().map(|row| row.time.as_millis()).collect();
    assert_eq!(times, [0, 500, 1000]);
    assert_eq!(rows[0].primary.as_deref(), Some("first"));
    assert_eq!(rows[0].secondary.as_deref(), Some("match"));
    for row in rows {
        let landed = deck.snapshot(row.time);
        assert_eq!(row.primary, landed.primary);
        let clicked = deck.snapshot(row.seek);
        assert_eq!(row.primary, clicked.primary);
        assert_eq!(row.secondary, clicked.secondary);
    }
    assert_eq!(at(499).previous, None);
    assert_eq!(at(500).previous, Some(Duration::ZERO));
    assert_eq!(at(501).previous, Some(Duration::ZERO));
    assert_eq!(at(0).next, Some(Duration::from_millis(500)));
}

#[test]
fn an_ended_cue_before_zero_cannot_be_reached_from_a_gap_or_a_later_verse() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let words = "00:00:00,000 --> 00:00:00,500\nearly\n\n00:00:01,000 --> 00:00:01,500\nlater";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("srt", words).unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(-500))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(0).primary, None);
    assert_eq!(at(0).next, Some(Duration::from_millis(500)));
    assert_eq!(at(1).previous, None);
    assert_eq!(at(501).previous, None);
    assert_eq!(at(1000).previous, Some(Duration::from_millis(500)));
    let rows = at(100).song.unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].time, Duration::from_millis(500));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(-1000))));
    assert_eq!(deck.snapshot(Duration::from_millis(3000)).previous, None);
    assert!(deck.snapshot(Duration::ZERO).song.unwrap().rows.is_empty());
    assert!(deck.apply(action(&session, SubtitleAction::ResetDelay)));
    let restored = deck.snapshot(Duration::ZERO);
    assert_eq!(restored.primary.as_deref(), Some("early"));
    assert_eq!(restored.song.unwrap().rows.len(), 2);
}

#[test]
fn a_clipped_overlap_must_use_the_line_visible_at_zero_after_the_other_ends() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let lines = "WEBVTT\n\n00:00.000 --> 00:02.000\nlong\n\n00:00.200 --> 00:00.800\nshort\n\n00:02.100 --> 00:03.000\nlast";
    assert!(add(
        &session,
        &mut deck,
        Secondary,
        SubtitleTrack::parse("vtt", lines).unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(-1000))));
    let now = deck.snapshot(Duration::from_millis(100));
    assert_eq!(now.secondary.as_deref(), Some("long"));
    assert_eq!(now.previous, None);
    let rows = now.song.unwrap().rows;
    assert_eq!(rows.len(), 2);
    assert!(rows[0].active);
    assert_eq!(rows[0].secondary.as_deref(), Some("long"));
    assert_eq!(rows[0].time, Duration::ZERO);
    assert_eq!(rows[1].time, Duration::from_millis(1100));
    assert!(deck.apply(action(&session, SubtitleAction::Swap)));
    assert_eq!(
        deck.snapshot(Duration::from_millis(1100))
            .primary
            .as_deref(),
        Some("last")
    );
}

#[test]
fn a_verse_hidden_at_zero_can_only_seek_to_its_actual_reappearance() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let lines = "00:00:00,000 --> 00:00:04,000\nlong\n\n00:00:00,200 --> 00:00:02,000\nshort\n\n00:00:04,500 --> 00:00:05,000\nlast";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("srt", lines).unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(-1000))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(0).primary.as_deref(), Some("short"));
    let later = at(1250);
    assert_eq!(later.primary.as_deref(), Some("long"));
    assert_eq!(later.previous, Some(Duration::ZERO));
    assert_eq!(later.next, Some(Duration::from_millis(3500)));
    let rows = later.song.unwrap().rows;
    let restored = rows.iter().find(|r| r.active).unwrap();
    assert_eq!(restored.time, Duration::from_millis(1000));
    assert_eq!(restored.primary.as_deref(), Some("long"));
    for row in rows {
        assert_eq!(row.primary, deck.snapshot(row.time).primary);
    }
}

#[test]
fn simultaneous_cues_keep_distinct_seek_targets_when_the_longer_one_returns() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let lines = "00:00:00,000 --> 00:00:04,000\nlong\n\n00:00:00,000 --> 00:00:02,000\nshort";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("srt", lines).unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(200))));
    let later = deck.snapshot(Duration::from_millis(2400));
    assert_eq!(later.previous, Some(Duration::from_millis(200)));
    let rows = later.song.unwrap().rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].time, Duration::from_millis(200));
    assert_eq!(rows[0].primary.as_deref(), Some("short"));
    assert_eq!(rows[1].time, Duration::from_millis(2200));
    assert_eq!(rows[1].primary.as_deref(), Some("long"));
    assert!(rows[1].active);
}

#[test]
fn file_advance_and_user_delay_cancel_before_clipping_the_first_cues() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let source = "[offset:+1000]\n[00:00.00]入口\n[00:00.50]走廊\n[00:01.50]出口";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("lrc", source).unwrap()
    ));
    let at = |deck: &Subtitles, ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(&deck, 0).primary.as_deref(), Some("走廊"));
    assert_eq!(at(&deck, 0).next, Some(Duration::from_millis(500)));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(1000))));
    assert_eq!(at(&deck, 0).primary.as_deref(), Some("入口"));
    assert_eq!(at(&deck, 499).primary.as_deref(), Some("入口"));
    assert_eq!(at(&deck, 500).primary.as_deref(), Some("走廊"));
    assert_eq!(at(&deck, 500).previous, Some(Duration::ZERO));
    assert_eq!(at(&deck, 500).next, Some(Duration::from_millis(1500)));
    let rows = at(&deck, 0).song.unwrap().rows;
    assert_eq!(
        rows.iter()
            .map(|row| row.time.as_millis())
            .collect::<Vec<_>>(),
        [0, 500, 1500]
    );
    assert!(deck.apply(action(&session, SubtitleAction::ResetDelay)));
    assert_eq!(at(&deck, 0).primary.as_deref(), Some("走廊"));
    assert_eq!(at(&deck, 100).previous, None);
    let translation = "[offset:+1000]\n[00:00.70]Hall\n[00:01.00]Exit";
    assert!(add(
        &session,
        &mut deck,
        Secondary,
        SubtitleTrack::parse("lrc", translation).unwrap()
    ));
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(200))));
    let later = at(&deck, 1100).song.unwrap();
    let first = &later.rows[0];
    assert_eq!(first.seek, Duration::ZERO);
    assert_eq!(first.primary.as_deref(), Some("走廊"));
    assert_eq!(first.secondary.as_deref(), Some("Hall"));
    assert_eq!(deck.snapshot(first.seek).secondary, first.secondary);
}

#[test]
fn clicking_a_bilingual_row_finds_both_displayed_lines_across_overlap_and_swap() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let main = r"[Script Info]
[Events]
Dialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,{\pos(10,20)}仓库\N东门
Dialogue: 1,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\i1}短时关闭{\i0}";
    let other = "[00:00.00]East door\n[00:01.50]Check access\n[00:03]Open";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("ass", main).unwrap()
    ));
    assert!(add(
        &session,
        &mut deck,
        Secondary,
        SubtitleTrack::parse("lrc", other).unwrap()
    ));
    let check = |deck: &Subtitles, now, target| {
        let view = deck.snapshot(Duration::from_millis(now));
        let song = view.song.unwrap();
        let row = song.rows.iter().find(|row| row.active).unwrap();
        assert_eq!(row.primary, view.primary);
        assert_eq!(row.secondary, view.secondary);
        let at = row.seek;
        let landed = deck.snapshot(at);
        assert_eq!(landed.primary, row.primary);
        assert_eq!(landed.secondary, row.secondary);
        assert_eq!(at, Duration::from_millis(target));
    };
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(200))));
    check(&deck, 1800, 1700);
    check(&deck, 2500, 2200);
    check(&deck, 3300, 3200);
    assert_eq!(
        deck.snapshot(Duration::from_millis(2500)).previous,
        Some(Duration::from_millis(1200))
    );
    assert!(deck.apply(action(&session, SubtitleAction::DelayByMs(-700))));
    check(&deck, 200, 0);
    check(&deck, 2000, 1500);
    assert!(deck.apply(action(&session, SubtitleAction::Swap)));
    check(&deck, 2000, 1500);
}

#[test]
fn a_secondary_gap_does_not_summon_an_earlier_caption_on_click() {
    let (session, mut deck) = active();
    deck.refresh_song(true, false);
    let words = "00:00:00,000 --> 00:00:01,000\n入口";
    assert!(add(
        &session,
        &mut deck,
        Primary,
        SubtitleTrack::parse("lrc", "[00:00]Map").unwrap()
    ));
    assert!(add(
        &session,
        &mut deck,
        Secondary,
        SubtitleTrack::parse("srt", words).unwrap()
    ));
    let song = deck.snapshot(Duration::from_millis(1500)).song.unwrap();
    let row = &song.rows[0];
    assert_eq!(row.secondary, None);
    let at = row.seek;
    assert_eq!(deck.snapshot(at).secondary, None);
    assert_eq!(at, Duration::from_secs(1));
}
