//! Bounded pure-Rust SFNT/OpenType validator and deterministic family-name rewriter
//! for per-package / per-window isolated plugin custom fonts (Plugin API `0.1.5`).
//!
//! Security invariants:
//! - Strictly zero external crate dependencies (`iris-api` remains `serde`-only).
//! - Rejects font collections (`ttcf`), compressed web containers (`wOFF`/`wOF2`),
//!   oversized payloads (`> MAX_FONT_BYTES`), embedded `SVG ` color tables,
//!   overlapping/out-of-bounds tables, corrupted checksums, and malformed `name` tables.
//! - Rewrites every identity `name` record (`nameID` 1, 3, 4, 6, 16, 18, 21) to a
//!   deterministic reserved internal family name (`irf-{slot}-{22hex}`, <= 28 ASCII chars)
//!   scoped to `(plugin_id, install_digest, generation, slot)`, recomputing both per-table
//!   checksums and `head.checkSumAdjustment`.

use std::collections::BTreeMap;

/// Maximum number of bundled font slots per theme or workbench (`"ui"`, `"mono"`).
pub const MAX_THEME_FONTS: usize = 2;
/// Maximum byte size of a single bundled `.ttf` or `.otf` font asset (4 MiB).
pub const MAX_FONT_BYTES: usize = 4 * 1024 * 1024;
/// Reserved ASCII family-name prefix for host-rewritten plugin custom fonts.
/// Untrusted `ui_font` / `mono_font` strings starting with this prefix are rejected.
pub const RESERVED_SCOPED_FONT_PREFIX: &str = "irf-";

const MIN_SFNT_BYTES: usize = 12;
const MAX_SFNT_TABLES: u16 = 64;
const MAX_NAME_RECORDS: u16 = 512;
const MAX_LANG_TAG_RECORDS: u16 = 64;
const HEAD_MAGIC: u32 = 0x5F0F_3CF5;
const SFNT_CHECKSUM_MAGIC: u32 = 0xB1B0_AFBA;

/// Returns `true` if `slot` is an allowed bundled plugin font slot (`"ui"` or `"mono"`).
pub fn is_valid_font_slot(slot: &str) -> bool {
    matches!(slot, "ui" | "mono")
}

/// Returns `true` if `path` is a safe packaged font path under `assets/` ending in `.ttf` or `.otf`.
pub fn is_safe_font_asset_path(path: &str) -> bool {
    crate::is_safe_asset_path(path, ".ttf") || crate::is_safe_asset_path(path, ".otf")
}

/// Returns `true` if `name` uses the host-reserved internal scoped plugin font prefix (`irf-`).
pub fn is_reserved_scoped_font_family(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.len() >= RESERVED_SCOPED_FONT_PREFIX.len()
        && trimmed.as_bytes()[..RESERVED_SCOPED_FONT_PREFIX.len()]
            .eq_ignore_ascii_case(RESERVED_SCOPED_FONT_PREFIX.as_bytes())
}

/// Derives a deterministic, process-internal SFNT family name unique to
/// `(plugin_id, install_digest, generation, slot)`.
///
/// Format: `irf-{u|m}-{22 lowercase hex chars}` (28 ASCII bytes, strictly `< 32` chars
/// for cross-platform CoreText / DirectWrite / GDI `LF_FACESIZE` compatibility).
pub fn scoped_font_family_name(
    plugin_id: &str,
    install_digest: &[u8; 32],
    generation: u64,
    slot: &str,
) -> String {
    let mut input = Vec::with_capacity(64 + plugin_id.len() + slot.len());
    let push_field = |buf: &mut Vec<u8>, bytes: &[u8]| {
        buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(bytes);
    };
    push_field(&mut input, b"iris-plugin-font-v1");
    push_field(&mut input, plugin_id.as_bytes());
    push_field(&mut input, install_digest);
    push_field(&mut input, &generation.to_le_bytes());
    push_field(&mut input, slot.as_bytes());

    let digest = sha256(&input);
    let slot_code = match slot {
        "ui" => 'u',
        "mono" => 'm',
        _ => 'x',
    };
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(28);
    out.push_str(RESERVED_SCOPED_FONT_PREFIX);
    out.push(slot_code);
    out.push('-');
    for &byte in &digest[..11] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0F) as usize] as char);
    }
    out
}

/// Summary metadata returned by [`validate_sfnt_font`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedFontInfo {
    /// `false` for TrueType outlines (`0x00010000`), `true` for OpenType CFF (`OTTO`).
    pub is_cff: bool,
    pub table_count: u16,
    pub num_glyphs: u16,
    pub units_per_em: u16,
    /// Original ASCII/UTF-16 family name extracted from the `name` table (for diagnostics only).
    pub original_family: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct TableRecord {
    tag: [u8; 4],
    checksum: u32,
    offset: usize,
    length: usize,
}

#[derive(Clone, Copy, Debug)]
struct NameRecord {
    platform_id: u16,
    encoding_id: u16,
    language_id: u16,
    name_id: u16,
    length: usize,
    offset: usize,
}

fn read_u16_be(bytes: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_be_bytes(slice))
}

fn read_u32_be(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

fn sfnt_search_params(num_tables: u16) -> (u16, u16, u16) {
    let max_pow2 = 1u16 << (15 - num_tables.leading_zeros());
    let search_range = max_pow2.saturating_mul(16);
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = num_tables.saturating_mul(16).saturating_sub(search_range);
    (search_range, entry_selector, range_shift)
}

/// Computes the OpenType SFNT table checksum (big-endian u32 word sum, zero-padded to 4 bytes).
/// For the `head` table (`is_head == true`), bytes `8..12` (`checkSumAdjustment`) are treated as 0.
pub fn sfnt_table_checksum(data: &[u8], is_head: bool) -> u32 {
    let mut sum = 0u32;
    let mut offset = 0usize;
    while offset < data.len() {
        let mut word = [0u8; 4];
        for (i, slot) in word.iter_mut().enumerate() {
            let idx = offset + i;
            if idx < data.len() && !(is_head && (8..12).contains(&idx)) {
                *slot = data[idx];
            }
        }
        sum = sum.wrapping_add(u32::from_be_bytes(word));
        offset += 4;
    }
    sum
}

fn parse_and_validate_tables(
    bytes: &[u8],
) -> Result<(bool, Vec<TableRecord>, ValidatedFontInfo), &'static str> {
    if bytes.len() < MIN_SFNT_BYTES {
        return Err("font file is truncated (smaller than SFNT header)");
    }
    if bytes.len() > MAX_FONT_BYTES {
        return Err("font file exceeds 4 MiB limit");
    }

    let magic = &bytes[0..4];
    let is_cff = match magic {
        b"\x00\x01\x00\x00" => false,
        b"OTTO" => true,
        b"ttcf" => return Err("font collections (TTC) are not supported"),
        b"wOFF" | b"wOF2" => return Err("WOFF/WOFF2 containers are not supported; bundle TTF/OTF"),
        _ => return Err("invalid SFNT font magic"),
    };

    let num_tables = read_u16_be(bytes, 4).ok_or("truncated SFNT header")?;
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return Err("SFNT table count out of bounds");
    }
    let search_range = read_u16_be(bytes, 6).ok_or("truncated SFNT header")?;
    let entry_selector = read_u16_be(bytes, 8).ok_or("truncated SFNT header")?;
    let range_shift = read_u16_be(bytes, 10).ok_or("truncated SFNT header")?;
    let (exp_sr, exp_es, exp_rs) = sfnt_search_params(num_tables);
    if search_range != exp_sr || entry_selector != exp_es || range_shift != exp_rs {
        return Err("invalid SFNT header search parameters");
    }

    let dir_end = MIN_SFNT_BYTES
        .checked_add(usize::from(num_tables).checked_mul(16).ok_or("overflow")?)
        .ok_or("overflow")?;
    if dir_end > bytes.len() {
        return Err("SFNT table directory truncated");
    }

    let mut records = Vec::with_capacity(usize::from(num_tables));
    let mut by_tag: BTreeMap<[u8; 4], TableRecord> = BTreeMap::new();

    for i in 0..usize::from(num_tables) {
        let base = MIN_SFNT_BYTES + i * 16;
        let tag: [u8; 4] = bytes[base..base + 4]
            .try_into()
            .map_err(|_| "truncated table record")?;
        if !tag.iter().all(|b| (0x20..=0x7E).contains(b)) {
            return Err("invalid non-ASCII SFNT table tag");
        }
        if &tag == b"SVG " {
            return Err("embedded SVG font tables are forbidden");
        }
        let checksum = read_u32_be(bytes, base + 4).ok_or("truncated table record")?;
        let offset_u32 = read_u32_be(bytes, base + 8).ok_or("truncated table record")?;
        let length_u32 = read_u32_be(bytes, base + 12).ok_or("truncated table record")?;
        let offset = usize::try_from(offset_u32).map_err(|_| "table offset overflow")?;
        let length = usize::try_from(length_u32).map_err(|_| "table length overflow")?;
        if length == 0 || offset < dir_end {
            return Err("invalid SFNT table offset or zero length");
        }
        let end = offset
            .checked_add(length)
            .ok_or("SFNT table offset+length overflow")?;
        if end > bytes.len() {
            return Err("SFNT table extends past end of file");
        }
        let rec = TableRecord {
            tag,
            checksum,
            offset,
            length,
        };
        if by_tag.insert(tag, rec).is_some() {
            return Err("duplicate SFNT table tag");
        }
        records.push(rec);
    }

    // Reject overlapping table payloads (aliased tables can disguise forged name/head data).
    let mut spans: Vec<(usize, usize)> = records
        .iter()
        .map(|r| (r.offset, r.offset + r.length))
        .collect();
    spans.sort_unstable();
    for pair in spans.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err("overlapping SFNT table ranges");
        }
    }

    // Verify per-table SFNT checksums.
    for rec in &records {
        let slice = &bytes[rec.offset..rec.offset + rec.length];
        let computed = sfnt_table_checksum(slice, &rec.tag == b"head");
        if computed != rec.checksum {
            return Err("SFNT table checksum mismatch");
        }
    }

    // Required core tables.
    let head = by_tag.get(b"head").ok_or("missing required `head` table")?;
    if head.length < 54 {
        return Err("truncated `head` table");
    }
    let head_bytes = &bytes[head.offset..head.offset + head.length];
    if read_u32_be(head_bytes, 12) != Some(HEAD_MAGIC) {
        return Err("invalid `head` magicNumber");
    }
    let units_per_em = read_u16_be(head_bytes, 18).ok_or("truncated `head` table")?;
    if !(16..=16384).contains(&units_per_em) {
        return Err("invalid `head` unitsPerEm");
    }

    let hhea = by_tag.get(b"hhea").ok_or("missing required `hhea` table")?;
    if hhea.length < 36 {
        return Err("truncated `hhea` table");
    }

    let maxp = by_tag.get(b"maxp").ok_or("missing required `maxp` table")?;
    if maxp.length < 6 {
        return Err("truncated `maxp` table");
    }
    let num_glyphs = read_u16_be(&bytes[maxp.offset..maxp.offset + maxp.length], 4)
        .ok_or("truncated `maxp` table")?;
    if num_glyphs == 0 {
        return Err("`maxp` numGlyphs must be > 0");
    }

    let cmap = by_tag.get(b"cmap").ok_or("missing required `cmap` table")?;
    if cmap.length < 4 {
        return Err("truncated `cmap` table");
    }
    let post = by_tag.get(b"post").ok_or("missing required `post` table")?;
    if post.length < 32 {
        return Err("truncated `post` table");
    }

    if is_cff {
        if !by_tag.contains_key(b"CFF ") && !by_tag.contains_key(b"CFF2") {
            return Err("OpenType CFF font missing `CFF `/`CFF2` table");
        }
    } else if !by_tag.contains_key(b"glyf") || !by_tag.contains_key(b"loca") {
        return Err("TrueType font missing `glyf`/`loca` tables");
    }

    let name = by_tag.get(b"name").ok_or("missing required `name` table")?;
    let name_bytes = &bytes[name.offset..name.offset + name.length];
    let parsed_name = parse_name_table(name_bytes)?;
    let original_family = extract_name_string(&parsed_name, name_bytes, 16)
        .or_else(|| extract_name_string(&parsed_name, name_bytes, 1));

    Ok((
        is_cff,
        records,
        ValidatedFontInfo {
            is_cff,
            table_count: num_tables,
            num_glyphs,
            units_per_em,
            original_family,
        },
    ))
}

struct ParsedNameTable {
    string_offset: usize,
    records: Vec<NameRecord>,
}

fn parse_name_table(name_bytes: &[u8]) -> Result<ParsedNameTable, &'static str> {
    if name_bytes.len() < 6 {
        return Err("truncated `name` table");
    }
    let format = read_u16_be(name_bytes, 0).ok_or("truncated `name` table")?;
    if format > 1 {
        return Err("unsupported `name` table format");
    }
    let count = read_u16_be(name_bytes, 2).ok_or("truncated `name` table")?;
    if count > MAX_NAME_RECORDS {
        return Err("`name` table record count exceeds limit");
    }
    let string_offset = usize::from(read_u16_be(name_bytes, 4).ok_or("truncated `name` table")?);
    let records_end = 6usize
        .checked_add(usize::from(count).checked_mul(12).ok_or("overflow")?)
        .ok_or("overflow")?;
    if string_offset < records_end || string_offset > name_bytes.len() {
        return Err("`name` table stringOffset out of bounds");
    }

    let mut records = Vec::with_capacity(usize::from(count));
    for i in 0..usize::from(count) {
        let base = 6 + i * 12;
        let platform_id = read_u16_be(name_bytes, base).ok_or("truncated name record")?;
        let encoding_id = read_u16_be(name_bytes, base + 2).ok_or("truncated name record")?;
        let language_id = read_u16_be(name_bytes, base + 4).ok_or("truncated name record")?;
        let name_id = read_u16_be(name_bytes, base + 6).ok_or("truncated name record")?;
        let length = usize::from(read_u16_be(name_bytes, base + 8).ok_or("truncated name record")?);
        let offset =
            usize::from(read_u16_be(name_bytes, base + 10).ok_or("truncated name record")?);
        let start = string_offset
            .checked_add(offset)
            .ok_or("name string offset overflow")?;
        let end = start
            .checked_add(length)
            .ok_or("name string length overflow")?;
        if end > name_bytes.len() {
            return Err("`name` table record string out of bounds");
        }
        records.push(NameRecord {
            platform_id,
            encoding_id,
            language_id,
            name_id,
            length,
            offset,
        });
    }

    if format == 1 {
        let lang_count = read_u16_be(name_bytes, records_end).ok_or("truncated format-1 `name`")?;
        if lang_count > MAX_LANG_TAG_RECORDS {
            return Err("`name` table langTagCount exceeds limit");
        }
        let lang_end = records_end
            .checked_add(2)
            .and_then(|v| v.checked_add(usize::from(lang_count) * 4))
            .ok_or("overflow")?;
        if lang_end > string_offset {
            return Err("`name` table langTagRecords overlap string storage");
        }
        for i in 0..usize::from(lang_count) {
            let base = records_end + 2 + i * 4;
            let len = usize::from(read_u16_be(name_bytes, base).ok_or("truncated langTag")?);
            let off = usize::from(read_u16_be(name_bytes, base + 2).ok_or("truncated langTag")?);
            let end = string_offset
                .checked_add(off)
                .and_then(|s| s.checked_add(len))
                .ok_or("langTag overflow")?;
            if end > name_bytes.len() {
                return Err("`name` table langTag string out of bounds");
            }
        }
    }

    Ok(ParsedNameTable {
        string_offset,
        records,
    })
}

fn decode_name_slice(platform_id: u16, slice: &[u8]) -> Option<String> {
    match platform_id {
        0 | 3 => {
            if !slice.len().is_multiple_of(2) {
                return None;
            }
            let units: Vec<u16> = slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16(&units).ok()
        }
        1 => slice
            .iter()
            .all(|&b| b.is_ascii())
            .then(|| String::from_utf8_lossy(slice).into_owned()),
        _ => None,
    }
}

fn extract_name_string(
    parsed: &ParsedNameTable,
    name_bytes: &[u8],
    target_name_id: u16,
) -> Option<String> {
    // Prefer Windows en-US (3, 1, 0x0409), then any Windows/Unicode, then Mac Roman.
    let priority = |r: &NameRecord| -> u8 {
        match (r.platform_id, r.encoding_id, r.language_id) {
            (3, 1, 0x0409) => 0,
            (3, _, _) => 1,
            (0, _, _) => 2,
            (1, 0, 0) => 3,
            (1, _, _) => 4,
            _ => 5,
        }
    };
    parsed
        .records
        .iter()
        .filter(|r| r.name_id == target_name_id)
        .min_by_key(|r| priority(r))
        .and_then(|r| {
            let start = parsed.string_offset + r.offset;
            decode_name_slice(r.platform_id, &name_bytes[start..start + r.length])
        })
}

fn sanitize_subfamily(raw: Option<String>) -> String {
    let cleaned: String = raw
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .take(31)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Regular".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn encode_utf16_be(ascii: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(ascii.len() * 2);
    for unit in ascii.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

/// Validates a raw `.ttf` / `.otf` SFNT font binary under strict size, structure,
/// table-bounds, table-checksum, and `name`-table invariants.
pub fn validate_sfnt_font(bytes: &[u8]) -> Result<ValidatedFontInfo, &'static str> {
    let (_, _, info) = parse_and_validate_tables(bytes)?;
    Ok(info)
}

/// Validates `bytes` and deterministically rewrites its SFNT `name` table so every
/// platform family/full/PostScript/unique identity record resolves strictly to
/// `scoped_family` (preserving variation axis/instance `nameID >= 256` and subfamily
/// records), then recomputes all table checksums and `head.checkSumAdjustment`.
pub fn rewrite_sfnt_family_name(
    bytes: &[u8],
    scoped_family: &str,
) -> Result<Vec<u8>, &'static str> {
    if scoped_family.is_empty()
        || scoped_family.len() > 31
        || !scoped_family
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("invalid scoped font family name");
    }

    let (is_cff, records, _) = parse_and_validate_tables(bytes)?;

    // Build replacement `name` table (Format 0, sorted records).
    let old_name_rec = records
        .iter()
        .find(|r| &r.tag == b"name")
        .ok_or("missing `name` table")?;
    let old_name_bytes = &bytes[old_name_rec.offset..old_name_rec.offset + old_name_rec.length];
    let parsed_name = parse_name_table(old_name_bytes)?;
    let subfamily = sanitize_subfamily(extract_name_string(&parsed_name, old_name_bytes, 2));

    // Preserve non-identity records (`nameID >= 256` for fvar/STAT axis & instance names,
    // and copyright/version/license metadata that does not advertise the font family).
    // Drop EVERY identity record (`nameID` 1, 2, 3, 4, 6, 16, 17, 18, 21, 22) and replace
    // with canonical scoped records across Platform 0 (Unicode), 1 (Mac), and 3 (Windows).
    let mut new_entries: BTreeMap<(u16, u16, u16, u16), Vec<u8>> = BTreeMap::new();
    for rec in &parsed_name.records {
        let is_identity_or_family =
            matches!(rec.name_id, 1 | 2 | 3 | 4 | 6 | 16 | 17 | 18 | 21 | 22 | 25);
        // Drop format-1 custom language IDs (>= 0x8000) when emitting clean format-0 `name`.
        if is_identity_or_family || rec.language_id >= 0x8000 {
            continue;
        }
        let start = parsed_name.string_offset + rec.offset;
        let payload = old_name_bytes[start..start + rec.length].to_vec();
        new_entries.insert(
            (
                rec.platform_id,
                rec.encoding_id,
                rec.language_id,
                rec.name_id,
            ),
            payload,
        );
    }

    let fam_utf16 = encode_utf16_be(scoped_family);
    let sub_utf16 = encode_utf16_be(&subfamily);
    let fam_ascii = scoped_family.as_bytes().to_vec();
    let sub_ascii = subfamily.as_bytes().to_vec();

    for (platform_id, encoding_id, language_id, fam_bytes, sub_bytes) in [
        (0u16, 3u16, 0u16, &fam_utf16, &sub_utf16),
        (1u16, 0u16, 0u16, &fam_ascii, &sub_ascii),
        (3u16, 1u16, 0x0409u16, &fam_utf16, &sub_utf16),
    ] {
        new_entries.insert(
            (platform_id, encoding_id, language_id, 1),
            fam_bytes.clone(),
        );
        new_entries.insert(
            (platform_id, encoding_id, language_id, 2),
            sub_bytes.clone(),
        );
        new_entries.insert(
            (platform_id, encoding_id, language_id, 3),
            fam_bytes.clone(),
        );
        new_entries.insert(
            (platform_id, encoding_id, language_id, 4),
            fam_bytes.clone(),
        );
        new_entries.insert(
            (platform_id, encoding_id, language_id, 6),
            fam_bytes.clone(),
        );
    }

    if new_entries.len() > usize::from(MAX_NAME_RECORDS) {
        return Err("rewritten `name` table exceeds record limit");
    }

    let record_count =
        u16::try_from(new_entries.len()).map_err(|_| "name record count overflow")?;
    let string_offset_usize = 6 + usize::from(record_count) * 12;
    let string_offset =
        u16::try_from(string_offset_usize).map_err(|_| "name stringOffset overflow")?;

    let mut string_storage = Vec::new();
    let mut name_table = Vec::with_capacity(string_offset_usize + 256);
    name_table.extend_from_slice(&0u16.to_be_bytes()); // format = 0
    name_table.extend_from_slice(&record_count.to_be_bytes());
    name_table.extend_from_slice(&string_offset.to_be_bytes());

    for ((platform_id, encoding_id, language_id, name_id), data) in &new_entries {
        let off =
            u16::try_from(string_storage.len()).map_err(|_| "name string storage overflow")?;
        let len = u16::try_from(data.len()).map_err(|_| "name string too long")?;
        name_table.extend_from_slice(&platform_id.to_be_bytes());
        name_table.extend_from_slice(&encoding_id.to_be_bytes());
        name_table.extend_from_slice(&language_id.to_be_bytes());
        name_table.extend_from_slice(&name_id.to_be_bytes());
        name_table.extend_from_slice(&len.to_be_bytes());
        name_table.extend_from_slice(&off.to_be_bytes());
        string_storage.extend_from_slice(data);
    }
    name_table.extend_from_slice(&string_storage);

    // Collect tables sorted strictly by ascending tag (OpenType specification).
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(records.len());
    for rec in &records {
        let data = if &rec.tag == b"name" {
            name_table.clone()
        } else if &rec.tag == b"head" {
            let mut head = bytes[rec.offset..rec.offset + rec.length].to_vec();
            head[8..12].copy_from_slice(&0u32.to_be_bytes());
            head
        } else {
            bytes[rec.offset..rec.offset + rec.length].to_vec()
        };
        tables.push((rec.tag, data));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = u16::try_from(tables.len()).map_err(|_| "table count overflow")?;
    let (search_range, entry_selector, range_shift) = sfnt_search_params(num_tables);
    let header_and_dir = MIN_SFNT_BYTES + usize::from(num_tables) * 16;

    let mut total_size = header_and_dir;
    for (_, data) in &tables {
        let padded = (data.len() + 3) & !3;
        total_size = total_size
            .checked_add(padded)
            .ok_or("rewritten font size overflow")?;
    }
    if total_size > MAX_FONT_BYTES {
        return Err("rewritten font exceeds 4 MiB limit");
    }

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(if is_cff { b"OTTO" } else { b"\x00\x01\x00\x00" });
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut next_offset = header_and_dir;
    let mut head_file_offset = None;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_file_offset = Some(next_offset);
        }
        let checksum = sfnt_table_checksum(data, tag == b"head");
        let off_u32 = u32::try_from(next_offset).map_err(|_| "table offset overflow")?;
        let len_u32 = u32::try_from(data.len()).map_err(|_| "table length overflow")?;
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&off_u32.to_be_bytes());
        out.extend_from_slice(&len_u32.to_be_bytes());
        next_offset += (data.len() + 3) & !3;
    }

    for (_, data) in &tables {
        out.extend_from_slice(data);
        let pad = (4 - (data.len() % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }

    let head_off = head_file_offset.ok_or("missing `head` table")?;
    let file_checksum = sfnt_table_checksum(&out, false);
    let adjustment = SFNT_CHECKSUM_MAGIC.wrapping_sub(file_checksum);
    out[head_off + 8..head_off + 12].copy_from_slice(&adjustment.to_be_bytes());

    Ok(out)
}

/// Minimal FIPS 180-4 SHA-256 (zero external crate dependencies for `iris-api`).
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn build_minimal_sfnt(
        is_cff: bool,
        family_name: &str,
        extra_tables: &[([u8; 4], Vec<u8>)],
    ) -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[12..16].copy_from_slice(&HEAD_MAGIC.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());

        let hhea = vec![0u8; 36];
        let mut maxp = vec![0u8; 6];
        maxp[4..6].copy_from_slice(&4u16.to_be_bytes());
        let cmap = vec![0u8; 12];
        let post = vec![0u8; 32];

        // Minimal format-0 `name` table with Windows family nameID=1 & preferred nameID=16.
        let fam_utf16 = encode_utf16_be(family_name);
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&2u16.to_be_bytes());
        name.extend_from_slice(&(6u16 + 24u16).to_be_bytes());
        for (idx, nid) in [1u16, 16u16].into_iter().enumerate() {
            name.extend_from_slice(&3u16.to_be_bytes());
            name.extend_from_slice(&1u16.to_be_bytes());
            name.extend_from_slice(&0x0409u16.to_be_bytes());
            name.extend_from_slice(&nid.to_be_bytes());
            name.extend_from_slice(&(fam_utf16.len() as u16).to_be_bytes());
            name.extend_from_slice(&((idx * fam_utf16.len()) as u16).to_be_bytes());
        }
        name.extend_from_slice(&fam_utf16);
        name.extend_from_slice(&fam_utf16);

        let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"cmap", cmap),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"maxp", maxp),
            (*b"name", name),
            (*b"post", post),
        ];
        if is_cff {
            tables.push((*b"CFF ", vec![1, 0, 4, 1]));
        } else {
            tables.push((*b"glyf", vec![0; 16]));
            tables.push((*b"loca", vec![0; 10]));
        }
        tables.extend_from_slice(extra_tables);
        tables.sort_by_key(|(tag, _)| *tag);

        let num_tables = tables.len() as u16;
        let (sr, es, rs) = sfnt_search_params(num_tables);
        let mut out = Vec::new();
        out.extend_from_slice(if is_cff { b"OTTO" } else { b"\x00\x01\x00\x00" });
        out.extend_from_slice(&num_tables.to_be_bytes());
        out.extend_from_slice(&sr.to_be_bytes());
        out.extend_from_slice(&es.to_be_bytes());
        out.extend_from_slice(&rs.to_be_bytes());

        let mut offset = 12 + tables.len() * 16;
        let mut head_offset = 0;
        for (tag, data) in &tables {
            if tag == b"head" {
                head_offset = offset;
            }
            let csum = sfnt_table_checksum(data, tag == b"head");
            out.extend_from_slice(tag);
            out.extend_from_slice(&csum.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            let pad = (4 - (data.len() % 4)) % 4;
            out.extend(std::iter::repeat_n(0u8, pad));
        }
        let file_sum = sfnt_table_checksum(&out, false);
        let adj = SFNT_CHECKSUM_MAGIC.wrapping_sub(file_sum);
        out[head_offset + 8..head_offset + 12].copy_from_slice(&adj.to_be_bytes());
        out
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn validates_and_rewrites_real_bundled_fonts_with_exact_checksums() {
        let fonts_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repo root")
            .join("Resources/Fonts");
        for file in [
            "SpaceGrotesk-VariableFont_wght.ttf",
            "IBMPlexMono-Regular.ttf",
            "IBMPlexMono-Medium.ttf",
        ] {
            let raw = std::fs::read(fonts_dir.join(file)).expect("read bundled font");
            let info = validate_sfnt_font(&raw).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert!(!info.is_cff);
            assert!(info.num_glyphs > 100);
            assert!(info.original_family.is_some());

            let scoped = scoped_font_family_name("vendor.demo", &[7u8; 32], 1, "ui");
            assert!(scoped.len() <= 31);
            assert!(is_reserved_scoped_font_family(&scoped));
            let rewritten = rewrite_sfnt_family_name(&raw, &scoped).expect("rewrite font");
            let rewritten_info = validate_sfnt_font(&rewritten).expect("validate rewritten font");
            assert_eq!(
                rewritten_info.original_family.as_deref(),
                Some(scoped.as_str())
            );
            assert_eq!(rewritten_info.num_glyphs, info.num_glyphs);
            assert_eq!(rewritten_info.units_per_em, info.units_per_em);
            // Whole-file SFNT checksum including head.checkSumAdjustment MUST equal 0xB1B0AFBA.
            assert_eq!(sfnt_table_checksum(&rewritten, false), SFNT_CHECKSUM_MAGIC);
            // Original font family name must NOT appear in the rewritten `name` table.
            let old_name = info.original_family.unwrap();
            assert!(
                !rewritten_info
                    .original_family
                    .as_deref()
                    .unwrap()
                    .contains(&old_name)
            );
        }
    }

    #[test]
    fn rewrites_both_truetype_and_opentype_cff_and_scopes_uniquely() {
        for is_cff in [false, true] {
            let raw = build_minimal_sfnt(is_cff, "Space Grotesk", &[]);
            let info = validate_sfnt_font(&raw).expect("valid minimal sfnt");
            assert_eq!(info.is_cff, is_cff);
            assert_eq!(info.original_family.as_deref(), Some("Space Grotesk"));

            let scoped_a = scoped_font_family_name("vendor.a", &[1u8; 32], 1, "ui");
            let scoped_b = scoped_font_family_name("vendor.b", &[1u8; 32], 1, "ui");
            let scoped_a_gen2 = scoped_font_family_name("vendor.a", &[1u8; 32], 2, "ui");
            let scoped_a_dig2 = scoped_font_family_name("vendor.a", &[2u8; 32], 1, "ui");
            let scoped_a_mono = scoped_font_family_name("vendor.a", &[1u8; 32], 1, "mono");

            assert_ne!(scoped_a, scoped_b);
            assert_ne!(scoped_a, scoped_a_gen2);
            assert_ne!(scoped_a, scoped_a_dig2);
            assert_ne!(scoped_a, scoped_a_mono);

            let rewritten = rewrite_sfnt_family_name(&raw, &scoped_a).expect("rewrite");
            let after = validate_sfnt_font(&rewritten).expect("re-validate");
            assert_eq!(after.is_cff, is_cff);
            assert_eq!(after.original_family.as_deref(), Some(scoped_a.as_str()));
            assert_eq!(sfnt_table_checksum(&rewritten, false), SFNT_CHECKSUM_MAGIC);
        }
    }

    #[test]
    fn rejects_malformed_truncated_oversized_ttc_svg_and_corrupted_fonts() {
        assert!(validate_sfnt_font(&[]).is_err());
        assert!(validate_sfnt_font(b"short").is_err());
        assert!(validate_sfnt_font(&[0u8; 12]).is_err());
        assert!(validate_sfnt_font(b"ttcf\x00\x01\x00\x00\x00\x00\x00\x01").is_err());
        assert!(validate_sfnt_font(b"wOFF\x00\x01\x00\x00\x00\x00\x00\x01").is_err());
        assert!(validate_sfnt_font(b"wOF2\x00\x01\x00\x00\x00\x00\x00\x01").is_err());
        assert!(validate_sfnt_font(&vec![0u8; MAX_FONT_BYTES + 1]).is_err());

        // Embedded SVG table is strictly rejected.
        let with_svg = build_minimal_sfnt(false, "Evil", &[(*b"SVG ", b"<svg/>".to_vec())]);
        assert_eq!(
            validate_sfnt_font(&with_svg),
            Err("embedded SVG font tables are forbidden")
        );

        let good = build_minimal_sfnt(false, "Clean", &[]);
        assert!(validate_sfnt_font(&good).is_ok());

        // Truncated at every prefix is rejected.
        for cut in [0, 4, 11, 12, 20, good.len() - 1] {
            assert!(validate_sfnt_font(&good[..cut]).is_err(), "cut={cut}");
        }

        // Single-bit corruption in table payload fails checksum check.
        let mut bad_csum = good.clone();
        let last = bad_csum.len() - 5;
        bad_csum[last] ^= 0x01;
        assert!(validate_sfnt_font(&bad_csum).is_err());

        // Bad table count (> 64) or bad searchRange rejected.
        let mut bad_sr = good.clone();
        bad_sr[6] ^= 0xFF;
        assert!(validate_sfnt_font(&bad_sr).is_err());

        // Overlapping table ranges rejected.
        let mut overlap = good.clone();
        // Copy table 0's offset into table 1's offset.
        let off0 = [overlap[20], overlap[21], overlap[22], overlap[23]];
        overlap[36..40].copy_from_slice(&off0);
        assert!(validate_sfnt_font(&overlap).is_err());

        // Out-of-bounds offset + u32 overflow rejected.
        let mut overflow = good.clone();
        overflow[20..24].copy_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
        assert!(validate_sfnt_font(&overflow).is_err());

        // Invalid scoped family names rejected by rewriter.
        for bad_name in [
            "",
            "has space",
            "too-long-family-name-exceeds-31-chars",
            "bad/name",
        ] {
            assert!(
                rewrite_sfnt_family_name(&good, bad_name).is_err(),
                "{bad_name}"
            );
        }
    }

    #[test]
    fn reserved_prefix_and_asset_path_guards_work() {
        assert!(is_reserved_scoped_font_family(
            "irf-u-0123456789abcdef012345"
        ));
        assert!(is_reserved_scoped_font_family("  IRF-M-deadbeef "));
        assert!(!is_reserved_scoped_font_family("Space Grotesk"));
        assert!(!is_reserved_scoped_font_family("IBM Plex Mono"));

        assert!(is_valid_font_slot("ui"));
        assert!(is_valid_font_slot("mono"));
        assert!(!is_valid_font_slot("serif"));
        assert!(!is_valid_font_slot(""));

        assert!(is_safe_font_asset_path("assets/brand.ttf"));
        assert!(is_safe_font_asset_path("assets/fonts/mono.otf"));
        assert!(!is_safe_font_asset_path("assets/brand.woff2"));
        assert!(!is_safe_font_asset_path("assets/brand.ttc"));
        assert!(!is_safe_font_asset_path("assets/../escape.ttf"));
        assert!(!is_safe_font_asset_path("brand.ttf"));
    }
}
