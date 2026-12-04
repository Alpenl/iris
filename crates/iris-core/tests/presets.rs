use iris_core::player::AspectMode;
use iris_core::preset::{
    DEFAULT_WINDOW_SIZE, PlaybackPatch, PluginPatch, PresetCaptureScope, PresetLayout,
    PresetManager, PresetRuntime, SidebarMode, WorkspacePreset,
};
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, Settings, Side,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("iris-preset-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn another_windows_layout_save_preserves_explicit_plugin_toggles() {
    let dir = TempDir::new("multi");
    let file = dir.join("settings.conf");
    Settings::default().save_to(&file).unwrap();
    let manager = PresetManager::load_from(&dir.join("presets.json"));
    let (mut a, mut first, _) = PresetRuntime::restore_on_startup_with_path(
        &manager,
        Settings::load_from(&file),
        Some(file.clone()),
    );
    let (mut b, mut second, _) = PresetRuntime::restore_on_startup_with_path(
        &manager,
        Settings::load_from(&file),
        Some(file.clone()),
    );
    first.set_plugin_enabled(&mut a, "test.tool", false);
    b.directory_width = 333.;
    second.record_user_edit(&b);
    assert!(
        Settings::load_from(&file)
            .disabled_plugins
            .contains(&"test.tool".into())
    );
    // The second window's settings still say enabled. An explicit enable click
    // must nevertheless win, while a later unrelated first-window edit cannot undo it.
    second.set_plugin_enabled(&mut b, "test.tool", true);
    a.directory_width = 444.;
    first.record_user_edit(&a);
    assert!(
        !Settings::load_from(&file)
            .disabled_plugins
            .contains(&"test.tool".into())
    );
}

#[test]
fn sparse_revert_user_edit_promotion_crash_restart_and_custom_crud() {
    let dir = TempDir::new("1b-test");
    let settings_file = dir.join("settings.conf");
    let presets_file = dir.join("presets.json");

    let mut mgr = PresetManager::load_from(&presets_file);
    assert_eq!(mgr.list().len(), 5);
    assert!(!mgr.delete_custom("cinema"));

    // Only the built-in `review` preset couples to the bundled `iris.guides` plugin;
    // all other built-ins must stay plugin-free.
    for b in mgr.list() {
        if b.id == "review" {
            assert_eq!(
                b.plugins.as_ref(),
                Some(&PluginPatch {
                    enable_plugins: vec!["iris.guides".into()],
                    disable_plugins: Vec::new(),
                    plugin_commands: vec![("iris.guides".into(), "thirds".into())],
                    on_exit_commands: vec![("iris.guides".into(), "off".into())],
                })
            );
        } else {
            assert!(
                b.plugins.is_none(),
                "builtin preset {} must not couple to plugins",
                b.id
            );
        }
    }

    // User's personal habit: 10s seek_step, 1.0x sub_scale, and disabled "ext.noise".
    let initial = Settings {
        seek_step: 10.0,
        sub_scale: 1.0,
        disabled_plugins: vec!["ext.noise".into()],
        ..Default::default()
    };
    initial.save_to(&settings_file).unwrap();

    let (mut active, mut rt, _) = PresetRuntime::restore_on_startup_with_path(
        &mgr,
        Settings::load_from(&settings_file),
        Some(settings_file.clone()),
    );
    assert_eq!(active.seek_step, 10.0);
    assert!(!rt.is_modified(&active));
    let layout = PresetLayout {
        sidebar_mode: SidebarMode::Queue,
        window_size: Some((1000., 800.)),
    };

    // 1. Switch to `study` (seek_step = 3.0, sub_scale = 1.25) -> then `pip` (seek_step = None):
    //    `seek_step` automatically reverts to user's habitual 10.0s!
    let tr_study = rt.switch_preset(&mgr, "study", &mut active, layout);
    assert_eq!(tr_study.sidebar_mode, Some(SidebarMode::Plugins));
    assert_eq!(active.seek_step, 3.0);
    assert_eq!(active.sub_scale, 1.25);
    assert_eq!(active.disabled_plugins, vec!["ext.noise"]);
    assert!(!rt.is_modified(&active));

    let tr_pip = rt.switch_preset(
        &mgr,
        "pip",
        &mut active,
        PresetLayout {
            sidebar_mode: tr_study.sidebar_mode.unwrap(),
            window_size: layout.window_size,
        },
    );
    assert_eq!(tr_pip.window_size, Some((560.0, 320.0)));
    active.window_width = Some(559.5);
    active.window_height = Some(320.5);
    rt.record_user_edit(&active);
    assert!(rt.baseline().window_width.is_none());
    assert!(rt.baseline().window_height.is_none());
    assert_eq!(
        active.seek_step, 10.0,
        "pip(None) must revert to 10s baseline"
    );
    assert_eq!(active.sub_scale, 1.0);

    // 2. Switch to a custom preset with entry/exit plugin commands and verify transition hooks.
    let hook_id = mgr.save_custom(WorkspacePreset {
        id: "with-hooks".into(),
        name: "Hooks".into(),
        description: String::new(),
        builtin: false,
        layout: None,
        playback: None,
        plugins: Some(PluginPatch {
            plugin_commands: vec![("demo.overlay".into(), "on".into())],
            on_exit_commands: vec![("demo.overlay".into(), "off".into())],
            ..Default::default()
        }),
    });
    let tr_hooks = rt.switch_preset(
        &mgr,
        &hook_id,
        &mut active,
        PresetLayout {
            sidebar_mode: tr_pip.sidebar_mode.unwrap_or(layout.sidebar_mode),
            window_size: tr_pip.window_size,
        },
    );
    assert_eq!(tr_hooks.window_size, layout.window_size);
    assert_eq!(
        tr_hooks.plugin_commands,
        vec![("demo.overlay".into(), "on".into())]
    );
    let tr_back_study = rt.switch_preset(&mgr, "study", &mut active, layout);
    assert_eq!(
        tr_back_study.on_exit_commands,
        vec![("demo.overlay".into(), "off".into())]
    );
    assert!(mgr.delete_custom(&hook_id));
    assert_eq!(active.seek_step, 3.0);
    assert_eq!(active.sub_scale, 1.25);

    // 3. While in `study`, user manually changes `sub_scale` to 1.6 -> promotes into baseline!
    active.sub_scale = 1.6;
    rt.record_user_edit(&active);
    assert!(rt.is_modified(&active));
    assert_eq!(rt.baseline().sub_scale, 1.6);
    assert_eq!(rt.baseline().seek_step, 10.0);

    // 4. Simulate crash while in `study`: reload `settings.conf` from disk on cold startup.
    let disk_settings = Settings::load_from(&settings_file);
    assert_eq!(
        disk_settings.seek_step, 10.0,
        "on-disk baseline must stay 10s"
    );
    assert_eq!(
        disk_settings.sub_scale, 1.6,
        "promoted user edit must be on disk"
    );
    assert_eq!(disk_settings.active_preset, "study");

    let (mut restarted_active, mut restarted_rt, _) = PresetRuntime::restore_on_startup_with_path(
        &mgr,
        disk_settings,
        Some(settings_file.clone()),
    );
    assert_eq!(restarted_rt.baseline().seek_step, 10.0);
    assert_eq!(restarted_active.seek_step, 3.0, "study replayed in memory");

    let tr = restarted_rt.switch_preset(&mgr, "default", &mut restarted_active, layout);
    assert_eq!(tr.sidebar_mode, Some(SidebarMode::Files));
    assert_eq!(restarted_active.seek_step, 10.0);

    // 5. Custom preset capture, collision-safe slug generation, update, and deletion.
    restarted_active.directory_side = Side::Right;
    restarted_rt.set_plugin_enabled(&mut restarted_active, "ext.noise", true);
    restarted_rt.set_plugin_enabled(&mut restarted_active, "ext.distraction", false);
    restarted_rt.set_plugin_enabled(&mut restarted_active, "ext.temporary", false);
    restarted_rt.set_plugin_enabled(&mut restarted_active, "ext.temporary", true);
    assert_eq!(
        Settings::load_from(&settings_file).disabled_plugins,
        ["ext.distraction"],
        "GUI toggles persist immediately"
    );
    let captured = PresetManager::capture_from_current(
        "cinema",
        "我的剪辑视图",
        "右侧宽栏",
        PresetCaptureScope::default(),
        &restarted_active,
        &restarted_rt,
        SidebarMode::Queue,
        Some((1440.0, 900.0)),
        1.5,
        AspectMode::Ratio16x9,
    );
    let plugin_patch = captured.plugins.as_ref().unwrap();
    assert_eq!(plugin_patch.enable_plugins, ["ext.noise"]);
    assert_eq!(plugin_patch.disable_plugins, ["ext.distraction"]);
    let custom_id = mgr.save_custom(captured);
    assert_eq!(custom_id, "custom-1");
    assert!(mgr.update_from_current(
        "custom-1",
        PresetCaptureScope::default(),
        &restarted_active,
        &restarted_rt,
        SidebarMode::Sources,
        None,
        1.25,
        AspectMode::Original,
    ));
    let updated = mgr.get(&custom_id).unwrap().plugins.as_ref().unwrap();
    assert_eq!(updated.enable_plugins, ["ext.noise"]);
    assert_eq!(updated.disable_plugins, ["ext.distraction"]);

    restarted_rt.switch_preset(&mgr, &custom_id, &mut restarted_active, layout);
    let (mut active, mut rt, _) = PresetRuntime::restore_on_startup_with_path(
        &mgr,
        Settings::load_from(&settings_file),
        None,
    );
    // A reopened preset's explicit selections remain in its update even when the edits
    // were already committed to the personal baseline during the previous session.
    rt.set_plugin_enabled(&mut active, "ext.annoying", false);
    assert!(mgr.update_from_current(
        &custom_id,
        PresetCaptureScope::default(),
        &active,
        &rt,
        SidebarMode::Sources,
        None,
        1.25,
        AspectMode::Original,
    ));
    let updated = mgr.get(&custom_id).unwrap().plugins.as_ref().unwrap();
    assert_eq!(updated.enable_plugins, ["ext.noise"]);
    assert_eq!(updated.disable_plugins, ["ext.annoying", "ext.distraction"]);
    assert_eq!(mgr.next_id("pip"), "custom-1");
    assert_eq!(mgr.next_id("custom-1"), "default");
    assert!(mgr.delete_custom("custom-1"));
}

#[test]
fn startup_pip_restores_default_window_without_a_saved_size() {
    let dir = TempDir::new("startup");
    let mgr = PresetManager::load_from(&dir.join("presets.json"));
    let settings = Settings {
        active_preset: "pip".into(),
        ..Settings::default()
    };
    let (mut active, mut runtime, _) =
        PresetRuntime::restore_on_startup_with_path(&mgr, settings, None);
    let transition = runtime.switch_preset(&mgr, "default", &mut active, PresetLayout::default());
    assert_eq!(transition.window_size, Some(DEFAULT_WINDOW_SIZE));
    assert_eq!((active.window_width, active.window_height), (None, None));
}

#[test]
fn updating_active_or_inactive_preset_keeps_revert_and_plugin_scopes_isolated() {
    let dir = TempDir::new("update");
    let settings_file = dir.join("settings.conf");
    let presets_file = dir.join("presets.json");

    let mut mgr = PresetManager::load_from(&presets_file);
    let initial = Settings {
        seek_step: 10.0,
        disabled_plugins: vec!["ext.alpha".into()],
        ..Default::default()
    };
    initial.save_to(&settings_file).unwrap();
    let (mut active, mut rt, _) = PresetRuntime::restore_on_startup_with_path(
        &mgr,
        Settings::load_from(&settings_file),
        Some(settings_file.clone()),
    );
    let layout = PresetLayout {
        sidebar_mode: SidebarMode::Files,
        window_size: Some((1280., 720.)),
    };

    // Save two custom presets: `p1` (forces `ext.alpha` disabled) and `p2` (clean plugin patch).
    let mut p1 = PresetManager::capture_from_current(
        "p1",
        "预设一",
        "",
        PresetCaptureScope::default(),
        &active,
        &rt,
        SidebarMode::Files,
        layout.window_size,
        1.0,
        AspectMode::Original,
    );
    p1.plugins.as_mut().unwrap().disable_plugins = vec!["ext.alpha".into()];
    mgr.save_custom(p1);
    mgr.save_custom(PresetManager::capture_from_current(
        "p2",
        "预设二",
        "",
        PresetCaptureScope::default(),
        &active,
        &rt,
        SidebarMode::Files,
        layout.window_size,
        1.0,
        AspectMode::Original,
    ));

    // Activate `p1`: `initial_plugins` holds `ext.alpha = true`, matching baseline.
    rt.switch_preset(&mgr, "p1", &mut active, layout);
    assert!(!rt.is_modified(&active));

    // Updating INACTIVE `p2` while `p1` is active must NOT copy `p1`'s `initial_plugins` into `p2`.
    assert!(mgr.update_from_current(
        "p2",
        PresetCaptureScope::default(),
        &active,
        &rt,
        SidebarMode::Files,
        layout.window_size,
        1.0,
        AspectMode::Original,
    ));
    assert!(
        mgr.get("p2")
            .unwrap()
            .plugins
            .as_ref()
            .unwrap()
            .disable_plugins
            .is_empty()
    );

    // Tweak `seek_step` and disable `ext.chat` while inside `p1` -> `is_modified` turns true.
    active.seek_step = 4.0;
    rt.record_user_edit(&active);
    rt.set_plugin_enabled(&mut active, "ext.chat", false);
    assert!(rt.is_modified(&active));

    // Merge live tweaks into active `p1` and sync runtime -> `is_modified` clears AND
    // switching back to `default` reverts `seek_step` (10.0) and `ext.chat` (enabled)!
    assert!(mgr.update_from_current(
        "p1",
        PresetCaptureScope::default(),
        &active,
        &rt,
        SidebarMode::Files,
        layout.window_size,
        1.0,
        AspectMode::Original,
    ));
    let updated_p1 = mgr.get("p1").unwrap().clone();
    rt.sync_updated_active_preset(&updated_p1, &active);
    assert!(!rt.is_modified(&active));
    assert_eq!(rt.baseline().seek_step, 10.0);
    assert!(
        !rt.baseline()
            .disabled_plugins
            .iter()
            .any(|x| x == "ext.chat")
    );

    rt.switch_preset(&mgr, "default", &mut active, layout);
    assert_eq!(active.seek_step, 10.0);
    assert_eq!(active.disabled_plugins, vec!["ext.alpha"]);
}

#[test]
fn presets_json_sanitizes_control_and_comma_characters_in_plugin_and_layout_fields() {
    let dir = TempDir::new("sanitize");
    let presets_file = dir.join("presets.json");
    std::fs::write(
        &presets_file,
        r#"[{
            "id": "clean-test",
            "name": "My\nPreset\r\t",
            "description": "desc\u0000ok",
            "layout": {
                "layout_template": "minimal\n"
            },
            "plugins": {
                "enable_plugins": ["good.a", "bad,b", "bad\nc"],
                "disable_plugins": ["good.d", "x\ry"],
                "plugin_commands": [["good.a", "run"], ["bad,p", "cmd"], ["good.a", "bad\ncmd"]],
                "on_exit_commands": [["good.a", "stop"], ["", "stop"]]
            }
        }]"#,
    )
    .unwrap();
    let mgr = PresetManager::load_from(&presets_file);
    let preset = mgr.get("clean-test").unwrap();
    assert_eq!(preset.name, "MyPreset");
    assert_eq!(preset.description, "descok");
    assert_eq!(
        preset.layout.as_ref().unwrap().layout_template.as_deref(),
        Some("minimal")
    );
    let pl = preset.plugins.as_ref().unwrap();
    assert_eq!(pl.enable_plugins, vec!["good.a"]);
    assert_eq!(pl.disable_plugins, vec!["good.d"]);
    assert_eq!(pl.plugin_commands, vec![("good.a".into(), "run".into())]);
    assert_eq!(pl.on_exit_commands, vec![("good.a".into(), "stop".into())]);
}

#[test]
fn playback_patch_av_pro_fields_apply_promote_and_revert_cleanly() {
    let dir = TempDir::new("av-pro-runtime");
    let settings_file = dir.join("settings.conf");
    let presets_file = dir.join("presets.json");

    let mut mgr = PresetManager::load_from(&presets_file);
    let initial = Settings {
        speed: Some(1.0),
        sub_font: "PingFang SC".into(),
        sub_border_size: 2.0,
        sub_shadow_offset: 0.5,
        sub_back_opacity: 20,
        sub_ass_override: AssOverride::Scale,
        deinterlace: DeinterlaceMode::Auto,
        audio_channels: AudioChannelsMode::AutoSafe,
        audio_eq_preset: AudioEqPreset::Flat,
        ..Default::default()
    };
    initial.save_to(&settings_file).unwrap();

    let (mut active, mut rt, _) = PresetRuntime::restore_on_startup_with_path(
        &mgr,
        Settings::load_from(&settings_file),
        Some(settings_file.clone()),
    );
    let layout = PresetLayout {
        sidebar_mode: SidebarMode::Files,
        window_size: Some((1280., 720.)),
    };

    let preset_id = mgr.save_custom(WorkspacePreset {
        id: "night-av".into(),
        name: "Night AV".into(),
        description: String::new(),
        builtin: false,
        layout: None,
        playback: Some(PlaybackPatch {
            sub_font: Some("Noto\u{202E}Sans".into()),
            sub_border_size: Some(4.0),
            sub_shadow_offset: Some(2.0),
            sub_back_opacity: Some(60),
            sub_ass_override: Some(AssOverride::Force),
            deinterlace: Some(DeinterlaceMode::Yes),
            audio_channels: Some(AudioChannelsMode::Stereo),
            audio_eq_preset: Some(AudioEqPreset::LateNight),
            ..Default::default()
        }),
        plugins: None,
    });

    // 1. Entering `night-av` applies all 8 sparse fields while keeping baseline untouched.
    rt.switch_preset(&mgr, &preset_id, &mut active, layout);
    assert!(!rt.is_modified(&active));
    assert_eq!(active.sub_font, "NotoSans");
    assert_eq!(active.sub_border_size, 4.0);
    assert_eq!(active.sub_shadow_offset, 2.0);
    assert_eq!(active.sub_back_opacity, 60);
    assert_eq!(active.sub_ass_override, AssOverride::Force);
    assert_eq!(active.deinterlace, DeinterlaceMode::Yes);
    assert_eq!(active.audio_channels, AudioChannelsMode::Stereo);
    assert_eq!(active.audio_eq_preset, AudioEqPreset::LateNight);
    assert_eq!(rt.baseline().sub_font, "PingFang SC");
    assert_eq!(rt.baseline().audio_eq_preset, AudioEqPreset::Flat);

    // 2. Manual tweaks to 2 fields promote them into baseline and mark preset modified.
    active.audio_eq_preset = AudioEqPreset::Voice;
    active.sub_back_opacity = 80;
    rt.record_user_edit(&active);
    assert!(rt.is_modified(&active));
    assert_eq!(rt.baseline().audio_eq_preset, AudioEqPreset::Voice);
    assert_eq!(rt.baseline().sub_back_opacity, 80);
    assert_eq!(rt.baseline().sub_font, "PingFang SC");
    assert_eq!(rt.baseline().deinterlace, DeinterlaceMode::Auto);

    // 3. Switching back to `default` reverts untouched preset fields while keeping promoted edits.
    rt.switch_preset(&mgr, "default", &mut active, layout);
    assert_eq!(active.sub_font, "PingFang SC");
    assert_eq!(active.sub_border_size, 2.0);
    assert_eq!(active.sub_shadow_offset, 0.5);
    assert_eq!(active.sub_ass_override, AssOverride::Scale);
    assert_eq!(active.deinterlace, DeinterlaceMode::Auto);
    assert_eq!(active.audio_channels, AudioChannelsMode::AutoSafe);
    assert_eq!(active.audio_eq_preset, AudioEqPreset::Voice);
    assert_eq!(active.sub_back_opacity, 80);

    // 4. Re-entering `night-av`, editing `deinterlace`, and syncing merges cleanly.
    rt.switch_preset(&mgr, &preset_id, &mut active, layout);
    active.deinterlace = DeinterlaceMode::No;
    rt.record_user_edit(&active);
    assert!(rt.is_modified(&active));
    let playback_only = PresetCaptureScope {
        layout: false,
        playback: true,
        plugins: false,
    };
    assert!(mgr.update_from_current(
        &preset_id,
        playback_only,
        &active,
        &rt,
        SidebarMode::Files,
        None,
        1.0,
        AspectMode::Original,
    ));
    let updated = mgr.get(&preset_id).unwrap().clone();
    let updated_pb = updated.playback.as_ref().unwrap();
    assert_eq!(updated_pb.deinterlace, Some(DeinterlaceMode::No));
    assert_eq!(updated_pb.sub_font.as_deref(), Some("NotoSans"));
    assert_eq!(updated_pb.audio_eq_preset, Some(AudioEqPreset::LateNight));
    rt.sync_updated_active_preset(&updated, &active);
    assert!(!rt.is_modified(&active));
    assert_eq!(rt.baseline().deinterlace, DeinterlaceMode::Auto);
    rt.switch_preset(&mgr, "default", &mut active, layout);
    assert_eq!(active.deinterlace, DeinterlaceMode::Auto);
    rt.switch_preset(&mgr, &preset_id, &mut active, layout);
    assert_eq!(active.deinterlace, DeinterlaceMode::No);
}
