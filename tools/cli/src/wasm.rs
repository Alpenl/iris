//! Bounded pure-Rust Core v1 WebAssembly validator for Iris V2 plugin modules.
//! Inspects magic/version, section framing, imports, memory limits, exports and
//! code boundaries without instantiating or executing any guest code.
use std::collections::HashSet;

const MAGIC: &[u8; 8] = b"\0asm\x01\0\0\0";
const MAX_TYPES: usize = 65_536;
const MAX_FUNCS: usize = 65_536;
const MAX_IMPORTS: usize = 4_096;
const MAX_EXPORTS: usize = 4_096;
const MAX_PARAMS: usize = 256;
const MAX_RESULTS: usize = 16;
const MAX_MEMORY_PAGES: u32 = 2_048;
const MAX_SPEC_MEMORY_PAGES: u32 = 65_536;
const MAX_TABLE_ELEMENTS: u32 = 16_384;
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;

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

const REQUIRED_EXPORTS: &[(&str, &[u8], &[u8])] = &[
    ("iris_abi_version", &[], &[I32]),
    ("iris_alloc", &[I32], &[I32]),
    ("iris_dealloc", &[I32, I32], &[]),
    ("iris_on_event", &[I32, I32], &[I64]),
];

#[inline(always)]
fn read_u8(bytes: &[u8], cursor: &mut usize, end: usize) -> Option<u8> {
    let pos = *cursor;
    (pos < end).then(|| {
        *cursor = pos + 1;
        bytes[pos]
    })
}

#[cold]
fn read_u32_slow(bytes: &[u8], cursor: &mut usize, end: usize, first: u8) -> Option<u32> {
    let (mut value, mut shift) = (u32::from(first & 0x7f), 7u32);
    while shift < 35 {
        let byte = read_u8(bytes, cursor, end)?;
        if shift == 28 && byte >= 0x10 {
            return None;
        }
        value |= u32::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

#[inline(always)]
fn read_u32(bytes: &[u8], cursor: &mut usize, end: usize) -> Option<u32> {
    let first = read_u8(bytes, cursor, end)?;
    if first < 0x80 {
        Some(u32::from(first))
    } else {
        read_u32_slow(bytes, cursor, end, first)
    }
}

#[inline(always)]
fn read_name<'a>(bytes: &'a [u8], cursor: &mut usize, end: usize) -> Option<&'a str> {
    let len = read_u32(bytes, cursor, end)? as usize;
    let next = cursor.checked_add(len).filter(|&n| n <= end)?;
    let text = std::str::from_utf8(&bytes[*cursor..next]).ok()?;
    *cursor = next;
    Some(text)
}

#[inline(always)]
fn read_bounded_count(
    bytes: &[u8],
    cursor: &mut usize,
    end: usize,
    max: usize,
    min_item_bytes: usize,
    count_err: &'static str,
    max_err: &'static str,
) -> Result<usize, &'static str> {
    let count = read_u32(bytes, cursor, end).ok_or(count_err)? as usize;
    if count > max {
        return Err(max_err);
    }
    if count > (end - *cursor) / min_item_bytes {
        return Err("truncated Wasm section payload");
    }
    Ok(count)
}

#[inline(always)]
fn read_valtypes<'a>(
    bytes: &'a [u8],
    cursor: &mut usize,
    end: usize,
    max: usize,
    err: &'static str,
) -> Result<&'a [u8], &'static str> {
    let count = read_u32(bytes, cursor, end).ok_or(err)? as usize;
    if count > max || cursor.saturating_add(count) > end {
        return Err(err);
    }
    let slice = &bytes[*cursor..*cursor + count];
    if !slice
        .iter()
        .all(|b| matches!(b, 0x7f | 0x7e | 0x7d | 0x7c | 0x7b | 0x70 | 0x6f))
    {
        return Err("invalid Wasm value type");
    }
    *cursor += count;
    Ok(slice)
}

#[inline(always)]
fn section_order(id: u8) -> Option<u8> {
    match id {
        1..=9 => Some(id),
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
    let (mut cursor, total) = (MAGIC.len(), bytes.len());
    let (
        mut last_order,
        mut required_sections,
        mut defined_funcs,
        mut table_count,
        mut has_memory_export,
    ) = (0u8, 0u8, 0usize, 0u32, false);
    let mut types: Vec<(&[u8], &[u8])> = Vec::new();
    let mut func_types: Vec<u32> = Vec::new();
    let mut seen_exports: HashSet<&str> = HashSet::new();
    let mut req_export_funcs = [None; REQUIRED_EXPORTS.len()];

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
                required_sections |= 1 << 0;
                let count = read_bounded_count(
                    bytes,
                    &mut cursor,
                    end,
                    MAX_TYPES,
                    3,
                    "invalid Wasm type count",
                    "excessive Wasm type definitions",
                )?;
                types.reserve(count);
                for _ in 0..count {
                    if read_u8(bytes, &mut cursor, end) != Some(0x60) {
                        return Err("unsupported Wasm type entry");
                    }
                    let params = read_valtypes(
                        bytes,
                        &mut cursor,
                        end,
                        MAX_PARAMS,
                        "invalid Wasm parameter list",
                    )?;
                    let results = read_valtypes(
                        bytes,
                        &mut cursor,
                        end,
                        MAX_RESULTS,
                        "invalid Wasm result list",
                    )?;
                    types.push((params, results));
                }
            }
            2 => {
                let count = read_bounded_count(
                    bytes,
                    &mut cursor,
                    end,
                    MAX_IMPORTS,
                    4,
                    "invalid Wasm import count",
                    "excessive Wasm imports",
                )?;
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
                    let &(_, exp_params, exp_results) = ALLOWED_IMPORTS
                        .iter()
                        .find(|&&(name, _, _)| name == field)
                        .ok_or("disallowed Wasm import function")?;
                    let &(params, results) = types
                        .get(type_idx as usize)
                        .ok_or("invalid Wasm import type index")?;
                    if params != exp_params || results != exp_results {
                        return Err("incompatible Wasm import signature");
                    }
                    func_types.push(type_idx);
                }
            }
            3 => {
                required_sections |= 1 << 1;
                let count = read_bounded_count(
                    bytes,
                    &mut cursor,
                    end,
                    MAX_FUNCS,
                    1,
                    "invalid Wasm function count",
                    "excessive Wasm function declarations",
                )?;
                defined_funcs = count;
                func_types.reserve(count);
                let type_len = types.len();
                for _ in 0..count {
                    let type_idx = read_u32(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm function type index")?;
                    if (type_idx as usize) >= type_len {
                        return Err("invalid Wasm function type index");
                    }
                    func_types.push(type_idx);
                }
            }
            4 => {
                let count = read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm table count")?;
                if count > 1 {
                    return Err("expected at most one Wasm table");
                }
                table_count = count;
                for _ in 0..count {
                    let elem_type = read_u8(bytes, &mut cursor, end)
                        .ok_or("invalid Wasm table element type")?;
                    if !matches!(elem_type, 0x70 | 0x6f) {
                        return Err("unsupported Wasm table element type");
                    }
                    let flags =
                        read_u8(bytes, &mut cursor, end).ok_or("invalid Wasm table flags")?;
                    if flags > 1 {
                        return Err("unsupported Wasm table flags");
                    }
                    let min =
                        read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm table minimum")?;
                    if min > MAX_TABLE_ELEMENTS {
                        return Err("Wasm table exceeds host limit");
                    }
                    if flags == 1 {
                        let max = read_u32(bytes, &mut cursor, end)
                            .ok_or("invalid Wasm table maximum")?;
                        if max < min {
                            return Err("invalid Wasm table limits");
                        }
                    }
                }
            }
            5 => {
                required_sections |= 1 << 2;
                if read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm memory count")? != 1 {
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
                    if max < min || max > MAX_SPEC_MEMORY_PAGES {
                        return Err("invalid Wasm memory limits");
                    }
                }
            }
            7 => {
                required_sections |= 1 << 3;
                let count = read_bounded_count(
                    bytes,
                    &mut cursor,
                    end,
                    MAX_EXPORTS,
                    3,
                    "invalid Wasm export count",
                    "excessive Wasm exports",
                )?;
                seen_exports.reserve(count);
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
                    if (kind == 0x00 && (index as usize) >= func_types.len())
                        || (kind == 0x01 && index >= table_count)
                        || (kind == 0x02 && index != 0)
                    {
                        return Err("invalid Wasm export index");
                    }
                    if !seen_exports.insert(name) {
                        return Err("duplicate Wasm export");
                    }
                    if name == "memory" {
                        has_memory_export = kind == 0x02 && index == 0;
                    } else if kind == 0x00
                        && let Some(slot) =
                            REQUIRED_EXPORTS.iter().position(|&(req, _, _)| req == name)
                    {
                        req_export_funcs[slot] = Some(index);
                    }
                }
            }
            8 => {
                let func_idx =
                    read_u32(bytes, &mut cursor, end).ok_or("invalid Wasm start index")?;
                let &type_idx = func_types
                    .get(func_idx as usize)
                    .ok_or("invalid Wasm start index")?;
                if types.get(type_idx as usize) != Some(&(&[][..], &[][..])) {
                    return Err("invalid Wasm start function");
                }
            }
            10 => {
                required_sections |= 1 << 4;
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
            }
            _ => cursor = end,
        }
        if cursor != end {
            return Err("trailing bytes in Wasm section");
        }
    }

    if required_sections != 0b1_1111 || defined_funcs == 0 {
        return Err("incomplete Wasm module missing required sections");
    }
    if !has_memory_export {
        return Err("missing required Wasm memory export");
    }
    for (slot, &(_, exp_params, exp_results)) in REQUIRED_EXPORTS.iter().enumerate() {
        let func_idx = req_export_funcs[slot].ok_or("missing required Iris V2 Wasm export")?;
        let &(params, results) = func_types
            .get(func_idx as usize)
            .and_then(|&ti| types.get(ti as usize))
            .ok_or("invalid Iris V2 Wasm export function index")?;
        if params != exp_params || results != exp_results {
            return Err("incompatible Iris V2 Wasm export signature");
        }
    }
    Ok(())
}

#[cfg(test)]
const DEFAULT_EXPORTS: [&str; 5] = [
    "memory",
    "iris_abi_version",
    "iris_alloc",
    "iris_dealloc",
    "iris_on_event",
];

#[cfg(test)]
pub(crate) fn minimal_v2_module() -> Vec<u8> {
    build_test_module(&[], &DEFAULT_EXPORTS)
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
    let mut sec_type = vec![4];
    for (p, r) in [
        (&[][..], &[I32][..]),
        (&[I32][..], &[I32][..]),
        (&[I32, I32][..], &[][..]),
        (&[I32, I32][..], &[I64][..]),
    ] {
        sec_type.push(0x60);
        encode_u32(&mut sec_type, p.len() as u32);
        sec_type.extend_from_slice(p);
        encode_u32(&mut sec_type, r.len() as u32);
        sec_type.extend_from_slice(r);
    }
    encode_section(&mut out, 1, &sec_type);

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
                sec_imp.extend_from_slice(&[0x00, 0x01]);
            }
        }
        encode_section(&mut out, 2, &sec_imp);
    }

    encode_section(&mut out, 3, &[4, 0, 1, 2, 3]);
    encode_section(&mut out, 5, &[1, 0, 1]);

    let mut sec_exp = Vec::new();
    encode_u32(&mut sec_exp, export_names.len() as u32);
    for &name in export_names {
        encode_name(&mut sec_exp, name);
        let (kind, idx) = match name {
            "memory" => (0x02, 0),
            "iris_alloc" => (0x00, imported_funcs + 1),
            "iris_dealloc" => (0x00, imported_funcs + 2),
            "iris_on_event" => (0x00, imported_funcs + 3),
            _ => (0x00, imported_funcs),
        };
        sec_exp.push(kind);
        encode_u32(&mut sec_exp, idx);
    }
    encode_section(&mut out, 7, &sec_exp);

    let mut sec_code = vec![4];
    for body in [
        &[0, 0x41, 0x02, 0x0b][..],
        &[0, 0x41, 0x00, 0x0b],
        &[0, 0x0b],
        &[0, 0x42, 0x00, 0x0b],
    ] {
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
        validate(&build_test_module(
            &[("iris_v2", "host_submit", 0x00, 3)],
            &DEFAULT_EXPORTS,
        ))
        .unwrap();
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
        let mut bad_id = valid.clone();
        bad_id.extend_from_slice(&[13, 0]);
        assert!(validate(&bad_id).is_err());
        let mut dup_export = valid.clone();
        dup_export.extend_from_slice(&[7, 1, 0]);
        assert!(validate(&dup_export).is_err());
        let mut bad_end = valid;
        *bad_end.last_mut().unwrap() = 0x01;
        assert!(validate(&bad_end).is_err());
    }

    #[test]
    fn rejects_wasi_unknown_module_unknown_function_and_non_func_imports() {
        for imports in [
            &[("wasi_snapshot_preview1", "fd_write", 0x00, 3)][..],
            &[("env", "host_submit", 0x00, 3)][..],
            &[("iris_v2", "host_shell", 0x00, 3)][..],
            &[("iris_v2", "host_submit", 0x00, 0)][..],
            &[("iris_v2", "memory", 0x02, 0)][..],
        ] {
            assert!(
                validate(&build_test_module(imports, &DEFAULT_EXPORTS)).is_err(),
                "accepted {imports:?}"
            );
        }
    }

    #[test]
    fn rejects_missing_memory_or_required_abi_exports() {
        for missing in DEFAULT_EXPORTS {
            let exports: Vec<&str> = DEFAULT_EXPORTS
                .into_iter()
                .filter(|&n| n != missing)
                .collect();
            assert!(
                validate(&build_test_module(&[], &exports)).is_err(),
                "accepted missing {missing}"
            );
        }
    }

    #[test]
    fn rejects_forged_counts_dangling_exports_oversized_memory_max_and_bad_start() {
        let mut forged = MAGIC.to_vec();
        encode_section(&mut forged, 1, &[0x80, 0x80, 0x04]);
        assert!(validate(&forged).is_err());

        let mut bad_mem = MAGIC.to_vec();
        encode_section(&mut bad_mem, 1, &[1, 0x60, 0, 0]);
        encode_section(&mut bad_mem, 3, &[1, 0]);
        let mut mem_sec = vec![1, 1, 1];
        encode_u32(&mut mem_sec, MAX_SPEC_MEMORY_PAGES + 1);
        encode_section(&mut bad_mem, 5, &mem_sec);
        assert_eq!(validate(&bad_mem), Err("invalid Wasm memory limits"));

        let mut bad_exp = MAGIC.to_vec();
        encode_section(&mut bad_exp, 1, &[1, 0x60, 0, 0]);
        encode_section(&mut bad_exp, 3, &[1, 0]);
        encode_section(&mut bad_exp, 5, &[1, 0, 1]);
        let mut exp_sec = vec![1];
        encode_name(&mut exp_sec, "dangling");
        exp_sec.push(0x00);
        encode_u32(&mut exp_sec, 99);
        encode_section(&mut bad_exp, 7, &exp_sec);
        assert_eq!(validate(&bad_exp), Err("invalid Wasm export index"));

        let mut bad_start = MAGIC.to_vec();
        encode_section(&mut bad_start, 1, &[1, 0x60, 0, 1, I32]);
        encode_section(&mut bad_start, 3, &[1, 0]);
        encode_section(&mut bad_start, 5, &[1, 0, 1]);
        encode_section(&mut bad_start, 8, &[0]);
        assert_eq!(validate(&bad_start), Err("invalid Wasm start function"));
    }

    fn build_module_with_table(table_sec: Option<&[u8]>, export_table: bool) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let mut sec_type = vec![4];
        for (p, r) in [
            (&[][..], &[I32][..]),
            (&[I32][..], &[I32][..]),
            (&[I32, I32][..], &[][..]),
            (&[I32, I32][..], &[I64][..]),
        ] {
            sec_type.push(0x60);
            encode_u32(&mut sec_type, p.len() as u32);
            sec_type.extend_from_slice(p);
            encode_u32(&mut sec_type, r.len() as u32);
            sec_type.extend_from_slice(r);
        }
        encode_section(&mut out, 1, &sec_type);
        encode_section(&mut out, 3, &[4, 0, 1, 2, 3]);
        if let Some(body) = table_sec {
            encode_section(&mut out, 4, body);
        }
        encode_section(&mut out, 5, &[1, 0, 1]);
        let mut sec_exp = Vec::new();
        encode_u32(
            &mut sec_exp,
            DEFAULT_EXPORTS.len() as u32 + u32::from(export_table),
        );
        for &name in &DEFAULT_EXPORTS {
            encode_name(&mut sec_exp, name);
            let (kind, idx) = match name {
                "memory" => (0x02, 0),
                "iris_alloc" => (0x00, 1),
                "iris_dealloc" => (0x00, 2),
                "iris_on_event" => (0x00, 3),
                _ => (0x00, 0),
            };
            sec_exp.push(kind);
            encode_u32(&mut sec_exp, idx);
        }
        if export_table {
            encode_name(&mut sec_exp, "__indirect_function_table");
            sec_exp.push(0x01);
            encode_u32(&mut sec_exp, 0);
        }
        encode_section(&mut out, 7, &sec_exp);
        let mut sec_code = vec![4];
        for body in [
            &[0, 0x41, 0x02, 0x0b][..],
            &[0, 0x41, 0x00, 0x0b],
            &[0, 0x0b],
            &[0, 0x42, 0x00, 0x0b],
        ] {
            encode_u32(&mut sec_code, body.len() as u32);
            sec_code.extend_from_slice(body);
        }
        encode_section(&mut out, 10, &sec_code);
        out
    }

    #[test]
    fn rejects_excess_tables_and_oversized_initial_table_while_accepting_host_bounds() {
        // Normal controls: 0 tables, 1 funcref table at exact TABLE_LIMIT (16_384),
        // and 1 bounded externref table exported as table 0.
        validate(&build_module_with_table(Some(&[0]), false)).unwrap();

        let mut at_limit = vec![1, 0x70, 0x00];
        encode_u32(&mut at_limit, MAX_TABLE_ELEMENTS);
        validate(&build_module_with_table(Some(&at_limit), true)).unwrap();

        let mut bounded_ok = vec![1, 0x6f, 0x01];
        encode_u32(&mut bounded_ok, 16);
        encode_u32(&mut bounded_ok, MAX_TABLE_ELEMENTS + 100);
        validate(&build_module_with_table(Some(&bounded_ok), true)).unwrap();

        // Counterexample 1: >1 table rejected matching host num_tables <= 1.
        let two_tables = [2, 0x70, 0x00, 1, 0x70, 0x00, 1];
        assert_eq!(
            validate(&build_module_with_table(Some(&two_tables), false)),
            Err("expected at most one Wasm table")
        );

        // Counterexample 2: initial size 16_385 > TABLE_LIMIT rejected (both flags=0 and flags=1).
        let mut over_limit = vec![1, 0x70, 0x00];
        encode_u32(&mut over_limit, MAX_TABLE_ELEMENTS + 1);
        assert_eq!(
            validate(&build_module_with_table(Some(&over_limit), false)),
            Err("Wasm table exceeds host limit")
        );
        let mut over_limit_bounded = vec![1, 0x70, 0x01];
        encode_u32(&mut over_limit_bounded, MAX_TABLE_ELEMENTS + 1);
        encode_u32(&mut over_limit_bounded, MAX_TABLE_ELEMENTS + 1);
        assert_eq!(
            validate(&build_module_with_table(Some(&over_limit_bounded), false)),
            Err("Wasm table exceeds host limit")
        );

        // Counterexample 3: invalid element type, flags, inverted limits, and dangling table export.
        assert_eq!(
            validate(&build_module_with_table(Some(&[1, I32, 0x00, 1]), false)),
            Err("unsupported Wasm table element type")
        );
        assert_eq!(
            validate(&build_module_with_table(Some(&[1, 0x70, 0x02, 1]), false)),
            Err("unsupported Wasm table flags")
        );
        assert_eq!(
            validate(&build_module_with_table(
                Some(&[1, 0x70, 0x01, 10, 5]),
                false
            )),
            Err("invalid Wasm table limits")
        );
        assert_eq!(
            validate(&build_module_with_table(None, true)),
            Err("invalid Wasm export index")
        );
    }
}
