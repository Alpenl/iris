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
use iris_base::text::hex_encode;
use iris_plugin_host::{
    ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    grants::Scope,
    install::{InstallError, InstallStore, ReleaseVerifier},
    manifest::Registration,
    script::ControlDescriptor as ScriptControlDescriptor,
};
use sample::*;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const KEY: (u64, u64) = (17, 23);

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn scan(center: &mut PluginCenter, root: &Path) {
    let req = center.scan_request(KEY).unwrap();
    let scan = req.open(root).unwrap().read(&CancelToken::new()).unwrap();
    center.reconcile(scan);
}

struct SignedScriptEnv {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: InstallStore,
    trust: LocalTrust,
    center: PluginCenter,
}

impl SignedScriptEnv {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("plugins")).unwrap();
        fs::create_dir(root.join("release")).unwrap();
        let trust = LocalTrust::default();
        let store = InstallStore::open(&root.join("plugins"), ProfileMode::Normal).unwrap();
        let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        scan(&mut center, &root);
        Self {
            _dir: dir,
            root,
            store,
            trust,
            center,
        }
    }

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

    fn install_vector_with_key(
        &mut self,
        public_key: [u8; 32],
        id: &str,
        version: &str,
        archive: &[u8],
        sha256: [u8; 32],
        sig: &[u8; 64],
    ) -> Registration {
        let release_dir = self.root.join("release").join(format!("{id}-{version}"));
        fs::create_dir_all(&release_dir).unwrap();
        let archive_name = format!("{id}-v{version}.irisplugin");
        let archive_path = release_dir.join(&archive_name);
        fs::write(&archive_path, archive).unwrap();

        let sums = format!("{}  {archive_name}\n", hex_encode(&sha256)).into_bytes();
        fs::write(release_dir.join("SHA256SUMS"), &sums).unwrap();
        fs::write(release_dir.join("SHA256SUMS.sig"), sig).unwrap();

        let now = SystemTime::now();
        self.trust
            .approve_local(
                LocalApproval {
                    public_key,
                    repository: format!("test/{}", id.replace('.', "-")),
                    plugin_id: id.to_owned(),
                    version: version.to_owned(),
                    sha256,
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now - Duration::from_secs(60),
                    valid_until: now + Duration::from_secs(3600),
                    allow_rollback: false,
                },
                &release_dir,
            )
            .unwrap();

        let review = self.store.review(&archive_path, &self.trust).unwrap();
        self.store.install(review, &self.trust).unwrap();
        scan(&mut self.center, &self.root);

        let snap = self
            .center
            .snapshot(ProfileMode::Normal, Filters::default(), None);
        snap.items
            .iter()
            .find(|item| item.owner.id() == id)
            .and_then(|item| item.owner.registration())
            .expect("installed plugin registered")
            .clone()
    }
}

fn render_panel_blocking(
    center: &mut PluginCenter,
    lease: &Lease,
    panel_id: &str,
) -> ScriptPanelRender {
    let pending = center
        .submit_script_panel_rerender(KEY, lease, panel_id, Limits::default())
        .unwrap();
    let ready = pending.recv_blocking().unwrap();
    center.finish_script_panel(KEY, lease, ready).unwrap()
}

fn invoke_callback_blocking(
    center: &mut PluginCenter,
    lease: &Lease,
    token: &ScriptSessionToken,
    callback_id: iris_plugin_host::script::CallbackId,
) -> ScriptEffects {
    let pending = center
        .submit_script_callback(KEY, lease, token, callback_id, Limits::default())
        .unwrap();
    let ready = pending.recv_blocking().unwrap();
    center.finish_script_callback(KEY, lease, ready).unwrap()
}

#[test]
fn unified_semantic_control_gate_config_js_and_compiled_tsx_share_role_validation_and_staleness() {
    let declarative = SemanticControlDescriptor::new(
        "workspace-mark",
        "标记片段",
        ControlSource::Declarative,
        Some(Capability::Annotations),
    );
    let js_script = SemanticControlDescriptor::from_script_control(
        &ScriptControlDescriptor {
            id: "js-mark".into(),
            label: "标记片段".into(),
            role: "button".into(),
            action: ControlAction::Command("bookmark.add".into()),
            value: None,
            description: Some("JS button".into()),
            disabled: false,
        },
        Some(Capability::Annotations),
    )
    .unwrap();
    let compiled_tsx = SemanticControlDescriptor::from_script_control(
        &ScriptControlDescriptor {
            id: "tsx-mark".into(),
            label: "标记片段".into(),
            role: "button".into(),
            action: ControlAction::Command("bookmark.add".into()),
            value: None,
            description: Some("Compiled TSX button".into()),
            disabled: false,
        },
        Some(Capability::Annotations),
    )
    .unwrap();

    // Identical ARIA role, accessible name, and interactivity across all 3 origins
    assert_eq!(declarative.role(), Role::Button);
    assert_eq!(js_script.role(), Role::Button);
    assert_eq!(compiled_tsx.role(), Role::Button);
    assert_eq!(declarative.label, js_script.label);
    assert_eq!(js_script.label, compiled_tsx.label);
    assert!(
        declarative.is_interactive() && js_script.is_interactive() && compiled_tsx.is_interactive()
    );

    // Non-interactive text control exposes Role::Status through the same AccessKit path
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
        assert_eq!(node.author_id(), Some("script-control-counter-status"));
        assert_eq!(node.label(), Some("Count: 1"));
    }

    // Blank / missing accessible names and spoofed roles rejected BEFORE mount
    for bad_label in ["", "   ", "\t", "bad\nline", "bad\u{202E}bidi"] {
        let bad = ScriptControlDescriptor {
            id: "mark".into(),
            label: bad_label.into(),
            role: "button".into(),
            action: ControlAction::Command("bookmark.add".into()),
            value: None,
            description: None,
            disabled: false,
        };
        assert!(SemanticControlDescriptor::from_script_control(&bad, None).is_err());
    }
    let bad_role = ScriptControlDescriptor {
        id: "mark".into(),
        label: "OK".into(),
        role: "link".into(),
        action: ControlAction::None,
        value: None,
        description: None,
        disabled: false,
    };
    assert_eq!(
        SemanticControlDescriptor::from_script_control(&bad_role, None).err(),
        Some(ControlError::InvalidRole)
    );
    let bad_cmd_panel = PanelOutput {
        title: Some("Bad".into()),
        layout: vec![],
        controls: vec![ScriptControlDescriptor {
            id: "evil".into(),
            label: "Run Shell".into(),
            role: "button".into(),
            action: ControlAction::Command("system.exec".into()),
            value: None,
            description: None,
            disabled: false,
        }],
    };
    assert_eq!(
        build_script_control_set(1, 1, Capability::UiSidebar, &bad_cmd_panel).err(),
        Some(ControlError::PermissionDenied)
    );

    // Mount all 3 controls together on live SemanticControlSet
    let mut set = SemanticControlSet::mount(
        10,
        1,
        vec![declarative.clone(), js_script.clone(), compiled_tsx.clone()],
    )
    .unwrap();
    assert_eq!(set.controls().len(), 3);

    // Disabled control refused with ControlError::Disabled
    let disabled_desc = declarative.clone().with_disabled(true);
    let disabled_set = SemanticControlSet::mount(10, 1, vec![disabled_desc]).unwrap();
    assert_eq!(
        disabled_set
            .dispatch(10, 1, "workspace-mark", &[Capability::Annotations])
            .err(),
        Some(ControlError::Disabled)
    );

    // Duplicate ID rejected before mount
    assert_eq!(
        SemanticControlSet::mount(10, 1, vec![declarative.clone(), declarative]).err(),
        Some(ControlError::DuplicateId)
    );

    // Permission refusal before grant across all 3 origins -> zero side effects
    for id in ["workspace-mark", "js-mark", "tsx-mark"] {
        assert_eq!(
            set.dispatch(10, 1, id, &[]).err(),
            Some(ControlError::PermissionDenied)
        );
        assert!(set.dispatch(10, 1, id, &[Capability::Annotations]).is_ok());
    }

    // Wrong window or stale generation rejected immediately
    for id in ["workspace-mark", "js-mark", "tsx-mark"] {
        assert_eq!(
            set.dispatch(11, 1, id, &[Capability::Annotations]).err(),
            Some(ControlError::StaleWindow)
        );
        assert_eq!(
            set.dispatch(10, 2, id, &[Capability::Annotations]).err(),
            Some(ControlError::StaleWindow)
        );
    }

    // Close / unmount invalidates all retained callbacks identically
    set.close_window();
    assert!(!set.is_open());
    for id in ["workspace-mark", "js-mark", "tsx-mark"] {
        assert_eq!(
            set.dispatch(10, 1, id, &[Capability::Annotations]).err(),
            Some(ControlError::StaleWindow)
        );
    }

    // Remount on generation 2 rejects generation 1 callbacks while accepting generation 2
    let remounted = SemanticControlSet::mount(10, 2, vec![js_script, compiled_tsx]).unwrap();
    assert_eq!(
        remounted
            .dispatch(10, 1, "tsx-mark", &[Capability::Annotations])
            .err(),
        Some(ControlError::StaleWindow)
    );
    assert!(
        remounted
            .dispatch(10, 2, "tsx-mark", &[Capability::Annotations])
            .is_ok()
    );
    assert!(validate_semantic_control(remounted.get("tsx-mark").unwrap()).is_ok());
}

#[test]
fn dual_window_signed_js_counter_isolation_survives_seek_resets_on_reopen_and_rejects_late_close() {
    let mut env = SignedScriptEnv::new();

    // Unsigned archive rejected before install
    let unsigned_path = env.root.join("unsigned-counter.irisplugin");
    fs::write(&unsigned_path, COUNTER_PKG).unwrap();
    assert_eq!(
        env.store.review(&unsigned_path, &env.trust).err(),
        Some(InstallError::Untrusted)
    );

    // Sign and install verified demo.counter package
    let owner = env.install_vector(
        "demo.counter",
        "0.0.1",
        COUNTER_PKG,
        COUNTER_SHA,
        &COUNTER_SIG,
    );

    // Tampered archive bytes rejected even after valid release is approved
    let mut tampered = COUNTER_PKG.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x55;
    let tampered_path = env.root.join("tampered-counter.irisplugin");
    fs::write(&tampered_path, &tampered).unwrap();
    assert!(env.store.review(&tampered_path, &env.trust).is_err());

    // PluginCenter projects both ScriptCommand and ScriptPanel offers cleanly
    let snap = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(
        snap.offers
            .iter()
            .any(|o| o.purpose == Purpose::ScriptCommand && o.command == "demo.counter")
    );
    assert!(
        snap.offers
            .iter()
            .any(|o| o.purpose == Purpose::ScriptPanel && o.command == "demo.counter")
    );

    // Two distinct desktop windows with independent media load generations
    let win_a = env.center.allocate_window_id();
    let win_b = env.center.allocate_window_id();
    assert_ne!(win_a, win_b);

    let panel_caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let scope_a1 = Scope::normal(KEY.0, win_a, 10, 1);
    let scope_b1 = Scope::normal(KEY.0, win_b, 11, 1);
    let lease_a = env
        .center
        .issue_script_lease(KEY, &owner, scope_a1, later(), &panel_caps)
        .unwrap();
    let lease_b = env
        .center
        .issue_script_lease(KEY, &owner, scope_b1, later(), &panel_caps)
        .unwrap();

    let render_a1 = render_panel_blocking(&mut env.center, &lease_a, "demo.counter");
    let render_b1 = render_panel_blocking(&mut env.center, &lease_b, "demo.counter");
    let (mut set_a, actions_a) =
        build_script_control_set(win_a, 1, Capability::UiSidebar, &render_a1.output).unwrap();
    let (mut set_b, actions_b) =
        build_script_control_set(win_b, 1, Capability::UiSidebar, &render_b1.output).unwrap();

    assert_eq!(set_a.get("counter.status").unwrap().label, "Count: 0");
    assert_eq!(set_b.get("counter.status").unwrap().label, "Count: 0");
    assert_eq!(set_a.get("counter.increment").unwrap().role(), Role::Button);
    assert_eq!(set_b.get("counter.increment").unwrap().role(), Role::Button);

    // Permission refusal before grant on live SemanticControlSet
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

    let find_cb = |actions: &[(String, ControlAction)]| -> iris_plugin_host::script::CallbackId {
        match &actions
            .iter()
            .find(|(id, _)| id == "counter.increment")
            .unwrap()
            .1
        {
            ControlAction::Callback(id) => *id,
            other => panic!("expected callback, got {other:?}"),
        }
    };

    // Click Increment in Window A twice -> 1, then 2
    let cb_a1 = find_cb(&actions_a);
    let eff_a1 =
        invoke_callback_blocking(&mut env.center, &lease_a, &render_a1.session_token, cb_a1);
    assert_eq!(eff_a1.toasts, vec!["本次播放已计数 1 次"]);

    let render_a2 = render_panel_blocking(&mut env.center, &lease_a, "demo.counter");
    assert_eq!(render_a2.output.controls[0].label, "Count: 1");
    let (_, actions_a2) =
        build_script_control_set(win_a, 2, Capability::UiSidebar, &render_a2.output).unwrap();
    let cb_a2 = find_cb(&actions_a2);
    let eff_a2 =
        invoke_callback_blocking(&mut env.center, &lease_a, &render_a2.session_token, cb_a2);
    assert_eq!(eff_a2.toasts, vec!["本次播放已计数 2 次"]);

    // Window B independently starts at 1 (untouched by Window A's clicks)
    let cb_b1 = find_cb(&actions_b);
    let eff_b1 =
        invoke_callback_blocking(&mut env.center, &lease_b, &render_b1.session_token, cb_b1);
    assert_eq!(eff_b1.toasts, vec!["本次播放已计数 1 次"]);

    // Seek on Window A keeps load_gen = 1 -> counter SURVIVES seek (2 -> 3)
    let render_a3 = render_panel_blocking(&mut env.center, &lease_a, "demo.counter");
    assert_eq!(render_a3.output.controls[0].label, "Count: 2");
    let (_, actions_a3) =
        build_script_control_set(win_a, 3, Capability::UiSidebar, &render_a3.output).unwrap();
    let cb_a3 = find_cb(&actions_a3);
    let eff_a3 =
        invoke_callback_blocking(&mut env.center, &lease_a, &render_a3.session_token, cb_a3);
    assert_eq!(eff_a3.toasts, vec!["本次播放已计数 3 次"]);

    // Reopen media in Window A -> advance_media_load(win_a, 2) resets Window A ONLY!
    env.center.advance_media_load(win_a, 2);
    assert!(env.center.release_activation(&lease_a.id));
    env.center.close_script_session(&render_a3.session_token);
    set_a.close_window();
    // Stale Window A callback from load_gen 1 is rejected with zero side effects
    assert!(
        env.center
            .submit_script_callback(
                KEY,
                &lease_a,
                &render_a3.session_token,
                cb_a3,
                Limits::default(),
            )
            .is_err()
    );
    assert_eq!(
        set_a
            .dispatch(win_a, 1, "counter.increment", &granted_a)
            .err(),
        Some(ControlError::StaleWindow)
    );

    // Fresh panel in Window A on load_gen = 2 starts back at 0 -> 1
    let scope_a2 = Scope::normal(KEY.0, win_a, 12, 2);
    let lease_a2 = env
        .center
        .issue_script_lease(KEY, &owner, scope_a2, later(), &panel_caps)
        .unwrap();
    let render_a_reopen = render_panel_blocking(&mut env.center, &lease_a2, "demo.counter");
    assert_eq!(render_a_reopen.output.controls[0].label, "Count: 0");
    let (_, actions_a_reopen) =
        build_script_control_set(win_a, 4, Capability::UiSidebar, &render_a_reopen.output).unwrap();
    let cb_a_reopen = find_cb(&actions_a_reopen);
    let eff_a_reopen = invoke_callback_blocking(
        &mut env.center,
        &lease_a2,
        &render_a_reopen.session_token,
        cb_a_reopen,
    );
    assert_eq!(eff_a_reopen.toasts, vec!["本次播放已计数 1 次"]);

    // Close Window A -> rejects late Window A callbacks with ZERO effect on Window B
    env.center
        .close_script_session(&render_a_reopen.session_token);
    env.center.release_activation(&lease_a2.id);
    env.center.close_window(win_a);
    assert!(
        env.center
            .submit_script_callback(
                KEY,
                &lease_a2,
                &render_a_reopen.session_token,
                cb_a_reopen,
                Limits::default(),
            )
            .is_err()
    );
    assert_eq!(
        env.center.media_state().get(
            "demo.counter",
            iris_plugin_host::script::MediaStateKey::new(win_a, 2),
            "clicks"
        ),
        None
    );

    // Window B is completely untouched and increments 1 -> 2
    let render_b2 = render_panel_blocking(&mut env.center, &lease_b, "demo.counter");
    assert_eq!(render_b2.output.controls[0].label, "Count: 1");
    let (_, actions_b2) =
        build_script_control_set(win_b, 2, Capability::UiSidebar, &render_b2.output).unwrap();
    let cb_b2 = find_cb(&actions_b2);
    let eff_b2 =
        invoke_callback_blocking(&mut env.center, &lease_b, &render_b2.session_token, cb_b2);
    assert_eq!(eff_b2.toasts, vec!["本次播放已计数 2 次"]);

    // Disable plugin -> immediately terminates Window B session & clears media state
    let before_disable = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(
        env.center
            .apply(ProfileMode::Normal, &before_disable, Change::Disable)
    );
    set_b.close_window();
    assert!(!env.center.lease_active(KEY, &lease_b));
    assert!(env.center.granted_capabilities(KEY, &lease_b).is_empty());
    assert!(
        env.center
            .submit_script_callback(
                KEY,
                &lease_b,
                &render_b2.session_token,
                cb_b2,
                Limits::default(),
            )
            .is_err()
    );
    assert_eq!(
        env.center.media_state().get(
            "demo.counter",
            iris_plugin_host::script::MediaStateKey::new(win_b, 1),
            "clicks"
        ),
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
    let scope = Scope::normal(KEY.0, win, 1, 1);

    // Mount with ONLY UiSidebar (missing Annotations) -> dispatch MUST refuse with PermissionDenied!
    let sidebar_only = env
        .center
        .issue_script_lease(KEY, &owner, scope, later(), &[Capability::UiSidebar])
        .unwrap();
    let render = render_panel_blocking(&mut env.center, &sidebar_only, "demo.tsx-panel");
    let (control_set, actions) =
        build_script_control_set(win, 1, Capability::UiSidebar, &render.output).unwrap();
    assert_eq!(control_set.controls().len(), 1);
    assert_eq!(control_set.get("mark").unwrap().label, "标记片段");
    assert_eq!(control_set.get("mark").unwrap().role(), Role::Button);
    assert_eq!(
        actions,
        vec![("mark".into(), ControlAction::Command("bookmark.add".into()))]
    );

    let granted_without_annotations = env.center.granted_capabilities(KEY, &sidebar_only);
    assert_eq!(
        control_set
            .dispatch(win, 1, "mark", &granted_without_annotations)
            .err(),
        Some(ControlError::PermissionDenied)
    );
    env.center.close_script_session(&render.session_token);
    env.center.release_activation(&sidebar_only.id);

    // Now grant both UiSidebar + Annotations -> dispatch succeeds, then revoke Annotations -> refused!
    let full_lease = env
        .center
        .issue_script_lease(
            KEY,
            &owner,
            Scope::normal(KEY.0, win, 2, 1),
            later(),
            &[Capability::UiSidebar, Capability::Annotations],
        )
        .unwrap();
    let granted_full = env.center.granted_capabilities(KEY, &full_lease);
    assert!(control_set.dispatch(win, 1, "mark", &granted_full).is_ok());

    let snap = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    assert!(env.center.apply(
        ProfileMode::Normal,
        &snap,
        Change::Revoke(Capability::Annotations)
    ));
    let after_revoke = env.center.granted_capabilities(KEY, &full_lease);
    assert!(after_revoke.is_empty());
    assert_eq!(
        control_set.dispatch(win, 1, "mark", &after_revoke).err(),
        Some(ControlError::PermissionDenied)
    );
    env.center.take_runner().shutdown().unwrap();
}

#[test]
fn hostile_signed_scripts_trap_safely_without_crashing_host_or_wedging_lanes() {
    let mut env = SignedScriptEnv::new();
    type SignedVector<'a> = (&'a str, &'a [u8], [u8; 32], &'a [u8; 64]);
    let hostile_cases: [SignedVector<'_>; 3] = [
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
        let scope = Scope::normal(KEY.0, win, (idx + 1) as u64, 1);
        let installation = env.center.installation(KEY, &owner).unwrap();
        let (lease, mut session) = {
            let decisions = [iris_plugin_host::grants::Access::local(
                Capability::Notifications,
                iris_plugin_host::grants::Requester::User,
                (idx + 1) as u64,
                1,
            )];
            env.center
                .inspect(|index, _| {
                    crate::ui::plugins::catalog::Lease::issue(
                        index,
                        &owner,
                        scope,
                        later(),
                        decisions,
                    )
                })
                .unwrap()
                .unwrap()
        };
        let pending = env
            .center
            .submit_script_command(
                &lease,
                &mut session,
                installation,
                id,
                None,
                Limits::default(),
            )
            .unwrap();
        let err = pending.recv_blocking().err().unwrap_or_else(|| {
            panic!("hostile script `{id}` MUST trap inside sandbox");
        });
        assert!(
            err.is_sandbox_trap(),
            "expected sandbox trap for `{id}`, got {err:?}"
        );
    }

    // Subsequent benign signed script executes cleanly (lanes are NOT wedged)
    let benign_owner =
        env.install_vector("demo.benign", "0.0.1", BENIGN_PKG, BENIGN_SHA, &BENIGN_SIG);
    let scope = Scope::normal(KEY.0, win, 99, 1);
    let installation = env.center.installation(KEY, &benign_owner).unwrap();
    let (lease, mut session) = {
        let decisions = [iris_plugin_host::grants::Access::local(
            Capability::Notifications,
            iris_plugin_host::grants::Requester::User,
            99,
            1,
        )];
        env.center
            .inspect(|index, _| {
                crate::ui::plugins::catalog::Lease::issue(
                    index,
                    &benign_owner,
                    scope,
                    later(),
                    decisions,
                )
            })
            .unwrap()
            .unwrap()
    };
    let pending = env
        .center
        .submit_script_command(
            &lease,
            &mut session,
            installation,
            "demo.benign",
            None,
            Limits::default(),
        )
        .unwrap();
    env.center
        .edit(|_, sessions| sessions.push(session))
        .unwrap();
    let ready = pending.recv_blocking().unwrap();
    let effects = env
        .center
        .finish_script_command(KEY, &lease, ready)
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

    // Confirm the registered manifest uses `"entry": "plugin.js"` (where the frozen
    // Wasm-only `Manifest::supports_viewer` returns false, while host `supports_viewer`
    // recognizes script viewers).
    let (is_script_entry, wasm_only_supports, host_supports) = env
        .center
        .inspect(|index, _| {
            let manifest = index.get(&owner).expect("registered script viewer");
            (
                manifest.entry.as_deref() == Some("plugin.js"),
                manifest.supports_viewer(),
                iris_plugin_host::manifest::supports_viewer(manifest),
            )
        })
        .unwrap();
    assert!(is_script_entry);
    assert!(!wasm_only_supports);
    assert!(host_supports);

    let all = env
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&owner));
    let item = all
        .items
        .iter()
        .find(|entry| entry.owner.id() == "demo.script-viewer")
        .expect("script viewer listed in Plugin Center");
    assert!(
        item.tags.contains(&Tag::Viewer),
        "expected Tag::Viewer on entry: plugin.js viewer, got {:?}",
        item.tags
    );

    let filtered = env.center.snapshot(
        ProfileMode::Normal,
        Filters {
            tag: Tag::Viewer,
            ..Filters::default()
        },
        None,
    );
    assert!(
        filtered
            .items
            .iter()
            .any(|entry| entry.owner.id() == "demo.script-viewer"
                && entry.tags.contains(&Tag::Viewer))
    );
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

    // Non-canonical `"checkbox"` role must remain rejected so the `"toggle"` contract stays unified.
    let legacy_checkbox = ScriptControlDescriptor {
        id: "toggle.loop".into(),
        label: "循环播放".into(),
        role: "checkbox".into(),
        action: ControlAction::None,
        value: Some("false".into()),
        description: None,
        disabled: false,
    };
    assert_eq!(
        SemanticControlDescriptor::from_script_control(&legacy_checkbox, None).err(),
        Some(ControlError::InvalidRole)
    );

    let win = env.center.allocate_window_id();
    let caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease = env
        .center
        .issue_script_lease(KEY, &owner, Scope::normal(KEY.0, win, 1, 1), later(), &caps)
        .unwrap();

    // End-to-end render of compiled `<ui.Toggle />` via iris-script -> host -> SemanticControlSet.
    let render1 = render_panel_blocking(&mut env.center, &lease, "demo.toggle-panel");
    assert_eq!(render1.output.controls.len(), 1);
    let raw = &render1.output.controls[0];
    assert_eq!(raw.id, "toggle.loop");
    assert_eq!(raw.role, "toggle");
    assert_eq!(raw.label, "循环播放");
    assert_eq!(raw.value.as_deref(), Some("false"));

    let (mut control_set, actions) =
        build_script_control_set(win, 1, Capability::UiSidebar, &render1.output).unwrap();
    let desc = control_set
        .get("toggle.loop")
        .expect("toggle control mounted");
    assert_eq!(desc.kind, ControlKind::Toggle);
    assert_eq!(desc.role(), Role::Button);
    assert!(desc.is_interactive());
    assert_eq!(desc.value.as_deref(), Some("false"));

    // Permission gate enforced before dispatch.
    assert_eq!(
        control_set.dispatch(win, 1, "toggle.loop", &[]).err(),
        Some(ControlError::PermissionDenied)
    );
    let granted = env.center.granted_capabilities(KEY, &lease);
    let dispatched = control_set
        .dispatch(win, 1, "toggle.loop", &granted)
        .unwrap();
    assert_eq!(dispatched.kind, ControlKind::Toggle);

    let cb = match &actions[0].1 {
        ControlAction::Callback(id) => *id,
        other => panic!("expected toggle callback, got {other:?}"),
    };
    let effects = invoke_callback_blocking(&mut env.center, &lease, &render1.session_token, cb);
    assert_eq!(effects.toasts, vec!["已开启循环"]);

    // Re-render reflects toggled state (`"true"`) with canonical `"toggle"` role.
    let render2 = render_panel_blocking(&mut env.center, &lease, "demo.toggle-panel");
    assert_eq!(render2.output.controls[0].role, "toggle");
    assert_eq!(render2.output.controls[0].value.as_deref(), Some("true"));
    let (remounted, _) =
        build_script_control_set(win, 2, Capability::UiSidebar, &render2.output).unwrap();
    assert_eq!(
        remounted.get("toggle.loop").unwrap().value.as_deref(),
        Some("true")
    );

    // Unmount/close invalidates the toggle control and rejects late callbacks.
    control_set.close_window();
    env.center.close_script_session(&render1.session_token);
    env.center.close_script_session(&render2.session_token);
    env.center.close_window(win);
    assert_eq!(
        control_set.dispatch(win, 1, "toggle.loop", &granted).err(),
        Some(ControlError::StaleWindow)
    );
    assert!(
        env.center
            .submit_script_callback(KEY, &lease, &render1.session_token, cb, Limits::default())
            .is_err()
    );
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
    let mut out = [0u8; N];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    out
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

/// Ordinary-build (ZERO devtools) real-package probe for M0-6a + M3-1b:
/// consumes externally packed & Ed25519-signed `.irisplugin` archives from
/// `IRIS_BATCH3_PROBE_DIR` (created by `scripts/probe_batch3_plugins.py`).
#[test]
#[ignore = "invoked by scripts/probe_batch3_plugins.py with external signed .irisplugin archives"]
fn probe_batch3_external_signed_scripts() {
    #[derive(serde::Deserialize)]
    struct ScriptProbeSpec {
        counter: ExternalApprovalSpec,
        tsx_panel: ExternalApprovalSpec,
        hostile: ExternalApprovalSpec,
    }

    let probe_dir = PathBuf::from(
        std::env::var_os("IRIS_BATCH3_PROBE_DIR").expect("IRIS_BATCH3_PROBE_DIR must be set"),
    )
    .canonicalize()
    .unwrap();
    let spec: ScriptProbeSpec =
        serde_json::from_slice(&fs::read(probe_dir.join("scripts_probe.json")).unwrap()).unwrap();

    let temp = tempfile::tempdir().unwrap();
    let profile_root = temp.path().canonicalize().unwrap();
    fs::create_dir(profile_root.join("plugins")).unwrap();
    let store = InstallStore::open(&profile_root.join("plugins"), ProfileMode::Normal).unwrap();

    // 1. Unsigned rejection (empty trust)
    let counter_archive_raw = probe_dir
        .join(&spec.counter.release_dir)
        .join(&spec.counter.archive);
    let empty_trust = LocalTrust::default();
    assert_eq!(
        store.review(&counter_archive_raw, &empty_trust).err(),
        Some(InstallError::Untrusted)
    );

    // 2. Approve via Ed25519 SHA256SUMS + SHA256SUMS.sig and reject tampered bytes
    let trust = LocalTrust::default();
    let counter_path = approve_external(&trust, &probe_dir, &spec.counter);
    let tsx_path = approve_external(&trust, &probe_dir, &spec.tsx_panel);
    let hostile_path = approve_external(&trust, &probe_dir, &spec.hostile);

    let mut tampered = fs::read(&counter_path).unwrap();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    let tampered_path = profile_root.join("tampered.irisplugin");
    fs::write(&tampered_path, &tampered).unwrap();
    assert!(store.review(&tampered_path, &trust).is_err());

    // 3. Install verified archives via standard InstallStore
    for path in [&counter_path, &tsx_path, &hostile_path] {
        let review = store.review(path, &trust).unwrap();
        store.install(review, &trust).unwrap();
    }

    let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust);
    scan(&mut center, &profile_root);
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    let find_owner = |id: &str| {
        snap.items
            .iter()
            .find(|item| item.owner.id() == id)
            .and_then(|item| item.owner.registration())
            .expect("installed owner")
            .clone()
    };
    let counter_owner = find_owner(&spec.counter.plugin_id);
    let tsx_owner = find_owner(&spec.tsx_panel.plugin_id);
    let hostile_owner = find_owner(&spec.hostile.plugin_id);

    // 4. Unified SemanticControlSet parity: config vs JS counter vs compiled TSX panel
    let win_a = center.allocate_window_id();
    let win_b = center.allocate_window_id();
    let counter_caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let lease_a = center
        .issue_script_lease(
            KEY,
            &counter_owner,
            Scope::normal(KEY.0, win_a, 1, 1),
            later(),
            &counter_caps,
        )
        .unwrap();
    let lease_b = center
        .issue_script_lease(
            KEY,
            &counter_owner,
            Scope::normal(KEY.0, win_b, 2, 1),
            later(),
            &counter_caps,
        )
        .unwrap();
    let tsx_lease = center
        .issue_script_lease(
            KEY,
            &tsx_owner,
            Scope::normal(KEY.0, win_a, 3, 1),
            later(),
            &[Capability::UiSidebar],
        )
        .unwrap();

    let r_a = render_panel_blocking(&mut center, &lease_a, &spec.counter.plugin_id);
    let r_b = render_panel_blocking(&mut center, &lease_b, &spec.counter.plugin_id);
    let r_tsx = render_panel_blocking(&mut center, &tsx_lease, &spec.tsx_panel.plugin_id);

    let (set_a, actions_a) =
        build_script_control_set(win_a, 1, Capability::UiSidebar, &r_a.output).unwrap();
    let (_, actions_b) =
        build_script_control_set(win_b, 1, Capability::UiSidebar, &r_b.output).unwrap();
    let (set_tsx, _) =
        build_script_control_set(win_a, 2, Capability::UiSidebar, &r_tsx.output).unwrap();

    let config_btn = SemanticControlDescriptor::new(
        "mark",
        "标记片段",
        ControlSource::Declarative,
        Some(Capability::Annotations),
    );
    let tsx_btn = set_tsx.get("mark").unwrap();
    let js_btn = set_a.get("counter.increment").unwrap();
    assert_eq!(config_btn.role(), Role::Button);
    assert_eq!(tsx_btn.role(), Role::Button);
    assert_eq!(js_btn.role(), Role::Button);
    assert_eq!(tsx_btn.label, config_btn.label);

    // Permission refusal before grant on TSX panel (Annotations not granted)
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

    let find_cb = |actions: &[(String, ControlAction)]| match &actions
        .iter()
        .find(|(id, _)| id == "counter.increment")
        .unwrap()
        .1
    {
        ControlAction::Callback(id) => *id,
        _ => panic!("missing callback"),
    };
    let cb_a = find_cb(&actions_a);
    let cb_b = find_cb(&actions_b);
    let eff_a1 = invoke_callback_blocking(&mut center, &lease_a, &r_a.session_token, cb_a);
    let eff_b1 = invoke_callback_blocking(&mut center, &lease_b, &r_b.session_token, cb_b);
    assert_eq!(eff_a1.toasts, vec!["本次播放已计数 1 次"]);
    assert_eq!(eff_b1.toasts, vec!["本次播放已计数 1 次"]);

    // Seek survival on Window A -> 2
    let r_a2 = render_panel_blocking(&mut center, &lease_a, &spec.counter.plugin_id);
    let (_, actions_a2) =
        build_script_control_set(win_a, 3, Capability::UiSidebar, &r_a2.output).unwrap();
    let cb_a2 = find_cb(&actions_a2);
    let eff_a2 = invoke_callback_blocking(&mut center, &lease_a, &r_a2.session_token, cb_a2);
    assert_eq!(eff_a2.toasts, vec!["本次播放已计数 2 次"]);

    // Reopen reset on Window A -> 0 -> 1 while Window B stays at 1
    center.advance_media_load(win_a, 2);
    center.close_script_session(&r_a2.session_token);
    center.release_activation(&lease_a.id);
    let lease_a_reopen = center
        .issue_script_lease(
            KEY,
            &counter_owner,
            Scope::normal(KEY.0, win_a, 4, 2),
            later(),
            &counter_caps,
        )
        .unwrap();
    let r_a3 = render_panel_blocking(&mut center, &lease_a_reopen, &spec.counter.plugin_id);
    assert_eq!(r_a3.output.controls[0].label, "Count: 0");
    let (_, actions_a3) =
        build_script_control_set(win_a, 4, Capability::UiSidebar, &r_a3.output).unwrap();
    let cb_a3 = find_cb(&actions_a3);
    let eff_a3 = invoke_callback_blocking(&mut center, &lease_a_reopen, &r_a3.session_token, cb_a3);
    assert_eq!(eff_a3.toasts, vec!["本次播放已计数 1 次"]);

    // Close Window A -> late callback rejected with zero effect on Window B
    center.close_script_session(&r_a3.session_token);
    center.release_activation(&lease_a_reopen.id);
    center.close_window(win_a);
    assert!(
        center
            .submit_script_callback(
                KEY,
                &lease_a_reopen,
                &r_a3.session_token,
                cb_a3,
                Limits::default()
            )
            .is_err()
    );
    let r_b2 = render_panel_blocking(&mut center, &lease_b, &spec.counter.plugin_id);
    assert_eq!(r_b2.output.controls[0].label, "Count: 1");

    // 5. Hostile signed script traps safely
    let hostile_inst = center.installation(KEY, &hostile_owner).unwrap();
    let h_scope = Scope::normal(KEY.0, win_b, 9, 1);
    let (h_lease, mut h_session) = center
        .inspect(|index, _| {
            crate::ui::plugins::catalog::Lease::issue(
                index,
                &hostile_owner,
                h_scope,
                later(),
                [iris_plugin_host::grants::Access::local(
                    Capability::Notifications,
                    iris_plugin_host::grants::Requester::User,
                    9,
                    1,
                )],
            )
        })
        .unwrap()
        .unwrap();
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
        .expect("hostile script must trap");
    assert!(h_err.is_sandbox_trap());

    center.take_runner().shutdown().unwrap();
}

/// Ordinary-build (ZERO devtools) real-package probe for M3-2c / V01 / V02:
/// consumes externally compiled & Ed25519-signed `studio.document-viewer`
/// v0.0.1 and v0.0.2 `.irisplugin` archives from `IRIS_BATCH3_PROBE_DIR`
/// and exercises the full lifecycle against the real `iris-pdf-worker`.
#[test]
#[ignore = "invoked by scripts/probe_batch3_plugins.py with external signed PDF viewer .irisplugin archives"]
fn probe_batch3_external_signed_pdf_viewer() {
    use crate::platform::pdf::{ApprovedPdfHost, PdfEngine, fixture as pdf_fixture, host};
    use iris_app::{
        document::{DocumentView, PageTarget, PageText},
        resources::{ReadPurpose, ReadSource, ResourceId},
    };
    use iris_base::fs_util::new_file::content_sha256;
    use iris_plugin_host::catalog::viewers::Directory;

    #[derive(serde::Deserialize)]
    struct PdfProbeSpec {
        v1: ExternalApprovalSpec,
        v2: ExternalApprovalSpec,
    }

    let probe_dir = PathBuf::from(
        std::env::var_os("IRIS_BATCH3_PROBE_DIR").expect("IRIS_BATCH3_PROBE_DIR must be set"),
    )
    .canonicalize()
    .unwrap();
    let spec: PdfProbeSpec =
        serde_json::from_slice(&fs::read(probe_dir.join("pdf_probe.json")).unwrap()).unwrap();

    let worker_bin = std::env::var_os("IRIS_PDF_WORKER_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let mut cur = exe.parent()?;
            for _ in 0..5 {
                let candidate = cur.join(host::WORKER_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
                cur = cur.parent()?;
            }
            None
        })
        .expect("iris-pdf-worker binary must be built for real PDF viewer probe");

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("plugins")).unwrap();

    let pdf80 = pdf_fixture::sample(80);
    let local_pdf = root.join("manual.pdf");
    let extensionless = root.join("opaque-pdf");
    fs::write(&local_pdf, &pdf80).unwrap();
    fs::write(&extensionless, &pdf80).unwrap();

    // Stage verified sibling iris-pdf-worker
    let stage = root.join("pdf-stage");
    fs::create_dir(&stage).unwrap();
    let fake_exe = stage.join(if cfg!(windows) { "iris.exe" } else { "iris" });
    let staged_worker = stage.join(host::WORKER_NAME);
    fs::write(&fake_exe, b"host").unwrap();
    fs::copy(&worker_bin, &staged_worker).unwrap();
    let digest_hex = hex_encode(&content_sha256(&fs::read(&staged_worker).unwrap()));
    fs::write(
        stage.join(host::DIGEST_NAME),
        format!("{digest_hex}  {}\n", host::WORKER_NAME),
    )
    .unwrap();
    let installed_host = host::verify_sibling(&fake_exe).expect("verified sibling pdf worker");
    let engine =
        PdfEngine::from(std::sync::Arc::new(installed_host) as std::sync::Arc<dyn ApprovedPdfHost>);

    // 1. V01 zero-plugin baseline: zero PdfEngine at startup, unsigned archive refused
    assert!(!PdfEngine::default().available());
    let store = InstallStore::open(&root.join("plugins"), ProfileMode::Normal).unwrap();
    let v1_raw = probe_dir.join(&spec.v1.release_dir).join(&spec.v1.archive);
    assert_eq!(
        store.review(&v1_raw, &LocalTrust::default()).err(),
        Some(InstallError::Untrusted)
    );

    // 2. Approve & install external signed v0.0.1
    let trust = LocalTrust::default();
    let v1_path = approve_external(&trust, &probe_dir, &spec.v1);
    let mut tampered = fs::read(&v1_path).unwrap();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    let tampered_path = root.join("tampered-pdf.irisplugin");
    fs::write(&tampered_path, &tampered).unwrap();
    assert!(store.review(&tampered_path, &trust).is_err());

    let review = store.review(&v1_path, &trust).unwrap();
    store.install(review, &trust).unwrap();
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
            let scope = Scope::normal(KEY.0, window, view, 0);
            let directory = Directory::new(scope, [res_id]).unwrap();
            let input = directory.open(res_id, bytes.len() as u64, expires).unwrap();
            let offers = center.inspect(|index, _| input.offers(index)).unwrap();
            let offer = offers
                .into_iter()
                .find(|o| o.viewer().is_some_and(|s| s.matches(None, b"%PDF-")))
                .expect("verified PDF viewer offer");
            let reader_bytes = bytes.to_vec();
            let (lease, pending) = center
                .start_viewer(
                    KEY,
                    &offer,
                    &input,
                    ext.map(str::to_owned),
                    None,
                    move |offset, len| {
                        let start = offset as usize;
                        Ok(reader_bytes[start..start + len].to_vec())
                    },
                )
                .unwrap();
            let ready = futures::executor::block_on(pending.recv()).unwrap();
            let result = center
                .finish_viewer(KEY, &lease, &offer, &input, ready)
                .unwrap();
            assert!(matches!(
                result,
                iris_plugin_host::runner::ViewerResult::Display { .. }
            ));
            let pdf_lease = center.take_pdf_lease(KEY, &lease, &offer).unwrap();
            let cancel = CancelToken::new();
            source.revoke_with(&cancel).unwrap();
            let mut left = DocumentView::open(
                source
                    .grant(ReadPurpose::Open, 0..bytes.len() as u64, expires)
                    .unwrap(),
            )
            .unwrap();
            let mut right = DocumentView::open(
                source
                    .grant(ReadPurpose::Open, 0..bytes.len() as u64, expires)
                    .unwrap(),
            )
            .unwrap();
            let show = |view: &mut DocumentView, number: u32| {
                let req = view.request(PageTarget::Number(number)).unwrap();
                let res = engine.render(&req);
                view.commit(req.finish(res)).unwrap();
            };
            show(&mut left, 3);
            show(&mut right, 80);
            let p3 = left.page().unwrap();
            let p80 = right.page().unwrap();
            assert_eq!(
                (p3.page, p3.count, p3.width, p3.height),
                (3, 80, 2048, 1024)
            );
            assert_eq!(
                (p80.page, p80.count, p80.width, p80.height),
                (80, 80, 2048, 1024)
            );
            assert_eq!(p3.text, PageText::Extracted("Page 3".into()));
            assert_eq!(p80.text, PageText::Extracted("Page 80".into()));
            show(&mut left, 2);
            let rotated = left.page().unwrap();
            assert_eq!((rotated.width, rotated.height), (1024, 2048));
            (pdf_lease, cancel)
        };

    // 3. Open local .pdf, extensionless %PDF-, and WebDAV .pdf -> real iris-pdf-worker renders pages 3 & 80
    let (lease_local, _) =
        open_and_render(&mut center, &fs::read(&local_pdf).unwrap(), 10, Some("pdf"));
    let (lease_extless, _) =
        open_and_render(&mut center, &fs::read(&extensionless).unwrap(), 11, None);
    let (lease_webdav, _) = open_and_render(&mut center, &pdf80, 12, Some("pdf"));
    assert!(center.viewer_lease_current(&lease_local));
    assert!(center.viewer_lease_current(&lease_extless));
    assert!(center.viewer_lease_current(&lease_webdav));

    // 4. Disable plugin while PDF open -> active PDF leases immediately fail & future opens blocked -> re-enable works
    let sel_v1 = store.selected(&spec.v1.plugin_id).unwrap().unwrap();
    let snap = center.snapshot(
        ProfileMode::Normal,
        Filters::default(),
        Some(&lease_local.owner),
    );
    assert!(center.apply(ProfileMode::Normal, &snap, Change::Disable));
    assert!(!center.viewer_lease_current(&lease_local));
    assert!(!center.viewer_lease_current(&lease_webdav));
    store.set_suspended(&sel_v1, true).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        center.inspect(|index, _| index.declarations().len()),
        Some(0)
    );
    // Re-enable
    let suspended = store.selected(&spec.v1.plugin_id).unwrap().unwrap();
    store.set_suspended(&suspended, false).unwrap();
    scan(&mut center, &root);
    let (lease_reenabled, _) = open_and_render(&mut center, &pdf80, 13, Some("pdf"));
    assert!(center.viewer_lease_current(&lease_reenabled));

    // 5. Uninstall while PDF open -> active lease cleared, future opens blocked, user PDF untouched -> reinstall works
    let snap_u = center.snapshot(
        ProfileMode::Normal,
        Filters::default(),
        Some(&lease_reenabled.owner),
    );
    let sel_active = center.selected_release(KEY, &snap_u).unwrap();
    let (center_store, _) = center.installer(KEY, &snap_u).unwrap();
    assert!(center.retire_selection(KEY, &snap_u, &sel_active, false));
    assert!(!center.viewer_lease_current(&lease_reenabled));
    center_store.unwrap().uninstall(&sel_active).unwrap();
    scan(&mut center, &root);
    assert_eq!(
        center.inspect(|index, _| index.declarations().len()),
        Some(0)
    );
    assert_eq!(fs::read(&local_pdf).unwrap(), pdf80);
    // Reinstall v0.0.1
    let review_re = store.review(&v1_path, &trust).unwrap();
    store.install(review_re, &trust).unwrap();
    scan(&mut center, &root);
    let (lease_reinstalled, _) = open_and_render(&mut center, &pdf80, 14, Some("pdf"));
    assert!(center.viewer_lease_current(&lease_reinstalled));

    // 6. Revoke version trust 0.0.1 while PDF open -> kills active PDF, persists across restart, blocks 0.0.1, v0.0.2 restores!
    let snap_r = center.snapshot(
        ProfileMode::Normal,
        Filters::default(),
        Some(&lease_reinstalled.owner),
    );
    let sel_rev = center.selected_release(KEY, &snap_r).unwrap();
    assert!(center.retire_selection(KEY, &snap_r, &sel_rev, true));
    assert!(!center.viewer_lease_current(&lease_reinstalled));
    trust.persist_revocations(&store).unwrap();
    assert_eq!(
        trust.verify(&spec.v1.plugin_id, &spec.v1.version).err(),
        Some(InstallError::Revoked)
    );

    // Fresh LocalTrust restart blocks v0.0.1 permanently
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

    // Install signed v0.0.2 on restarted trust -> restores real PDF rendering!
    let v2_path = approve_external(&restarted_trust, &probe_dir, &spec.v2);
    let review_v2 = store.review(&v2_path, &restarted_trust).unwrap();
    store.install(review_v2, &restarted_trust).unwrap();
    let mut center_v2 = PluginCenter::with_trust(ProfileMode::Normal, restarted_trust);
    scan(&mut center_v2, &root);
    let (lease_v2, _) = open_and_render(&mut center_v2, &pdf80, 15, Some("pdf"));
    assert!(center_v2.viewer_lease_current(&lease_v2));

    center.take_runner().shutdown().unwrap();
    center_v2.take_runner().shutdown().unwrap();
}
