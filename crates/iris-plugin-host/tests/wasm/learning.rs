//! Test-only handoff of the two independently built SDK packages. A module
//! digest is checked separately from the archive digest. Neither is a grant.
use super::{VERSION, export_release, inspect_archive, output_dir};
use iris_api::{PACKAGE_LIMIT, WASM_LIMIT, v2::Capability};
use iris_base::{
    fs_util::{FileStamp, read_stamped_file_bounded},
    text::hex_encode,
};
use iris_plugin_host::{manifest::parse_manifest, runner::declares_panel};
use ring::digest::{SHA256, digest};
use std::{
    env,
    io::{Cursor, Read},
    path::PathBuf,
};
use zip::ZipArchive;

const NOTEBOOK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/learning/notebook/plugin.json"
));
const HIGHLIGHTS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/learning/highlights/plugin.json"
));

fn sha(data: &[u8]) -> String {
    hex_encode(digest(&SHA256, data).as_ref())
}

fn checked(bytes: &[u8], id: &str, package_sha: &str, wasm_sha: &str) -> bool {
    use Capability::*;
    if !sha(bytes).eq_ignore_ascii_case(package_sha) {
        return false;
    }
    let (declaration, commands, capabilities): (&[u8], &[&str], &[Capability]) = match id {
        "studio.notebook" => (
            NOTEBOOK,
            &["study"],
            &[UiDockPanel, ReadState, ReadSubtitleCue, InsertVideoFrame],
        ),
        "studio.highlights" => (
            HIGHLIGHTS,
            &["next_highlight", "play_highlights", "note_highlight"],
            &[UiDockPanel, ReadState, ControlPlayback, ReadMediaAudio],
        ),
        _ => return false,
    };
    // Use the full host inspector before reading any member by name. A
    // matching package checksum is insufficient for a different project.
    let Ok(actual) = inspect_archive(bytes) else {
        return false;
    };
    let expected = parse_manifest(declaration).unwrap();
    if actual.id != id
        || actual.version != VERSION
        || actual.api_version.as_deref() != Some("0.0.9")
        || actual.entry.as_deref() != Some("plugin.wasm")
        || actual.permissions != capabilities
        || !actual.dependencies.is_empty()
        || !actual
            .commands
            .iter()
            .map(|c| c.id.as_str())
            .eq(commands.iter().copied())
        || !commands.iter().all(|name| declares_panel(&actual, name))
        || serde_json::to_value(&actual).unwrap() != serde_json::to_value(expected).unwrap()
    {
        return false;
    }
    let Ok(mut zip) = ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    if zip.len() != 2 {
        return false;
    }
    let Ok(wasm) = zip.by_name("plugin.wasm") else {
        return false;
    };
    let mut guest = Vec::new();
    wasm.take(WASM_LIMIT as u64 + 1)
        .read_to_end(&mut guest)
        .is_ok()
        && (9..=WASM_LIMIT).contains(&guest.len())
        && sha(&guest).eq_ignore_ascii_case(wasm_sha)
}

pub(super) fn export() {
    let id = env::var("IRIS_LEARNING_ID").expect("set IRIS_LEARNING_ID");
    let input =
        PathBuf::from(env::var_os("IRIS_LEARNING_PACKAGE").expect("set IRIS_LEARNING_PACKAGE"));
    let archive_sha = env::var("IRIS_LEARNING_SHA256").expect("set IRIS_LEARNING_SHA256");
    let module_sha = env::var("IRIS_LEARNING_WASM_SHA256").expect("set IRIS_LEARNING_WASM_SHA256");
    let selected = PathBuf::from(
        env::var_os("IRIS_LEARNING_FIXTURE_DIR").expect("set IRIS_LEARNING_FIXTURE_DIR"),
    );
    let (bytes, stamp) = read_stamped_file_bounded(&input, PACKAGE_LIMIT)
        .unwrap()
        .expect("existing SDK archive");
    assert!(
        checked(&bytes, &id, &archive_sha, &module_sha),
        "SDK archive, module or declaration does not match the reviewed inputs"
    );
    // Exercise both comparisons on the actual selected SDK package before
    // creating any material. A header-only fixture could mask either failure.
    let wrong = sha(&[]);
    assert!(!checked(&bytes, &id, &archive_sha, &wrong));
    assert!(!checked(&bytes, &id, &wrong, &module_sha));
    FileStamp::verify(&input, Some(&stamp)).unwrap();
    let root = output_dir(&selected).expect("empty private directory under temp");
    export_release(&root, &bytes, &id, "offline/learning-fixture").unwrap();
}

#[test]
fn a_valid_zip_and_matching_hashes_do_not_make_a_header_only_guest_eligible() {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let empty = b"\0asm\x01\0\0\0";
    for (id, declaration) in [
        ("studio.notebook", NOTEBOOK),
        ("studio.highlights", HIGHLIGHTS),
    ] {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [
            ("plugin.json", declaration),
            ("plugin.wasm", empty.as_slice()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        assert_eq!(inspect_archive(&bytes).unwrap().id, id);
        let archive_sha = sha(&bytes);
        let module_sha = sha(empty);
        assert!(!checked(&bytes, id, &archive_sha, &module_sha));
        assert!(!checked(&bytes, "example.study", &archive_sha, &module_sha));
        assert!(!checked(&bytes, id, &module_sha, &archive_sha));
    }
}
