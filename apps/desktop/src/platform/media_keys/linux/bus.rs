//! A single GPUI background task drives zbus's async-io executor. No
//! blocking calls on the UI thread, independent runtime, or global hotkey.
use super::{
    Remote,
    player::{Application, NAME, PATH, Player},
};
use async_channel::{Receiver, RecvError};
use futures::{FutureExt, pin_mut, select_biased};
use gpui::BackgroundExecutor;
use std::{future::Future, os::unix::fs::MetadataExt, sync::Arc, time::Duration};
use zbus::{
    Address, Connection,
    address::{Transport, transport::UnixSocket},
    connection::Builder,
    fdo::{RequestNameFlags, RequestNameReply},
};

type Change = Option<Arc<Remote>>;
const TIMEOUT: Duration = Duration::from_secs(2);

fn local(address: &Address) -> bool {
    let Transport::Unix(unix) = address.transport() else {
        return false;
    };
    match unix.path() {
        UnixSocket::File(path) => path.is_absolute() && !path.ends_with("system_bus_socket"),
        UnixSocket::Abstract(_) => true,
        _ => false,
    }
}

async fn bounded<F: Future>(executor: &BackgroundExecutor, work: F) -> Option<F::Output> {
    select_biased! {
        result = work.fuse() => Some(result),
        _ = executor.timer(TIMEOUT).fuse() => None,
    }
}

async fn drive<F: Future>(connection: &Connection, work: F) -> F::Output {
    let task = work.fuse();
    pin_mut!(task);
    loop {
        select_biased! {
            result = task => return result,
            _ = connection.executor().tick().fuse() => {},
        }
    }
}

enum Handshake<T> {
    Done(T),
    Superseded(Result<Change, RecvError>),
}

/// Wait for an in-flight handshake step while ignoring updates for the exact
/// same `Arc<Remote>` target (which only change playback state on the object
/// being opened) and returning immediately on supersession or channel close.
async fn await_or_supersede<T, F: Future<Output = T>>(
    player: &Arc<Remote>,
    updates: &Receiver<Change>,
    work: F,
) -> Handshake<T> {
    let work = work.fuse();
    pin_mut!(work);
    loop {
        select_biased! {
            change = updates.recv().fuse() => match change {
                Ok(Some(input)) if Arc::ptr_eq(&input, player) => {}
                other => return Handshake::Superseded(other),
            },
            result = work => return Handshake::Done(result),
        }
    }
}

async fn connect(player: &Player) -> Option<Connection> {
    let address = Address::session().ok()?;
    // A session address may specify TCP or a helper executable. Do not
    // contact those, a configured system bus, or a different user's bus.
    if !local(&address) || Address::system().is_ok_and(|s| s.transport() == address.transport()) {
        return None;
    }
    Builder::address(address)
        .ok()?
        .internal_executor(false)
        .method_timeout(TIMEOUT)
        .max_queued(8)
        .serve_at(PATH, Application)
        .ok()?
        .serve_at(PATH, player.clone())
        .ok()?
        .build()
        .await
        .ok()
}

async fn claim(connection: &Connection, player: &Player) -> bool {
    let Some(uid) = std::fs::metadata("/proc/self").ok().map(|m| m.uid()) else {
        return false;
    };
    if connection
        .peer_creds()
        .await
        .ok()
        .and_then(|creds| creds.unix_user_id())
        != Some(uid)
        || !player.0.online(false)
    {
        return false;
    }
    // Do not queue or request replacement if another instance owns NAME.
    let reply = drive(
        connection,
        connection.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into()),
    )
    .await
    .ok();
    reply == Some(RequestNameReply::PrimaryOwner)
}

async fn serve(
    connection: &Connection,
    player: &Player,
    updates: &Receiver<Change>,
    executor: &BackgroundExecutor,
) -> Result<Change, RecvError> {
    let mut previous = None;
    while let Some(state) = player.0.snapshot() {
        // A new volume/seek command advances the route generation but
        // shouldn't publish a signal revealing an unrelated interaction.
        let display = (state.playing, state.generation != 0);
        if previous != Some(display) {
            if !matches!(
                bounded(
                    executor,
                    Player::changed(connection, state, previous.is_none())
                )
                .await,
                Some(Ok(()))
            ) {
                break;
            }
            previous = Some(display);
        }
        select_biased! {
            change = updates.recv().fuse() => match change? {
                Some(input) if Arc::ptr_eq(&input, &player.0) => {},
                next => return Ok(next),
            },
            _ = connection.closed().fuse() => break,
        }
    }
    Ok(None)
}

pub(super) async fn run(updates: Receiver<Change>, executor: BackgroundExecutor) {
    let mut next = updates.recv().await;
    while let Ok(change) = next {
        let Some(input) = change else {
            next = updates.recv().await;
            continue;
        };
        let player = Player(input);
        // Abort the handshake on supersession or exit, while ignoring state
        // updates for the exact same `Remote` target so playback toggles never
        // interrupt or race our own `RequestName(DoNotQueue)`.
        let connection =
            match await_or_supersede(&player.0, &updates, bounded(&executor, connect(&player)))
                .await
            {
                Handshake::Superseded(change) => {
                    next = change;
                    continue;
                }
                Handshake::Done(Some(Some(connection))) => connection,
                Handshake::Done(_) => {
                    next = updates.recv().await;
                    continue;
                }
            };
        let claimed = match await_or_supersede(
            &player.0,
            &updates,
            bounded(&executor, claim(&connection, &player)),
        )
        .await
        {
            Handshake::Superseded(change) => {
                // Always finish closing this connection before a replacement
                // target requests NAME with DoNotQueue.
                let _ = bounded(&executor, drive(&connection, connection.clone().close())).await;
                next = change;
                continue;
            }
            Handshake::Done(Some(true)) => true,
            Handshake::Done(_) => false,
        };
        if !claimed {
            let _ = bounded(&executor, drive(&connection, connection.clone().close())).await;
            next = updates.recv().await;
            continue;
        }
        next = if player.0.online(true) {
            drive(
                &connection,
                serve(&connection, &player, &updates, &executor),
            )
            .await
        } else {
            Ok(None)
        };
        player.0.online(false);
        // Closing this dedicated connection also releases the bus name.
        // Finish the old owner before another connection may claim it.
        let _ = bounded(&executor, drive(&connection, connection.clone().close())).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_transport_must_be_local_and_must_not_start_a_helper() {
        for address in [
            "unix:path=/run/user/1000/bus",
            "unix:abstract=/tmp/dbus-example",
        ] {
            assert!(local(&address.parse().unwrap()));
        }
        for address in [
            "tcp:host=localhost,port=1234",
            "unixexec:path=/bin/false",
            "unix:path=relative",
            "unix:path=/run/dbus/system_bus_socket",
            "unix:dir=/tmp",
        ] {
            assert!(!local(&address.parse().unwrap()));
        }
    }

    #[test]
    fn ir089_handshake_ignores_same_remote_updates_and_yields_on_supersession() {
        use super::super::Publication;
        let make_remote = || {
            Arc::new(Remote::new(
                Publication {
                    generation: 1,
                    playing: Some(true),
                },
                Arc::new(|_| true),
            ))
        };
        let a = make_remote();
        let b = make_remote();

        // Same Arc<Remote> update during handshake must not interrupt `work`.
        let (tx, rx) = async_channel::bounded(4);
        tx.try_send(Some(Arc::clone(&a))).unwrap();
        let (done_tx, done_rx) = async_channel::bounded::<u32>(1);
        done_tx.try_send(42).unwrap();
        let outcome = futures::executor::block_on(await_or_supersede(&a, &rx, async move {
            done_rx.recv().await.unwrap()
        }));
        assert!(matches!(outcome, Handshake::Done(42)));

        // Different Arc<Remote> or None supersedes immediately.
        let (tx, rx) = async_channel::bounded(4);
        tx.try_send(Some(Arc::clone(&a))).unwrap();
        tx.try_send(Some(Arc::clone(&b))).unwrap();
        let outcome = futures::executor::block_on(await_or_supersede(
            &a,
            &rx,
            futures::future::pending::<()>(),
        ));
        match outcome {
            Handshake::Superseded(Ok(Some(next))) => assert!(Arc::ptr_eq(&next, &b)),
            _ => panic!("expected supersession by distinct Remote"),
        }

        let (tx, rx) = async_channel::bounded(4);
        tx.try_send(None).unwrap();
        let outcome = futures::executor::block_on(await_or_supersede(
            &a,
            &rx,
            futures::future::pending::<()>(),
        ));
        assert!(matches!(outcome, Handshake::Superseded(Ok(None))));
    }
}
