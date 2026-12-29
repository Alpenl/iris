//! Independent oracle: a tiny local clip changes from red to blue at two seconds.
use iris_core::{Action, Session};
use iris_media::{Frame, Playback, Update};
use std::{
    fs::File,
    io::Write,
    sync::mpsc,
    time::{Duration, Instant},
};

fn clip() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut file = File::create(dir.path().join("红 蓝;#1.y4m")).unwrap();
    writeln!(file, "YUV4MPEG2 W80 H48 F15:1 Ip A1:1 C420jpeg").unwrap();
    for n in 0..75 {
        writeln!(file, "FRAME").unwrap();
        let [y, u, v] = if n < 30 {
            [81, 90, 240]
        } else {
            [41, 240, 110]
        };
        file.write_all(&[y; 80 * 48]).unwrap();
        file.write_all(&[u; 40 * 24]).unwrap();
        file.write_all(&[v; 40 * 24]).unwrap();
    }
    dir
}

fn color(frame: &Frame) -> [u8; 4] {
    match frame {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => {
            assert_eq!((*width, *height), (80, 48));
            assert_eq!(bgra.len(), 80 * 48 * 4);
            let center = 4 * (80 * 24 + 40);
            bgra[center..center + 4].try_into().unwrap()
        }
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => panic!("software request returned native frame"),
    }
}

fn wait_for(
    player: &Playback,
    wake: &mpsc::Receiver<()>,
    check: impl Fn(&Update) -> bool,
) -> Update {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for observed media state"
        );
        wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(result) = player.take() {
            let update = result.expect("video decoded");
            if check(&update) {
                return update;
            }
        }
    }
}

#[test]
fn pixels_and_transport_are_observed_on_the_real_backend() {
    let dir = clip();
    let path = dir.path().join("红 蓝;#1.y4m");
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (notify, wake) = mpsc::sync_channel(1);
    let player = Playback::start(id, path, 0, move || {
        let _ = notify.try_send(());
    })
    .unwrap();
    let first = wait_for(&player, &wake, |update| {
        update.frame.as_ref().is_some_and(|f| {
            let [b, g, r, a] = color(f);
            r > 205 && g < 50 && b < 50 && a == 255
        })
    });
    assert_eq!(first.id, id);
    assert_eq!(first.state.volume, 0);
    let running = wait_for(&player, &wake, |u| {
        !u.state.paused && u.state.position > Duration::from_millis(100)
    });
    assert!(session.observe(id, running.state));
    assert_eq!(running.state.duration.unwrap().as_secs(), 5);
    let send = |action| player.send(session.command(action).unwrap()).unwrap();
    send(Action::Toggle);
    let paused = wait_for(&player, &wake, |u| u.state.paused);
    send(Action::Volume(37));
    let volume = wait_for(&player, &wake, |u| u.state.volume == 37);
    assert!(volume.state.paused);
    assert!(volume.state.position.abs_diff(paused.state.position) < Duration::from_millis(120));
    send(Action::Seek(Duration::from_secs(3)));
    let blue = wait_for(&player, &wake, |u| {
        u.frame.as_ref().is_some_and(|f| {
            let [b, g, r, a] = color(f);
            b > 205 && g < 50 && r < 50 && a == 255
        })
    });
    assert!(blue.state.paused);
    send(Action::Toggle);
    wait_for(&player, &wake, |u| {
        !u.state.paused && u.state.position > Duration::from_millis(3150)
    });
    send(Action::Seek(Duration::from_millis(4770)));
    let end = wait_for(&player, &wake, |u| u.state.ended);
    assert!(session.observe(id, end.state));
    player
        .send(session.command(Action::Toggle).unwrap())
        .unwrap();
    wait_for(&player, &wake, |u| {
        !u.state.ended
            && !u.state.paused
            && u.state.position < Duration::from_secs(1)
            && u.frame.as_ref().is_some_and(|f| color(f)[2] > 200)
    });
    let mut other = Session::default();
    let other_id = other.begin().unwrap();
    other.observe(other_id, running.state);
    assert!(player.send(other.command(Action::Toggle).unwrap()).is_err());
    player.shutdown().unwrap();
    assert!(matches!(wake.try_iter().count(), 0 | 1));
    assert!(matches!(
        wake.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    dir.close().unwrap();
}

#[test]
fn bad_input_and_immediate_close_release_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.mp4");
    std::fs::write(&path, b"not a media stream").unwrap();
    let id = Session::default().begin().unwrap();
    let (notify, wake) = mpsc::sync_channel(1);
    let player = Playback::start(id, path.clone(), 0, move || {
        let _ = notify.try_send(());
    })
    .unwrap();
    wake.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(player.take(), Some(Err(iris_media::Error::Open))));
    player.shutdown().unwrap();
    for _ in 0..6 {
        Playback::start(id, path.clone(), 0, || {})
            .unwrap()
            .shutdown()
            .unwrap();
    }
    dir.close().unwrap();
}

#[test]
fn local_playlists_cannot_open_other_inputs_implicitly() {
    let dir = clip();
    let path = dir.path().join("other.m3u");
    std::fs::write(&path, "#EXTM3U\n红 蓝;#1.y4m\n").unwrap();
    let id = Session::default().begin().unwrap();
    let (notify, wake) = mpsc::sync_channel(1);
    let player = Playback::start(id, path, 0, move || {
        let _ = notify.try_send(());
    })
    .unwrap();
    wake.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(player.take(), Some(Err(iris_media::Error::Open))));
    player.shutdown().unwrap();
}

#[test]
fn restoring_a_hidden_surface_repaints_a_paused_seek() {
    let dir = clip();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (notify, wake) = mpsc::sync_channel(1);
    let player = Playback::start(id, dir.path().join("红 蓝;#1.y4m"), 0, move || {
        let _ = notify.try_send(());
    })
    .unwrap();
    let red = wait_for(&player, &wake, |u| {
        u.frame.as_ref().is_some_and(|f| color(f)[2] > 205)
    });
    assert!(session.observe(id, red.state));
    let send = |action| player.send(session.command(action).unwrap()).unwrap();
    send(Action::Toggle);
    wait_for(&player, &wake, |u| u.state.paused);
    player.set_visible(false);
    // The volume observation is a barrier after all earlier in-flight frames.
    send(Action::Volume(17));
    wait_for(&player, &wake, |u| u.state.volume == 17);
    send(Action::Seek(Duration::from_secs(3)));
    wait_for(&player, &wake, |u| {
        assert!(u.frame.is_none(), "hidden video must skip image uploads");
        u.state.position >= Duration::from_millis(2900)
    });
    player.set_visible(true);
    let blue = wait_for(&player, &wake, |u| {
        u.frame.as_ref().is_some_and(|f| color(f)[0] > 205)
    });
    assert!(blue.state.paused);
    assert_eq!(blue.state.volume, 17);
    player.shutdown().unwrap();
    dir.close().unwrap();
}
