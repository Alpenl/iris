mod sample;

use super::*;
use crate::ui::{
    plugins::{
        Filters, PluginCenter,
        catalog::{Change, Purpose, Tag},
    },
    semantic_control::{ControlSource, validate_semantic_control},
};
use gpui::Role;
use iris_plugin_host::{
    ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    grants::Scope,
    install::{InstallError, InstallStore, ReleaseVerifier},
    manifest::Registration,
    script::{CallbackId, ControlDescriptor as ScriptControlDescriptor},
};
use sample::*;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::ui::plugins::test_package::{KEY, SignedScriptEnv, find_owner, scan};

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

impl SignedScriptEnv {
    fn install_vector(
        &mut self,
        id: &str,
        version: &str,
        archive: &[u8],
        sha256: [u8; 32],
        sig: &[u8; 64],
    ) -> Registration {
        self.install_vector_with_key(SCRIPT_TEST_PUBLIC_KEY, id, version, archive, sha256, sig)
    }
}

fn ctrl(
    id: &str,
    label: &str,
    role: &str,
    action: ControlAction,
    description: Option<&str>,
) -> ScriptControlDescriptor {
    ScriptControlDescriptor {
        id: id.into(),
        label: label.into(),
        role: role.into(),
        action,
        value: None,
        description: description.map(str::to_owned),
        disabled: false,
    }
}

fn find_callback(actions: &[(String, ControlAction)], target: &str) -> CallbackId {
    match &actions.iter().find(|(id, _)| id == target).unwrap().1 {
        ControlAction::Callback(id) => *id,
        other => panic!("expected callback for `{target}`, got {other:?}"),
    }
}

fn issue_notification_cmd(
    center: &PluginCenter,
    owner: &Registration,
    win: u64,
    instance: u64,
) -> (Lease, iris_plugin_host::session::Session) {
    let scope = Scope::normal(KEY.0, win, instance, 1);
    let decisions = [iris_plugin_host::grants::Access::local(
        Capability::Notifications,
        iris_plugin_host::grants::Requester::User,
        instance,
        1,
    )];
    center
        .inspect(|index, _| Lease::issue(index, owner, scope, later(), decisions))
        .unwrap()
        .unwrap()
}

fn write_tampered(root: &Path, name: &str, bytes: &[u8], xor: u8) -> PathBuf {
    let mut tampered = bytes.to_vec();
    *tampered.last_mut().unwrap() ^= xor;
    let path = root.join(name);
    fs::write(&path, &tampered).unwrap();
    path
}

fn render_panel_blocking(
    center: &mut PluginCenter,
    lease: &Lease,
    panel_id: &str,
) -> ScriptPanelRender {
    let ready = center
        .submit_script_panel_rerender(KEY, lease, panel_id, Limits::default())
        .unwrap()
        .recv_blocking()
        .unwrap();
    center.finish_script_panel(KEY, lease, ready).unwrap()
}

fn invoke_callback_blocking(
    center: &mut PluginCenter,
    lease: &Lease,
    token: &ScriptSessionToken,
    callback_id: CallbackId,
) -> ScriptEffects {
    let ready = center
        .submit_script_callback(KEY, lease, token, callback_id, Limits::default())
        .unwrap()
        .recv_blocking()
        .unwrap();
    center.finish_script_callback(KEY, lease, ready).unwrap()
}

fn mount_sidebar(
    win: u64,
    gen_id: u64,
    out: &PanelOutput,
) -> (SemanticControlSet, Vec<(String, ControlAction)>) {
    build_script_control_set(win, gen_id, Capability::UiSidebar, out).unwrap()
}

fn assert_cb_rejected(
    center: &mut PluginCenter,
    lease: &Lease,
    tok: &ScriptSessionToken,
    cb: CallbackId,
) {
    assert!(
        center
            .submit_script_callback(KEY, lease, tok, cb, Limits::default())
            .is_err()
    );
}

fn step_counter(
    center: &mut PluginCenter,
    win: u64,
    mount_gen: u64,
    lease: &Lease,
    panel_id: &str,
    expected_before: u64,
) -> (ScriptPanelRender, CallbackId) {
    let render = render_panel_blocking(center, lease, panel_id);
    assert_eq!(
        render.output.controls[0].label,
        format!("Count: {expected_before}")
    );
    let (_, actions) = mount_sidebar(win, mount_gen, &render.output);
    let cb = find_callback(&actions, "counter.increment");
    let eff = invoke_callback_blocking(center, lease, &render.session_token, cb);
    assert_eq!(
        eff.toasts,
        vec![format!("本次播放已计数 {} 次", expected_before + 1)]
    );
    (render, cb)
}

fn issue_panel_lease(
    center: &mut PluginCenter,
    owner: &Registration,
    win: u64,
    view: u64,
    media: u64,
    caps: &[Capability],
) -> Lease {
    center
        .issue_script_lease(
            KEY,
            owner,
            Scope::normal(KEY.0, win, view, media),
            later(),
            caps,
        )
        .unwrap()
}

#[test]
fn unified_semantic_control_gate_config_js_and_compiled_tsx_share_role_validation_and_staleness() {
    let declarative = SemanticControlDescriptor::new(
        "workspace-mark",
        "标记片段",
        ControlSource::Declarative,
        Some(Capability::Annotations),
    );
    let [js_script, compiled_tsx] = [
        ("js-mark", "JS button"),
        ("tsx-mark", "Compiled TSX button"),
    ]
    .map(|(id, desc)| {
        SemanticControlDescriptor::from_script_control(
            &ctrl(
                id,
                "标记片段",
                "button",
                ControlAction::Command("bookmark.add".into()),
                Some(desc),
            ),
            Some(Capability::Annotations),
        )
        .unwrap()
    });

    for d in [&declarative, &js_script, &compiled_tsx] {
        assert_eq!(
            (d.role(), d.label.as_str(), d.is_interactive()),
            (Role::Button, "标记片段", true)
        );
    }

    let status_desc =
        SemanticControlDescriptor::new("counter-status", "Count: 1", ControlSource::Scripted, None)
            .with_kind(ControlKind::Text);
    let status_el = render_semantic_text(
        &status_desc,
        "script-control-counter-status",
        crate::ui::kit::Appearance::default().colors(),
    );
    {
        use gpui::Element;
        let role = status_el.a11y_role().expect("status role");
        assert_eq!(role, Role::Status);
        let mut node = accesskit::Node::new(role);
        status_el.write_a11y_info(&mut node);
        assert_eq!(
            (node.author_id(), node.label()),
            (Some("script-control-counter-status"), Some("Count: 1"))
        );
    }

    for bad_label in ["", "   ", "\t", "bad\nline", "bad\u{202E}bidi"] {
        let bad = ctrl(
            "mark",
            bad_label,
            "button",
            ControlAction::Command("bookmark.add".into()),
            None,
        );
        assert!(SemanticControlDescriptor::from_script_control(&bad, None).is_err());
    }
    assert_eq!(
        SemanticControlDescriptor::from_script_control(
            &ctrl("mark", "OK", "link", ControlAction::None, None),
            None
        )
        .err(),
        Some(ControlError::InvalidRole)
    );
    let bad_cmd_panel = PanelOutput {
        title: Some("Bad".into()),
        layout: vec![],
        controls: vec![ctrl(
            "evil",
            "Run Shell",
            "button",
            ControlAction::Command("system.exec".into()),
            None,
        )],
    };
    assert_eq!(
        build_script_control_set(1, 1, Capability::UiSidebar, &bad_cmd_panel).err(),
        Some(ControlError::PermissionDenied)
    );

    use {Capability::Annotations, ControlError::*};
    let mut set = SemanticControlSet::mount(
        10,
        1,
        vec![declarative.clone(), js_script.clone(), compiled_tsx.clone()],
    )
    .unwrap();
    assert_eq!(set.controls().len(), 3);
    let disabled_set =
        SemanticControlSet::mount(10, 1, vec![declarative.clone().with_disabled(true)]).unwrap();
    assert_eq!(
        disabled_set
            .dispatch(10, 1, "workspace-mark", &[Annotations])
            .err(),
        Some(Disabled)
    );
    assert_eq!(
        SemanticControlSet::mount(10, 1, vec![declarative.clone(), declarative]).err(),
        Some(DuplicateId)
    );

    for id in ["workspace-mark", "js-mark", "tsx-mark"] {
        assert_eq!(set.dispatch(10, 1, id, &[]).err(), Some(PermissionDenied));
        assert!(set.dispatch(10, 1, id, &[Annotations]).is_ok());
        for (w, g) in [(11, 1), (10, 2)] {
            assert_eq!(
                set.dispatch(w, g, id, &[Annotations]).err(),
                Some(StaleWindow)
            );
        }
    }
    set.close_window();
    assert!(!set.is_open());
    for id in ["workspace-mark", "js-mark", "tsx-mark"] {
        assert_eq!(
            set.dispatch(10, 1, id, &[Annotations]).err(),
            Some(StaleWindow)
        );
    }

    let remounted = SemanticControlSet::mount(10, 2, vec![js_script, compiled_tsx]).unwrap();
    assert_eq!(
        remounted.dispatch(10, 1, "tsx-mark", &[Annotations]).err(),
        Some(StaleWindow)
    );
    assert!(
        remounted
            .dispatch(10, 2, "tsx-mark", &[Annotations])
            .is_ok()
    );
    assert!(validate_semantic_control(remounted.get("tsx-mark").unwrap()).is_ok());
}

#[test]
fn dual_window_signed_js_counter_isolation_survives_seek_resets_on_reopen_and_rejects_late_close() {
    let mut env = SignedScriptEnv::new();
    let unsigned_path = env.root.join("unsigned-counter.irisplugin");
    fs::write(&unsigned_path, COUNTER_PKG).unwrap();
    assert_eq!(
        env.store.review(&unsigned_path, &env.trust).err(),
        Some(InstallError::Untrusted)
    );

    let owner = env.install_vector(
        "demo.counter",
        "0.0.1",
        COUNTER_PKG,
        COUNTER_SHA,
        &COUNTER_SIG,
    );
    let tampered = write_tampered(&env.root, "tampered-counter.irisplugin", COUNTER_PKG, 0x55);
    assert!(env.store.review(&tampered, &env.trust).is_err());

    let snap = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    for purpose in [Purpose::ScriptCommand, Purpose::ScriptPanel] {
        assert!(
            snap.offers
                .iter()
                .any(|o| o.purpose == purpose && o.command == "demo.counter")
        );
    }

    let (win_a, win_b) = (
        env.center.allocate_window_id(),
        env.center.allocate_window_id(),
    );
    assert_ne!(win_a, win_b);
    let panel_caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease_a = issue_panel_lease(&mut env.center, &owner, win_a, 10, 1, &panel_caps);
    let lease_b = issue_panel_lease(&mut env.center, &owner, win_b, 11, 1, &panel_caps);

    let render_a1 = render_panel_blocking(&mut env.center, &lease_a, "demo.counter");
    let render_b1 = render_panel_blocking(&mut env.center, &lease_b, "demo.counter");
    let (mut set_a, actions_a) = mount_sidebar(win_a, 1, &render_a1.output);
    let (mut set_b, actions_b) = mount_sidebar(win_b, 1, &render_b1.output);

    for set in [&set_a, &set_b] {
        assert_eq!(set.get("counter.status").unwrap().label, "Count: 0");
        assert_eq!(set.get("counter.increment").unwrap().role(), Role::Button);
    }
    assert_eq!(
        set_a.dispatch(win_a, 1, "counter.increment", &[]).err(),
        Some(ControlError::PermissionDenied)
    );
    let granted_a = env.center.granted_capabilities(KEY, &lease_a);
    assert!(
        set_a
            .dispatch(win_a, 1, "counter.increment", &granted_a)
            .is_ok()
    );

    let eff_a1 = invoke_callback_blocking(
        &mut env.center,
        &lease_a,
        &render_a1.session_token,
        find_callback(&actions_a, "counter.increment"),
    );
    assert_eq!(eff_a1.toasts, vec!["本次播放已计数 1 次"]);
    let _ = step_counter(&mut env.center, win_a, 2, &lease_a, "demo.counter", 1);

    let eff_b1 = invoke_callback_blocking(
        &mut env.center,
        &lease_b,
        &render_b1.session_token,
        find_callback(&actions_b, "counter.increment"),
    );
    assert_eq!(eff_b1.toasts, vec!["本次播放已计数 1 次"]);

    let (render_a3, cb_a3) = step_counter(&mut env.center, win_a, 3, &lease_a, "demo.counter", 2);

    let retire_win = |center: &mut PluginCenter, lease: &Lease, tok: &ScriptSessionToken, cb| {
        center.close_script_session(tok);
        center.release_activation(&lease.id);
        assert_cb_rejected(center, lease, tok, cb);
    };
    env.center.advance_media_load(win_a, 2);
    set_a.close_window();
    retire_win(&mut env.center, &lease_a, &render_a3.session_token, cb_a3);
    assert_eq!(
        set_a
            .dispatch(win_a, 1, "counter.increment", &granted_a)
            .err(),
        Some(ControlError::StaleWindow)
    );

    let lease_a2 = issue_panel_lease(&mut env.center, &owner, win_a, 12, 2, &panel_caps);
    let (render_a_reopen, cb_a_reopen) =
        step_counter(&mut env.center, win_a, 4, &lease_a2, "demo.counter", 0);

    env.center.close_window(win_a);
    retire_win(
        &mut env.center,
        &lease_a2,
        &render_a_reopen.session_token,
        cb_a_reopen,
    );
    let key_a2 = iris_plugin_host::script::MediaStateKey::new(win_a, 2);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a2, "clicks"),
        None
    );

    let (render_b2, cb_b2) = step_counter(&mut env.center, win_b, 2, &lease_b, "demo.counter", 1);
    let before_disable = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(
        env.center
            .apply(ProfileMode::Normal, &before_disable, Change::Disable)
    );
    set_b.close_window();
    assert!(
        !env.center.lease_active(KEY, &lease_b)
            && env.center.granted_capabilities(KEY, &lease_b).is_empty()
    );
    assert_cb_rejected(&mut env.center, &lease_b, &render_b2.session_token, cb_b2);
    let key_b1 = iris_plugin_host::script::MediaStateKey::new(win_b, 1);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_b1, "clicks"),
        None
    );
    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn signed_compiled_tsx_panel_enforces_permission_grant_and_revocation() {
    let mut env = SignedScriptEnv::new();
    let owner = env.install_vector(
        "demo.tsx-panel",
        "0.0.1",
        TSX_PANEL_PKG,
        TSX_PANEL_SHA,
        &TSX_PANEL_SIG,
    );
    let win = env.center.allocate_window_id();

    let sidebar_only =
        issue_panel_lease(&mut env.center, &owner, win, 1, 1, &[Capability::UiSidebar]);
    let render = render_panel_blocking(&mut env.center, &sidebar_only, "demo.tsx-panel");
    let (control_set, actions) = mount_sidebar(win, 1, &render.output);
    assert_eq!(control_set.controls().len(), 1);
    let mark = control_set.get("mark").unwrap();
    assert_eq!(
        (mark.label.as_str(), mark.role()),
        ("标记片段", Role::Button)
    );
    assert_eq!(
        actions,
        vec![("mark".into(), ControlAction::Command("bookmark.add".into()))]
    );
    let dispatch_mark = |c: &PluginCenter, l: &Lease| {
        control_set.dispatch(win, 1, "mark", &c.granted_capabilities(KEY, l))
    };
    assert_eq!(
        dispatch_mark(&env.center, &sidebar_only).err(),
        Some(ControlError::PermissionDenied)
    );
    env.center.close_script_session(&render.session_token);
    env.center.release_activation(&sidebar_only.id);

    let full_lease = issue_panel_lease(
        &mut env.center,
        &owner,
        win,
        2,
        1,
        &[Capability::UiSidebar, Capability::Annotations],
    );
    assert!(dispatch_mark(&env.center, &full_lease).is_ok());

    let snap = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(env.center.apply(
        ProfileMode::Normal,
        &snap,
        Change::Revoke(Capability::Annotations)
    ));
    assert!(env.center.granted_capabilities(KEY, &full_lease).is_empty());
    assert_eq!(
        dispatch_mark(&env.center, &full_lease).err(),
        Some(ControlError::PermissionDenied)
    );
    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn hostile_signed_scripts_trap_safely_without_crashing_host_or_wedging_lanes() {
    let mut env = SignedScriptEnv::new();
    let hostile_cases = [
        (
            "hostile.loop",
            HOSTILE_LOOP_PKG,
            HOSTILE_LOOP_SHA,
            &HOSTILE_LOOP_SIG,
        ),
        (
            "hostile.oom",
            HOSTILE_OOM_PKG,
            HOSTILE_OOM_SHA,
            &HOSTILE_OOM_SIG,
        ),
        (
            "hostile.proto",
            HOSTILE_PROTO_PKG,
            HOSTILE_PROTO_SHA,
            &HOSTILE_PROTO_SIG,
        ),
    ];
    let win = env.center.allocate_window_id();
    for (idx, (id, pkg, sha, sig)) in hostile_cases.into_iter().enumerate() {
        let owner = env.install_vector(id, "0.0.1", pkg, sha, sig);
        let inst = env.center.installation(KEY, &owner).unwrap();
        let (lease, mut session) =
            issue_notification_cmd(&env.center, &owner, win, (idx + 1) as u64);
        let err = env
            .center
            .submit_script_command(&lease, &mut session, inst, id, None, Limits::default())
            .unwrap()
            .recv_blocking()
            .err()
            .expect("hostile script MUST trap");
        assert!(err.is_sandbox_trap(), "got {err:?}");
    }

    let benign_owner =
        env.install_vector("demo.benign", "0.0.1", BENIGN_PKG, BENIGN_SHA, &BENIGN_SIG);
    let inst = env.center.installation(KEY, &benign_owner).unwrap();
    let (lease, mut session) = issue_notification_cmd(&env.center, &benign_owner, win, 99);
    let pending = env
        .center
        .submit_script_command(
            &lease,
            &mut session,
            inst,
            "demo.benign",
            None,
            Limits::default(),
        )
        .unwrap();
    env.center
        .edit(|_, sessions| sessions.push(session))
        .unwrap();
    let effects = env
        .center
        .finish_script_command(KEY, &lease, pending.recv_blocking().unwrap())
        .unwrap();
    assert_eq!(effects.toasts, vec!["still-alive"]);
    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn script_viewer_package_receives_viewer_tag_in_plugin_center() {
    let mut env = SignedScriptEnv::new();
    let owner = env.install_vector_with_key(
        SCRIPT_VIEWER_PUBLIC_KEY,
        "demo.script-viewer",
        "0.0.1",
        SCRIPT_VIEWER_PKG,
        SCRIPT_VIEWER_SHA,
        &SCRIPT_VIEWER_SIG,
    );
    let ok = env
        .center
        .inspect(|index, _| {
            let m = index.get(&owner).unwrap();
            m.entry.as_deref() == Some("plugin.js")
                && m.supports_viewer()
                && iris_plugin_host::manifest::supports_viewer(m)
        })
        .unwrap();
    assert!(ok);
    for (filters, pref) in [
        (Filters::default(), Some(&owner)),
        (
            Filters {
                tag: Tag::Viewer,
                ..Filters::default()
            },
            None,
        ),
    ] {
        let snap = env.center.snapshot(ProfileMode::Normal, filters, pref);
        assert!(
            snap.items
                .iter()
                .any(|e| e.owner.id() == "demo.script-viewer" && e.tags.contains(&Tag::Viewer))
        );
    }
    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn signed_toggle_control_mounts_and_dispatches_through_live_semantic_control_set() {
    let mut env = SignedScriptEnv::new();
    let owner = env.install_vector_with_key(
        EXTRA_TEST_PUBLIC_KEY,
        "demo.toggle-panel",
        "0.0.1",
        TOGGLE_PANEL_PKG,
        TOGGLE_PANEL_SHA,
        &TOGGLE_PANEL_SIG,
    );
    let mut legacy = ctrl(
        "toggle.loop",
        "循环播放",
        "checkbox",
        ControlAction::None,
        None,
    );
    legacy.value = Some("false".into());
    assert_eq!(
        SemanticControlDescriptor::from_script_control(&legacy, None).err(),
        Some(ControlError::InvalidRole)
    );

    let win = env.center.allocate_window_id();
    let caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease = issue_panel_lease(&mut env.center, &owner, win, 1, 1, &caps);
    let render1 = render_panel_blocking(&mut env.center, &lease, "demo.toggle-panel");
    let raw = &render1.output.controls[0];
    assert_eq!(
        (
            render1.output.controls.len(),
            raw.id.as_str(),
            raw.role.as_str(),
            raw.label.as_str(),
            raw.value.as_deref()
        ),
        (1, "toggle.loop", "toggle", "循环播放", Some("false"))
    );

    let (mut control_set, actions) = mount_sidebar(win, 1, &render1.output);
    let desc = control_set.get("toggle.loop").unwrap();
    assert_eq!(
        (
            desc.kind,
            desc.role(),
            desc.is_interactive(),
            desc.value.as_deref()
        ),
        (ControlKind::Toggle, Role::Button, true, Some("false"))
    );
    assert_eq!(
        control_set.dispatch(win, 1, "toggle.loop", &[]).err(),
        Some(ControlError::PermissionDenied)
    );
    let granted = env.center.granted_capabilities(KEY, &lease);
    assert_eq!(
        control_set
            .dispatch(win, 1, "toggle.loop", &granted)
            .unwrap()
            .kind,
        ControlKind::Toggle
    );

    let cb = find_callback(&actions, "toggle.loop");
    let effects = invoke_callback_blocking(&mut env.center, &lease, &render1.session_token, cb);
    assert_eq!(effects.toasts, vec!["已开启循环"]);

    let render2 = render_panel_blocking(&mut env.center, &lease, "demo.toggle-panel");
    assert_eq!(
        (
            render2.output.controls[0].role.as_str(),
            render2.output.controls[0].value.as_deref()
        ),
        ("toggle", Some("true"))
    );
    let (remounted, _) = mount_sidebar(win, 2, &render2.output);
    assert_eq!(
        remounted.get("toggle.loop").unwrap().value.as_deref(),
        Some("true")
    );

    control_set.close_window();
    for tok in [&render1.session_token, &render2.session_token] {
        env.center.close_script_session(tok);
    }
    env.center.close_window(win);
    assert_eq!(
        control_set.dispatch(win, 1, "toggle.loop", &granted).err(),
        Some(ControlError::StaleWindow)
    );
    assert_cb_rejected(&mut env.center, &lease, &render1.session_token, cb);
    env.center.take_runner().shutdown().unwrap();
}

#[derive(serde::Deserialize)]
struct ExternalApprovalSpec {
    plugin_id: String,
    version: String,
    repository: String,
    archive: String,
    sha256_hex: String,
    public_key_hex: String,
    release_dir: String,
}

fn decode_hex_fixed<const N: usize>(hex: &str) -> [u8; N] {
    assert_eq!(hex.len(), N * 2, "invalid hex length");
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
}

fn approve_external(trust: &LocalTrust, root: &Path, spec: &ExternalApprovalSpec) -> PathBuf {
    let release_dir = root.join(&spec.release_dir);
    let now = SystemTime::now();
    trust
        .approve_local(
            LocalApproval {
                public_key: decode_hex_fixed::<32>(&spec.public_key_hex),
                repository: spec.repository.clone(),
                plugin_id: spec.plugin_id.clone(),
                version: spec.version.clone(),
                sha256: decode_hex_fixed::<32>(&spec.sha256_hex),
                host_version: env!("CARGO_PKG_VERSION").into(),
                approved_at: now - Duration::from_secs(60),
                valid_until: now + Duration::from_secs(3600),
                allow_rollback: false,
            },
            &release_dir,
        )
        .unwrap();
    release_dir.join(&spec.archive)
}

#[test]
#[ignore = "invoked by scripts/probe_batch3_plugins.py with external signed .irisplugin archives"]
fn probe_batch3_external_signed_scripts() {
    #[derive(serde::Deserialize)]
    struct ScriptProbeSpec {
        counter: ExternalApprovalSpec,
        tsx_panel: ExternalApprovalSpec,
        hostile: ExternalApprovalSpec,
    }

    let probe_dir = PathBuf::from(std::env::var_os("IRIS_BATCH3_PROBE_DIR").unwrap())
        .canonicalize()
        .unwrap();
    let spec: ScriptProbeSpec =
        serde_json::from_slice(&fs::read(probe_dir.join("scripts_probe.json")).unwrap()).unwrap();

    let temp = tempfile::tempdir().unwrap();
    let profile_root = temp.path().canonicalize().unwrap();
    fs::create_dir(profile_root.join("plugins")).unwrap();
    let store = InstallStore::open(&profile_root.join("plugins"), ProfileMode::Normal).unwrap();

    let counter_raw = probe_dir
        .join(&spec.counter.release_dir)
        .join(&spec.counter.archive);
    assert_eq!(
        store.review(&counter_raw, &LocalTrust::default()).err(),
        Some(InstallError::Untrusted)
    );

    let trust = LocalTrust::default();
    let paths = [&spec.counter, &spec.tsx_panel, &spec.hostile]
        .map(|s| approve_external(&trust, &probe_dir, s));
    let tampered = write_tampered(
        &profile_root,
        "tampered.irisplugin",
        &fs::read(&paths[0]).unwrap(),
        0xff,
    );
    assert!(store.review(&tampered, &trust).is_err());
    for p in &paths {
        store
            .install(store.review(p, &trust).unwrap(), &trust)
            .unwrap();
    }

    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &profile_root);
    let [counter_owner, tsx_owner, hostile_owner] = [
        &spec.counter.plugin_id,
        &spec.tsx_panel.plugin_id,
        &spec.hostile.plugin_id,
    ]
    .map(|id| find_owner(&center, id));

    let (win_a, win_b) = (center.allocate_window_id(), center.allocate_window_id());
    let counter_caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease_a = issue_panel_lease(&mut center, &counter_owner, win_a, 1, 1, &counter_caps);
    let lease_b = issue_panel_lease(&mut center, &counter_owner, win_b, 2, 1, &counter_caps);
    let tsx_lease = issue_panel_lease(
        &mut center,
        &tsx_owner,
        win_a,
        3,
        1,
        &[Capability::UiSidebar],
    );

    let (r_a, _) = step_counter(&mut center, win_a, 1, &lease_a, &spec.counter.plugin_id, 0);
    let _ = step_counter(&mut center, win_b, 1, &lease_b, &spec.counter.plugin_id, 0);
    let r_tsx = render_panel_blocking(&mut center, &tsx_lease, &spec.tsx_panel.plugin_id);
    let ((set_a, _), (set_tsx, _)) = (
        mount_sidebar(win_a, 1, &r_a.output),
        mount_sidebar(win_a, 2, &r_tsx.output),
    );

    let config_btn = SemanticControlDescriptor::new(
        "mark",
        "标记片段",
        ControlSource::Declarative,
        Some(Capability::Annotations),
    );
    let (tsx_btn, js_btn) = (
        set_tsx.get("mark").unwrap(),
        set_a.get("counter.increment").unwrap(),
    );
    assert_eq!(
        (
            config_btn.role(),
            tsx_btn.role(),
            js_btn.role(),
            &tsx_btn.label
        ),
        (Role::Button, Role::Button, Role::Button, &config_btn.label)
    );
    assert_eq!(
        set_tsx
            .dispatch(
                win_a,
                2,
                "mark",
                &center.granted_capabilities(KEY, &tsx_lease)
            )
            .err(),
        Some(ControlError::PermissionDenied)
    );

    let (r_a2, _) = step_counter(&mut center, win_a, 3, &lease_a, &spec.counter.plugin_id, 1);

    center.advance_media_load(win_a, 2);
    center.close_script_session(&r_a2.session_token);
    center.release_activation(&lease_a.id);
    let lease_a_reopen = issue_panel_lease(&mut center, &counter_owner, win_a, 4, 2, &counter_caps);
    let (r_a3, cb_a3) = step_counter(
        &mut center,
        win_a,
        4,
        &lease_a_reopen,
        &spec.counter.plugin_id,
        0,
    );

    center.close_script_session(&r_a3.session_token);
    center.release_activation(&lease_a_reopen.id);
    center.close_window(win_a);
    assert_cb_rejected(&mut center, &lease_a_reopen, &r_a3.session_token, cb_a3);
    assert_eq!(
        render_panel_blocking(&mut center, &lease_b, &spec.counter.plugin_id)
            .output
            .controls[0]
            .label,
        "Count: 1"
    );

    let hostile_inst = center.installation(KEY, &hostile_owner).unwrap();
    let (h_lease, mut h_session) = issue_notification_cmd(&center, &hostile_owner, win_b, 9);
    let h_err = center
        .submit_script_command(
            &h_lease,
            &mut h_session,
            hostile_inst,
            &spec.hostile.plugin_id,
            None,
            Limits::default(),
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(h_err.is_sandbox_trap());
    center.take_runner().shutdown().unwrap();
}

#[test]
#[ignore = "invoked by scripts/probe_batch3_plugins.py with external signed PDF viewer .irisplugin archives"]
fn probe_batch3_external_signed_pdf_viewer() {
    use crate::platform::pdf::{
        ApprovedPdfHost, PdfEngine, fixture as pdf_fixture, stage_test_worker,
    };
    use iris_app::{
        document::{DocumentView, PageTarget, PageText},
        resources::{ReadPurpose, ReadSource, ResourceId},
    };
    use iris_plugin_host::catalog::viewers::Directory;

    #[derive(serde::Deserialize)]
    struct PdfProbeSpec {
        v1: ExternalApprovalSpec,
        v2: ExternalApprovalSpec,
    }

    let probe_dir = PathBuf::from(std::env::var_os("IRIS_BATCH3_PROBE_DIR").unwrap())
        .canonicalize()
        .unwrap();
    let spec: PdfProbeSpec =
        serde_json::from_slice(&fs::read(probe_dir.join("pdf_probe.json")).unwrap()).unwrap();

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("plugins")).unwrap();

    let pdf80 = pdf_fixture::sample(80);
    let (local_pdf, extensionless) = (root.join("manual.pdf"), root.join("opaque-pdf"));
    fs::write(&local_pdf, &pdf80).unwrap();
    fs::write(&extensionless, &pdf80).unwrap();

    let stage = root.join("pdf-stage");
    fs::create_dir(&stage).unwrap();
    let installed_host = stage_test_worker(&stage).expect("iris-pdf-worker binary must be built");
    let engine =
        PdfEngine::from(std::sync::Arc::new(installed_host) as std::sync::Arc<dyn ApprovedPdfHost>);

    assert!(!PdfEngine::default().available());
    let store = InstallStore::open(&root.join("plugins"), ProfileMode::Normal).unwrap();
    let v1_raw = probe_dir.join(&spec.v1.release_dir).join(&spec.v1.archive);
    assert_eq!(
        store.review(&v1_raw, &LocalTrust::default()).err(),
        Some(InstallError::Untrusted)
    );

    let trust = LocalTrust::default();
    let v1_path = approve_external(&trust, &probe_dir, &spec.v1);
    let tampered = write_tampered(
        &root,
        "tampered-pdf.irisplugin",
        &fs::read(&v1_path).unwrap(),
        0x01,
    );
    assert!(store.review(&tampered, &trust).is_err());

    store
        .install(store.review(&v1_path, &trust).unwrap(), &trust)
        .unwrap();
    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
    scan(&mut center, &root);

    let open_and_render =
        |center: &mut PluginCenter, bytes: &[u8], window: u64, ext: Option<&str>| {
            let res_id = ResourceId {
                profile: KEY.0,
                account: 0,
                source: 55,
                object: window,
                revision: 1,
                representation: 1,
            };
            let source = ReadSource::from_bytes(res_id, std::sync::Arc::from(bytes)).no_store();
            let view = center.reserve_viewer(KEY).unwrap();
            let expires = Instant::now() + Duration::from_secs(60);
            let directory =
                Directory::new(Scope::normal(KEY.0, window, view, 0), [res_id]).unwrap();
            let input = directory.open(res_id, bytes.len() as u64, expires).unwrap();
            let offer = center
                .inspect(|index, _| input.offers(index))
                .unwrap()
                .into_iter()
                .find(|o| o.viewer().is_some_and(|s| s.matches(None, b"%PDF-")))
                .unwrap();
            let reader_bytes = bytes.to_vec();
            let (lease, pending) = center
                .start_viewer(
                    KEY,
                    &offer,
                    &input,
                    ext.map(str::to_owned),
                    None,
                    move |offset, len| {
                        let s = offset as usize;
                        Ok(reader_bytes[s..s + len].to_vec())
                    },
                )
                .unwrap();
            let result = center
                .finish_viewer(
                    KEY,
                    &lease,
                    &offer,
                    &input,
                    futures::executor::block_on(pending.recv()).unwrap(),
                )
                .unwrap();
            assert!(matches!(
                result,
                iris_plugin_host::runner::ViewerResult::Display { .. }
            ));
            let pdf_lease = center.take_pdf_lease(KEY, &lease, &offer).unwrap();
            let cancel = CancelToken::new();
            source.revoke_with(&cancel).unwrap();
            let grant = || {
                source
                    .grant(ReadPurpose::Open, 0..bytes.len() as u64, expires)
                    .unwrap()
            };
            let (mut left, mut right) = (
                DocumentView::open(grant()).unwrap(),
                DocumentView::open(grant()).unwrap(),
            );
            let show = |view: &mut DocumentView, num: u32| {
                let req = view.request(PageTarget::Number(num)).unwrap();
                let res = engine.render(&req);
                view.commit(req.finish(res)).unwrap();
            };
            show(&mut left, 3);
            show(&mut right, 80);
            for (p, num) in [(left.page().unwrap(), 3), (right.page().unwrap(), 80)] {
                assert_eq!((p.page, p.count, p.width, p.height), (num, 80, 2048, 1024));
                assert_eq!(p.text, PageText::Extracted(format!("Page {num}")));
            }
            show(&mut left, 2);
            assert_eq!(
                (left.page().unwrap().width, left.page().unwrap().height),
                (1024, 2048)
            );
            (pdf_lease, cancel)
        };

    let (lease_local, _) =
        open_and_render(&mut center, &fs::read(&local_pdf).unwrap(), 10, Some("pdf"));
    let (lease_extless, _) =
        open_and_render(&mut center, &fs::read(&extensionless).unwrap(), 11, None);
    let (lease_webdav, _) = open_and_render(&mut center, &pdf80, 12, Some("pdf"));
    for l in [&lease_local, &lease_extless, &lease_webdav] {
        assert!(center.viewer_lease_current(l));
    }

    let sel_v1 = store.selected(&spec.v1.plugin_id).unwrap().unwrap();
    let snap = center.snapshot(
        ProfileMode::Normal,
        Filters::default(),
        Some(&lease_local.owner),
    );
    assert!(center.apply(ProfileMode::Normal, &snap, Change::Disable));
    assert!(
        !center.viewer_lease_current(&lease_local) && !center.viewer_lease_current(&lease_webdav)
    );
    store.set_suspended(&sel_v1, true).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        center.inspect(|index, _| index.declarations().len()),
        Some(0)
    );

    store
        .set_suspended(&store.selected(&spec.v1.plugin_id).unwrap().unwrap(), false)
        .unwrap();
    scan(&mut center, &root);
    let (lease_reenabled, _) = open_and_render(&mut center, &pdf80, 13, Some("pdf"));
    assert!(center.viewer_lease_current(&lease_reenabled));

    let retire_active = |center: &mut PluginCenter,
                         lease: &crate::ui::PluginLease,
                         revoke: bool| {
        let s = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&lease.owner));
        let sel = center.selected_release(KEY, &s).unwrap();
        let (st, _) = center.installer(KEY, &s).unwrap();
        assert!(
            center.retire_selection(KEY, &s, &sel, revoke) && !center.viewer_lease_current(lease)
        );
        (sel, st.unwrap())
    };
    let (sel_active, center_store) = retire_active(&mut center, &lease_reenabled, false);
    center_store.uninstall(&sel_active).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        center.inspect(|index, _| index.declarations().len()),
        Some(0)
    );
    assert_eq!(fs::read(&local_pdf).unwrap(), pdf80);

    store
        .install(store.review(&v1_path, &trust).unwrap(), &trust)
        .unwrap();
    scan(&mut center, &root);
    let (lease_reinstalled, _) = open_and_render(&mut center, &pdf80, 14, Some("pdf"));
    assert!(center.viewer_lease_current(&lease_reinstalled));

    let _ = retire_active(&mut center, &lease_reinstalled, true);
    trust.persist_revocations(&store).unwrap();
    assert_eq!(
        trust.verify(&spec.v1.plugin_id, &spec.v1.version).err(),
        Some(InstallError::Revoked)
    );

    let restarted_trust = LocalTrust::default();
    restarted_trust
        .restore_from_profile_dir(&root.join("plugins"))
        .unwrap();
    assert_eq!(
        restarted_trust
            .verify(&spec.v1.plugin_id, &spec.v1.version)
            .err(),
        Some(InstallError::Revoked)
    );
    assert_eq!(
        store.review(&v1_path, &restarted_trust).err(),
        Some(InstallError::Revoked)
    );

    let v2_path = approve_external(&restarted_trust, &probe_dir, &spec.v2);
    store
        .install(
            store.review(&v2_path, &restarted_trust).unwrap(),
            &restarted_trust,
        )
        .unwrap();
    let mut center_v2 = PluginCenter::with_trust(ProfileMode::Normal, restarted_trust);
    scan(&mut center_v2, &root);
    let (lease_v2, _) = open_and_render(&mut center_v2, &pdf80, 15, Some("pdf"));
    assert!(center_v2.viewer_lease_current(&lease_v2));

    center.take_runner().shutdown().unwrap();
    center_v2.take_runner().shutdown().unwrap();
}

#[test]
fn script_panel_projection_reconciles_in_place_and_bumps_generation_on_schema_change() {
    let out = |controls| PanelOutput {
        title: Some("Panel".into()),
        layout: vec![],
        controls,
    };
    let status = |s| ctrl("status", s, "text", ControlAction::None, Some("live"));
    let btn = |id, lbl, cb| {
        ctrl(
            id,
            lbl,
            "button",
            ControlAction::Callback(CallbackId(cb)),
            None,
        )
    };
    let minted = std::cell::Cell::new(0usize);
    let mk_focus = |_: usize| {
        minted.set(minted.get() + 1);
        None
    };
    let out1 = out(vec![status("Count: 1"), btn("act-1", "Run", 10)]);
    let mut proj =
        ScriptPanelProjection::mount(7, 1, Capability::UiSidebar, &out1, mk_focus).unwrap();
    assert_eq!(minted.get(), 1);
    assert_eq!(
        (proj.controls_len(), proj.control_set.mount_generation()),
        (2, 1)
    );
    assert_eq!(
        proj.render_pair(0, false).1.a11y_id.as_ref(),
        "script-control-status"
    );
    assert!(!proj.render_pair(1, false).0.disabled && proj.render_pair(1, true).0.disabled);
    assert_eq!(
        proj.action_for("act-1"),
        Some(&ControlAction::Callback(CallbackId(10)))
    );

    let out2 = out(vec![status("Count: 2"), btn("act-1", "Run", 11)]);
    assert!(
        !proj
            .reconcile(2, Capability::UiSidebar, &out2, mk_focus)
            .unwrap()
    );
    assert_eq!(minted.get(), 1);
    assert_eq!(proj.control_set.get("status").unwrap().label, "Count: 2");
    assert_eq!(
        (
            proj.control_set.mount_generation(),
            proj.render_pair(0, false).1.label.as_ref()
        ),
        (1, "Count: 2")
    );
    assert_eq!(
        proj.action_for("act-1"),
        Some(&ControlAction::Callback(CallbackId(11)))
    );

    let out3 = out(vec![
        status("Count: 3"),
        btn("act-1", "Run Again", 12),
        btn("act-2", "Extra", 13),
    ]);
    assert!(
        proj.reconcile(2, Capability::UiSidebar, &out3, mk_focus)
            .unwrap()
    );
    assert_eq!(minted.get(), 3);
    assert_eq!(proj.control_set.get("status").unwrap().label, "Count: 3");
    assert_eq!(proj.control_set.get("act-1").unwrap().label, "Run Again");
    assert_eq!(
        (proj.control_set.mount_generation(), proj.controls_len()),
        (2, 3)
    );
    assert_eq!(proj.render_pair(1, false).1.label.as_ref(), "Run Again");
    assert_eq!(
        proj.action_for("act-2"),
        Some(&ControlAction::Callback(CallbackId(13)))
    );
}

#[test]
#[ignore = "benchmark"]
fn bench_hotspot_script_panel() {
    use std::hint::black_box;
    let n = 1500usize;
    let make_output = |tick: u64| {
        let mut controls = Vec::with_capacity(n);
        controls.push(ctrl(
            "status-0",
            &format!("Count: {tick}"),
            "text",
            ControlAction::None,
            Some("Live counter"),
        ));
        for i in 1..n {
            let role = if i % 3 == 0 { "toggle" } else { "button" };
            controls.push(ScriptControlDescriptor {
                id: format!("ctrl-{i:04}"),
                label: format!("动作按钮 {i}"),
                role: role.into(),
                action: ControlAction::Callback(CallbackId(tick * 10_000 + i as u64)),
                value: (role == "toggle").then(|| if i % 2 == 0 { "true" } else { "false" }.into()),
                description: Some("说明文本".into()),
                disabled: false,
            });
        }
        PanelOutput {
            title: Some("Benchmark Panel".into()),
            layout: vec![],
            controls,
        }
    };
    let out0 = make_output(0);
    let projection =
        ScriptPanelProjection::mount(1, 1, Capability::UiSidebar, &out0, |_| None).unwrap();
    let targets: Vec<String> = (1..n).map(|i| format!("ctrl-{i:04}")).collect();
    let median = |mut f: Box<dyn FnMut() -> std::time::Duration>| {
        let mut s: Vec<_> = (0..6)
            .filter_map(|r| {
                let d = f();
                (r > 0).then_some(d)
            })
            .collect();
        s.sort();
        s[2]
    };
    let frame_ms = median(Box::new(|| {
        let t0 = Instant::now();
        let mut acc = 0usize;
        for frame in 0..200usize {
            let busy = frame % 2 == 1;
            for idx in 0..projection.controls_len() {
                let (d, p) = projection.render_pair(idx, busy);
                acc ^= black_box(if d.kind == ControlKind::Text {
                    p.a11y_id.len()
                } else {
                    p.a11y_id.len()
                        ^ p.id.len()
                        ^ d.id.len()
                        ^ p.label.len()
                        ^ std::mem::size_of_val(&p.action)
                });
            }
        }
        for target in &targets {
            if let Some(act) = projection.action_for(target) {
                acc ^= black_box(std::mem::size_of_val(act));
            }
        }
        black_box(acc);
        t0.elapsed()
    }));
    let outputs: Vec<PanelOutput> = (1..=50).map(make_output).collect();
    let reconcile_ms = median(Box::new(|| {
        let mut proj =
            ScriptPanelProjection::mount(1, 1, Capability::UiSidebar, &out0, |_| None).unwrap();
        let t0 = Instant::now();
        let mut acc = 0usize;
        for (idx, out) in outputs.iter().enumerate() {
            proj.reconcile((idx + 2) as u64, Capability::UiSidebar, out, |_| None)
                .unwrap();
            let focused = proj
                .action_for("ctrl-0750")
                .map_or(0, std::mem::size_of_val);
            acc ^= black_box(proj.controls_len() ^ focused);
        }
        black_box(acc);
        t0.elapsed()
    }));
    println!(
        "[BENCH AFTER] script_panel_200_frames_1500_ctrls = {frame_ms:?}, script_panel_50_rerenders_1500_ctrls = {reconcile_ms:?}"
    );
}

#[test]
fn per_item_permission_revoke_clears_media_state_and_prevents_regrant_leak() {
    let mut env = SignedScriptEnv::new();
    let owner = env.install_vector(
        "demo.counter",
        "0.0.1",
        COUNTER_PKG,
        COUNTER_SHA,
        &COUNTER_SIG,
    );
    let (win_a, win_b) = (
        env.center.allocate_window_id(),
        env.center.allocate_window_id(),
    );
    let panel_caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let key_a = iris_plugin_host::script::MediaStateKey::new(win_a, 1);
    let key_b = iris_plugin_host::script::MediaStateKey::new(win_b, 1);

    // 1. Change::Revoke(Capability::ReadState) must clear MediaStateStore so re-grant starts clean.
    let lease_a = issue_panel_lease(&mut env.center, &owner, win_a, 10, 1, &panel_caps);
    let _ = step_counter(&mut env.center, win_a, 1, &lease_a, "demo.counter", 0);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        Some(serde_json::json!(1))
    );

    let snap = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(env.center.apply(
        ProfileMode::Normal,
        &snap,
        Change::Revoke(Capability::ReadState)
    ));
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        None,
        "Change::Revoke(ReadState) must clear MediaStateStore"
    );
    assert!(!env.center.lease_active(KEY, &lease_a));

    let regranted = issue_panel_lease(&mut env.center, &owner, win_a, 11, 1, &panel_caps);
    let (re_render, _) = step_counter(&mut env.center, win_a, 2, &regranted, "demo.counter", 0);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        Some(serde_json::json!(1))
    );

    // 2. revoke_plugin_permission(UiSidebar) also clears MediaStateStore and invalidates the lease.
    assert!(env.center.revoke_plugin_permission(
        ProfileMode::Normal,
        "demo.counter",
        Capability::UiSidebar
    ));
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        None,
        "revoke_plugin_permission(UiSidebar) must clear MediaStateStore"
    );
    env.center.close_script_session(&re_render.session_token);
    env.center.release_activation(&regranted.id);

    // 3. Normal control & close_script_session isolation across sibling windows.
    let lease_a2 = issue_panel_lease(&mut env.center, &owner, win_a, 12, 1, &panel_caps);
    let lease_b = issue_panel_lease(&mut env.center, &owner, win_b, 13, 1, &panel_caps);
    let (render_a2, _) = step_counter(&mut env.center, win_a, 3, &lease_a2, "demo.counter", 0);
    let _ = step_counter(&mut env.center, win_b, 1, &lease_b, "demo.counter", 0);

    env.center.close_script_session(&render_a2.session_token);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        None,
        "closing window A session must clear window A media state"
    );
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_b, "clicks"),
        Some(serde_json::json!(1)),
        "sibling window B media state must remain intact"
    );

    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn script_phase_and_load_retirement_reclaim_failed_and_stopped_media() {
    // Counterexample: Phase::Failed (playback failure or WebDAV stop/revocation) and
    // Phase::Closed must disallow script panel mounting/activation.
    assert!(!script_phase_allowed(Phase::Failed));
    assert!(!script_phase_allowed(Phase::Closed));
    // Normal controls: active/empty/ended phases remain eligible.
    for allowed in [
        Phase::Empty,
        Phase::Opening,
        Phase::Playing,
        Phase::Paused,
        Phase::Ended,
    ] {
        assert!(script_phase_allowed(allowed), "{allowed:?} must be allowed");
    }

    // Load-generation retirement reclaims target window's MediaStateStore, token, and lease
    // while keeping sibling window isolated.
    let mut env = SignedScriptEnv::new();
    let owner = env.install_vector(
        "demo.counter",
        "0.0.1",
        COUNTER_PKG,
        COUNTER_SHA,
        &COUNTER_SIG,
    );
    let (win_a, win_b) = (
        env.center.allocate_window_id(),
        env.center.allocate_window_id(),
    );
    let caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease_a = issue_panel_lease(&mut env.center, &owner, win_a, 20, 1, &caps);
    let lease_b = issue_panel_lease(&mut env.center, &owner, win_b, 21, 1, &caps);
    let (render_a, cb_a) = step_counter(&mut env.center, win_a, 1, &lease_a, "demo.counter", 0);
    let _ = step_counter(&mut env.center, win_b, 1, &lease_b, "demo.counter", 0);

    let key_a1 = iris_plugin_host::script::MediaStateKey::new(win_a, 1);
    let key_b1 = iris_plugin_host::script::MediaStateKey::new(win_b, 1);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a1, "clicks"),
        Some(serde_json::json!(1))
    );

    // Mirrors Desktop::advance_script_media_load -> check_script_panels -> release_panel.
    env.center.advance_media_load(win_a, 2);
    env.center.close_script_session(&render_a.session_token);
    assert!(env.center.release_activation(&lease_a.id));

    assert!(!render_a.session_token.is_live());
    assert!(!env.center.lease_active(KEY, &lease_a));
    assert_cb_rejected(&mut env.center, &lease_a, &render_a.session_token, cb_a);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a1, "clicks"),
        None
    );
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_b1, "clicks"),
        Some(serde_json::json!(1))
    );

    // Reopening media (load_gen = 2) starts cleanly at Count: 0.
    let lease_a2 = issue_panel_lease(&mut env.center, &owner, win_a, 22, 2, &caps);
    let _ = step_counter(&mut env.center, win_a, 2, &lease_a2, "demo.counter", 0);

    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn script_panel_trap_expiry_and_timeout_or_internal_fault_reclaim_panel_lease_and_media_state() {
    use super::{PanelErrorAction, classify_script_panel_error};
    use iris_plugin_host::{
        runner::ErrorCode,
        script::{MediaStateKey, ScriptError, ScriptRuntimeError},
    };

    // IR-078: Host(Timeout | Internal) and non-live token errors MUST close panel & release lease.
    for (err, live) in [
        (ScriptRuntimeError::Host(ErrorCode::Timeout), false),
        (ScriptRuntimeError::Host(ErrorCode::Timeout), true),
        (ScriptRuntimeError::Host(ErrorCode::Internal), false),
        (ScriptRuntimeError::Host(ErrorCode::Internal), true),
        (
            ScriptRuntimeError::Script(ScriptError::Runtime {
                message: "boom".into(),
                span: None,
            }),
            false,
        ),
        (
            ScriptRuntimeError::Script(ScriptError::StepLimitExceeded { limit: 100 }),
            false,
        ),
    ] {
        assert!(
            matches!(
                classify_script_panel_error(&err, live),
                PanelErrorAction::CloseWithNotice(_)
            ),
            "fatal/non-live panel error must close panel & reclaim lease: err={err:?} live={live}"
        );
    }
    assert_eq!(
        classify_script_panel_error(&ScriptRuntimeError::Host(ErrorCode::StaleHandle), false),
        PanelErrorAction::CloseQuietly
    );
    // Normal control: PermissionDenied / recoverable error on live panel keeps panel with toast.
    assert!(matches!(
        classify_script_panel_error(&ScriptRuntimeError::Host(ErrorCode::Denied), true),
        PanelErrorAction::KeepWithToast(_)
    ));

    // IR-069: Retiring a script panel via close_script_session + release_activation (as triggered
    // by sandbox trap, lease expiry, manual close, or Host(Timeout | Internal) fault) clears
    // MediaStateStore for (plugin_id, window_id, load_gen) without disturbing sibling windows,
    // so re-enabling on the SAME media starts cleanly at Count: 0.
    let mut env = SignedScriptEnv::new();
    let owner = env.install_vector(
        "demo.counter",
        "0.0.1",
        COUNTER_PKG,
        COUNTER_SHA,
        &COUNTER_SIG,
    );
    let (win_a, win_b) = (
        env.center.allocate_window_id(),
        env.center.allocate_window_id(),
    );
    let caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease_a = issue_panel_lease(&mut env.center, &owner, win_a, 30, 1, &caps);
    let lease_b = issue_panel_lease(&mut env.center, &owner, win_b, 31, 1, &caps);
    let (render_a, cb_a) = step_counter(&mut env.center, win_a, 1, &lease_a, "demo.counter", 0);
    let _ = step_counter(&mut env.center, win_b, 1, &lease_b, "demo.counter", 0);

    let key_a = MediaStateKey::new(win_a, 1);
    let key_b = MediaStateKey::new(win_b, 1);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        Some(serde_json::json!(1))
    );
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_b, "clicks"),
        Some(serde_json::json!(1))
    );

    // Simulate panel retirement on trap / lease expiry / Host(Timeout | Internal):
    // Desktop::close_panel -> release_panel -> reject_script_mount.
    env.center.close_script_session(&render_a.session_token);
    assert!(env.center.release_activation(&lease_a.id));
    assert!(!render_a.session_token.is_live());
    assert!(!env.center.lease_active(KEY, &lease_a));
    assert_cb_rejected(&mut env.center, &lease_a, &render_a.session_token, cb_a);
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_a, "clicks"),
        None,
        "retired panel must clear its (plugin, window, load_gen) MediaStateStore"
    );
    assert_eq!(
        env.center
            .media_state()
            .get("demo.counter", key_b, "clicks"),
        Some(serde_json::json!(1)),
        "sibling window MediaStateStore must remain isolated"
    );

    // Re-enabling demo.counter on the SAME (win_a, load_gen = 1) media must start fresh at Count: 0.
    let lease_a_re = issue_panel_lease(&mut env.center, &owner, win_a, 32, 1, &caps);
    let _ = step_counter(&mut env.center, win_a, 1, &lease_a_re, "demo.counter", 0);

    env.center.take_runner().shutdown().unwrap();
}
