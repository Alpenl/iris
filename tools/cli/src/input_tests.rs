use super::*;
use std::ffi::OsStr;

#[test]
fn only_explicit_creator_and_formatter_actions_can_write() {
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
                deno: None
            })
        );
        assert_eq!(
            parse(&[command, "--", "--test.js"]),
            Some(Request {
                mode,
                path: "--test.js".into(),
                deno: None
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
fn only_version_one_module_headers_pass_the_binary_check() {
    let module = b"\0asm\x01\0\0\0";
    assert!(wasm_v1_header(module));
    assert!(wasm_v1_header(b"\0asm\x01\0\0\0\0\x01\0"));
    for malformed in [&module[..7], b"\0asm\x02\0\0\0", b"(module)", b""] {
        assert!(!wasm_v1_header(malformed));
    }
}

#[test]
fn a_single_script_carries_one_static_header_and_a_real_entry() {
    let (json, body) =
        script("// @iris {\"id\":\"x\"}\r\nexport async function open(view) {}").unwrap();
    assert_eq!(json, "{\"id\":\"x\"}");
    assert!(exports(body, "open"));
    assert!(!exports(body, "activate"));
    assert!(exports("export function activate (ctx) { }", "activate"));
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
        assert!(!exports(bad, "activate"), "{bad:?}");
    }
}
