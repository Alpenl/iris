//! A controlled ASCII triangle and independent 1×1 PPM files. Only this test
//! knows the two literal PLY comments. This is not a renderer or a file resolver.
use super::*;
use crate::resources::{ReadSource, ResourceId};
use iris_base::{
    fs_util::{self, FileStamp, selected_file::SelectedFile},
    rt::CancelToken,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const RED: &[u8] = b"P6\n1 1\n255\n\xff\x00\x00";
const BLUE: &[u8] = b"P6\n1 1\n255\n\x00\x00\xff";
const GREEN: &[u8] = b"P6\n1 1\n255\n\x00\xff\x00";
const TOTAL: usize = 2 * MAX_READ_BYTES;

fn hash(bytes: &[u8]) -> String {
    hex_encode(&content_sha256(bytes))
}

struct Files {
    _root: tempfile::TempDir,
    model: PathBuf,
    textures: [PathBuf; 2],
}

impl Files {
    fn new(first: &[u8], second: &[u8]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let model = root.path().join("triangle.ply");
        let names = [first, second].map(|bytes| format!("{}.ppm", hash(bytes)));
        let header = format!(
            "ply\nformat ascii 1.0\ncomment TextureFile {}\ncomment TextureFile {}\n",
            names[0], names[1]
        );
        let triangle = "element vertex 3\nproperty float x\nproperty float y\nproperty float z\n\
            element face 1\nproperty list uchar int vertex_indices\nend_header\n\
            0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
        fs_util::atomic_write_private(&model, header + triangle).unwrap();
        let textures = names.map(|name| root.path().join(name));
        fs_util::atomic_write_private(&textures[0], first).unwrap();
        fs_util::atomic_write_private(&textures[1], second).unwrap();
        Self {
            _root: root,
            model,
            textures,
        }
    }
}

// The picker issues a distinct, already-opened descriptor for each decision.
// A declaration in a model is never used to obtain a path or open a file.
fn selected(path: &Path) -> ReadSource {
    let file = SelectedFile::new(fs_util::open_regular_file(path).unwrap().unwrap()).unwrap();
    let (source, object) = file.stamp().object_id().unwrap();
    ReadSource::from_file(
        ResourceId {
            profile: 1,
            account: 0,
            source,
            object,
            revision: 1,
            representation: 0,
        },
        file,
    )
    .unwrap()
    .no_store()
}

fn expires() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn grant(source: &ReadSource, view: &CancelToken) -> ReadHandle {
    let handle = source
        .grant(ReadPurpose::Open, 0..source.size(), expires())
        .unwrap();
    view.link(&handle.cancellation()).unwrap();
    handle
}

fn references(model: &ReadHandle) -> [String; 2] {
    let bytes = model.read_at(0, model.size() as usize).unwrap();
    let names: Vec<String> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| {
            line.strip_prefix("comment TextureFile ")?
                .strip_suffix(".ppm")
        })
        .map(str::to_owned)
        .collect();
    names.try_into().unwrap()
}

// Simulate the host's per-view approval table. A declined entry has no grant.
// All fragments remain local until the last selected member passes.
fn compose(
    model: &ReadHandle,
    selections: [Option<&ReadHandle>; 2],
    check: impl Fn() -> Result<(), ReadError>,
) -> Result<[Option<Vec<u8>>; 2], ReadError> {
    let mut parts = [None, None];
    let mut remaining = TOTAL;
    for (index, expected) in references(model).iter().enumerate() {
        let Some(member) = selections[index] else {
            continue;
        };
        let mut data = Vec::new();
        append_verified(model, member, expected, &mut data, remaining, &check)?;
        remaining -= data.len();
        parts[index] = Some(data);
    }
    check()?;
    Ok(parts)
}

fn deny_append(model: &ReadHandle, member: &ReadHandle, digest: &str, out: &mut Vec<u8>) {
    assert_eq!(
        append_verified(model, member, digest, out, TOTAL, || panic!(
            "unexpected read"
        )),
        Err(ReadError::Denied)
    );
}

#[test]
fn equal_length_replacement_during_selection_is_not_an_approved_revision() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let model = grant(&selected(&files.model), &view);
    let [first, _] = references(&model);
    assert_eq!(RED.len(), BLUE.len());
    fs_util::atomic_write_private(&files.textures[0], BLUE).unwrap();
    let replacement = grant(&selected(&files.textures[0]), &view);
    assert_eq!(replacement.read_at(0, RED.len()).unwrap(), BLUE);
    let mut output = Vec::new();
    assert_eq!(
        append_verified(&model, &replacement, &first, &mut output, TOTAL, || Ok(())),
        Err(ReadError::Changed)
    );
    assert!(output.is_empty());
}

#[test]
fn each_window_uses_only_its_selected_texture_and_its_own_cancellation() {
    let files = Files::new(RED, GREEN);
    let (root, first, other) = (
        selected(&files.model),
        selected(&files.textures[0]),
        selected(&files.textures[1]),
    );
    let (a, b) = (CancelToken::new(), CancelToken::new());
    let (alice, bob) = (grant(&root, &a), grant(&root, &b));
    let (red, green) = (grant(&first, &a), grant(&other, &b));
    let [_, right] = references(&alice);
    assert!(alice.same_authority(&bob) && red.identity() != green.identity());
    assert_eq!(
        compose(&alice, [Some(&red), None], || Ok(())),
        Ok([Some(RED.to_vec()), None])
    );
    assert_eq!(
        compose(&alice, [None, Some(&red)], || Ok(())),
        Err(ReadError::Changed)
    );
    a.cancel();
    assert_eq!(
        (red.check(), alice.check()),
        (Err(ReadError::Revoked), Err(ReadError::Revoked))
    );
    let mut second = Vec::new();
    append_verified(&bob, &green, &right, &mut second, TOTAL, || Ok(())).unwrap();
    assert_eq!(second, GREEN);
    assert!(bob.check().is_ok());
}

#[test]
fn no_grant_or_collection_proof_means_no_child_can_be_read() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let original = fs_util::read_regular_utf8_bounded(&files.model, 4096)
        .unwrap()
        .unwrap();
    fs_util::atomic_write_private(&files.model, original.replace(&hash(RED), "diffuse")).unwrap();
    let model = grant(&selected(&files.model), &view);
    let selected_red = selected(&files.textures[0]);
    let red = grant(&selected_red, &view);
    let [bare, _] = references(&model);
    fs::remove_file(&files.textures[1]).unwrap();
    assert_eq!(compose(&model, [None, None], || Ok(())), Ok([None, None]));
    let mut out = vec![7];
    deny_append(&model, &red, &bare, &mut out);
    assert_eq!(out, [7]);
    let preview = selected_red
        .grant(ReadPurpose::Preview, 0..selected_red.size(), expires())
        .unwrap();
    let partial = selected_red
        .grant(ReadPurpose::Open, 1..selected_red.size(), expires())
        .unwrap();
    for denied in [&preview, &partial, &model] {
        deny_append(&model, denied, &hash(RED), &mut out);
    }
    assert_eq!(
        append_verified(&model, &red, &hash(RED), &mut out, RED.len(), || panic!(
            "over budget"
        )),
        Err(ReadError::LimitExceeded)
    );
    assert_eq!(out, [7]);
}

#[test]
fn matching_content_never_overrides_the_selection_domain_or_purpose() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let model = grant(&selected(&files.model), &view);
    let [digest, _] = references(&model);
    let item = *selected(&files.textures[0]).identity();
    let mut out = Vec::new();
    let alt = |profile, account, source, revision, representation| ResourceId {
        profile,
        account,
        source,
        object: item.object,
        revision,
        representation,
    };
    for id in [
        alt(
            2,
            item.account,
            item.source,
            item.revision,
            item.representation,
        ),
        alt(
            item.profile,
            2,
            item.source,
            item.revision,
            item.representation,
        ),
        alt(
            item.profile,
            item.account,
            item.source.wrapping_add(1),
            item.revision,
            item.representation,
        ),
        alt(item.profile, item.account, item.source, item.revision, 3),
        alt(
            item.profile,
            item.account,
            item.source,
            0,
            item.representation,
        ),
    ] {
        let open = fs_util::open_regular_file(&files.textures[0])
            .unwrap()
            .unwrap();
        let file = SelectedFile::new(open).unwrap();
        let handle = grant(&ReadSource::from_file(id, file).unwrap().no_store(), &view);
        deny_append(&model, &handle, &digest, &mut out);
    }
    let source = selected(&files.textures[0]);
    let download = source
        .grant(ReadPurpose::Download, 0..source.size(), expires())
        .unwrap();
    deny_append(&model, &download, &digest, &mut out);
    assert!(out.is_empty());
}

#[test]
fn replacing_a_selected_leaf_after_partial_review_aborts_the_set() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let (model, first, second) = (
        grant(&selected(&files.model), &view),
        grant(&selected(&files.textures[0]), &view),
        grant(&selected(&files.textures[1]), &view),
    );
    let stamps = files
        .textures
        .each_ref()
        .map(|p| FileStamp::read(p).unwrap().unwrap());
    let [red, green] = references(&model);
    let current = || {
        for (path, stamp) in files.textures.iter().zip(&stamps) {
            FileStamp::verify(path, Some(stamp)).map_err(|_| ReadError::Changed)?;
        }
        Ok(())
    };
    let mut pending = Vec::new();
    let read = || -> Result<Vec<u8>, ReadError> {
        append_verified(&model, &first, &red, &mut pending, TOTAL, current)?;
        fs::rename(&files.textures[0], files.textures[0].with_extension("old")).unwrap();
        fs_util::atomic_write_private(&files.textures[0], BLUE).unwrap();
        append_verified(&model, &second, &green, &mut pending, TOTAL, current)?;
        current()?;
        Ok(pending)
    };
    assert_eq!(read(), Err(ReadError::Changed));
    assert_eq!(second.read_at(0, GREEN.len()).unwrap(), GREEN);
}

#[test]
fn withdrawal_during_a_large_read_retains_no_partial_leaf_and_spares_the_other_view() {
    use std::cell::Cell;
    let mut pixels = b"P6\n640 600\n255\n".to_vec();
    pixels.resize(pixels.len() + 640 * 600 * 3, 0);
    let files = Files::new(&pixels, GREEN);
    let (source, texture) = (selected(&files.model), selected(&files.textures[0]));
    let (a, b) = (CancelToken::new(), CancelToken::new());
    let (model, leaf, sibling) = (grant(&source, &a), grant(&texture, &a), grant(&texture, &b));
    let [digest, _] = references(&model);
    let started = Cell::new(false);
    let mut out = vec![8, 9];
    let result = append_verified(&model, &leaf, &digest, &mut out, TOTAL, || {
        if started.replace(true) {
            a.cancel();
        }
        Ok(())
    });
    assert_eq!((result, out), (Err(ReadError::Revoked), vec![8, 9]));
    assert_eq!(sibling.read_at(0, 3).unwrap(), b"P6\n");
    let model_b = grant(&source, &b);
    assert_eq!(
        compose(&model_b, [Some(&sibling), None], || Ok(())),
        Ok([Some(pixels), None])
    );
}

#[test]
fn related_selection_approves_per_file_declines_unapproved_and_rejects_swapped_members() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let (model_src, red_src, green_src) = (
        selected(&files.model),
        selected(&files.textures[0]),
        selected(&files.textures[1]),
    );
    let [red_hash, green_hash] = references(&grant(&model_src, &view));
    let member = |hash: &str, src: Option<&ReadSource>| RelatedMember {
        expected_digest: hash.to_owned(),
        handle: src.map(|s| grant(s, &view)),
    };
    let approve = |first: Option<&ReadSource>, second: Option<&ReadSource>| {
        RelatedSelection::approve(
            grant(&model_src, &view),
            vec![member(&red_hash, first), member(&green_hash, second)],
            TOTAL,
        )
    };
    assert_eq!(
        approve(Some(&red_src), None).unwrap().read_all(|| Ok(())),
        Ok(vec![Some(RED.to_vec()), None])
    );
    assert_eq!(
        approve(Some(&red_src), Some(&red_src)).err(),
        Some(ReadError::Denied)
    );

    let green_stamp = FileStamp::read(&files.textures[1]).unwrap().unwrap();
    let swapped = approve(Some(&red_src), Some(&green_src)).unwrap();
    fs_util::atomic_write_private(&files.textures[1], BLUE).unwrap();
    assert_eq!(
        swapped.read_all(|| FileStamp::verify(&files.textures[1], Some(&green_stamp))
            .map_err(|_| ReadError::Changed)),
        Err(ReadError::Changed)
    );
    let reopened_green = selected(&files.textures[1]);
    assert_eq!(
        approve(Some(&red_src), Some(&reopened_green))
            .unwrap()
            .read_all(|| Ok(())),
        Err(ReadError::Changed)
    );
}

#[test]
fn renewing_reader_refreshes_short_lease_without_retry_loops_and_isolates_windows() {
    let payload: Arc<[u8]> = vec![0x5a; 32].into();
    let id = ResourceId {
        profile: 1,
        account: 42,
        source: 7,
        object: 9,
        revision: 3,
        representation: 1,
    };
    let (src_a, src_b) = (
        ReadSource::from_bytes(id, Arc::clone(&payload)).no_store(),
        ReadSource::from_bytes(id, Arc::clone(&payload)).no_store(),
    );
    let grant_for = |src: &ReadSource, ttl| {
        src.grant(ReadPurpose::Open, 0..32, Instant::now() + ttl)
            .unwrap()
    };
    let mk_reader = |src: &ReadSource, ms: u64, view: CancelToken, max: usize| {
        RenewingReader::new(
            grant_for(src, Duration::from_millis(ms)),
            view,
            Duration::from_secs(1),
            max,
        )
        .unwrap()
    };
    let (view_a, view_b) = (CancelToken::new(), CancelToken::new());
    let mut reader_a = mk_reader(&src_a, 50, view_a.clone(), 2);
    let mut reader_b = mk_reader(&src_b, 50, view_b, 2);

    let mut calls_a = 0;
    let chunk_a = reader_a
        .read_at(0, 16, |expected| {
            assert_eq!(expected, &id);
            calls_a += 1;
            Ok(grant_for(&src_a, Duration::from_secs(30)))
        })
        .unwrap();
    assert_eq!(
        (chunk_a, calls_a, reader_a.renewals()),
        (vec![0x5a; 16], 1, 1)
    );

    view_a.cancel();
    let mut denied_calls = 0;
    assert_eq!(
        reader_a.read_at(16, 16, |_| {
            denied_calls += 1;
            unreachable!("revoked view must not renew")
        }),
        Err(ReadError::Revoked)
    );
    assert_eq!(denied_calls, 0);
    assert_eq!(
        reader_b
            .read_at(0, 32, |_| Ok(grant_for(&src_b, Duration::from_secs(30))))
            .unwrap(),
        vec![0x5a; 32]
    );
    assert!(reader_b.is_active());

    let src_other_account =
        ReadSource::from_bytes(ResourceId { account: 99, ..id }, Arc::clone(&payload)).no_store();
    let mut reader_c = mk_reader(&src_b, 10, CancelToken::new(), 4);
    let mut attempts = 0;
    assert_eq!(
        reader_c.read_at(0, 8, |_| {
            attempts += 1;
            Ok(grant_for(&src_other_account, Duration::from_secs(30)))
        }),
        Err(ReadError::Denied)
    );
    assert_eq!(attempts, 1);
    assert_eq!(
        reader_c.read_at(0, 8, |_| {
            attempts += 1;
            unreachable!("terminated reader must not retry")
        }),
        Err(ReadError::Revoked)
    );
    assert_eq!(attempts, 1);
}
