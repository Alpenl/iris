use iris_mpv::Mpv;

/// Both the real player and the isolated thumbnail decoder receive only
/// the selected local file, with no scripts, network or automatic siblings.
pub(super) fn local_client() -> iris_mpv::Result<Mpv> {
    let mut client = Mpv::create()?;
    for (name, value) in [
        ("config", "no"),
        ("terminal", "no"),
        ("input-default-bindings", "no"),
        ("resume-playback", "no"),
        ("save-position-on-quit", "no"),
        ("autoload-files", "no"),
        ("cover-art-auto", "no"),
        ("sub-auto", "no"),
        ("audio-file-auto", "no"),
        ("access-references", "no"),
        ("demuxer-lavf-o", "protocol_whitelist=file"),
        ("idle", "yes"),
        ("keep-open", "yes"),
        ("hwdec", "no"),
        ("vo", "libmpv"),
        // Both render paths disable BLOCK_FOR_TARGET_TIME. Let the player
        // schedule the frame at its timestamp instead of waking us early.
        ("video-timing-offset", "0"),
    ] {
        client.set_option(name, value)?;
    }
    // The locked SDK omits scripting at compile time. System builds may
    // provide it, in which case both switches must be disabled explicitly.
    for name in ["load-scripts", "ytdl"] {
        if let Err(error) = client.set_option(name, "no")
            && !error.is_unknown_option()
        {
            return Err(error);
        }
    }
    Ok(client)
}
