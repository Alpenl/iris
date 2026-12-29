//! Per-window session timer, telemetry inspector & optional vector HUD overlay:
//! zero network or persistence capability. Demonstrates `Init::has_capability`,
//! opt-in `subscribe_events` (`WorkspaceChanged`, `MediaClosed`, `MediaEnded`,
//! `Seeked`), `settings_command_id`, `SetPaused`, `ShowOsd`, `CopyToClipboard`,
//! additive `Widget::{Row, Badge}`, `OverlayNode::{Circle, Polyline}`, and
//! deterministic `MockHost` unit tests.
use iris_plugin_sdk::{
    api::{
        Color, MediaKind, TextAlign, Widget,
        v2::{
            Capability, ComponentChange, ComponentInput, ComponentRejection, ComponentValue,
            ErrorCode, HostCommand, HostEvent, Id, SidebarTab, WireU64,
            source::{PlaybackSnapshot, TrackSummary},
        },
    },
    client::{Host, Init},
    component, preset,
    serde_json::Value,
    ui::{
        ModalBuilder, OverlayBuilder, SectionBuilder, SidebarBuilder, StatusBadgeBuilder,
        button_spec, close_modal, icon_button_spec, playback, toast,
    },
    window::WindowMap,
};

const MAX_TICK_GAP_MS: u64 = 5_000;
const MAX_AB_HORIZON_SECS: f64 = 7.0 * 86_400.0;
const AB_LOOP_WINDOW_SECS: f64 = 15.0;
const MAX_PACE_SAMPLES: usize = 16;
const SETTINGS_MODAL_ID: &str = "watch_stats_settings";

#[derive(Default)]
pub struct Stats {
    init: Init,
    windows: WindowMap<WindowState>,
}

#[derive(Default)]
struct WorkspaceInfo {
    locale: String,
    theme_mode: String,
    active_theme_id: String,
    always_on_top: bool,
    sidebar_open: bool,
    sidebar_mode: SidebarTab,
}

struct WindowState {
    usage: Option<Id>,
    revision: u64,
    last_tick_ms: Option<u64>,
    watched_ms: u64,
    snapshot: Option<PlaybackSnapshot>,
    workspace: Option<WorkspaceInfo>,
    hud_enabled: bool,
    hud_preset_active: bool,
    osd_feedback: bool,
    pace_samples: Vec<f32>,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            usage: None,
            revision: 0,
            last_tick_ms: None,
            watched_ms: 0,
            snapshot: None,
            workspace: None,
            hud_enabled: false,
            hud_preset_active: false,
            osd_feedback: true,
            pace_samples: Vec::new(),
        }
    }
}

impl WindowState {
    fn hud(&self) -> bool {
        self.hud_enabled || self.hud_preset_active
    }
    fn playing(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| !s.paused && (s.media.is_some() || s.uri.is_some()))
    }
    fn reset(&mut self, now: u64) {
        self.watched_ms = 0;
        self.last_tick_ms = self.playing().then_some(now);
        self.pace_samples.clear();
    }
    fn set_hud(&mut self, desired: bool) -> bool {
        if self.hud_preset_active {
            return false;
        }
        self.hud_enabled = desired;
        true
    }
    fn accumulate(&mut self, now_ms: u64) {
        if let Some(last) = self.last_tick_ms {
            self.watched_ms = self
                .watched_ms
                .saturating_add(now_ms.saturating_sub(last).min(MAX_TICK_GAP_MS));
        }
    }

    fn record_pace_sample(&mut self, speed: f64, paused: bool) {
        let normalized = if paused {
            0.0
        } else if speed.is_finite() && speed > 0.0 {
            ((speed as f32) / 3.0).clamp(0.05, 1.0)
        } else {
            1.0 / 3.0
        };
        if self.pace_samples.len() >= MAX_PACE_SAMPLES {
            self.pace_samples.remove(0);
        }
        self.pace_samples.push(normalized);
    }

    fn apply_snapshot(&mut self, snapshot: PlaybackSnapshot, now_ms: u64, reset_clock: bool) {
        if self.usage.is_none() {
            self.snapshot = Some(snapshot);
            return;
        }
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
        self.record_pace_sample(snapshot.speed, snapshot.paused || !active_media);
        self.snapshot = Some(snapshot);
    }

    fn render_ui(&mut self, init: &Init, include_overlay: bool) -> Vec<HostCommand> {
        let Some(use_id) = self.usage else {
            return Vec::new();
        };
        self.revision = self.revision.saturating_add(1);
        let snap = self.snapshot.as_ref();
        let watched_secs = self.watched_ms / 1000;
        let badge = StatusBadgeBuilder::new("watch-timer", format_badge_text(watched_secs, snap))
            .tooltip("点击重置当前窗口观影计时")
            .accent(snap.is_some_and(|s| s.ab_start.is_some()))
            .action("reset")
            .into_command();
        let sidebar = build_sidebar(
            watched_secs,
            snap,
            self.workspace.as_ref(),
            self.hud(),
            self.hud_preset_active,
        )
        .into_command();
        let mut cmds = vec![
            badge,
            sidebar,
            component::state(
                use_id,
                self.revision,
                [
                    (
                        "watched_ms".into(),
                        ComponentValue::DurationMs(WireU64(self.watched_ms)),
                    ),
                    ("hud_enabled".into(), ComponentValue::Bool(self.hud())),
                ],
            ),
        ];
        if include_overlay && init.has_capability(Capability::UiOverlay) {
            cmds.push(build_overlay(self));
        }
        cmds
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
            HostEvent::Init { .. } => {
                if let Some(init) = Init::from_event(&event) {
                    self.init = init;
                }
                Ok(Vec::new())
            }
            HostEvent::Window {
                window,
                generation,
                body,
            } => {
                let init = &self.init;
                self.windows
                    .route(
                        window,
                        generation,
                        |state, old, new| {
                            // Seeking changes media position, not the wall clock.
                            if old.context != new.context || old.media != new.media {
                                state.last_tick_ms = None;
                            }
                        },
                        |state| handle_window_event(state, *body, init, host),
                    )
                    .unwrap_or_else(|| Ok(Vec::new()))
            }
            _ => Ok(Vec::new()),
        }
    }
}

fn handle_window_event(
    state: &mut WindowState,
    event: HostEvent<Value>,
    init: &Init,
    host: &mut impl Host,
) -> Result<Vec<HostCommand>, ErrorCode> {
    match event {
        HostEvent::WindowOpened { snapshot } => {
            state.snapshot = snapshot;
            state.last_tick_ms = None;
            Ok(Vec::new())
        }
        HostEvent::ComponentUse { use_id, change } => {
            match change {
                ComponentChange::Begin if state.usage != Some(use_id) => {
                    state.usage = Some(use_id);
                    state.hud_enabled = false;
                    state.hud_preset_active = false;
                    state.reset(host.clock(true)?.0);
                }
                _ if state.usage != Some(use_id) => return Ok(Vec::new()),
                ComponentChange::End => {
                    state.usage = None;
                    state.last_tick_ms = None;
                    state.hud_enabled = false;
                    state.hud_preset_active = false;
                    return Ok(Vec::new());
                }
                _ => {}
            }
            Ok(state.render_ui(init, true))
        }
        HostEvent::ComponentCommand {
            use_id,
            component_id,
            command_id,
            input,
        } => {
            if state.usage != Some(use_id) || component_id != "watch_tools" {
                return Ok(vec![component::rejected(ComponentRejection::Unavailable)]);
            }
            let result = match (command_id.as_str(), input) {
                ("reset", ComponentInput::Trigger) => {
                    state.reset(host.clock(true)?.0);
                    component::applied()
                }
                (
                    "toggle_hud",
                    ComponentInput::SetBool {
                        field,
                        expected,
                        desired,
                    },
                ) if field == "hud_enabled" => {
                    if !init.has_capability(Capability::UiOverlay) {
                        component::rejected(ComponentRejection::Denied)
                    } else if state.hud_preset_active {
                        component::rejected(ComponentRejection::Preset)
                    } else if state.hud() == desired {
                        component::applied()
                    } else if state.hud() != expected {
                        component::rejected(ComponentRejection::Conflict)
                    } else {
                        state.set_hud(desired);
                        component::applied()
                    }
                }
                _ => component::rejected(ComponentRejection::Denied),
            };
            let mut reply = state.render_ui(init, true);
            reply.push(result);
            Ok(reply)
        }
        HostEvent::MediaOpened { snapshot, .. } => {
            state.apply_snapshot(snapshot, host.clock(true)?.0, true);
            Ok(state.render_ui(init, state.hud()))
        }
        HostEvent::MediaClosed { .. } => {
            let now = host.clock(true)?.0;
            state.accumulate(now);
            state.last_tick_ms = None;
            state.snapshot = None;
            Ok(state.render_ui(init, state.hud()))
        }
        HostEvent::MediaEnded { .. } => {
            let now = host.clock(true)?.0;
            state.accumulate(now);
            state.last_tick_ms = None;
            if let Some(snap) = state.snapshot.as_mut() {
                snap.paused = true;
            }
            if state.usage.is_some() {
                state.record_pace_sample(0.0, true);
            }
            Ok(state.render_ui(init, state.hud()))
        }
        HostEvent::Seeked { position, .. } => {
            if let Some(snap) = state.snapshot.as_mut()
                && position.is_finite()
                && position >= 0.0
            {
                snap.position = position;
            }
            Ok(state.render_ui(init, state.hud()))
        }
        HostEvent::WorkspaceChanged {
            locale,
            theme_mode,
            active_theme_id,
            fullscreen,
            always_on_top,
            sidebar_open,
            sidebar_mode,
        } => {
            state.workspace = Some(WorkspaceInfo {
                locale,
                theme_mode,
                active_theme_id,
                always_on_top,
                sidebar_open,
                sidebar_mode,
            });
            if let Some(snap) = state.snapshot.as_mut() {
                snap.fullscreen = fullscreen;
            }
            Ok(state.render_ui(init, false))
        }
        HostEvent::StateChanged { snapshot, .. } => {
            let now = host.clock(true)?.0;
            state.apply_snapshot(snapshot, now, false);
            Ok(state.render_ui(init, state.hud()))
        }
        HostEvent::Tick {
            position,
            duration,
            paused,
            ..
        } => {
            if let Some(snap) = state.snapshot.as_mut() {
                snap.position = position;
                snap.duration = duration;
                snap.paused = paused;
            }
            if state.usage.is_none() {
                return Ok(Vec::new());
            }
            let now = host.clock(true)?.0;
            let playing = state.playing();
            let changed = playing != state.last_tick_ms.is_some();
            let prior = state.watched_ms / 1000;
            if playing {
                state.accumulate(now);
            }
            state.last_tick_ms = playing.then_some(now);
            let speed = state.snapshot.as_ref().map_or(1.0, |s| s.speed);
            if !changed && prior == state.watched_ms / 1000 {
                return Ok(Vec::new());
            }
            state.record_pace_sample(speed, paused);
            Ok(state.render_ui(init, state.hud()))
        }
        HostEvent::Command { id, snapshot } | HostEvent::Action { id, snapshot, .. } => {
            if let Some(snap) = snapshot {
                state.snapshot = Some(snap);
            }
            if state.usage.is_none() {
                return Ok(Vec::new());
            }
            handle_action(state, &id, init, host.clock(true)?.0)
        }
        HostEvent::ModalSubmit { id, values, .. } if id == SETTINGS_MODAL_ID => {
            let next_hud = values.get("hud_enabled").map(String::as_str) == Some("true");
            let next_osd = values.get("osd_feedback").map(String::as_str) == Some("true");
            let hud_changed = next_hud != state.hud_enabled;
            state.set_hud(next_hud);
            state.osd_feedback = next_osd;
            let mut cmds = vec![close_modal(Some(SETTINGS_MODAL_ID.into()))];
            cmds.push(feedback_command(
                state.osd_feedback,
                if state.hud_preset_active {
                    "已保存提示设置，HUD 由预设控制"
                } else {
                    "已保存本窗口的显示偏好"
                },
            ));
            cmds.extend(state.render_ui(init, hud_changed || state.hud_enabled));
            Ok(cmds)
        }
        HostEvent::ModalCancel { .. } => Ok(Vec::new()),
        HostEvent::PresetActivated => {
            state.hud_preset_active = true;
            Ok(state.render_ui(init, true))
        }
        HostEvent::PresetDeactivated => {
            state.hud_preset_active = false;
            Ok(state.render_ui(init, true))
        }
        _ => Ok(Vec::new()),
    }
}

fn feedback_command(prefer_osd: bool, message: impl Into<String>) -> HostCommand {
    let msg = message.into();
    if prefer_osd {
        playback::show_osd(msg)
    } else {
        toast(msg)
    }
}

fn handle_action(
    state: &mut WindowState,
    action_id: &str,
    init: &Init,
    now: u64,
) -> Result<Vec<HostCommand>, ErrorCode> {
    let mut cmds = Vec::new();
    let mut sync_overlay = state.hud();
    match action_id {
        "reset" => {
            state.reset(now);
            cmds.push(toast("已重置当前窗口观影计时"));
            if state.osd_feedback {
                cmds.push(playback::show_osd("观影计时已归零"));
            }
        }
        "pause_toggle" => {
            let currently_paused = state.snapshot.as_ref().is_some_and(|s| s.paused);
            let target_paused = !currently_paused;
            cmds.push(playback::set_paused(target_paused));
        }
        "speed_1x" => {
            cmds.push(playback::set_speed(1.0));
        }
        "speed_1_5x" => {
            cmds.push(playback::set_speed(1.5));
        }
        "toggle_subs" => {
            cmds.push(HostCommand::ToggleSubtitles);
        }
        "set_ab_15s" => {
            if let Some((start, end)) = compute_ab_window(state.snapshot.as_ref()) {
                cmds.push(HostCommand::SetAbLoop { start, end });
            } else {
                cmds.push(toast("当前媒体长度不足，无法设置 15 秒 A-B 循环"));
            }
        }
        "clear_ab" => {
            cmds.push(HostCommand::ClearAbLoop);
        }
        "toggle_hud" => {
            if !state.set_hud(!state.hud()) {
                return Ok(vec![toast("HUD 由预设控制，请先退出预设")]);
            }
            sync_overlay = true;
        }
        "toggle_hud_preset" => {
            if state.hud_preset_active {
                cmds.push(preset::deactivate_preset());
            } else {
                cmds.push(preset::activate_preset());
            }
        }
        "copy_summary" => {
            let summary = format_clipboard_summary(
                state.watched_ms / 1000,
                state.snapshot.as_ref(),
                state.workspace.as_ref(),
            );
            cmds.push(playback::copy_to_clipboard(summary));
        }
        "open_settings" => {
            if init.has_capability(Capability::UiModal) {
                let modal = ModalBuilder::new(SETTINGS_MODAL_ID, "观影统计设置")
                    .subtitle("配置视口矢量 HUD 与轻提示反馈偏好（由 settings_command_id 触发）")
                    .width(440.0)
                    .max_height(420.0)
                    .toggle(
                        "hud_enabled",
                        "显示视口矢量波形 HUD",
                        state.hud_enabled,
                        None,
                    )
                    .toggle(
                        "osd_feedback",
                        "快捷操作优先使用 OSD 轻提示",
                        state.osd_feedback,
                        None,
                    )
                    .badge(
                        format!("API v{}", init.api_version),
                        Some(Color::White),
                        Some(Color::Dark),
                    )
                    .submit_label("应用")
                    .cancel_label("取消");
                cmds.push(modal.into_command());
            } else {
                cmds.push(playback::focus_sidebar(
                    Some(true),
                    Some(SidebarTab::Browse),
                ));
            }
            return Ok(cmds);
        }
        _ => return Ok(Vec::new()),
    }
    cmds.extend(state.render_ui(init, sync_overlay));
    Ok(cmds)
}

fn build_overlay(state: &WindowState) -> HostCommand {
    if !state.hud() {
        return HostCommand::SetOverlay { nodes: Vec::new() };
    }
    let watched_secs = state.watched_ms / 1000;
    let paused = state.snapshot.as_ref().is_some_and(|s| s.paused);
    let label = format_badge_text(watched_secs, state.snapshot.as_ref());
    let dot_color = if paused { Color::Muted } else { Color::Accent };
    let points = build_sparkline_points(&state.pace_samples, 0.72, 0.145, 0.23, 0.045);

    OverlayBuilder::new()
        .rect(
            0.70,
            0.04,
            0.27,
            0.12,
            Some(Color::Dark),
            Some(Color::Accent),
            0.72,
        )
        .text(
            0.745,
            0.062,
            label,
            13.0,
            Color::White,
            None,
            true,
            TextAlign::Left,
        )
        .circle(0.725, 0.072, 0.011, Some(dot_color), None, 0.0, 0.95)
        .polyline(points, Color::Accent, None, 2.0, false, 0.9)
        .into_command()
}

fn build_sparkline_points(
    samples: &[f32],
    left: f32,
    bottom: f32,
    width: f32,
    height: f32,
) -> Vec<(f32, f32)> {
    if samples.len() < 2 {
        let mid_y = (bottom - height * 0.4).clamp(0.0, 1.0);
        return vec![(left, mid_y), ((left + width).min(1.0), mid_y)];
    }
    let denom = (samples.len() - 1) as f32;
    samples
        .iter()
        .enumerate()
        .map(|(idx, &v)| {
            let x = (left + width * (idx as f32 / denom)).clamp(0.0, 1.0);
            let y = (bottom - height * v.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            (x, y)
        })
        .collect()
}

fn format_clipboard_summary(
    watched_secs: u64,
    snapshot: Option<&PlaybackSnapshot>,
    workspace: Option<&WorkspaceInfo>,
) -> String {
    let res = snapshot
        .map(|s| format_resolution(s.video_width, s.video_height))
        .unwrap_or_else(|| "—".into());
    let speed = snapshot
        .map(|s| s.speed)
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let theme = workspace
        .filter(|w| !w.active_theme_id.is_empty())
        .map(|w| format!("{} ({})", w.active_theme_id, w.theme_mode))
        .unwrap_or_else(|| "default".into());
    format!(
        "Iris Watch Stats | watched: {} | res: {} | speed: {:.2}x | theme: {}",
        format_duration_zh(watched_secs),
        res,
        speed,
        theme
    )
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

fn build_sidebar(
    watched_secs: u64,
    snapshot: Option<&PlaybackSnapshot>,
    workspace: Option<&WorkspaceInfo>,
    hud_enabled: bool,
    hud_preset_active: bool,
) -> SidebarBuilder {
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

    let mut chips = vec![Widget::Badge {
        text: status_label.clone(),
        color: Some(Color::White),
        bg: Some(if snapshot.is_some_and(|s| !s.paused) {
            Color::Accent
        } else {
            Color::Dark
        }),
        icon: None,
        action_id: Some("pause_toggle".into()),
    }];
    if let Some(tag) = snapshot.and_then(|s| resolution_short_tag(s.video_width, s.video_height)) {
        chips.push(Widget::Badge {
            text: tag.into(),
            color: Some(Color::White),
            bg: Some(Color::Dark),
            icon: None,
            action_id: None,
        });
    }
    if let Some(ws) = workspace {
        if !ws.locale.is_empty() {
            chips.push(Widget::Badge {
                text: ws.locale.clone(),
                color: Some(Color::Muted),
                bg: Some(Color::Dark),
                icon: None,
                action_id: None,
            });
        }
        if !ws.theme_mode.is_empty() {
            chips.push(Widget::Badge {
                text: ws.theme_mode.clone(),
                color: Some(Color::Muted),
                bg: Some(Color::Dark),
                icon: None,
                action_id: None,
            });
        }
    }
    if hud_enabled {
        chips.push(Widget::Badge {
            text: "HUD".into(),
            color: Some(Color::White),
            bg: Some(Color::Accent),
            icon: None,
            action_id: Some("toggle_hud".into()),
        });
    }
    let mut session_sec = SectionBuilder::new("窗口会话")
        .stat("累计观影", format_duration_zh(watched_secs), true)
        .stat("当前状态", status_label, false)
        .row(chips, Some(6.0), true);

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

    let mut media_sec = SectionBuilder::new("媒体快照")
        .collapsible(true)
        .stat("画面分辨率", res_text, false)
        .stat("硬件解码", hwdec_text, false)
        .stat("轨道概览", track_text, false)
        .stat("倍速与字幕", speed_sub_text, false)
        .stat("A-B 循环", ab_text, ab_active);

    if let Some(ws) = workspace {
        let pin_tag = if ws.always_on_top { " · 置顶" } else { "" };
        let sb_tag = if ws.sidebar_open {
            format!("侧栏开 ({:?})", ws.sidebar_mode)
        } else {
            "侧栏收起".into()
        };
        media_sec = media_sec.stat(
            "工作区状态",
            format!("{} · {}{}", ws.active_theme_id, sb_tag, pin_tag),
            false,
        );
    }

    let (ab_label, ab_action) = if ab_active {
        ("清除 A-B", "clear_ab")
    } else {
        ("设 15s A-B", "set_ab_15s")
    };
    let paused = snapshot.is_some_and(|s| s.paused);
    let pause_btn = if paused {
        icon_button_spec("继续", "pause_toggle", "play", true)
    } else {
        icon_button_spec("暂停", "pause_toggle", "pause", false)
    };
    let actions_sec = SectionBuilder::new("安全快捷控制")
        .button_group(vec![
            pause_btn,
            icon_button_spec("重置计时", "reset", "refresh", false),
            button_spec("1.0x", "speed_1x", !fast_speed),
            button_spec("1.5x", "speed_1_5x", fast_speed),
        ])
        .button_group(vec![
            icon_button_spec("切换字幕", "toggle_subs", "subtitles", subs_on),
            icon_button_spec(ab_label, ab_action, "repeat", ab_active),
            icon_button_spec("矢量 HUD", "toggle_hud", "layers", hud_enabled),
        ])
        .button_group(vec![
            icon_button_spec(
                if hud_preset_active {
                    "退出 HUD 模式"
                } else {
                    "HUD 预设"
                },
                "toggle_hud_preset",
                "layers",
                hud_preset_active,
            ),
            icon_button_spec("复制摘要", "copy_summary", "link", false),
            icon_button_spec("设置", "open_settings", "settings", false),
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
            MediaKind, OverlayNode, SidebarPanel, Widget,
            v2::{
                Capability, Generation, HostCommand, HostEvent, Id, Role, SidebarTab,
                source::{PlaybackSnapshot, TrackSummary},
            },
        },
        serde_json::Value,
        testing::{MockHost, init_event, scoped_event as scoped},
    };
    use std::collections::{BTreeMap, BTreeSet};

    fn begin(stats: &mut Stats, host: &mut MockHost, window: u64, g: Generation) {
        let snap = PlaybackSnapshot {
            media: Some(Id(1)),
            paused: true,
            ..Default::default()
        };
        assert!(
            stats
                .event(
                    scoped(
                        window,
                        g,
                        HostEvent::WindowOpened {
                            snapshot: Some(snap)
                        }
                    ),
                    host
                )
                .unwrap()
                .is_empty()
        );
        stats
            .event(
                scoped(
                    window,
                    g,
                    HostEvent::ComponentUse {
                        use_id: Id(window),
                        change: super::ComponentChange::Begin,
                    },
                ),
                host,
            )
            .unwrap();
    }

    fn tick(paused: bool) -> HostEvent<Value> {
        HostEvent::Tick {
            generation: Generation::default(),
            position: 0.0,
            duration: 60.0,
            paused,
        }
    }

    #[test]
    fn component_timer_uses_real_time_and_explicit_hud_preference() {
        use super::{ComponentChange, ComponentInput, ComponentValue, WireU64};
        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let g = Generation::default();
        stats.event(init_with_grants(), &mut host).unwrap();
        assert!(
            stats
                .event(scoped(1, g, tick(false)), &mut host)
                .unwrap()
                .is_empty()
        );
        begin(&mut stats, &mut host, 1, g);
        let action = |id: &str, input| {
            scoped(
                1,
                g,
                HostEvent::ComponentCommand {
                    use_id: Id(1),
                    component_id: "watch_tools".into(),
                    command_id: id.into(),
                    input,
                },
            )
        };
        let switch = || {
            action(
                "toggle_hud",
                ComponentInput::SetBool {
                    field: "hud_enabled".into(),
                    expected: false,
                    desired: true,
                },
            )
        };
        let snap = PlaybackSnapshot {
            media: Some(Id(1)),
            speed: 1.5,
            paused: false,
            ..Default::default()
        };
        stats
            .event(
                scoped(
                    1,
                    g,
                    HostEvent::StateChanged {
                        generation: g,
                        snapshot: snap,
                    },
                ),
                &mut host,
            )
            .unwrap();
        host.clock_ms = 3100;
        let cmds = stats.event(scoped(1, g, tick(false)), &mut host).unwrap();
        assert_eq!(badge_text(&cmds), "本窗口已看 3 秒");
        for _ in 0..2 {
            let cmds = stats.event(switch(), &mut host).unwrap();
            assert!(
                cmds.iter()
                    .any(|c| matches!(c,HostCommand::SetOverlay{nodes} if !nodes.is_empty()))
            );
        }
        stats
            .event(scoped(1, g, HostEvent::PresetActivated), &mut host)
            .unwrap();
        let cmds = stats
            .event(scoped(1, g, HostEvent::PresetDeactivated), &mut host)
            .unwrap();
        assert!(
            cmds.iter()
                .any(|c| matches!(c,HostCommand::SetOverlay{nodes} if !nodes.is_empty()))
        );
        let cmds = stats
            .event(action("reset", ComponentInput::Trigger), &mut host)
            .unwrap();
        assert_eq!(
            cmds.iter()
                .filter(|c| matches!(
                    c,
                    HostCommand::ComponentResult {
                        outcome: iris_plugin_sdk::api::v2::ComponentOutcome::Applied
                    }
                ))
                .count(),
            1
        );
        assert!(cmds.iter().any(|c|matches!(c,HostCommand::ComponentState{values,..} if values["watched_ms"]==ComponentValue::DurationMs(WireU64(0)) && values["hud_enabled"]==ComponentValue::Bool(true))));
        host.clock_ms += 1500;
        assert_eq!(
            badge_text(&stats.event(scoped(1, g, tick(false)), &mut host).unwrap()),
            "本窗口已看 1 秒"
        );
        let usage = |id, change| {
            scoped(
                1,
                g,
                HostEvent::ComponentUse {
                    use_id: Id(id),
                    change,
                },
            )
        };
        stats
            .event(usage(1, ComponentChange::End), &mut host)
            .unwrap();
        assert!(
            stats
                .event(scoped(1, g, tick(false)), &mut host)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            badge_text(
                &stats
                    .event(usage(2, ComponentChange::Begin), &mut host)
                    .unwrap()
            ),
            "本窗口已看 0 秒"
        );
        assert!(
            stats
                .event(usage(1, ComponentChange::End), &mut host)
                .unwrap()
                .is_empty()
        );
        assert!(
            !stats
                .event(usage(2, ComponentChange::Refresh), &mut host)
                .unwrap()
                .is_empty()
        );
    }

    fn badge_text(cmds: &[HostCommand]) -> String {
        cmds.iter()
            .find_map(|cmd| match cmd {
                HostCommand::SetStatuses { badges } => badges.first().map(|b| b.text.clone()),
                _ => None,
            })
            .expect("expected SetStatuses command")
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
            Capability::UiOverlay,
            Capability::UiModal,
            Capability::Notifications,
        ])
    }

    fn init_with_grants() -> HostEvent<Value> {
        let mut ev = init_event(Role::Control);
        if let HostEvent::Init { capabilities, .. } = &mut ev {
            *capabilities = manifest_grants();
        }
        ev
    }

    #[test]
    fn seeking_keeps_wall_time_and_inactive_windows_only_cache_playback() {
        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let mut g = Generation::default();
        stats.event(init_with_grants(), &mut host).unwrap();
        begin(&mut stats, &mut host, 1, g);
        stats.event(scoped(1, g, tick(false)), &mut host).unwrap();
        // A succession of seeks must neither add the target position nor
        // discard real playing time between ticks.
        for step in 1..=4 {
            host.clock_ms = 300 * step;
            g.seek = Id(step);
            stats
                .event(
                    scoped(
                        1,
                        g,
                        HostEvent::Seeked {
                            generation: g,
                            position: 10.0 * step as f64,
                        },
                    ),
                    &mut host,
                )
                .unwrap();
            stats.event(scoped(1, g, tick(false)), &mut host).unwrap();
        }
        assert_eq!(stats.windows.get(&Id(1)).unwrap().watched_ms, 1200);
        let usage = |id, change| {
            scoped(
                1,
                g,
                HostEvent::ComponentUse {
                    use_id: Id(id),
                    change,
                },
            )
        };
        stats
            .event(usage(1, super::ComponentChange::End), &mut host)
            .unwrap();
        for n in 1..=2 {
            host.clock_ms += 1000;
            stats
                .event(
                    scoped(
                        1,
                        g,
                        HostEvent::StateChanged {
                            generation: g,
                            snapshot: PlaybackSnapshot {
                                media: Some(Id(1)),
                                paused: n == 2,
                                ..Default::default()
                            },
                        },
                    ),
                    &mut host,
                )
                .unwrap();
        }
        let idle = stats.windows.get(&Id(1)).unwrap();
        assert_eq!(idle.watched_ms, 1200);
        assert!(idle.last_tick_ms.is_none());
        assert!(idle.snapshot.as_ref().unwrap().paused);
        stats.event(scoped(1, g, tick(false)), &mut host).unwrap();
        stats
            .event(usage(2, super::ComponentChange::Begin), &mut host)
            .unwrap();
        let active = stats.windows.get(&Id(1)).unwrap();
        assert_eq!(active.watched_ms, 0);
        assert_eq!(active.last_tick_ms, Some(host.clock_ms));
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

        begin(&mut stats, &mut host, 1, gen0);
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
        begin(&mut stats, &mut host, 2, gen0);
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
    fn rich_snapshot_renders_resolution_hwdec_tracks_ab_loop_and_safe_commands() {
        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();
        let grants = manifest_grants();

        stats.event(init_with_grants(), &mut host).unwrap();
        begin(&mut stats, &mut host, 1, gen0);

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
        // Additive Widget::Row containing Widget::Badge chips rendered when ui_widgets_v2 is advertised.
        assert!(panel.sections[0].widgets.iter().any(|w| matches!(
            w,
            Widget::Row { children, .. }
                if children.iter().any(|c| matches!(c, Widget::Badge { text, .. } if text == "4K"))
        )));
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
        assert!(speed_reset.iter().all(|c| !matches!(
            c,
            HostCommand::ShowOsd { .. } | HostCommand::ShowToast { .. }
        )));
        assert!(speed_reset.iter().any(|c| matches!(
            c,
            HostCommand::SetSpeed { speed } if (*speed - 1.0).abs() < 1e-6
        )));
    }

    #[test]
    fn workspace_events_hud_clipboard_settings_and_capability_fallbacks_work() {
        let manifest: iris_plugin_sdk::api::v2::Manifest =
            iris_plugin_sdk::serde_json::from_str(include_str!("../plugin.json")).unwrap();
        manifest.validate().unwrap();
        assert_eq!(manifest.api_version.as_deref(), Some("0.0.9"));
        assert!(
            manifest
                .check_api_compatibility(iris_plugin_sdk::api::PLUGIN_API_VERSION)
                .is_compatible()
        );
        assert_eq!(
            manifest
                .preset
                .as_ref()
                .and_then(|p| p.layout.as_ref())
                .and_then(|l| l.sidebar_mode),
            Some(SidebarTab::Browse)
        );

        let mut stats = Stats::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();
        let grants = manifest_grants();

        stats.event(init_with_grants(), &mut host).unwrap();
        begin(&mut stats, &mut host, 1, gen0);

        // WorkspaceChanged updates workspace chips & stat row.
        let ws_cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::WorkspaceChanged {
                        locale: "zh-CN".into(),
                        theme_mode: "dark".into(),
                        active_theme_id: "example.slate-minimal".into(),
                        fullscreen: false,
                        always_on_top: true,
                        sidebar_open: true,
                        sidebar_mode: SidebarTab::Browse,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(ws_cmds.iter().all(|c| c.authorized(&grants)));
        let panel = sidebar_panel(&ws_cmds);
        assert!(panel.sections[0].widgets.iter().any(|w| matches!(
            w,
            Widget::Row { children, .. }
                if children.iter().any(|c| matches!(c, Widget::Badge { text, .. } if text == "zh-CN"))
        )));
        assert!(panel.sections[1].widgets.iter().any(|w| matches!(
            w,
            Widget::Stat { label, value, .. }
                if label == "工作区状态" && value.contains("example.slate-minimal") && value.contains("置顶")
        )));

        stats
            .event(scoped(1, gen0, tick(false)), &mut host)
            .unwrap();
        // Playback effects are arbitrated by the host. Never announce them in advance.
        let pause_cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "pause_toggle".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(pause_cmds.iter().all(|c| c.authorized(&grants)));
        assert!(
            pause_cmds
                .iter()
                .any(|c| matches!(c, HostCommand::SetPaused { paused: true }))
        );
        assert!(pause_cmds.iter().all(|c| !matches!(
            c,
            HostCommand::ShowOsd { .. } | HostCommand::ShowToast { .. }
        )));

        // CopyToClipboard on user-initiated command.
        let copy_cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Command {
                        id: "copy_summary".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(copy_cmds.iter().all(|c| c.authorized(&grants)));
        assert!(copy_cmds.iter().any(|c| matches!(
            c,
            HostCommand::CopyToClipboard { text } if text.contains("example.slate-minimal")
        )));

        // Toggle HUD emits OverlayNode::Circle and OverlayNode::Polyline, then clears cleanly.
        let hud_on = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Command {
                        id: "toggle_hud".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(hud_on.iter().all(|c| c.authorized(&grants)));
        assert!(hud_on.iter().any(|c| matches!(
            c,
            HostCommand::SetOverlay { nodes }
                if nodes.iter().any(|n| matches!(n, OverlayNode::Circle { .. }))
                && nodes.iter().any(|n| matches!(n, OverlayNode::Polyline { .. }))
        )));

        // Settings command opens sized modal; submitting closes modal & toggles HUD off.
        let settings_cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Command {
                        id: "open_settings".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(settings_cmds.iter().any(|c| matches!(
            c,
            HostCommand::OpenModal { modal }
                if modal.id == "watch_stats_settings" && modal.width == Some(440.0)
        )));

        let submit_cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::ModalSubmit {
                        id: "watch_stats_settings".into(),
                        values: BTreeMap::from([
                            ("hud_enabled".into(), "false".into()),
                            ("osd_feedback".into(), "false".into()),
                        ]),
                        action: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            submit_cmds
                .iter()
                .any(|c| matches!(c, HostCommand::CloseModal { .. }))
        );
        assert!(
            submit_cmds
                .iter()
                .any(|c| matches!(c, HostCommand::SetOverlay { nodes } if nodes.is_empty()))
        );

        // Without `UiModal`, `open_settings` falls back to focusing the Browse sidebar.
        let mut no_modal = Stats::default();
        no_modal
            .event(init_event(Role::Control), &mut host)
            .unwrap();
        begin(&mut no_modal, &mut host, 1, gen0);
        let fallback_settings = no_modal
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Command {
                        id: "open_settings".into(),
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(fallback_settings.iter().any(|c| matches!(
            c,
            HostCommand::FocusSidebar {
                open: Some(true),
                mode: Some(SidebarTab::Browse),
            }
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
        stats.event(init_with_grants(), &mut host).unwrap();
        begin(&mut stats, &mut host, 1, gen0);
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
            begin(&mut stats, &mut host, w, gen0);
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
        begin(&mut stats, &mut host, 5, gen0);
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
    }

    #[test]
    fn hud_preset_lifecycle_toggles_overlay_and_requests_activation() {
        let mut host = MockHost::default();
        let mut stats = Stats::default();
        let gen0 = Generation {
            context: Id(1),
            media: Id(0),
            seek: Id(0),
        };
        stats.event(init_with_grants(), &mut host).unwrap();
        begin(&mut stats, &mut host, 1, gen0);
        let cmds = stats
            .event(
                scoped(
                    1,
                    gen0,
                    HostEvent::Action {
                        id: "toggle_hud_preset".into(),
                        value: None,
                        snapshot: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            cmds.iter()
                .any(|c| matches!(c, HostCommand::ActivatePreset { active: true }))
        );

        let enter_cmds = stats
            .event(scoped(1, gen0, HostEvent::PresetActivated), &mut host)
            .unwrap();
        assert!(enter_cmds.iter().any(|c| matches!(
            c,
            HostCommand::SetOverlay { nodes } if !nodes.is_empty()
        )));

        let exit_cmds = stats
            .event(scoped(1, gen0, HostEvent::PresetDeactivated), &mut host)
            .unwrap();
        assert!(exit_cmds.iter().any(|c| matches!(
            c,
            HostCommand::SetOverlay { nodes } if nodes.is_empty()
        )));
    }
}
