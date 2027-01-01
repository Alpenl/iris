"""A small generated, macro-free PresentationML test document. No Office or fonts."""
from io import BytesIO
from xml.sax.saxutils import escape
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


P = "http://schemas.openxmlformats.org/presentationml/2006/main"
A = "http://schemas.openxmlformats.org/drawingml/2006/main"
R = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PACKAGE = "http://schemas.openxmlformats.org/package/2006"
MIME = "application/vnd.openxmlformats-officedocument."
NS = f'xmlns:p="{P}" xmlns:a="{A}" xmlns:r="{R}"'
GROUP = ('<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/>'
         '</p:nvGrpSpPr><p:grpSpPr/>')
EMPTY = f'<p:cSld><p:spTree>{GROUP}</p:spTree></p:cSld>'
LAYOUT = "../slideLayouts/slideLayout1.xml"


def links(*rows):
    items = "".join(f'<Relationship Id="{id_}" Type="{R}/{kind}" Target="{target}"/>'
                    for id_, kind, target in rows)
    return f'<Relationships xmlns="{PACKAGE}/relationships">{items}</Relationships>'


def theme():
    colors = zip(("dk1", "lt1", "dk2", "lt2", *(f"accent{i}" for i in range(1, 7)),
                  "hlink", "folHlink"),
                 ("000000", "FFFFFF", "102030", "FAFAFA", "204060", "999999", "FF0000",
                  "0000FF", "FFFF00", "FFFFFF", "0000EE", "663388"), strict=True)
    palette = "".join(f'<a:{k}><a:srgbClr val="{v}"/></a:{k}>' for k, v in colors)
    fonts = "".join(f'<a:{kind}Font><a:latin typeface="IrisProbe"/><a:ea typeface=""/>'
                    f'<a:cs typeface=""/></a:{kind}Font>' for kind in ("major", "minor"))
    fill = '<a:solidFill><a:schemeClr val="phClr"/></a:solidFill>'
    line = f'<a:ln w="12700">{fill}</a:ln>'
    effect = '<a:effectStyle><a:effectLst/></a:effectStyle>'
    return (f'<a:theme xmlns:a="{A}" name="Generated"><a:themeElements>'
            f'<a:clrScheme name="Generated">{palette}</a:clrScheme>'
            f'<a:fontScheme name="Generated">{fonts}</a:fontScheme>'
            f'<a:fmtScheme name="Generated"><a:fillStyleLst>{fill * 3}</a:fillStyleLst>'
            f'<a:lnStyleLst>{line * 3}</a:lnStyleLst><a:effectStyleLst>{effect * 3}</a:effectStyleLst>'
            f'<a:bgFillStyleLst>{fill * 3}</a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>')


def shape(number, x, y, w, h, fill, text=""):
    return (f'<p:sp><p:nvSpPr><p:cNvPr id="{number}" name="Box {number}"/>'
            f'<p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm>'
            f'<a:off x="{x*12700}" y="{y*12700}"/><a:ext cx="{w*12700}" cy="{h*12700}"/>'
            f'</a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom>{fill}'
            f'</p:spPr>{text}</p:sp>')


def slide(label, color, left):
    bar = shape(2, left, 24, 72, 42, f'<a:solidFill><a:srgbClr val="{color}"/></a:solidFill>')
    # Split text into two runs so the probe must recover the full paragraph.
    runs = "".join(f'<a:r><a:rPr sz="1600"/><a:t>{escape(t)}</a:t></a:r>'
                   for t in (label[:2], label[2:]))
    body = ('<p:txBody><a:bodyPr lIns="0" tIns="0" rIns="0" bIns="0"/>'
            f'<a:lstStyle/><a:p>{runs}</a:p></p:txBody>')
    caption = shape(3, 24, 110, 262, 24, '<a:noFill/>', body)
    return (f'<p:sld {NS}><p:cSld><p:spTree>{GROUP}{bar}{caption}</p:spTree></p:cSld>'
            '<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>')


def parts(second="Page 218"):
    types = {
        "ppt/presentation.xml": "presentationml.presentation.main",
        "ppt/slideMasters/slideMaster1.xml": "presentationml.slideMaster",
        "ppt/slideLayouts/slideLayout1.xml": "presentationml.slideLayout",
        "ppt/theme/theme1.xml": "theme",
        "ppt/slides/slide1.xml": "presentationml.slide",
        "ppt/slides/slide2.xml": "presentationml.slide",
    }
    overrides = "".join(f'<Override PartName="/{name}" ContentType="{MIME}{kind}+xml"/>'
                        for name, kind in types.items())
    return {
        "[Content_Types].xml": (
            f'<Types xmlns="{PACKAGE}/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            f'<Default Extension="xml" ContentType="application/xml"/>{overrides}</Types>'),
        "_rels/.rels": links(("rId1", "officeDocument", "ppt/presentation.xml")),
        "ppt/presentation.xml": (
            f'<p:presentation {NS}><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="master"/>'
            '</p:sldMasterIdLst><p:sldIdLst><p:sldId id="257" r:id="right"/>'
            '<p:sldId id="256" r:id="left"/></p:sldIdLst><p:sldSz cx="4064000" cy="2286000"/>'
            '<p:notesSz cx="6858000" cy="9144000"/></p:presentation>'),
        "ppt/_rels/presentation.xml.rels": links(
            ("master", "slideMaster", "slideMasters/slideMaster1.xml"),
            ("left", "slide", "slides/slide1.xml"), ("right", "slide", "slides/slide2.xml")),
        "ppt/slideMasters/slideMaster1.xml": (
            f'<p:sldMaster {NS}>{EMPTY}<p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" '
            'accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" '
            'accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>'
            '<p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="layout"/>'
            '</p:sldLayoutIdLst></p:sldMaster>'),
        "ppt/slideMasters/_rels/slideMaster1.xml.rels": links(
            ("layout", "slideLayout", LAYOUT), ("theme", "theme", "../theme/theme1.xml")),
        "ppt/slideLayouts/slideLayout1.xml": (
            f'<p:sldLayout {NS} type="blank">{EMPTY}<p:clrMapOvr><a:masterClrMapping/>'
            '</p:clrMapOvr></p:sldLayout>'),
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels": links(
            ("master", "slideMaster", "../slideMasters/slideMaster1.xml")),
        "ppt/theme/theme1.xml": theme(),
        "ppt/slides/slide1.xml": slide("Page 53", "FF0000", 24),
        "ppt/slides/slide2.xml": slide(second, "0000FF", 224),
        "ppt/slides/_rels/slide1.xml.rels": links(("layout", "slideLayout", LAYOUT)),
        "ppt/slides/_rels/slide2.xml.rels": links(("layout", "slideLayout", LAYOUT)),
    }


def pack(items, compression=ZIP_DEFLATED):
    buf = BytesIO()
    with ZipFile(buf, "w", allowZip64=False) as data:
        for name, value in items.items():
            info = ZipInfo(name, (2025, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o100600 << 16
            data.writestr(info, value, compress_type=compression)
    return buf.getvalue()
