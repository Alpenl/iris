use super::*;
use crate::{library, profile::ProfileWorker};
use futures::executor::block_on;
use iris_data::ProfileMode;
use std::fs;

fn selected(res: Response) -> Record {
    let Response::Rows(mut rows) = res else {
        panic!("a completed action must return the current rows")
    };
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

#[test]
fn approvals_are_local_single_use_and_never_retarget_names_or_current_replacements() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let origin = root.join("a");
    let target = root.join("b");
    fs::create_dir(&origin).unwrap();
    fs::create_dir(&target).unwrap();
    let old = origin.join("episode.mp4");
    let moved = target.join("episode.mp4");
    let bystander = target.join("other.mp4");
    fs::write(&old, b"take one").unwrap();
    fs::write(&moved, b"take two").unwrap();
    fs::write(&bystander, b"take one").unwrap();

    block_on(async {
        let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        #[cfg(feature = "devtools")]
        assert!(Owner::ordinary(startup::Mode::Probe, &client).is_none());
        for mode in [startup::Mode::Private, startup::Mode::Safe] {
            assert!(Owner::ordinary(mode, &client).is_none());
        }
        let scope = Owner::ordinary(startup::Mode::Normal, &client).unwrap();
        let submit = |job| run(client.clone(), scope, job, CancelToken::new());
        let scan = library::prepare(&client, origin.clone(), CancelToken::new())
            .await
            .unwrap();
        let (_, keys) = scan.publish(&client).await.unwrap();
        let first = selected(submit(Work::Refresh).await.unwrap());
        assert_eq!(keys[1], Some(first.target.key));
        let liked = selected(submit(Work::Favorite(first.target, true)).await.unwrap());
        assert!(liked.favorite && liked.available);
        assert!(matches!(
            submit(Work::Disconnect(first.target)).await,
            Err(Error::Changed)
        ));
        let gone = selected(submit(Work::Disconnect(liked.target)).await.unwrap());
        assert!(!gone.available && gone.favorite);

        let change_folder = || Work::Preview(gone.target, Candidate::Folder(target.clone()));
        assert!(
            matches!(submit(change_folder()).await, Err(Error::Candidate)),
            "a different file of the same name, even next to an exact copy, must fail"
        );
        for invalid in [
            Candidate::Folder(PathBuf::from("relative")),
            Candidate::File(PathBuf::from(format!(
                "{}{}..{}b{}other.mp4",
                target.display(),
                std::path::MAIN_SEPARATOR,
                std::path::MAIN_SEPARATOR,
                std::path::MAIN_SEPARATOR
            ))),
            Candidate::Folder(bystander.clone()),
        ] {
            assert!(matches!(
                submit(Work::Preview(gone.target, invalid)).await,
                Err(Error::Candidate)
            ));
        }
        #[cfg(unix)]
        {
            fs::remove_file(&moved).unwrap();
            std::os::unix::fs::symlink(&bystander, &moved).unwrap();
            assert!(matches!(
                submit(change_folder()).await,
                Err(Error::Candidate)
            ));
            fs::remove_file(&moved).unwrap();
        }
        fs::write(&moved, b"take one").unwrap();
        let Response::Review(proposal) = submit(change_folder()).await.unwrap() else {
            panic!()
        };
        assert_eq!(proposal.target(), (gone.target.key, moved.as_path()));
        assert!(!selected(submit(Work::Refresh).await.unwrap()).available);
        fs::write(&moved, b"take two").unwrap();
        assert!(submit(Work::Confirm(proposal)).await.is_err());
        let single = || Work::Preview(gone.target, Candidate::File(bystander.clone()));
        let Response::Review(proposal) = submit(single()).await.unwrap() else {
            panic!()
        };
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(
            run(client.clone(), scope, Work::Confirm(proposal), cancelled)
                .await
                .is_err()
        );
        assert!(!selected(submit(Work::Refresh).await.unwrap()).available);

        let Response::Review(proposal) = submit(single()).await.unwrap() else {
            panic!()
        };
        let restored = selected(submit(Work::Confirm(proposal)).await.unwrap());
        assert!(restored.favorite && restored.available);
        assert_eq!(restored.target.key, first.target.key);
        assert_eq!(restored.path, bystander);
        assert_eq!(fs::read(old).unwrap(), b"take one");
        assert_eq!(fs::read(moved).unwrap(), b"take two");

        let missing = selected(submit(Work::Disconnect(restored.target)).await.unwrap());
        let Response::Review(stale) = submit(Work::Preview(
            missing.target,
            Candidate::File(bystander.clone()),
        ))
        .await
        .unwrap() else {
            panic!()
        };
        worker.shutdown().unwrap();
        let worker = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let reopened = Owner::ordinary(startup::Mode::Normal, &client).unwrap();
        assert_ne!(scope.session, reopened.session);
        assert!(!stale.belongs_to(reopened.profile, reopened.session));
        let submit = |job| run(client.clone(), reopened, job, CancelToken::new());
        assert!(matches!(
            submit(Work::Confirm(stale)).await,
            Err(Error::Changed)
        ));
        assert!(matches!(
            submit(Work::Favorite(missing.target, false)).await,
            Err(Error::Changed)
        ));
        let current = selected(submit(Work::Refresh).await.unwrap());
        assert!(current.favorite && !current.available);
        assert_eq!(current.target.key, first.target.key);
        let unmarked = selected(submit(Work::Favorite(current.target, false)).await.unwrap());
        assert!(!unmarked.favorite && !unmarked.available);
        worker.shutdown().unwrap();
    });
}

#[test]
fn previous_approval_cannot_overwrite_a_rescan_and_old_marks_cannot_cross_to_new_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("clips");
    fs::create_dir(&dir).unwrap();
    let media = dir.join("one.mp4");
    let copy = root.join("copy.mp4");
    fs::write(&media, b"episode-A").unwrap();
    fs::write(&copy, b"episode-A").unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let owner = Owner::ordinary(startup::Mode::Normal, &client).unwrap();
        let submit = |job| run(client.clone(), owner, job, CancelToken::new());
        let scan = || library::prepare(&client, dir.clone(), CancelToken::new());
        scan().await.unwrap().publish(&client).await.unwrap();
        let original = selected(submit(Work::Refresh).await.unwrap());
        let marked = selected(submit(Work::Favorite(original.target, true)).await.unwrap());
        let missing = selected(submit(Work::Disconnect(marked.target)).await.unwrap());
        let Response::Review(choice) = submit(Work::Preview(missing.target, Candidate::File(copy)))
            .await
            .unwrap()
        else {
            panic!()
        };
        fs::write(&media, b"episode-B").unwrap();
        scan().await.unwrap().publish(&client).await.unwrap();
        assert!(matches!(
            submit(Work::Confirm(choice)).await,
            Err(Error::Changed)
        ));
        let Response::Rows(rows) = submit(Work::Refresh).await.unwrap() else {
            panic!()
        };
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|r| r.target.key == original.target.key && r.favorite && !r.available)
        );
        assert!(
            rows.iter()
                .any(|r| r.target.key != original.target.key && !r.favorite && r.available)
        );
        worker.shutdown().unwrap();
    });
}
