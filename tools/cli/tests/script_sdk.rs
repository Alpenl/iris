//! Comprehensive integration tests for Batch 3 WS-C:
//! - Zero-external-tool authoring for `config`, `js`, `counter` (single-file & package)
//! - Deterministic `build` & `pack` (`plugin.json` + `plugin.js`) with `runtime_executed: false`
//! - Real sandboxed `dev` execution (`runtime_executed: true`), `--invoke` callbacks,
//!   permission enforcement (`--grant` / `--no-grants`), and `--watch` hot reload
//!   (valid reload, syntax error rollback, privilege expansion rejection)
//! - Real sandboxed `test` (`runtime_executed: true`): dual-window media counter,
//!   late-callback rejection (`ScriptError::Closed`), permission refusal, sandbox limits
//! - Offline Deno TS/JSX/TSX transpilation -> build -> pack -> zero-Deno archive run
//!   (runs automatically when pinned Deno 2.9.9 is present; gracefully skipped otherwise).
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Cursor, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};
use zip::ZipArchive;

static SERIAL: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let id = SERIAL.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("iris-sdk-wsc-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn save(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        let target = self.0.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let stage = self
            .0
            .join(format!(".stage-{}", SERIAL.fetch_add(1, Ordering::Relaxed)));
        fs::write(&stage, bytes).unwrap();
        fs::rename(stage, target).unwrap();
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_iris-cli"));
        cmd.current_dir(&self.0)
            .env_clear()
            .args(args)
            .stdin(Stdio::null());
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        cmd
    }

    fn run(&self, args: &[&str], expected_code: i32) -> Value {
        let output = self.cli(args).output().unwrap();
        assert!(
            output.stderr.is_empty(),
            "{args:?} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let report: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON for {args:?}: {e}\n{stdout}"));
        assert_eq!(
            output.status.code(),
            Some(expected_code),
            "{args:?}: {report}"
        );
        assert!(
            !stdout.contains("iris-sdk-wsc-"),
            "local temp path leaked in {args:?}: {stdout}"
        );
        report
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn find_pinned_deno() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = std::env::var_os("IRIS_DENO_BIN") {
        candidates.push(PathBuf::from(explicit));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/deno"));
    candidates.push(PathBuf::from("/usr/local/bin/deno"));
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            candidates.push(dir.join(if cfg!(windows) { "deno.exe" } else { "deno" }));
        }
    }
    for candidate in candidates {
        if !candidate.is_absolute() || !candidate.is_file() {
            continue;
        }
        let Ok(out) = Command::new(&candidate).arg("--version").output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if text.starts_with("deno 2.9.9 (stable,") && text.contains("typescript 6.0.3") {
            return Some(candidate);
        }
    }
    None
}

fn read_archive_entry(archive_path: &Path, entry_name: &str) -> String {
    let data = fs::read(archive_path).unwrap();
    let mut zip = ZipArchive::new(Cursor::new(data)).unwrap();
    let mut entry = zip.by_name(entry_name).unwrap();
    let mut out = String::new();
    entry.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn viewer_requires_a_real_read_and_a_host_displayable_page() {
    let ws = Workspace::new();
    let header = r#"// @iris {"id":"demo.viewer","contributes":{"viewers":[{"id":"page","extensions":["srt"],"intents":["view"]}]}}"#;
    for body in [
        "return 'ignored the resource';",
        "view.resource.readText({maxBytes:0}); return 'invalid read';",
        "view.resource.readText(); return ' ';",
        "view.resource.readText(); return 'x'.repeat(32769);",
        "view.resource.readText(); return {title:'x'.repeat(129),body:'ok'};",
    ] {
        ws.save(
            "viewer.js",
            format!("{header}\nexport function open(view) {{ {body} }}"),
        );
        assert_eq!(
            ws.run(&["check", "viewer.js"], 0)["runtime_executed"],
            false
        );
        for cmd in ["dev", "test"] {
            let rejected = ws.run(&[cmd, "viewer.js"], 1);
            assert_eq!(rejected["runtime_executed"], true, "{body} {rejected}");
            assert!(!rejected.to_string().contains("ignored the resource"));
        }
    }
}

#[test]
fn viewer_custom_samples_round_trip_without_tools_or_paths_and_reset_on_each_open() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "viewer", "pages.js"], 0);
    let ready = ws.run(&["dev", "pages.js"], 0);
    assert_eq!(ready["grants"], json!(["read_selected_resource"]));
    assert!(
        ready["runtime"]["viewer_blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("First caption")
    );
    ws.save("local.SRT", "1\r\nfirst line\r\n\r\n2\r\nnext line\r\n");
    let plain = ws
        .cli(&[
            "preview",
            "--plain",
            "--sample-file",
            "local.SRT",
            "pages.js",
        ])
        .output()
        .unwrap();
    assert!(plain.status.success(), "{plain:?}");
    let page = String::from_utf8(plain.stdout).unwrap();
    assert!(page.contains("1\nfirst line") && page.contains("2\nnext line"));

    let script = r#"// @iris {"id":"demo.notes","name":"Notes","contributes":{"viewers":[{"id":"page","extensions":["notes"],"magic_hex":"424f4f4b23","intents":["view"]}]}}
export function open(view) {
  const head = view.resource.readText({maxBytes: 6});
  const rest = view.resource.readText({maxBytes: 16});
  return {title: "Page", body: head + "/" + rest + "/" + view.resource.readText()};
}"#;
    ws.save("pages.js", script);
    ws.save("private-sample", "BOOK#初页");
    let checked = ws.run(&["check", "pages.js"], 0);
    assert_eq!(checked["viewer"]["magic_hex"], "424f4f4b23");
    assert_eq!(checked["runtime_executed"], false);
    let built = ws.run(&["build", "--out", "built", "pages.js"], 0);
    let packed = ws.run(&["pack", "--out", "dist", "pages.js"], 0);
    assert_eq!(packed["viewer"], checked["viewer"]);
    assert_eq!(built["viewer"], checked["viewer"]);
    let hash = packed["sha256"].as_str().unwrap();
    let archive = format!("dist/{}", packed["archive"].as_str().unwrap());
    for args in [
        vec!["pages.js"],
        vec!["built"],
        vec!["--sha256", hash, &archive],
    ] {
        for cmd in ["dev", "preview", "test"] {
            let mut command = vec![cmd, "--sample-file", "private-sample"];
            if cmd != "test" {
                command.extend(["--invoke", "open"]);
            }
            command.extend(args.iter().copied());
            let report = ws.run(&command, 0);
            assert_eq!(report["runtime_executed"], true);
            let execution = if cmd == "test" {
                assert_eq!(
                    report["checks"]["dual_window_viewer"]["window2_reopened"],
                    true
                );
                assert_eq!(
                    report["checks"]["permission_refusal_before_grant"]["denied_without_grant"],
                    true
                );
                &report["checks"]["semantic_controls_and_execution"]
            } else {
                assert_eq!(report["runtime"]["instance_open"], false);
                &report["runtime"]
            };
            assert_eq!(execution["viewer_blocks"][0]["text"], "BOOK#/初页/");
            assert!(!report.to_string().contains("private-sample"));
        }
    }
    ws.save("wrong.notes", "private-content");
    for cmd in ["dev", "preview", "test"] {
        let issue = ws.run(&[cmd, "--sample-file", "wrong.notes", "built"], 1);
        assert_eq!(issue["diagnostics"][0]["field"], "sample_file");
        assert!(!issue.to_string().contains("private-content"));
        assert!(!issue.to_string().contains("wrong.notes"));
        ws.run(&[cmd, "pages.js"], 1);
        ws.run(
            &[
                cmd,
                "--sample-file",
                "private-sample",
                "--sha256",
                &"0".repeat(64),
                &archive,
            ],
            1,
        );
    }
}

#[test]
fn viewer_watch_pins_the_selected_bytes_and_retains_the_last_deliverable_page() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "viewer", "pages.js"], 0);
    let script = fs::read_to_string(ws.0.join("pages.js")).unwrap();
    ws.save("chosen.srt", "Original");
    let mut proc = ws
        .cli(&[
            "dev",
            "--watch",
            "15",
            "--stop-file",
            "stop",
            "--sample-file",
            "chosen.srt",
            "pages.js",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(proc.stdout.take().unwrap()).lines();
    let mut event = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
    let first = event();
    assert_eq!(first["state"], "ready");
    ws.save("chosen.srt", "replacement-not-authorized");
    ws.save("pages.js", script.replace(r#""srt""#, r#""other""#));
    let rejected = event();
    assert_eq!(rejected["state"], "rejected");
    assert_eq!(rejected["revision"], 1);
    assert_eq!(rejected["runtime"], first["runtime"]);
    ws.save(
        "pages.js",
        script.replace("view.ui.text(block)", "view.ui.text('Next: ' + block)"),
    );
    let next = event();
    assert_eq!(next["state"], "reloaded");
    assert_eq!(
        next["runtime"]["viewer_blocks"][0]["text"],
        "Next: Original"
    );
    assert!(!next.to_string().contains("replacement-not-authorized"));
    ws.save("stop", "");
    assert_eq!(event()["state"], "stopped");
    assert!(proc.wait().unwrap().success());
}

#[test]
fn viewer_contract_requires_an_unlinked_path_through_every_directory() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "viewer", "reader.js"], 0);
    ws.save("data/part/chosen.srt", "Synthetic sample");
    let direct = ws.0.join("data/part/chosen.srt");
    // macOS may expose the temp directory through /var -> /private/var.
    // Windows canonicalize adds a device prefix outside local CLI syntax.
    #[cfg(unix)]
    let direct = direct.canonicalize().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("data", ws.0.join("link")).unwrap();
    for cmd in ["dev", "preview", "test"] {
        for path in ["data/part/chosen.srt", direct.to_str().unwrap()] {
            let good = ws.run(&[cmd, "--sample-file", path, "reader.js"], 0);
            assert!(good.to_string().contains("Synthetic sample"));
        }
        #[cfg(unix)]
        for path in ["link/part/chosen.srt", "link/../data/part/chosen.srt"] {
            let bad = ws.run(&[cmd, "--sample-file", path, "reader.js"], 1);
            assert_eq!(bad["diagnostics"][0]["field"], "sample_file");
            assert_eq!(bad["runtime_executed"], false);
            assert!(!bad.to_string().contains("Synthetic sample"));
        }
    }
}

#[test]
fn viewer_sample_rejects_unsafe_inputs_mismatches_and_read_budget_overruns() {
    let ws = Workspace::new();
    let header = r#"// @iris {"id":"demo.viewer","contributes":{"viewers":[{"id":"page","extensions":["srt"],"intents":["view"]}]}}"#;
    let source =
        format!("{header}\nexport function open(view) {{ return view.resource.readText(); }}");
    ws.save("viewer.js", &source);
    ws.save("private.srt", "chosen sample");
    ws.save("bad.srt", [0xff, 0xfe]);
    ws.save("empty.srt", "");
    ws.save("mismatch.bin", "chosen sample");
    fs::File::create(ws.0.join("large.srt"))
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    ws.run(&["create", "--template", "counter", "counter"], 0);
    ws.run(&["create", "--template", "config", "preset"], 0);
    for cmd in ["dev", "test"] {
        for file in [
            "bad.srt",
            "empty.srt",
            "mismatch.bin",
            "large.srt",
            "absent.srt",
            "counter",
        ] {
            let report = ws.run(&[cmd, "--sample-file", file, "viewer.js"], 1);
            assert!(!report.to_string().contains("chosen sample"));
        }
        for bad in [
            "https://example.invalid/sample.srt",
            "//host/share/sample.srt",
            "--watch",
        ] {
            ws.run(&[cmd, "--sample-file", bad, "viewer.js"], 2);
        }
        ws.run(
            &[
                cmd,
                "--sample-file",
                "private.srt",
                "--sample-file",
                "private.srt",
                "viewer.js",
            ],
            2,
        );
        for other in ["counter", "preset"] {
            ws.run(&[cmd, "--sample-file", "private.srt", other], 1);
        }
    }
    let denied = ws.run(
        &[
            "dev",
            "--no-grants",
            "--sample-file",
            "absent.srt",
            "viewer.js",
        ],
        1,
    );
    assert_eq!(denied["diagnostics"][0]["field"], "permissions");
    ws.run(
        &[
            "test",
            "--expect-position",
            "5",
            "--sample-file",
            "private.srt",
            "preset",
        ],
        2,
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("private.srt", ws.0.join("link.srt")).unwrap();
        ws.run(&["dev", "--sample-file", "link.srt", "viewer.js"], 1);
    }
    ws.save("viewer.js", format!(
        "{header}\nexport function open(view) {{ for (let i=0; i<9; i++) view.resource.readText({{maxBytes:1}}); return 'ok'; }}"
    ));
    for cmd in ["dev", "test"] {
        let issue = ws.run(&[cmd, "--sample-file", "private.srt", "viewer.js"], 1);
        assert_eq!(issue["diagnostics"][0]["field"], "sandbox");
    }
}

#[test]
fn viewer_header_check_and_pack_agree_on_selectors_and_permissions() {
    let ws = Workspace::new();
    let valid = r#"// @iris {"id":"demo.viewer","permissions":["read_selected_resource"],"contributes":{"viewers":[{"id":"page","magic_hex":"4162","intents":["view"]}]}}
export function open(view) { return view.resource.readText(); }"#;
    ws.save("viewer.js", valid);
    ws.save("no-extension", "Abc");
    ws.run(&["test", "--sample-file", "no-extension", "viewer.js"], 0);
    ws.run(&["create", "--template", "counter", "unbound"], 0);
    ws.save(
        "unbound/plugin.js",
        "export function open(view){ return view.resource.readText(); }",
    );
    for cmd in ["check", "lint", "dev", "test"] {
        let report = ws.run(&[cmd, "unbound"], 1);
        assert_eq!(report["runtime_executed"], false);
        assert_eq!(report["diagnostics"][0]["field"], "entry");
    }
    for bad in [
        "// @iris {\"id\":\"demo.command\"}\nexport function activate() {} export function open(view) { return view.resource.readText(); }".into(),
        valid.replace("4162", "4"),
        valid.replace("4162", "FF"),
        valid.replace(r#""read_selected_resource""#, ""),
        valid.replace(r#""magic_hex":"4162","#, ""),
        valid.replace(
            r#""view"]}"#,
            r#""view"]},{"id":"extra","extensions":["srt"],"intents":["view"]}"#,
        ),
    ] {
        ws.save("viewer.js", bad);
        for cmd in ["check", "lint"] {
            assert_eq!(ws.run(&[cmd, "viewer.js"], 1)["runtime_executed"], false);
        }
        ws.run(&["pack", "--out", "rejected", "viewer.js"], 1);
        assert!(!ws.0.join("rejected").exists());
    }
}

#[test]
fn zero_tool_counter_and_js_create_check_build_pack_and_archive_roundtrip() {
    let ws = Workspace::new();

    // 1. Create counter package, single-file counter.js, single-file mark.js, and config.
    ws.run(&["create", "--template", "counter", "counter"], 0);
    ws.run(&["create", "--template", "counter", "counter.js"], 0);
    ws.run(&["create", "--template", "js", "mark.js"], 0);
    ws.run(&["create", "--template", "config", "review"], 0);

    // 2. lint and check are strictly runtime_executed: false across all zero-tool starters.
    for target in ["counter", "counter.js", "mark.js", "review"] {
        let lint = ws.run(&["lint", target], 0);
        assert_eq!(lint["runtime_executed"], false, "lint {target}");
        let check = ws.run(&["check", target], 0);
        assert_eq!(check["runtime_executed"], false, "check {target}");
    }

    // 3. build produces unpacked V2 directory + SHA256SUMS without execution.
    let built = ws.run(&["build", "--out", "built-counter", "counter"], 0);
    assert_eq!(built["scope"], "local_v2_build");
    assert_eq!(built["runtime_executed"], false);
    assert_eq!(built["entry"], "plugin.js");
    assert_eq!(built["script_check"], "compiled_ast_sandbox");
    assert!(ws.0.join("built-counter/plugin.json").is_file());
    assert!(ws.0.join("built-counter/plugin.js").is_file());
    assert!(ws.0.join("built-counter/SHA256SUMS").is_file());
    ws.run(&["check", "built-counter"], 0);

    // 4. pack produces deterministic Stored ZIP + SHA256SUMS for counter package, counter.js, and mark.js.
    let pack1 = ws.run(&["pack", "--out", "dist1", "counter"], 0);
    let pack2 = ws.run(&["pack", "--out", "dist2", "counter"], 0);
    assert_eq!(
        pack1["sha256"], pack2["sha256"],
        "pack must be deterministic"
    );
    assert_eq!(pack1["runtime_executed"], false);
    assert_eq!(pack1["entry"], "plugin.js");
    assert_eq!(pack1["script_check"], "compiled_ast_sandbox");
    assert_eq!(pack1["minimum_api"], "0.0.10");
    assert_eq!(pack1["version"], "0.0.1");
    assert_eq!(pack1["archive"], "demo.counter-v0.0.1.irisplugin");

    let archive_rel = "dist1/demo.counter-v0.0.1.irisplugin";
    let archive_path = ws.0.join(archive_rel);
    let hash = pack1["sha256"].as_str().unwrap().to_owned();
    assert_eq!(
        fs::read_to_string(ws.0.join("dist1/SHA256SUMS")).unwrap(),
        format!("{hash}  demo.counter-v0.0.1.irisplugin\n")
    );

    // Inspect exact archive contents: V2 manifest + plugin.js.
    let manifest: Value =
        serde_json::from_str(&read_archive_entry(&archive_path, "plugin.json")).unwrap();
    assert_eq!(manifest["id"], "demo.counter");
    assert_eq!(manifest["version"], "0.0.1");
    assert_eq!(manifest["protocol"], 2);
    assert_eq!(manifest["abi"], 2);
    assert_eq!(manifest["api_version"], "0.0.10");
    assert_eq!(manifest["entry"], "plugin.js");
    assert_eq!(
        manifest["permissions"],
        json!(["read_state", "notifications", "ui_sidebar"])
    );
    let plugin_js = read_archive_entry(&archive_path, "plugin.js");
    assert!(plugin_js.contains("export function run(iris)"));
    assert!(plugin_js.contains("export function panel(ui, iris)"));

    // Pack single-file counter.js and mark.js as well.
    let pack_single = ws.run(&["pack", "--out", "dist-single", "counter.js"], 0);
    assert_eq!(pack_single["archive"], "demo.counter-v0.0.1.irisplugin");
    assert_eq!(pack_single["runtime_executed"], false);
    let pack_mark = ws.run(&["pack", "--out", "dist-mark", "mark.js"], 0);
    assert_eq!(pack_mark["archive"], "demo.mark-v0.0.1.irisplugin");
    assert_eq!(pack_mark["permissions"], json!(["annotations"]));
    assert_eq!(pack_mark["runtime_executed"], false);

    // 5. Delete source tree completely, then check/dev/test the packed archive with ZERO external tools!
    fs::remove_dir_all(ws.0.join("counter")).unwrap();
    let checked = ws.run(&["check", "--sha256", &hash, archive_rel], 0);
    assert_eq!(checked["digest_matched"], true);
    assert_eq!(checked["runtime_executed"], false);
    assert_eq!(checked["script_check"], "compiled_ast_sandbox");

    let dev = ws.run(
        &[
            "dev",
            "--sha256",
            &hash,
            "--invoke",
            "counter.increment",
            archive_rel,
        ],
        0,
    );
    assert_eq!(dev["runtime_executed"], true);
    assert_eq!(dev["runtime"]["media_state"]["clicks"], 1);
    assert_eq!(dev["runtime"]["toasts"], json!(["本次播放已计数 1 次"]));
    assert_eq!(dev["preview"]["controls"][0]["label"], "Count: 1");

    let tested = ws.run(&["test", "--sha256", &hash, archive_rel], 0);
    assert_eq!(tested["runtime_executed"], true);
    assert_eq!(tested["checks"]["dual_window_media_state"]["passed"], true);
    assert_eq!(
        tested["checks"]["dual_window_media_state"]["window1_first"]["clicks"],
        1
    );
    assert_eq!(
        tested["checks"]["dual_window_media_state"]["window1_after_seek"]["clicks"],
        2
    );
    assert_eq!(
        tested["checks"]["dual_window_media_state"]["window2_first"]["clicks"],
        1
    );
    assert_eq!(
        tested["checks"]["dual_window_media_state"]["window1_after_reopen"]["clicks"],
        1
    );
}

#[test]
fn dev_executes_interactive_callbacks_and_enforces_permissions_before_grant() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "counter", "counter"], 0);
    ws.run(&["create", "--template", "js", "mark.js"], 0);

    // Initial render of counter panel.
    let initial = ws.run(&["dev", "counter"], 0);
    assert_eq!(initial["runtime_executed"], true);
    assert_eq!(initial["scope"], "script_dev_session");
    assert_eq!(initial["preview"]["controls"][0]["id"], "counter.status");
    assert_eq!(initial["preview"]["controls"][0]["label"], "Count: 0");
    assert_eq!(initial["preview"]["controls"][1]["id"], "counter.increment");
    assert_eq!(
        initial["preview"]["controls"][1]["label"],
        "Increment Counter"
    );
    assert_eq!(initial["preview"]["focus"], "counter.increment");

    // Repeated interactive callback invocations update media state, toasts, and re-rendered label.
    let clicked = ws.run(
        &[
            "dev",
            "--invoke",
            "counter.increment",
            "--invoke",
            "counter.increment",
            "counter",
        ],
        0,
    );
    assert_eq!(clicked["runtime_executed"], true);
    assert_eq!(clicked["runtime"]["media_state"]["clicks"], 2);
    assert_eq!(
        clicked["runtime"]["toasts"],
        json!(["本次播放已计数 1 次", "本次播放已计数 2 次"])
    );
    assert_eq!(clicked["preview"]["controls"][0]["label"], "Count: 2");
    assert_eq!(
        clicked["runtime"]["invocations"].as_array().unwrap().len(),
        2
    );

    // Permission enforcement: --no-grants denies execution with zero side effects.
    let denied_all = ws.run(&["dev", "--no-grants", "counter"], 1);
    assert_eq!(denied_all["runtime_executed"], true);
    assert_eq!(denied_all["diagnostics"][0]["field"], "permissions");
    assert_eq!(denied_all["diagnostics"][0]["code"], "IRIS-PLUGIN-001");

    // Partial grants (ui_sidebar + read_state, missing notifications): callback toast MUST fail!
    let denied_toast = ws.run(
        &[
            "dev",
            "--grant",
            "ui_sidebar",
            "--grant",
            "read_state",
            "--invoke",
            "counter.increment",
            "counter",
        ],
        1,
    );
    assert_eq!(denied_toast["runtime_executed"], true);
    assert_eq!(denied_toast["diagnostics"][0]["field"], "permissions");

    // Undeclared --grant must be rejected before instantiating the script (matching host Session::check).
    let denied_undeclared = ws.run(&["dev", "--grant", "annotations", "counter"], 1);
    assert_eq!(denied_undeclared["runtime_executed"], false);
    assert_eq!(denied_undeclared["diagnostics"][0]["field"], "permissions");
    assert_eq!(
        denied_undeclared["diagnostics"][0]["code"],
        "IRIS-PLUGIN-001"
    );

    // Single-file mark.js also refuses execution when --no-grants is passed.
    let denied_mark = ws.run(&["dev", "--no-grants", "mark.js"], 1);
    assert_eq!(denied_mark["runtime_executed"], true);
    assert_eq!(denied_mark["diagnostics"][0]["field"], "permissions");

    // Emitting a control without an accessible name fails the semantic control gate (IRIS-UI-002).
    ws.save(
        "blank-label.js",
        r#"// @iris {"id":"demo.blank","permissions":["ui_sidebar"]}
export function panel(ui) {
  return createElement(ui.Button, { id: "bad", label: "   ", onClick: () => {} });
}
"#,
    );
    let bad_label = ws.run(&["dev", "blank-label.js"], 1);
    assert_eq!(bad_label["diagnostics"][0]["code"], "IRIS-UI-002");
}

#[test]
fn dev_watch_hot_reload_handles_valid_edit_syntax_error_and_privilege_expansion_zero_deno() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "counter", "counter"], 0);
    let orig_manifest = fs::read(ws.0.join("counter/plugin.json")).unwrap();
    let orig_js = fs::read_to_string(ws.0.join("counter/plugin.js")).unwrap();

    let mut proc = ws
        .cli(&[
            "dev",
            "--watch",
            "20",
            "--stop-file",
            "stop",
            "--invoke",
            "counter.increment",
            "counter",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(proc.stdout.take().unwrap()).lines();
    let mut next_event = || -> Value {
        let line = lines.next().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // 1. Initial live instance ready (revision 1).
    let ready = next_event();
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["revision"], 1);
    assert_eq!(ready["runtime_executed"], true);
    assert_eq!(ready["runtime"]["instance_open"], true);
    assert_eq!(
        ready["preview"]["controls"][1]["label"],
        "Increment Counter"
    );
    assert_eq!(ready["runtime"]["toasts"], json!(["本次播放已计数 1 次"]));

    // 2. Valid edit to plugin.js reloads a fresh ScriptInstance (revision 2).
    let updated_js = orig_js
        .replace("Increment Counter", "Count +1")
        .replace("本次播放已计数 ${count} 次", "Live count ${count}");
    ws.save("counter/plugin.js", &updated_js);
    let reloaded = next_event();
    assert_eq!(reloaded["state"], "reloaded");
    assert_eq!(reloaded["revision"], 2);
    assert_eq!(reloaded["runtime_executed"], true);
    assert_eq!(reloaded["runtime"]["instance_open"], true);
    assert_eq!(reloaded["preview"]["controls"][1]["label"], "Count +1");
    assert_eq!(reloaded["runtime"]["toasts"], json!(["Live count 1"]));
    let live_rev2_preview = reloaded["preview"].clone();
    let live_rev2_runtime = reloaded["runtime"].clone();

    // 3. Syntax error in plugin.js is rejected while keeping revision 2 live instance intact!
    ws.save("counter/plugin.js", "export function run( { broken");
    let syntax_err = next_event();
    assert_eq!(syntax_err["state"], "rejected");
    assert_eq!(syntax_err["revision"], 2);
    assert_eq!(syntax_err["ok"], false);
    assert_eq!(syntax_err["runtime_executed"], true);
    assert_eq!(syntax_err["preview"], live_rev2_preview);
    assert_eq!(syntax_err["runtime"], live_rev2_runtime);
    assert_eq!(syntax_err["runtime"]["instance_open"], true);

    // Restore valid rev 2 source -> emits restored.
    ws.save("counter/plugin.js", &updated_js);
    let restored1 = next_event();
    assert_eq!(restored1["state"], "restored");
    assert_eq!(restored1["revision"], 2);
    assert_eq!(restored1["ok"], true);

    // 4. Privilege expansion (adding unapproved `control_playback`) is rejected keeping rev 2 alive!
    let mut escalated: Value = serde_json::from_slice(&orig_manifest).unwrap();
    escalated["permissions"] = json!([
        "read_state",
        "notifications",
        "ui_sidebar",
        "control_playback"
    ]);
    ws.save(
        "counter/plugin.json",
        serde_json::to_vec(&escalated).unwrap(),
    );
    let perm_err = next_event();
    assert_eq!(perm_err["state"], "rejected");
    assert_eq!(perm_err["revision"], 2);
    assert_eq!(perm_err["ok"], false);
    assert_eq!(perm_err["diagnostics"][0]["field"], "permissions");
    assert_eq!(perm_err["preview"], live_rev2_preview);
    assert_eq!(perm_err["runtime"], live_rev2_runtime);
    assert_eq!(perm_err["runtime"]["instance_open"], true);

    // Restore original manifest -> restored.
    ws.save("counter/plugin.json", &orig_manifest);
    let restored2 = next_event();
    assert_eq!(restored2["state"], "restored");
    assert_eq!(restored2["revision"], 2);

    // 5. Clean stop.
    ws.save("stop", "done");
    let stopped = next_event();
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(stopped["stop_reason"], "cancelled");
    assert_eq!(stopped["revision"], 2);
    let exit = proc.wait().unwrap();
    assert!(exit.success());
}

#[test]
fn dev_watch_single_file_js_rejects_privilege_expansion_and_syntax_errors_zero_deno() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "counter", "counter.js"], 0);
    let orig = fs::read_to_string(ws.0.join("counter.js")).unwrap();

    let mut proc = ws
        .cli(&["dev", "--watch", "20", "--stop-file", "stop", "counter.js"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(proc.stdout.take().unwrap()).lines();
    let mut next_event =
        || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };

    let ready = next_event();
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["revision"], 1);
    assert_eq!(ready["runtime_executed"], true);

    // Privilege expansion in single-file // @iris header is rejected keeping rev 1 alive.
    let escalated = orig.replace(
        r#""permissions":["read_state","notifications","ui_sidebar"]"#,
        r#""permissions":["read_state","notifications","ui_sidebar","annotations"]"#,
    );
    ws.save("counter.js", &escalated);
    let rejected = next_event();
    assert_eq!(rejected["state"], "rejected");
    assert_eq!(rejected["revision"], 1);
    assert_eq!(rejected["diagnostics"][0]["field"], "permissions");
    assert_eq!(rejected["preview"], ready["preview"]);

    ws.save("counter.js", &orig);
    assert_eq!(next_event()["state"], "restored");

    ws.save("stop", "done");
    assert_eq!(next_event()["stop_reason"], "cancelled");
    assert!(proc.wait().unwrap().success());
}

#[test]
fn test_subcommand_verifies_dual_window_late_callback_permissions_and_hostile_scripts() {
    let ws = Workspace::new();
    ws.run(&["create", "--template", "counter", "counter"], 0);
    ws.run(&["create", "--template", "counter", "counter.js"], 0);
    ws.run(&["create", "--template", "js", "mark.js"], 0);

    for target in ["counter", "counter.js", "mark.js"] {
        let report = ws.run(&["test", target], 0);
        assert_eq!(report["scope"], "script_sandbox_test", "{target}");
        assert_eq!(report["runtime_executed"], true, "{target}");
        assert_eq!(
            report["checks"]["permission_refusal_before_grant"]["passed"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["permission_refusal_before_grant"]["denied_without_grant"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["permission_refusal_before_grant"]["side_effects"], 0,
            "{target}"
        );
        assert_eq!(
            report["checks"]["semantic_controls_and_execution"]["passed"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["dual_window_media_state"]["passed"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["late_callback_after_close"]["passed"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["late_callback_after_close"]["error"], "Closed",
            "{target}"
        );
        assert_eq!(
            report["checks"]["late_callback_after_close"]["side_effects"], 0,
            "{target}"
        );
        assert_eq!(
            report["checks"]["sandbox_isolation"]["passed"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["sandbox_isolation"]["fuel_trap"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["sandbox_isolation"]["oom_trap"], true,
            "{target}"
        );
        assert_eq!(
            report["checks"]["sandbox_isolation"]["forbidden_globals_blocked"],
            json!(["Deno", "fetch"]),
            "{target}"
        );
        assert_eq!(
            report["checks"]["sandbox_isolation"]["prototype_escape_blocked"], true,
            "{target}"
        );
    }

    // Hostile user scripts must fail safely:
    // 1. Infinite loop passes static check (zero execution) and traps in `test`.
    ws.save(
        "infinite.js",
        r#"// @iris {"id":"demo.loop","contributes":{"commands":["demo.loop"]}}
export function activate() {
  while (true) {}
}
"#,
    );
    let check_loop = ws.run(&["check", "infinite.js"], 0);
    assert_eq!(check_loop["runtime_executed"], false);
    let test_loop = ws.run(&["test", "infinite.js"], 1);
    assert_eq!(test_loop["runtime_executed"], true);
    assert_eq!(test_loop["diagnostics"][0]["field"], "sandbox");

    // 2. OOM allocation bomb traps cleanly in `test`.
    ws.save(
        "oom.js",
        r#"// @iris {"id":"demo.oom","contributes":{"commands":["demo.oom"]}}
export function activate() {
  return "x".repeat(1000000);
}
"#,
    );
    let test_oom = ws.run(&["test", "oom.js"], 1);
    assert_eq!(test_oom["runtime_executed"], true);
    assert_eq!(test_oom["diagnostics"][0]["field"], "sandbox");

    // 3. Forbidden globals & prototype escapes rejected statically during check & pack.
    for (name, body) in [
        (
            "deno-escape.js",
            "export function activate() { return Deno; }",
        ),
        (
            "fetch-escape.js",
            r#"export function activate() { return fetch("https://example.invalid"); }"#,
        ),
        (
            "proto-escape.js",
            "export function activate(o) { return o.__proto__; }",
        ),
    ] {
        ws.save(
            name,
            format!(
                "// @iris {{\"id\":\"demo.bad\",\"contributes\":{{\"commands\":[\"demo.bad\"]}}}}\n{body}\n"
            ),
        );
        let err = ws.run(&["check", name], 1);
        assert_eq!(err["runtime_executed"], false, "{name}");
        assert_eq!(err["diagnostics"][0]["code"], "IRIS-PLUGIN-001", "{name}");
    }
}

#[test]
fn deno_offline_ts_jsx_tsx_build_pack_dev_watch_and_test() {
    let Some(deno_path) = find_pinned_deno() else {
        // Gracefully skip on environments without pinned Deno 2.9.9 (e.g. Vicon Windows).
        return;
    };
    let deno = deno_path.to_str().unwrap();
    let ws = Workspace::new();

    // 1. Standard ts, jsx, tsx templates: create -> lint -> fmt --check -> check -> build -> pack -> zero-Deno archive run!
    for (tpl, expected_id) in [
        ("ts", "demo.mark"),
        ("jsx", "demo.panel"),
        ("tsx", "demo.panel"),
    ] {
        ws.run(&["create", "--template", tpl, tpl], 0);
        assert_eq!(
            ws.run(&["lint", "--deno", deno, tpl], 0)["runtime_executed"],
            false
        );
        assert_eq!(
            ws.run(&["fmt", "--check", "--deno", deno, tpl], 0)["runtime_executed"],
            false
        );
        assert_eq!(
            ws.run(&["check", "--deno", deno, tpl], 0)["runtime_executed"],
            false
        );

        let build_out = format!("built-{tpl}");
        let built = ws.run(&["build", "--out", &build_out, "--deno", deno, tpl], 0);
        assert_eq!(built["runtime_executed"], false);
        assert_eq!(built["id"], expected_id);
        assert_eq!(built["entry"], "plugin.js");
        // Built directory needs ZERO Deno afterwards!
        assert_eq!(ws.run(&["check", &build_out], 0)["runtime_executed"], false);
        assert_eq!(ws.run(&["test", &build_out], 0)["runtime_executed"], true);

        let pack_out = format!("dist-{tpl}");
        let packed = ws.run(&["pack", "--out", &pack_out, "--deno", deno, tpl], 0);
        assert_eq!(packed["runtime_executed"], false);
        assert_eq!(packed["id"], expected_id);
        assert_eq!(packed["entry"], "plugin.js");
        let hash = packed["sha256"].as_str().unwrap();
        let archive = format!("{pack_out}/{expected_id}-v0.0.1.irisplugin");

        // Packed archive runs with ZERO Deno!
        let checked = ws.run(&["check", "--sha256", hash, &archive], 0);
        assert_eq!(checked["digest_matched"], true);
        assert_eq!(checked["runtime_executed"], false);

        let dev_args: Vec<&str> = if tpl == "ts" {
            vec!["dev", "--sha256", hash, &archive]
        } else {
            vec!["dev", "--sha256", hash, "--invoke", "mark", &archive]
        };
        let dev = ws.run(&dev_args, 0);
        assert_eq!(dev["runtime_executed"], true);
        assert_eq!(dev["runtime"]["commands"], json!(["bookmark.add"]));

        let tested = ws.run(&["test", "--sha256", hash, &archive], 0);
        assert_eq!(tested["runtime_executed"], true);
        assert_eq!(tested["checks"]["sandbox_isolation"]["passed"], true);
    }

    // 2. Interactive TSX counter panel with <>...</> Fragment + onClick callback!
    ws.run(&["create", "--template", "tsx", "tsx-counter"], 0);
    ws.save(
        "tsx-counter/panel.tsx",
        r#"// @iris {"id":"demo.tsx_counter","name":"TSX Counter","permissions":["read_state","notifications","ui_sidebar"]}
export function panel(ui: Controls, iris: IrisContext) {
  const n = iris.state.media.get("clicks", 0);
  return (
    <>
      <ui.Text id="tsx.status" label={`TSX Count: ${n}`} />
      <ui.Button
        id="tsx.inc"
        label="TSX +1"
        onClick={() => {
          const next = iris.state.media.update("clicks", 0, (v: number) => v + 1);
          iris.ui.toast(`TSX count ${next}`);
        }}
      />
    </>
  );
}

type Controls = {
  Text(props: { id: string; label: string }): unknown;
  Button(props: { id: string; label: string; onClick?: () => void }): unknown;
};

type IrisContext = {
  state: {
    media: {
      get(key: string, fallback: number): number;
      update(key: string, initial: number, fn: (value: number) => number): number;
    };
  };
  ui: { toast(message: string): void };
};

declare function createElement(...args: unknown[]): unknown;
declare function Fragment(props: { children?: unknown }): unknown;
"#,
    );
    let tsx_pack = ws.run(
        &[
            "pack",
            "--out",
            "dist-tsx-counter",
            "--deno",
            deno,
            "tsx-counter",
        ],
        0,
    );
    assert_eq!(tsx_pack["id"], "demo.tsx_counter");
    assert_eq!(tsx_pack["runtime_executed"], false);
    let tsx_hash = tsx_pack["sha256"].as_str().unwrap();
    let tsx_archive = "dist-tsx-counter/demo.tsx_counter-v0.0.1.irisplugin";
    // Execute packed TSX archive with ZERO Deno!
    let tsx_dev = ws.run(
        &[
            "dev",
            "--sha256",
            tsx_hash,
            "--invoke",
            "tsx.inc",
            "--invoke",
            "tsx.inc",
            tsx_archive,
        ],
        0,
    );
    assert_eq!(tsx_dev["runtime_executed"], true);
    assert_eq!(tsx_dev["runtime"]["media_state"]["clicks"], 2);
    assert_eq!(tsx_dev["preview"]["controls"][0]["label"], "TSX Count: 2");
    assert_eq!(
        tsx_dev["runtime"]["toasts"],
        json!(["TSX count 1", "TSX count 2"])
    );
    let tsx_test = ws.run(&["test", "--sha256", tsx_hash, tsx_archive], 0);
    assert_eq!(tsx_test["runtime_executed"], true);
    assert_eq!(
        tsx_test["checks"]["dual_window_media_state"]["window1_after_seek"]["clicks"],
        2
    );
    assert_eq!(
        tsx_test["checks"]["dual_window_media_state"]["window1_after_reopen"]["clicks"],
        1
    );

    // 3. Real --watch hot reload on TSX with Deno: valid edit -> type error rollback -> privilege expansion rollback!
    let orig_tsx = fs::read_to_string(ws.0.join("tsx-counter/panel.tsx")).unwrap();
    let mut proc = ws
        .cli(&[
            "dev",
            "--deno",
            deno,
            "--watch",
            "25",
            "--stop-file",
            "stop-tsx",
            "tsx-counter",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(proc.stdout.take().unwrap()).lines();
    let mut next_event =
        || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };

    let r1 = next_event();
    assert_eq!(r1["state"], "ready");
    assert_eq!(r1["revision"], 1);
    assert_eq!(r1["runtime_executed"], true);
    assert_eq!(r1["preview"]["controls"][1]["label"], "TSX +1");

    let edited_tsx = orig_tsx.replace("TSX +1", "TSX Increment");
    ws.save("tsx-counter/panel.tsx", &edited_tsx);
    let r2 = next_event();
    assert_eq!(r2["state"], "reloaded");
    assert_eq!(r2["revision"], 2);
    assert_eq!(r2["preview"]["controls"][1]["label"], "TSX Increment");

    // TS type error rejected while keeping rev 2 live!
    ws.save(
        "tsx-counter/panel.tsx",
        format!("{edited_tsx}\nexport const bad: number = \"wrong\";\n"),
    );
    let type_err = next_event();
    assert_eq!(type_err["state"], "rejected");
    assert_eq!(type_err["revision"], 2);
    assert_eq!(type_err["diagnostics"][0]["field"], "types");
    assert_eq!(type_err["preview"], r2["preview"]);

    // Privilege expansion in TSX header rejected while keeping rev 2 live!
    let escalated_tsx = edited_tsx.replace(
        r#""permissions":["read_state","notifications","ui_sidebar"]"#,
        r#""permissions":["read_state","notifications","ui_sidebar","annotations"]"#,
    );
    ws.save("tsx-counter/panel.tsx", &escalated_tsx);
    let perm_err = next_event();
    assert_eq!(perm_err["state"], "rejected");
    assert_eq!(perm_err["revision"], 2);
    assert_eq!(perm_err["diagnostics"][0]["field"], "permissions");
    assert_eq!(perm_err["preview"], r2["preview"]);

    ws.save("tsx-counter/panel.tsx", &edited_tsx);
    assert_eq!(next_event()["state"], "restored");

    ws.save("stop-tsx", "done");
    assert_eq!(next_event()["stop_reason"], "cancelled");
    assert!(proc.wait().unwrap().success());

    // 4. TSX <ui.Toggle /> compiles, packs, and executes with canonical role "toggle".
    ws.run(&["create", "--template", "tsx", "tsx-toggle"], 0);
    ws.save(
        "tsx-toggle/panel.tsx",
        r#"// @iris {"id":"demo.tsx_toggle","name":"TSX Toggle","permissions":["read_state","notifications","ui_sidebar"]}
export function panel(ui: Controls, iris: IrisContext) {
  const on = iris.state.media.get("loop", false);
  return (
    <ui.Toggle
      id="tsx.loop"
      label={on ? "Loop Enabled" : "Loop Disabled"}
      onClick={() => {
        const next = iris.state.media.update("loop", false, (v: boolean) => !v);
        iris.ui.toast(next ? "loop on" : "loop off");
      }}
    />
  );
}

type Controls = {
  Toggle(props: { id: string; label: string; onClick?: () => void }): unknown;
};

type IrisContext = {
  state: {
    media: {
      get(key: string, fallback: boolean): boolean;
      update(key: string, initial: boolean, fn: (value: boolean) => boolean): boolean;
    };
  };
  ui: { toast(message: string): void };
};

declare function createElement(...args: unknown[]): unknown;
"#,
    );
    let tsx_toggle_pack = ws.run(
        &[
            "pack",
            "--out",
            "dist-tsx-toggle",
            "--deno",
            deno,
            "tsx-toggle",
        ],
        0,
    );
    let tsx_toggle_hash = tsx_toggle_pack["sha256"].as_str().unwrap();
    let tsx_toggle_dev = ws.run(
        &[
            "dev",
            "--sha256",
            tsx_toggle_hash,
            "--invoke",
            "tsx.loop",
            "dist-tsx-toggle/demo.tsx_toggle-v0.0.1.irisplugin",
        ],
        0,
    );
    assert_eq!(tsx_toggle_dev["runtime_executed"], true);
    assert_eq!(tsx_toggle_dev["preview"]["controls"][0]["role"], "toggle");
    assert_eq!(
        tsx_toggle_dev["preview"]["controls"][0]["label"],
        "Loop Enabled"
    );
    assert_eq!(tsx_toggle_dev["runtime"]["toasts"], json!(["loop on"]));
}

#[test]
fn script_provider_requires_matching_browse_and_permissions_and_never_previews_network() {
    let ws = Workspace::new();
    let mut wire: Value =
        serde_json::from_str(include_str!("../../../plugins/bundled/webdav/plugin.json")).unwrap();
    let browse = include_str!("../../../plugins/bundled/webdav/plugin.js");
    let save = |wire: &Value, code: &str| {
        ws.save("provider/plugin.json", serde_json::to_vec(wire).unwrap());
        ws.save("provider/plugin.js", code);
    };
    save(&wire, browse);
    assert_eq!(
        ws.run(&["check", "provider"], 1)["diagnostics"][0]["field"],
        "id"
    );
    wire["id"] = json!("demo.source");
    save(&wire, browse);
    let result = ws.run(&["pack", "--out", "dist", "provider"], 0);
    let hash = result["sha256"].as_str().unwrap();
    let archive = format!("dist/{}", result["archive"].as_str().unwrap());
    assert_eq!(result["runtime_executed"], false);
    assert_eq!(result["preview_blocker"]["field"], "permissions");
    for args in [vec!["provider"], vec!["--sha256", hash, &archive]] {
        for cmd in ["check", "dev", "preview", "test"] {
            let mut input = vec![cmd];
            input.extend(args.iter().copied());
            let report = ws.run(&input, i32::from(cmd != "check"));
            assert_eq!(report["runtime_executed"], false);
            if cmd != "check" {
                assert_eq!(report["diagnostics"][0]["field"], "permissions");
            }
        }
    }
    wire["permissions"] = json!(["media_source", "net_http"]);
    save(&wire, browse);
    ws.run(&["check", "provider"], 0);

    let mut unbound = wire.clone();
    unbound.as_object_mut().unwrap().remove("source_provider");
    let permissions = |names| {
        let mut invalid = wire.clone();
        invalid["permissions"] = names;
        invalid
    };
    for (manifest, script, field) in [
        (unbound, browse, "entry"),
        (wire.clone(), "export function activate() {}", "entry"),
        (permissions(json!(["net_http"])), browse, "permissions"),
        (permissions(json!(["media_source"])), browse, "permissions"),
    ] {
        save(&manifest, script);
        for cmd in ["lint", "check", "dev", "test"] {
            let report = ws.run(&[cmd, "provider"], 1);
            assert_eq!(report["runtime_executed"], false);
            assert_eq!(report["diagnostics"][0]["field"], field);
        }
        ws.run(&["pack", "--out", "rejected", "provider"], 1);
        assert!(!ws.0.join("rejected").exists());
    }
    ws.save(
        "mixed.js",
        format!("// @iris {{\"id\":\"demo.mixed\"}}\nexport function activate() {{}}\n{browse}"),
    );
    ws.run(&["check", "mixed.js"], 1);
}

#[test]
fn ui_dock_panel_and_ui_toggle_work_end_to_end_without_deno() {
    let ws = Workspace::new();

    // 1. Valid ui_dock_panel script package (aligned with iris-plugin-host V2 rules).
    let dock_manifest = json!({
        "id": "demo.dock_counter",
        "name": "Dock Counter",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["ui_dock_panel", "read_state", "notifications"],
        "subscribe_events": ["dock_panel"],
        "dock_panels": [{"id": "counter_dock", "title": "Counter Dock"}]
    });
    ws.save(
        "dock/plugin.json",
        serde_json::to_vec_pretty(&dock_manifest).unwrap(),
    );
    ws.save(
        "dock/plugin.js",
        r#"export function panel(ui, iris) {
  const enabled = iris.state.media.get("mute", false);
  return createElement(
    ui.Section,
    { title: "Dock Controls" },
    createElement(ui.Toggle, {
      id: "dock.mute",
      label: enabled ? "Muted" : "Unmuted",
      onClick: () => {
        const next = iris.state.media.update("mute", false, (v) => !v);
        iris.ui.toast(next ? "muted" : "unmuted");
      },
    }),
  );
}
"#,
    );

    let checked = ws.run(&["check", "dock"], 0);
    assert_eq!(checked["runtime_executed"], false);

    let packed = ws.run(&["pack", "--out", "dist-dock", "dock"], 0);
    assert_eq!(packed["runtime_executed"], false);
    assert_eq!(packed["entry"], "plugin.js");
    assert_eq!(packed["preview_blocker"], Value::Null);
    let hash = packed["sha256"].as_str().unwrap();
    let archive = "dist-dock/demo.dock_counter-v0.0.1.irisplugin";

    let dev = ws.run(
        &["dev", "--sha256", hash, "--invoke", "dock.mute", archive],
        0,
    );
    assert_eq!(dev["runtime_executed"], true);
    assert_eq!(dev["preview"]["controls"][0]["id"], "dock.mute");
    assert_eq!(dev["preview"]["controls"][0]["role"], "toggle");
    assert_eq!(dev["preview"]["controls"][0]["label"], "Muted");
    assert_eq!(dev["runtime"]["media_state"]["mute"], true);
    assert_eq!(dev["runtime"]["toasts"], json!(["muted"]));

    // Explicit --grant for declared ui_dock_panel works, while undeclared annotations fails.
    let explicit_ok = ws.run(
        &[
            "dev",
            "--grant",
            "ui_dock_panel",
            "--grant",
            "read_state",
            "--grant",
            "notifications",
            "--invoke",
            "dock.mute",
            "dock",
        ],
        0,
    );
    assert_eq!(explicit_ok["runtime_executed"], true);
    assert_eq!(explicit_ok["preview"]["controls"][0]["role"], "toggle");

    let undeclared_err = ws.run(
        &[
            "dev",
            "--grant",
            "ui_dock_panel",
            "--grant",
            "annotations",
            "dock",
        ],
        1,
    );
    assert_eq!(undeclared_err["runtime_executed"], false);
    assert_eq!(undeclared_err["diagnostics"][0]["field"], "permissions");

    let tested = ws.run(&["test", "--sha256", hash, archive], 0);
    assert_eq!(tested["runtime_executed"], true);
    assert_eq!(
        tested["checks"]["semantic_controls_and_execution"]["controls"][0]["role"],
        "toggle"
    );
    assert_eq!(
        tested["checks"]["late_callback_after_close"]["passed"],
        true
    );
    assert_eq!(tested["checks"]["sandbox_isolation"]["passed"], true);
}
