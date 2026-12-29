//! Internal read primitive for a single already-approved dependency. The host
//! resolves the exact reference and independently authorizes each object.
//! No path, credential, directory enumeration or follow-up request is exposed.
use super::{MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose};
use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
use iris_core::history::valid_digest;

/// The expected SHA-256 comes from the reviewed root, never from a listing,
/// a child ETag, or the child itself. Format and origin policy, graph limits
/// and the current view's exact grants remain the caller's responsibility.
/// Keep the output private until the entire selection passes its final check.
pub(super) fn append_verified(
    root: &ReadHandle,
    member: &ReadHandle,
    expected: &str,
    output: &mut Vec<u8>,
    limit: usize,
    check: impl Fn() -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let parent = root.identity();
    let item = member.identity();
    if !valid_digest(expected)
        || parent.profile != item.profile
        || parent.account != item.account
        || parent.source != item.source
        || parent.representation != item.representation
        || parent.object == item.object
        || std::mem::discriminant(&root.source.data) != std::mem::discriminant(&member.source.data)
        || [root, member].iter().any(|handle| {
            handle.purpose() != ReadPurpose::Open
                || handle.cacheable()
                || handle.range() != (0..handle.size())
                || handle.size() == 0
                || handle.identity().revision == 0
        })
    {
        return Err(ReadError::Denied);
    }
    let start = output.len();
    let size = usize::try_from(member.size()).map_err(|_| ReadError::LimitExceeded)?;
    if start.checked_add(size).is_none_or(|end| end > limit) {
        return Err(ReadError::LimitExceeded);
    }
    let verify = || {
        check()?;
        root.check_revision()?;
        member.check_revision()
    };
    verify()?;
    output
        .try_reserve_exact(size)
        .map_err(|_| ReadError::LimitExceeded)?;
    let result = (|| {
        let mut offset = 0;
        while offset < size {
            let count = (size - offset).min(MAX_READ_BYTES);
            let chunk = member.read_at(offset as u64, count)?;
            output.extend_from_slice(&chunk);
            offset += count;
            verify()?;
        }
        if hex_encode(&content_sha256(&output[start..])) != expected {
            return Err(ReadError::Changed);
        }
        verify()
    })();
    if result.is_err() {
        output.truncate(start);
    }
    result
}

#[cfg(test)]
mod tests;
