//! Schema 1 distribution digests use the original member bytes, in name order.
//! Reuse the installer's bounded ZIP decoder before hashing either member.
use super::{InstallError, archive};
use iris_api::v2::Manifest;
use ring::digest::{Context, SHA256};

pub(crate) fn inspect_bundled_archive(bytes: &[u8]) -> Result<(Manifest, [u8; 32]), InstallError> {
    const MEMBERS: [&str; 2] = ["plugin.json", "plugin.wasm"];
    let files = archive::unpack(bytes, MEMBERS.len())?;
    let mut hash = Context::new(&SHA256);
    for name in MEMBERS {
        let data = files.get(name).ok_or(InstallError::Archive)?;
        for part in [name.as_bytes(), data.as_slice()] {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part);
        }
    }
    let checked = archive::inspect_files(files)?;
    let digest = hash.finish().as_ref().try_into().expect("SHA-256 digest");
    Ok((checked.manifest, digest))
}
