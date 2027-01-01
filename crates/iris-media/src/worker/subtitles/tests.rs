use super::*;
use iris_core::{Session, State};

const SRT: &str = "1\r\n00:00:01,000 --> 00:00:03,000\r\n你好\r\n";
const VTT: &str = "WEBVTT\n\ncue-1\n00:01.000 --> 00:02.250 align:start\n<b>Second</b>\n";

#[test]
fn timed_lyrics_keep_offsets_translations_and_real_interludes() {
    let lrc = "[ti:Fixture]\n[offset:+500]\n[00:02.50][00:20]A\n[00:03]A <00:03.3>B\n[00:03:00]甲乙\n[00:04]\n[00:05][Bridge] a < b\n[00:08]";
    let track = SubtitleTrack::parse("lrc", lrc).unwrap();
    assert_eq!(track.starts, [2000, 2500, 4500, 19500]);
    assert!(track.at(1999).is_none());
    assert_eq!(track.at(2000).as_deref(), Some("A"));
    assert_eq!(track.at(4200).as_deref(), Some("A B\n甲乙"));
    assert_eq!(track.at(4500).as_deref(), Some("[Bridge] a < b"));
    assert!(track.at(7500).is_none());
    assert_eq!(track.at(19500).as_deref(), Some("A"));
    let expanded = format!("{}{}", "[00:01]".repeat(512), "x".repeat(2500));
    assert!(SubtitleTrack::parse("lrc", &expanded).is_none());
    assert!(SubtitleTrack::parse("lrc", "[offset:NaN]\n[00:01]A").is_none());
}

fn session() -> Session {
    let mut session = Session::default();
    let id = session.begin().unwrap();
    assert!(session.observe(id, State::default()));
    session
}

fn command(session: &Session, action: SubtitleAction) -> Command {
    session.command(Action::Subtitle(action)).unwrap()
}

fn attach(
    deck: &mut Subtitles,
    session: &Session,
    slot: SubtitleSlot,
    text: &str,
    format: &str,
) -> bool {
    let command = command(session, SubtitleAction::Attach(slot));
    let track = SubtitleTrack::parse(format, text).unwrap();
    deck.input.enqueue(command, track, || Ok(())).unwrap();
    deck.apply(command)
}

#[test]
fn a_load_owns_both_slots_and_never_uses_an_unrelated_attachment() {
    let session = session();
    let command1 = command(&session, SubtitleAction::Attach(Primary));
    let mut deck = Subtitles::new(command1.id(), SubtitleInput::default());
    let command2 = command(&session, SubtitleAction::Attach(Primary));
    let parsed = || SubtitleTrack::parse("srt", SRT).unwrap();
    assert_eq!(
        deck.input.enqueue(command1, parsed(), || Err(Error::Busy)),
        Err(Error::Busy)
    );
    assert!(!deck.apply(command1));
    deck.input.enqueue(command1, parsed(), || Ok(())).unwrap();
    assert_eq!(
        deck.input.enqueue(command2, parsed(), || Ok(())),
        Err(Error::Busy)
    );
    assert!(!deck.apply(command2));
    assert!(deck.apply(command1));
    assert!(!deck.apply(command1));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));
    let snapshot = deck.snapshot(Duration::from_secs(1));
    assert_eq!(snapshot.primary.as_deref(), Some("你好"));
    assert_eq!(snapshot.secondary.as_deref(), Some("Second"));
    assert_eq!(snapshot.selected, [Some(1), Some(2)]);
    assert!(!format!("{snapshot:?}").contains("你好"));
    assert!(!deck.apply(command(
        &session,
        SubtitleAction::Select(Primary, Some(999))
    )));
    assert!(deck.apply(command(&session, SubtitleAction::Select(Primary, Some(2)))));
    assert_eq!(
        deck.snapshot(Duration::from_secs(1)).selected,
        [Some(2), Some(1)]
    );
    assert!(deck.apply(command(&session, SubtitleAction::Swap)));
    assert!(deck.apply(command(&session, SubtitleAction::Remove(1))));
    let after = deck.snapshot(Duration::from_secs(1));
    assert_eq!(after.selected, [None, Some(2)]);
    assert_eq!(after.tracks, [2]);
    assert!(after.primary.is_none());
    assert!(!deck.apply(command(&session, SubtitleAction::Remove(1))));
    assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    assert_eq!(deck.snapshot(Duration::from_secs(1)).tracks, [2, 3]);
    assert_eq!(
        Subtitles::default().snapshot(Duration::from_secs(1)),
        SubtitleSnapshot::default()
    );
}

#[test]
fn delay_and_seeks_follow_the_confirmed_clock_at_half_open_boundaries() {
    let session = session();
    let mut deck = Subtitles::new(
        command(&session, SubtitleAction::Swap).id(),
        SubtitleInput::default(),
    );
    assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    let word = |deck: &Subtitles, ms| deck.snapshot(Duration::from_millis(ms)).primary;
    assert!(word(&deck, 999).is_none());
    assert!(word(&deck, 1000).is_some());
    assert!(word(&deck, 3000).is_none());
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(100))));
    assert!(word(&deck, 1000).is_none());
    assert!(word(&deck, 3099).is_some());
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(-200))));
    assert!(word(&deck, 900).is_some());
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(i32::MAX))));
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 60_000);
    assert!(deck.apply(command(&session, SubtitleAction::ResetDelay)));
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 0);
    assert!(deck.apply(command(&session, SubtitleAction::Select(Primary, None))));
    assert!(word(&deck, 1200).is_none());
    assert_eq!(deck.snapshot(Duration::ZERO).tracks, [1]);
}

#[test]
fn overlapping_cues_restore_the_previous_line_and_never_run_ass_overrides() {
    let ass = "[Script Info]\n[Events]\nDialogue: 0,0:00:00.00,0:00:03.00,Default,,0,0,0,,{\\pos(0,0)}旧\\N行\nDialogue: 1,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\i1}新,行\n";
    let track = SubtitleTrack::parse("ASS", ass).unwrap();
    assert_eq!(track.at(0).as_deref(), Some("旧\n行"));
    assert_eq!(track.at(1500).as_deref(), Some("新,行"));
    assert_eq!(track.at(2000).as_deref(), Some("旧\n行"));
    assert!(track.at(3000).is_none());
    for extra in [
        "[Fonts]",
        "[Graphics]",
        "Audio File: ../other.wav",
        "Video File: https://host/",
        "Dialogue: bad",
    ] {
        assert!(SubtitleTrack::parse("ass", &format!("{ass}{extra}\n")).is_none());
    }
}

#[test]
fn cue_navigation_uses_actual_starts_not_restored_overlap_or_other_tracks() {
    let session = session();
    let mut deck = Subtitles::new(
        command(&session, SubtitleAction::Swap).id(),
        Default::default(),
    );
    let lines = "00:00:01,000 --> 00:00:04,000\n1 < 2, 3 > 1\n\n00:00:02,000 --> 00:00:03,000\nshort\n\n00:00:05,000 --> 00:00:06,000\nlast";
    assert!(attach(&mut deck, &session, Primary, lines, "srt"));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(100))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(1100).primary.as_deref(), Some("1 < 2, 3 > 1"));
    assert_eq!(at(1100).previous, None);
    assert_eq!(at(1100).next, Some(Duration::from_millis(2100)));
    // Playback advances while the panel is opened. Previous must leave
    // the current line instead of repeatedly seeking to its own start.
    assert_eq!(at(2101).previous, Some(Duration::from_millis(1100)));
    assert_eq!(at(3100).previous, Some(Duration::from_millis(2100)));
    assert_eq!(at(3100).next, Some(Duration::from_millis(5100)));
    assert!(deck.apply(command(&session, SubtitleAction::Select(Primary, None))));
    assert_eq!(
        deck.snapshot(Duration::ZERO).next,
        Some(Duration::from_millis(1100))
    );
}

#[test]
fn invalid_or_mislabeled_sources_are_refused_without_a_decoder() {
    for (ext, text) in [
        ("idx", SRT),
        ("srt", VTT),
        ("vtt", SRT),
        ("srt", "#EXTM3U\nhttps://host/"),
        ("srt", "# mpv EDL v0\n../other.mp4"),
        ("srt", "[playlist]\nFile1=another-file"),
        ("vtt", "WEBVTT\n\nnot a cue"),
        ("srt", "1\n00:60:00,000 --> 01:00:01,000\nbad"),
        ("srt", "00:00:02,000 --> 00:00:01,000\nbad"),
        ("ass", "[Script Info]\n[Events]\n"),
    ] {
        assert!(SubtitleTrack::parse(ext, text).is_none());
    }
    for suffix in ["\0", "\u{202e}", "\u{feff}"] {
        assert!(SubtitleTrack::parse("srt", &format!("{SRT}{suffix}")).is_none());
    }
}

#[test]
fn an_old_selection_or_a_full_track_list_cannot_replace_the_current_caption() {
    let mut session = session();
    let old = command(&session, SubtitleAction::Remove(1));
    let fresh = session.begin().unwrap();
    assert!(session.observe(fresh, State::default()));
    let mut deck = Subtitles::new(fresh, SubtitleInput::default());
    for _ in 0..MAX_TRACKS {
        assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    }
    let now = Duration::from_secs(1);
    let expected = deck.snapshot(now);
    assert!(!deck.apply(old));
    assert!(!attach(&mut deck, &session, Primary, VTT, "vtt"));
    assert_eq!(deck.snapshot(now), expected);
    assert!(deck.apply(command(&session, SubtitleAction::Remove(1))));
    assert!(attach(&mut deck, &session, Primary, VTT, "vtt"));
    assert_eq!(deck.snapshot(now).primary.as_deref(), Some("Second"));
}

#[test]
fn a_cue_at_zero_is_hidden_before_positive_delay_and_drawings_are_not_text() {
    let session = session();
    let mut deck = Subtitles::new(
        command(&session, SubtitleAction::Swap).id(),
        Default::default(),
    );
    assert!(attach(
        &mut deck,
        &session,
        Primary,
        "\u{feff}00:00:00,000 --> 00:00:01,000\nfirst",
        "srt"
    ));
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(100))));
    assert!(deck.snapshot(Duration::ZERO).primary.is_none());
    assert_eq!(
        deck.snapshot(Duration::from_millis(100)).primary.as_deref(),
        Some("first")
    );
    let drawing = "[Script Info]\n[Events]\nDialogue: 0,0:00:00.00,0:00:03.00,Default,,0,0,0,,{\\p1}m 0 1 l 2 3{\\p0}safe";
    assert_eq!(
        SubtitleTrack::parse("ssa", drawing)
            .unwrap()
            .at(0)
            .as_deref(),
        Some("safe")
    );
}

#[test]
fn ass_events_follow_the_declared_fields_and_keep_commas_in_spoken_text() {
    let ass = r"[Script Info]
[V4++ Styles]
Format: Name, Fontname, Fontsize
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginT, MarginB, Effect, Text
Dialogue: 1,0:00:00.20,0:00:01.30,Default,Guide,0,0,0,0,Banner,{\b1}北, 门{\b0}\NNorth, gate
Comment: 0,0:00:00.20,0:00:01.30,Default,Guide,0,0,0,0,,never spoken";
    let track = SubtitleTrack::parse("ass", ass).unwrap();
    assert_eq!(track.at(199), None);
    assert_eq!(track.at(200).as_deref(), Some("北, 门\nNorth, gate"));
    assert_eq!(track.at(1300), None);
    let ssa = "[Script Info]\n[Events]\nFormat: Marked, Name, Start, End, Text\nDialogue: Marked=0,Guide,0:00:01.23,0:00:02.34,东, 西";
    let track = SubtitleTrack::parse("ssa", ssa).unwrap();
    assert_eq!(track.starts, [1230]);
    assert_eq!(track.at(2339).as_deref(), Some("东, 西"));
    assert_eq!(track.at(2340), None);
}

#[test]
fn ass_comments_are_inert_and_only_explicit_drawing_spans_hide_text() {
    let ass = r"[Script Info]
[Events]
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{p1}展厅{\p1}m 0 0 l 1 1{\p0\pos(5,5)}北侧
Dialogue: 0,0:00:02.00,0:00:03.00,Default,,0,0,0,,{\p1}m 3 3 l 9 9
Dialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,{\t(0,300,\fs32\bord2)}下层";
    let track = SubtitleTrack::parse("ass", ass).unwrap();
    assert_eq!(track.at(0).as_deref(), Some("展厅北侧"));
    assert_eq!(track.starts, [0, 3000]);
    assert_eq!(track.at(2500), None);
    assert_eq!(track.at(3000).as_deref(), Some("下层"));
}

#[test]
fn literal_backslashes_do_not_reject_the_entire_ass_track() {
    let ass = r"[Script Info]
[Events]
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,集合 A \ B\N分区 C:\Data\Plan
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,反斜杠 \";
    let track = SubtitleTrack::parse("ass", ass).unwrap();
    assert_eq!(
        track.at(0).as_deref(),
        Some("集合 A \\ B\n分区 C:\\Data\\Plan")
    );
    assert_eq!(track.at(2000).as_deref(), Some("反斜杠 \\"));
}

#[test]
fn ambiguous_ass_event_headers_cannot_silently_fall_back_to_fixed_columns() {
    for columns in [
        "Layer, Start, Start, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
        "Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Text, Effect",
        "Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Name",
    ] {
        let source = format!(
            "[Script Info]\n[Events]\nFormat: {columns}\nDialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,不应显示"
        );
        assert!(SubtitleTrack::parse("ass", &source).is_none());
    }
}

#[test]
fn an_embedded_track_and_a_primary_file_replace_each_other() {
    let session = session();
    let action = |id| command(&session, SubtitleAction::Embedded(id));
    let write = |name: &str, value: &str| Some(["set", name, value].map(str::to_owned));
    let mut deck = Subtitles::new(action(None).id(), SubtitleInput::default());
    assert!(!deck.apply(action(Some(1))));
    deck.embedded_tracks(&[iris_mpv::Track {
        kind: iris_mpv::TrackKind::Subtitle,
        id: 1,
        language: "jpn".to_owned(),
        title: String::new(),
    }]);
    assert!(deck.take_embedded_change() && !deck.take_embedded_change());
    assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));

    assert!(!deck.apply(action(Some(2))));
    assert!(deck.apply(action(Some(1))));
    let show = SubtitleAction::Embedded(Some(1));
    assert_eq!(deck.player_write(show), write("sid", "1"));
    deck.embedded_selected(Some(1));
    assert_eq!(deck.player_write(show), None);
    let snapshot = deck.snapshot(Duration::from_secs(1));
    assert_eq!(snapshot.embedded_selected, Some(1));
    assert!(deck.take_embedded_change());
    deck.embedded_text(" 山谷\n黄昏 ");
    deck.embedded_text("山谷\n黄昏");
    assert!(deck.take_embedded_change() && !deck.take_embedded_change());
    let says = |deck: &Subtitles| deck.snapshot(Duration::ZERO).embedded_text;
    assert_eq!(says(&deck).as_deref(), Some("山谷\n黄昏"));
    deck.embedded_text("\u{202e}山");
    assert_eq!(says(&deck), None);
    deck.embedded_text("山");
    assert_eq!(snapshot.selected, [None, Some(2)]);

    let external = SubtitleAction::Select(Primary, Some(1));
    assert!(deck.apply(command(&session, external)));
    assert_eq!(deck.player_write(external), write("sid", "no"));
    let delay = SubtitleAction::DelayByMs(-250);
    assert!(deck.apply(command(&session, delay)));
    assert_eq!(deck.player_write(delay), write("sub-delay", "-0.250"));

    // Clearing all tracks (including embedded) must reset delay_ms consistently with snapshot().
    assert!(deck.apply(command(&session, SubtitleAction::Remove(1))));
    assert!(deck.apply(command(&session, SubtitleAction::Remove(2))));
    deck.embedded_tracks(&[]);
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 0);
    // Re-attaching an embedded track afterwards must stay at 0 ms, not leak the stale -250 ms.
    deck.embedded_tracks(&[iris_mpv::Track {
        kind: iris_mpv::TrackKind::Subtitle,
        id: 3,
        language: "eng".to_owned(),
        title: String::new(),
    }]);
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 0);
}
