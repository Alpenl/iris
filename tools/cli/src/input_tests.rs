use super::*;
use std::ffi::OsStr;

#[test]
fn only_explicit_creator_pack_and_formatter_actions_can_write() {
    let parse = |args: &[&str]| parse(args.iter().map(OsString::from).collect());
    for bad in [
        &[][..],
        &["check"],
        &["check", "one", "two"],
        &["check", "--"],
        &["lint", "--fix"],
        &["check", "--fix", "folder"],
        &["install", "folder"],
        &["lint", ""],
        &["fmt", "--write", "--check", "a"],
        &["fmt", "--write", "--write", "a"],
        &["check", "--write", "a"],
        &["lint", "--allow-net", "a"],
        &["check", "--no-lock", "a"],
        &["check", "--deno", "./deno", "a"],
        &["create", "--template", "other", "a"],
        &["create", "--template", "ts", "--template", "js", "a"],
        &["check", "https://example.invalid/x.js"],
        &["check", r"\\host\y"],
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
    for (command, mode) in [("check", Mode::Check), ("lint", Mode::Lint)] {
        assert_eq!(
            parse(&[command, "a b"]),
            Some(Request {
                mode,
                path: "a b".into(),
                deno: None,
                output: None,
                companion: None,
                sha256: None,
            })
        );
        assert_eq!(
            parse(&[command, "--", "--test.js"]),
            Some(Request {
                mode,
                path: "--test.js".into(),
                deno: None,
                output: None,
                companion: None,
                sha256: None,
            })
        );
    }
    assert_eq!(
        parse(&["create", "a"]).unwrap().mode,
        Mode::Create(Template::Ts)
    );
    assert_eq!(
        parse(&["create", "--template", "js", "a.js"]).unwrap().mode,
        Mode::Create(Template::Js)
    );
    assert_eq!(
        parse(&["create", "--template", "counter", "counter"])
            .unwrap()
            .mode,
        Mode::Create(Template::Counter)
    );
    assert_eq!(
        parse(&["build", "--out", "built", "counter"]).unwrap().mode,
        Mode::Build
    );
    #[cfg(windows)]
    let deno_bin = r"C:\opt\bin\deno";
    #[cfg(not(windows))]
    let deno_bin = "/opt/bin/deno";
    assert_eq!(
        parse(&["pack", "--out", "dist", "--deno", deno_bin, "tsx"])
            .unwrap()
            .mode,
        Mode::Pack
    );
    assert_eq!(
        parse(&["fmt", "a"]).unwrap().mode,
        Mode::Format { write: false }
    );
    assert_eq!(
        parse(&["fmt", "--check", "a"]).unwrap().mode,
        Mode::Format { write: false }
    );
    assert_eq!(
        parse(&["fmt", "--write", "a"]).unwrap().mode,
        Mode::Format { write: true }
    );
}

#[test]
fn pack_requires_an_explicit_new_folder_and_digest_checks_only_apply_to_archives() {
    let parse = |args: &[&str]| parse(args.iter().map(OsString::from).collect());
    let request = parse(&["pack", "--out", "candidate", "review"]).unwrap();
    assert_eq!(request.mode, Mode::Pack);
    assert_eq!(request.output.as_deref(), Some(Path::new("candidate")));
    let digest = "A1".repeat(32);
    let archive = "review.irisplugin";
    let read = parse(&["check", "--sha256", &digest, archive]).unwrap();
    assert_eq!(read.sha256, Some(digest.to_lowercase()));
    for bad in [
        &["pack", "review"][..],
        &["pack", "--out", "https://example.invalid", "review"],
        &["pack", "--out", "dir", "--out", "other", "review"],
        &["pack", "--out", "dir", "--release", "review"],
        &["check", "--sha256", "abcd", archive],
        &["check", "--sha256", &digest, "review"],
        &["check", "--sha256", &digest, "--sha256", &digest, archive],
        &["check", "--out", "out", archive],
        &["lint", "--sha256", &digest, archive],
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
}

#[test]
fn external_entry_requires_a_separate_local_module_and_digest_for_pack_only() {
    let digest = "AF".repeat(32);
    let parse = |args: &[&str]| parse(args.iter().map(OsString::from).collect());
    let wasm = "build/iris_example_study.wasm";
    let args = [
        "pack",
        "--out",
        "candidate",
        "--wasm",
        wasm,
        "--wasm-sha256",
        &digest,
        "study",
    ];
    let request = parse(&args).unwrap();
    assert_eq!(request.mode, Mode::Pack);
    assert_eq!(request.sha256, None);
    assert_eq!(
        request.companion,
        Some(PinnedFile {
            path: wasm.into(),
            sha256: digest.to_lowercase()
        })
    );
    let reversed = [
        "pack",
        "--wasm-sha256",
        &digest,
        "--wasm",
        wasm,
        "--out",
        "candidate",
        "study",
    ];
    assert_eq!(parse(&reversed), Some(request));
    for bad in [
        &["pack", "--out", "out", "--wasm", wasm, "study"][..],
        &["pack", "--out", "out", "--wasm-sha256", &digest, "study"],
        &[
            "pack", "--out", "out", "--wasm", wasm, "--sha256", &digest, "study",
        ],
        &[
            "pack",
            "--out",
            "out",
            "--wasm",
            wasm,
            "--wasm-sha256",
            "bad",
            "study",
        ],
        &["pack", "--wasm", wasm, "--wasm-sha256", &digest, "study"],
        &["check", "--wasm", wasm, "--wasm-sha256", &digest, "study"],
        &["lint", "--wasm", wasm, "--wasm-sha256", &digest, "study"],
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
    for bad_path in [
        "",
        "https://example.invalid/guest.wasm",
        r"\\host\x.wasm",
        "--out",
    ] {
        let mut bad = args;
        bad[4] = bad_path;
        assert_eq!(parse(&bad), None, "{bad_path}");
    }
    for flag in [3, 5] {
        let mut bad = args.to_vec();
        bad.splice(3..3, args[flag..flag + 2].iter().copied());
        assert_eq!(parse(&bad), None, "{bad:?}");
    }
}

#[test]
fn reads_stop_at_the_limit_even_if_the_reader_keeps_supplying_data() {
    assert_eq!(read_bounded(&b"abc"[..], 3).unwrap(), b"abc");
    assert_eq!(
        read_bounded(std::io::repeat(0), 3),
        Err(InputError::TooLarge)
    );
    assert_eq!(read_bounded(&b""[..], 0).unwrap(), b"");
}

#[test]
fn regular_files_are_checked_against_the_read_budget_before_opening() {
    let root = Path::new(option_env!("CARGO_MANIFEST_DIR").unwrap_or("tools/cli"));
    let name = "tests/fixtures/action.js";
    let script = reference(root, name).unwrap();
    let expected = include_bytes!("../tests/fixtures/action.js");
    assert_eq!(read(&script, expected.len()).unwrap(), expected.as_slice());
    assert_eq!(read(&script, expected.len() - 1), Err(InputError::TooLarge));
    assert_eq!(read(root, expected.len()), Err(InputError::Unsafe));
}

#[test]
fn package_references_cannot_climb_replace_the_root_or_use_a_share() {
    for bad in [
        "",
        ".",
        "..",
        "assets/../x",
        "/x",
        "//server/name",
        r"assets\name",
        "a:b",
        "assets/a\0b",
    ] {
        assert_eq!(
            reference(Path::new("root"), bad),
            Err(InputError::Unsafe),
            "{bad:?}"
        );
    }
    assert!(local(OsStr::new("资料.js")));
}

#[test]
fn a_single_script_carries_one_static_header_and_a_real_entry() {
    let (json, body) =
        script("// @iris {\"id\":\"x\"}\r\nexport async function open(view) {}").unwrap();
    assert_eq!(json, "{\"id\":\"x\"}");
    let has_entry = |body: &str, entry| {
        crate::samples::compile_static("test.js", body).is_ok_and(|module| module.has_entry(entry))
    };
    use iris_script::EntryExport::{Activate, Open};
    assert!(has_entry(body, Open));
    assert!(!has_entry(body, Activate));
    assert!(has_entry("export function activate (ctx) { }", Activate));
    for bad in [
        "",
        "// @iris {}",
        "x\n// @iris {}\ntext",
        "// @iris {}\n// @iris {}\nexport function activate() {}",
    ] {
        assert!(script(bad).is_err(), "{bad:?}");
    }
    for bad in [
        "// export function activate() {}",
        "export function activated() {}",
        "const s = 'export function activate() {}'",
    ] {
        assert!(!has_entry(bad, Activate), "{bad:?}");
    }
}

#[test]
fn comparing_requires_two_local_archives_and_two_independent_digests() {
    let parse = |args: &[&str]| parse(args.iter().map(OsString::from).collect());
    let old = "AB".repeat(32);
    let new = "cd".repeat(32);
    let args = [
        "check",
        "--against",
        "previous version.irisplugin",
        "--against-sha256",
        &old,
        "--sha256",
        &new,
        "--",
        "-candidate.irisplugin",
    ];
    let request = parse(&args).unwrap();
    assert_eq!(request.mode, Mode::Check);
    assert_eq!(request.sha256, Some(new.clone()));
    assert_eq!(
        request.companion,
        Some(PinnedFile {
            path: "previous version.irisplugin".into(),
            sha256: old.to_ascii_lowercase()
        })
    );
    for (i, value) in [
        (0, "pack"),
        (0, "lint"),
        (0, "preview"),
        (2, "project"),
        (2, "--other.irisplugin"),
        (2, "//share/remote.irisplugin"),
        (2, "https://example.invalid/old.irisplugin"),
        (4, "bad"),
        (6, "bad"),
        (8, "plugin.json"),
    ] {
        let mut bad = args;
        bad[i] = value;
        assert!(parse(&bad).is_none(), "{bad:?}");
    }
    for i in [1, 3, 5] {
        let mut missing = args.to_vec();
        missing.drain(i..i + 2);
        assert!(parse(&missing).is_none(), "{missing:?}");
        let mut repeated = args.to_vec();
        repeated.splice(i..i, args[i..i + 2].iter().copied());
        assert!(parse(&repeated).is_none(), "{repeated:?}");
    }
}
