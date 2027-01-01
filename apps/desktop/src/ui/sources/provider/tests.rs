//! A fresh local author signs the public source script under a new ID.
//! No official trust, bundled selection, implicit grants or physical NAS.
use super::*;
use crate::ui::{
    plugins::{
        PluginCenter,
        test_package::{KEY, SignedScriptEnv},
    },
    sources::{
        Review, TestMemoryVault, WebDavAuth,
        auth_loopback::{AuthWebDavServer, ServerAuthMode},
        session::tests::{exchange, listener, multistatus_xml, open_full_grant},
    },
};
use iris_app::resources::ReadError;
use iris_plugin_host::{Capability, ProfileMode};
use std::io::ErrorKind;

const ID: &str = "demo.directory";

fn activate(center: &mut PluginCenter, login: bool) -> SourceLease {
    let offers = center.source_offers(KEY);
    assert_eq!(offers.len(), 1);
    let offer = &offers[0];
    assert!(offer.label.contains(ID));
    assert_eq!(offer.command_title, "Open fixture collection");
    assert_eq!(offer.supports_login, login);
    let window = center.allocate_window_id();
    let other = (KEY.0, KEY.1 + 1);
    assert!(center.source_offers(other).is_empty());
    assert!(center.enable_source(other, window, offer).is_err());
    let lease = center.enable_source(KEY, window, offer).unwrap();
    assert!(lease.matches_window(Some(KEY), window));
    assert!(!lease.matches_window(Some(other), window));
    assert!(!lease.matches_window(Some(KEY), window + 1));
    assert!(center.submit_source(&lease, SourceInput::Request).is_err());
    lease
}

fn connect(center: &mut PluginCenter, lease: &mut SourceLease, review: Review) -> Session {
    connect_with_vault(center, lease, review, Arc::new(TestMemoryVault::default()))
}

fn connect_with_vault(
    center: &mut PluginCenter,
    lease: &mut SourceLease,
    review: Review,
    vault: Arc<TestMemoryVault>,
) -> Session {
    let (endpoint, account) = review.target();
    assert!(lease.approved(endpoint, account).is_none());
    let ready = center
        .authorize_source(lease, endpoint, account)
        .unwrap()
        .recv_blocking()
        .unwrap();
    let SourceOutput::Request(query) = center.finish_source(lease, ready).unwrap() else {
        panic!()
    };
    assert!(center.authorize_source(lease, endpoint, account).is_err());
    assert!(lease.approved(endpoint.wrapping_add(1), account).is_none());
    assert!(lease.approved(endpoint, account.wrapping_add(1)).is_none());
    assert!(
        Review::new("https://wrong.invalid/")
            .unwrap()
            .connect(lease, query, vault.clone())
            .is_err()
    );
    review.connect(lease, query, vault).unwrap()
}

fn arrange(
    center: &mut PluginCenter,
    lease: &SourceLease,
    Listing(folder, rows, cursor): Listing,
) -> Listing {
    let ready = center
        .submit_source(lease, SourceInput::Entries(rows))
        .unwrap()
        .recv_blocking()
        .unwrap();
    let SourceOutput::Entries(rows) = center.finish_source(lease, ready).unwrap() else {
        panic!()
    };
    Listing(folder, rows, cursor)
}

// The external viewer exercise shares this exact installed source and
// PluginCenter. A protocol-only Session would skip the plugin entirely.
pub(in crate::ui) fn probe_connection(
    center: &mut PluginCenter,
    key: (u64, u64),
    url: &str,
    auth: Option<WebDavAuth>,
    vault: Arc<TestMemoryVault>,
) -> (Session, SourceLease) {
    let offers = center.source_offers(key);
    assert_eq!(offers.len(), 1);
    let window = center.allocate_window_id();
    let mut lease = center.enable_source(key, window, &offers[0]).unwrap();
    assert!(center.submit_source(&lease, SourceInput::Request).is_err());
    let review = match auth {
        Some(auth) => Review::with_auth(url, auth),
        None => Review::new(url),
    }
    .unwrap();
    let session = connect_with_vault(center, &mut lease, review, vault);
    (session, lease)
}

pub(in crate::ui) fn probe_listing(
    center: &mut PluginCenter,
    lease: &SourceLease,
    session: &mut Session,
) -> Result<(), Error> {
    assert!(center.source_current(lease));
    let listing = session.request(session.folder().clone())?.run()?;
    session.receive(arrange(center, lease, listing))
}

#[test]
fn signed_source_executes_before_listing_and_opening_unknown_resources_then_rejects_late_replies() {
    let (server, review) = listener();
    let mut env = SignedScriptEnv::new();
    assert!(env.center.source_offers(KEY).is_empty());
    env.install_source(ID, false);
    let center = &mut env.center;
    let mut lease = activate(center, false);
    assert!(
        center
            .authorize_source(&mut lease, review.target().0, 17)
            .is_err()
    );
    let mut session = connect(center, &mut lease, review);
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let xml = multistatus_xml([("opaque", 8, "\"v1\""), ("sample.future", 8, "\"v1\"")])
        .replace("</multistatus>", "<response><href>/dav/folder/</href><propstat><prop><resourcetype><collection/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>");
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let fetch = || {
        let req = session.request(session.folder().clone()).unwrap();
        exchange(&server, "", &reply, || req.run()).unwrap()
    };
    let first = fetch();
    let late = fetch();
    assert_eq!(first.1[0].name, "opaque");
    session.receive(arrange(center, &lease, first)).unwrap();
    assert_eq!(session.receive(late), Err(Error::Cancelled));
    assert_eq!(
        session
            .rows()
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>(),
        ["folder", "opaque", "sample.future"]
    );
    assert!(session.open(0).is_err());
    let (_file, reader) = open_full_grant(&mut session, 1);
    let response = "HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nETag: \"v1\"\r\nContent-Range: bytes 0-7/8\r\n\r\n%PDF-1.4";
    assert_eq!(
        exchange(&server, "0-7", response, || reader.read_at(0, 8)).unwrap(),
        b"%PDF-1.4"
    );
    let pending = center
        .submit_source(&lease, SourceInput::Entries(vec![]))
        .unwrap()
        .recv_blocking()
        .unwrap();
    assert!(center.disable_plugin(ProfileMode::Normal, ID));
    assert!(center.finish_source(&lease, pending).is_err());
    assert_eq!(reader.read_at(0, 1), Err(ReadError::Revoked));
    assert!(lease.lifetime.0.is_cancelled());
    assert!(session.request(session.folder().clone()).is_err());
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    center.release_source(&lease.sessions);
    center.take_runner().shutdown().unwrap();
}

#[test]
fn signed_source_needs_network_and_login_consent_and_revocation_stops_both_windows() {
    let mut env = SignedScriptEnv::new();
    env.install_source(ID, true);
    let center = &mut env.center;
    let server = AuthWebDavServer::start(
        ServerAuthMode::DigestSha256,
        &[("alice", "pw"), ("bob", "pw")],
        &[("sample.future", b"ABCDEFGH", "\"v1\"")],
    );
    let mut window = |user| {
        let mut lease = activate(center, true);
        let review =
            Review::with_auth(&server.dav_url(), WebDavAuth::digest(user, "pw").unwrap()).unwrap();
        let mut session = connect(center, &mut lease, review);
        let listing = session
            .request(session.folder().clone())
            .unwrap()
            .run()
            .unwrap();
        session.receive(arrange(center, &lease, listing)).unwrap();
        let (file, read) = open_full_grant(&mut session, 0);
        (session, lease, file, read)
    };
    let (mut a, first, _file_a, reader_a) = window("alice");
    let (b, second, _file_b, reader_b) = window("bob");
    assert_ne!(a.account(), b.account());
    a.revoke();
    assert!(first.lifetime.0.is_cancelled() && !second.lifetime.0.is_cancelled());
    assert_eq!(reader_a.read_at(0, 1), Err(ReadError::Revoked));
    assert_eq!(reader_b.read_at(0, 1).unwrap(), b"A");
    let before = server.request_count();
    assert!(center.revoke_plugin_permission(ProfileMode::Normal, ID, Capability::Secrets));
    assert!(second.lifetime.0.is_cancelled());
    assert_eq!(reader_b.read_at(1, 1), Err(ReadError::Revoked));
    assert_eq!(server.request_count(), before);
    center.release_source(&first.sessions);
    center.release_source(&second.sessions);
    let mut lease = activate(center, true);
    let review = Review::new(&server.dav_url()).unwrap();
    let anonymous = connect(center, &mut lease, review);
    assert!(!center.revoke_plugin_permission(ProfileMode::Normal, ID, Capability::Secrets));
    assert!(center.revoke_plugin_permission(ProfileMode::Normal, ID, Capability::NetHttp));
    assert!(anonymous.request(anonymous.folder().clone()).is_err());
    assert_eq!(server.request_count(), before);
    center.release_source(&lease.sessions);
    center.take_runner().shutdown().unwrap();
}

#[test]
fn anonymous_queue_can_outlive_browsing_but_never_source_revocation() {
    use iris_app::resources::ReadPurpose;
    let mut env = SignedScriptEnv::new();
    env.install_source(ID, false);
    let center = &mut env.center;
    for revoke_network in [true, false] {
        let (server, review) = listener();
        let mut lease = activate(center, false);
        let mut session = connect(center, &mut lease, review);
        let xml = multistatus_xml([("opaque", 8, "\"v1\"")]);
        let reply = format!(
            "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
            xml.len()
        );
        let input = session.request(session.folder().clone()).unwrap();
        let listing = exchange(&server, "", &reply, || input.run()).unwrap();
        session.receive(arrange(center, &lease, listing)).unwrap();
        let (_, ordinary) = open_full_grant(&mut session, 0);
        let token = CancelToken::new();
        let queued = session.open_with_cancel(0, &token).unwrap();
        let grant = || {
            queued
                .source
                .grant(ReadPurpose::Open, 0..queued.size, queued.expires)
        };
        let reader = grant().unwrap();
        let held_by_queue = lease.lifetime.clone();
        let ids = lease.sessions.clone();
        if revoke_network {
            drop(session);
            drop(lease);
            assert_eq!(ordinary.check(), Err(ReadError::Revoked));
            assert!(reader.check().is_ok() && grant().is_ok());
            assert!(center.revoke_plugin_permission(ProfileMode::Normal, ID, Capability::NetHttp));
        } else {
            session.revoke();
        }
        assert!(held_by_queue.0.is_cancelled() && token.is_cancelled());
        assert_eq!(reader.read_at(0, 1), Err(ReadError::Revoked));
        assert!(matches!(grant(), Err(ReadError::Revoked)));
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        center.release_source(&ids);
    }
    center.take_runner().shutdown().unwrap();
}
