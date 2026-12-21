//! Windows System Media Transport Controls (WinRT SMTC) bridge for hardware
//! media keys, timeline scrubbing, and Now Playing metadata.

use std::cell::LazyCell;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs as SeekArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs as ButtonArgs,
    SystemMediaTransportControlsDisplayUpdater, SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::{
    Foundation::HWND,
    System::WinRT::{
        ISystemMediaTransportControlsInterop, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
    },
};
use windows::core::{HSTRING, Result as WinResult, factory};

use super::hwnd;
use crate::platform::{MediaKey, NowPlaying};

// GPUI initializes the window thread as an STA. Balance our WinRT reference
// on that thread, after releasing the window's controls and delegates.
struct WinRtApartment(std::marker::PhantomData<std::rc::Rc<()>>);

impl Drop for WinRtApartment {
    fn drop(&mut self) {
        // SAFETY: Balances the successful `RoInitialize(RO_INIT_SINGLETHREADED)` on this STA thread,
        // and drops after all WinRT interface fields declared earlier in `TransportControls`.
        unsafe { RoUninitialize() };
    }
}

type OpenControls = Box<dyn FnOnce() -> Option<TransportControls>>;

pub(crate) struct MediaKeyBridge {
    controls: LazyCell<Option<TransportControls>, OpenControls>,
}

struct TransportControls {
    controls: SystemMediaTransportControls,
    display: SystemMediaTransportControlsDisplayUpdater,
    timeline: SystemMediaTransportControlsTimelineProperties,
    buttons: i64,
    seek: i64,
    published: Option<(MediaPlaybackType, String)>,
    _apartment: WinRtApartment,
}

const TICKS_PER_SECOND: f64 = 10_000_000.;

fn timeline_ticks(seconds: f64) -> i64 {
    if seconds.is_finite() {
        (seconds.max(0.) * TICKS_PER_SECOND).round() as i64
    } else {
        0
    }
}

fn smtc_playback_rate(speed: f64) -> f64 {
    if speed.is_finite() && speed > 0. {
        speed
    } else {
        1.0
    }
}

impl MediaKeyBridge {
    /// Windows SMTC is attached per HWND via [`Self::attach`], not process-wide.
    pub(crate) fn attach_app() -> Option<(Self, UnboundedReceiver<MediaKey>)> {
        None
    }

    pub(crate) fn attach(window: &gpui::Window) -> Option<(Self, UnboundedReceiver<MediaKey>)> {
        let hwnd = hwnd(window)?;
        let (tx, rx) = unbounded();
        // `GetForWindow` and WinRT activation are synchronous. Photos and idle
        // windows have no Now Playing metadata and never need an SMTC session.
        // The bridge stays on the window STA and is dropped before its HWND.
        let open: OpenControls = Box::new(move || {
            TransportControls::for_window(hwnd, tx)
                .inspect_err(|err| log::warn!("Could not attach Windows media controls: {err}"))
                .ok()
        });
        Some((
            Self {
                controls: LazyCell::new(open),
            },
            rx,
        ))
    }

    pub(crate) fn update_now_playing(&mut self, media: Option<NowPlaying<'_>>) {
        let controls = if media.is_some() {
            LazyCell::force_mut(&mut self.controls).as_mut()
        } else {
            // Clear an existing session on stop or a switch to photos.
            LazyCell::get_mut(&mut self.controls).and_then(Option::as_mut)
        };
        if let Some(controls) = controls
            && let Err(err) = controls.publish(media)
        {
            log::warn!("Could not update Windows media controls: {err}");
        }
    }
}

impl TransportControls {
    fn for_window(hwnd: HWND, tx: UnboundedSender<MediaKey>) -> WinResult<Self> {
        // SAFETY: Runs on the window STA thread; paired with `WinRtApartment` drop on success.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
        let apartment = WinRtApartment(std::marker::PhantomData);
        let interop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: `hwnd` is a live top-level window owned by this STA thread and WinRT is initialized.
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd)? };
        controls.SetIsEnabled(false)?;
        controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        let display = controls.DisplayUpdater()?;
        let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
        timeline.SetStartTime(TimeSpan::default())?;
        timeline.SetMinSeekTime(TimeSpan::default())?;
        let button_tx = tx.clone();
        let button_handler =
            TypedEventHandler::<SystemMediaTransportControls, ButtonArgs>::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let key = match args.Button()? {
                        Button::Play => MediaKey::Play,
                        Button::Pause => MediaKey::Pause,
                        Button::Next => MediaKey::Next,
                        Button::Previous => MediaKey::Prev,
                        _ => return Ok(()),
                    };
                    let _ = button_tx.unbounded_send(key);
                }
                Ok(())
            });
        let buttons = controls.ButtonPressed(&button_handler)?;
        let seek_handler =
            TypedEventHandler::<SystemMediaTransportControls, SeekArgs>::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let ticks = args.RequestedPlaybackPosition()?.Duration;
                    let _ =
                        tx.unbounded_send(MediaKey::Seek(ticks.max(0) as f64 / TICKS_PER_SECOND));
                }
                Ok(())
            });
        let seek = match controls.PlaybackPositionChangeRequested(&seek_handler) {
            Ok(token) => token,
            Err(err) => {
                let _ = controls.RemoveButtonPressed(buttons);
                return Err(err);
            }
        };
        Ok(Self {
            controls,
            display,
            timeline,
            buttons,
            seek,
            published: None,
            _apartment: apartment,
        })
    }

    fn publish(&mut self, media: Option<NowPlaying<'_>>) -> WinResult<()> {
        let Some(media) = media else {
            if self.published.is_some() {
                self.controls.SetIsEnabled(false)?;
                self.controls
                    .SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
                self.display.ClearAll()?;
                self.display.Update()?;
                self.published = None;
            }
            return Ok(());
        };
        let kind = if media.is_video {
            MediaPlaybackType::Video
        } else {
            MediaPlaybackType::Music
        };
        if self.published.as_ref().is_none_or(|(last_kind, title)| {
            *last_kind != kind || title.as_str() != media.title.as_ref()
        }) {
            self.display.ClearAll()?;
            self.display.SetType(kind)?;
            let title = HSTRING::from(media.title.as_ref());
            if media.is_video {
                self.display.VideoProperties()?.SetTitle(&title)?;
            } else {
                self.display.MusicProperties()?.SetTitle(&title)?;
            }
            self.display.Update()?;
            self.controls.SetIsEnabled(true)?;
            self.published = Some((kind, media.title.into_owned()));
        }
        let state = media.state;
        let status = if state.ended {
            MediaPlaybackStatus::Stopped
        } else if !media.loaded {
            MediaPlaybackStatus::Changing
        } else if state.paused {
            MediaPlaybackStatus::Paused
        } else {
            MediaPlaybackStatus::Playing
        };
        self.controls.SetPlaybackStatus(status)?;
        self.controls
            .SetPlaybackRate(smtc_playback_rate(state.speed))?;
        let end = TimeSpan {
            Duration: timeline_ticks(state.duration),
        };
        let position = TimeSpan {
            Duration: timeline_ticks(state.time_pos).min(end.Duration),
        };
        self.timeline.SetEndTime(end)?;
        self.timeline.SetMaxSeekTime(end)?;
        self.timeline.SetPosition(position)?;
        self.controls.UpdateTimelineProperties(&self.timeline)
    }
}

impl Drop for TransportControls {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.buttons);
        let _ = self
            .controls
            .RemovePlaybackPositionChangeRequested(self.seek);
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = self.display.ClearAll();
        let _ = self.display.Update();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::LazyCell;

    use super::{MediaKeyBridge, smtc_playback_rate, timeline_ticks};
    use crate::platform::NowPlaying;

    #[test]
    fn idle_and_photo_updates_do_not_activate_windows_media_controls() {
        let mut bridge = MediaKeyBridge {
            controls: LazyCell::new(Box::new(|| None)),
        };
        bridge.update_now_playing(None);
        assert!(LazyCell::get(&bridge.controls).is_none());
        bridge.update_now_playing(Some(NowPlaying {
            title: "clip".into(),
            is_video: true,
            loaded: false,
            state: &iris_core::player::PlaybackState::default(),
        }));
        assert!(matches!(LazyCell::get(&bridge.controls), Some(None)));
    }

    #[test]
    fn smtc_playback_rate_rejects_non_positive_and_non_finite_speeds() {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.5] {
            assert_eq!(smtc_playback_rate(invalid), 1.0);
        }
        assert_eq!(smtc_playback_rate(0.5), 0.5);
        assert_eq!(smtc_playback_rate(1.25), 1.25);
        assert_eq!(smtc_playback_rate(2.0), 2.0);
    }

    #[test]
    fn timeline_uses_nonnegative_hundred_nanosecond_ticks() {
        assert_eq!(timeline_ticks(1.234_567_8), 12_345_678);
        for unknown in [f64::NAN, f64::INFINITY, -1.] {
            assert_eq!(timeline_ticks(unknown), 0);
        }
        assert_eq!(timeline_ticks(f64::MAX), i64::MAX);
    }
}
