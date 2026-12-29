//! Source parameters from the decoder, before mpv guesses defaults or
//! applies user filters. Never use video-params or video-out-params here.
use super::{Event, Format, Mpv, Value, decoder};
use std::sync::Arc;
pub(super) mod adjustment;

const PARAMS: &str = "video-dec-params";

/// One decoder snapshot for a single video track. Only recognized static
/// tags may reach a shareable report. These do not describe the display.
#[derive(Debug, PartialEq, Eq)]
pub struct SourceColor {
    subscription: u64,
    pub pixel_format: Option<&'static str>,
    pub primaries: Option<&'static str>,
    pub transfer: Option<&'static str>,
    pub matrix: Option<&'static str>,
    pub range: Option<&'static str>,
}

impl SourceColor {
    /// Compare only inside the same LoadId. A re-selected track has a new
    /// subscription even when every reported tag stayed identical.
    pub fn same_track(&self, other: &Self) -> bool {
        self.subscription == other.subscription
    }

    fn parse(subscription: u64, raw: &Value) -> Option<Self> {
        let Value::Str(text) = raw else { return None };
        if text.len() > 8192 {
            return None;
        }
        // Read the whole map atomically. Independent sub-property changes
        // could mix two different streams during a reconfiguration.
        let values = serde_json::from_str::<serde_json::Value>(text).ok()?;
        let tag = |key: &str, allowed: &'static [&'static str]| {
            let value = values.get(key)?.as_str()?;
            allowed.iter().copied().find(|name| *name == value)
        };
        const PIXELS: &[&str] = &[
            "yuv420p",
            "yuv420p10",
            "yuv420p12",
            "yuv420p16",
            "yuv422p",
            "yuv422p10",
            "yuv422p12",
            "yuv422p16",
            "yuv444p",
            "yuv444p10",
            "yuv444p12",
            "yuv444p16",
            "nv12",
            "nv21",
            "p010",
            "p016",
            "uyvy422",
            "yuyv422",
            "gbrp",
            "gbrp10",
            "gbrp12",
            "gbrp16",
            "rgb24",
            "bgr24",
            "rgba",
            "bgra",
            "gray",
        ];
        let pixel_format = tag("pixelformat", PIXELS).or_else(|| tag("hw-pixelformat", PIXELS));
        let primaries = tag(
            "primaries",
            &[
                "bt.601-525",
                "bt.601-625",
                "bt.709",
                "bt.2020",
                "display-p3",
                "dci-p3",
                "bt.470m",
                "smpte-240m",
                "film",
                "adobe",
                "prophoto",
                "cie1931",
            ],
        );
        let transfer = tag(
            "gamma",
            &[
                "bt.1886", "srgb", "linear", "gamma1.8", "gamma2.0", "gamma2.2", "gamma2.4",
                "gamma2.6", "gamma2.8", "pq", "hlg", "v-log", "s-log1", "s-log2",
            ],
        );
        let matrix = tag(
            "colormatrix",
            &[
                "bt.601",
                "bt.709",
                "smpte-240m",
                "bt.2020-ncl",
                "bt.2020-cl",
                "rgb",
                "xyz",
                "ycgco",
                "ictcp-pq",
                "ictcp-hlg",
            ],
        );
        let range = tag("colorlevels", &["full", "limited"]);
        if [pixel_format, primaries, transfer, matrix, range]
            .iter()
            .all(Option::is_none)
        {
            return None;
        }
        Some(Self {
            subscription,
            pixel_format,
            primaries,
            transfer,
            matrix,
            range,
        })
    }
}

#[derive(Default)]
pub(super) struct Observation {
    track: Option<u32>,
    revision: u64,
    waiting_for_frame: bool,
    subscription: Option<u64>,
    source: Option<Arc<SourceColor>>,
    changed: bool,
}

impl Observation {
    pub(super) fn observe(&mut self, client: &Mpv, event: &Event) {
        let next = match event {
            Event::PropertyChange { name, value, .. } if name == "vid" => decoder::track(value),
            Event::PropertyChange { id, name, value } if name == PARAMS => {
                self.receive(*id, value);
                return;
            }
            Event::StartFile(_) | Event::EndFile { .. } | Event::Shutdown => None,
            _ => return,
        };
        if let Some(previous) = self.select(next) {
            // Discard late events by their old id even if unobserve fails.
            let _ = client.unobserve_property(previous);
        }
    }

    fn select(&mut self, track: Option<u32>) -> Option<u64> {
        if track == self.track {
            return None;
        }
        self.track = track;
        self.changed |= self.source.take().is_some();
        self.waiting_for_frame = track.is_some();
        self.subscription.take()
    }

    pub(super) fn frame(&mut self, client: &Mpv) {
        self.subscribe(|id| client.observe_property(id, PARAMS, Format::Str).is_ok());
    }

    fn subscribe(&mut self, register: impl FnOnce(u64) -> bool) {
        // Wait for a timed frame from the selected track. The previous
        // decoder's map can still be readable when vid first changes.
        if !std::mem::take(&mut self.waiting_for_frame) {
            return;
        }
        let Some(next) = self.revision.checked_add(1) else {
            return;
        };
        self.revision = next;
        // Low observation ids are already reserved for transport properties.
        let Some(id) = next.checked_add(1 << 32) else {
            return;
        };
        self.subscription = register(id).then_some(id);
    }

    fn receive(&mut self, id: u64, value: &Value) {
        if self.subscription != Some(id) {
            return;
        }
        let next = SourceColor::parse(id, value);
        if self.source.as_deref() != next.as_ref() {
            self.source = next.map(Arc::new);
            self.changed = true;
        }
    }

    pub(super) fn changed(&self) -> bool {
        self.changed
    }

    pub(super) fn snapshot(&mut self, timed_video: bool) -> Option<Arc<SourceColor>> {
        self.changed = false;
        if timed_video {
            self.source.clone()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
