use super::remote::parse_sha256sums_entries;
use super::{GithubPluginTarget, GithubSourceRecord, parse_github_plugin_spec};

#[test]
fn parses_npm_style_github_plugin_specifiers_and_rejects_invalid_inputs() {
    let shorthand = parse_github_plugin_spec("Alpenl/iris-plugin-youtube").unwrap();
    assert_eq!(shorthand.owner, "Alpenl");
    assert_eq!(shorthand.repo, "iris-plugin-youtube");
    assert_eq!(shorthand.target, GithubPluginTarget::Latest);
    assert_eq!(shorthand.asset_hint, None);

    let prefixed = parse_github_plugin_spec("github:Alpenl/iris-plugin-bilibili#v0.0.1").unwrap();
    assert_eq!(prefixed.owner, "Alpenl");
    assert_eq!(prefixed.repo, "iris-plugin-bilibili");
    assert_eq!(prefixed.target, GithubPluginTarget::Tag("v0.0.1".into()));

    let at_pinned = parse_github_plugin_spec("Alpenl/iris-plugin-baidupan@0.0.1").unwrap();
    assert_eq!(at_pinned.target, GithubPluginTarget::Tag("0.0.1".into()));

    let at_latest = parse_github_plugin_spec("Alpenl/iris-plugin-youtube@latest").unwrap();
    assert_eq!(at_latest.target, GithubPluginTarget::Latest);

    let full_url =
        parse_github_plugin_spec("https://github.com/Alpenl/iris-plugin-youtube.git").unwrap();
    assert_eq!(full_url.owner, "Alpenl");
    assert_eq!(full_url.repo, "iris-plugin-youtube");
    assert_eq!(full_url.target, GithubPluginTarget::Latest);

    let tag_url = parse_github_plugin_spec(
        "https://github.com/Alpenl/iris-plugin-youtube/releases/tag/v0.0.2",
    )
    .unwrap();
    assert_eq!(tag_url.target, GithubPluginTarget::Tag("v0.0.2".into()));

    let asset_url = parse_github_plugin_spec(
        "https://github.com/Alpenl/iris-plugin-youtube/releases/download/v0.0.2/community.youtube.irisplugin",
    )
    .unwrap();
    assert_eq!(asset_url.target, GithubPluginTarget::Tag("v0.0.2".into()));
    assert_eq!(
        asset_url.asset_hint.as_deref(),
        Some("community.youtube.irisplugin")
    );

    for bad in [
        "",
        "just-one-segment",
        "http://github.com/Alpenl/iris-plugin-youtube",
        "https://gitlab.com/Alpenl/iris-plugin-youtube",
        "Alpenl/iris-plugin-youtube/extra",
        "Alpenl/../etc",
        "https://github.com/Alpenl/iris-plugin-youtube/releases/download/v0.0.2/evil.exe",
    ] {
        assert!(
            parse_github_plugin_spec(bad).is_err(),
            "expected Err for {bad}"
        );
    }

    let rec = GithubSourceRecord {
        owner: "Alpenl".into(),
        repo: "iris-plugin-youtube".into(),
        pinned_tag: None,
        published_after_archive: None,
        release_tag: Some("v0.0.2".into()),
        archive_sha256: Some("a".repeat(64)),
        auto_update: true,
    };
    assert_eq!(rec.spec_label(), "github:Alpenl/iris-plugin-youtube");
    assert!(!rec.is_pinned());

    let sums = parse_sha256sums_entries(&format!(
        "{}  community.youtube-v0.0.2.irisplugin\n{} *community.youtube.irisplugin\n",
        "a".repeat(64),
        "a".repeat(64)
    ));
    assert_eq!(sums.len(), 2);
}
