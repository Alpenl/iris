//! Generated test data only. No document or font is read from disk.
use std::fmt::Write;

fn stream(data: &str) -> String {
    format!("<< /Length {} >>\nstream\n{data}endstream", data.len())
}

// An original embedded bitmap alphabet for the test phrases. Neither the
// renderer nor the probe needs permission to inspect the user's installed fonts.
fn font(start: u32) -> (String, Vec<String>) {
    let glyphs = [
        (b' ', "space", [0; 7]),
        (b'0', "zero", [14, 17, 19, 21, 25, 17, 14]),
        (b'1', "one", [4, 12, 4, 4, 4, 4, 14]),
        (b'2', "two", [14, 17, 1, 2, 4, 8, 31]),
        (b'3', "three", [30, 1, 1, 14, 1, 1, 30]),
        (b'4', "four", [2, 6, 10, 18, 31, 2, 2]),
        (b'5', "five", [31, 16, 16, 30, 1, 1, 30]),
        (b'6', "six", [14, 16, 16, 30, 17, 17, 14]),
        (b'7', "seven", [31, 1, 2, 4, 8, 8, 8]),
        (b'8', "eight", [14, 17, 17, 14, 17, 17, 14]),
        (b'9', "nine", [14, 17, 17, 15, 1, 1, 14]),
        (b'P', "P", [30, 17, 17, 30, 16, 16, 16]),
        (b'a', "a", [0, 0, 14, 1, 15, 17, 15]),
        (b'e', "e", [0, 0, 14, 17, 31, 16, 14]),
        (b'g', "g", [0, 14, 17, 17, 15, 1, 14]),
    ];
    let mut procedures = String::new();
    let mut encoding = String::new();
    let mut unicode = format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Test def\n/CMapType 2 def\n1 begincodespacerange\n<00> <ff>\nendcodespacerange\n{} beginbfchar\n",
        glyphs.len()
    );
    let mut objects = Vec::new();
    for (i, (code, name, rows)) in glyphs.into_iter().enumerate() {
        write!(procedures, " /{name} {} 0 R", start + i as u32).unwrap();
        write!(encoding, " {code} /{name}").unwrap();
        writeln!(unicode, "<{code:02X}> <00{code:02X}>").unwrap();
        let mut drawing = String::from("6 0 0 0 5 7 d1\n");
        for (row, bits) in rows.into_iter().enumerate() {
            for x in 0..5 {
                if bits & (16 >> x) != 0 {
                    writeln!(drawing, "{x} {} 1 1 re f", 6 - row).unwrap();
                }
            }
        }
        objects.push(stream(&drawing));
    }
    unicode
        .push_str("endbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    let map = start + objects.len() as u32;
    objects.push(stream(&unicode));
    let widths = "6 ".repeat(72);
    let descriptor = "<< /Type /FontDescriptor /FontName /IrisProbe /FontBBox [0 0 625 875] /Flags 32 /Ascent 875 /Descent -125 /CapHeight 875 /ItalicAngle 0 /StemV 125 >>";
    let dictionary = format!(
        "<< /Type /Font /Subtype /Type3 /Name /IrisProbe /BaseFont /IrisProbe /FontDescriptor {descriptor} /FontBBox [0 0 5 7] /FontMatrix [0.125 0 0 0.125 0 0] /FirstChar 32 /LastChar 103 /Widths [{widths}] /Resources << >> /CharProcs <<{procedures} >> /Encoding << /Type /Encoding /Differences [{encoding}] >> /ToUnicode {map} 0 R >>"
    );
    (dictionary, objects)
}

pub fn sample(count: u32) -> Vec<u8> {
    let mut drawings = Vec::new();
    for i in 0..count {
        let angle = if i == 1 { 90 } else { 0 };
        let mut drawing = "1 0 0 rg 0 50 100 50 re f\n0 0 1 rg 100 0 100 50 re f\n".to_string();
        if i != 0 {
            writeln!(
                &mut drawing,
                "0 0 0 rg BT /F1 12 Tf 106 72 Td (Page {}) Tj ET",
                i + 1
            )
            .unwrap();
        }
        drawings.push((angle, drawing));
    }
    let mut comments = String::new();
    if count == 80 {
        // Force multiple signed-off input reads without materializing a large
        // file in the repository. The xref below includes these PDF comments.
        let line = format!("%{}\n", "x".repeat(126));
        for _ in 0..8192 {
            comments.push_str(&line);
        }
    }
    document(200, 100, drawings, &comments)
}

/// Share the embedded alphabet and PDF writer with the isolated slide probe.
/// Drawing operators come only from these two synthetic data generators.
pub fn document(width: u32, height: u32, drawings: Vec<(u32, String)>, comments: &str) -> Vec<u8> {
    let count = drawings.len() as u32;
    let (font, extra) = font(4 + count * 2);
    let pages = (0..count)
        .map(|i| format!("{} 0 R ", 4 + i * 2))
        .collect::<String>();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Count {count} /Kids [{pages}] >>"),
        font,
    ];
    for (index, (angle, drawing)) in drawings.into_iter().enumerate() {
        let content = 5 + index * 2;
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Rotate {angle} /Contents {content} 0 R /Resources << /Font << /F1 3 0 R >> >> >>"));
        objects.push(stream(&drawing));
    }
    objects.extend(extra);
    let mut pdf = "%PDF-1.7\n".to_owned();
    pdf.push_str(comments);
    let mut xref = "0000000000 65535 f \n".to_owned();
    let size = objects.len() + 1;
    for (index, object) in objects.into_iter().enumerate() {
        writeln!(&mut xref, "{:010} 00000 n ", pdf.len()).unwrap();
        writeln!(&mut pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
    }
    let start = pdf.len();
    writeln!(
        &mut pdf,
        "xref\n0 {size}\n{xref}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF"
    )
    .unwrap();
    pdf.into_bytes()
}
