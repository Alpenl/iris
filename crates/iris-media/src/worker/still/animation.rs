//! A single immutable file snapshot and the existing media worker own the
//! animation. No mpv clock, playback-mode changes, or per-frame file reads.
use super::{Error, Frame, Purpose, Viewer};
use iris_base::rt::CancelToken;
use iris_core::{Action, Command, Receipt};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    thread,
    time::{Duration, Instant},
};

mod codecs;
mod compose;
#[cfg(test)]
pub(in crate::worker) use compose::Patch;
pub(super) mod webp;

const MAX_INPUT: usize = 32 * 1024 * 1024;
const MAX_EDGE: u32 = 4096;
const MAX_PIXELS: u64 = 8_388_608;
const MAX_FRAMES: u32 = 4096;
const ALL_WINDOWS: usize = 400 * 1024 * 1024;
static RESERVED: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
enum Format {
    Gif,
    Png,
    WebP,
}

pub(super) struct Plan {
    format: Format,
    size: (u32, u32),
    charge: usize,
}

impl Drop for Plan {
    fn drop(&mut self) {
        RESERVED.fetch_sub(self.charge, Ordering::Relaxed);
    }
}

fn check(stop: &CancelToken) -> Result<(), Error> {
    if stop.is_cancelled() {
        Err(Error::Closed)
    } else {
        Ok(())
    }
}

fn dimensions((w, h): (u32, u32)) -> Result<usize, Error> {
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 {
        return Err(Error::Open);
    }
    if w > MAX_EDGE || h > MAX_EDGE || pixels > MAX_PIXELS {
        return Err(Error::ImageLimit);
    }
    Ok(pixels as usize)
}

// acTL must come before the first IDAT. Skip chunk bodies by offset, never
// scan compressed data for the string or read an oversized animation first.
fn animated_png(
    file: &mut (impl Read + Seek),
    len: u64,
    stop: &CancelToken,
) -> Result<bool, Error> {
    let mut offset = 8;
    for _ in 0..4096 {
        check(stop)?;
        if offset + 12 > len {
            return Err(Error::Open);
        }
        let mut head = [0; 8];
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| Error::Open)?;
        file.read_exact(&mut head).map_err(|_| Error::Open)?;
        match &head[4..] {
            b"acTL" => return Ok(true),
            b"IDAT" | b"IEND" => return Ok(false),
            _ => {}
        }
        offset += 12
            + u64::from(u32::from_be_bytes(
                head[..4].try_into().map_err(|_| Error::Open)?,
            ));
    }
    Err(Error::ImageLimit)
}

pub(super) fn probe(
    header: &[u8],
    file: &mut (impl Read + Seek),
    len: u64,
    purpose: Purpose,
    stop: &CancelToken,
) -> Result<Option<Plan>, Error> {
    check(stop)?;
    if len > super::MAX_INPUT as u64 && super::thumbnail::decoder(header).is_some() {
        return Err(Error::ImageLimit);
    }
    let (format, size) = if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        let bytes = header.get(6..10).ok_or(Error::Open)?;
        let edge = |i| u32::from(u16::from_le_bytes([bytes[i], bytes[i + 1]]));
        (Format::Gif, (edge(0), edge(2)))
    } else if header.starts_with(b"\x89PNG\r\n\x1a\n") && animated_png(file, len, stop)? {
        let edge = |i| {
            header
                .get(i..i + 4)
                .and_then(|b| b.try_into().ok())
                .map(u32::from_be_bytes)
                .ok_or(Error::Open)
        };
        (Format::Png, (edge(16)?, edge(20)?))
    } else if header.starts_with(b"RIFF")
        && header.get(8..16) == Some(b"WEBPVP8X")
        && header.get(20).is_some_and(|flag| flag & 2 != 0)
    {
        let canvas = header.get(24..30).ok_or(Error::Open)?;
        (
            Format::WebP,
            (webp::u24(&canvas[..3]) + 1, webp::u24(&canvas[3..]) + 1),
        )
    } else {
        return Ok(None);
    };
    if purpose == Purpose::Reference {
        return Err(Error::Open);
    }
    if len > MAX_INPUT as u64 {
        return Err(Error::ImageLimit);
    }
    let pixels = dimensions(size)?;
    // Snapshot, metadata and up to five RGBA surfaces (canvas, patch,
    // disposal backup, conversion, latest delivery). Codec internals and
    // the window's independently owned GPU copy aren't an RSS guarantee.
    let charge = len as usize + super::MAX_METADATA + pixels * 4 * 5;
    // Visible tiles may share the animation pool but must leave headroom
    // for one maximum-sized foreground animation when paging.
    let limit = if purpose == Purpose::Tile {
        ALL_WINDOWS - (MAX_INPUT + super::MAX_METADATA + MAX_PIXELS as usize * 4 * 5)
    } else {
        ALL_WINDOWS
    };
    RESERVED
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            n.checked_add(charge).filter(|sum| *sum <= limit)
        })
        .map_err(|_| Error::ImageLimit)?;
    Ok(Some(Plan {
        format,
        size,
        charge,
    }))
}

struct TimedFrame {
    frame: Frame,
    delay: Duration,
}

impl Plan {
    /// Use the playback compositor, including EXIF orientation, partial
    /// patches and separate APNG default images. No clock or second frame.
    pub(super) fn first_frame(&self, bytes: &[u8], stop: &CancelToken) -> Result<Frame, Error> {
        Ok(codecs::Frames::open(self, bytes, stop)?.next(stop)?.frame)
    }

    pub(super) fn present(
        self,
        bytes: &[u8],
        viewer: &mut Viewer<'_>,
        path: &Path,
        commands: Receiver<Command>,
    ) -> Result<(), Error> {
        let stop = &viewer.shared.stop;
        check(stop)?;
        let mut frames = codecs::Frames::open(&self, bytes, stop)?;
        let first = frames.next(stop)?;
        let animated = frames.count > 1;
        viewer.state.animated_image = animated;
        viewer.state.paused = !animated;
        let mut current = first.frame;
        viewer.wait_ready(path)?;
        let initial = super::clone_frame(&current).ok_or(Error::ImageLimit)?;
        viewer.publish(Some(initial), Vec::new());
        if !animated {
            viewer.present_static(&mut current, commands);
            return Ok(());
        }
        let mut delay = first.delay;
        let mut round = 1;
        loop {
            check(stop)?;
            let started = Instant::now();
            let last = frames.finished();
            if last && frames.plays != 0 && round >= frames.plays {
                wait(viewer, &mut current, &commands, started, delay)?;
                // A finite animation stops on its final frame. Toggle
                // explicitly replays the picture, never the video queue.
                viewer.state.paused = true;
                viewer.publish(None, Vec::new());
                wait(
                    viewer,
                    &mut current,
                    &commands,
                    Instant::now(),
                    Duration::ZERO,
                )?;
                delay = Duration::ZERO;
                round = 0;
            }
            let next = if last {
                round = round.saturating_add(1);
                frames.rewind(bytes, stop).and_then(|()| frames.next(stop))
            } else {
                frames.next(stop)
            };
            // At most one future frame. Charge decoding time against the
            // current frame and drain controls before replacing its pixels.
            wait(viewer, &mut current, &commands, started, delay)?;
            check(stop)?;
            if let Ok(mut next) = next
                && super::transform_frame(&mut next.frame, viewer.transform)
            {
                let Some(copy) = super::clone_frame(&next.frame) else {
                    return Err(Error::ImageLimit);
                };
                current = next.frame;
                viewer.publish(Some(copy), Vec::new());
                delay = next.delay;
            } else {
                viewer.state.animated_image = false;
                viewer.state.animation_failed = true;
                viewer.state.paused = true;
                viewer.publish(None, Vec::new());
                viewer.present_static(&mut current, commands);
                return Ok(());
            }
        }
    }
}

fn wait(
    viewer: &mut Viewer<'_>,
    current: &mut Frame,
    commands: &Receiver<Command>,
    mut since: Instant,
    mut remaining: Duration,
) -> Result<(), Error> {
    let shared = viewer.shared;
    let mut running = !viewer.state.paused;
    loop {
        check(&shared.stop)?;
        let now = Instant::now();
        if running {
            remaining = remaining.saturating_sub(now.saturating_duration_since(since));
        }
        since = now;
        let mut receipts = Vec::new();
        let mut updated = false;
        for command in commands.try_iter() {
            if command.id() == viewer.id
                && command.action() == Action::Toggle
                && viewer.state.can_toggle_animation()
            {
                viewer.state.paused = !viewer.state.paused;
                receipts.push(Receipt::Applied(command));
            } else if super::apply_still_command(viewer, current, command) {
                updated = true;
                receipts.push(Receipt::Applied(command));
            } else {
                receipts.push(Receipt::Rejected(command));
            }
        }
        if !receipts.is_empty() {
            super::publish_batch(viewer, current, updated, receipts);
        }
        running = !viewer.state.paused && shared.visible.load(Ordering::Relaxed);
        if !running {
            thread::park();
        } else if remaining.is_zero() {
            return Ok(());
        } else {
            thread::park_timeout(remaining);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_canvas_and_edge_limits_are_independent_and_checked_before_reading_pixels() {
        let mut file = tempfile::tempfile().unwrap();
        let stop = CancelToken::new();
        for (width, height, len) in [
            (1_u16, 1_u16, MAX_INPUT as u64 + 1),
            (4097, 1, 100),
            (1, 4097, 100),
            (4096, 2049, 100),
        ] {
            let mut header = b"GIF89a".to_vec();
            header.extend_from_slice(&width.to_le_bytes());
            header.extend_from_slice(&height.to_le_bytes());
            assert!(matches!(
                probe(&header, &mut file, len, Purpose::Viewer, &stop),
                Err(Error::ImageLimit)
            ));
        }
        assert_eq!(dimensions((4096, 2048)), Ok(8_388_608));
        stop.cancel();
        assert!(matches!(
            probe(b"GIF89a", &mut file, 6, Purpose::Viewer, &stop),
            Err(Error::Closed)
        ));
    }
}
