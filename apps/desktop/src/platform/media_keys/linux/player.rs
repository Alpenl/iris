//! The transport-only MPRIS surface. No URL, path, profile, position, or
//! user-supplied title is passed to the bus, even for ordinary playback.
use super::{Key, Publication, Remote};
use crate::platform::media_keys::remote::Refusal;
use std::{collections::HashMap, sync::Arc};
use zbus::{
    fdo,
    zvariant::{ObjectPath, OwnedValue, Str, Value},
};

pub(super) const PATH: &str = "/org/mpris/MediaPlayer2";
pub(super) const NAME: &str = "org.mpris.MediaPlayer2.IrisNext";
const IDENTITY: &str = "Iris Next";

fn status(playing: Option<bool>) -> &'static str {
    match playing {
        Some(true) => "Playing",
        Some(false) => "Paused",
        None => "Stopped",
    }
}

fn metadata() -> HashMap<String, OwnedValue> {
    // A fresh object and connection are created for each selected load.
    let track = ObjectPath::from_static_str_unchecked("/org/mpris/MediaPlayer2/Track/Current");
    HashMap::from([
        ("mpris:trackid".into(), OwnedValue::from(track)),
        (
            "xesam:title".into(),
            OwnedValue::from(Str::from_static(IDENTITY)),
        ),
    ])
}

fn unsupported() -> fdo::Result<()> {
    Err(fdo::Error::NotSupported(
        "Unsupported media operation".into(),
    ))
}

pub(super) struct Application;

#[zbus::interface(name = "org.mpris.MediaPlayer2", spawn = false)]
impl Application {
    fn raise(&self) -> fdo::Result<()> {
        unsupported()
    }

    fn quit(&self) -> fdo::Result<()> {
        unsupported()
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> &'static str {
        IDENTITY
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Clone)]
pub(super) struct Player(pub Arc<Remote>);

impl Player {
    fn command(&self, key: Key) -> fdo::Result<()> {
        self.0.command(key).map_err(|why| match why {
            Refusal::Unavailable => fdo::Error::Failed("No active media target".into()),
            Refusal::Busy => fdo::Error::LimitsExceeded("Media command queue busy".into()),
        })
    }

    pub(super) async fn changed(
        connection: &zbus::Connection,
        state: Publication,
        initial: bool,
    ) -> zbus::Result<()> {
        // Build a single signal from one confirmed snapshot. In particular,
        // a pause must not look like replacement of the current track.
        let mut changed = HashMap::from([
            ("PlaybackStatus", Value::from(status(state.playing))),
            ("CanPlay", Value::from(state.generation != 0)),
            ("CanPause", Value::from(state.generation != 0)),
        ]);
        if initial {
            changed.insert("CanControl", Value::from(true));
            changed.insert("Metadata", Value::new(metadata()));
        }
        connection
            .emit_signal(
                None::<&str>,
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &("org.mpris.MediaPlayer2.Player", changed, Vec::<&str>::new()),
            )
            .await
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player", spawn = false)]
impl Player {
    fn play(&self) -> fdo::Result<()> {
        self.command(Key::Play)
    }

    fn pause(&self) -> fdo::Result<()> {
        self.command(Key::Pause)
    }

    fn play_pause(&self) -> fdo::Result<()> {
        self.command(Key::Toggle)
    }

    fn next(&self) -> fdo::Result<()> {
        unsupported()
    }

    fn previous(&self) -> fdo::Result<()> {
        unsupported()
    }

    fn stop(&self) -> fdo::Result<()> {
        unsupported()
    }

    fn seek(&self, _offset: i64) -> fdo::Result<()> {
        unsupported()
    }

    fn set_position(&self, _track_id: ObjectPath<'_>, _position: i64) -> fdo::Result<()> {
        unsupported()
    }

    fn open_uri(&self, _uri: &str) -> fdo::Result<()> {
        unsupported()
    }

    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        status(self.0.snapshot().and_then(|s| s.playing))
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        if self.0.snapshot().is_none() {
            return HashMap::new();
        }
        metadata()
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        self.0.snapshot().is_some()
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.0.active()
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.0.active()
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn mpris_exports_only_fixed_metadata_and_real_commands() {
        let (send, received) = sync_channel(1);
        let remote = Arc::new(Remote::new(
            Publication {
                generation: 8,
                playing: Some(true),
            },
            Arc::new(move |e| send.try_send(e).is_ok()),
        ));
        let player = Player(Arc::clone(&remote));
        assert!(player.metadata().is_empty());
        assert!(remote.online(true));
        assert_eq!(player.playback_status(), "Playing");
        let mut metadata = player.metadata();
        assert_eq!(metadata.len(), 2);
        assert_eq!(
            String::try_from(metadata.remove("xesam:title").unwrap()).unwrap(),
            "Iris Next"
        );
        assert!(ObjectPath::try_from(metadata.remove("mpris:trackid").unwrap()).is_ok());
        assert!(!player.can_seek() && !player.can_go_previous() && !player.can_go_next());
        assert!(player.open_uri("file:///not-opened").is_err());
        assert!(player.stop().is_err());
        assert!(Application.quit().is_err());
        assert!(received.try_recv().is_err());
        player.play_pause().unwrap();
        assert_eq!(received.try_recv().unwrap().key, Key::Toggle);
        remote.suspend();
        assert!(!player.can_play() && !player.can_pause());
        assert!(player.play_pause().is_err());
        remote.retire();
        assert_eq!(player.playback_status(), "Stopped");
        assert!(player.metadata().is_empty());
        assert!(!player.can_control());
    }
}
