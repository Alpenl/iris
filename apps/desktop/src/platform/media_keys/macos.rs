//! MediaPlayer target/action. These commands work independently of the key
//! window. The process publishes no file, artwork, position or profile data.
use super::{Event, Key, Publication, gate::Gate};
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    rc::{StrongPtr, autoreleasepool},
    runtime::{BOOL, Class, Object, Sel, YES},
    sel, sel_impl,
};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{Arc, OnceLock},
};

type Id = *mut Object;

#[link(name = "MediaPlayer", kind = "framework")]
unsafe extern "C" {
    static MPMediaItemPropertyTitle: Id;
}

struct Input {
    gate: Arc<Gate>,
    send: Box<dyn Fn(Event) -> bool + Send + Sync>,
}

const SUCCESS: isize = 0;
const NOT_AVAILABLE: isize = 110;
const FAILED: isize = 200;

extern "C" fn receive(this: &Object, selector: Sel, event: Id) -> isize {
    // SAFETY: MediaPlayer passes an MPRemoteCommandEvent. The immutable
    // ivar was initialized before addTarget:action: and lives until dealloc.
    // No object or GPUI reference crosses into the asynchronous receiver.
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let raw: *mut c_void = *this.get_ivar("irisInput");
        let Some(input) = raw.cast::<Input>().as_ref() else {
            return NOT_AVAILABLE;
        };
        if event.is_null() {
            return FAILED;
        }
        let key = if selector == sel!(irisPlay:) {
            Key::Play
        } else if selector == sel!(irisPause:) {
            Key::Pause
        } else if selector == sel!(irisToggle:) {
            Key::Toggle
        } else {
            return FAILED;
        };
        let Some(message) = input.gate.capture(key, || msg_send![event, timestamp]) else {
            return NOT_AVAILABLE;
        };
        if (input.send)(message) {
            SUCCESS
        } else {
            FAILED
        }
    }))
    .unwrap_or_else(|payload| {
        // Objective-C callbacks must not unwind, even from a payload's Drop.
        std::mem::forget(payload);
        FAILED
    })
}

extern "C" fn dealloc(this: &Object, _: Sel) {
    // SAFETY: NSObject zeroes ivars. Only new() assigns this Box, before
    // registering the target. The last Objective-C release runs dealloc once.
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| unsafe {
        let raw: *mut c_void = *this.get_ivar("irisInput");
        if !raw.is_null() {
            drop(Box::from_raw(raw.cast::<Input>()));
        }
    })) {
        std::mem::forget(payload);
    }
    // SAFETY: The target class inherits directly from NSObject.
    unsafe {
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

fn actions() -> [Sel; 3] {
    [sel!(irisPlay:), sel!(irisPause:), sel!(irisToggle:)]
}

fn target_class() -> Option<&'static Class> {
    static CLASS: OnceLock<Option<&Class>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut class = ClassDecl::new("IrisNextPlaybackTarget", class!(NSObject))?;
        class.add_ivar::<*mut c_void>("irisInput");
        // SAFETY: MPRemoteCommand target actions return NSInteger and
        // take one object argument. dealloc has no arguments or return.
        unsafe {
            for selector in actions() {
                class.add_method(
                    selector,
                    receive as extern "C" fn(&Object, Sel, Id) -> isize,
                );
            }
            class.add_method(sel!(dealloc), dealloc as extern "C" fn(&Object, Sel));
        }
        Some(class.register())
    })
}

pub(super) struct Listener {
    target: StrongPtr,
    commands: [StrongPtr; 3],
    enabled: [BOOL; 3],
    info: StrongPtr,
    gate: Arc<Gate>,
    playing: Option<bool>,
}

impl Listener {
    pub fn new(send: impl Fn(Event) -> bool + Send + Sync + 'static) -> Option<Self> {
        // SAFETY: The GPUI foreground executor is the main thread. Retain
        // all borrowed command and info objects before the pool drains.
        autoreleasepool(|| unsafe {
            let main: BOOL = msg_send![class!(NSThread), isMainThread];
            if main != YES {
                return None;
            }
            let command_class = Class::get("MPRemoteCommandCenter")?;
            let info_class = Class::get("MPNowPlayingInfoCenter")?;
            let center: Id = msg_send![command_class, sharedCommandCenter];
            let info: Id = msg_send![info_class, defaultCenter];
            if center.is_null() || info.is_null() {
                return None;
            }
            let commands: [Id; 3] = [
                msg_send![center, playCommand],
                msg_send![center, pauseCommand],
                msg_send![center, togglePlayPauseCommand],
            ];
            if commands.iter().any(|c| c.is_null()) {
                return None;
            }
            let target_class = target_class()?;
            let target = StrongPtr::new(msg_send![target_class, new]);
            if (*target).is_null() {
                return None;
            }
            let gate = Arc::new(Gate::default());
            let input = Box::new(Input {
                gate: Arc::clone(&gate),
                send: Box::new(send),
            });
            (**target).set_ivar("irisInput", Box::into_raw(input).cast::<c_void>());
            Some(Self {
                target,
                commands: commands.map(|c| StrongPtr::retain(c)),
                enabled: [YES; 3],
                info: StrongPtr::retain(info),
                gate,
                playing: None,
            })
        })
    }

    pub fn publish(&mut self, state: Publication) {
        if self.playing == state.playing {
            self.gate.bind(state.generation);
            return;
        }
        self.gate.bind(0);
        // SAFETY: Listener never leaves the GPUI thread. MediaPlayer does
        // not retain its target, so remove only our handlers before letting
        // the owning StrongPtr drop. Preserve other commands' enabled state.
        autoreleasepool(|| unsafe {
            if self.playing.is_none() {
                for (i, action) in actions().into_iter().enumerate() {
                    let command = *self.commands[i];
                    self.enabled[i] = msg_send![command, isEnabled];
                    let _: () = msg_send![command, addTarget: *self.target action: action];
                    let _: () = msg_send![command, setEnabled: YES];
                }
                let title: Id =
                    msg_send![class!(NSString), stringWithUTF8String: c"Iris Next".as_ptr()];
                if !title.is_null() && !MPMediaItemPropertyTitle.is_null() {
                    let info: Id = msg_send![class!(NSDictionary),
                        dictionaryWithObject: title forKey: MPMediaItemPropertyTitle];
                    if !info.is_null() {
                        let _: () = msg_send![*self.info, setNowPlayingInfo: info];
                    }
                }
            }
            if let Some(playing) = state.playing {
                // MPNowPlayingPlaybackStatePlaying / Paused.
                let value = if playing { 1usize } else { 2usize };
                let _: () = msg_send![*self.info, setPlaybackState: value];
            } else {
                for (i, command) in self.commands.iter().enumerate() {
                    let _: () = msg_send![**command, removeTarget: *self.target];
                    let _: () = msg_send![**command, setEnabled: self.enabled[i]];
                }
                let _: () = msg_send![*self.info, setPlaybackState: 3usize];
                let _: () = msg_send![*self.info, setNowPlayingInfo: ptr::null_mut::<Object>()];
            }
        });
        self.playing = state.playing;
        self.gate.bind(state.generation);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.publish(Publication {
            generation: 0,
            playing: None,
        });
    }
}
