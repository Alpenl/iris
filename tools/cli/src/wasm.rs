//! Bounded pure-Rust Core v1 WebAssembly validator for Iris V2 plugin modules.
//! Inspects magic/version, section framing, imports, memory limits, exports and
//! code boundaries without instantiating or executing any guest code.
use std::collections::BTreeMap;

const MAGIC: &[u8; 8] = b"\0asm\x01\0\0\0";
const MAX_TYPES: usize = 65_536;
const MAX_FUNCS: usize = 65_536;
const MAX_IMPORTS: usize = 4_096;
const MAX_EXPORTS: usize = 4_096;
const MAX_PARAMS: usize = 256;
const MAX_RESULTS: usize = 16;
/// Matches `crates/iris-plugin-host/src/wasm/guest.rs::MEMORY_LIMIT` (128 MiB).
const MAX_MEMORY_PAGES: u32 = 2_048;

const I32: u8 = 0x7f;
const I64: u8 = 0x7e;

/// Exact Iris V2 host import allowlist matching
/// `crates/iris-plugin-host/src/wasm/imports.rs`.
const ALLOWED_IMPORTS: &[(&str, &[u8], &[u8])] = &[
    ("host_submit", &[I32, I32], &[I64]),
    ("host_blob_new", &[I32, I32], &[I64]),
    ("host_blob_len", &[I64], &[I64]),
    ("host_blob_read", &[I64, I64, I32, I32], &[I64]),
    ("host_close", &[I64], &[I32]),
    ("host_stream_reply", &[I64, I64, I32], &[I64]),
    ("host_stream_fail", &[I64, I32], &[I32]),
    ("host_crypto", &[I32, I32, I32, I32, I32, I32], &[I64]),
    ("host_random", &[I32, I32], &[I32]),
    ("host_clock", &[I32], &[I64]),
];

/// Exact Iris V2 guest ABI function exports matching
/// `crates/iris-plugin-host/src/wasm/guest.rs`.
const REQUIRED_EXPORTS: &[(&str, &[u8], &[u8])] = &[
    ("iris_abi_version", &[], &[I32]),
    ("iris_alloc", &[I32], &[I32]),
    ("iris_dealloc", &[I32, I32], &[]),
    ("iris_on_event", &[I32, I32], &[I64]),
];

fn read_u8(bytes: &[u8], cursor: &mut usize, end: usize) -> Option<u8> {
    if *cursor >= end {
        return None;
    }
    let value = bytes[*cursor];
    *cursor += 1;
    Some(value)
}

fn read_u32(bytes: &[u8], cursor: &mut usize, end: usize) -> Option<u32> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = read_u8(bytes, cursor, end)?;
        if shift == 28 && byte >= 0x10 {
            return None;
        }
        value |= u32::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

fn read_name<'a>(bytes: &'a [u8], cursor: &mut usize, end: usize) -> Option<&'a str> {
    let len = read_u32(bytes, cursor, end)? as usize;
    let next = cursor.checked_add(len)?;
    if next > end {
        return None;
    }
    let text = std::str::from_utf8(&bytes[*cursor..next]).ok()?;
    *cursor = next;
    Some(text)
}

fn is_valtype(byte: u8) -> bool {
    matches!(byte, 0x7f | 0x7e | 0x7d | 0x7c | 0x7b | 0x70 | 0x6f)
}

/// Canonical WebAssembly non-custom section order (DataCount=12 precedes Code=10).
fn section_order(id: u8) -> Option<u8> {
    match id {
        1 => Some(1),
        2 => Some(2),
        3 => Some(3),
        4 => Some(4),
        5 => Some(5),
        6 => Some(6),
        7 => Some(7),
        8 => Some(8),
        9 => Some(9),
        12 => Some(10),
        10 => Some(11),
        11 => Some(12),
        _ => None,
    }
}

pub(crate) fn validate(bytes: &[u8]) -> Result<(), &'static str> {
    if !bytes.starts_with(MAGIC) {
        return Err("invalid Wasm module header");
    }
    let mut cursor = MAGIC.len();
    let total = bytes.len();
    let mut last_order = 0u8;
    let mut seen_type = false;
    let mut seen_func = false;
    let mut seen_mem = false;
    let mut seen_export = false;
    let mut seen_code = false;

    let mut types: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut func_types: Vec<u32> = Vec::new();
    let mut defined_funcs = 0usize;
    let mut exports: BTreeMap<&str, (u8, u32)> = BTreeMap::new();

    while cursor < total {
        let id = read_u8(bytes, &mut cursor, total).ok_or("truncated Wasm section header")?;
        let size = read_u32(bytes, &mut cursor, total).ok_or("invalid Wasm section length")?;
        let end = cursor
            .checked_add(size as usize)
            .filter(|&e| e <= total)
            .ok_or("truncated Wasm section payload")?;

        if id == 0 {
            read_name(bytes, &mut cursor, end).ok_or("invalid Wasm custom section name")?;
            cursor = end;
            continue;
        }
        let order = section_order(id).ok_or("invalid Wasm section identifier")?;
        if order <= last_order {
            return Err("duplicate or out-of-order Wasm section");
        }
        last_order = order;

        match id {
            1 => {
                seen_type = true;
                let count =
                    read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm type count")? as usize;
                if count > MAX_TYPES {
                    return Err("excessive Wasm type definitions");
                }
                types.reserve(count);
                for _ in 0..count {
                    if read_u8(bytes, &mut cursor, end) != Some(0x60) {
                        return Err("unsupported Wasm type entry");
                    }
                    let param_count = read_u32(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm parameter count")?
                        as usize;
                    if param_count > MAX_PARAMS || cursor.saturating_add(param_count) > end {
                        return Err("invalid Wasm parameter list");
                    }
                    let params = &bytes[cursor..cursor + param_count];
                    if !params.iter().copied().all(is_valtype) {
                        return Err("invalid Wasm parameter value type");
                    }
                    cursor += param_count;
                    let result_count = read_u32(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm result count")?
                        as usize;
                    if result_count > MAX_RESULTS || cursor.saturating_add(result_count) > end {
                        return Err("invalid Wasm result list");
                    }
                    let results = &bytes[cursor..cursor + result_count];
                    if !results.iter().copied().all(is_valtype) {
                        return Err("invalid Wasm result value type");
                    }
                    cursor += result_count;
                    types.push((params.to_vec(), results.to_vec()));
                }
                if cursor != end {
                    return Err("trailing bytes in Wasm type section");
                }
            }
            2 => {
                let count =
                    read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm import count")? as usize;
                if count > MAX_IMPORTS {
                    return Err("excessive Wasm imports");
                }
                for _ in 0..count {
                    let module =
                        read_name(bytes, &mut cursor, end).ok_or("invalid Wasm import module")?;
                    let field =
                        read_name(bytes, &mut cursor, end).ok_or("invalid Wasm import field")?;
                    let kind =
                        read_u8(bytes, &mut cursor, end).ok_or("truncated Wasm import kind")?;
                    if module != "iris_v2" {
                        return Err("disallowed Wasm import module");
                    }
                    if kind != 0x00 {
                        return Err("disallowed Wasm import kind");
                    }
                    let type_idx = read_u32(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm import type index")?;
                    let Some(&(_, exp_params, exp_results)) =
                        ALLOWED_IMPORTS.iter().find(|&&(name, _, _)| name == field)
                    else {
                        return Err("disallowed Wasm import function");
                    };
                    let Some((params, results)) = types.get(type_idx as usize) else {
                        return Err("invalid Wasm import type index");
                    };
                    if params.as_slice() != exp_params || results.as_slice() != exp_results {
                        return Err("incompatible Wasm import signature");
                    }
                    func_types.push(type_idx);
                }
                if cursor != end {
                    return Err("trailing bytes in Wasm import section");
                }
            }
            3 => {
                seen_func = true;
                let count = read_u32(bytes, &mut cursor, end)
                    .ok_or("invalid Wasm function count")? as usize;
                if count > MAX_FUNCS {
                    return Err("excessive Wasm function declarations");
                }
                defined_funcs = count;
                func_types.reserve(count);
                for _ in 0..count {
                    let type_idx = read_u32(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm function type index")?;
                    if (type_idx as usize) >= types.len() {
                        return Err("invalid Wasm function type index");
                    }
                    func_types.push(type_idx);
                }
                if cursor != end {
                    return Err("trailing bytes in Wasm function section");
                }
            }
            5 => {
                seen_mem = true;
                let count = read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm memory count")?;
                if count != 1 {
                    return Err("expected exactly one Wasm linear memory");
                }
                let flags = read_u8(bytes, &mut cursor, end).ok_or("invalid Wasm memory flags")?;
                if flags > 1 {
                    return Err("unsupported Wasm memory flags");
                }
                let min = read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm memory minimum")?;
                if min > MAX_MEMORY_PAGES {
                    return Err("Wasm memory exceeds host limit");
                }
                if flags == 1 {
                    let max =
                        read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm memory maximum")?;
                    if max < min {
                        return Err("invalid Wasm memory limits");
                    }
                }
                if cursor != end {
                    return Err("trailing bytes in Wasm memory section");
                }
            }
            7 => {
                seen_export = true;
                let count =
                    read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm export count")? as usize;
                if count > MAX_EXPORTS {
                    return Err("excessive Wasm exports");
                }
                for _ in 0..count {
                    let name =
                        read_name(bytes, &mut cursor, end).ok_or("invalid Wasm export name")?;
                    let kind =
                        read_u8(bytes, &mut cursor, end).ok_or("truncated Wasm export kind")?;
                    if kind > 0x03 {
                        return Err("invalid Wasm export kind");
                    }
                    let index =
                        read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm export index")?;
                    if exports.insert(name, (kind, index)).is_some() {
                        return Err("duplicate Wasm export");
                    }
                }
                if cursor != end {
                    return Err("trailing bytes in Wasm export section");
                }
            }
            10 => {
                seen_code = true;
                let bodies = read_u32(bytes, &mut cursor, end)
                    .ok_or("invalid Wasm code body count")? as usize;
                if bodies != defined_funcs {
                    return Err("Wasm code section does not match function count");
                }
                for _ in 0..bodies {
                    let body_len = read_u32(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm function body length")?
                        as usize;
                    let body_end = cursor
                        .checked_add(body_len)
                        .filter(|&e| body_len >= 2 && e <= end)
                        .ok_or("truncated Wasm function body")?;
                    if bytes[body_end - 1] != 0x0b {
                        return Err("Wasm function body missing end opcode");
                    }
                    cursor = body_end;
                }
                if cursor != end {
                    return Err("trailing bytes in Wasm code section");
                }
            }
            _ => {
                cursor = end;
            }
        }
    }

    if !(seen_type && seen_func && seen_mem && seen_export && seen_code) || defined_funcs == 0 {
        return Err("incomplete Wasm module missing required sections");
    }
    if exports.get("memory") != Some(&(0x02, 0)) {
        return Err("missing required Wasm memory export");
    }
    for &(name, exp_params, exp_results) in REQUIRED_EXPORTS {
        let Some(&(kind, func_idx)) = exports.get(name) else {
            return Err("missing required Iris V2 Wasm export");
        };
        if kind != 0x00 {
            return Err("missing required Iris V2 Wasm export");
        }
        let Some(&type_idx) = func_types.get(func_idx as usize) else {
            return Err("invalid Iris V2 Wasm export function index");
        };
        let Some((params, results)) = types.get(type_idx as usize) else {
            return Err("invalid Iris V2 Wasm export function index");
        };
        if params.as_slice() != exp_params || results.as_slice() != exp_results {
            return Err("incompatible Iris V2 Wasm export signature");
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn minimal_v2_module() -> Vec<u8> {
    build_test_module(
        &[],
        &[
            "memory",
            "iris_abi_version",
            "iris_alloc",
            "iris_dealloc",
            "iris_on_event",
        ],
    )
}

#[cfg(test)]
fn encode_u32(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

#[cfg(test)]
fn encode_section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    encode_u32(out, body.len() as u32);
    out.extend_from_slice(body);
}

#[cfg(test)]
fn encode_name(out: &mut Vec<u8>, name: &str) {
    encode_u32(out, name.len() as u32);
    out.extend_from_slice(name.as_bytes());
}

#[cfg(test)]
fn build_test_module(imports: &[(&str, &str, u8, u32)], export_names: &[&str]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    // Section 1: Types (0: ()->i32, 1: (i32)->i32, 2: (i32,i32)->(), 3: (i32,i32)->i64)
    let mut sec_type = Vec::new();
    encode_u32(&mut sec_type, 4);
    for (params, results) in [
        (&[][..], &[I32][..]),
        (&[I32][..], &[I32][..]),
        (&[I32, I32][..], &[][..]),
        (&[I32, I32][..], &[I64][..]),
    ] {
        sec_type.push(0x60);
        encode_u32(&mut sec_type, params.len() as u32);
        sec_type.extend_from_slice(params);
        encode_u32(&mut sec_type, results.len() as u32);
        sec_type.extend_from_slice(results);
    }
    encode_section(&mut out, 1, &sec_type);

    // Section 2: Optional Imports
    let mut imported_funcs = 0u32;
    if !imports.is_empty() {
        let mut sec_imp = Vec::new();
        encode_u32(&mut sec_imp, imports.len() as u32);
        for &(module, field, kind, type_idx) in imports {
            encode_name(&mut sec_imp, module);
            encode_name(&mut sec_imp, field);
            sec_imp.push(kind);
            if kind == 0x00 {
                encode_u32(&mut sec_imp, type_idx);
                imported_funcs += 1;
            } else if kind == 0x02 {
                // Imported memory limits (min = 1)
                sec_imp.extend_from_slice(&[0x00, 0x01]);
            }
        }
        encode_section(&mut out, 2, &sec_imp);
    }

    // Section 3: Functions (4 defined ABI funcs)
    encode_section(&mut out, 3, &[4, 0, 1, 2, 3]);
    // Section 5: Memory (1 memory, min 1 page)
    encode_section(&mut out, 5, &[1, 0, 1]);

    // Section 7: Exports
    let mut sec_exp = Vec::new();
    encode_u32(&mut sec_exp, export_names.len() as u32);
    for &name in export_names {
        encode_name(&mut sec_exp, name);
        match name {
            "memory" => {
                sec_exp.push(0x02);
                encode_u32(&mut sec_exp, 0);
            }
            "iris_abi_version" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported_funcs);
            }
            "iris_alloc" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported_funcs + 1);
            }
            "iris_dealloc" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported_funcs + 2);
            }
            "iris_on_event" => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported_funcs + 3);
            }
            _ => {
                sec_exp.push(0x00);
                encode_u32(&mut sec_exp, imported_funcs);
            }
        }
    }
    encode_section(&mut out, 7, &sec_exp);

    // Section 10: Code (4 minimal valid bodies)
    let bodies: [&[u8]; 4] = [
        &[0, 0x41, 0x02, 0x0b], // () -> i32: i32.const 2; end
        &[0, 0x41, 0x00, 0x0b], // (i32) -> i32: i32.const 0; end
        &[0, 0x0b],             // (i32, i32) -> (): end
        &[0, 0x42, 0x00, 0x0b], // (i32, i32) -> i64: i64.const 0; end
    ];
    let mut sec_code = Vec::new();
    encode_u32(&mut sec_code, bodies.len() as u32);
    for body in bodies {
        encode_u32(&mut sec_code, body.len() as u32);
        sec_code.extend_from_slice(body);
    }
    encode_section(&mut out, 10, &sec_code);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Read, path::Path};
    use zip::ZipArchive;

    #[test]
    fn accepts_minimal_v2_module_and_allowed_iris_v2_imports() {
        validate(&minimal_v2_module()).unwrap();
        let with_submit = build_test_module(
            &[("iris_v2", "host_submit", 0x00, 3)],
            &[
                "memory",
                "iris_abi_version",
                "iris_alloc",
                "iris_dealloc",
                "iris_on_event",
            ],
        );
        validate(&with_submit).unwrap();
    }

    #[test]
    fn accepts_real_frozen_bundled_official_wasm_modules() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/Plugins");
        for archive_name in ["iris.guides.irisplugin", "iris.webdav.irisplugin"] {
            let bytes = fs::read(root.join(archive_name)).unwrap();
            let mut zip = ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
            let mut wasm = Vec::new();
            zip.by_name("plugin.wasm")
                .unwrap()
                .read_to_end(&mut wasm)
                .unwrap();
            validate(&wasm).unwrap_or_else(|err| panic!("{archive_name} rejected: {err}"));
        }
    }

    #[test]
    fn rejects_bad_headers_header_only_and_truncated_sections() {
        let valid = minimal_v2_module();
        for bad in [
            &b""[..],
            &b"\0asm\x01\0\0"[..],
            &b"\0asm\x02\0\0\0"[..],
            &b"(module)"[..],
            MAGIC,
            &valid[..valid.len() - 1],
        ] {
            assert!(validate(bad).is_err(), "accepted {bad:?}");
        }
        // Invalid section id > 12
        let mut bad_id = valid.clone();
        bad_id.extend_from_slice(&[13, 0]);
        assert!(validate(&bad_id).is_err());
        // Duplicate export section
        let mut dup_export = valid.clone();
        dup_export.extend_from_slice(&[7, 1, 0]);
        assert!(validate(&dup_export).is_err());
        // Function body not ending in 0x0b
        let mut bad_end = valid;
        *bad_end.last_mut().unwrap() = 0x01;
        assert!(validate(&bad_end).is_err());
    }

    #[test]
    fn rejects_wasi_unknown_module_unknown_function_and_non_func_imports() {
        let exports = [
            "memory",
            "iris_abi_version",
            "iris_alloc",
            "iris_dealloc",
            "iris_on_event",
        ];
        for imports in [
            &[("wasi_snapshot_preview1", "fd_write", 0x00, 3)][..],
            &[("env", "host_submit", 0x00, 3)][..],
            &[("iris_v2", "host_shell", 0x00, 3)][..],
            &[("iris_v2", "host_submit", 0x00, 0)][..], // wrong signature
            &[("iris_v2", "memory", 0x02, 0)][..],      // non-function import
        ] {
            let module = build_test_module(imports, &exports);
            assert!(validate(&module).is_err(), "accepted {imports:?}");
        }
    }

    #[test]
    fn rejects_missing_memory_or_required_abi_exports() {
        for missing in [
            "memory",
            "iris_abi_version",
            "iris_alloc",
            "iris_dealloc",
            "iris_on_event",
        ] {
            let exports: Vec<&str> = [
                "memory",
                "iris_abi_version",
                "iris_alloc",
                "iris_dealloc",
                "iris_on_event",
            ]
            .into_iter()
            .filter(|&name| name != missing)
            .collect();
            let module = build_test_module(&[], &exports);
            assert!(validate(&module).is_err(), "accepted missing {missing}");
        }
    }
}
