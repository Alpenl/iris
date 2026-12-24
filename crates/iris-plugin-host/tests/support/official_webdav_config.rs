use super::*;
use iris_api::SourceManageAction;
use iris_plugin_host::{ActionKind, PluginStatus, PollReport};

fn poll(session: &mut WindowSession) -> PollReport {
    let report = session.poll();
    for plugin in session.list() {
        assert!(
            !matches!(plugin.status, PluginStatus::Failed(_)),
            "{:?}",
            plugin.status
        );
    }
    for notice in &report.notices {
        assert!(
            !matches!(notice, Notice::Error { .. } | Notice::SourceError { .. }),
            "unexpected host error"
        );
    }
    report
}

/// Host readiness can precede WebDAV's asynchronous read of the server list.
/// Only an open add dialog acknowledges that the guest can accept a submission.
pub(super) fn open_add_dialog(session: &mut WindowSession) -> String {
    wait(|| {
        poll(session);
        session
            .list()
            .iter()
            .any(|p| p.id == "iris.webdav" && p.enabled)
    });
    session.activate_plugin("iris.webdav").unwrap();
    let mut opening = false;
    wait(|| {
        let report = poll(session);
        if let Some((plugin, modal)) = session.active_modal() {
            assert_eq!((plugin, modal.id.as_str()), ("iris.webdav", "webdav.add"));
            return true;
        }
        for action in report.actions {
            if let ActionKind::ShowToast { message } = action.kind {
                // A still-loading response consumes the open command. Never
                // repeat a submit, or queue a second command while one is pending.
                assert!(
                    opening && message.contains("还在读取"),
                    "unexpected toast: {message}"
                );
                opening = false;
            }
        }
        if !opening && session.is_synced("iris.webdav") && session.is_ready("iris.webdav") {
            let sent = session.send_to(
                "iris.webdav",
                HostEvent::Command {
                    id: "add_server".into(),
                    snapshot: None,
                },
            );
            assert!(
                sent.notices.is_empty(),
                "could not open the WebDAV add dialog"
            );
            opening = true;
        }
        false
    });
    session.active_modal().unwrap().1.id.clone()
}

#[test]
#[ignore = "build official packages with scripts/test-plugin-v2-official.py"]
fn official_webdav_long_named_connection_can_be_saved_and_edited() {
    let server = webdav::Server::new();
    let fixture = Fixture::load("IRIS_V2_WEBDAV_PACKAGE");
    let mut session = fixture.open_window();
    let id = open_add_dialog(&mut session);
    let initial_modal = session.active_modal().unwrap().1;
    assert!(
        initial_modal
            .secondary_actions
            .iter()
            .any(|action| action.id == "test"),
        "webdav add modal should declare a secondary 'test' action"
    );
    let name = "abcdefghijklmnopqrstuvwxyz123456";
    let mut values = BTreeMap::from([
        ("name".into(), name.into()),
        ("endpoint".into(), format!("{}/dav/", server.origin)),
        ("auth".into(), "basic".into()),
        ("username".into(), "user".into()),
        ("password".into(), "password".into()),
    ]);
    let sent = session.send_to(
        "iris.webdav",
        HostEvent::ModalSubmit {
            id: id.clone(),
            values: values.clone(),
            action: Some("test".into()),
        },
    );
    assert!(sent.notices.is_empty());

    let mut review = None;
    wait(|| {
        for notice in poll(&mut session).notices {
            if let Notice::Origin(r) = notice {
                review = Some(r);
            }
        }
        review.is_some()
    });
    let review = review.take().unwrap();
    assert!(review.private && review.plaintext);
    session.confirm_origin(review.id, true, true).unwrap();
    drop(review);

    wait(|| {
        poll(&mut session);
        session
            .active_modal()
            .and_then(|(_, modal)| modal.status.as_ref())
            .is_some_and(|status| status.text.contains("已连通"))
    });
    assert!(
        session.media_sources().is_empty(),
        "secondary test action must not persist the connection"
    );

    let sent = session.send_to(
        "iris.webdav",
        HostEvent::ModalSubmit {
            id,
            values: values.clone(),
            action: None,
        },
    );
    assert!(sent.notices.is_empty());

    let mut saw_toast = false;
    wait(|| {
        for action in poll(&mut session).actions {
            if let ActionKind::ShowToast { message } = action.kind {
                assert!(!message.trim().is_empty(), "expected non-empty save toast");
                saw_toast = true;
            }
        }
        saw_toast && session.media_sources().len() == 1
    });
    assert!(saw_toast, "saving a WebDAV connection should emit a toast");

    let sent = session.send_to(
        "iris.webdav",
        HostEvent::SourceManage {
            source_id: name.into(),
            action: SourceManageAction::Configure,
        },
    );
    assert!(sent.notices.is_empty());

    let mut modal_id = None;
    wait(|| {
        poll(&mut session);
        if let Some((pid, modal)) = session.active_modal()
            && pid == "iris.webdav"
        {
            modal_id = Some(modal.id.clone());
        }
        modal_id.is_some()
    });
    values.insert("name".into(), "Renamed connection".into());
    values.insert("password".into(), String::new());
    let sent = session.send_to(
        "iris.webdav",
        HostEvent::ModalSubmit {
            id: modal_id.unwrap(),
            values,
            action: None,
        },
    );
    assert!(sent.notices.is_empty());

    wait(|| {
        poll(&mut session);
        session
            .media_sources()
            .iter()
            .any(|(_, _, s)| s.id == name && s.name == "Renamed connection")
    });
    drop(session);
    fixture.shutdown();
}
