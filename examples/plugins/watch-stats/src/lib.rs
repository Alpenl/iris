//! Per-window session timer & media telemetry inspector: no network or filesystem
//! capability. Demonstrates v0.0.9 rich `PlaybackSnapshot` fields, safe `HostCommand`
//! actions, `iris-plugin-sdk` UI builders, and deterministic `MockHost` unit tests.
use iris_plugin_sdk::{
    api::{
        MediaKind,
        v2::{
            ErrorCode, HostCommand, HostEvent,
            source::{PlaybackSnapshot, TrackSummary},
        },
    },
    client::Host,
    serde_json::Value,
    ui::{
        SectionBuilder, SidebarBuilder, StatusBadgeBuilder, button_spec, icon_button_spec, toast,
    },
    window::WindowMap,
};

const MAX_TICK_GAP_MS: u64 = 5_000;
const MAX_AB_HORIZON_SECS: f64 = 7.0 * 86_400.0;
const AB_LOOP_WINDOW_SECS: f64 = 15.0;

#[derive(Default)]
pub struct Stats {
    windows: WindowMap<WindowState>,
}

#[derive(Default)]
struct WindowState {
    last_tick_ms: Option<u64>,
    watched_ms: u64,
    snapshot: Option<PlaybackSnapshot>,
}

impl WindowState {
    fn accumulate(&mut self, now_ms: u64) {
        if let Some(last) = self.last_tick_ms {
            self.watched_ms = self
                .watched_ms
                .saturating_add(now_ms.saturating_sub(last).min(MAX_TICK_GAP_MS));
        }
    }

    fn apply_snapshot(&mut self, snapshot: PlaybackSnapshot, now_ms: u64, reset_clock: bool) {
        if reset_clock {
            self.last_tick_ms = None;
        }
        let active_media = snapshot.media.is_some() || snapshot.uri.is_some();
        if snapshot.paused || !active_media {
            self.accumulate(now_ms);
            self.last_tick_ms = None;
        } else if self.last_tick_ms.is_none() {
            self.last_tick_ms = Some(now_ms);
        }
        self.snapshot = Some(snapshot);
    }

    fn render_ui(&self) -> Vec<HostCommand> {
        let snap = self.snapshot.as_ref();
        let watched_secs = self.watched_ms / 1000;
        let badge = StatusBadgeBuilder::new("watch-timer", format_badge_text(watched_secs, snap))
            .tooltip("点击重置当前窗口观影计时")
            .accent(snap.is_some_and(|s| s.ab_start.is_some()))
            .action("reset")
            .into_command();
        let sidebar = build_sidebar(watched_secs, snap).into_command();
        vec![badge, sidebar]
    }
}

impl Stats {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::WindowClosed { window } => {
                self.windows.remove(window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.windows.clear();
                Ok(Vec::new())
            }
            HostEvent::Init { .. } => Ok(Vec::new()),
            HostEvent::Window {
                window,
                generation,
                body,
            } => self
                .windows
                .route(
                    window,
                    generation,
                    |state, _, _| state.last_tick_ms = None,
                    |state| handle_window_event(state, *body, host),
                )
                .unwrap_or_else(|| Ok(Vec::new())),
            _ => Ok(Vec::new()),
        }
    }
}

fn handle_window_event(
    state: &mut WindowState,
    event: HostEvent<Value>,
    host: &mut impl Host,
) -> Result<Vec<HostCommand>, ErrorCode> {
    match event {
        HostEvent::WindowOpened { snapshot } => {
            state.last_tick_ms = None;
            if let Some(snap) = snapshot {
                let now = host.clock(true)?.0;
                state.apply_snapshot(snap, now, true);
            } else {
                state.snapshot = None;
            }
            Ok(state.render_ui())
        }
        HostEvent::MediaOpened { snapshot, .. } => {
            state.last_tick_ms = None;
            state.snapshot = Some(snapshot);
            Ok(state.render_ui())
        }
        HostEvent::StateChanged { snapshot, .. } => {
            let now = host.clock(true)?.0;
            state.apply_snapshot(snapshot, now, false);
            Ok(state.render_ui())
        }
        HostEvent::Tick {
            position,
            duration,
            paused,
            ..
        } => {
            let now = host.clock(true)?.0;
            if !paused {
                state.accumulate(now);
            }
            state.last_tick_ms = (!paused).then_some(now);
            if let Some(snap) = state.snapshot.as_mut() {
                snap.position = position;
                snap.duration = duration;
                snap.paused = paused;
            }
            Ok(state.render_ui())
        }
        HostEvent::Command { id, snapshot } | HostEvent::Action { id, snapshot, .. } => {
            if let Some(snap) = snapshot {
                state.snapshot = Some(snap);
            }
            handle_action(state, &id)
        }
        _ => Ok(Vec::new()),
    }
}

fn handle_action(state: &mut WindowState, action_id: &str) -> Result<Vec<HostCommand>, ErrorCode> {
    let mut cmds = Vec::new();
    match action_id {
        "reset" => {
            state.watched_ms = 0;
            state.last_tick_ms = None;
            cmds.push(toast("已重置当前窗口观影计时"));
        }
        "speed_1x" => {
            cmds.push(HostCommand::SetSpeed { speed: 1.0 });
            cmds.push(toast("倍速已重置为 1.0x"));
        }
        "speed_1_5x" => {
            cmds.push(HostCommand::SetSpeed { speed: 1.5 });
            cmds.push(toast("倍速已切换为 1.5x"));
        }
        "toggle_subs" => {
            cmds.push(HostCommand::ToggleSubtitles);
        }
        "set_ab_15s" => {
            if let Some((start, end)) = compute_ab_window(state.snapshot.as_ref()) {
                cmds.push(HostCommand::SetAbLoop { start, end });
                cmds.push(toast(format!(
                    "已设置 A-B 循环：{} – {}",
                    format_mmss(start),
                    format_mmss(end)
                )));
            } else {
                cmds.push(toast("当前媒体长度不足，无法设置 15 秒 A-B 循环"));
            }
        }
        "clear_ab" => {
            cmds.push(HostCommand::ClearAbLoop);
            cmds.push(toast("已清除 A-B 循环"));
        }
        _ => return Ok(Vec::new()),
    }
    cmds.extend(state.render_ui());
    Ok(cmds)
}

fn compute_ab_window(snapshot: Option<&PlaybackSnapshot>) -> Option<(f64, f64)> {
    let snap = snapshot?;
    if !snap.duration.is_finite() || !snap.position.is_finite() || snap.duration < 2.0 {
        return None;
    }
    let capped_dur = snap.duration.min(MAX_AB_HORIZON_SECS);
    let start = snap.position.clamp(0.0, (capped_dur - 1.0).max(0.0));
    let end = (start + AB_LOOP_WINDOW_SECS).min(capped_dur);
    (start.is_finite() && end.is_finite() && start < end).then_some((start, end))
}

fn format_badge_text(watched_secs: u64, snapshot: Option<&PlaybackSnapshot>) -> String {
    let mut text = format!("本窗口已看 {watched_secs} 秒");
    if let Some(snap) = snapshot {
        if let Some(tag) = resolution_short_tag(snap.video_width, snap.video_height) {
            text.push_str(" · ");
            text.push_str(tag);
        }
        if snap.ab_start.is_some() {
            text.push_str(" · A-B");
        }
    }
    text
}

fn build_sidebar(watched_secs: u64, snapshot: Option<&PlaybackSnapshot>) -> SidebarBuilder {
    let status_label = match snapshot {
        None => "等待媒体".to_string(),
        Some(s) if s.media.is_none() && s.uri.is_none() => "空闲".to_string(),
        Some(s) if s.buffering => "缓冲中".to_string(),
        Some(s) if s.is_live => "实时直播".to_string(),
        Some(s) if s.paused => "已暂停".to_string(),
        Some(s) => match s.kind {
            Some(MediaKind::Video) => "视频播放中".to_string(),
            Some(MediaKind::Audio) => "音频播放中".to_string(),
            Some(MediaKind::Photo) => "图片浏览中".to_string(),
            None => "播放中".to_string(),
        },
    };

    let mut session_sec = SectionBuilder::new("窗口会话")
        .stat("累计观影", format_duration_zh(watched_secs), true)
        .stat("当前状态", status_label, false);

    if let Some(snap) = snapshot
        && snap.duration.is_finite()
        && snap.duration > 0.0
        && snap.position.is_finite()
    {
        let ratio = (snap.position / snap.duration).clamp(0.0, 1.0) as f32;
        session_sec = session_sec.progress(
            format!(
                "进度 {} / {}",
                format_mmss(snap.position.max(0.0)),
                format_mmss(snap.duration)
            ),
            ratio,
        );
    }

    let (res_text, hwdec_text, track_text, speed_sub_text, ab_text, ab_active, subs_on, fast_speed) =
        if let Some(snap) = snapshot {
            let speed_val = if snap.speed.is_finite() && snap.speed > 0.0 {
                snap.speed
            } else {
                1.0
            };
            let sub_state = if snap.subs_visible {
                if snap.sub_delay.is_finite() && snap.sub_delay.abs() >= 0.01 {
                    format!("字幕开 ({:+.2}s)", snap.sub_delay)
                } else {
                    "字幕开".to_string()
                }
            } else {
                "字幕关".to_string()
            };
            let fs_tag = if snap.fullscreen { " · 全屏" } else { "" };
            (
                format_resolution(snap.video_width, snap.video_height),
                format_hwdec(snap.hwdec.as_deref()),
                format_tracks(&snap.tracks),
                format!("{speed_val:.2}x · {sub_state}{fs_tag}"),
                format_ab_loop(snap.ab_start, snap.ab_end),
                snap.ab_start.is_some(),
                snap.subs_visible,
                (speed_val - 1.5).abs() < 0.05,
            )
        } else {
            (
                "—".into(),
                "—".into(),
                "0 音频 / 0 字幕".into(),
                "1.00x · 字幕关".into(),
                "未开启".into(),
                false,
                false,
                false,
            )
        };

    let media_sec = SectionBuilder::new("媒体快照 (v0.0.9)")
        .stat("画面分辨率", res_text, false)
        .stat("硬件解码", hwdec_text, false)
        .stat("轨道概览", track_text, false)
        .stat("倍速与字幕", speed_sub_text, false)
        .stat("A-B 循环", ab_text, ab_active);

    let (ab_label, ab_action) = if ab_active {
        ("清除 A-B", "clear_ab")
    } else {
        ("设 15s A-B", "set_ab_15s")
    };
    let actions_sec = SectionBuilder::new("安全快捷控制")
        .button_group(vec![
            icon_button_spec("重置计时", "reset", "refresh", false),
            button_spec("1.0x", "speed_1x", !fast_speed),
            button_spec("1.5x", "speed_1_5x", fast_speed),
        ])
        .button_group(vec![
            icon_button_spec("切换字幕", "toggle_subs", "subtitles", subs_on),
            icon_button_spec(ab_label, ab_action, "repeat", ab_active),
        ]);

    SidebarBuilder::new("观影统计与媒体概览")
        .section(session_sec)
        .section(media_sec)
        .section(actions_sec)
}

fn resolution_short_tag(width: Option<u32>, height: Option<u32>) -> Option<&'static str> {
    let (w, h) = (width?, height?);
    if w == 0 || h == 0 {
        return None;
    }
    if w >= 3840 || h >= 2160 {
        Some("4K")
    } else if w >= 2560 || h >= 1440 {
        Some("1440p")
    } else if w >= 1920 || h >= 1080 {
        Some("1080p")
    } else if w >= 1280 || h >= 720 {
        Some("720p")
    } else {
        Some("SD")
    }
}

fn format_resolution(width: Option<u32>, height: Option<u32>) -> String {
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => match resolution_short_tag(Some(w), Some(h)) {
            Some(tag) => format!("{w}×{h} ({tag})"),
            None => format!("{w}×{h}"),
        },
        _ => "—".into(),
    }
}

fn format_hwdec(hwdec: Option<&str>) -> String {
    match hwdec.map(str::trim).filter(|s| !s.is_empty()) {
        Some("no") => "软解".into(),
        Some(backend) => backend.to_string(),
        None => "自动 / 软解".into(),
    }
}

fn format_tracks(tracks: &[TrackSummary]) -> String {
    let audio_count = tracks.iter().filter(|t| t.kind == "audio").count();
    let sub_count = tracks.iter().filter(|t| t.kind == "sub").count();
    let active_sub = tracks
        .iter()
        .find(|t| t.kind == "sub" && t.selected)
        .map(|t| {
            let label = if !t.lang.trim().is_empty() {
                t.lang.trim()
            } else if !t.title.trim().is_empty() {
                t.title.trim()
            } else {
                t.codec.trim()
            };
            if label.is_empty() {
                format!("#{}", t.id)
            } else {
                label.to_string()
            }
        });
    match active_sub {
        Some(sub) => format!("{audio_count} 音频 / {sub_count} 字幕 ({sub})"),
        None => format!("{audio_count} 音频 / {sub_count} 字幕"),
    }
}

fn format_ab_loop(start: Option<f64>, end: Option<f64>) -> String {
    match (start, end) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => {
            format!("{} – {}", format_mmss(a.max(0.0)), format_mmss(b.max(0.0)))
        }
        (Some(a), None) if a.is_finite() => format!("A 点 {}", format_mmss(a.max(0.0))),
        _ => "未开启".into(),
    }
}

fn format_duration_zh(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h} 时 {m} 分 {s} 秒")
    } else if m > 0 {
        format!("{m} 分 {s} 秒")
    } else {
        format!("{s} 秒")
    }
}

fn format_mmss(secs: f64) -> String {
    let total = if secs.is_finite() && secs >= 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

iris_plugin_sdk::export_typed_plugin!(Stats, |app, event| {
    app.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests {
    use super::Stats;
    use iris_plugin_sdk::{
        api::{
            MediaKind, SidebarPanel, Widget,
            v2::{
                Capability, Generation, HostCommand, HostEvent, Id, Role,
                source::{PlaybackSnapshot, TrackSummary},
            },
        },
        serde_json::Value,
        testing::{MockHost, init_event, scoped_event as scoped},
    };
    use std::collections::BTreeSet;

    fn tick(paused: bool) -> HostEvent<Value> {
        HostEvent::Tick {
            generation: Generation::default(),
            position: 0.0,
            duration: 60.0,
            paused,
        }
    }

    fn badge_text(cmds: &[HostCommand]) -> String {
        cmds.iter()
            .find_map(|cmd| match cmd {
                HostCommand::SetStatus { badge: Some(badge) } => Some(badge.text.clone()),
                _ => None,
            })
            .expect("expected SetStatus command")
    }

    fn sidebar_panel(cmds: &[HostCommand]) -> &SidebarPanel {
        cmds.iter()
            .find_map(|cmd| match cmd {
                HostCommand::SetSidebar { panel: Some(panel) } => Some(panel.as_ref()),
                _ => None,
            })
            .expect("expected SetSidebar command")
    }

    fn manifest_grants() -> BTreeSet<Capability> {
        BTreeSet::from([
            Capability::ReadState,
            Capability::ControlPlayback,
            Capability::UiStatus,
            Capability::UiSidebar,
            Capability::Notifications,
        ])
    }

    #[test]
    fn ticks_accumulate_per_window_respect_pause_and_clamp_gaps() {
        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();

        assert!(
            stats
                .event(init_event(Role::Control), &mut host)
                .unwrap()
                .is_empty()
        );

        host.clock_ms = 1_000;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒");

        host.clock_ms = 3_000;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 2 秒");

        // Large gaps are clamped to 5 seconds per tick.
        host.clock_ms = 60_000;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 7 秒");

        // Paused ticks stop accumulation and clear `last_tick_ms` so resume does not count paused time.
        host.clock_ms = 62_000;
        let cmds = stats.event(scoped(1, gen0, tick(true)), &mut host).unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 7 秒");

        host.clock_ms = 70_000;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 7 秒");

        host.clock_ms = 72_500;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 9 秒");

        // Window 2 stays isolated from window 1.
        let cmds = stats
            .event(scoped(2, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒");

        host.clock_ms = 73_500;
        let cmds = stats
            .event(scoped(2, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 1 秒");
    }

    #[test]
    fn rich_v009_snapshot_renders_resolution_hwdec_tracks_ab_loop_and_safe_commands() {
        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();
        let grants = manifest_grants();

        let rich = PlaybackSnapshot {
            media: Some(Id(1)),
            kind: Some(MediaKind::Video),
            position: 45.0,
            duration: 180.0,
            paused: false,
            speed: 1.5,
            tracks: vec![
                TrackSummary {
                    id: 1,
                    kind: "audio".into(),
                    title: "Japanese 5.1".into(),
                    lang: "ja".into(),
                    codec: "flac".into(),
                    selected: true,
                    external: false,
                },
                TrackSummary {
                    id: 2,
                    kind: "sub".into(),
                    title: "简体中文".into(),
                    lang: "zh".into(),
                    codec: "ass".into(),
                    selected: true,
                    external: true,
                },
            ],
            video_width: Some(3840),
            video_height: Some(2160),
            hwdec: Some("videotoolbox".into()),
            subs_visible: true,
            sub_delay: 0.25,
            fullscreen: true,
            ab_start: Some(30.0),
            ab_end: Some(60.0),
            ..Default::default()
        };

        host.clock_ms = 5_000;
        let cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::StateChanged {
                        generation: gen0,
                        snapshot: rich,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(cmds.iter().all(|c| c.authorized(&grants)));
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒 · 4K · A-B");

        let panel = sidebar_panel(&cmds);
        assert_eq!(panel.sections.len(), 3);
        let media_stats: Vec<(&str, &str)> = panel.sections[1]
            .widgets
            .iter()
            .filter_map(|w| match w {
                Widget::Stat { label, value, .. } => Some((label.as_str(), value.as_str())),
                _ => None,
            })
            .collect();
        assert!(media_stats.contains(&("画面分辨率", "3840×2160 (4K)")));
        assert!(media_stats.contains(&("硬件解码", "videotoolbox")));
        assert!(media_stats.contains(&("轨道概览", "1 音频 / 1 字幕 (zh)")));
        assert!(media_stats.contains(&("倍速与字幕", "1.50x · 字幕开 (+0.25s) · 全屏")));
        assert!(media_stats.contains(&("A-B 循环", "00:30 – 01:00")));

        // Safe HostCommand actions respect manifest capabilities and numeric bounds.
        let clear_ab = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "clear_ab".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(clear_ab.iter().all(|c| c.authorized(&grants)));
        assert!(
            clear_ab
                .iter()
                .any(|c| matches!(c, HostCommand::ClearAbLoop))
        );

        let set_ab = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "set_ab_15s".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(set_ab.iter().all(|c| c.authorized(&grants)));
        assert!(set_ab.iter().any(|c| matches!(
            c,
            HostCommand::SetAbLoop { start, end } if (*start - 45.0).abs() < 1e-6 && (*end - 60.0).abs() < 1e-6
        )));

        let speed_reset = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "speed_1x".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(speed_reset.iter().all(|c| c.authorized(&grants)));
        assert!(speed_reset.iter().any(|c| matches!(
            c,
            HostCommand::SetSpeed { speed } if (*speed - 1.0).abs() < 1e-6
        )));
    }

    #[test]
    fn generation_reset_pause_state_and_window_limits_work_cleanly() {
        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();
        let gen1 = Generation {
            media: Id(1),
            ..gen0
        };

        host.clock_ms = 1_000;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒");

        host.clock_ms = 4_000;
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 3 秒");

        // Generation bump clears `last_tick_ms` without zeroing accumulated time.
        host.clock_ms = 6_000;
        let cmds = stats
            .event(scoped(1, gen1, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 3 秒");

        host.clock_ms = 7_000;
        let cmds = stats
            .event(scoped(1, gen1, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 4 秒");

        // StateChanged(paused=true) flushes elapsed time and stops further counting.
        host.clock_ms = 8_500;
        let cmds = stats
            .event(
                scoped(
                    1,
                    gen1,
                    HostEvent::StateChanged {
                        generation: gen1,
                        snapshot: PlaybackSnapshot {
                            media: Some(Id(1)),
                            paused: true,
                            ..Default::default()
                        },
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 5 秒");

        // Reset zeroes watched time and emits a confirmation toast.
        host.clock_ms = 12_000;
        let cmds = stats
            .event(
                scoped(
                    1,
                    gen1,
                    HostEvent::Action {
                        id: "reset".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒");
        assert!(
            cmds.iter()
                .any(|c| matches!(c, HostCommand::ShowToast { .. }))
        );

        // At most 4 windows are tracked; closing one frees a slot.
        for w in 2..=4 {
            assert!(
                !stats
                    .event(scoped(w, gen0, tick(false)), &mut host)
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(
            stats
                .event(scoped(5, gen0, tick(false)), &mut host)
                .unwrap()
                .is_empty()
        );
        assert!(
            stats
                .event(HostEvent::WindowClosed { window: Id(1) }, &mut host)
                .unwrap()
                .is_empty()
        );
        let cmds = stats
            .event(scoped(5, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒");

        assert!(
            stats
                .event(HostEvent::Shutdown, &mut host)
                .unwrap()
                .is_empty()
        );
        let cmds = stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 0 秒");
    }
}
