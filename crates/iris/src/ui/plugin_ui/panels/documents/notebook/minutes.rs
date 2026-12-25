//! The minutes of a recording: one saved transcript per audio track and the summary made
//! from it. A panel whose only widget is a read-only transcription document shows it.
use super::*;
use crate::{
    theme::{SPACE_SM, ThemeFonts},
    ui::{
        kit::{ButtonSize, ButtonVariant, IconSize, copy::CopyButton, form::checkbox_row, icon},
        strings::chrome::track_label,
    },
};
use gpui::{ListAlignment, ListOffset, ListState, SharedString, StyleRefinement, list};
use iris_core::player::Track;
use iris_plugin_host::speech::minutes::{
    Action, Archive, Claim, Highlights, Record, is_named, next_name, revise, several, summarize,
};
use iris_plugin_host::speech::voices;
use std::{cell::Cell, fmt::Write as _, rc::Rc};

pub(in crate::ui::plugin_ui::panels) mod edit;
pub(in crate::ui::plugin_ui::panels) mod excerpt;

/// Labels of the choices before something is sent.
const LABEL_W: f32 = 48.;
const GAP: f32 = 12.;
const SUMMARY_PLACE: &str = "本机 Codex 的 ChatGPT 登录";

#[derive(Default)]
enum Store {
    /// Nothing the panel could keep a transcript of.
    #[default]
    Closed,
    Reading,
    Ready(Archive),
    Failed,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Summary,
    Transcript,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    Line(usize),
    /// Whoever says a line. Only ever edited, never picked.
    Speaker(usize),
    Decision(usize),
    Action(usize),
}
impl Pick {
    fn claim(self) -> Option<Claim> {
        match self {
            Self::Line(_) | Self::Speaker(_) => None,
            Self::Decision(i) => Some(Claim::Decision(i)),
            Self::Action(i) => Some(Claim::Action(i)),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Track,
    Speech,
    Voices,
    Summary,
}

/// The network that tells voices apart. The user fetches it once.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum VoiceModel {
    #[default]
    Absent,
    Fetching,
    Ready,
}

/// Who is in the record, and where in the recording to hear them.
pub(super) struct KnownVoices {
    pub people: usize,
    /// The longest lines of each person, as person, start and length in seconds.
    pub samples: Vec<(usize, f64, f64)>,
}

pub(super) struct Minutes {
    source: Option<Source>,
    store: Store,
    /// Covered milliseconds of the record on disk, zero without one.
    saved_ms: u64,
    /// Covered and total milliseconds of the transcript on screen.
    progress: Option<(u64, u64)>,
    highlights: Option<Highlights>,
    /// Indexes of the finished actions, ascending.
    done: Vec<usize>,
    /// A tick or a corrected text is on its way to disk.
    pub(super) saving: bool,
    /// Counts those changes, so the ones made during a write are not missed.
    changes: u64,
    page: Page,
    pick: Option<Pick>,
    /// The line or action whose text is open in the fields.
    edit: Option<Pick>,
    /// A summary finished while the transcript was on screen.
    fresh: bool,
    /// The renewal page is open. True starts over from the audio.
    renew: Option<bool>,
    open_field: Option<Field>,
    services: Vec<SpeechEndpoint>,
    service: usize,
    skip_summary: bool,
    voice_model: VoiceModel,
    skip_voices: bool,
    /// The user agreed to a summary when they started the running transcript.
    then_summarize: bool,
    /// The failure on screen is the transcript's, not the summary's.
    transcript_failed: bool,
    list: ListState,
    /// Cleared by the scroll wheel, set again by the arrow beside the time.
    follow: Rc<Cell<bool>>,
    second: u64,
    line: Option<usize>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probes: Probes,
}
#[cfg(any(debug_assertions, feature = "devtools"))]
type Probes = Rc<std::cell::RefCell<std::collections::BTreeMap<String, Rc<Cell<[f32; 4]>>>>>;

impl Default for Minutes {
    fn default() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        let follow = Rc::new(Cell::new(true));
        let scrolled = follow.clone();
        list.set_scroll_handler(move |_, _, _| scrolled.set(false));
        Self {
            source: None,
            store: Store::Closed,
            saved_ms: 0,
            progress: None,
            highlights: None,
            done: vec![],
            saving: false,
            changes: 0,
            page: Page::Summary,
            pick: None,
            edit: None,
            fresh: false,
            renew: None,
            open_field: None,
            services: vec![],
            service: 0,
            skip_summary: false,
            voice_model: VoiceModel::Absent,
            skip_voices: false,
            then_summarize: false,
            transcript_failed: false,
            list,
            follow,
            second: 0,
            line: None,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            probes: Default::default(),
        }
    }
}

impl Minutes {
    pub(super) fn archive(&self) -> Option<&Archive> {
        match &self.store {
            Store::Ready(archive) => Some(archive),
            _ => None,
        }
    }
    /// Covered and total milliseconds of the record on disk.
    pub(super) fn saved(&self) -> (u64, u64) {
        (self.saved_ms, self.progress.map_or(0, |(_, end)| end))
    }
    /// What outlasts a summary that covered less than the transcript does now.
    pub(super) fn kept(&self) -> (Option<Highlights>, Vec<usize>) {
        let mut kept = Highlights::default();
        let done = self
            .highlights
            .as_ref()
            .map_or(vec![], |old| kept.carry(old, &self.done));
        ((!kept.actions.is_empty()).then_some(kept), done)
    }
    fn complete(&self) -> bool {
        let (saved, end) = self.saved();
        end > 0 && saved == end
    }
    fn sync_list(&self, lines: usize) {
        let shown = self.list.item_count();
        if lines > shown {
            self.list.splice(shown..shown, lines - shown);
        } else {
            self.list.splice(lines..shown, 0);
        }
        // Chapter titles sit above their first line and come and go with the summary.
        self.list.remeasure();
    }
    fn reveal(&self, line: usize) {
        self.list.scroll_to(ListOffset {
            item_ix: line.saturating_sub(2),
            offset_in_item: px(0.),
        });
    }
    /// Where the line being played is, once the reader has scrolled it out of sight.
    fn away(&self) -> Option<Icon> {
        let line = self.line.filter(|_| !self.follow.get())?;
        if self.list.item_is_above_viewport(line) == Some(true) {
            return Some(Icon::ArrowUp);
        }
        // The list only measures lines near the visible ones, so no answer means further down.
        (self.list.item_is_below_viewport(line) != Some(false)).then_some(Icon::ArrowDown)
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn diagnostics(&self) -> String {
        let rects = self
            .probes
            .borrow()
            .iter()
            .map(|(name, rect)| format!(r#""{name}":{:?}"#, rect.get()))
            .collect::<Vec<_>>()
            .join(",");
        let (page, pick) = (
            match self.page {
                Page::Summary => "summary",
                Page::Transcript => "transcript",
            },
            match self.pick {
                None => String::new(),
                Some(Pick::Line(i) | Pick::Speaker(i)) => format!("line-{i}"),
                Some(Pick::Decision(i)) => format!("decision-{i}"),
                Some(Pick::Action(i)) => format!("action-{i}"),
            },
        );
        format!(
            r#""editing":{},"saved":{},"coverage":{:?},"archive_ready":{},"highlights":{},"done":{:?},"page":"{page}","pick":"{pick}","line":{},"follow":{},"controls":{{{rects}}}"#,
            self.edit.is_some(),
            self.saved_ms,
            self.progress.map_or([0, 0], |(done, end)| [done, end]),
            self.archive().is_some(),
            self.highlights.is_some(),
            self.done,
            self.line.map_or(-1, |i| i as isize),
            self.follow.get(),
        )
    }
}

impl Notebook {
    /// Another recording is open. Where to send things is the user's choice, not its data.
    pub(super) fn forget(&mut self) {
        let old = std::mem::take(self).minutes;
        self.minutes.services = old.services;
        self.minutes.service = old.service;
        self.minutes.skip_summary = old.skip_summary;
        self.minutes.voice_model = old.voice_model;
        self.minutes.skip_voices = old.skip_voices;
    }
    fn record(&self) -> Option<Record> {
        let (covered_ms, duration_ms) = self.minutes.saved();
        (covered_ms > 0).then(|| Record {
            duration_ms,
            covered_ms,
            lines: self.lines.clone(),
            people: self.people.clone(),
            highlights: self.minutes.highlights.clone(),
            done: self.minutes.done.clone(),
        })
    }
    fn show_record(&mut self, record: Option<Record>, media: String) {
        let m = &mut self.minutes;
        m.saved_ms = record.as_ref().map_or(0, |r| r.covered_ms);
        m.progress = record.as_ref().map(|r| (r.covered_ms, r.duration_ms));
        self.line_media = record.is_some().then_some(media);
        (self.lines, self.people, m.highlights, m.done) = record
            .map(|r| (r.lines, r.people, r.highlights, r.done))
            .unwrap_or_default();
        m.pick = None;
        m.line = None;
        m.sync_list(self.lines.len());
    }
    /// Nothing when voices are not to be told apart, or were not for the lines there are.
    pub(super) fn known_voices(&self) -> Option<KnownVoices> {
        const EACH: usize = 3;
        let m = &self.minutes;
        if m.skip_voices
            || m.voice_model != VoiceModel::Ready
            || (self.people.is_empty() && !self.lines.is_empty())
        {
            return None;
        }
        let mut known = vec![];
        for person in 0..self.people.len() {
            let own = self.lines.iter().filter(|l| l.speaker == Some(person));
            let mut own: Vec<_> = own.map(|l| (l.end_ms - l.ms, l.ms)).collect();
            own.sort_unstable_by(|a, b| b.cmp(a));
            known.extend((own.iter().take(EACH)).map(|&(length, start)| {
                let seconds = |ms| ms as f64 / 1000.;
                (person, seconds(start), seconds(length).min(10.))
            }));
        }
        Some(KnownVoices {
            people: self.people.len(),
            samples: known,
        })
    }
    /// The people once `line` is in, which may bring the next one.
    pub(super) fn people_with(&self, line: Option<&Line>) -> Vec<String> {
        let mut people = self.people.clone();
        if line.and_then(|line| line.speaker) == Some(people.len()) {
            people.push(next_name(&people));
        }
        people
    }
    /// How a line reads on its own: with the speaker once there are several.
    fn said(&self, line: &Line) -> String {
        match self.speaker(line).filter(|_| several(&self.lines)) {
            Some(name) => format!("{name}：{}", line.text),
            None => line.text.clone(),
        }
    }
    fn speaker(&self, line: &Line) -> Option<&str> {
        self.people.get(line.speaker?).map(|name| &**name)
    }
    /// Clear the screen for a new transcript. The record on disk stays for now. People with
    /// a name of their own are looked for again.
    pub(super) fn start_over(&mut self, duration_ms: u64) -> Option<KnownVoices> {
        let named: Vec<usize> = (0..self.people.len())
            .filter(|&i| is_named(&self.people[i]))
            .collect();
        self.people.retain(|name| is_named(name));
        self.lines.retain_mut(|line| {
            line.speaker = named.iter().position(|&i| line.speaker == Some(i));
            line.speaker.is_some()
        });
        let known = self.known_voices();
        if known.is_none() {
            self.people.clear();
        }
        self.lines.clear();
        let m = &mut self.minutes;
        m.highlights = None;
        m.done.clear();
        m.pick = None;
        m.line = None;
        m.progress = Some((0, duration_ms));
        m.sync_list(0);
        known
    }
    /// One more segment is on screen, and on disk once it passes the record there.
    pub(super) fn extend_record(&mut self, archive: Option<Archive>, covered: u64, duration: u64) {
        let m = &mut self.minutes;
        if let Some(archive) = archive {
            m.store = Store::Ready(archive);
        }
        m.saved_ms = m.saved_ms.max(covered);
        m.progress = Some((covered, duration));
        if m.highlights.as_ref().is_some_and(|h| !h.only_reworded()) {
            m.pick = m.pick.filter(|pick| matches!(pick, Pick::Line(_)));
        }
        (m.highlights, m.done) = m.kept();
        m.sync_list(self.lines.len());
    }
    fn chapter(&self, line: usize) -> Option<&str> {
        let chapters = &self.minutes.highlights.as_ref()?.chapters;
        let chapter = chapters.iter().find(|c| c.sources[0] == line)?;
        Some(&chapter.text)
    }
    fn sources(&self, pick: Pick) -> &[usize] {
        let found = self.minutes.highlights.as_ref().and_then(|h| match pick {
            Pick::Line(_) | Pick::Speaker(_) => None,
            Pick::Decision(i) => h.decisions.get(i).map(|item| &item.sources),
            Pick::Action(i) => h.actions.get(i).map(|item| &item.sources),
        });
        found.map_or(&[], |sources| sources)
    }
    /// The line a picked item is timed by: where a conclusion was settled, or where the rest begins.
    fn anchor(&self, pick: Pick) -> usize {
        match (pick, &self.minutes.highlights) {
            (Pick::Decision(i), Some(h)) => h.decisions[i].agreed,
            _ => self.sources(pick)[0],
        }
    }
    /// The picked item, or the whole page without one.
    fn copied_text(&self) -> String {
        let m = &self.minutes;
        let mut out = String::new();
        let at = |line: usize| clock(self.lines[line].ms);
        match (m.pick, &m.highlights) {
            (Some(Pick::Line(i) | Pick::Speaker(i)), _) => {
                out += self.lines.get(i).map_or("", |l| &l.text)
            }
            (Some(Pick::Decision(i)), Some(h)) => {
                out += h.decisions.get(i).map_or("", |item| &item.text);
            }
            (Some(Pick::Action(i)), Some(h)) => {
                if let Some(item) = h.actions.get(i) {
                    let _ = write!(out, "{}（{}）", item.text, owner(item));
                }
            }
            (None, Some(h)) if m.page == Page::Summary => {
                if !h.overview.is_empty() {
                    let _ = writeln!(out, "{}", overview_title(m));
                }
                for item in &h.overview {
                    let _ = writeln!(out, "{}", item.text);
                }
                if !h.decisions.is_empty() {
                    let _ = writeln!(out, "\n{}", decisions_title(h));
                    for item in &h.decisions {
                        let _ = writeln!(out, "{}  {}", at(item.agreed), item.text);
                    }
                }
                if !h.actions.is_empty() {
                    let _ = writeln!(out, "\n待办");
                    for (i, item) in h.actions.iter().enumerate() {
                        let mark = if m.done.contains(&i) { "x" } else { " " };
                        let _ = writeln!(
                            out,
                            "[{mark}] {}  {}（{}）",
                            at(item.sources[0]),
                            item.text,
                            owner(item)
                        );
                    }
                }
                if !h.chapters.is_empty() {
                    let _ = writeln!(out, "\n章节");
                    for item in &h.chapters {
                        let _ = writeln!(out, "{}  {}", at(item.sources[0]), item.text);
                    }
                }
            }
            _ => {
                for line in &self.lines {
                    let _ = writeln!(out, "{}  {}", clock(line.ms), self.said(line));
                }
            }
        }
        out.trim().into()
    }
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
/// Who takes an action and by when. A missing owner is always spelled out.
fn owner(item: &Action) -> String {
    let who = match item.owner.trim() {
        "" => "负责人未指定",
        who => who,
    };
    match item.due.trim() {
        "" => who.into(),
        due => format!("{who} · {due}"),
    }
}
fn overview_title(m: &Minutes) -> String {
    match m.progress {
        Some((covered, end)) if covered < end => format!("概览，只到 {}", clock(covered)),
        _ => "概览".into(),
    }
}
/// A talk has points but nothing to do, a meeting settles things.
fn decisions_title(h: &Highlights) -> &'static str {
    if h.actions.is_empty() {
        "要点"
    } else {
        "结论"
    }
}
fn internal_tracks(shell: &WindowShell) -> Vec<&Track> {
    let mut tracks = shell.playback_view().tracks_of(TrackKind::Audio);
    tracks.retain(|track| !track.external);
    tracks
}

impl Document {
    fn holds_minutes(&self) -> bool {
        matches!(self.info.content, Content::ReadOnly { .. })
            && self
                .info
                .markdown
                .is_some_and(|md| md.transcription && md.time_links)
    }
}
/// The document of a panel that shows nothing but minutes.
pub(in crate::ui::plugin_ui) fn document(shell: &WindowShell, mount: Id) -> Option<&Document> {
    let [Widget::Document { id, .. }] = &shell.panels.mounts.get(&mount)?.widgets[..] else {
        return None;
    };
    shell
        .panels
        .docs
        .values()
        .find(|d| !d.orphan && d.mount() == Some(mount) && d.info.field == *id && d.holds_minutes())
}

impl WindowShell {
    fn minutes_mut(&mut self, id: Id) -> Option<&mut Notebook> {
        self.panels.docs.get_mut(&id).map(|d| &mut d.notebook)
    }
    pub(super) fn restore_minutes(&mut self, cx: &mut Context<Self>) {
        let stale = self
            .panels
            .docs
            .iter()
            .filter(|(id, doc)| {
                let source = &doc.notebook.minutes.source;
                doc.holds_minutes() && source.as_ref().is_none_or(|s| !self.same_source(**id, s))
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in stale {
            self.load_minutes(id, cx);
        }
    }

    /// Show the record on disk for the current media and track. A reload of the same
    /// track keeps the view in place, so stopping a task does not lose the reading position.
    pub(super) fn load_minutes(&mut self, id: Id, cx: &mut Context<Self>) {
        let setup = self.note_source(id, true, true).and_then(|source| {
            let MediaUri::Local(media) = self.playback_view().current_media_uri()? else {
                return None;
            };
            let mount = self
                .panels
                .mounts
                .get(&self.panels.docs.get(&id)?.mount()?)?;
            let layout = mount.layout_file.as_ref()?.with_extension("minutes");
            Some((source, layout, media, mount.spec.speech.clone()))
        });
        let moved = |n: &Notebook| match (&setup, &n.minutes.source) {
            (Some((now, ..)), Some(prior)) => !prior.same_track(now),
            _ => true,
        };
        if self
            .panels
            .docs
            .get(&id)
            .is_some_and(|d| moved(&d.notebook))
        {
            self.flush_edit(id, cx);
        }
        let Some(n) = self.minutes_mut(id) else {
            return;
        };
        let Some((source, directory, media, declared)) = setup else {
            n.forget();
            return;
        };
        let prior = n.minutes.source.as_ref();
        if prior.is_none_or(|prior| !prior.same_track(&source)) {
            n.forget();
        }
        n.minutes.saving = false;
        n.minutes.store = Store::Reading;
        n.minutes.source = Some(source.clone());
        cx.spawn(async move |this, cx| {
            let track = source.track.unwrap_or_default();
            let (opened, services, heard) = cx
                .background_executor()
                .spawn(async move {
                    let services = declared
                        .and_then(|declared| iris_plugin_host::speech::services(declared).ok());
                    let opened = Archive::open(&directory, &media, track);
                    (opened, services, voices::installed())
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !shell.same_source(id, &source) {
                    return;
                }
                let Some(n) = shell.minutes_mut(id) else {
                    return;
                };
                let pending = n.minutes.source.as_ref();
                if !matches!(n.minutes.store, Store::Reading)
                    || pending.is_none_or(|pending| !pending.same_track(&source))
                {
                    return;
                }
                n.minutes.set_services(services.unwrap_or_default());
                if heard {
                    n.minutes.voice_model = VoiceModel::Ready;
                }
                match opened {
                    Ok((archive, record)) => {
                        n.minutes.store = Store::Ready(archive);
                        n.show_record(record, source.media);
                    }
                    Err(_) => n.minutes.store = Store::Failed,
                }
                shell.track_minutes(cx);
                shell.notify_ui(cx);
            });
        })
        .detach();
    }

    /// Keep the time and the line being played current while a transcript is open.
    pub(in crate::ui) fn track_minutes(&mut self, cx: &mut Context<Self>) {
        let time = self.playback_view().state().time_pos;
        // An exact seek lands on the frame before the line it was aimed at.
        let ms = (time.max(0.) * 1000.) as u64 + 100;
        let mut moved = false;
        for d in self.panels.docs.values_mut() {
            let n = &mut d.notebook;
            if n.minutes.archive().is_none() {
                continue;
            }
            let line = n.lines.partition_point(|l| l.ms <= ms).checked_sub(1);
            if let Some(line) = line.filter(|_| line != n.minutes.line && n.minutes.follow.get()) {
                n.minutes.reveal(line);
            }
            moved |= line != n.minutes.line || n.minutes.second != ms / 1000;
            n.minutes.line = line;
            n.minutes.second = ms / 1000;
        }
        if moved {
            self.notify_ui(cx);
        }
    }

    /// Start or continue the transcript with the service whose name is on screen.
    fn transcribe_minutes(
        &mut self,
        id: Id,
        mode: TranscriptionMode,
        displayed: &SpeechEndpoint,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = self.panels.docs.get(&id).map(|d| &d.notebook.minutes) else {
            return;
        };
        if m.services.get(m.service) != Some(displayed) {
            return;
        }
        if m.voice_model == VoiceModel::Fetching && !m.skip_voices {
            self.show_error_toast("声纹模型还在下载，等它下完，或者改成不区分人物", cx);
            return;
        }
        let summarize = match mode {
            TranscriptionMode::Resume => m.then_summarize,
            _ => m.renew.is_some() || !m.skip_summary,
        };
        match self.clip(id, mode, m.services.clone(), m.service) {
            Ok(clip) => {
                if !self.edit_blocks(id, cx)
                    && self.begin_transcription(id, clip, cx)
                    && let Some(n) = self.minutes_mut(id)
                {
                    n.message = None;
                    n.minutes.then_summarize = summarize;
                    n.minutes.renew = None;
                    n.minutes.open_field = None;
                    n.minutes.fresh = false;
                    n.minutes.page = Page::Transcript;
                }
            }
            Err(reason) => self.show_error_toast(reason, cx),
        }
    }
    pub(super) fn transcript_ended(&mut self, id: Id, complete: bool, cx: &mut Context<Self>) {
        let Some(n) = self.minutes_mut(id) else {
            return;
        };
        n.minutes.transcript_failed = !complete;
        if !complete {
            self.load_minutes(id, cx);
            return;
        }
        n.message = None;
        if n.minutes.then_summarize && !n.lines.is_empty() {
            self.summarize_minutes(id, cx);
        }
    }

    fn summarize_minutes(&mut self, id: Id, cx: &mut Context<Self>) {
        self.ask_summary(id, None, cx);
    }
    /// Summarize the transcript, or restate only one claim after its evidence was corrected.
    fn ask_summary(&mut self, id: Id, claim: Option<Claim>, cx: &mut Context<Self>) {
        if self.edit_blocks(id, cx) {
            return;
        }
        let Some(n) = self.panels.docs.get(&id).map(|d| &d.notebook) else {
            return;
        };
        let (Some(source), Some(archive), Some(mut record)) =
            (&n.minutes.source, n.minutes.archive(), n.record())
        else {
            return;
        };
        if self.note_grant(id, Capability::TranscribeAudio).is_none()
            || n.lines.is_empty()
            || !self.same_source(id, source)
            || self.panels.docs.values().any(|d| d.notebook.busy())
        {
            self.show_error_toast("音轨或授权已变化，或有其他任务正在进行", cx);
            return;
        }
        let source = source.clone();
        let guard = source.clone();
        let archive = archive.clone();
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let token = signal.clone();
            let generated = cx
                .background_executor()
                .spawn(async move {
                    if let (Some(claim), Some(notes)) = (claim, &mut record.highlights) {
                        revise(&record.lines, &record.people, notes, claim, &token)?;
                    } else {
                        let mut made = summarize(&record.lines, &record.people, &token)?;
                        if let Some(old) = &record.highlights {
                            record.done = made.carry(old, &record.done);
                        }
                        record.highlights = Some(made);
                    }
                    let saved = archive.save(&record, &token);
                    Ok::<_, anyhow::Error>((record, saved))
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if signal.is_cancelled() || !shell.same_source(id, &guard) {
                    return;
                }
                let Some(n) = shell.minutes_mut(id) else {
                    return;
                };
                n.job = None;
                let mut problem = None;
                n.message = match generated {
                    Ok((record, Ok(archive))) => {
                        let m = &mut n.minutes;
                        m.store = Store::Ready(archive);
                        m.highlights = record.highlights;
                        m.done = record.done;
                        if claim.is_none() {
                            m.pick = None;
                            m.fresh = m.page == Page::Transcript;
                        }
                        m.sync_list(n.lines.len());
                        None
                    }
                    failed if claim.is_some() => {
                        problem = Some(if failed.is_ok() {
                            "没有存上，这条还是原来的"
                        } else {
                            "没有更新成，这条还是原来的。请检查 Codex 命令行、登录状态和网络"
                        });
                        None
                    }
                    Ok((_, Err(_))) => Some("纪要没有存上，原来的内容还在"),
                    Err(_) => Some("请检查 Codex 命令行、登录状态和网络"),
                };
                if let Some(problem) = problem {
                    shell.show_error_toast(problem, cx);
                }
                shell.notify_ui(cx);
            });
        });
        if let Some(n) = self.minutes_mut(id) {
            n.message = None;
            n.minutes.transcript_failed = false;
            n.minutes.renew = None;
            n.minutes.open_field = None;
            n.minutes.fresh = false;
            n.job = Some(Job {
                cancel,
                source,
                work: if claim.is_some() {
                    Work::Revise
                } else {
                    Work::Summarize
                },
                _task: task,
            });
        }
        self.notify_ui(cx);
    }

    fn tick_action(&mut self, id: Id, index: usize, cx: &mut Context<Self>) {
        let Some(n) = self.minutes_mut(id) else {
            return;
        };
        let m = &mut n.minutes;
        if n.job.is_some() || m.archive().is_none() {
            return;
        }
        match m.done.binary_search(&index) {
            Ok(at) => {
                m.done.remove(at);
            }
            Err(at) => m.done.insert(at, index),
        }
        self.save_minutes(id, cx);
    }
    /// The user looked at a claim whose evidence was corrected, and it still holds.
    fn confirm_claim(&mut self, id: Id, claim: Claim, cx: &mut Context<Self>) {
        let Some(n) = self.minutes_mut(id) else {
            return;
        };
        if n.job.is_some() || n.minutes.archive().is_none() {
            return;
        }
        let notes = n.minutes.highlights.as_mut();
        if let Some(stale) = notes.and_then(|h| h.stale(claim)) {
            *stale = false;
            self.save_minutes(id, cx);
        }
    }
    /// Write what the user just changed in the record on screen.
    fn save_minutes(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(m) = self.minutes_mut(id).map(|n| &mut n.minutes) else {
            return;
        };
        let Some(source) = m.source.clone() else {
            return;
        };
        m.changes += 1;
        let writing = std::mem::replace(&mut m.saving, true);
        self.notify_ui(cx);
        if writing {
            return;
        }
        cx.spawn(async move |this, cx| {
            // Changes made while one is being written go out together in the next round.
            loop {
                let Ok(Some((archive, record, written))) = this.update(cx, |shell, _| {
                    let n = shell
                        .same_source(id, &source)
                        .then(|| shell.minutes_mut(id))??;
                    Some((n.minutes.archive()?.clone(), n.record()?, n.minutes.changes))
                }) else {
                    return;
                };
                let saved = cx
                    .background_executor()
                    .spawn(async move { archive.save(&record, &CancelToken::default()) })
                    .await;
                let again = this.update(cx, |shell, cx| {
                    if !shell.same_source(id, &source) {
                        return false;
                    }
                    let Some(n) = shell.minutes_mut(id) else {
                        return false;
                    };
                    match saved {
                        Ok(archive) => {
                            n.minutes.store = Store::Ready(archive);
                            n.minutes.saving = n.minutes.changes != written;
                            n.minutes.saving
                        }
                        Err(_) => {
                            shell.show_error_toast("改动没有存上，已恢复成磁盘上的内容", cx);
                            shell.load_minutes(id, cx);
                            false
                        }
                    }
                });
                if !again.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Play from a line of the transcript.
    fn play_line(&mut self, id: Id, line: usize, cx: &mut Context<Self>) {
        let Some(n) = self.minutes_mut(id) else {
            return;
        };
        let (Some(ms), Some(source)) = (n.lines.get(line).map(|l| l.ms), &n.minutes.source) else {
            return;
        };
        let media = source.media.clone();
        n.minutes.follow.set(true);
        self.note_seek(id, ms, Some(&media), cx);
    }
    fn update_minutes(&mut self, id: Id, cx: &mut Context<Self>, f: impl FnOnce(&mut Minutes)) {
        if let Some(n) = self.minutes_mut(id) {
            f(&mut n.minutes);
        }
        self.notify_ui(cx);
    }
    fn open_minutes_page(&mut self, id: Id, page: Page, cx: &mut Context<Self>) {
        if !self.leave_edit(id, cx) {
            return;
        }
        self.update_minutes(id, cx, |m| {
            if m.page != page {
                m.pick = None;
            }
            m.page = page;
            m.renew = None;
            m.fresh &= page == Page::Transcript;
        });
    }
    /// Tell voices apart from now on. The first time fetches what that takes.
    fn tell_voices(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(m) = self.minutes_mut(id).map(|n| &mut n.minutes) else {
            return;
        };
        m.skip_voices = false;
        m.open_field = None;
        if m.voice_model == VoiceModel::Absent {
            m.voice_model = VoiceModel::Fetching;
            cx.spawn(async move |this, cx| {
                let fetched = cx
                    .background_executor()
                    .spawn(async move { voices::install() })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    let state = if let Err(error) = fetched {
                        log::warn!("voice model download failed: {error:#}");
                        shell.show_error_toast("声纹模型没有下载成，请检查网络后再选一次", cx);
                        VoiceModel::Absent
                    } else {
                        VoiceModel::Ready
                    };
                    shell.update_minutes(id, cx, |m| m.voice_model = state);
                });
            })
            .detach();
        }
        self.notify_ui(cx);
    }
    /// Unfold a choice. The services are read again, so an edited file shows up here.
    fn open_minutes_field(&mut self, id: Id, field: Field, cx: &mut Context<Self>) {
        let services = (field == Field::Speech)
            .then(|| self.speech_services(id))
            .flatten();
        self.update_minutes(id, cx, |m| {
            m.open_field = (m.open_field != Some(field)).then_some(field);
            if let Some(services) = services {
                m.set_services(services);
            }
        });
    }
}
impl Minutes {
    fn set_services(&mut self, services: Vec<SpeechEndpoint>) {
        let chosen = self.services.get(self.service);
        self.service = services
            .iter()
            .position(|service| Some(service) == chosen)
            .unwrap_or(0);
        self.services = services;
    }
}

/// Everything a row needs to draw itself, also from inside the list's callback.
struct View<'a> {
    model: &'a Entity<WindowShell>,
    shell: &'a WindowShell,
    id: Id,
    n: &'a Notebook,
    m: &'a Minutes,
    t: ThemeTokens,
    mono: SharedString,
}
impl<'a> View<'a> {
    fn new(model: &'a Entity<WindowShell>, d: &'a Document, cx: &'a App) -> Self {
        Self {
            model,
            shell: model.read(cx),
            id: d.info.id,
            n: &d.notebook,
            m: &d.notebook.minutes,
            t: ThemeTokens::of(cx),
            mono: ThemeFonts::of(cx).mono,
        }
    }
    fn on(
        &self,
        f: impl Fn(&mut WindowShell, Id, &mut Context<WindowShell>) + 'static,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
        let id = self.id;
        model_listener(self.model, move |s, _: &gpui::ClickEvent, w, cx| {
            f(s, id, cx);
            // The click may have closed the field that had the keyboard.
            if s.text_inputs.active_form_key.is_none() && s.text_inputs.form_focused_here(w) {
                s.reconcile_input_focus(w, cx);
            }
        })
    }
    fn key(&self, name: &str) -> String {
        format!("minutes-{}-{name}", self.id.0)
    }
    /// A control the window tests find by name.
    fn named(&self, name: &str, frame: gpui::Div, control: impl IntoElement) -> gpui::Div {
        let frame = frame.child(control);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let frame = {
            let rect = Rc::<Cell<[f32; 4]>>::default();
            let mut probes = self.m.probes.borrow_mut();
            probes.insert(name.into(), rect.clone());
            crate::ui::plugin_ui::panels::native::measure(frame, &rect)
        };
        #[cfg(not(any(debug_assertions, feature = "devtools")))]
        let _ = name;
        frame
    }
    fn plain(&self, name: &str) -> Button {
        let t = self.t;
        let hover = StyleRefinement::default().text_color(t.text);
        Button::surface(self.key(name), Some(hover), None, t)
    }
    fn row(&self, name: &str) -> Button {
        let t = self.t;
        let hover = StyleRefinement::default().bg(t.hover);
        Button::surface(self.key(name), Some(hover), None, t).w_full()
    }
    fn body_size(&self) -> gpui::Pixels {
        self.t.text_md + px(1.)
    }
    fn line_height(&self) -> gpui::Pixels {
        px((f32::from(self.body_size()) * 1.75).round())
    }
    fn label_width(&self) -> gpui::Pixels {
        px((LABEL_W * f32::from(self.t.text_xs) / 11.).round())
    }
    /// As wide as the longest time in this recording, so a short one leaves no gap.
    fn time_width(&self) -> gpui::Pixels {
        let digits = clock(self.m.saved().1).len() as f32;
        px((digits * 0.625 * f32::from(self.t.text_xs)).ceil())
    }
    fn clock(&self, ms: u64, current: bool) -> gpui::Div {
        let t = self.t;
        div()
            .w(self.time_width())
            .flex_none()
            .text_right()
            .whitespace_nowrap()
            .font_family(self.mono.clone())
            .text_size(t.text_xs)
            .line_height(self.line_height())
            .text_color(if current { t.accent } else { t.text_dim })
            .child(clock(ms))
    }
    /// A time that plays from its line.
    fn jump(&self, name: &str, line: usize, clock: gpui::Div) -> gpui::Div {
        let time = self
            .plain(name)
            .child(clock)
            .tooltip(tip("从这里播放", None))
            .on_click(self.on(move |s, id, cx| s.play_line(id, line, cx)));
        self.named(name, div().flex_none(), time)
    }
    fn body(&self, text: &str) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .text_size(self.body_size())
            .line_height(self.line_height())
            .child(text.to_owned())
    }
    fn heading(&self, text: impl Into<SharedString>) -> gpui::Div {
        div()
            .pl(self.time_width() + px(GAP))
            .text_size(self.t.text_sm)
            .text_color(self.t.text_dim)
            .child(text.into())
    }
    fn title(&self, text: impl Into<SharedString>) -> gpui::Div {
        div()
            .text_size(self.t.text_lg + px(3.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(text.into())
    }
    fn lead(&self, text: impl Into<SharedString>) -> gpui::Div {
        div()
            .text_color(self.t.text_muted)
            .line_height(self.line_height())
            .child(text.into())
    }
    fn fine(&self, text: impl Into<SharedString>) -> gpui::Div {
        div()
            .text_size(self.t.text_sm)
            .text_color(self.t.text_dim)
            .line_height(gpui::relative(1.65))
            .child(text.into())
    }
    fn primary(&self, name: &str, label: &'static str) -> Button {
        let (kind, size) = (ButtonVariant::Primary, ButtonSize::Md);
        Button::text(self.key(name), label, kind, size, self.t).px(px(16.))
    }
    fn action(&self, name: &str, label: &'static str) -> Button {
        let (kind, size) = (ButtonVariant::Secondary, ButtonSize::Sm);
        Button::text(self.key(name), label, kind, size, self.t).text_color(self.t.text)
    }
    fn message(&self, title: impl Into<SharedString>, text: impl Into<SharedString>) -> gpui::Div {
        vstack(8.)
            .flex_1()
            .min_h_0()
            .px(px(20.))
            .pt(px(28.))
            .child(self.title(title))
            .child(self.lead(text))
    }
    fn place(&self) -> String {
        self.m
            .services
            .get(self.m.service)
            .map_or(String::new(), |service| {
                format!("{}，{}", service.model, service.place())
            })
    }

    // The choices before something is sent.

    /// The rules reach as far as the hover background of the rows between them.
    fn rows(&self) -> gpui::Div {
        vstack(0.).child(div().mx(px(-8.)).h(px(1.)).bg(self.t.line))
    }
    fn field(
        &self,
        label: &'static str,
        value: String,
        note: String,
        choice: Option<(Field, &'static str)>,
    ) -> AnyElement {
        let t = self.t;
        let content = hstack(GAP)
            .items_start()
            .w_full()
            .py(px(10.))
            .child(
                div()
                    .w(self.label_width())
                    .flex_none()
                    .text_color(t.text_dim)
                    .child(label),
            )
            .child(
                vstack(2.)
                    .flex_1()
                    .min_w_0()
                    .child(value)
                    .when(!note.is_empty(), |v| {
                        v.child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(note),
                        )
                    }),
            );
        let row = div().mx(px(-8.)).border_b_1().border_color(t.line);
        let Some((field, name)) = choice else {
            return row.px(px(8.)).child(content).into_any_element();
        };
        let button = self
            .row(name)
            .px(px(8.))
            .child(content.child(icon_px(Icon::ChevronDown, px(16.), t.text_dim)))
            .on_click(self.on(move |s, id, cx| s.open_minutes_field(id, field, cx)));
        self.named(name, row, button).into_any_element()
    }
    fn option(
        &self,
        name: &str,
        label: String,
        note: String,
        chosen: bool,
        pick: impl Fn(&mut WindowShell, Id, &mut Context<WindowShell>) + 'static,
    ) -> gpui::Div {
        let t = self.t;
        let button =
            self.row(name)
                .px(px(8.))
                .child(
                    hstack(GAP)
                        .items_start()
                        .py(px(7.))
                        .pl(self.label_width() + px(GAP))
                        .child(vstack(2.).flex_1().min_w_0().child(label).when(
                            !note.is_empty(),
                            |v| {
                                v.child(
                                    div()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_dim)
                                        .child(note),
                                )
                            },
                        ))
                        .child(
                            div()
                                .size(px(16.))
                                .flex_none()
                                .when(chosen, |d| d.child(icon_px(Icon::Check, px(16.), t.text))),
                        ),
                )
                .on_click(self.on(pick));
        self.named(name, div().mx(px(-8.)), button)
    }
    fn track_options(&self) -> Vec<gpui::Div> {
        let shell = self.shell;
        internal_tracks(shell)
            .into_iter()
            .map(|track| {
                let number = track.id;
                self.option(
                    &format!("track-{number}"),
                    format!("音轨 {number}"),
                    track_label(shell.ui_locale(), track),
                    track.selected,
                    move |s, id, cx| {
                        s.update_minutes(id, cx, |m| m.open_field = None);
                        let out = s.app.playback_mut().select_audio(number);
                        s.apply_playback_action(out, cx);
                    },
                )
            })
            .collect()
    }
    fn summary_field(&self, may_skip: bool) -> gpui::Div {
        let skip = may_skip && self.m.skip_summary;
        let field = if skip {
            self.field(
                "总结",
                "不总结".into(),
                String::new(),
                Some((Field::Summary, "summary")),
            )
        } else {
            let choice = may_skip.then_some((Field::Summary, "summary"));
            self.field("总结", "Codex".into(), SUMMARY_PLACE.into(), choice)
        };
        let open = may_skip && self.m.open_field == Some(Field::Summary);
        vstack(0.).child(field).when(open, |v| {
            let choose = |skip: bool| {
                move |s: &mut WindowShell, id, cx: &mut Context<WindowShell>| {
                    s.update_minutes(id, cx, |m| {
                        m.skip_summary = skip;
                        m.open_field = None;
                    });
                }
            };
            v.child(self.option(
                "summary-codex",
                "Codex".into(),
                SUMMARY_PLACE.into(),
                !skip,
                choose(false),
            ))
            .child(self.option(
                "summary-none",
                "不总结".into(),
                "只要原文".into(),
                skip,
                choose(true),
            ))
        })
    }
    fn speech_field(&self) -> gpui::Div {
        let service = &self.m.services[self.m.service];
        let choice = Some((Field::Speech, "speech"));
        let mut note = service.place();
        if service.is_local() {
            note += "。它可能会把声音转发到网上";
        }
        vstack(0.)
            .child(self.field("转写", service.model.clone(), note, choice))
            .children(self.speech_options())
    }
    fn voices_field(&self) -> gpui::Div {
        let m = self.m;
        const HERE: &str = "叫人物 1、人物 2，可以改名。只在这台电脑上分辨";
        let fetch = "先下载 28 MB 的声纹模型，只下一次。之后只在这台电脑上分辨";
        let on = m.voice_model == VoiceModel::Ready && !m.skip_voices;
        let (value, note) = match m.voice_model {
            _ if m.skip_voices => ("不区分", ""),
            VoiceModel::Absent => ("不区分", "想区分的话，要先下载声纹模型"),
            VoiceModel::Fetching => ("区分", "正在下载声纹模型…"),
            VoiceModel::Ready => ("区分", HERE),
        };
        let choice = Some((Field::Voices, "voices"));
        let open = m.open_field == Some(Field::Voices);
        vstack(0.)
            .child(self.field("人物", value.into(), note.into(), choice))
            .when(open, |v| {
                let note = if m.voice_model == VoiceModel::Absent {
                    fetch
                } else {
                    HERE
                };
                let fetching = m.voice_model == VoiceModel::Fetching && !m.skip_voices;
                v.child(self.option(
                    "voices-tell",
                    "区分".into(),
                    note.into(),
                    on || fetching,
                    |s, id, cx| s.tell_voices(id, cx),
                ))
                .child(self.option(
                    "voices-none",
                    "不区分".into(),
                    "原文不写是谁说的".into(),
                    !on && !fetching,
                    |s, id, cx| {
                        s.update_minutes(id, cx, |m| {
                            m.skip_voices = true;
                            m.open_field = None;
                        });
                    },
                ))
            })
    }
    fn speech_options(&self) -> Vec<gpui::Div> {
        if self.m.open_field != Some(Field::Speech) {
            return vec![];
        }
        let services = self.m.services.iter().enumerate();
        services
            .map(|(i, service)| {
                self.option(
                    &format!("speech-{i}"),
                    service.model.clone(),
                    service.place(),
                    i == self.m.service,
                    move |s, id, cx| {
                        s.update_minutes(id, cx, |m| {
                            m.service = i;
                            m.open_field = None;
                        });
                    },
                )
            })
            .collect()
    }
    fn form(&self) -> gpui::Stateful<gpui::Div> {
        vstack(0.)
            .id(self.key("form"))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(20.))
            .pt(px(28.))
            .pb(px(20.))
    }
    /// A form whose buttons stay in sight while a long one scrolls.
    fn with_buttons(&self, form: gpui::Stateful<gpui::Div>, buttons: gpui::Div) -> AnyElement {
        vstack(0.)
            .flex_1()
            .min_h_0()
            .child(form.flex_initial().pb_0())
            .child(buttons.flex_none().px(px(20.)).py(px(20.)))
            .into_any_element()
    }
    fn start(&self) -> AnyElement {
        let (shell, m) = (self.shell, self.m);
        let Some(service) = m.services.get(m.service).cloned() else {
            return self.no_service();
        };
        let end = (shell.playback_view().state().duration.max(0.) * 1000.).round() as u64;
        let track = shell.playback_view().selected_track(TrackKind::Audio);
        let choice = (internal_tracks(shell).len() > 1).then_some((Field::Track, "track"));
        let audio = self.field(
            "声音",
            track.map_or(String::new(), |track| format!("音轨 {}", track.id)),
            track.map_or(String::new(), |track| track_label(shell.ui_locale(), track)),
            choice,
        );
        let (sent, label) = if m.skip_summary {
            ("声音只发给转写服务，画面不会发出去。", "开始转写")
        } else {
            (
                "声音只发给转写服务，转出的文字再发给总结服务，画面不会发出去。",
                "开始生成",
            )
        };
        let go = self
            .primary("start", label)
            .on_click(self.on(move |s, id, cx| {
                s.transcribe_minutes(id, TranscriptionMode::Whole, &service, cx);
            }));
        let recording = if shell.playback_view().kind() == Some(iris_core::library::Kind::Audio) {
            "把这段录音转成纪要"
        } else {
            "把这段录像转成纪要"
        };
        let form = self
            .form()
            .child(self.title(recording).pb(px(6.)))
            .child(
                self.lead("先转出原文，再整理结论、待办和章节。")
                    .pb(px(16.)),
            )
            .child(
                self.rows()
                    .child(self.field(
                        "范围",
                        format!("整段，0:00 至 {}", clock(end)),
                        String::new(),
                        None,
                    ))
                    .child(audio)
                    .when(m.open_field == Some(Field::Track), |v| {
                        v.children(self.track_options())
                    })
                    .child(self.speech_field())
                    .child(self.voices_field())
                    .child(self.summary_field(true)),
            )
            .child(
                self.fine(format!(
                    "{sent}停止后，已经发出的部分收不回来。切到别的面板会继续，关掉面板就停。"
                ))
                .pt(px(16.)),
            )
            .children(self.failure());
        self.with_buttons(form, div().flex().child(self.named("start", div(), go)))
    }
    fn failure(&self) -> Option<gpui::Div> {
        let text = self.n.message?;
        Some(
            div()
                .pt(px(8.))
                .text_size(self.t.text_sm)
                .text_color(self.t.danger)
                .child(text),
        )
    }
    fn no_service(&self) -> AnyElement {
        let retry = self
            .action("retry", "再读一次")
            .on_click(self.on(|s, id, cx| s.load_minutes(id, cx)));
        self.message(
            "读不到转写服务的设置",
            "请检查 speech-endpoints.json 的内容。",
        )
        .child(div().pt(px(8.)).flex().child(retry))
        .into_any_element()
    }
    fn transcript_only(&self) -> AnyElement {
        let go = self
            .primary("summarize", "总结")
            .on_click(self.on(|s, id, cx| s.summarize_minutes(id, cx)));
        self.form()
            .child(self.title("这份只有原文").pb(px(6.)))
            .child(
                self.lead("总结以后，这里会有概览、结论、待办和章节。")
                    .pb(px(16.)),
            )
            .child(self.rows().child(self.summary_field(false)))
            .child(self.fine("只发文字，不发声音和画面。").pt(px(16.)))
            .child(
                div()
                    .pt(px(20.))
                    .flex()
                    .child(self.named("summarize", div(), go)),
            )
            .into_any_element()
    }
    fn silent(&self, end: u64) -> AnyElement {
        let track = self.shell.playback_view().selected_track(TrackKind::Audio);
        let others = internal_tracks(self.shell).len() > 1;
        let heard = format!("0:00 至 {} 都听过了。", clock(end));
        self.form()
            .child(
                self.title(format!("音轨 {} 里没有人说话", track.map_or(1, |t| t.id)))
                    .pb(px(6.)),
            )
            .child(self.lead(if others {
                format!("{heard}这段录像还有别的音轨，可以换过去再试。")
            } else {
                heard
            }))
            .when(others, |v| {
                v.child(vstack(0.).pt(px(10.)).children(self.track_options()))
            })
            .into_any_element()
    }
    fn renewal(&self, scratch: bool) -> AnyElement {
        let t = self.t;
        let Some(service) = self.m.services.get(self.m.service).cloned() else {
            return self.no_service();
        };
        let radio = |name: &'static str, label: &'static str, note: String, value: bool| {
            let on = value == scratch;
            let dot = div()
                .size(px(16.))
                .mt(px(2.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(if on { t.accent } else { t.line_strong })
                .when(on, |d| {
                    d.child(div().size(px(8.)).rounded_full().bg(t.accent))
                });
            let text = vstack(2.)
                .flex_1()
                .min_w_0()
                .child(label)
                .child(self.fine(note));
            let button = self
                .row(name)
                .px(px(8.))
                .child(hstack(GAP).items_start().py(px(12.)).child(dot).child(text))
                .on_click(self.on(move |s, id, cx| {
                    s.update_minutes(id, cx, |m| m.renew = Some(value));
                }));
            let frame = div().mx(px(-8.)).border_b_1().border_color(t.line);
            self.named(name, frame, button)
        };
        let go = self
            .primary("renew", "开始")
            .on_click(self.on(move |s, id, cx| {
                if scratch {
                    s.transcribe_minutes(id, TranscriptionMode::Whole, &service, cx);
                } else {
                    s.summarize_minutes(id, cx);
                }
            }));
        let cancel = Button::ghost(self.key("renew-cancel"), t)
            .px(px(SPACE_SM))
            .text_size(t.text_md)
            .text_color(t.text_muted)
            .child("取消")
            .on_click(self.on(|s, id, cx| s.update_minutes(id, cx, |m| m.renew = None)));
        let form = self
            .form()
            .child(self.title("重新生成").pb(px(14.)))
            .child(
                self.rows()
                    .when(!self.n.lines.is_empty(), |v| {
                        let note = format!(
                            "用现在的原文再整理一遍，文字经{SUMMARY_PLACE}发出。改过的待办会留着，文字没变的待办保留勾选。"
                        );
                        v.child(radio("renew-summary", "只重新总结", note, false))
                    })
                    .child(radio(
                        "renew-scratch",
                        "从头转写",
                        format!(
                            "声音重新发给 {}，转完再总结。转完之前停下，现在这份还在。转完以后，改过的字不会留下，起过的人名会尽量认回来。",
                            self.place()
                        ),
                        true,
                    ))
                    .when(scratch, |v| {
                        v.child(self.speech_field()).child(self.voices_field())
                    }),
            );
        let buttons = hstack(8.)
            .child(self.named("renew", div(), go))
            .child(cancel);
        self.with_buttons(form, buttons)
    }

    // The two pages.

    fn strip(&self) -> Option<gpui::Div> {
        let (n, m, t) = (self.n, self.m, self.t);
        let (covered, end) = m.progress.unwrap_or_default();
        let resume =
            |s: &mut WindowShell, id, cx: &mut Context<WindowShell>| s.stop_note_job(id, cx);
        let mut bar = None;
        let mut options = vec![];
        let (title, note, name, button) = if let Some(job) = &n.job {
            let stop = self.action("stop", "停止").on_click(self.on(resume));
            let (title, note) = if job.work != Work::Media {
                let title = if job.work == Work::Revise {
                    "正在更新这条"
                } else if m.highlights.as_ref().is_some_and(|h| !h.only_reworded()) {
                    "正在重新总结"
                } else {
                    "原文转好了，正在总结"
                };
                (title.into(), format!("文字经{SUMMARY_PLACE}发出"))
            } else {
                bar = Some(covered as f32 / end.max(1) as f32);
                let then = if m.then_summarize {
                    "全部转完再总结"
                } else {
                    "只转写，不总结"
                };
                (format!("正在转写，到 {}", clock(covered)), then.into())
            };
            (title, note, "stop", stop)
        } else if !m.complete() {
            let service = m.services.get(m.service).cloned()?;
            let left = clock(end.saturating_sub(covered));
            let then = if m.then_summarize {
                "，转完再总结"
            } else {
                ""
            };
            let mut note = format!("接着发给 {}{then}", self.place());
            if let Some(reason) = n.message {
                let what = if m.transcript_failed {
                    ""
                } else {
                    "没有总结成，"
                };
                note = format!("{what}{reason}。{note}");
            }
            let resume = self
                .action("resume", "接着转")
                .on_click(self.on(move |s, id, cx| {
                    s.transcribe_minutes(id, TranscriptionMode::Resume, &service, cx);
                }));
            if m.services.len() > 1 {
                let change = self
                    .plain("speech")
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child("换个服务")
                    .on_click(self.on(|s, id, cx| s.open_minutes_field(id, Field::Speech, cx)));
                options.push(
                    div()
                        .flex()
                        .child(self.named("speech", div().flex_none(), change)),
                );
                options.extend(self.speech_options());
            }
            let title = format!("只转到 {}，还差 {left}", clock(covered));
            (title, note, "resume", resume)
        } else if let Some(reason) = n.message.filter(|_| m.transcript_failed) {
            let again = self
                .action("again", "重新生成")
                .on_click(self.on(|s, id, cx| {
                    if s.leave_edit(id, cx) {
                        s.update_minutes(id, cx, |m| m.renew = Some(true));
                    }
                }));
            let title = "没有重新转成，还是原来那份";
            (title.into(), reason.into(), "again", again)
        } else if let Some(reason) = n.message {
            let again = self
                .action("again", "再试")
                .on_click(self.on(|s, id, cx| s.summarize_minutes(id, cx)));
            ("没有总结成".into(), reason.into(), "again", again)
        } else if m.highlights.as_ref().is_some_and(Highlights::only_reworded) {
            let go = self
                .action("again", "总结")
                .on_click(self.on(|s, id, cx| s.summarize_minutes(id, cx)));
            (
                "只有改过的待办".into(),
                "还没有总结整段。".into(),
                "again",
                go,
            )
        } else if m.fresh {
            let look = self
                .action("look", "去看")
                .on_click(self.on(|s, id, cx| s.open_minutes_page(id, Page::Summary, cx)));
            ("纪要好了".into(), String::new(), "look", look)
        } else {
            return None;
        };
        Some(
            vstack(10.)
                .flex_none()
                .px(px(16.))
                .py(px(12.))
                .bg(t.window_bg)
                .border_b_1()
                .border_color(t.line)
                .child(
                    hstack(GAP)
                        .child(vstack(2.).flex_1().min_w_0().child(title).when(
                            !note.is_empty(),
                            |v| {
                                v.child(
                                    div()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_dim)
                                        .child(note),
                                )
                            },
                        ))
                        .child(self.named(name, div().flex_none(), button)),
                )
                .when(!options.is_empty(), |v| {
                    v.child(vstack(4.).mt(px(-6.)).children(options))
                })
                .when_some(bar, |v, done| {
                    v.child(
                        div().w_full().h(px(3.)).bg(t.line_strong).child(
                            div()
                                .h_full()
                                .w(gpui::relative(done.clamp(0., 1.)))
                                .bg(t.text_muted),
                        ),
                    )
                }),
        )
    }
    fn quotes(&self, pick: Pick) -> gpui::Div {
        let t = self.t;
        let sources = self.n.sources(pick);
        let anchor = self.n.anchor(pick);
        let block = vstack(6.)
            .mt(px(6.))
            .mb(px(4.))
            .py(px(10.))
            .px(px(GAP))
            .bg(t.window_bg)
            .children(sources.iter().map(|&line| {
                hstack(8.)
                    .items_start()
                    .child(
                        self.jump(
                            &format!("quote-{line}"),
                            line,
                            self.clock(self.n.lines[line].ms, self.m.line == Some(line))
                                .text_left(),
                        ),
                    )
                    .child(
                        self.body(&self.n.said(&self.n.lines[line]))
                            .text_size(t.text_md)
                            .text_color(t.text_muted),
                    )
            }));
        let open = Button::ghost(self.key("in-transcript"), t)
            .h(t.control_h_sm)
            .px(px(SPACE_SM))
            .ml(px(-SPACE_SM))
            .text_size(t.text_sm)
            .text_color(t.text)
            .child("在原文里看")
            .on_click(self.on(move |s, id, cx| {
                if !s.leave_edit(id, cx) {
                    return;
                }
                s.update_minutes(id, cx, |m| {
                    m.page = Page::Transcript;
                    m.pick = Some(Pick::Line(anchor));
                    m.follow.set(false);
                    m.reveal(anchor);
                });
            }));
        block.child(
            div()
                .flex()
                .child(self.named("in-transcript", div().flex_none(), open)),
        )
    }
    /// The line under a claim whose evidence was corrected after it was written.
    fn doubt(&self, claim: Claim) -> gpui::Div {
        let note = div()
            .text_size(self.t.text_sm)
            .text_color(self.t.accent)
            .child("原文改过，待复核");
        let row = hstack(8.).flex_wrap().mt(px(4.)).mb(px(2.)).child(note);
        if self.n.job.is_some() {
            return row;
        }
        let (kind, i) = match claim {
            Claim::Decision(i) => ("decision", i),
            Claim::Action(i) => ("action", i),
        };
        let (renew_name, keep_name) = (format!("renew-{kind}-{i}"), format!("keep-{kind}-{i}"));
        let renew = self
            .action(&renew_name, "更新这条")
            .on_click(self.on(move |s, id, cx| s.ask_summary(id, Some(claim), cx)));
        let keep = self
            .action(&keep_name, "没问题")
            .on_click(self.on(move |s, id, cx| s.confirm_claim(id, claim, cx)));
        row.child(self.named(&renew_name, div().flex_none(), renew))
            .child(self.named(&keep_name, div().flex_none(), keep))
    }
    /// The text of a conclusion or an action. A click unfolds what was said.
    fn claim(&self, pick: Pick, name: &str, text: gpui::Div, stale: bool) -> gpui::Div {
        let open = self.m.pick == Some(pick);
        let button = self
            .plain(name)
            .w_full()
            .child(text)
            .on_click(self.on(move |s, id, cx| {
                if !s.leave_edit(id, cx) {
                    return;
                }
                s.update_minutes(id, cx, |m| m.pick = (m.pick != Some(pick)).then_some(pick));
            }));
        vstack(0.)
            .flex_1()
            .min_w_0()
            .child(self.named(name, div().w_full(), button))
            .when_some(pick.claim().filter(|_| stale), |v, claim| {
                v.child(self.doubt(claim))
            })
            .when(open, |v| v.child(self.quotes(pick)))
    }
    fn is_current(&self, sources: &[usize]) -> bool {
        self.m.line.is_some_and(|line| sources.contains(&line))
    }
    fn summary(&self, h: &Highlights, w: &Window, cx: &App) -> AnyElement {
        let (m, t) = (self.m, self.t);
        let section = |title: SharedString| vstack(6.).flex_none().child(self.heading(title));
        let indent = self.time_width() + px(GAP);
        let current = h
            .chapters
            .iter()
            .rposition(|c| m.line.is_some_and(|line| c.sources[0] <= line));
        let frozen = self.n.job.is_some();
        vstack(20.)
            .id(self.key("summary"))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pl(px(16.))
            .pr(px(20.))
            .py(px(16.))
            .when(!h.overview.is_empty(), |v| {
                v.child(
                    section(overview_title(m).into()).children(
                        h.overview
                            .iter()
                            .map(|item| div().flex().pl(indent).child(self.body(&item.text))),
                    ),
                )
            })
            .when(!h.decisions.is_empty(), |v| {
                v.child(section(decisions_title(h).into()).children(
                    h.decisions.iter().enumerate().map(|(i, item)| {
                        let current = self.is_current(&item.sources);
                        hstack(GAP)
                            .items_start()
                            .child(self.jump(
                                &format!("decision-time-{i}"),
                                item.agreed,
                                self.clock(self.n.lines[item.agreed].ms, current),
                            ))
                            .child(self.claim(
                                Pick::Decision(i),
                                &format!("decision-{i}"),
                                self.body(&item.text),
                                item.stale,
                            ))
                    }),
                ))
            })
            .when(!h.actions.is_empty(), |v| {
                v.child(
                    section("待办".into()).children(h.actions.iter().enumerate().map(
                        |(i, item)| {
                            let done = m.done.contains(&i);
                            let current = self.is_current(&item.sources);
                            let listener = self.on(move |s, id, cx| s.tick_action(id, i, cx));
                            let tick = checkbox_row(
                                div()
                                    .id(self.key(&format!("tick-{i}")))
                                    .h(self.line_height())
                                    .flex()
                                    .items_center()
                                    .when(frozen, |d| d.opacity(0.45)),
                                done,
                                t,
                                move |_, w, cx| listener(&gpui::ClickEvent::default(), w, cx),
                            );
                            let text = vstack(0.)
                                .child(
                                    self.body(&item.text)
                                        .flex_none()
                                        .when(done, |d| d.line_through().text_color(t.text_dim)),
                                )
                                .child(
                                    div()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_dim)
                                        .child(owner(item)),
                                );
                            hstack(GAP)
                                .items_start()
                                .child(self.jump(
                                    &format!("action-time-{i}"),
                                    item.sources[0],
                                    self.clock(self.n.lines[item.sources[0]].ms, current),
                                ))
                                .child(
                                    hstack(8.)
                                        .flex_1()
                                        .min_w_0()
                                        .items_start()
                                        .child(self.named(
                                            &format!("tick-{i}"),
                                            div().flex_none(),
                                            tick,
                                        ))
                                        .child(if m.edit == Some(Pick::Action(i)) {
                                            self.editor(Pick::Action(i), w, cx)
                                                .child(self.quotes(Pick::Action(i)).mt_0())
                                        } else {
                                            let name = format!("action-{i}");
                                            self.claim(Pick::Action(i), &name, text, item.stale)
                                        }),
                                )
                        },
                    )),
                )
            })
            .when(!h.chapters.is_empty(), |v| {
                v.child(section("章节".into()).gap(px(2.)).children(
                    h.chapters.iter().enumerate().map(|(i, item)| {
                        let line = item.sources[0];
                        let name = format!("chapter-{i}");
                        let row = self
                            .row(&name)
                            .child(
                                hstack(GAP)
                                    .items_start()
                                    .child(self.clock(self.n.lines[line].ms, current == Some(i)))
                                    .child(self.body(&item.text)),
                            )
                            .on_click(self.on(move |s, id, cx| s.play_line(id, line, cx)));
                        self.named(&name, div().w_full(), row)
                    }),
                ))
            })
            .into_any_element()
    }
    fn line(&self, i: usize, w: &Window, cx: &App) -> AnyElement {
        let t = self.t;
        let Some(line) = self.n.lines.get(i) else {
            return div().into_any_element();
        };
        let (current, picked) = (self.m.line == Some(i), self.m.pick == Some(Pick::Line(i)));
        let name = format!("line-{i}");
        let open = (self.m.edit == Some(Pick::Line(i))).then(|| {
            hstack(GAP)
                .items_start()
                .w_full()
                .pl(px(16.))
                .pr(px(20.))
                .py(px(6.))
                .bg(t.hover)
                .child(self.jump(&name, i, self.clock(line.ms, current)))
                .child(self.editor(Pick::Line(i), w, cx))
        });
        let row = self
            .row(&name)
            .selected(picked)
            .child(
                hstack(GAP)
                    .items_start()
                    .pl(px(16.))
                    .pr(px(20.))
                    .py(px(6.))
                    .child(self.clock(line.ms, current))
                    .child(self.body(&line.text).text_color(if current || picked {
                        t.text
                    } else {
                        t.text_muted
                    })),
            )
            .on_click(self.on(move |s, id, cx| {
                if !s.leave_edit(id, cx) {
                    return;
                }
                let mut picked = false;
                s.update_minutes(id, cx, |m| {
                    picked = m.pick != Some(Pick::Line(i));
                    m.pick = picked.then_some(Pick::Line(i));
                });
                if picked {
                    s.play_line(id, i, cx);
                }
            }));
        vstack(0.)
            .w_full()
            .when(i == 0, |v| v.pt(px(10.)))
            .when(i + 1 == self.n.lines.len(), |v| v.pb(px(10.)))
            .when_some(self.n.chapter(i), |v, title| {
                v.child(
                    div()
                        .pt(px(if i == 0 { 4. } else { 16. }))
                        .pb(px(4.))
                        .pl(px(16. + GAP) + self.time_width())
                        .pr(px(20.))
                        .text_size(t.text_sm)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title.to_owned()),
                )
            })
            .children(self.speaker(i, w, cx))
            .child(open.unwrap_or_else(|| self.named(&name, div().w_full(), row)))
            .into_any_element()
    }
    fn transcript(&self) -> AnyElement {
        // The footer is built before the list knows where its lines are. Draw once more when
        // the arrow turns out wrong, since nothing else repaints a paused player.
        let (model, id, drawn) = (self.model.clone(), self.id, self.m.away());
        let check = gpui::canvas(
            move |_, window, cx| {
                let docs = &model.read(cx).panels.docs;
                if docs
                    .get(&id)
                    .is_some_and(|d| d.notebook.minutes.away() != drawn)
                {
                    window.on_next_frame(move |_, cx| {
                        model.update(cx, |shell, cx| shell.notify_ui(cx));
                    });
                }
            },
            |_, _, _, _| {},
        );
        let (model, id) = (self.model.clone(), self.id);
        let rows = list(self.m.list.clone(), move |i, w, cx| {
            let shell = model.read(cx);
            shell.panels.docs.get(&id).map_or_else(
                || div().into_any_element(),
                |d| View::new(&model, d, cx).line(i, w, cx),
            )
        });
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(rows.size_full())
            .child(check.absolute().size_0())
            .into_any_element()
    }
    fn footer(&self) -> gpui::Div {
        let (m, t) = (self.m, self.t);
        let away = (m.page == Page::Transcript).then(|| m.away()).flatten();
        // The arrow sits in the padding, so the row does not move when it appears.
        let time = hstack(0.)
            .relative()
            .w(self.time_width())
            .flex_none()
            .justify_end()
            .font_family(self.mono.clone())
            .text_size(t.text_xs)
            .text_color(t.accent)
            .children(away.map(|glyph| {
                let arrow = div().absolute().left(px(-13.)).top_0().h_full();
                arrow
                    .flex()
                    .items_center()
                    .child(icon_px(glyph, px(12.), t.accent))
            }))
            .child(clock(m.second * 1000));
        let time = match m.line.filter(|_| away.is_some()) {
            Some(line) => self
                .plain("back")
                .child(time)
                .tooltip(tip("回到正在播放的那句", None))
                .on_click(self.on(move |s, id, cx| {
                    s.update_minutes(id, cx, |m| {
                        m.follow.set(true);
                        m.reveal(line);
                    });
                })),
            None => time.into_any_element(),
        };
        let (name, label) = match (m.pick, m.page) {
            (Some(Pick::Line(i) | Pick::Speaker(i)), _) => (format!("copy-line-{i}"), "复制"),
            (Some(Pick::Decision(i)), _) => (format!("copy-decision-{i}"), "复制"),
            (Some(Pick::Action(i)), _) => (format!("copy-action-{i}"), "复制"),
            (None, Page::Summary) => ("copy-summary".into(), "复制全部"),
            (None, Page::Transcript) => ("copy-transcript".into(), "复制全文"),
        };
        let id = self.id;
        let copy = CopyButton::new(
            self.key(&name),
            label,
            self.shell.ui_locale(),
            t,
            self.model,
            move |s: &mut WindowShell, cx| {
                let Some(n) = s.minutes_mut(id) else {
                    return false;
                };
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(n.copied_text()));
                true
            },
        )
        .toolbar();
        // The narrowest panel takes a second row instead of cutting a button off.
        let tools = hstack(4.).flex_1().min_w_0().flex_wrap();
        hstack(GAP - SPACE_SM)
            .flex_none()
            .min_h(px(44.))
            .py(px(4.))
            .px(px(16.))
            .border_t_1()
            .border_color(t.line)
            .when(m.pick.is_some(), |d| d.bg(t.hover))
            .child(self.named("back", div().flex_none(), time))
            .child(if m.edit.is_some() {
                tools.children(self.edit_buttons())
            } else {
                tools
                    .children(self.excerpt_button())
                    .child(self.named("copy", div().flex_none(), copy))
                    .children(self.edit_button())
            })
    }
    fn unavailable(&self) -> AnyElement {
        let view = self.shell.playback_view();
        let (title, text) = if self.shell.settings().privacy_mode {
            (
                "隐私模式开着",
                "影音纪要先停用。关掉隐私模式，存过的内容会回来。",
            )
        } else if self.shell.media_load_pending() {
            ("正在打开…", "")
        } else if !matches!(view.current_media_uri(), Some(MediaUri::Local(_))) {
            ("先打开一段录像或录音", "本地文件才能转成纪要。")
        } else if view
            .selected_track(TrackKind::Audio)
            .is_none_or(|track| track.external)
        {
            (
                "没有选中自带的音轨",
                "在播放器里选一条文件自带的音轨，再回到这里。",
            )
        } else {
            (
                "这个插件没有转写授权",
                "在插件设置里允许转写音频，再回到这里。",
            )
        };
        self.message(title, text).into_any_element()
    }
    /// Whether there are two pages to switch between.
    fn has_pages(&self) -> bool {
        self.m.archive().is_some() && (!self.n.lines.is_empty() || self.n.job.is_some())
            || (matches!(self.m.store, Store::Reading) && !self.n.lines.is_empty())
    }
    fn render(&self, w: &Window, cx: &App) -> AnyElement {
        let (n, m, t) = (self.n, self.m, self.t);
        let page = vstack(0.)
            .flex_1()
            .min_h_0()
            .w_full()
            .text_size(t.text_md)
            .text_color(t.text);
        let (_, end) = m.progress.unwrap_or_default();
        let content = match &m.store {
            Store::Closed => self.unavailable(),
            Store::Failed => self
                .message("读不出这份记录", "磁盘上的原件没有动。")
                .into_any_element(),
            Store::Reading if n.lines.is_empty() => {
                self.message("正在读取…", "").into_any_element()
            }
            _ if m.renew.is_some() => self.renewal(m.renew == Some(true) || n.lines.is_empty()),
            _ if !self.has_pages() && m.complete() => self.silent(end),
            _ if !self.has_pages() && m.saved_ms == 0 => self.start(),
            _ => {
                let content = match (&m.highlights, m.page) {
                    (_, Page::Transcript) => self.transcript(),
                    (Some(h), _) => self.summary(h, w, cx),
                    (None, _) if n.job.is_some() => self
                        .message(
                            "还没有纪要",
                            "原文转完再总结，概览、结论、待办和章节会出现在这里。",
                        )
                        .into_any_element(),
                    (None, _) => self.transcript_only(),
                };
                let bare = m.page == Page::Summary && m.highlights.is_none();
                return page
                    .children(self.strip())
                    .child(content)
                    .when(!bare && !n.lines.is_empty(), |v| v.child(self.footer()))
                    .into_any_element();
            }
        };
        page.child(content).into_any_element()
    }
}

pub(in crate::ui::plugin_ui) fn view(
    model: &Entity<WindowShell>,
    d: &Document,
    w: &Window,
    cx: &App,
) -> AnyElement {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    // The header is drawn first and has recorded its own controls by now.
    d.notebook
        .minutes
        .probes
        .borrow_mut()
        .retain(|name, _| name.starts_with("page-") || name == "renew-open");
    View::new(model, d, cx).render(w, cx)
}

/// The two page names. They take the place of the panel's title.
pub(in crate::ui::plugin_ui) fn pages(
    model: &Entity<WindowShell>,
    d: &Document,
    cx: &App,
) -> Option<gpui::Div> {
    let v = View::new(model, d, cx);
    let t = v.t;
    v.has_pages().then(|| {
        hstack(20.).h_full().children(
            [
                ("page-summary", "纪要", Page::Summary),
                ("page-transcript", "原文", Page::Transcript),
            ]
            .map(|(name, label, page)| {
                let on = v.m.page == page;
                let tab = v
                    .plain(name)
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .border_b_2()
                    .border_color(if on { t.text } else { gpui::rgba(0) })
                    .text_size(t.text_md)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if on { t.text } else { t.text_dim })
                    .child(label)
                    // The title area around the names starts a panel drag.
                    .stop_mouse_down(gpui::MouseButton::Left)
                    .on_click(v.on(move |s, id, cx| s.open_minutes_page(id, page, cx)));
                v.named(name, div().flex_none(), tab)
            }),
        )
    })
}

pub(in crate::ui::plugin_ui) fn renew_button(
    model: &Entity<WindowShell>,
    d: &Document,
    cx: &App,
) -> Option<gpui::Div> {
    let v = View::new(model, d, cx);
    (v.n.job.is_none() && v.m.archive().is_some() && v.m.saved_ms > 0).then(|| {
        let button = Button::compact_icon(v.key("renew-open"), Icon::Refresh, v.t)
            .selected(v.m.renew.is_some())
            .tooltip(tip("重新生成", None))
            .on_click(v.on(|s, id, cx| {
                if !s.leave_edit(id, cx) {
                    return;
                }
                s.update_minutes(id, cx, |m| m.renew = m.renew.is_none().then_some(false));
            }));
        v.named("renew-open", div().flex_none(), button)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_host::speech::minutes::{Decision, Highlight};

    #[test]
    fn times_grow_an_hour_only_when_needed() {
        assert_eq!(clock(59_999), "0:59");
        assert_eq!(clock(400_000), "6:40");
        assert_eq!(clock(3_898_000), "1:04:58");
    }

    #[test]
    fn copying_takes_the_picked_item_or_the_whole_page() {
        let line = |ms, text: &str| Line {
            ms,
            end_ms: ms + 1000,
            text: text.into(),
            summary: None,
            speaker: None,
        };
        let item = |text: &str| Highlight {
            text: text.into(),
            sources: vec![0],
        };
        let mut n = Notebook {
            lines: vec![line(0, "周四发布。"), line(8000, "小林整理。")],
            ..Default::default()
        };
        n.minutes.progress = Some((8000, 16_000));
        n.minutes.done = vec![0];
        n.minutes.highlights = Some(Highlights {
            overview: vec![item("发版安排。")],
            decisions: vec![Decision {
                text: "周四发布。".into(),
                agreed: 1,
                stale: false,
                sources: vec![0, 1],
            }],
            actions: vec![Action {
                text: "整理反馈。".into(),
                owner: String::new(),
                due: "会后".into(),
                edited: false,
                stale: false,
                sources: vec![1],
            }],
            chapters: vec![item("发版")],
        });
        let summary = "概览，只到 0:08\n发版安排。\n\n结论\n0:08  周四发布。\n\n\
                       待办\n[x] 0:08  整理反馈。（负责人未指定 · 会后）\n\n章节\n0:00  发版";
        assert_eq!(n.copied_text(), summary);
        n.minutes.pick = Some(Pick::Action(0));
        assert_eq!(n.copied_text(), "整理反馈。（负责人未指定 · 会后）");
        n.minutes.page = Page::Transcript;
        n.minutes.pick = Some(Pick::Line(1));
        assert_eq!(n.copied_text(), "小林整理。");
        n.minutes.pick = None;
        assert_eq!(n.copied_text(), "0:00  周四发布。\n0:08  小林整理。");
        // Names only show once there are two people.
        n.people = vec!["人物 1".into(), "小林".into()];
        (n.lines[0].speaker, n.lines[1].speaker) = (Some(1), Some(1));
        assert_eq!(n.copied_text(), "0:00  周四发布。\n0:08  小林整理。");
        n.lines[0].speaker = Some(0);
        assert_eq!(
            n.copied_text(),
            "0:00  人物 1：周四发布。\n0:08  小林：小林整理。"
        );
    }

    #[test]
    fn starting_over_only_looks_for_people_with_a_name() {
        let line = |ms, speaker| Line {
            ms,
            end_ms: ms + 6000,
            text: "好。".into(),
            summary: None,
            speaker,
        };
        let mut n = Notebook {
            lines: vec![
                line(0, Some(0)),
                line(6000, Some(1)),
                line(12_000, None),
                line(18_000, Some(1)),
            ],
            people: vec!["人物 1".into(), "小林".into()],
            ..Default::default()
        };
        assert!(n.known_voices().is_none(), "no model yet");
        n.minutes.voice_model = VoiceModel::Ready;
        assert_eq!(n.known_voices().unwrap().people, 2);
        let known = n.start_over(30_000).unwrap();
        assert_eq!(known.people, 1);
        assert_eq!(known.samples, [(0, 18., 6.), (0, 6., 6.)]);
        assert!(n.lines.is_empty() && n.people == ["小林"]);
        assert_eq!(n.people_with(Some(&line(0, Some(1)))), ["小林", "人物 1"]);
        assert_eq!(n.people_with(Some(&line(0, None))), ["小林"]);
        n.people.clear();
        n.lines = vec![line(0, None)];
        assert!(
            n.known_voices().is_none(),
            "begun without telling voices apart"
        );
    }
}
