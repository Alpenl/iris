//! Exercise the distributable binary in fresh directories, without a checkout,
//! network access, a PATH lookup or a JS tool installation.
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

fn sha256_hex(data: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest(&SHA256, data).as_ref() {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn encode_u32(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn encode_section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    encode_u32(out, body.len() as u32);
    out.extend_from_slice(body);
}

fn encode_name(out: &mut Vec<u8>, name: &str) {
    encode_u32(out, name.len() as u32);
    out.extend_from_slice(name.as_bytes());
}

fn build_v2_wasm(imports: &[(&str, &str, u32)], export_names: &[&str]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    let mut sec_type = Vec::new();
    encode_u32(&mut sec_type, 4);
    for (params, results) in [
        (&[][..], &[0x7fu8][..]),
        (&[0x7fu8][..], &[0x7fu8][..]),
        (&[0x7fu8, 0x7f][..], &[][..]),
        (&[0x7fu8, 0x7f][..], &[0x7eu8][..]),
    ] {
        sec_type.push(0x60);
        encode_u32(&mut sec_type, params.len() as u32);
        sec_type.extend_from_slice(params);
        encode_u32(&mut sec_type, results.len() as u32);
        sec_type.extend_from_slice(results);
    }
    encode_section(&mut out, 1, &sec_type);
    if !imports.is_empty() {
        let mut sec_imp = Vec::new();
        encode_u32(&mut sec_imp, imports.len() as u32);
        for &(module, field, type_idx) in imports {
            encode_name(&mut sec_imp, module);
            encode_name(&mut sec_imp, field);
            sec_imp.push(0x00);
            encode_u32(&mut sec_imp, type_idx);
        }
        encode_section(&mut out, 2, &sec_imp);
    }
    let imported = imports.len() as u32;
    encode_section(&mut out, 3, &[4, 0, 1, 2, 3]);
    encode_section(&mut out, 5, &[1, 0, 1]);
    let mut sec_exp = Vec::new();
    encode_u32(&mut sec_exp, export_names.len() as u32);
    for &name in export_names {
        encode_name(&mut sec_exp, name);
        match name {
            "memory" => {
                sec_exp.push(0x02);
                encode_u32(&mut sec_exp, 0);
            }
            "iris_abi_version" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported);
            }
            "iris_alloc" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported + 1);
            }
            "iris_dealloc" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported + 2);
            }
            "iris_on_event" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported + 3);
            }
            _ => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported);
            }
        }
    }
    encode_section(&mut out, 7, &sec_exp);
    let bodies: [&[u8]; 4] = [
        &[0, 0x41, 0x02, 0x0b],
        &[0, 0x41, 0x00, 0x0b],
        &[0, 0x0b],
        &[0, 0x42, 0x00, 0x0b],
    ];
    let mut sec_code = Vec::new();
    encode_u32(&mut sec_code, bodies.len() as u32);
    for body in bodies {
        encode_u32(&mut sec_code, body.len() as u32);
        sec_code.extend_from_slice(body);
    }
    encode_section(&mut out, 10, &sec_code);
    out
}

fn minimal_v2_wasm() -> Vec<u8> {
    build_v2_wasm(
        &[],
        &[
            "memory",
            "iris_abi_version",
            "iris_alloc",
            "iris_dealloc",
            "iris_on_event",
        ],
    )
}

static SERIAL: AtomicU64 = AtomicU64::new(0);

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        let id = SERIAL.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("iris-starter-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn run(&self, args: &[&str], code: i32) -> Value {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_iris-cli"));
        cmd.current_dir(&self.0).env_clear().args(args);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        let output = cmd.output().unwrap();
        assert!(output.stderr.is_empty());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {report}");
        assert!(!report.to_string().contains("iris-starter-"));
        report
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn experimental_viewer_round_trip_is_static_and_bound_to_the_reviewed_bytes() {
    let project = Project::new();
    let dir = project.0.join("reader");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("plugin.json");
    let mut manifest = json!({
        "id":"demo.reader","name":"Reader","version":"0.0.1",
        "api_version":"0.0.10","protocol":2,"abi":2,"entry":"plugin.wasm",
        "permissions":["read_selected_resource"],
        "viewer":{"experiment":1,"extensions":[],"magic_hex":"0001"}
    });
    let original = serde_json::to_vec_pretty(&manifest).unwrap();
    fs::write(&file, &original).unwrap();
    let inspect = |report: &Value| {
        assert_eq!(report["experimental"], true);
        assert_eq!(report["viewer"], manifest["viewer"]);
        assert_eq!(report["minimum_api"], "0.0.10");
        assert_eq!(report["permissions"], json!(["read_selected_resource"]));
        assert_eq!(report["verification"], "UNVERIFIED");
        assert_eq!(report["runtime_executed"], false);
        assert_eq!(report["publishable"], false);
        assert_eq!(report["grants"], json!([]));
    };
    inspect(&project.run(&["lint", "reader"], 0));
    assert_eq!(
        project.run(&["check", "reader"], 1)["diagnostics"][0]["field"],
        "entry"
    );
    fs::write(dir.join("plugin.wasm"), minimal_v2_wasm()).unwrap();
    inspect(&project.run(&["check", "reader/plugin.json"], 0));
    assert_eq!(
        project.run(&["dev", "reader"], 1)["diagnostics"][0]["field"],
        "entry"
    );
    let packed = project.run(&["pack", "--out", "out", "reader"], 0);
    inspect(&packed);
    assert_eq!(packed["wasm_check"], "sections_imports_exports");
    assert_eq!(fs::read(&file).unwrap(), original);
    let hash = packed["sha256"].as_str().unwrap();
    let name = "out/demo.reader-v0.0.1.irisplugin";
    let checked = project.run(&["check", "--sha256", hash, name], 0);
    inspect(&checked);
    assert_eq!(checked["digest_matched"], true);
    let rejected = project.run(
        &["test", "--expect-position", "5", "--sha256", hash, name],
        1,
    );
    assert_eq!(rejected["diagnostics"][0]["field"], "entry");
    // Another valid selector under the same identity must change the digest.
    manifest["viewer"] = json!({"experiment":1,"extensions":["sample"],"magic_hex":null});
    fs::write(&file, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let changed = project.run(&["pack", "--out", "changed", "reader"], 0);
    assert_ne!(changed["sha256"], hash);
    manifest["permissions"] = json!(["read_state"]);
    fs::write(&file, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let denied = project.run(&["pack", "--out", "invalid", "reader"], 1);
    assert_eq!(denied["diagnostics"][0]["field"], "permissions");
    assert!(!project.0.join("invalid").exists());
    fs::remove_dir_all(&dir).unwrap();
    let replacement = "changed/demo.reader-v0.0.1.irisplugin";
    let problem = project.run(&["check", "--sha256", hash, replacement], 1);
    assert_eq!(problem["diagnostics"][0]["field"], "sha256");
    assert_eq!(
        project.run(&["check", replacement], 0)["viewer"],
        manifest["viewer"]
    );
}

#[test]
fn offline_pack_is_reproducible_and_scenarios_follow_the_selected_archive() {
    let project = Project::new();
    project.run(&["create", "--template", "config", "review"], 0);
    let source = project.0.join("review/plugin.json");
    let raw = fs::read(&source).unwrap();
    fs::write(project.0.join("review/unrelated.txt"), b"private").unwrap();
    let first = project.run(&["pack", "--out", "out", "review"], 0);
    assert_eq!(first["minimum_api"], "0.0.9");
    assert!(first.get("viewer").is_none());
    assert!(first.get("experimental").is_none());
    assert_eq!(first["verification"], "UNVERIFIED");
    assert_eq!(first["publishable"], false);
    assert_eq!(first["signed"], false);
    assert_eq!(first["runtime_executed"], false);
    assert_eq!(first["entries"], 1);
    assert_eq!(first["archive"], "demo.review-v0.0.1.irisplugin");
    assert_eq!(fs::read(&source).unwrap(), raw);
    let hash = first["sha256"].as_str().unwrap();
    let name = "out/demo.review-v0.0.1.irisplugin";
    let archive = project.0.join(name);
    let bytes = fs::read(&archive).unwrap();
    assert_eq!(
        fs::read_to_string(project.0.join("out/SHA256SUMS")).unwrap(),
        format!("{hash}  demo.review-v0.0.1.irisplugin\n")
    );
    project.run(&["pack", "--out", "out", "review"], 1);
    assert_eq!(fs::read(&archive).unwrap(), bytes);
    let mut cfg: Value = serde_json::from_slice(&raw).unwrap();
    fs::write(&source, serde_json::to_vec(&cfg).unwrap()).unwrap();
    let repeated = project.run(&["pack", "--out", "other", "review/plugin.json"], 0);
    assert_eq!(repeated["sha256"], hash);
    assert_eq!(
        fs::read(project.0.join("other/demo.review-v0.0.1.irisplugin")).unwrap(),
        bytes
    );

    // Same ID and version, but a different valid step and permission set.
    cfg["preset"]["playback"]["seek_step"] = 10.into();
    cfg["permissions"] = serde_json::json!(["read_state"]);
    fs::write(&source, serde_json::to_vec(&cfg).unwrap()).unwrap();
    project.run(&["check", "review"], 0);
    let changed = project.run(&["pack", "--out", "changed", "review"], 0);
    assert_ne!(changed["sha256"], hash);
    fs::remove_dir_all(project.0.join("review")).unwrap();
    let probe = project.run(&["check", "--sha256", hash, name], 0);
    assert_eq!(probe["digest_matched"], true);
    assert_eq!(probe["permissions"], serde_json::json!([]));
    let test = project.run(
        &["test", "--expect-position", "5", "--sha256", hash, name],
        0,
    );
    assert_eq!(test["archive"]["sha256"], hash);
    assert_eq!(test["archive"]["publishable"], false);
    assert_eq!(test["runtime_executed"], false);
    let bad = project.run(
        &["test", "--expect-position", "10", "--sha256", hash, name],
        1,
    );
    assert_eq!(bad["diagnostics"][0]["field"], "preset.playback.seek_step");
    project.run(&["test", "--expect-position", "5", name], 2);
    fs::copy(
        project.0.join("changed/demo.review-v0.0.1.irisplugin"),
        &archive,
    )
    .unwrap();
    fs::copy(
        project.0.join("changed/SHA256SUMS"),
        project.0.join("out/SHA256SUMS"),
    )
    .unwrap();
    let unpinned = project.run(&["check", name], 0);
    assert_eq!(unpinned["digest_matched"], false);
    assert_eq!(unpinned["permissions"], serde_json::json!(["read_state"]));
    for args in [
        &["check", "--sha256", hash, name][..],
        &["test", "--expect-position", "10", "--sha256", hash, name],
    ] {
        let issue = project.run(args, 1);
        assert_eq!(issue["diagnostics"][0]["field"], "sha256");
    }
}

#[test]
fn all_assets_are_inspected_and_only_portable_project_files_are_written() {
    let project = Project::new();
    let root = project.0.join("board");
    fs::create_dir_all(root.join("assets")).unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/board");
    for path in ["plugin.json", "assets/en.json", "assets/main.json"] {
        fs::copy(fixture.join(path), root.join(path)).unwrap();
    }
    let pack = ["pack", "--out", "out", "board"];
    let asset = root.join("assets/unused.bin");
    fs::write(&asset, b"\x7fELFpayload").unwrap();
    let issue = project.run(&pack, 1);
    assert_eq!(issue["diagnostics"][0]["field"], "assets");
    assert!(!project.0.join("out").exists());
    fs::write(&asset, b"data").unwrap();
    project.run(&["pack", "--out", "board/assets/nested", "board"], 1);
    assert!(!root.join("assets/nested").exists());
    let report = project.run(&pack, 0);
    assert_eq!(report["entries"], 4);
    fs::remove_dir_all(&root).unwrap();
    let name = "out/studio.desk-v0.0.1.irisplugin";
    let read = project.run(&["check", name], 0);
    assert_eq!(read["sha256"], report["sha256"]);
    assert_eq!(read["grants"], serde_json::json!([]));
    assert!(!root.exists());
}

#[test]
fn pack_does_not_execute_scripts_or_compile_or_substitute_an_entry() {
    let project = Project::new();
    project.run(&["create", "--template", "js", "local.js"], 0);
    let js_pack = project.run(&["pack", "--out", "js-out", "local.js"], 0);
    assert_eq!(js_pack["entry"], "plugin.js");
    assert_eq!(js_pack["script_check"], "compiled_ast_sandbox");
    assert_eq!(js_pack["runtime_executed"], false);
    assert_eq!(js_pack["minimum_api"], "0.0.10");
    assert_eq!(js_pack["permissions"], json!(["annotations"]));
    // Throwing scripts still pack statically with zero execution and zero leakage.
    fs::write(
        project.0.join("throw.js"),
        include_bytes!("fixtures/action.js"),
    )
    .unwrap();
    let throw_pack = project.run(&["pack", "--out", "throw-out", "throw.js"], 0);
    assert_eq!(throw_pack["runtime_executed"], false);
    assert!(!throw_pack.to_string().contains("never execute"));
    project.run(&["create", "--template", "config", "review"], 0);
    let pack = ["pack", "--out", "out", "review"];
    let path = project.0.join("review/plugin.json");
    let wasm = project.0.join("review/plugin.wasm");
    fs::write(&wasm, b"stray").unwrap();
    project.run(&pack, 1);
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["entry"] = "plugin.wasm".into();
    fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    project.run(&pack, 1);
    fs::remove_file(&wasm).unwrap();
    project.run(&pack, 1);
    assert!(!project.0.join("out").exists());
    // Header-only Wasm without Iris V2 sections and exports is rejected.
    fs::write(&wasm, b"\0asm\x01\0\0\0").unwrap();
    let header_only = project.run(&pack, 1);
    assert_eq!(header_only["diagnostics"][0]["field"], "entry");
    assert_eq!(header_only["diagnostics"][0]["code"], "IRIS-PLUGIN-004");
    assert!(!project.0.join("out").exists());
    // Valid Iris V2 Wasm passes static section/import/export validation without execution.
    fs::write(&wasm, minimal_v2_wasm()).unwrap();
    let report = project.run(&pack, 0);
    assert_eq!(report["entries"], 2);
    assert_eq!(report["wasm_check"], "sections_imports_exports");
    assert_eq!(report["verification"], "UNVERIFIED");
    let name = "out/demo.review-v0.0.1.irisplugin";
    project.run(&["check", name], 0);
    let hash = report["sha256"].as_str().unwrap();
    let issue = project.run(
        &["test", "--expect-position", "5", "--sha256", hash, name],
        1,
    );
    assert_eq!(issue["diagnostics"][0]["field"], "entry");
}

#[test]
fn pinned_build_output_packages_the_same_entry_without_editing_the_project() {
    let project = Project::new();
    let source = project.0.join("notebook");
    fs::create_dir(&source).unwrap();
    let original = include_bytes!("../../../tests/fixtures/sdk/0.0.9/plugin.json");
    let manifest = source.join("plugin.json");
    fs::write(&manifest, original).unwrap();
    let module = project.0.join("notebook.wasm");
    let valid_wasm = minimal_v2_wasm();
    let digest = sha256_hex(&valid_wasm);
    let pack = |hash: &str, output: &str, status| {
        project.run(
            &[
                "pack",
                "--out",
                output,
                "--wasm",
                "notebook.wasm",
                "--wasm-sha256",
                hash,
                "notebook",
            ],
            status,
        )
    };
    fs::write(&module, &valid_wasm).unwrap();
    let missing = project.run(&["pack", "--out", "missing", "notebook"], 1);
    assert_eq!(missing["diagnostics"][0]["field"], "entry");
    let result = pack(&digest, "out", 0);
    assert_eq!(result["wasm_sha256"], digest);
    assert_eq!(result["wasm_digest_matched"], true);
    assert_eq!(result["digest_matched"], false);
    assert_eq!(result["verification"], "UNVERIFIED");
    assert_eq!(result["signed"], false);
    assert_eq!(result["publishable"], false);
    assert_eq!(result["runtime_executed"], false);
    assert_eq!(result["grants"], json!([]));
    assert_eq!(result["minimum_api"], "0.0.9");
    assert_eq!(result["wasm_check"], "sections_imports_exports");
    assert_eq!(fs::read(&manifest).unwrap(), original);
    assert_eq!(fs::read(&module).unwrap(), valid_wasm);
    assert_eq!(fs::read_dir(&source).unwrap().count(), 1);
    let archive = "out/example.notebook-v0.0.1.irisplugin";
    let hash = result["sha256"].as_str().unwrap();
    let checked = project.run(&["check", "--sha256", hash, archive], 0);
    assert_eq!(checked["digest_matched"], true);
    assert_eq!(
        checked["permissions"],
        json!(["ui_sidebar", "read_state", "control_playback"])
    );
    assert_eq!(
        project.run(&["check", "--sha256", &digest, archive], 1)["diagnostics"][0]["field"],
        "sha256"
    );
    let local = source.join("plugin.wasm");
    fs::write(&local, &valid_wasm).unwrap();
    let together = project.run(&["pack", "--out", "co-located", "notebook"], 0);
    assert_eq!(together["sha256"], hash);
    let reject = |hash: &str, field: &str| {
        assert_eq!(pack(hash, "refused", 1)["diagnostics"][0]["field"], field);
        assert!(!project.0.join("refused").exists());
    };
    reject(&digest, "wasm");
    fs::remove_file(local).unwrap();
    let wrong_version = b"\0asm\x02\0\0\0";
    fs::write(&module, wrong_version).unwrap();
    reject(&digest, "wasm_sha256");
    reject(&sha256_hex(wrong_version), "entry");
    fs::write(&module, &valid_wasm).unwrap();
    let mut changed: Value = serde_json::from_slice(original).unwrap();
    changed["id"] = "iris.guides".into();
    fs::write(&manifest, serde_json::to_vec(&changed).unwrap()).unwrap();
    reject(&digest, "id");
    project.run(&["create", "--template", "config", "config"], 0);
    fs::copy(project.0.join("config/plugin.json"), &manifest).unwrap();
    reject(&digest, "entry");
    fs::File::create(&module)
        .unwrap()
        .set_len(iris_api::WASM_LIMIT as u64 + 1)
        .unwrap();
    reject(&digest, "wasm");
    #[cfg(unix)]
    {
        fs::remove_file(&module).unwrap();
        std::os::unix::fs::symlink(&manifest, &module).unwrap();
        reject(&digest, "wasm");
    }
}

#[test]
fn cli_rejects_wasi_imports_unknown_host_imports_and_missing_abi_exports() {
    let project = Project::new();
    let dir = project.0.join("guest");
    fs::create_dir(&dir).unwrap();
    let manifest = json!({
        "id": "demo.guest", "name": "Guest", "version": "0.0.1",
        "api_version": "0.0.9", "protocol": 2, "abi": 2,
        "entry": "plugin.wasm", "permissions": ["notifications"]
    });
    fs::write(
        dir.join("plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let full_exports = [
        "memory",
        "iris_abi_version",
        "iris_alloc",
        "iris_dealloc",
        "iris_on_event",
    ];
    let allowed = build_v2_wasm(&[("iris_v2", "host_submit", 3)], &full_exports);
    fs::write(dir.join("plugin.wasm"), &allowed).unwrap();
    let ok = project.run(&["check", "guest"], 0);
    assert_eq!(ok["scope"], "unpacked_declarations_and_wasm");

    let truncated = allowed[..allowed.len() - 1].to_vec();
    let bad_modules: [(&str, Vec<u8>); 7] = [
        ("bad_magic", b"\0asm\x02\0\0\0".to_vec()),
        ("header_only", b"\0asm\x01\0\0\0".to_vec()),
        ("truncated", truncated),
        (
            "wasi_import",
            build_v2_wasm(&[("wasi_snapshot_preview1", "fd_write", 3)], &full_exports),
        ),
        (
            "unknown_iris_import",
            build_v2_wasm(&[("iris_v2", "host_shell", 3)], &full_exports),
        ),
        (
            "missing_memory",
            build_v2_wasm(
                &[],
                &[
                    "iris_abi_version",
                    "iris_alloc",
                    "iris_dealloc",
                    "iris_on_event",
                ],
            ),
        ),
        (
            "missing_on_event",
            build_v2_wasm(
                &[],
                &["memory", "iris_abi_version", "iris_alloc", "iris_dealloc"],
            ),
        ),
    ];
    for (case, bytes) in bad_modules {
        fs::write(dir.join("plugin.wasm"), &bytes).unwrap();
        let check_err = project.run(&["check", "guest"], 1);
        assert_eq!(
            check_err["diagnostics"][0]["code"], "IRIS-PLUGIN-004",
            "{case}"
        );
        assert_eq!(check_err["diagnostics"][0]["field"], "entry", "{case}");
        let pack_err = project.run(&["pack", "--out", "denied", "guest"], 1);
        assert_eq!(
            pack_err["diagnostics"][0]["code"], "IRIS-PLUGIN-004",
            "{case}"
        );
        assert_eq!(pack_err["diagnostics"][0]["field"], "entry", "{case}");
        assert!(!project.0.join("denied").exists(), "{case}");
    }
}

#[test]
fn simple_starters_validate_offline_and_refuse_overwrites() {
    let project = Project::new();
    for (kind, target, src) in [
        ("js", "first script.js", "first script.js"),
        ("config", "workspace", "workspace/plugin.json"),
    ] {
        let create = ["create", "--template", kind, target];
        project.run(&create, 0);
        project.run(&["check", target], 0);
        project.run(&["lint", target], 0);
        let path = project.0.join(src);
        let original = fs::read(&path).unwrap();
        project.run(&["fmt", "--write", target], 1);
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, b"existing work").unwrap();
        project.run(&create, 1);
        assert_eq!(fs::read(&path).unwrap(), b"existing work");
    }
    project.run(&["create", "--template", "js", "no-extension"], 1);
    assert!(!project.0.join("no-extension").exists());
    project.run(&["create", "--template", "config", "missing/child"], 1);
    assert!(!project.0.join("missing").exists());
}

#[test]
fn typed_projects_require_an_opted_in_tool_and_unchanged_pins() {
    let project = Project::new();
    project.run(&["create", "standard"], 0);
    assert!(project.0.join("standard/main.ts").is_file());
    for (template, file) in [
        ("ts", "main.ts"),
        ("tsx", "panel.tsx"),
        ("jsx", "panel.jsx"),
    ] {
        project.run(&["create", "--template", template, template], 0);
        let root = project.0.join(template);
        let entry = root.join(file);
        let original = fs::read(&entry).unwrap();
        let no_tool = project.run(&["check", template], 1);
        assert_eq!(no_tool["diagnostics"][0]["file"], "deno");
        for name in [".deno-version", "deno.lock", "deno.json"] {
            let pin = root.join(name);
            let expected = fs::read(&pin).unwrap();
            fs::remove_file(&pin).unwrap();
            for tamper in [false, true] {
                if tamper {
                    fs::write(&pin, b"untrusted-secret").unwrap();
                }
                let issue = project.run(&["lint", template], 1);
                assert_eq!(issue["diagnostics"][0]["code"], "IRIS-PLUGIN-002");
                assert_eq!(issue["diagnostics"][0]["file"], name);
                assert!(!issue.to_string().contains("untrusted-secret"));
            }
            fs::write(pin, expected).unwrap();
        }
        assert_eq!(fs::read(entry).unwrap(), original);
    }
}

#[test]
fn a_project_cannot_authorize_its_own_executable_or_change_command_modes() {
    let project = Project::new();
    project.run(&["create", "standard"], 0);
    let root = project.0.join("standard");
    let executable = root.join(if cfg!(windows) { "deno.exe" } else { "deno" });
    fs::write(&executable, b"not executable").unwrap();
    let issue = project.run(
        &["check", "--deno", executable.to_str().unwrap(), "standard"],
        1,
    );
    assert_eq!(issue["diagnostics"][0]["field"], "toolchain");
    for args in [
        &["lint", "--write", "standard"][..],
        &["check", "--allow-net", "standard"],
        &["fmt", "--check", "--write", "standard"],
        &["create", "--template", "npm", "target"],
        &["create", "--deno", "./deno", "target"],
    ] {
        project.run(args, 2);
    }
    assert!(!project.0.join("target").exists());
    fs::write(root.join("plugin.json"), b"{}").unwrap();
    let issue = project.run(&["check", "standard"], 1);
    assert_eq!(issue["diagnostics"][0]["code"], "IRIS-PLUGIN-004");
}

#[cfg(unix)]
#[test]
fn linked_files_cannot_replace_or_redirect_an_author_input() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    let target = project.0.join("keep.js");
    fs::write(&target, b"existing work").unwrap();
    symlink(&target, project.0.join("linked.js")).unwrap();
    project.run(&["create", "--template", "js", "linked.js"], 1);
    project.run(&["fmt", "--write", "linked.js"], 1);
    assert_eq!(fs::read(&target).unwrap(), b"existing work");
    project.run(&["create", "--template", "config", "review"], 0);
    fs::create_dir(project.0.join("review/assets")).unwrap();
    symlink(&target, project.0.join("review/assets/linked.txt")).unwrap();
    project.run(&["pack", "--out", "out", "review"], 1);
    assert!(!project.0.join("out").exists());
    assert_eq!(fs::read(&target).unwrap(), b"existing work");
}
