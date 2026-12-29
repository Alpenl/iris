//! No challenge format or extension. The installed package is the published
//! content panel example with an inert module, never executed by these tests.
use iris_api::v2::ErrorCode;
use iris_base::text::hex_encode;
use iris_core::resource::{MAX_READ_BYTES, ReadError, ResourceId};
use iris_plugin_host::{
    Capability, HostSupport, ProfileMode,
    catalog::{
        LocalApproval, LocalTrust,
        viewers::{Directory, Input, Offer},
    },
    grants::{Requester, Scope},
    install::{InstallStore, SelectedRelease},
    manifest::{ManifestIndex, ViewerSurface},
    session::Session,
};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};
use zip::{ZipWriter, write::SimpleFileOptions};

const PANEL: &[u8] = include_bytes!("../../../examples/plugins/content-reader/plugin.json");
const ID: &str = "example.content-reader";
const SCOPE: Scope = Scope::normal(1, 2, 3, 0);
const ITEM: ResourceId = ResourceId {
    profile: 1,
    account: 0,
    source: 12,
    object: 14,
    revision: 8,
    representation: 0,
};
const HOST: HostSupport<'static> = HostSupport {
    wasm: true,
    capabilities: &[Capability::UiSidebar],
};

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

struct Installed {
    root: PathBuf,
    index: ManifestIndex,
    store: InstallStore,
    trust: LocalTrust,
    selected: SelectedRelease,
}

impl Installed {
    fn new() -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let author = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let mut nonce = [0; 16];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("iris-viewers-{}", hex_encode(&nonce)));
        fs::create_dir(&root).unwrap();
        let store = InstallStore::open(&root, ProfileMode::Normal).unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [
            ("plugin.json", PANEL),
            ("plugin.wasm", b"\0asm\x01\0\0\0".as_slice()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let digest = digest(&SHA256, &bytes);
        let file = root.join(format!("{ID}-v0.0.1.irisplugin"));
        fs::write(&file, bytes).unwrap();
        let sums = format!("{}  {ID}-v0.0.1.irisplugin\n", hex_encode(digest.as_ref()));
        let trust = LocalTrust::default();
        let now = SystemTime::now();
        trust
            .approve(
                LocalApproval {
                    public_key: author.public_key().as_ref().try_into().unwrap(),
                    repository: "test/content".into(),
                    plugin_id: ID.into(),
                    version: "0.0.1".into(),
                    sha256: digest.as_ref().try_into().unwrap(),
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now,
                    valid_until: now + Duration::from_secs(600),
                    allow_rollback: false,
                },
                sums.as_bytes(),
                author.sign(sums.as_bytes()).as_ref(),
            )
            .unwrap();
        let review = store.review(&file, &trust).unwrap();
        let package = store.install(review, &trust).unwrap();
        let mut index = ManifestIndex::default();
        package
            .into_declaration()
            .register(&mut index, &trust)
            .unwrap();
        let selected = store.selected(ID).unwrap().unwrap();
        Self {
            root,
            index,
            store,
            trust,
            selected,
        }
    }

    fn offer(&self, input: &Input) -> Offer {
        let mut candidates = input.offers(&self.index);
        assert_eq!(candidates.len(), 1);
        let offer = candidates.remove(0);
        assert_eq!(offer.surface(), Some(ViewerSurface::Sidebar));
        assert!(offer.viewer().is_none());
        assert_eq!(offer.capability(), Capability::UiSidebar);
        assert!(offer.current(&self.index, &self.selected, input));
        offer
    }

    fn session(&self, offer: &Offer, scope: Scope) -> Session {
        let mut session = Session::enabled(offer.owner().clone(), scope);
        session
            .grant(&self.index, Requester::User, offer.access(), later())
            .unwrap();
        session
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn neither_a_filename_nor_a_neighbor_or_a_second_account_can_expand_the_selection() {
    for scope in [Scope::Private, Scope::Safe, Scope::normal(9, 2, 3, 0)] {
        assert!(Directory::new(scope, [ITEM]).is_err());
    }
    assert!(Directory::new(SCOPE, [ITEM, ResourceId { account: 1, ..ITEM }]).is_err());
    assert!(matches!(
        Directory::new(SCOPE, std::iter::repeat_n(ITEM, 10_001)),
        Err(ErrorCode::QuotaExceeded)
    ));
    let directory = Directory::new(SCOPE, [ITEM]).unwrap();
    for other in [
        ResourceId { source: 10, ..ITEM },
        ResourceId { object: 15, ..ITEM },
        ResourceId { account: 1, ..ITEM },
        ResourceId {
            revision: 9,
            ..ITEM
        },
        ResourceId {
            representation: 5,
            ..ITEM
        },
    ] {
        assert!(directory.open(other, 8, later()).is_err());
    }
    assert!(directory.open(ITEM, 0, Instant::now()).is_err());
    let input = directory.open(ITEM, 0, later()).unwrap();
    assert_eq!(input.identity(), &ITEM);
    assert_eq!(input.size(), 0);
    let mut index = ManifestIndex::default();
    assert!(input.offers(&index).is_empty());
    let placeholder = index.register(PANEL).unwrap();
    let mut offers = input.offers(&index);
    assert_eq!(offers.len(), 1);
    let installed = Installed::new();
    let offer = offers.remove(0);
    assert_eq!(offer.owner(), &placeholder);
    assert!(!offer.current(&index, &installed.selected, &input));
    drop(directory);
    assert!(!input.current());
    assert!(input.offers(&index).is_empty());
}

#[test]
fn a_surface_grant_cannot_be_reused_for_another_view_or_a_new_open() {
    let fx = Installed::new();
    let directory = Directory::new(SCOPE, [ITEM]).unwrap();
    let input = directory.open(ITEM, 8, later()).unwrap();
    let offer = fx.offer(&input);
    let mut session = Session::enabled(offer.owner().clone(), SCOPE);
    let bind = |session: &mut Session, host: HostSupport<'_>, input: &Input| {
        offer.bind(&fx.index, session, host, &fx.selected, &fx.trust, input)
    };
    assert!(bind(&mut session, HOST, &input).is_err());
    assert!(!session.is_active());
    let mut second = fx.session(&offer, Scope::normal(1, 8, 3, 0));
    assert!(bind(&mut second, HOST, &input).is_err());
    assert!(!second.is_active());
    let mut session = fx.session(&offer, SCOPE);
    assert!(bind(&mut session, HostSupport::default(), &input).is_err());
    assert!(!session.is_active());
    let reopened = directory.open(ITEM, 8, later()).unwrap();
    assert!(!offer.current(&fx.index, &fx.selected, &reopened));
    assert!(bind(&mut session, HOST, &reopened).is_err());
    assert!(
        fx.offer(&reopened)
            .bind(
                &fx.index,
                &mut session,
                HOST,
                &fx.selected,
                &fx.trust,
                &reopened
            )
            .is_err()
    );
    let viewer = bind(&mut session, HOST, &input).unwrap();
    assert!(viewer.active(&fx.index, &session, &input));
    assert_eq!(
        viewer.range(&fx.index, &session, &fx.selected, &input, 1, 7),
        Ok(1..8)
    );
    assert_eq!(
        viewer.range(&fx.index, &session, &fx.selected, &input, 1, 8),
        Err(ReadError::InvalidRange)
    );
    assert_eq!(
        viewer.range(
            &fx.index,
            &session,
            &fx.selected,
            &input,
            0,
            MAX_READ_BYTES + 1
        ),
        Err(ReadError::LimitExceeded)
    );
    session
        .grant(&fx.index, Requester::User, offer.access(), later())
        .unwrap();
    assert!(viewer.token().is_cancelled());
    assert!(!viewer.active(&fx.index, &session, &input));
    assert!(
        viewer
            .finish(&fx.index, &mut session, &fx.selected, &input, || panic!(
                "late"
            ))
            .is_err()
    );
    let current = bind(&mut session, HOST, &input).unwrap();
    assert_eq!(
        current.finish(&fx.index, &mut session, &fx.selected, &input, || 42),
        Ok(42)
    );
}

#[test]
fn closing_one_input_or_retiring_the_installation_discards_late_effects() {
    let mut fx = Installed::new();
    let folder = Directory::new(SCOPE, [ITEM]).unwrap();
    let first = folder.open(ITEM, 8, later()).unwrap();
    let second = folder.open(ITEM, 8, later()).unwrap();
    let offer = fx.offer(&first);
    let mut session = fx.session(&offer, SCOPE);
    let view = offer
        .bind(
            &fx.index,
            &mut session,
            HOST,
            &fx.selected,
            &fx.trust,
            &first,
        )
        .unwrap();
    drop(first);
    assert!(view.token().is_cancelled());
    assert!(second.current());
    let offer = fx.offer(&second);
    let mut session = fx.session(&offer, SCOPE);
    let view = offer
        .bind(
            &fx.index,
            &mut session,
            HOST,
            &fx.selected,
            &fx.trust,
            &second,
        )
        .unwrap();
    fx.store.set_selection_pinned(&fx.selected, true).unwrap();
    let replaced = fx.store.selected(ID).unwrap().unwrap();
    assert!(!offer.current(&fx.index, &replaced, &second));
    assert_eq!(
        view.range(&fx.index, &session, &replaced, &second, 0, 1),
        Err(ReadError::Changed)
    );
    assert!(matches!(
        view.finish(&fx.index, &mut session, &replaced, &second, || panic!(
            "stale"
        )),
        Err(ErrorCode::StaleHandle)
    ));
    assert!(fx.index.remove(offer.owner()));
    assert!(!offer.current(&fx.index, &fx.selected, &second));
    assert!(second.offers(&fx.index).is_empty());
}

#[test]
fn deadlines_revocation_and_disable_are_independent_of_static_discovery() {
    let fx = Installed::new();
    let directory = Directory::new(SCOPE, [ITEM]).unwrap();
    let input = directory.open(ITEM, 8, later()).unwrap();
    let offer = fx.offer(&input);
    let mut session = fx.session(&offer, SCOPE);
    let bind = |s: &mut Session| offer.bind(&fx.index, s, HOST, &fx.selected, &fx.trust, &input);
    let old = bind(&mut session).unwrap();
    session.disable();
    assert!(old.token().is_cancelled());
    assert!(bind(&mut session).is_err());
    let mut other = fx.session(&offer, SCOPE);
    let view = bind(&mut other).unwrap();
    fx.trust.revoke_version(ID, "0.0.1");
    assert!(!view.active(&fx.index, &other, &input));
    assert!(
        view.range(&fx.index, &other, &fx.selected, &input, 0, 1)
            .is_err()
    );
    assert!(
        view.finish(&fx.index, &mut other, &fx.selected, &input, || panic!(
            "revoked"
        ))
        .is_err()
    );
    assert!(bind(&mut other).is_err());
}

#[test]
fn closing_the_source_page_invalidates_every_outstanding_selection_but_not_a_new_page() {
    let fx = Installed::new();
    let neighbor = ResourceId { object: 15, ..ITEM };
    let directory = Directory::new(SCOPE, [ITEM, neighbor]).unwrap();
    let input = directory.open(ITEM, 8, later()).unwrap();
    let sibling = directory.open(neighbor, 8, later()).unwrap();
    let offer = fx.offer(&input);
    let mut session = fx.session(&offer, SCOPE);
    let viewer = offer
        .bind(
            &fx.index,
            &mut session,
            HOST,
            &fx.selected,
            &fx.trust,
            &input,
        )
        .unwrap();
    assert!(!viewer.active(&fx.index, &session, &sibling));
    let fresh = Directory::new(SCOPE, [ITEM]).unwrap();
    let selected = fresh.open(ITEM, 8, later()).unwrap();
    directory.revoke();
    assert!(viewer.token().is_cancelled());
    assert!(!input.current() && !sibling.current());
    assert!(directory.open(ITEM, 8, later()).is_err());
    assert!(selected.current());
    assert!(!offer.current(&fx.index, &fx.selected, &selected));
    let offer = fx.offer(&selected);
    let mut session = fx.session(&offer, SCOPE);
    let current = offer
        .bind(
            &fx.index,
            &mut session,
            HOST,
            &fx.selected,
            &fx.trust,
            &selected,
        )
        .unwrap();
    session.reload(SCOPE);
    assert!(!current.active(&fx.index, &session, &selected));
    assert!(
        current
            .finish(&fx.index, &mut session, &fx.selected, &selected, || panic!(
                "previous view"
            ))
            .is_err()
    );
}
