use super::*;
use SubtitleSlot::Primary;
use iris_core::{Session, State};

const SRT: &str = "1\r\n00:00:01,000 --> 00:00:03,000\r\n你好\r\n";
const VTT: &str = "WEBVTT\n\ncue-1\n00:01.000 --> 00:02.250 align:start\n<b>Second</b>\n";

#[test]
fn timed_lyrics_keep_offsets_translations_and_real_interludes() {
    let lrc = "[ti:Fixture]\n[offset:+500]\n[00:02.50][00:20]A\n[00:03]A <00:03.3>B\n[00:03:00]甲乙\n[00:04]\n[00:05][Bridge] a < b\n[00:08]";
    let track = SubtitleTrack::parse("lrc", lrc).unwrap();
    assert_eq!(track.starts, [2000, 2500, 4500, 19500]);
    assert!(track.at(1999).is_none() && track.at(2000).as_deref() == Some("A"));
    assert_eq!(track.at(4200).as_deref(), Some("A B\n甲乙"));
    assert_eq!(track.at(4500).as_deref(), Some("[Bridge] a < b"));
    assert!(track.at(7500).is_none() && track.at(19500).as_deref() == Some("A"));
    let expanded = format!("{}{}", "[00:01]".repeat(512), "x".repeat(2500));
    assert!(SubtitleTrack::parse("lrc", &expanded).is_none());
    let tags: String = (0..512)
        .map(|i| format!("[{:02}:{:02}.00]", i / 60, i % 60))
        .collect();
    let owned_dos = format!("{tags}<00:01.00>{}", "x".repeat(2500));
    assert!(
        owned_dos.len() < MAX_SUBTITLE_BYTES / 8
            && SubtitleTrack::parse("lrc", &owned_dos).is_none()
    );
    let cjk_ws = "\u{3000}[\u{3000}offset\u{00a0}:\u{3000}+100\u{00a0}]\u{3000}\n\u{3000}[00:01.00]\u{3000}[00:05.00]\u{00a0}歌词\u{3000}";
    let cjk = SubtitleTrack::parse("lrc", cjk_ws).unwrap();
    assert_eq!(
        (
            cjk.starts.as_slice(),
            cjk.at(900).as_deref(),
            cjk.at(4900).as_deref()
        ),
        (&[900, 4900][..], Some("歌词"), Some("歌词"))
    );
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

fn sub_track(id: u32, lang: &str) -> iris_mpv::Track {
    iris_mpv::Track {
        kind: iris_mpv::TrackKind::Subtitle,
        id,
        language: lang.to_owned(),
        title: String::new(),
    }
}

#[test]
fn a_load_owns_both_slots_and_never_uses_an_unrelated_attachment() {
    let (session, mut deck) = active_deck(false);
    let command1 = command(&session, SubtitleAction::Attach(Primary));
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
    assert!(deck.apply(command1) && !deck.apply(command1));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));
    let t1 = Duration::from_secs(1);
    let snap = deck.snapshot(t1);
    assert_eq!(snap.primary.as_deref(), Some("你好"));
    assert_eq!(snap.secondary.as_deref(), Some("Second"));
    assert_eq!(snap.selected, [Some(1), Some(2)]);
    assert!(!format!("{snap:?}").contains("你好"));
    assert!(!deck.apply(command(
        &session,
        SubtitleAction::Select(Primary, Some(999))
    )));
    assert!(deck.apply(command(&session, SubtitleAction::Select(Primary, Some(2)))));
    assert_eq!(deck.snapshot(t1).selected, [Some(2), Some(1)]);
    assert!(deck.apply(command(&session, SubtitleAction::Swap)));
    assert!(deck.apply(command(&session, SubtitleAction::Remove(1))));
    let after = deck.snapshot(t1);
    assert_eq!(
        (after.selected, after.tracks.as_slice()),
        ([None, Some(2)], &[2][..])
    );
    assert!(after.primary.is_none());
    assert!(!deck.apply(command(&session, SubtitleAction::Remove(1))));
    assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    assert_eq!(deck.snapshot(t1).tracks, [2, 3]);
    assert_eq!(
        Subtitles::default().snapshot(t1),
        SubtitleSnapshot::default()
    );
}

#[test]
fn delay_and_seeks_follow_the_confirmed_clock_at_half_open_boundaries() {
    let (session, mut deck) = active_deck(false);
    assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    let word = |deck: &Subtitles, ms| deck.snapshot(Duration::from_millis(ms)).primary;
    assert!(
        word(&deck, 999).is_none() && word(&deck, 1000).is_some() && word(&deck, 3000).is_none()
    );
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(100))));
    assert!(word(&deck, 1000).is_none() && word(&deck, 3099).is_some());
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
    let (session, mut deck) = active_deck(false);
    let lines = "00:00:01,000 --> 00:00:04,000\n1 < 2, 3 > 1\n\n00:00:02,000 --> 00:00:03,000\nshort\n\n00:00:05,000 --> 00:00:06,000\nlast";
    assert!(attach(&mut deck, &session, Primary, lines, "srt"));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));
    assert!(deck.apply(command(&session, SubtitleAction::DelayByMs(100))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(1100).primary.as_deref(), Some("1 < 2, 3 > 1"));
    assert_eq!(
        (at(1100).previous, at(1100).next),
        (None, Some(Duration::from_millis(2100)))
    );
    assert_eq!(at(2101).previous, Some(Duration::from_millis(1100)));
    assert_eq!(
        (at(3100).previous, at(3100).next),
        (
            Some(Duration::from_millis(2100)),
            Some(Duration::from_millis(5100))
        )
    );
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
    let (session, mut deck) = active_deck(false);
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
fn an_embedded_primary_never_exposes_secondary_timestamps_as_primary_seek_targets() {
    let (session, mut deck) = active_deck(false);
    deck.embedded_tracks(&[sub_track(2, "eng")]);
    deck.embedded_selected(Some(2));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));
    assert_eq!(deck.snapshot(Duration::ZERO).next, None);
    assert_eq!(
        deck.snapshot(Duration::from_secs(1)).secondary.as_deref(),
        Some("Second")
    );
    assert_eq!(deck.snapshot(Duration::from_secs(3)).previous, None);
    deck.embedded_selected(None);
    assert_eq!(
        deck.snapshot(Duration::ZERO).next,
        Some(Duration::from_secs(1))
    );
}

#[test]
fn delayed_external_line_requests_recheck_the_selection_and_resolve_the_latest_neighbor() {
    let (session, mut deck) = active_deck(false);
    assert!(attach(
        &mut deck,
        &session,
        Primary,
        "[00:01]a\n[00:02]b\n[00:03]c",
        "lrc"
    ));
    let duration = Some(Duration::from_secs(4));
    assert_eq!(deck.snapshot(Duration::ZERO).seek_line(true, None), None);
    let request = deck
        .snapshot(Duration::ZERO)
        .seek_line(true, duration)
        .unwrap();
    let next = |deck: &Subtitles, at| deck.resolve_line(request, Duration::from_secs(at), duration);
    assert_eq!(next(&deck, 0), Some(Action::Seek(Duration::from_secs(1))));
    assert_eq!(next(&deck, 1), Some(Action::Seek(Duration::from_secs(2))));
    assert_eq!(next(&deck, 3), None);
    for selected in [None, Some(1)] {
        assert!(deck.apply(command(&session, SubtitleAction::Select(Primary, selected))));
    }
    assert_eq!(next(&deck, 0), None);
}

#[test]
fn queued_embedded_choices_are_bound_to_the_menu_before_dispatch() {
    for restored in [false, true] {
        let (session, mut deck) = active_deck(false);
        deck.embedded_tracks(&[sub_track(1, "eng")]);
        let old = command(
            &session,
            deck.snapshot(Duration::ZERO).select_embedded(Some(1)),
        );
        deck.embedded_tracks(&[sub_track(1, "eng")]);
        assert!(deck.prepare(old).is_some());
        deck.embedded_tracks(&[sub_track(1, "ja")]);
        if restored {
            deck.embedded_tracks(&[sub_track(1, "eng")]);
        }
        assert!(deck.prepare(old).is_none());
    }
}

#[test]
fn an_in_flight_embedded_choice_cannot_replace_the_external_pair_after_track_reuse() {
    for change in [0, 1, 2] {
        let (session, mut deck) = active_deck(false);
        deck.embedded_tracks(&[sub_track(1, "eng")]);
        assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
        assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));
        let select = command(
            &session,
            deck.snapshot(Duration::ZERO).select_embedded(Some(1)),
        );
        let edit = deck.prepare(select).unwrap();
        if change == 0 {
            deck.embedded_tracks(&[]);
        } else {
            deck.embedded_tracks(&[sub_track(1, "ja")]);
            if change == 2 {
                deck.embedded_tracks(&[sub_track(1, "eng")]);
            }
        }
        deck.embedded_selected(Some(1));
        deck.embedded_text("late");
        assert!(!deck.confirmed(&edit));
        assert!(!deck.commit(edit));
        let shown = deck.snapshot(Duration::from_secs(1));
        assert_eq!(shown.selected, [Some(1), Some(2)]);
        assert_eq!(shown.primary.as_deref(), Some("你好"));
        assert_eq!(shown.secondary.as_deref(), Some("Second"));
        assert!(shown.embedded_selected.is_none() && shown.embedded_text.is_none());
        assert_eq!(
            deck.snapshot(Duration::ZERO).next,
            Some(Duration::from_secs(1))
        );
    }
}

#[test]
fn reused_embedded_ids_cannot_show_text_from_the_previous_track() {
    let (_, mut deck) = active_deck(false);
    deck.embedded_tracks(&[sub_track(1, "eng")]);
    deck.embedded_selected(Some(1));
    deck.embedded_text("old cue");
    deck.embedded_tracks(&[sub_track(1, "eng"), sub_track(2, "es")]);
    assert_eq!(
        deck.snapshot(Duration::ZERO).embedded_text.as_deref(),
        Some("old cue")
    );
    deck.embedded_tracks(&[sub_track(1, "ja")]);
    assert!(deck.snapshot(Duration::ZERO).embedded_text.is_none());
}

#[test]
fn an_embedded_track_and_a_primary_file_replace_each_other() {
    let (session, mut deck) = active_deck(false);
    let choose = |menu: &SubtitleSnapshot, id| command(&session, menu.select_embedded(id));
    let write = |name: &str, value: &str| Some(["set", name, value].map(str::to_owned));
    assert!(!deck.apply(choose(&deck.snapshot(Duration::ZERO), Some(1))));
    deck.embedded_tracks(&[sub_track(1, "jpn")]);
    let menu = deck.snapshot(Duration::ZERO);
    let action = |id| choose(&menu, id);
    assert!(deck.take_embedded_change() && !deck.take_embedded_change());
    assert!(attach(&mut deck, &session, Primary, SRT, "srt"));
    assert!(attach(&mut deck, &session, Secondary, VTT, "vtt"));

    assert!(!deck.apply(action(Some(2))));
    let show = deck.prepare(action(Some(1))).unwrap();
    assert_eq!(deck.player_write(&show), write("sid", "1"));
    assert!(!deck.confirmed(&show));
    assert_eq!(deck.snapshot(Duration::ZERO).selected, [Some(1), Some(2)]);
    deck.embedded_selected(Some(1));
    assert_eq!(deck.player_write(&show), None);
    assert!(deck.confirmed(&show) && deck.commit(show));
    let snapshot = deck.snapshot(Duration::from_secs(1));
    assert_eq!(snapshot.embedded_selected, Some(1));
    assert!(deck.take_embedded_change());
    deck.embedded_text(" 山谷\n黄昏 ");
    deck.embedded_text("山谷\n黄昏");
    assert!(deck.take_embedded_change() && !deck.take_embedded_change());
    assert_eq!(
        deck.snapshot(Duration::ZERO).embedded_text.as_deref(),
        Some("山谷\n黄昏")
    );
    deck.embedded_text("\u{202e}山");
    assert_eq!(deck.snapshot(Duration::ZERO).embedded_text, None);
    deck.embedded_text("山");
    assert_eq!(snapshot.selected, [None, Some(2)]);

    let external = SubtitleAction::Select(Primary, Some(1));
    let external = deck.prepare(command(&session, external)).unwrap();
    assert_eq!(deck.player_write(&external), write("sid", "no"));
    assert!(!deck.confirmed(&external));
    deck.embedded_selected(None);
    assert!(deck.confirmed(&external) && deck.commit(external));
    let delay = deck
        .prepare(command(&session, SubtitleAction::DelayByMs(-250)))
        .unwrap();
    assert_eq!(deck.player_write(&delay), write("sub-delay", "-0.250"));
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 0);
    assert!(deck.commit(delay));

    assert!(deck.apply(command(&session, SubtitleAction::Remove(1))));
    assert!(deck.apply(command(&session, SubtitleAction::Remove(2))));
    deck.embedded_tracks(&[]);
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 0);
    deck.embedded_tracks(&[sub_track(3, "eng")]);
    assert_eq!(deck.snapshot(Duration::ZERO).delay_ms, 0);
}

#[test]
fn ass_bare_p_tag_exits_drawing_mode_and_unclosed_brace_stays_literal_text() {
    let ass = r"[Script Info]
[Events]
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\p1}m 0 0 l 5 5{\p}恢复显示
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,集合 S = {1, 2, 3";
    let track = SubtitleTrack::parse("ass", ass).expect("ASS with bare \\p and unclosed {");
    assert_eq!(track.at(500).as_deref(), Some("恢复显示"));
    assert_eq!(track.at(2500).as_deref(), Some("集合 S = {1, 2, 3"));
}

#[test]
fn webvtt_inline_karaoke_timestamps_strip_cleanly_and_math_inequalities_survive() {
    let vtt = "WEBVTT\n\n00:01.000 --> 00:02.000\n<b >Never</b > <00:01.250>gonna <00:00:01.500>give\n\n00:02.000 --> 00:03.000\nif a <b then c > d and x </b + 1 > 0\n";
    let track = SubtitleTrack::parse("vtt", vtt).unwrap();
    assert_eq!(track.at(1500).as_deref(), Some("Never gonna give"));
    assert_eq!(
        track.at(2000).as_deref(),
        Some("if a <b then c > d and x </b + 1 > 0")
    );
}

fn active_deck(song: bool) -> (Session, Subtitles) {
    let mut s = Session::default();
    let id = s.begin().unwrap();
    assert!(s.observe(id, State::default()));
    let mut deck = Subtitles::new(id, Default::default());
    if song {
        deck.refresh_song(true, false);
    }
    (s, deck)
}

fn add_raw(s: &Session, deck: &mut Subtitles, slot: SubtitleSlot, track: SubtitleTrack) -> bool {
    let cmd = command(s, SubtitleAction::Attach(slot));
    deck.input.enqueue(cmd, track, || Ok(())).unwrap();
    deck.apply(cmd)
}

#[test]
fn only_confirmed_audio_can_show_tags_lyrics_or_cover() {
    let (_, mut deck) = active_deck(false);
    for (k, v) in [
        ("title", "  合成样例  "),
        ("artist", "乐手"),
        ("album", "唱片"),
        ("lyrics", "[00:01]词\n[00:02]句"),
    ] {
        deck.metadata(&format!("metadata/by-key/{k}"), Some(v.into()));
    }
    deck.refresh_song(false, true);
    let first = deck.snapshot(Duration::ZERO);
    assert!(first.song.is_none() && first.tracks.is_empty());
    assert!(deck.refresh_song(true, false));
    let snapshot = deck.snapshot(Duration::from_secs(1));
    assert!(!format!("{snapshot:?}").contains("合成样例"));
    let song = snapshot.song.unwrap();
    assert_eq!(song.title.as_deref(), Some("合成样例"));
    assert_eq!(song.artist.as_deref(), Some("乐手"));
    assert_eq!(song.album.as_deref(), Some("唱片"));
    assert!(!song.cover && song.embedded == Some(1));
    assert!(song.rows[0].active && song.rows[0].primary.as_deref() == Some("词"));
    assert!(!deck.refresh_song(true, false) && deck.refresh_song(true, true));
    assert!(deck.snapshot(Duration::ZERO).song.unwrap().cover);
    assert!(deck.refresh_song(false, false));
    assert!(deck.snapshot(Duration::ZERO).song.is_none());
    assert!(deck.snapshot(Duration::ZERO).tracks.is_empty());
}

#[test]
fn no_words_and_hostile_or_absent_tags_leave_audio_playable() {
    let (_, mut deck) = active_deck(false);
    for val in [
        "bad\nlabel",
        "\u{202e}title",
        "http://invalid/",
        "/private/path",
        " ",
    ] {
        deck.metadata("metadata/by-key/title", Some(val.into()));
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
    let (s, mut deck) = active_deck(false);
    let plain = || SubtitleTrack::parse("txt", "first\nsecond").unwrap();
    assert!(!add_raw(&s, &mut deck, Primary, plain()));
    deck.metadata("metadata/by-key/lyrics", Some("unclocked text".into()));
    deck.refresh_song(true, false);
    let initial = deck.snapshot(Duration::ZERO).song.unwrap();
    assert_eq!(initial.plain[0].as_deref(), Some("unclocked text"));
    assert!(deck.apply(command(&s, SubtitleAction::Remove(1))));
    deck.metadata("metadata/by-key/lyrics", Some("unclocked text".into()));
    deck.refresh_song(true, false);
    assert!(deck.snapshot(Duration::ZERO).tracks.is_empty());
    assert!(add_raw(&s, &mut deck, Primary, plain()));
    let now = deck.snapshot(Duration::from_secs(1));
    assert_eq!(now.song.unwrap().plain[0].as_deref(), Some("first\nsecond"));
    assert!(now.next.is_none() && now.previous.is_none());
}

#[test]
fn centered_rows_follow_selection_offset_and_translation() {
    let (s, mut deck) = active_deck(true);
    let lrc = "[00:01]1\n[00:02]2\n[00:03]3\n[00:04]4\n[00:05]5\n[00:06]6\n[00:07]7";
    assert!(attach(&mut deck, &s, Primary, lrc, "lrc"));
    assert!(attach(&mut deck, &s, Secondary, "[00:04]四", "lrc"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(200))));
    let at = deck.snapshot(Duration::from_millis(4240)).song.unwrap();
    assert_eq!(at.rows.len(), 5);
    assert!(at.rows[2].active && at.rows[2].time == Duration::from_millis(4200));
    assert_eq!(at.rows[2].primary.as_deref(), Some("4"));
    assert_eq!(at.rows[2].secondary.as_deref(), Some("四"));
    assert!(deck.apply(command(&s, SubtitleAction::Swap)));
    let swapped = deck.snapshot(Duration::from_millis(4240)).song.unwrap();
    assert_eq!(swapped.rows.len(), 1);
    assert_eq!(swapped.rows[0].primary.as_deref(), Some("四"));
    assert_eq!(swapped.rows[0].secondary.as_deref(), Some("4"));
}

#[test]
fn embedded_subrip_and_webvtt_share_the_same_verified_timeline() {
    let srt = "1\n00:00:01,000 --> 00:00:02,000\nLine";
    let vtt = "\u{feff}WEBVTT\n\n00:01.000 --> 00:02.000\nLine";
    for (key, words) in [("lyrics-eng", srt), ("unsyncedlyrics", vtt)] {
        let (_, mut deck) = active_deck(false);
        deck.metadata(&format!("metadata/by-key/{key}"), Some(words.into()));
        assert!(deck.refresh_song(true, false));
        let at = |ms| deck.snapshot(Duration::from_millis(ms));
        assert!(at(999).primary.is_none() && at(1000).primary.as_deref() == Some("Line"));
        assert!(at(2000).primary.is_none() && !at(2000).song.unwrap().rows[0].active);
    }
}

#[test]
fn unknown_tags_do_not_supply_content_and_late_lyrics_respect_explicit_selection() {
    let (s, mut deck) = active_deck(false);
    deck.metadata(
        "metadata/by-key/cover",
        Some("https://invalid/cover".into()),
    );
    deck.metadata("metadata/by-key/filename", Some("/unselected".into()));
    deck.refresh_song(true, false);
    assert!(attach(&mut deck, &s, Primary, "[00:00]picked", "lrc"));
    let song = deck.snapshot(Duration::ZERO).song.unwrap();
    assert!(song.title.is_none() && !song.cover);
    deck.metadata("metadata/by-key/lyrics", Some("[00:00]embedded".into()));
    assert!(deck.refresh_song(true, false));
    let snap = deck.snapshot(Duration::ZERO);
    assert_eq!(snap.selected, [Some(1), None]);
    assert_eq!(snap.primary.as_deref(), Some("picked"));
    assert_eq!(snap.song.unwrap().embedded, Some(2));
}

#[test]
fn advanced_lyrics_keep_one_reachable_zero_target_and_the_actual_translation() {
    let (s, mut deck) = active_deck(true);
    let main = "[00:00.0]over\n[00:00.4]first\n[00:01.5]second\n[00:02.0]third";
    let other = "[00:00.0]old translation\n[00:00.8]match\n[00:01.6]next";
    assert!(attach(&mut deck, &s, Primary, main, "lrc"));
    assert!(attach(&mut deck, &s, Secondary, other, "lrc"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(-1000))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(0).primary.as_deref(), Some("first"));
    assert_eq!(at(0).secondary.as_deref(), Some("match"));
    let rows = at(750).song.unwrap().rows;
    let times: Vec<_> = rows.iter().map(|r| r.time.as_millis()).collect();
    assert_eq!(times, [0, 500, 1000]);
    assert_eq!(rows[0].primary.as_deref(), Some("first"));
    assert_eq!(rows[0].secondary.as_deref(), Some("match"));
    for row in rows {
        assert_eq!(row.primary, deck.snapshot(row.time).primary);
        let clicked = deck.snapshot(row.seek);
        assert_eq!(row.primary, clicked.primary);
        assert_eq!(row.secondary, clicked.secondary);
    }
    assert!(at(499).previous.is_none() && at(500).previous == Some(Duration::ZERO));
    assert_eq!(at(501).previous, Some(Duration::ZERO));
    assert_eq!(at(0).next, Some(Duration::from_millis(500)));
}

#[test]
fn an_ended_cue_before_zero_cannot_be_reached_from_a_gap_or_a_later_verse() {
    let (s, mut deck) = active_deck(true);
    let words = "00:00:00,000 --> 00:00:00,500\nearly\n\n00:00:01,000 --> 00:00:01,500\nlater";
    assert!(attach(&mut deck, &s, Primary, words, "srt"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(-500))));
    let at = |ms| deck.snapshot(Duration::from_millis(ms));
    assert!(at(0).primary.is_none() && at(0).next == Some(Duration::from_millis(500)));
    assert!(at(1).previous.is_none() && at(501).previous.is_none());
    assert_eq!(at(1000).previous, Some(Duration::from_millis(500)));
    let rows = at(100).song.unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].time, Duration::from_millis(500));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(-1000))));
    assert!(
        deck.snapshot(Duration::from_millis(3000))
            .previous
            .is_none()
    );
    assert!(deck.snapshot(Duration::ZERO).song.unwrap().rows.is_empty());
    assert!(deck.apply(command(&s, SubtitleAction::ResetDelay)));
    let restored = deck.snapshot(Duration::ZERO);
    assert_eq!(restored.primary.as_deref(), Some("early"));
    assert_eq!(restored.song.unwrap().rows.len(), 2);
}

#[test]
fn a_clipped_overlap_must_use_the_line_visible_at_zero_after_the_other_ends() {
    let (s, mut deck) = active_deck(true);
    let lines = "WEBVTT\n\n00:00.000 --> 00:02.000\nlong\n\n00:00.200 --> 00:00.800\nshort\n\n00:02.100 --> 00:03.000\nlast";
    assert!(attach(&mut deck, &s, Secondary, lines, "vtt"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(-1000))));
    let now = deck.snapshot(Duration::from_millis(100));
    assert_eq!(now.secondary.as_deref(), Some("long"));
    assert!(now.previous.is_none());
    let rows = now.song.unwrap().rows;
    assert_eq!(rows.len(), 2);
    assert!(rows[0].active && rows[0].secondary.as_deref() == Some("long"));
    assert_eq!(rows[0].time, Duration::ZERO);
    assert_eq!(rows[1].time, Duration::from_millis(1100));
    assert!(deck.apply(command(&s, SubtitleAction::Swap)));
    assert_eq!(
        deck.snapshot(Duration::from_millis(1100))
            .primary
            .as_deref(),
        Some("last")
    );
}

#[test]
fn a_verse_hidden_at_zero_can_only_seek_to_its_actual_reappearance() {
    let (s, mut deck) = active_deck(true);
    let lines = "00:00:00,000 --> 00:00:04,000\nlong\n\n00:00:00,200 --> 00:00:02,000\nshort\n\n00:00:04,500 --> 00:00:05,000\nlast";
    assert!(attach(&mut deck, &s, Primary, lines, "srt"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(-1000))));
    assert_eq!(
        deck.snapshot(Duration::ZERO).primary.as_deref(),
        Some("short")
    );
    let later = deck.snapshot(Duration::from_millis(1250));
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
    let (s, mut deck) = active_deck(true);
    let lines = "00:00:00,000 --> 00:00:04,000\nlong\n\n00:00:00,000 --> 00:00:02,000\nshort";
    assert!(attach(&mut deck, &s, Primary, lines, "srt"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(200))));
    let later = deck.snapshot(Duration::from_millis(2400));
    assert_eq!(later.previous, Some(Duration::from_millis(200)));
    let rows = later.song.unwrap().rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].time, Duration::from_millis(200));
    assert_eq!(rows[0].primary.as_deref(), Some("short"));
    assert_eq!(rows[1].time, Duration::from_millis(2200));
    assert!(rows[1].active && rows[1].primary.as_deref() == Some("long"));
}

#[test]
fn file_advance_and_user_delay_cancel_before_clipping_the_first_cues() {
    let (s, mut deck) = active_deck(true);
    let src = "[offset:+1000]\n[00:00.00]入口\n[00:00.50]走廊\n[00:01.50]出口";
    assert!(attach(&mut deck, &s, Primary, src, "lrc"));
    let at = |deck: &Subtitles, ms| deck.snapshot(Duration::from_millis(ms));
    assert_eq!(at(&deck, 0).primary.as_deref(), Some("走廊"));
    assert_eq!(at(&deck, 0).next, Some(Duration::from_millis(500)));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(1000))));
    assert_eq!(at(&deck, 0).primary.as_deref(), Some("入口"));
    assert_eq!(at(&deck, 499).primary.as_deref(), Some("入口"));
    assert_eq!(at(&deck, 500).primary.as_deref(), Some("走廊"));
    assert_eq!(at(&deck, 500).previous, Some(Duration::ZERO));
    assert_eq!(at(&deck, 500).next, Some(Duration::from_millis(1500)));
    let times: Vec<_> = at(&deck, 0)
        .song
        .unwrap()
        .rows
        .iter()
        .map(|r| r.time.as_millis())
        .collect();
    assert_eq!(times, [0, 500, 1500]);
    assert!(deck.apply(command(&s, SubtitleAction::ResetDelay)));
    assert_eq!(at(&deck, 0).primary.as_deref(), Some("走廊"));
    assert!(at(&deck, 100).previous.is_none());
    let trans = "[offset:+1000]\n[00:00.70]Hall\n[00:01.00]Exit";
    assert!(attach(&mut deck, &s, Secondary, trans, "lrc"));
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(200))));
    let first = &at(&deck, 1100).song.unwrap().rows[0];
    assert_eq!(first.seek, Duration::ZERO);
    assert_eq!(first.primary.as_deref(), Some("走廊"));
    assert_eq!(first.secondary.as_deref(), Some("Hall"));
    assert_eq!(deck.snapshot(first.seek).secondary, first.secondary);
}

#[test]
fn clicking_a_bilingual_row_finds_both_displayed_lines_across_overlap_and_swap() {
    let (s, mut deck) = active_deck(true);
    let main = "[Script Info]\n[Events]\nDialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,{\\pos(10,20)}仓库\\N东门\nDialogue: 1,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\i1}短时关闭{\\i0}";
    let other = "[00:00.00]East door\n[00:01.50]Check access\n[00:03]Open";
    assert!(attach(&mut deck, &s, Primary, main, "ass"));
    assert!(attach(&mut deck, &s, Secondary, other, "lrc"));
    let check = |deck: &Subtitles, now, target| {
        let view = deck.snapshot(Duration::from_millis(now));
        let row = view
            .song
            .unwrap()
            .rows
            .into_iter()
            .find(|r| r.active)
            .unwrap();
        assert_eq!(row.primary, view.primary);
        assert_eq!(row.secondary, view.secondary);
        let landed = deck.snapshot(row.seek);
        assert_eq!(landed.primary, row.primary);
        assert_eq!(landed.secondary, row.secondary);
        assert_eq!(row.seek, Duration::from_millis(target));
    };
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(200))));
    for (now, target) in [(1800, 1700), (2500, 2200), (3300, 3200)] {
        check(&deck, now, target);
    }
    assert_eq!(
        deck.snapshot(Duration::from_millis(2500)).previous,
        Some(Duration::from_millis(1200))
    );
    assert!(deck.apply(command(&s, SubtitleAction::DelayByMs(-700))));
    check(&deck, 200, 0);
    check(&deck, 2000, 1500);
    assert!(deck.apply(command(&s, SubtitleAction::Swap)));
    check(&deck, 2000, 1500);
}

#[test]
fn a_secondary_gap_does_not_summon_an_earlier_caption_on_click() {
    let (s, mut deck) = active_deck(true);
    assert!(attach(&mut deck, &s, Primary, "[00:00]Map", "lrc"));
    assert!(attach(
        &mut deck,
        &s,
        Secondary,
        "00:00:00,000 --> 00:00:01,000\n入口",
        "srt"
    ));
    let row = &deck
        .snapshot(Duration::from_millis(1500))
        .song
        .unwrap()
        .rows[0];
    assert!(row.secondary.is_none() && deck.snapshot(row.seek).secondary.is_none());
    assert_eq!(row.seek, Duration::from_secs(1));
}
