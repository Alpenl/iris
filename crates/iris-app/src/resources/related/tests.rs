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

#[test]
fn equal_length_replacement_during_selection_is_not_an_approved_revision() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let model = grant(&selected(&files.model), &view);
    let [first, _] = references(&model);
    assert_eq!(RED.len(), BLUE.len());
    fs_util::atomic_write_private(&files.textures[0], BLUE).unwrap();
    let replacement = grant(&selected(&files.textures[0]), &view);
    // The newer file passes its own stamp check and has the very same length.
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
    let root = selected(&files.model);
    let first = selected(&files.textures[0]);
    let other = selected(&files.textures[1]);
    let a = CancelToken::new();
    let b = CancelToken::new();
    let alice = grant(&root, &a);
    let bob = grant(&root, &b);
    let red = grant(&first, &a);
    let green = grant(&other, &b);
    let [_, right] = references(&alice);
    assert!(alice.same_authority(&bob));
    assert_ne!(red.identity(), green.identity());
    // Window A declines green. Its absence cannot block reading red.
    assert_eq!(
        compose(&alice, [Some(&red), None], || Ok(())),
        Ok([Some(RED.to_vec()), None])
    );
    assert_eq!(
        compose(&alice, [None, Some(&red)], || Ok(())),
        Err(ReadError::Changed)
    );
    a.cancel();
    assert_eq!(red.check(), Err(ReadError::Revoked));
    assert_eq!(alice.check(), Err(ReadError::Revoked));
    let mut second = Vec::new();
    append_verified(&bob, &green, &right, &mut second, TOTAL, || Ok(())).unwrap();
    assert_eq!(second, GREEN);
    assert!(bob.check().is_ok());
}

#[test]
fn no_grant_or_collection_proof_means_no_child_can_be_read() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    // A bare filename cannot bind a dependency to this model's revision.
    let original = fs_util::read_regular_utf8_bounded(&files.model, 4096)
        .unwrap()
        .unwrap();
    fs_util::atomic_write_private(&files.model, original.replace(&hash(RED), "diffuse")).unwrap();
    let model = grant(&selected(&files.model), &view);
    let selected_red = selected(&files.textures[0]);
    let red = grant(&selected_red, &view);
    let [bare, _] = references(&model);
    // Neither the unapproved sibling nor its path participates in validation.
    fs::remove_file(&files.textures[1]).unwrap();
    assert_eq!(compose(&model, [None, None], || Ok(())), Ok([None, None]));
    let mut out = vec![7];
    assert_eq!(
        append_verified(&model, &red, &bare, &mut out, TOTAL, || panic!(
            "unbound read"
        )),
        Err(ReadError::Denied)
    );
    assert_eq!(out, [7]);
    let preview = selected_red
        .grant(ReadPurpose::Preview, 0..selected_red.size(), expires())
        .unwrap();
    let partial = selected_red
        .grant(ReadPurpose::Open, 1..selected_red.size(), expires())
        .unwrap();
    // Even a valid digest cannot upgrade a preview, a partial grant or a cycle.
    for denied in [&preview, &partial, &model] {
        assert_eq!(
            append_verified(&model, denied, &hash(RED), &mut out, TOTAL, || panic!(
                "invalid grant"
            )),
            Err(ReadError::Denied)
        );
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
    for id in [
        ResourceId { profile: 2, ..item },
        ResourceId { account: 2, ..item },
        ResourceId {
            source: item.source.wrapping_add(1),
            ..item
        },
        ResourceId {
            representation: 3,
            ..item
        },
        ResourceId {
            revision: 0,
            ..item
        },
    ] {
        let file = SelectedFile::new(
            fs_util::open_regular_file(&files.textures[0])
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let source = ReadSource::from_file(id, file).unwrap().no_store();
        let handle = grant(&source, &view);
        assert_eq!(
            append_verified(&model, &handle, &digest, &mut out, TOTAL, || panic!(
                "foreign grant"
            )),
            Err(ReadError::Denied)
        );
    }
    let source = selected(&files.textures[0]);
    let download = source
        .grant(ReadPurpose::Download, 0..source.size(), expires())
        .unwrap();
    assert_eq!(
        append_verified(&model, &download, &digest, &mut out, TOTAL, || panic!(
            "wrong purpose"
        )),
        Err(ReadError::Denied)
    );
    assert!(out.is_empty());
}

#[test]
fn replacing_a_selected_leaf_after_partial_review_aborts_the_set() {
    let files = Files::new(RED, GREEN);
    let view = CancelToken::new();
    let model = grant(&selected(&files.model), &view);
    let first = grant(&selected(&files.textures[0]), &view);
    let second = grant(&selected(&files.textures[1]), &view);
    let stamps = files
        .textures
        .each_ref()
        .map(|path| FileStamp::read(path).unwrap().unwrap());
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
        // Same leaf name and length, different object. The prior descriptor
        // may still refer to the old file even after an atomic replacement.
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
    let source = selected(&files.model);
    let texture = selected(&files.textures[0]);
    let a = CancelToken::new();
    let b = CancelToken::new();
    let model = grant(&source, &a);
    let leaf = grant(&texture, &a);
    let sibling = grant(&texture, &b);
    let [digest, _] = references(&model);
    let started = Cell::new(false);
    let mut out = vec![8, 9];
    let result = append_verified(&model, &leaf, &digest, &mut out, TOTAL, || {
        if started.replace(true) {
            a.cancel();
        }
        Ok(())
    });
    assert_eq!(result, Err(ReadError::Revoked));
    assert_eq!(out, [8, 9]);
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
    let model_src = selected(&files.model);
    let red_src = selected(&files.textures[0]);
    let green_src = selected(&files.textures[1]);
    let [red_hash, green_hash] = references(&grant(&model_src, &view));

    // Explicit approval of red + decline of green succeeds without touching green.
    let selection = RelatedSelection::approve(
        grant(&model_src, &view),
        vec![
            RelatedMember {
                expected_digest: red_hash.clone(),
                handle: Some(grant(&red_src, &view)),
            },
            RelatedMember {
                expected_digest: green_hash.clone(),
                handle: None,
            },
        ],
        TOTAL,
    )
    .unwrap();
    assert_eq!(
        selection.read_all(|| Ok(())),
        Ok(vec![Some(RED.to_vec()), None])
    );

    // Duplicate object handle across two slots is denied upfront.
    assert_eq!(
        RelatedSelection::approve(
            grant(&model_src, &view),
            vec![
                RelatedMember {
                    expected_digest: red_hash.clone(),
                    handle: Some(grant(&red_src, &view)),
                },
                RelatedMember {
                    expected_digest: green_hash.clone(),
                    handle: Some(grant(&red_src, &view)),
                },
            ],
            TOTAL,
        )
        .err(),
        Some(ReadError::Denied)
    );

    // Swapping one approved member's content aborts the whole set:
    // (a) post-selection swap detected by the host's FileStamp check callback
    let green_stamp = FileStamp::read(&files.textures[1]).unwrap().unwrap();
    let swapped = RelatedSelection::approve(
        grant(&model_src, &view),
        vec![
            RelatedMember {
                expected_digest: red_hash.clone(),
                handle: Some(grant(&red_src, &view)),
            },
            RelatedMember {
                expected_digest: green_hash.clone(),
                handle: Some(grant(&green_src, &view)),
            },
        ],
        TOTAL,
    )
    .unwrap();
    fs_util::atomic_write_private(&files.textures[1], BLUE).unwrap();
    assert_eq!(
        swapped.read_all(|| {
            FileStamp::verify(&files.textures[1], Some(&green_stamp))
                .map_err(|_| ReadError::Changed)
        }),
        Err(ReadError::Changed)
    );

    // (b) equal-length swap before selection rejected via SHA-256 verification
    let reopened_green = selected(&files.textures[1]);
    let swapped_reopened = RelatedSelection::approve(
        grant(&model_src, &view),
        vec![
            RelatedMember {
                expected_digest: red_hash,
                handle: Some(grant(&red_src, &view)),
            },
            RelatedMember {
                expected_digest: green_hash,
                handle: Some(grant(&reopened_green, &view)),
            },
        ],
        TOTAL,
    )
    .unwrap();
    assert_eq!(
        swapped_reopened.read_all(|| Ok(())),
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
    let src_a = ReadSource::from_bytes(id, Arc::clone(&payload)).no_store();
    let src_b = ReadSource::from_bytes(id, Arc::clone(&payload)).no_store();

    let view_a = CancelToken::new();
    let view_b = CancelToken::new();
    let short_a = src_a
        .grant(
            ReadPurpose::Open,
            0..32,
            Instant::now() + Duration::from_millis(50),
        )
        .unwrap();
    let short_b = src_b
        .grant(
            ReadPurpose::Open,
            0..32,
            Instant::now() + Duration::from_millis(50),
        )
        .unwrap();

    let mut reader_a =
        RenewingReader::new(short_a, view_a.clone(), Duration::from_secs(1), 2).unwrap();
    let mut reader_b =
        RenewingReader::new(short_b, view_b.clone(), Duration::from_secs(1), 2).unwrap();

    // Margin triggers one clean host-coordinated lease renewal per window.
    let mut calls_a = 0;
    let chunk_a = reader_a
        .read_at(0, 16, |expected| {
            assert_eq!(expected, &id);
            calls_a += 1;
            src_a.grant(
                ReadPurpose::Open,
                0..32,
                Instant::now() + Duration::from_secs(30),
            )
        })
        .unwrap();
    assert_eq!(chunk_a, vec![0x5a; 16]);
    assert_eq!(calls_a, 1);
    assert_eq!(reader_a.renewals(), 1);

    // Closing/revoking Window A terminates ONLY Window A; Window B keeps renewing & reading.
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

    let chunk_b = reader_b
        .read_at(0, 32, |_| {
            src_b.grant(
                ReadPurpose::Open,
                0..32,
                Instant::now() + Duration::from_secs(30),
            )
        })
        .unwrap();
    assert_eq!(chunk_b, vec![0x5a; 32]);
    assert!(reader_b.is_active());

    // Account switch or revision mismatch during renewal terminates immediately (zero retry loop).
    let src_other_account =
        ReadSource::from_bytes(ResourceId { account: 99, ..id }, Arc::clone(&payload)).no_store();
    let short_c = src_b
        .grant(
            ReadPurpose::Open,
            0..32,
            Instant::now() + Duration::from_millis(10),
        )
        .unwrap();
    let mut reader_c =
        RenewingReader::new(short_c, CancelToken::new(), Duration::from_secs(1), 4).unwrap();
    let mut attempts = 0;
    assert_eq!(
        reader_c.read_at(0, 8, |_| {
            attempts += 1;
            src_other_account.grant(
                ReadPurpose::Open,
                0..32,
                Instant::now() + Duration::from_secs(30),
            )
        }),
        Err(ReadError::Denied)
    );
    assert_eq!(attempts, 1);
    // Subsequent call after failure does NOT retry renewal.
    assert_eq!(
        reader_c.read_at(0, 8, |_| {
            attempts += 1;
            unreachable!("terminated reader must not retry")
        }),
        Err(ReadError::Revoked)
    );
    assert_eq!(attempts, 1);
}
