//! Windows binds System Media Transport Controls to a top-level HWND. Only
//! the window owning the selected load has a live session. No keyboard hook.
//! Every WinRT call runs outside GPUI's `AppCell` and internal `RefCell`
//! borrows (via `listener::Shared`) so COM STA reentrancy cannot panic.
use super::{
    Event, Key, Publication,
    buttons::{Button, SendEvent},
    listener::Backend,
};
use gpui::{Window, WindowId};
use iris_app::LoadId;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WindowTarget {
    window: WindowId,
    hwnd: isize,
}

struct Apartment(PhantomData<Rc<()>>);

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Created only after successful RoInitialize on this STA.
        // Session drops all WinRT objects before releasing this reference.
        unsafe { RoUninitialize() };
    }
}

pub(super) struct Session {
    window: WindowId,
    load: LoadId,
    controls: Smtc,
    display: Display,
    button_token: Option<i64>,
    playing: Option<bool>,
    _apartment: Apartment,
}

impl Session {
    fn open(target: WindowTarget, load: LoadId) -> Option<Self> {
        // SAFETY: GPUI initializes OLE on this foreground thread. Match
        // its STA, including when another component already initialized it.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.ok()?;
        let apartment = Apartment(PhantomData);
        let interop = factory::<Smtc, ISystemMediaTransportControlsInterop>().ok()?;
        // SAFETY: `target.hwnd` was extracted from the live root window on this
        // same foreground STA thread immediately before releasing `AppCell`,
        // with no await point in between.
        let controls: Smtc = unsafe { interop.GetForWindow(HWND(target.hwnd as _)) }.ok()?;
        drop(interop);
        let display = controls.DisplayUpdater().ok()?;
        let session = Self {
            window: target.window,
            load,
            controls,
            display,
            button_token: None,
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

    fn revoke_button(&mut self) -> WinResult<()> {
        if let Some(token) = self.button_token.take() {
            self.controls.RemoveButtonPressed(token)?;
        }
        Ok(())
    }

    fn publish(&mut self, playing: bool, button: Option<&Arc<Button>>) -> WinResult<()> {
        self.revoke_button()?;
        if self.playing != Some(playing) {
            let status = if playing {
                Status::Playing
            } else {
                Status::Paused
            };
            self.controls.SetPlaybackStatus(status)?;
        }
        if let Some(button) = button {
            let input = Arc::downgrade(button);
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
            self.button_token = Some(self.controls.ButtonPressed(&handler)?);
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
        let _ = self.revoke_button();
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.SetPlaybackStatus(Status::Closed);
        let _ = self.display.ClearAll();
        let _ = self.display.Update();
    }
}

pub(super) struct Controls {
    send: SendEvent,
}

impl Controls {
    pub(super) fn new(_: &gpui::App, send: impl Fn(Event) -> bool + Send + Sync + 'static) -> Self {
        Self {
            send: Arc::new(send),
        }
    }
}

impl Backend for Controls {
    type Target = WindowTarget;
    type Session = Session;
    type ActiveHandle = Arc<Button>;

    fn extract_target(window: &Window) -> Option<Self::Target> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return None;
        };
        Some(WindowTarget {
            window: window.window_handle().window_id(),
            hwnd: raw.hwnd.get(),
        })
    }

    fn session_load(session: &Self::Session) -> LoadId {
        session.load
    }

    fn session_matches(session: &Self::Session, target: Self::Target, load: LoadId) -> bool {
        session.window == target.window && session.load == load
    }

    fn open(&self, target: Self::Target, load: LoadId, _: Publication) -> Option<Self::Session> {
        Session::open(target, load)
    }

    fn publish(
        &self,
        session: &mut Self::Session,
        state: Publication,
    ) -> Result<Option<Self::ActiveHandle>, ()> {
        let Some(playing) = state.playing else {
            return Err(());
        };
        let button = Button::bind(state, &self.send);
        session.publish(playing, button.as_ref()).map_err(|_| ())?;
        Ok(button)
    }

    fn close_session(&self, session: Self::Session) {
        drop(session);
    }

    fn is_active(&self, active: Option<&Self::ActiveHandle>) -> bool {
        active.is_some()
    }
}
