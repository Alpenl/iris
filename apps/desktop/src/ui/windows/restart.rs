//! Offline development diagnostics use the same session, profile lock,
//! library scan and database as a real window. Never print paths or IDs.
use super::session::Session;
use crate::{library, startup::Operation};
use iris_base::rt::CancelToken;
use iris_data::{
    config::Change,
    db::{Collection, DbError},
};
use std::io::{self, IsTerminal, Read, Write};

const FAILED: &str = "temporary profile diagnostic failed";

pub(super) async fn run(session: &Session) -> Result<(), &'static str> {
    let fixture = session.scope().fixture.as_ref().ok_or(FAILED)?;
    let client = session.client().ok_or(FAILED)?;
    let (base, mut preferences) = session.preferences().ok_or(FAILED)?;
    match &fixture.action {
        Operation::Window => return Err(FAILED),
        Operation::Init => fixture.publish(client.profile_id()).map_err(|_| FAILED)?,
        Operation::Import(folder) => {
            let before = fixture.clip(folder).map_err(|_| FAILED)?;
            let scan = library::prepare(&client, folder.clone(), CancelToken::new())
                .await
                .map_err(|_| FAILED)?;
            if fixture.clip(folder).map_err(|_| FAILED)? != before {
                return Err(FAILED);
            }
            let (_, keys) = scan.publish(&client).await.map_err(|_| FAILED)?;
            let actual = library::resolve(&client, before.0, CancelToken::new()).await?;
            if actual.is_none() || keys != [None, actual] {
                return Err(FAILED);
            }
        }
        Operation::Configure => {
            // Exercise two independent windows editing disjoint fields
            // from the same opening, through the live writer's one Config.
            let first = client
                .edit_preferences(base, vec![Change::SeekStep(7.5)])
                .map_err(|_| FAILED)?;
            let second = client
                .clone()
                .edit_preferences(
                    base,
                    vec![
                        Change::SimultaneousPlayback(false),
                        Change::ResumePlayback(false),
                    ],
                )
                .map_err(|_| FAILED)?;
            first
                .recv()
                .await
                .map_err(|_| FAILED)?
                .map_err(|_| FAILED)?;
            preferences = second
                .recv()
                .await
                .map_err(|_| FAILED)?
                .map_err(|_| FAILED)?
                .1;
        }
        Operation::Inspect | Operation::Hold => {}
    }
    let report = client
        .submit(move |db| -> Result<_, DbError> {
            let path = db.profile().root()?.join("window-layout.json");
            let layout = iris_base::fs_util::FileStamp::read(&path)?.is_some();
            Ok(serde_json::json!({
                "revision": db.revision()?,
                "library": db.list(Collection::Library, "")?.len(),
                "progress": db.list(Collection::Progress, "")?.len(),
                "layout": layout,
                "resume": preferences.resume_playback,
                "seek_step": preferences.seek_step,
                "simultaneous": preferences.simultaneous_playback,
            }))
        })
        .map_err(|_| FAILED)?
        .recv()
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| FAILED)?;
    let mut out = io::stdout().lock();
    writeln!(out, "{report}")
        .and_then(|()| out.flush())
        .map_err(|_| FAILED)?;
    if fixture.action == Operation::Hold {
        // Only the supervising test process owns this pipe. EOF releases
        // the lock even if the test process exits before sending a byte.
        let mut release = [0];
        let mut input = io::stdin().lock();
        if input.is_terminal() || input.read_exact(&mut release).is_err() || release != *b"x" {
            return Err(FAILED);
        }
    }
    Ok(())
}
