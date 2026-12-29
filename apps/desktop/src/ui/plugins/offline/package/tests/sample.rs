//! Public Ed25519 test vectors for two stored ZIPs containing an empty Wasm
//! header and a manifest. The signing key was discarded. Neither test archive
//! has any executable command or exported function. No production trust root.
pub(super) const TEST_PUBLIC_KEY: [u8; 32] = [
    126, 47, 15, 219, 182, 144, 186, 114, 221, 0, 136, 223, 33, 214, 191, 224, 58, 130, 242, 113,
    78, 46, 156, 77, 140, 234, 252, 194, 167, 187, 235, 76,
];
pub(super) const BASE: &[u8] = b"\
    PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00!\x00(\x11\xe2\x1d\xa1\x00\x00\x00\xa1\x00\x00\x00\
    \x0b\x00\x00\x00plugin.json{\"id\":\"sample.offline\",\"version\":\"0.0.1\",\"name\":\"Signe\
    d\x20sample\",\"api_version\":\"0.0.9\",\"protocol\":2,\"abi\":2,\"entry\":\"plugin.wasm\",\
    \"permissions\":[\"notifications\"]}PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00!\x00\xce3K\
    \x1c\x08\x00\x00\x00\x08\x00\x00\x00\x0b\x00\x00\x00plugin.wasm\x00asm\x01\x00\x00\x00PK\x01\
    \x02\x14\x03\x14\x00\x00\x00\x00\x00\x00\x00!\x00(\x11\xe2\x1d\xa1\x00\x00\x00\xa1\x00\x00\
    \x00\x0b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x80\x01\x00\x00\x00\x00plugin.jsonPK\
    \x01\x02\x14\x03\x14\x00\x00\x00\x00\x00\x00\x00!\x00\xce3K\x1c\x08\x00\x00\x00\x08\x00\x00\
    \x00\x0b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x80\x01\xca\x00\x00\x00plugin.wasmPK\
    \x05\x06\x00\x00\x00\x00\x02\x00\x02\x00r\x00\x00\x00\xfb\x00\x00\x00\x00\x00";
pub(super) const BASE_SHA: [u8; 32] = [
    85, 195, 82, 111, 57, 39, 47, 164, 220, 61, 17, 128, 200, 251, 32, 171, 115, 146, 158, 115,
    131, 209, 221, 51, 205, 10, 199, 124, 213, 109, 147, 46,
];
pub(super) const BASE_SIG: [u8; 64] = [
    139, 123, 142, 21, 60, 60, 207, 145, 158, 173, 43, 118, 116, 182, 225, 100, 84, 146, 21, 187,
    193, 165, 12, 79, 180, 53, 0, 211, 165, 46, 111, 177, 41, 8, 82, 58, 26, 204, 110, 5, 191, 12,
    211, 15, 29, 234, 250, 47, 14, 59, 246, 45, 90, 248, 136, 35, 134, 179, 142, 104, 48, 192, 43,
    13,
];
pub(super) const UPDATE: &[u8] = b"\
    PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00!\x00\x08\x9b0>\xae\x00\x00\x00\xae\x00\x00\x00\
    \x0b\x00\x00\x00plugin.json{\"id\":\"sample.offline\",\"version\":\"0.0.2\",\"name\":\"Signe\
    d\x20sample\",\"api_version\":\"0.0.9\",\"protocol\":2,\"abi\":2,\"entry\":\"plugin.wasm\",\
    \"permissions\":[\"notifications\",\"read_state\"]}PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\
    \x00!\x00\xce3K\x1c\x08\x00\x00\x00\x08\x00\x00\x00\x0b\x00\x00\x00plugin.wasm\x00asm\x01\
    \x00\x00\x00PK\x01\x02\x14\x03\x14\x00\x00\x00\x00\x00\x00\x00!\x00\x08\x9b0>\xae\x00\x00\
    \x00\xae\x00\x00\x00\x0b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x80\x01\x00\x00\x00\x00\
    plugin.jsonPK\x01\x02\x14\x03\x14\x00\x00\x00\x00\x00\x00\x00!\x00\xce3K\x1c\x08\x00\x00\x00\
    \x08\x00\x00\x00\x0b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x80\x01\xd7\x00\x00\x00plug\
    in.wasmPK\x05\x06\x00\x00\x00\x00\x02\x00\x02\x00r\x00\x00\x00\x08\x01\x00\x00\x00\x00";
pub(super) const UPDATE_SHA: [u8; 32] = [
    200, 104, 210, 244, 119, 166, 85, 59, 222, 185, 153, 26, 244, 20, 63, 103, 167, 116, 67, 8,
    192, 28, 35, 48, 115, 144, 80, 147, 237, 217, 63, 223,
];
pub(super) const UPDATE_SIG: [u8; 64] = [
    98, 105, 205, 127, 92, 107, 79, 180, 214, 68, 34, 180, 227, 206, 100, 241, 93, 42, 14, 92, 140,
    115, 59, 21, 19, 215, 70, 213, 235, 31, 36, 2, 233, 247, 54, 119, 217, 52, 161, 166, 76, 187,
    9, 233, 142, 97, 124, 171, 213, 196, 150, 26, 237, 59, 172, 139, 168, 125, 42, 25, 242, 233,
    201, 11,
];
