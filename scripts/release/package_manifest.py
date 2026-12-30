"""Shared names used in package metadata, distinct from the distribution filenames."""

MACOS_RUST_TARGETS = {
    "macos-arm64": "aarch64-apple-darwin",
    "macos-x86_64": "x86_64-apple-darwin",
}
LINUX_RUST_TARGETS = {
    "linux-x86_64": "x86_64-unknown-linux-gnu",
}
RUST_TARGETS = {
    **MACOS_RUST_TARGETS,
    **LINUX_RUST_TARGETS,
    "windows-x86_64": "x86_64-pc-windows-msvc",
}
CONTINUITY_SIGNING = "self-signed-keychain-continuity"
AD_HOC_SIGNING = "ad-hoc-local-not-developer-id"
