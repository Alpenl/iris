//! An independent expectation for the desktop playback exercise. The guest
//! accepts exactly one command and this precise sequence, in one instance.
#[path = "guest.rs"]
mod recorder;

use super::{VERSION, export_release, inspect_archive, output_dir};
use iris_api::v2::{Capability, Generation, HostEvent, Id, source::PlaybackSnapshot};
use std::{
    env,
    io::{Cursor, Write},
    path::PathBuf,
};
use zip::{ZipWriter, write::SimpleFileOptions};

fn archive() -> Vec<u8> {
    let generation = Generation {
        media: Id(1),
        context: Id(1),
        seek: Id(0),
    };
    let initial = HostEvent::StateChanged {
        generation,
        snapshot: PlaybackSnapshot {
            media: Some(Id(1)),
            position: 2.,
            duration: 90.,
            ..PlaybackSnapshot::default()
        },
    };
    let tick = |position, paused| HostEvent::Tick {
        generation,
        position,
        duration: 90.,
        paused,
    };
    let events = [
        (generation, initial),
        (generation, tick(2.5, true)),
        (generation, tick(3., false)),
        (generation, HostEvent::MediaEnded { generation }),
        (generation, HostEvent::MediaClosed { generation }),
    ];
    let module = recorder::guest(Id(11), generation, "observe", &events, None);
    let manifest = serde_json::json!({
        "id":"sample.playback","name":"Playback observer","version":VERSION,
        "api_version":"0.0.9","protocol":2,"abi":2,"entry":"plugin.wasm",
        "commands":[{"id":"observe","title":"Observe playback"}],
        "subscribe_events":["media_ended","media_closed"],
        "permissions":["read_state"]
    });
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("plugin.wasm", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&module).unwrap();
    zip.finish().unwrap().into_inner()
}

#[test]
#[ignore = "requires a private empty IRIS_PLAYBACK_FIXTURE_DIR directly below the temp root"]
fn install_playback_fixture() {
    let dir = PathBuf::from(
        env::var_os("IRIS_PLAYBACK_FIXTURE_DIR").expect("set IRIS_PLAYBACK_FIXTURE_DIR"),
    );
    let root = output_dir(&dir).unwrap();
    let bytes = archive();
    let checked = inspect_archive(&bytes).unwrap();
    assert_eq!(checked.id, "sample.playback");
    assert_eq!(checked.permissions, [Capability::ReadState]);
    export_release(&root, &bytes, &checked.id, "offline/playback-fixture").unwrap();
}
