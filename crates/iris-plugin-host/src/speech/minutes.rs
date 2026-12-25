//! Local transcript records and source-linked AI meeting notes.
mod codex;
use anyhow::{Context, Result, ensure};
pub use codex::{revise, summarize};
use iris_base::{fs_util, rt::CancelToken};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(2);
const MAX_DURATION_MS: u64 = 8 * 60 * 60 * 1000;
/// Segments are at least five seconds long.
const MAX_LINES: usize = 8 * 60 * 60 / 5;
const MAX_ACTIONS: usize = 8;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub summary: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub duration_ms: u64,
    /// Processed from the start of the media. Below `duration_ms` the transcript is partial.
    pub covered_ms: u64,
    pub lines: Vec<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights: Option<Highlights>,
    /// Indexes of the finished actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub done: Vec<usize>,
}

impl Record {
    pub fn complete(&self) -> bool {
        self.covered_ms == self.duration_ms
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_DURATION_MS).contains(&self.duration_ms)
                && self.covered_ms <= self.duration_ms
                && self.lines.len() <= MAX_LINES
                && self.lines.iter().all(|line| {
                    line.ms <= line.end_ms
                        && line.end_ms <= self.covered_ms
                        && !line.text.trim().is_empty()
                        && line.text.len() <= 8192
                        && line.summary.as_ref().is_none_or(|text| text.len() <= 8192)
                })
                && self
                    .lines
                    .windows(2)
                    .all(|w| w[0].ms < w[1].ms && w[0].end_ms <= w[1].ms),
            "invalid minutes record"
        );
        if let Some(highlights) = &self.highlights {
            highlights.validate(|source| source < self.lines.len())?;
        }
        let actions = self.highlights.as_ref().map_or(0, |h| h.actions.len());
        ensure!(
            self.done.iter().all(|&i| i < actions) && self.done.windows(2).all(|w| w[0] < w[1]),
            "invalid finished actions"
        );
        Ok(())
    }
}

#[derive(Clone)]
pub struct Archive {
    path: PathBuf,
    media: PathBuf,
    track: i64,
    prior: Option<blake3::Hash>,
}

fn key(media: &Path, track: i64) -> Result<String> {
    ensure!(track > 0, "invalid audio track");
    let metadata = media.metadata()?;
    ensure!(metadata.is_file(), "media is not a file");
    let modified = metadata.modified()?.duration_since(std::time::UNIX_EPOCH)?;
    let mut key = blake3::Hasher::new();
    key.update(&track.to_le_bytes());
    key.update(&metadata.len().to_le_bytes());
    key.update(&modified.as_nanos().to_le_bytes());
    key.update(media.as_os_str().as_encoded_bytes());
    Ok(key.finalize().to_hex().to_string())
}

impl Archive {
    pub fn open(directory: &Path, media: &Path, track: i64) -> Result<(Self, Option<Record>)> {
        let media = media.canonicalize()?;
        let path = directory.join(format!("{}.json", key(&media, track)?));
        // A task stopped a moment ago may still be writing. Wait for it, so the record
        // read here is the one the next save has to match.
        let _lock = directory
            .is_dir()
            .then(|| fs_util::lock_file_with_timeout(&path.with_extension("lock"), LOCK_WAIT))
            .transpose()?;
        let data = fs_util::read_regular_file_bounded(&path, MAX_RECORD_BYTES)?;
        let record = data
            .as_deref()
            .map(serde_json::from_slice::<Record>)
            .transpose()?;
        if let Some(record) = &record {
            record.validate()?;
        }
        Ok((
            Self {
                path,
                media,
                track,
                prior: data.as_deref().map(blake3::hash),
            },
            record,
        ))
    }

    pub fn save(mut self, record: &Record, cancel: &CancelToken) -> Result<Self> {
        record.validate()?;
        let data = serde_json::to_vec(record)?;
        ensure!(data.len() <= MAX_RECORD_BYTES, "minutes record too large");
        ensure!(!cancel.is_cancelled(), "minutes write cancelled");
        fs_util::create_parent(&self.path)?;
        let _lock = fs_util::lock_file_with_timeout(&self.path.with_extension("lock"), LOCK_WAIT)?;
        let current = fs_util::read_regular_file_bounded(&self.path, MAX_RECORD_BYTES)?;
        ensure!(
            self.prior == current.as_deref().map(blake3::hash),
            "minutes record changed"
        );
        let expected = self
            .path
            .file_stem()
            .and_then(|name| name.to_str())
            .context("invalid record path")?;
        fs_util::atomic_write_private_checked(&self.path, &data, || {
            if cancel.is_cancelled() {
                return Err(std::io::Error::other("minutes write cancelled"));
            }
            if key(&self.media, self.track).ok().as_deref() != Some(expected) {
                return Err(std::io::Error::other("source media changed"));
            }
            Ok(())
        })?;
        self.prior = Some(blake3::hash(&data));
        Ok(self)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Highlight {
    pub text: String,
    pub sources: Vec<usize>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub text: String,
    /// Who takes it, empty when the transcript does not name them.
    pub owner: String,
    /// When it is due as the transcript states it, empty when it does not.
    pub due: String,
    /// The user reworded it, so a later summary must not replace it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// A line it cites was corrected afterwards and nobody has looked at it since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    pub sources: Vec<usize>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub text: String,
    /// The source where it was settled. Earlier ones lead up to it.
    pub agreed: usize,
    /// As in [`Action`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    pub sources: Vec<usize>,
}

/// One conclusion or action by its index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    Decision(usize),
    Action(usize),
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Highlights {
    pub overview: Vec<Highlight>,
    pub decisions: Vec<Decision>,
    pub actions: Vec<Action>,
    /// In playback order. Each starts at its first source.
    pub chapters: Vec<Highlight>,
}

impl Highlights {
    /// Nothing is left of the summary but actions the user reworded.
    pub fn only_reworded(&self) -> bool {
        self.overview.is_empty()
            && self.decisions.is_empty()
            && self.chapters.is_empty()
            && !self.actions.is_empty()
            && self.actions.iter().all(|item| item.edited)
    }
    /// Take over what the user did to `old`: reworded actions stand in for the ones drawn
    /// from the same segments, and unchanged ones keep their tick. Returns the finished ones.
    pub fn carry(&mut self, old: &Highlights, done: &[usize]) -> Vec<usize> {
        let mut ticked = vec![];
        for (i, item) in old.actions.iter().enumerate() {
            let finished = done.contains(&i);
            if item.edited {
                let twin = self.actions.iter().position(|new| {
                    !new.edited && new.sources.iter().any(|s| item.sources.contains(s))
                });
                match twin {
                    Some(at) => self.actions[at] = item.clone(),
                    None => self.actions.push(item.clone()),
                }
            }
            if finished {
                ticked.push(&item.text);
            }
        }
        while self.actions.len() > MAX_ACTIONS {
            let Some(at) = self.actions.iter().rposition(|item| !item.edited) else {
                break;
            };
            self.actions.remove(at);
        }
        (0..self.actions.len())
            .filter(|&i| ticked.contains(&&self.actions[i].text))
            .collect()
    }
    /// Whether a claim still waits for a look after its evidence was corrected.
    pub fn stale(&mut self, claim: Claim) -> Option<&mut bool> {
        match claim {
            Claim::Decision(i) => self.decisions.get_mut(i).map(|item| &mut item.stale),
            Claim::Action(i) => self.actions.get_mut(i).map(|item| &mut item.stale),
        }
    }
    /// The text of `line` was corrected.
    pub fn doubt(&mut self, line: usize) {
        for item in &mut self.decisions {
            item.stale |= item.sources.contains(&line);
        }
        for item in &mut self.actions {
            item.stale |= item.sources.contains(&line);
        }
    }
    fn items(&self) -> impl Iterator<Item = (&str, &[usize])> {
        self.overview
            .iter()
            .chain(&self.chapters)
            .map(|item| (item.text.as_str(), item.sources.as_slice()))
            .chain(
                self.decisions
                    .iter()
                    .map(|item| (item.text.as_str(), item.sources.as_slice())),
            )
            .chain(
                self.actions
                    .iter()
                    .map(|item| (item.text.as_str(), item.sources.as_slice())),
            )
    }

    /// Model output may cite in any order and open two chapters on one segment.
    fn normalize(&mut self) {
        for item in &mut self.decisions {
            item.sources.push(item.agreed);
        }
        for sources in self
            .overview
            .iter_mut()
            .chain(&mut self.chapters)
            .map(|item| &mut item.sources)
            .chain(self.decisions.iter_mut().map(|item| &mut item.sources))
            .chain(self.actions.iter_mut().map(|item| &mut item.sources))
        {
            sources.sort_unstable();
            sources.dedup();
        }
        self.chapters
            .sort_by_key(|item| item.sources.first().copied());
        self.chapters
            .dedup_by_key(|item| item.sources.first().copied());
    }

    fn validate(&self, allowed: impl Fn(usize) -> bool) -> Result<()> {
        ensure!(
            self.overview.len() <= 4
                && self.decisions.len() <= 6
                && self.actions.len() <= MAX_ACTIONS
                && self.chapters.len() <= 12,
            "too many minutes items"
        );
        for (text, sources) in self.items() {
            ensure!(
                !text.trim().is_empty()
                    && text.len() <= 600
                    && !text.chars().any(char::is_control)
                    && (1..=8).contains(&sources.len())
                    && sources.iter().copied().all(&allowed)
                    && sources.windows(2).all(|pair| pair[0] < pair[1]),
                "invalid minutes item or evidence"
            );
        }
        ensure!(
            self.actions
                .iter()
                .flat_map(|item| [&item.owner, &item.due])
                .all(|text| text.len() <= 200 && !text.chars().any(char::is_control))
                && self
                    .decisions
                    .iter()
                    .all(|item| item.sources.contains(&item.agreed))
                && self
                    .chapters
                    .windows(2)
                    .all(|pair| pair[0].sources[0] < pair[1].sources[0]),
            "invalid minutes owner, decision or chapter order"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            duration_ms: 16_000,
            covered_ms: 16_000,
            highlights: None,
            done: vec![],
            lines: vec![
                Line {
                    ms: 0,
                    end_ms: 8000,
                    text: "我们决定周四发布测试版本。公开日期建议待定。".into(),
                    summary: None,
                },
                Line {
                    ms: 8000,
                    end_ms: 16000,
                    text: "由小林整理反馈。由于天气原因，现场不便。是否周五提交？".into(),
                    summary: None,
                },
            ],
        }
    }

    #[test]
    fn saved_minutes_require_valid_citations() -> Result<()> {
        let mut record = record();
        record.highlights = Some(serde_json::from_str(
            r#"{"overview":[{"text":"周四发布测试版","sources":[0]}],"decisions":[{"text":"周四发布","agreed":0,"sources":[0]}],"actions":[{"text":"整理反馈","owner":"小林","due":"","sources":[1]}],"chapters":[{"text":"发版","sources":[0]}]}"#,
        )?);
        record.done = vec![0];
        record.validate()?;
        record.done = vec![1];
        assert!(
            record.validate().is_err(),
            "ticked an action that is not there"
        );
        record.done.clear();
        record.highlights.as_mut().unwrap().decisions[0].agreed = 1;
        assert!(record.validate().is_err(), "settled outside its evidence");
        record.highlights.as_mut().unwrap().decisions[0].agreed = 0;
        record.highlights.as_mut().unwrap().overview[0].sources = vec![0, 2];
        assert!(record.validate().is_err());
        Ok(())
    }

    #[test]
    fn a_new_summary_keeps_reworded_actions_and_ticks() {
        let action = |text: &str, edited, sources: &[usize]| Action {
            text: text.into(),
            owner: String::new(),
            due: String::new(),
            edited,
            stale: false,
            sources: sources.into(),
        };
        let with = |actions| Highlights {
            actions,
            ..Default::default()
        };
        let old = with(vec![
            action("发布", false, &[0]),
            action("小林整理反馈", true, &[1]),
            action("写公告", true, &[5]),
        ]);
        let mut new = with(vec![
            action("整理反馈", false, &[1, 2]),
            action("回复用户", false, &[1]),
            action("发布", false, &[0]),
        ]);
        let done = new.carry(&old, &[0, 1]);
        let texts = |h: &Highlights| h.actions.iter().map(|a| a.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&new), ["小林整理反馈", "回复用户", "发布", "写公告"]);
        assert_eq!(done, [0, 2]);

        let mut full = with((10..18).map(|i| action("别的", false, &[i])).collect());
        full.carry(&old, &[]);
        assert_eq!(full.actions.len(), MAX_ACTIONS);
        assert_eq!(texts(&full)[6..], ["小林整理反馈", "写公告"]);

        let mut rest = Highlights::default();
        assert_eq!(rest.carry(&old, &[0, 1]), [0]);
        assert_eq!(texts(&rest), ["小林整理反馈", "写公告"]);
    }

    #[test]
    fn partial_records_grow_and_may_carry_a_summary_of_what_they_cover() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let media = tmp.path().join("demo.mp4");
        std::fs::write(&media, b"clip")?;
        let dir = tmp.path().join("minutes");
        let token = CancelToken::default();
        let mut part = record();
        let rest = part.lines.pop().unwrap();
        assert!(part.validate().is_ok());
        part.covered_ms = 8000;
        let archive = Archive::open(&dir, &media, 1)?.0.save(&part, &token)?;
        let (_, restored) = Archive::open(&dir, &media, 1)?;
        let mut restored = restored.unwrap();
        assert!(!restored.complete() && restored.covered_ms == 8000);

        restored.highlights = Some(Highlights {
            overview: vec![Highlight {
                text: "周四发布测试版".into(),
                sources: vec![0],
            }],
            decisions: vec![],
            actions: vec![],
            chapters: vec![],
        });
        assert!(restored.validate().is_ok());
        restored.highlights = None;
        restored.lines.push(rest);
        assert!(
            restored.validate().is_err(),
            "text beyond the covered range"
        );
        restored.covered_ms = 16_000;
        archive.save(&restored, &token)?;
        assert!(Archive::open(&dir, &media, 1)?.1.unwrap().complete());

        let (archive, _) = Archive::open(&dir, &media, 1)?;
        token.cancel();
        assert!(archive.save(&part, &token).is_err());
        assert!(Archive::open(&dir, &media, 1)?.1.unwrap().complete());
        Ok(())
    }

    #[test]
    fn records_restore_per_track_and_reject_overwrites() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let media = tmp.path().join("demo.mp4");
        std::fs::write(&media, b"clip")?;
        let dir = tmp.path().join("minutes");
        let (archive, absent) = Archive::open(&dir, &media, 1)?;
        assert!(absent.is_none());
        let other_writer = archive.clone();
        let token = CancelToken::default();
        let archive = archive.save(&record(), &token)?;
        let (_, restored) = Archive::open(&dir, &media, 1)?;
        assert_eq!(restored.unwrap().lines[1].ms, 8000);
        assert!(Archive::open(&dir, &media, 2)?.1.is_none());
        assert!(other_writer.save(&record(), &token).is_err());
        std::fs::write(&archive.path, b"corrupt")?;
        assert!(Archive::open(&dir, &media, 1).is_err());
        assert!(archive.clone().save(&record(), &token).is_err());
        assert_eq!(std::fs::read(&archive.path)?, b"corrupt");
        std::fs::write(&media, b"replacement")?;
        assert!(Archive::open(&dir, &media, 1)?.1.is_none());
        Ok(())
    }
}
