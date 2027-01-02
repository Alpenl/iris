use super::*;
use std::time::Duration;

fn work(size: u64, reader: Reader) -> ViewerWork {
    ViewerWork::new(
        size,
        Instant::now() + Duration::from_secs(30),
        None,
        None,
        reader,
    )
    .unwrap()
}

#[test]
fn first_block_and_repeat_reads_both_consume_the_same_budget() {
    for (size, count, chunk) in [
        (1, VIEWER_MAX_READS, 1),
        (u64::MAX, VIEWER_MAX_BYTES / CHUNK_LIMIT, CHUNK_LIMIT),
    ] {
        let mut w = work(size, Box::new(|_, len| Ok(vec![0; len])));
        assert_eq!(w.input.offset.0, 0);
        assert_eq!(w.input.len as usize, chunk);
        for _ in 0..count {
            assert_eq!(w.read().unwrap().len(), chunk);
        }
        w.reader = Box::new(|_, _| panic!("read after budget exhausted"));
        assert_eq!(w.read(), Err(ErrorCode::QuotaExceeded));
        assert_eq!(w.calls, count);
        assert_eq!(w.bytes, count * chunk);
    }
}

#[test]
fn inexact_or_withdrawn_source_data_never_forms_a_blob() {
    for size in [0, 2] {
        assert_eq!(
            work(1, Box::new(move |_, _| Ok(vec![1; size]))).read(),
            Err(ErrorCode::RangeInvalid)
        );
    }
    for (source, code) in [
        (ReadError::Changed, ErrorCode::StaleHandle),
        (ReadError::Expired, ErrorCode::Cancelled),
        (ReadError::Revoked, ErrorCode::Cancelled),
        (ReadError::Denied, ErrorCode::Denied),
        (ReadError::InvalidRange, ErrorCode::RangeInvalid),
        (ReadError::LimitExceeded, ErrorCode::QuotaExceeded),
        (ReadError::InvalidResponse, ErrorCode::IoError),
        (ReadError::Transport, ErrorCode::IoError),
    ] {
        assert_eq!(work(1, Box::new(move |_, _| Err(source))).read(), Err(code));
    }
    assert!(matches!(
        ViewerWork::new(
            1,
            Instant::now(),
            None,
            None,
            Box::new(|_, _| unreachable!())
        ),
        Err(ErrorCode::Timeout)
    ));
}

fn reply(commands: Vec<HostCommand>) -> Vec<u8> {
    bounded_json::encode(&Reply::Ok { ok: commands }, MESSAGE_LIMIT).unwrap()
}

#[test]
fn only_the_current_request_and_exact_locator_can_complete() {
    let mut input = work(6, Box::new(|_, _| unreachable!())).input;
    input.locator = Some("line-2".into());
    let display = |request_id, locator: &str| HostCommand::ViewerResult {
        request_id,
        result: ViewerResult::Display {
            title: "Selection".into(),
            text: "second".into(),
            locator: locator.into(),
            previous: None,
            next: None,
        },
    };
    let current = || display(input.request_id, "line-2");
    let (other, other_blob) = ids().unwrap();
    assert_ne!(input.blob, other_blob);
    assert_eq!(continuation(&reply(vec![current()]), &input), Ok(None));
    assert_eq!(
        continuation(&reply(vec![display(other, "line-2")]), &input),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        continuation(&reply(vec![display(input.request_id, "line-1")]), &input),
        Err(ErrorCode::InvalidArgument)
    );
    for commands in [
        vec![],
        vec![current(), current()],
        vec![
            current(),
            HostCommand::ShowToast {
                message: "wrong channel".into(),
            },
        ],
    ] {
        assert_eq!(
            continuation(&reply(commands), &input),
            Err(ErrorCode::Denied)
        );
    }
    for (offset, len, expected) in [
        (0, 6, Ok(Some((WireU64(0), 6)))),
        (1, 6, Err(ErrorCode::RangeInvalid)),
        (0, 0, Err(ErrorCode::RangeInvalid)),
        (u64::MAX, 1, Err(ErrorCode::RangeInvalid)),
        (0, CHUNK_LIMIT as u32 + 1, Err(ErrorCode::QuotaExceeded)),
    ] {
        let bytes = reply(vec![HostCommand::ViewerResult {
            request_id: input.request_id,
            result: ViewerResult::Read {
                offset: WireU64(offset),
                len,
            },
        }]);
        assert_eq!(continuation(&bytes, &input), expected);
    }
}

#[test]
fn wasm_viewer_gate_rejects_script_viewer_before_reading_bytes() {
    use crate::{
        ProfileMode,
        catalog::{LocalApproval, viewers::Directory},
        grants::{Requester, Scope},
        manifest::ManifestIndex,
        session::Session,
    };
    use iris_base::text::hex_encode;
    use iris_core::resource::ResourceId;
    use ring::{
        digest::{SHA256, digest},
        signature::{Ed25519KeyPair, KeyPair},
    };
    use std::{
        fs,
        io::{Cursor, Write},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::SystemTime,
    };
    use zip::{ZipWriter, write::SimpleFileOptions};

    let root = std::env::temp_dir().join(format!("iris-wasm-viewer-gate-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("store")).unwrap();
    let root = root.canonicalize().unwrap();
    let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
    let trust = LocalTrust::default();

    let manifest = br#"{
        "id":"demo.script-viewer","name":"Script Viewer","version":"0.0.1","api_version":"0.0.10",
        "protocol":2,"abi":2,"entry":"plugin.js","permissions":["read_selected_resource"],
        "viewer":{"experiment":1,"extensions":["srt"]}
    }"#;
    let script = b"export function open(view) { return view.resource.readText(); }";
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [("plugin.json", manifest.as_slice()), ("plugin.js", script)] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    let archive = zip.finish().unwrap().into_inner();
    let sha = digest(&SHA256, &archive);
    let archive_name = "demo.script-viewer-v0.0.1.irisplugin";
    let archive_path = root.join(archive_name);
    fs::write(&archive_path, archive).unwrap();
    let sums = format!("{}  {archive_name}\n", hex_encode(sha.as_ref())).into_bytes();
    let key = Ed25519KeyPair::from_seed_unchecked(&[77; 32]).unwrap();
    let now = SystemTime::now();
    trust
        .approve(
            LocalApproval {
                public_key: key.public_key().as_ref().try_into().unwrap(),
                repository: "demo/script-viewer".into(),
                plugin_id: "demo.script-viewer".into(),
                version: "0.0.1".into(),
                sha256: sha.as_ref().try_into().unwrap(),
                host_version: env!("CARGO_PKG_VERSION").into(),
                approved_at: now - Duration::from_secs(60),
                valid_until: now + Duration::from_secs(3600),
                allow_rollback: false,
            },
            &sums,
            key.sign(&sums).as_ref(),
        )
        .unwrap();
    let package = store
        .install(store.review(&archive_path, &trust).unwrap(), &trust)
        .unwrap();
    let selected = store.selected("demo.script-viewer").unwrap().unwrap();
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&package).unwrap();

    let scope = Scope::normal(1, 2, 3, 4);
    let item = ResourceId {
        profile: 1,
        account: 0,
        source: 3,
        object: 4,
        revision: 5,
        representation: 0,
    };
    let directory = Directory::new(scope, [item]).unwrap();
    let input = directory
        .open(item, 16, Instant::now() + Duration::from_secs(30))
        .unwrap();
    let offer = input.offers(&index).pop().unwrap();
    let mut session = Session::enabled(owner.clone(), scope);
    let access = offer.access();
    session
        .grant(&index, Requester::User, access, input.expires())
        .unwrap();
    let binding = session.bind(&index, access).unwrap();
    let invocation = Invocation::begin_viewer(
        &mut session,
        &index,
        &owner,
        &binding,
        scope,
        access,
        input.expires(),
    )
    .unwrap();

    let reads = Arc::new(AtomicUsize::new(0));
    let reads_clone = Arc::clone(&reads);
    let viewer_work = ViewerWork::new(
        16,
        input.expires(),
        Some("srt".into()),
        None,
        Box::new(move |_, len| {
            reads_clone.fetch_add(1, Ordering::SeqCst);
            Ok(vec![b'a'; len])
        }),
    )
    .unwrap();

    let mut executor = Executor::new().unwrap();
    let completion =
        executor.view_resource(&package, &trust, invocation, viewer_work, &store, &selected);
    let _ = fs::remove_dir_all(&root);

    assert_eq!(
        reads.load(Ordering::SeqCst),
        0,
        "Wasm viewer entry gate must reject plugin.js BEFORE reading selected resource bytes"
    );
    let finished = completion.finish(&index, &mut session, scope, access, |cmds| cmds.len());
    assert_eq!(finished, Err(ErrorCode::Denied));
}
