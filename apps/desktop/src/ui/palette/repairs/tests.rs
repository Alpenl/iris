use super::*;
use crate::startup::{
    Mode, Scope,
    safe::{Choice as StartupChoice, Offer, Review as Startup},
};
use iris_app::shortcuts::{Content, Keymap};
use std::fs;

#[test]
fn repair_is_only_in_safe_mode_and_never_an_ordinary_profile_maintenance_permission() {
    use super::super::{Menu, results};
    for (repair, normal, profile, available) in [
        (true, false, false, true),
        (false, false, false, false),
        (true, true, true, false),
        (false, true, true, false),
    ] {
        let menu = Menu {
            repair,
            normal,
            profile,
            ..Menu::default()
        };
        for page in [Page::Commands, Page::Settings, Page::Maintenance] {
            let rows = results(
                menu,
                page,
                Content::Idle,
                &Keymap::default(),
                "修复启动",
                |_| false,
            );
            assert_eq!(
                rows.iter().any(|r| r.item == Item::Page(Page::Repairs)),
                available
            );
        }
        assert_eq!(menu.permits(Item::Repair(0)), available);
        assert_eq!(menu.permits(Item::Page(Page::Repairs)), available);
    }
}

#[test]
fn repair_inspects_selections_only_and_revalidates_every_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let inspect = || Startup::inspect_in(Scope::acquire(Mode::Normal).unwrap(), &parent).unwrap();
    for _ in 0..2 {
        let start = inspect().choose(StartupChoice::Automatic).unwrap().unwrap();
        start.scope.finish().unwrap();
    }
    let startup = inspect();
    assert_eq!(startup.offer(), Some(Offer::Repeated));
    let scope = startup.choose(StartupChoice::Safe).unwrap().unwrap().scope;
    let target = scope.repair.as_ref().unwrap();
    let root = parent.join("iris-next");
    let store = root.join("plugins");
    fs::create_dir(&store).unwrap();
    let path = store.join("demo.viewer.json");
    let selection = serde_json::json!({
        "id":"demo.viewer", "current":"0.0.1", "pinned":false,
        "source":{"publisher":"example", "repository":"example/demo","official":false},
        "versions":{"0.0.1":vec![5_u8;32]}
    });
    fs::write(&path, selection.to_string()).unwrap();
    let broken = store.join("unreadable.json");
    fs::write(&broken, b"{").unwrap();
    assert!(
        InstallStore::open(&store, ProfileMode::Normal)
            .unwrap()
            .selections()
            .is_err()
    );
    let settings = root.join("settings.toml");
    fs::write(&settings, b"[broken").unwrap();
    let work = root.join("my-work.txt");
    fs::write(&work, b"keep").unwrap();
    let token = CancelToken::new();
    let scan = || Review::scan(target, &token).unwrap();
    let review = scan();
    assert_eq!(review.actions.len(), 3);
    assert!(review.incomplete);
    assert!(target.acquire().is_err());
    assert_eq!(review.rows(true, "suspend viewer").count(), 1);
    let changed = selection.to_string().replace("0.0.1", "0.0.2");
    fs::write(&path, &changed).unwrap();
    assert!(review.commit(1).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(Review::scan(target, &cancelled).is_err());
    assert_eq!(fs::read(&settings).unwrap(), b"[broken");
    scan().commit(1).unwrap();
    assert_eq!(scan().rows(true, "Lift suspension").count(), 1);
    scan().commit(0).unwrap();
    assert!(!settings.exists());
    assert!(target.acquire().is_ok());
    assert_eq!(inspect().offer(), Some(Offer::Repeated));
    scan().commit(1).unwrap();
    assert!(scan().actions.is_empty());
    assert!(Review::scan(target, &cancelled).is_err());
    assert_eq!(fs::read(work).unwrap(), b"keep");
    assert_eq!(fs::read(broken).unwrap(), b"{");
    assert!(!store.join("05".repeat(32)).exists());
    scope.finish().unwrap();
}

#[test]
fn recovery_isolates_a_truncated_layout_only_after_review() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let inspect = || Startup::inspect_in(Scope::acquire(Mode::Normal).unwrap(), &parent).unwrap();
    for _ in 0..2 {
        let start = inspect().choose(StartupChoice::Automatic).unwrap().unwrap();
        start.scope.finish().unwrap();
    }
    let root = parent.join("iris-next");
    let layout = root.join("window-layout.json");
    let lock = fs::read(root.join("profile.id")).unwrap();
    fs::write(&layout, b"{").unwrap();
    let scope = inspect()
        .choose(StartupChoice::Safe)
        .unwrap()
        .unwrap()
        .scope;
    let token = CancelToken::new();
    let scan = || Review::scan(scope.repair.as_ref().unwrap(), &token).unwrap();
    let cancelled = scan();
    assert_eq!(cancelled.rows(false, "window-layout").count(), 1);
    drop(cancelled);
    assert_eq!(fs::read(&layout).unwrap(), b"{");
    let stale = scan();
    fs::write(&layout, b"{changed").unwrap();
    assert!(stale.commit(0).is_err());
    assert_eq!(fs::read(&layout).unwrap(), b"{changed");
    scan().commit(0).unwrap();
    assert!(!layout.exists());
    let isolated = fs::read_dir(&root)
        .unwrap()
        .flatten()
        .find(|p| p.file_name().to_string_lossy().starts_with("recovery-"))
        .unwrap();
    assert_eq!(
        fs::read(isolated.path().join("window-layout.json")).unwrap(),
        b"{changed"
    );
    assert_eq!(fs::read(root.join("profile.id")).unwrap(), lock);
    assert!(scan().actions.is_empty());
    scope.finish().unwrap();
}
