//! Per-load demuxer reference policies.
use anyhow::Result;
use iris_mpv::Mpv;

pub(super) fn apply_hls_options(mpv: &Mpv, playlist: &str) -> Result<()> {
    const PROTOCOLS: &str = "http,tcp,crypto";
    const FORMATS: &str = "hls,mpegts,mov,aac,ac3,eac3,mp3,webvtt";
    let options = format!(
        "protocol_whitelist=%{}%{PROTOCOLS},format_whitelist=%{}%{FORMATS},enable_drefs=0,use_absolute_path=0,reconnect_on_http_error=503",
        PROTOCOLS.len(),
        FORMATS.len()
    );
    mpv.set_property_string("file-local-options/demuxer", "lavf")?;
    mpv.set_property_string("file-local-options/demuxer-lavf-format", "hls")?;
    mpv.set_property_string("file-local-options/demuxer-lavf-o", &options)?;
    mpv.set_property_string("stream-open-filename", playlist)?;
    mpv.set_property_string("file-local-options/access-references", "yes")?;
    Ok(())
}

/// Ensures HLS-specific reference and lavf options are cleared without wiping a
/// non-HLS `file-local-options/demuxer` override (such as `lavf` for non-zlib MKVs).
pub(super) fn clear_hls_overrides(mpv: &Mpv) -> Result<()> {
    mpv.set_property_string("file-local-options/access-references", "no")?;
    mpv.set_property_string("file-local-options/demuxer-lavf-format", "")?;
    mpv.set_property_string("file-local-options/demuxer-lavf-o", "")?;
    Ok(())
}

pub(super) fn disable_hls(mpv: &Mpv) -> Result<()> {
    mpv.set_property_string("file-local-options/access-references", "no")?;
    mpv.set_property_string("file-local-options/demuxer", "")?;
    mpv.set_property_string("file-local-options/demuxer-lavf-format", "")?;
    mpv.set_property_string("file-local-options/demuxer-lavf-o", "")?;
    Ok(())
}
