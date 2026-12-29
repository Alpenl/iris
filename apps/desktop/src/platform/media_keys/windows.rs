//! Windows binds System Media Transport Controls to a top-level HWND. Only
//! the window owning the selected load has a live session. No keyboard hook.
use super::{
    Event, Key, Publication,
    buttons::{Button, SendEvent},
};
use gpui::{Window, WindowId};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{marker::PhantomData, rc::Rc, sync::Arc};
use windows::{
    Foundation::TypedEventHandler,
    Media::{
        MediaPlaybackStatus as Status, MediaPlaybackType, SystemMediaTransportControls as Smtc,
        SystemMediaTransportControlsButton as NativeButton,
        SystemMediaTransportControlsButtonPressedEventArgs as ButtonArgs,
        SystemMediaTransportControlsDisplayUpdater as Display,
    },
    Win32::{
        Foundation::HWND,
        System::WinRT::{
            ISystemMediaTransportControlsInterop, RO_INIT_SINGLETHREADED, RoInitialize,
            RoUninitialize,
        },
    },
    core::{HSTRING, Result as WinResult, factory},
};

struct Apartment(PhantomData<Rc<()>>);

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Created only after successful RoInitialize on this STA.
        // Session drops all WinRT objects before releasing this reference.
        unsafe { RoUninitialize() };
    }
}

struct Session {
    window: WindowId,
    controls: Smtc,
    display: Display,
    button: Option<(i64, Arc<Button>)>,
    playing: Option<bool>,
    _apartment: Apartment,
}

impl Session {
    fn open(window: &Window) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI initializes OLE on this foreground thread. Match
        // its STA, including when another component already initialized it.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.ok()?;
        let apartment = Apartment(PhantomData);
        let interop = factory::<Smtc, ISystemMediaTransportControlsInterop>().ok()?;
        // SAFETY: Borrow this live root's HWND only for the synchronous
        // interop call. A queued request never stores or reuses an HWND.
        let controls: Smtc = unsafe { interop.GetForWindow(HWND(raw.hwnd.get() as _)) }.ok()?;
        drop(interop);
        let display = controls.DisplayUpdater().ok()?;
        let session = Self {
            window: window.window_handle().window_id(),
            controls,
            display,
            button: None,
            playing: None,
            _apartment: apartment,
        };
        session.prepare().ok()?;
        Some(session)
    }

    fn prepare(&self) -> WinResult<()> {
        self.controls.SetIsEnabled(false)?;
        self.controls.SetPlaybackStatus(Status::Closed)?;
        self.controls.SetIsPlayEnabled(true)?;
        self.controls.SetIsPauseEnabled(true)?;
        self.display.ClearAll()?;
        // Share only a fixed application label and never a filename,
        // artwork, URL, position, profile, or media-specific title.
        self.display.SetType(MediaPlaybackType::Music)?;
        self.display
            .MusicProperties()?
            .SetTitle(&HSTRING::from("Iris Next"))?;
        self.display.Update()
    }

    fn revoke(&mut self) -> WinResult<()> {
        if let Some((token, button)) = self.button.take() {
            // Invalidate the weak delegate even if unregistration fails.
            drop(button);
            self.controls.RemoveButtonPressed(token)?;
        }
        Ok(())
    }

    fn publish(&mut self, state: Publication, playing: bool, send: &SendEvent) -> WinResult<()> {
        self.revoke()?;
        if self.playing != Some(playing) {
            let status = if playing {
                Status::Playing
            } else {
                Status::Paused
            };
            self.controls.SetPlaybackStatus(status)?;
        }
        if let Some(button) = Button::bind(state, send) {
            let input = Arc::downgrade(&button);
            let handler = TypedEventHandler::<Smtc, ButtonArgs>::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    let key = match args.Button()? {
                        NativeButton::Play => Key::Play,
                        NativeButton::Pause => Key::Pause,
                        _ => return Ok(()),
                    };
                    Button::press(&input, key);
                }
                Ok(())
            });
            self.button = Some((self.controls.ButtonPressed(&handler)?, button));
        }
        if self.playing.is_none() {
            self.controls.SetIsEnabled(true)?;
        }
        self.playing = Some(playing);
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.revoke();
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.SetPlaybackStatus(Status::Closed);
        let _ = self.display.ClearAll();
        let _ = self.display.Update();
    }
}

pub(super) struct Controls {
    send: SendEvent,
    session: Option<Session>,
}

impl Controls {
    pub(super) fn new(_: &gpui::App, send: impl Fn(Event) -> bool + Send + Sync + 'static) -> Self {
        Self {
            send: Arc::new(send),
            session: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.button.is_some())
    }

    pub(super) fn close(&mut self) {
        self.session = None;
    }

    pub(super) fn revoke(&mut self, _: iris_app::LoadId) {
        if self.session.as_mut().is_some_and(|s| s.revoke().is_err()) {
            self.close();
        }
    }

    pub(super) fn publish(&mut self, window: &Window, _: iris_app::LoadId, state: Publication) {
        let Some(playing) = state.playing else {
            self.close();
            return;
        };
        let id = window.window_handle().window_id();
        if self.session.as_ref().is_none_or(|s| s.window != id) {
            self.close();
            self.session = Session::open(window);
        }
        if let Some(session) = &mut self.session
            && session.publish(state, playing, &self.send).is_err()
        {
            self.close();
        }
    }
}
