//! Parse the relationships and slide order, not file order or filenames
//! inferred from the number of pages. Unknown parts are a hard stop.
use roxmltree::{Document, Node, ParsingOptions};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const MIME: &str = "application/vnd.openxmlformats-officedocument.";
const MASTER: &str = "ppt/slideMasters/slideMaster1.xml";
const LAYOUT: &str = "ppt/slideLayouts/slideLayout1.xml";
const THEME: &str = "ppt/theme/theme1.xml";
const DECK: &str = "ppt/presentation.xml";

type Parts<'a> = BTreeMap<&'a str, Document<'a>>;

fn parse(data: &str) -> Option<Document<'_>> {
    let doc = Document::parse_with_options(
        data,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 2048,
        },
    )
    .ok()?;
    for node in doc.descendants() {
        if node.is_pi() || node.ancestors().take(32).count() == 32 {
            return None;
        }
        if !node.is_element() {
            continue;
        }
        if !matches!(node.tag_name().namespace(), Some(P | A | RELS | TYPES))
            || matches!(
                node.tag_name().name(),
                "oleObj"
                    | "extLst"
                    | "hlinkClick"
                    | "hlinkHover"
                    | "timing"
                    | "transition"
                    | "control"
                    | "graphicFrame"
                    | "pic"
                    | "audioFile"
                    | "videoFile"
                    | "blip"
                    | "grpSp"
            )
            || node
                .attributes()
                .any(|a| a.name() == "TargetMode" || a.namespace() == Some(R) && a.name() != "id")
        {
            return None;
        }
    }
    Some(doc)
}

fn one<'a, 'd>(parent: Node<'a, 'd>, ns: &str, name: &str) -> Option<Node<'a, 'd>> {
    let mut nodes = parent.children().filter(|n| n.has_tag_name((ns, name)));
    let child = nodes.next()?;
    nodes.next().is_none().then_some(child)
}

fn only(parent: Node<'_, '_>, ns: &str, names: &[&str]) -> bool {
    parent
        .children()
        .filter(Node::is_element)
        .all(|n| n.tag_name().namespace() == Some(ns) && names.contains(&n.tag_name().name()))
}

fn relationships(doc: &Document<'_>) -> Option<BTreeMap<String, (String, String)>> {
    let root = doc.root_element();
    if !root.has_tag_name((RELS, "Relationships")) || !only(root, RELS, &["Relationship"]) {
        return None;
    }
    let mut links = BTreeMap::new();
    for n in root.children().filter(Node::is_element) {
        let id = n.attribute("Id")?;
        let kind = n.attribute("Type")?.strip_prefix(R)?.strip_prefix('/')?;
        let path = n.attribute("Target")?;
        if id.is_empty()
            || id.len() > 48
            || n.attributes().len() != 3
            || n.children().any(|n| n.is_element())
            || links
                .insert(id.to_owned(), (kind.to_owned(), path.to_owned()))
                .is_some()
        {
            return None;
        }
    }
    Some(links)
}

fn fixed_links(parts: &mut Parts<'_>, path: &str, expected: &[(&str, &str)]) -> Option<()> {
    let actual = relationships(&parts.remove(path)?)?;
    (actual.len() == expected.len()
        && expected
            .iter()
            .all(|&(kind, path)| actual.values().any(|(k, p)| k == kind && p == path)))
    .then_some(())
}

fn check_types(types: Document<'_>, slides: &BTreeSet<String>) -> Option<()> {
    let mut expected = BTreeMap::from([
        ("xml".to_owned(), "application/xml".to_owned()),
        (
            "rels".to_owned(),
            "application/vnd.openxmlformats-package.relationships+xml".to_owned(),
        ),
    ]);
    for (name, part) in [
        (DECK, "presentationml.presentation.main"),
        (MASTER, "presentationml.slideMaster"),
        (LAYOUT, "presentationml.slideLayout"),
        (THEME, "theme"),
    ] {
        expected.insert(format!("/{name}"), format!("{MIME}{part}+xml"));
    }
    for name in slides {
        expected.insert(
            format!("/{name}"),
            format!("{MIME}presentationml.slide+xml"),
        );
    }
    let root = types.root_element();
    if !root.has_tag_name((TYPES, "Types")) || !only(root, TYPES, &["Default", "Override"]) {
        return None;
    }
    for node in root.children().filter(Node::is_element) {
        let key = if node.has_tag_name((TYPES, "Default")) {
            node.attribute("Extension")?
        } else {
            node.attribute("PartName")?
        };
        if expected.remove(key)? != node.attribute("ContentType")? {
            return None;
        }
    }
    expected.is_empty().then_some(())
}

fn points(node: Node<'_, '_>, name: &str) -> Option<u32> {
    let n: u32 = node.attribute(name)?.parse().ok()?;
    (n.is_multiple_of(12700) && n <= 1024 * 12700).then_some(n / 12700)
}

fn page(doc: Document<'_>, width: u32, height: u32) -> Option<String> {
    let slide = doc.root_element();
    let body = one(slide, P, "cSld")?;
    let tree = one(body, P, "spTree")?;
    if !slide.has_tag_name((P, "sld"))
        || slide
            .attribute("show")
            .is_some_and(|v| !matches!(v, "1" | "true"))
        || !only(slide, P, &["cSld", "clrMapOvr"])
        || !only(body, P, &["spTree"])
        || !only(tree, P, &["nvGrpSpPr", "grpSpPr", "sp"])
        || one(tree, P, "grpSpPr")?.children().any(|n| n.is_element())
    {
        return None;
    }
    let mut drawing = String::new();
    let mut seen = BTreeSet::new();
    for sp in tree.children().filter(|n| n.has_tag_name((P, "sp"))) {
        let header = one(one(sp, P, "nvSpPr")?, P, "cNvPr")?;
        let props = one(sp, P, "spPr")?;
        if !only(sp, P, &["nvSpPr", "spPr", "txBody"])
            || header.attribute("hidden").is_some()
            || seen.len() >= 8
            || !seen.insert(header.attribute("id")?)
            || !only(props, A, &["xfrm", "prstGeom", "solidFill", "noFill"])
            || one(props, A, "prstGeom")?.attribute("prst")? != "rect"
        {
            return None;
        }
        let transform = one(props, A, "xfrm")?;
        let offset = one(transform, A, "off")?;
        let size = one(transform, A, "ext")?;
        let (x, y) = (points(offset, "x")?, points(offset, "y")?);
        let (w, h) = (points(size, "cx")?, points(size, "cy")?);
        if transform.attributes().len() != 0 || w == 0 || h == 0 || x + w > width || y + h > height
        {
            return None;
        }
        let bottom = height - y - h;
        if sp.children().any(|n| n.has_tag_name((P, "txBody"))) {
            one(props, A, "noFill")?;
            if props.children().any(|n| n.has_tag_name((A, "solidFill"))) {
                return None;
            }
            let text = one(sp, P, "txBody")?;
            let body = one(text, A, "bodyPr")?;
            let style = one(text, A, "lstStyle")?;
            let paragraph = one(text, A, "p")?;
            // This test renderer places one horizontal line at the shape
            // origin. Reject inset, rotation, auto-fit and inherited styles
            // instead of publishing a visually incorrect static page.
            if !only(text, A, &["bodyPr", "lstStyle", "p"])
                || body.attributes().len() != 4
                || ["lIns", "tIns", "rIns", "bIns"]
                    .iter()
                    .any(|&k| body.attribute(k) != Some("0"))
                || body.children().any(|n| n.is_element())
                || style.attributes().len() != 0
                || style.children().any(|n| n.is_element())
                || !only(paragraph, A, &["r"])
            {
                return None;
            }
            let mut label = String::new();
            for run in paragraph.children().filter(Node::is_element) {
                let style = one(run, A, "rPr")?;
                if !only(run, A, &["rPr", "t"])
                    || style.attribute("sz")? != "1600"
                    || style.attributes().len() != 1
                    || style.children().any(|n| n.is_element())
                {
                    return None;
                }
                label.push_str(one(run, A, "t")?.text()?);
            }
            // The shared embedded Type 3 test font contains only these
            // glyphs. Unsupported text must never become a blank page.
            if label.trim().is_empty()
                || label.len() > 48
                || h < 16
                || label.len() as u32 * 12 > w
                || !label.bytes().all(|b| b" Page0123456789".contains(&b))
            {
                return None;
            }
            writeln!(
                drawing,
                "0 0 0 rg BT /F1 16 Tf {x} {} Td ({label}) Tj ET",
                height - y - 14
            )
            .ok()?;
        } else {
            let fill = one(props, A, "solidFill")?;
            let color = one(fill, A, "srgbClr")?;
            if !only(fill, A, &["srgbClr"])
                || color.children().any(|n| n.is_element())
                || props.children().any(|n| n.has_tag_name((A, "noFill")))
            {
                return None;
            }
            let rgb = color.attribute("val")?;
            if rgb.len() != 6 || !rgb.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            for i in [0, 2, 4] {
                let channel = u8::from_str_radix(&rgb[i..i + 2], 16).ok()?;
                write!(drawing, "{:.6} ", f64::from(channel) / 255.).ok()?;
            }
            writeln!(drawing, "rg {x} {bottom} {w} {h} re f").ok()?;
        }
    }
    (!drawing.is_empty()).then_some(drawing)
}

pub fn convert(package: BTreeMap<String, String>) -> Option<Vec<u8>> {
    let mut parts = package
        .iter()
        .map(|(name, data)| Some((name.as_str(), parse(data)?)))
        .collect::<Option<Parts<'_>>>()?;
    fixed_links(&mut parts, "_rels/.rels", &[("officeDocument", DECK)])?;
    let presentation = parts.remove(DECK)?;
    let root = presentation.root_element();
    if !root.has_tag_name((P, "presentation"))
        || !only(root, P, &["sldMasterIdLst", "sldIdLst", "sldSz", "notesSz"])
    {
        return None;
    }
    let size = one(root, P, "sldSz")?;
    let (w, h) = (points(size, "cx")?, points(size, "cy")?);
    if w < 72 || h < 72 {
        return None;
    }
    let mut links = relationships(&parts.remove("ppt/_rels/presentation.xml.rels")?)?;
    let master = one(one(root, P, "sldMasterIdLst")?, P, "sldMasterId")?;
    let (kind, target) = links.remove(master.attribute((R, "id"))?)?;
    if kind != "slideMaster" || target != "slideMasters/slideMaster1.xml" {
        return None;
    }
    for (part, namespace, name) in [
        (MASTER, P, "sldMaster"),
        (LAYOUT, P, "sldLayout"),
        (THEME, A, "theme"),
    ] {
        let doc = parts.remove(part)?;
        if !doc.root_element().has_tag_name((namespace, name))
            || doc
                .descendants()
                .any(|n| n.has_tag_name((P, "sp")) || n.has_tag_name((P, "bg")))
        {
            return None;
        }
    }
    fixed_links(
        &mut parts,
        "ppt/slideMasters/_rels/slideMaster1.xml.rels",
        &[
            ("slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("theme", "../theme/theme1.xml"),
        ],
    )?;
    fixed_links(
        &mut parts,
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
        &[("slideMaster", "../slideMasters/slideMaster1.xml")],
    )?;
    let order = one(root, P, "sldIdLst")?;
    if !only(order, P, &["sldId"]) {
        return None;
    }
    let mut slides = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut pages = Vec::new();
    for slide in order.children().filter(Node::is_element) {
        let (kind, target) = links.remove(slide.attribute((R, "id"))?)?;
        let file = target.strip_prefix("slides/")?;
        let n: usize = file
            .strip_prefix("slide")?
            .strip_suffix(".xml")?
            .parse()
            .ok()?;
        let path = format!("ppt/{target}");
        if kind != "slide"
            || !(1..=6).contains(&n)
            || file != format!("slide{n}.xml")
            || !slides.insert(path.clone())
            || !ids.insert(slide.attribute("id")?)
        {
            return None;
        }
        fixed_links(
            &mut parts,
            &format!("ppt/slides/_rels/{file}.rels"),
            &[("slideLayout", "../slideLayouts/slideLayout1.xml")],
        )?;
        let drawing = page(parts.remove(path.as_str())?, w, h)?;
        pages.push((0, drawing));
    }
    check_types(parts.remove("[Content_Types].xml")?, &slides)?;
    if !links.is_empty() || !parts.is_empty() || pages.is_empty() {
        return None;
    }
    Some(super::pdf::document(w, h, pages, ""))
}
