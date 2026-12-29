//! Public Ed25519 test vector for a ZIP containing an empty Wasm
//! header and a manifest. The signing key was discarded. The test archive
//! has no executable command or exported function. No production trust root.
pub(super) const TEST_PUBLIC_KEY: [u8; 32] = [
    227, 21, 167, 98, 243, 156, 29, 187, 216, 151, 123, 170, 232, 238, 159, 163, 67, 158, 209, 193,
    94, 85, 14, 99, 159, 69, 232, 96, 8, 104, 193, 206,
];
pub(super) const VIEWER: &[u8] = b"\
    PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00!\x00\x87\xf1\xcd\x1f\xc7\x00\x00\x00\xc7\x00\x00\
    \x00\x0b\x00\x00\x00plugin.json{\"id\":\"sample.viewer\",\"version\":\"0.0.1\",\"name\":\"Si\
    gned\x20sample\",\"api_version\":\"0.0.9\",\"protocol\":2,\"abi\":2,\"entry\":\"plugin.wasm\
    \",\"permissions\":[\"ui_sidebar\",\"ui_modal\"],\"subscribe_events\":[\"content\"]}PK\x03\
    \x04\x14\x00\x00\x00\x00\x00\x00\x00!\x00\xce3K\x1c\x08\x00\x00\x00\x08\x00\x00\x00\x0b\x00\
    \x00\x00plugin.wasm\x00asm\x01\x00\x00\x00PK\x01\x02\x14\x03\x14\x00\x00\x00\x00\x00\x00\x00\
    !\x00\x87\xf1\xcd\x1f\xc7\x00\x00\x00\xc7\x00\x00\x00\x0b\x00\x00\x00\x00\x00\x00\x00\x00\
    \x00\x00\x00\x80\x01\x00\x00\x00\x00plugin.jsonPK\x01\x02\x14\x03\x14\x00\x00\x00\x00\x00\
    \x00\x00!\x00\xce3K\x1c\x08\x00\x00\x00\x08\x00\x00\x00\x0b\x00\x00\x00\x00\x00\x00\x00\x00\
    \x00\x00\x00\x80\x01\xf0\x00\x00\x00plugin.wasmPK\x05\x06\x00\x00\x00\x00\x02\x00\x02\x00r\
    \x00\x00\x00!\x01\x00\x00\x00\x00";
pub(super) const VIEWER_SHA: [u8; 32] = [
    29, 8, 108, 14, 251, 93, 85, 199, 73, 182, 57, 228, 100, 120, 139, 61, 155, 188, 60, 240, 5,
    90, 251, 77, 186, 84, 148, 3, 209, 239, 102, 73,
];
pub(super) const VIEWER_SIG: [u8; 64] = [
    254, 53, 35, 184, 5, 225, 103, 44, 108, 125, 255, 13, 218, 18, 181, 204, 83, 56, 43, 120, 65,
    211, 203, 77, 137, 185, 140, 251, 106, 61, 115, 181, 100, 29, 197, 79, 172, 151, 206, 252, 16,
    167, 168, 250, 78, 154, 87, 51, 99, 215, 156, 107, 248, 234, 54, 61, 94, 118, 165, 116, 243,
    126, 249, 10,
];
