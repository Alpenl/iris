# 插件架构评审的复验记录

[返回评审](README.md) · 2026-12-23 · macOS arm64 · Rust 1.100.0

基线为 `ba017465de3c` 加当时的工作区。只检出该提交会少掉本地的 API、安装和播放仲裁改动。测试在副本里复用仓库的 Wasm、内存凭据、临时安装目录、模拟播放器与回环 HTTP 服务。四个探针是行为观察，测试框架的 `ok` 表示观察完成。以下列出的现象仍需处理或作产品决策。

## 观察结果

| 场景 | 输入和对照 | 观测 | 结论范围 |
| --- | --- | --- | --- |
| A · 更新归属 | 模拟 GitHub 的 0.0.1 → 0.0.2 手动检查。共享一个宿主和下载器，向 A 传入其他窗口正在使用该插件的集合。同步镜像，再关闭 A，传入空集合 | 同步后 A 有 `PendingPlaybackIdle(0.0.2)`，B 无卡片。B 排空事件并尝试提交 60 次后，仍为 0.0.1 | 使用两个共享窗口控制器，另有夹具持有宿主。停播通过集合模拟，未启动 GPUI 或真实播放。等待时长本身不能证明永久丢失，结论同时依据更新包的唯一持有者 |
| B · 插件按钮 | 同一个插件动作回复 `SetSpeed(1.5)` 和测试提示。分别在全新会话和手动接管倍速后调用 | 首轮收到 `SetSpeed(1.5)` 且记为自动控制。次轮播放器调用列表为空。两轮均收到提示 | 观察应用层送往播放器及界面的命令。用等价回包复现，没有运行完整 watch-stats 界面 |
| C · 区域寿命 | 单插件、单窗口、单条装饰线。打开工作台，收齐区域后调用与退出路径相同的关闭实例和释放 UI 操作。测试待机时间为 80 ms | 轮询至少 500 ms 后仍为 `Running { reasons: [ActiveUi(1)] }`，1 个节点、1 个控制实例。推进媒体后变为 `Dormant`，两者均归零 | 排除其他界面和流依赖。复现了保留实例，未实测迟到回复覆盖新图形 |
| D · 版本确认 | 从正常包原地升级到初始化正常、处理第一条命令时失败的测试包。初始状态断言为 `PendingFirstUse` | 失败时仍指向候选包，`Confirmed`、`previous_good=false`、`Failed(InvalidArgument)`、`runtime_auto_paused=true` | 验证确认时机。初始化本身失败的回滚另有正向测试。未观察到用户数据丢失 |

## 原有测试

以下命令在临时副本中运行，排除新增探针。宿主 22 项、应用 32 项、API 2 项、SDK 1 项，合计 57 项通过。没有运行全仓或双平台验收。

```sh
export CARGO_INCREMENTAL=0
cargo test --locked --offline -p iris-plugin-host --lib -- lifecycle_and_safe_mode --skip design_probe --test-threads=2
cargo test --locked --offline -p iris-app --lib -- plugins::tests::github model::tests::wave3 plugins::tests::concurrency --skip design_probe --test-threads=2
cargo test --locked --offline -p iris-api -p iris-plugin-sdk --lib -- wire_compatibility_is_independent route_selection_requires_an_in_range_manifest_index automation
```

## 复验四个场景

在有离线依赖缓存及本机测试所需库的仓库根目录运行。脚本读取下方三个 Rust 代码块，只在临时副本的对应测试模块追加探针。运行完成后临时目录会自动清理。回环 HTTP 仅用于模拟发布服务。

```sh
python3 -B - <<'PY'
from pathlib import Path
import os, re, shutil, subprocess, tempfile

doc = Path("docs/plugin-design-review/verification.md").read_text()
probes = re.findall(r"^### `(crates/[a-z0-9_./-]+\.rs)`\n\n```rust\n(.*?)^```$", doc, re.M | re.S)
assert len(probes) == 3
with tempfile.TemporaryDirectory(prefix="iris-design-review-") as tmp:
    root = Path(tmp)
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copy2(name, root)
    for name in ("crates", "examples", "Resources", "scripts", "third_party"):
        shutil.copytree(name, root / name)
    for path, code in probes:
        with (root / path).open("a") as output:
            output.write("\n" + code)
    subprocess.run(["cargo", "test", "--locked", "--offline", "-p", "iris-plugin-host",
                    "-p", "iris-app", "--lib", "design_probe", "--",
                    "--nocapture", "--test-threads=1"], cwd=root,
                   env=dict(os.environ, CARGO_TARGET_DIR=str(root / "target"), CARGO_INCREMENTAL="0"),
                   check=True)
PY
```

## 探针源码

### `crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs`

```rust
#[test]
fn design_probe_region_lifetime() {
    let dir = TestDir::new("probe-region");
    let mut installer = dir.installer();
    let reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetWorkbenchRegion {
            region_id: "marks".into(),
            generation: Generation::default(),
            nodes: vec![DecorNode::Line {
                x1: 0.,
                y1: 4.,
                x2: 100.,
                y2: 4.,
                width: 2.,
                color: Color::Accent,
                opacity: 1.,
            }],
        }],
    })
    .unwrap();
    let wasm = reply_on_tag_wasm(b"\"workben", &reply);
    let id = "vendor.wb_reg";
    let arch =
        declarative_workbench_archive(id, "1.0.0", "reg", Some(&wasm), &[Capability::ReadChapters]);
    install_user_archive(&mut installer, &arch, None, None);
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    host.set_standby_ttl(Duration::from_millis(80)).unwrap();
    wait(|| {
        ws.poll();
        ws.list().len() == 1
    });
    let wb = ws.open_workbench_instance().unwrap();
    ws.request_workbench_region(id, "marks", [200., 20.], 120., &[])
        .unwrap();
    wait(|| {
        ws.poll();
        ws.workbench_region_nodes(id, "marks").len() == 1
    });
    ws.close_workbench_instance(wb);
    ws.release_plugin_ui(id).unwrap();
    for _ in 0..100 {
        ws.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!(
        "post-close without media change: state={:?} nodes={} instances={}",
        ws.list()[0].runtime_state,
        ws.workbench_region_nodes(id, "marks").len(),
        host.telemetry().active_control_instances
    );
    ws.advance_media().unwrap();
    wait(|| {
        ws.poll();
        host.telemetry().active_control_instances == 0
            && ws.list()[0].status == PluginStatus::Dormant
    });
    eprintln!(
        "after media advance: state={:?} nodes={} instances={}",
        ws.list()[0].runtime_state,
        ws.workbench_region_nodes(id, "marks").len(),
        host.telemetry().active_control_instances
    );
    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn design_probe_first_command() {
    let dir = TestDir::new("probe-update");
    let mut installer = dir.installer();
    let id = "vendor.upg";
    let pkg = |ver: &str, wasm: Vec<u8>| {
        zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&serde_json::json!({
            "id": id, "name":"Upgrade","version":ver, "api_version":iris_api::PLUGIN_API_VERSION,
            "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["notifications"],
            "commands":[{"id":"boom","title":"Boom"}]
        })).unwrap()),("plugin.wasm",&wasm)])
    };
    let a = install_user_archive(&mut installer, &pkg("1.0.0", noop_wasm()), None, None);
    let b = install_user_archive(
        &mut installer,
        &pkg("2.0.0", trap_on_command_wasm()),
        None,
        Some((a.installation_id.clone(), a.digest)),
    );
    assert_eq!(b.commit_state, UpdateCommitState::PendingFirstUse);
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().len() == 1
    });
    ws.send_user_event(
        id,
        HostEvent::Command {
            id: "boom".into(),
            snapshot: None,
        },
    );
    wait(|| {
        ws.poll();
        ws.list()[0].runtime_auto_paused
            || ws.list()[0]
                .installed
                .as_ref()
                .is_some_and(|r| r.digest == a.digest)
    });
    let info = &ws.list()[0];
    let r = info.installed.as_ref().unwrap();
    eprintln!(
        "first command: candidate={} state={:?} previous_good={} status={:?} paused={}",
        r.digest == b.digest,
        r.commit_state,
        r.previous_good.is_some(),
        info.status,
        info.runtime_auto_paused
    );
    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}
```

### `crates/iris-app/src/plugins/tests/github.rs`

```rust
#[test]
fn design_probe_shared_update_owner() {
    let (mut rig, _release) = installed_github_demo_with_available_update();
    let id = "demo.github";
    let open = || {
        crate::plugins::PluginController::open_shared_window(
            rig.ctrl.shared_host(),
            rig.ctrl.github_updater_handle().unwrap().clone(),
            &[],
            "graphite",
            Instant::now(),
        )
    };
    let (mut a, _a_rx) = open();
    let (mut b, _b_rx) = open();
    macro_rules! context {
        () => {
            PluginContext {
                player: &mut rig.player,
                store: &mut rig.store,
                settings: &rig.settings,
                active_source: &mut rig.active_source,
                ownership: None,
            }
        };
    }
    wait_until("both catalogues", || {
        a.poll(context!(), Instant::now());
        b.poll(context!(), Instant::now());
        !a.list().is_empty() && !b.list().is_empty()
    });
    let busy = BTreeSet::from([id.to_owned()]);
    assert_eq!(
        a.check_github_updates(true, Some(id), Instant::now()),
        (true, 1)
    );
    wait_until("staged manually", || {
        a.drain_shared_github_updater_events(context!(), &busy);
        matches!(
            a.github_card_state(id),
            Some(PluginGithubCardState::PendingPlaybackIdle { .. })
        )
    });
    b.apply_github_mirror(&a.export_github_mirror());
    eprintln!(
        "after mirror: A={:?} B={:?}",
        a.github_card_state(id),
        b.github_card_state(id)
    );
    a.shutdown();
    drop(a);
    let idle = BTreeSet::new();
    for _ in 0..60 {
        b.drain_shared_github_updater_events(context!(), &idle);
        b.flush_shared_idle_github_updates(&rig.player, &idle);
        b.poll(context!(), Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!(
        "after close A and idle: B={:?}, installed={}",
        b.github_card_state(id),
        b.list()[0].manifest.as_ref().unwrap().version
    );
    b.shutdown();
}
```

### `crates/iris-app/src/plugins/tests/concurrency.rs`

```rust
#[test]
fn design_probe_user_speed_click() {
    use crate::playback::PlaybackOrchestrator;
    use iris_core::ownership::ControlledStateKey;
    let reply = serde_json::to_string(&Reply::Ok {
        ok: vec![
            HostCommand::SetSpeed { speed: 1.5 },
            HostCommand::ShowToast {
                message: "speed-ack".into(),
            },
        ],
    })
    .unwrap();
    let empty = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
    let wat = build_routed_wat(&[(b"speed_1_", &reply)], &empty);
    let id = "demo.actions";
    let zip = package_zip(
        id,
        &[Capability::ControlPlayback, Capability::Notifications],
        &[],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("probe-user-click");
    rig.install_zip(id, &zip);
    for manual in [false, true] {
        let mut playback =
            PlaybackOrchestrator::new(super::support::FakePlayer::default(), Instant::now());
        if manual {
            playback.record_user_ownership(ControlledStateKey::PlaybackSpeed);
        }
        macro_rules! context {
            () => {{
                let (player, ownership) = playback.session_and_ownership_mut();
                PluginContext {
                    player,
                    store: &mut rig.store,
                    settings: &rig.settings,
                    active_source: &mut rig.active_source,
                    ownership: Some(ownership),
                }
            }};
        }
        rig.ctrl
            .invoke_widget_action(context!(), id, "speed_1_5x", None, Instant::now());
        wait_until("feedback", || {
            let batch = rig.ctrl.poll(context!(), Instant::now());
            batch.effects.iter().any(|e|matches!(e,PluginSideEffect::ShowToast{message,..} if message.contains("speed-ack")))
        });
        eprintln!(
            "click after manual={manual}: player ops={:?}, feedback=true, automated={}",
            playback.session().ops,
            playback.is_speed_owned_by_automation()
        );
    }
}
```
