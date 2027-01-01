//! The ordinary desktop review path, with temporary approval for the exact
//! embedded bytes. The window and media identities are isolated test inputs.
use super::super::{Bound, ContextKey, PluginCenter, Purpose, Review, Started};
use crate::ui::plugins::Filters;
use futures::executor::block_on;
use gpui::EntityId;
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::{
        LocalTrust,
        bundled::{Bundled, Package},
    },
    grants::Scope,
    install::{InstallError, InstallStore},
    runner::OverlayNode,
};

#[path = "../../../../../../../crates/iris-plugin-host/tests/support/distribution.rs"]
mod authority;

#[test]
fn installed_overlay_reuses_only_the_mounted_approval_and_rejects_late_results() {
    let mode = ProfileMode::Normal;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("plugins")).unwrap();
    let store = InstallStore::open(&root.join("plugins"), mode).unwrap();
    let trust = LocalTrust::default();
    trust.restore_revocations(&store).unwrap();
    let inventory = Bundled::embedded(mode).unwrap();
    let package = inventory
        .packages()
        .iter()
        .find(|p| p.manifest().id == "iris.guides")
        .unwrap();
    let issuer = authority::Issuer::new();
    issuer.approve(&trust, &issuer.claim(package)).unwrap();
    let verified = package.review_embedded(&store, &trust).unwrap();
    store.install(verified, &trust).unwrap();

    let profile = (7, 8);
    let mut center = PluginCenter::with_trust(mode, trust);
    let scan = |center: &mut PluginCenter| {
        let inventory = center
            .scan_request(profile)
            .unwrap()
            .open(&root)
            .unwrap()
            .read(&CancelToken::new())
            .unwrap();
        center.reconcile(inventory);
        center.snapshot(mode, Filters::default(), None)
    };
    let installed = scan(&mut center);
    let make_review = |center: &PluginCenter, snapshot: &crate::ui::plugins::Snapshot| {
        let (index, offer) = snapshot
            .offers
            .iter()
            .enumerate()
            .find(|(_, offer)| offer.purpose == Purpose::Overlay && offer.command == "cycle")
            .unwrap();
        let view = center.next_activation(snapshot, profile, offer).unwrap();
        let context = ContextKey {
            window: EntityId::from(12),
            profile,
            load: Some(
                iris_app::Player::default()
                    .open("synthetic.jpg".into())
                    .unwrap()
                    .id(),
            ),
            target: None,
        };
        Review {
            index,
            offer: offer.clone(),
            optional: vec![],
            blocked: None,
            context,
            duration_ms: None,
            scope: Scope::normal(profile.0, 12, view, 89),
            view,
            load_gen: 0,
            folder: None,
        }
    };
    let permissions = &installed.current().unwrap().permissions;
    assert_eq!(permissions.len(), package.manifest().permissions.len());
    assert!(!permissions.any_granted());
    let review = make_review(&center, &installed);
    assert!(!review.offer.title.is_empty());
    let mut bad = review.clone();
    bad.optional.push(Capability::UiStatus);
    assert!(center.start_review(&installed, &bad).is_err());
    let mut bad = review.clone();
    bad.scope = Scope::normal(profile.0, 12, review.view, 0);
    assert!(center.start_review(&installed, &bad).is_err());

    let Started {
        lease,
        bound: Bound::Overlay(pending),
    } = center.start_review(&installed, &review).unwrap()
    else {
        panic!("unexpected activation")
    };
    let first = block_on(pending.recv()).unwrap();
    let layer = center.finish_overlay(profile, &lease, first).unwrap();
    assert!(matches!(
        layer.as_slice(),
        [OverlayNode::Grid {
            cols: 3,
            rows: 3,
            ..
        }]
    ));
    let active = scan(&mut center);
    let permissions = &active.current().unwrap().permissions;
    assert!(permissions.any_granted());
    for (cap, grant) in permissions {
        assert_eq!(grant.granted(), *cap == Capability::UiOverlay);
    }
    assert!(
        center
            .submit_overlay(profile, &lease, None, "settings")
            .is_err()
    );
    assert!(
        center
            .submit_overlay((7, 9), &lease, None, "cycle")
            .is_err()
    );
    let next = center
        .submit_overlay(profile, &lease, None, "cycle")
        .unwrap();
    let layer = center
        .finish_overlay(profile, &lease, block_on(next.recv()).unwrap())
        .unwrap();
    assert!(matches!(
        layer.as_slice(),
        [
            OverlayNode::Line { .. },
            OverlayNode::Line { .. },
            OverlayNode::Line { .. },
            OverlayNode::Line { .. }
        ]
    ));

    let queued = center
        .submit_overlay(profile, &lease, None, "safe")
        .unwrap();
    let late = block_on(queued.recv()).unwrap();
    assert!(center.revoke_plugin_permission(mode, "iris.guides", Capability::UiOverlay));
    assert!(center.finish_overlay(profile, &lease, late).is_err());
    assert!(
        center
            .submit_overlay(profile, &lease, None, "cycle")
            .is_err()
    );
    assert!(center.start_review(&installed, &review).is_err());
    let fresh = scan(&mut center);
    assert!(!fresh.current().unwrap().permissions.any_granted());
    let approved = make_review(&center, &fresh);
    let Started {
        lease: new_lease,
        bound: Bound::Overlay(restarted),
    } = center.start_review(&fresh, &approved).unwrap()
    else {
        panic!("fresh approval refused")
    };
    assert!(
        center
            .submit_overlay(profile, &lease, None, "cycle")
            .is_err()
    );
    let layer = center
        .finish_overlay(profile, &new_lease, block_on(restarted.recv()).unwrap())
        .unwrap();
    assert!(matches!(layer.as_slice(), [OverlayNode::Grid { .. }]));
    center.take_runner().shutdown().unwrap();
}
