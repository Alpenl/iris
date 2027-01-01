"""Build an isolated, unpublished Iris documentation preview without fetching anything.

Paragraph digests limit the rehearsal. Publication remains disabled. The report
and frozen registry stay outside the site. Use --keep for the historical preview
or --offline NEW_DIR for a private, fully local bilingual Next review.
Repeat with --check-site DIR and the same independent inputs for a cache
check. --check-manifest compares schema-1 asset fields only, without verifying
a signature. A full --captures comparison first runs the independent
redelivery receipt and signature checks. Neither path authorizes an update.
"""
import argparse
from dataclasses import dataclass
from datetime import date
from hashlib import sha256
from html import escape
import json
import os
from pathlib import Path
import posixpath
import re
import subprocess
import sys
import tempfile
import time

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[3])]
from scripts import legacy_snapshot as legacy, test_user_docs as docs
from scripts.docs_baseline import pin_author_links
from scripts.legacy_snapshot import require
from scripts.release.release_notes import changes_for_version
from scripts.run_evidence import parse_evidence_json
from scripts.test_docs import HTMLReferences, link_errors


USER_LINES = (14, 33, 34, 35, 37, 62, 63, 69, 71, 73, 74, 76, 125)
# One-based ranges include the surrounding text used to select links and sentences.
# A changed paragraph requires a new review, even within an eligible document.
SELECTION = {
    "README.md": (USER_LINES + (200,),
                  "bfa264f64999ee51499bc960c69a31105e15d4724d89c470d2cee86b066d7753"),
    "README.zh-CN.md": (USER_LINES + (205,),
                        "69fddd19ea6729094842a0c941a3f4c1e1a59697bc1007aadf48f5a11a2ccfa6"),
    "SECURITY.md": ((7, 36), "58889b52892afcaae106fb22b3f0cc727491c331ce167845f9836b9fbaba555d"),
    "CHANGELOG.md": ((), "24adbe1292a5d430fb792beb0fcc010d0ddf3de04e78caddb3018cf8a8ea596f"),
    "crates/iris-api/README.md": ((5, 7, 11), "66bb7a7fc7a0bb9645a47b2ad78fac9ae1e7db91eee7094aee627530f5909de2"),
    "crates/iris-plugin-sdk/README.md": ((7, 11, 15), "df8527f5f8b27666c09be5642691e59fa696e075a5f06cb0851cc478c91ec5cd"),
}
REPORT = "https://github.com/Alpenl/iris/security/advisories/new"
REPOSITORY = "https://github.com/Alpenl/iris"
STUDY = "examples/plugins/study"
PLAYER = docs.GUIDE["player"]
LANGUAGES = {"en": "README.md", "zh-CN": "README.zh-CN.md"}


def digest(text):
    return sha256(text.encode("utf-8")).hexdigest()


def release_text(name):
    # These pages describe the shipped SDK, even while a later candidate
    # is in the worktree. Keep the original review hashes and line ranges.
    if name.startswith("crates/"):
        return legacy.git(docs.ROOT, "cat-file", "blob", f"{docs.BASELINE['source']}:{name}").decode()
    return docs.read(name)


def sources():
    governance = docs.read("docs/GOVERNANCE.md")
    docs.check_sources(governance)
    require("iris-plugins/iris-website/blob/c11dc3e6/src/versions.json)记录 0.0.59" in governance,
            "recheck the old site snapshot and its entry points")
    selected = {}
    for name, (numbers, expected) in SELECTION.items():
        text = release_text(name)
        if name in docs.GUIDES:
            require(not docs.problems(name, text), f"release guide mismatch in {name}")
        if name == "CHANGELOG.md":
            section = changes_for_version(text, PLAYER).split("### English\n")
            require(len(section) == 2, "missing or ambiguous English notes")
            sample = section[1].strip()
            selected[name] = sample.splitlines()
        else:
            lines = text.splitlines()
            require(len(lines) >= max(numbers), f"missing excerpt in {name}")
            selected[name] = {i: lines[i - 1] for i in numbers}
            sample = "\n".join(selected[name].values())
        require(digest(sample) == expected, f"unreviewed excerpt in {name}")
    return selected


def author_links(selected, source):
    """Inspect the frozen targets too. Three historical guides cite incompatible versions."""
    targets = {}
    for crate in docs.GUIDE["crates"]:
        text = "\n".join(selected[f"crates/{crate}/README.md"].values())
        pinned = pin_author_links(text, source)
        for kind, target in re.findall(re.escape(f"{REPOSITORY}/") + r"(tree|blob)/" + source + r"/([^)]+)", pinned):
            targets[target] = kind
    require(targets == {STUDY: "tree", "docs/PLUGIN_PANELS.md": "blob",
                        "docs/PLUGIN_CONTENT.md": "blob", "docs/PLUGIN_PLAYBACK.md": "blob"},
            "unexpected author guide targets")
    blocked = {}
    for target in targets:
        name = target + "/plugin.json" if target == STUDY else target
        blob = legacy.git(docs.ROOT, "cat-file", "blob", f"{source}:{name}")
        if target == STUDY:
            example = parse_evidence_json(blob)
            require(example["id"] == "example.study" and example["api_version"] == docs.GUIDE["crates"]["iris-api"],
                    "wrong study example or API")
        else:
            blocked[name] = sorted(set(re.findall(r"\b0\.\d+\.\d+\b", blob.decode())))
    return f"{REPOSITORY}/tree/{source}/{STUDY}", blocked


def inspect_inputs(selected, artifacts=None):
    baseline, pins = legacy.inputs()
    source, player = baseline["source"], pins["player"]
    require(baseline == docs.BASELINE and PLAYER == "0.0.67"
            and source == "a0453e7320117f7a67bff1612b89a83cf6a1cd97"
            and set(docs.GUIDE["crates"].values()) == {"0.0.9"}, "unreviewed source revision")
    example, blocked = author_links(selected, source)
    licenses = {}
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        original = legacy.git(docs.ROOT, "cat-file", "blob", f"{source}:{name}")
        licenses[name] = sha256(original).hexdigest()
    require(sha256(docs.read("LICENSE-MIT").encode()).hexdigest() == licenses["LICENSE-MIT"], "changed license or attribution")
    catalog = legacy.git(docs.ROOT, "cat-file", "blob", f"{source}:examples/registry.json")
    require(sha256(catalog).hexdigest() == pins["registry_sha256"], "unexpected registry content")
    entries = parse_evidence_json(catalog)["entries"]
    versions = {row["id"]: {key: row[key] for key in ("min_iris_version", "api_version")} for row in entries}
    require(versions.keys() == pins["community"].keys() and len(versions) == len(entries) == 6
            and sorted({e["api_version"] for e in entries}) == docs.GUIDE["apis"],
            "wrong plugin minima or API inventory")
    require(digest(json.dumps(player["downloads"], sort_keys=True)) ==
            "3dd25a6bb9d7c41dd11523b4f860c39cd1f091010bd3974571dcd86572b80bfa", "download inventory changed")
    files = {name: row for name, row in player["downloads"].items() if name.startswith(f"Iris-{PLAYER}-")}
    require(len(files) == 6, "incomplete installer inventory")
    if artifacts is not None:
        keys = legacy.git(docs.ROOT, "cat-file", "blob", f"{source}:crates/iris-updater/update-signing.pub")
        verify_downloads(artifacts, player, keys)
    return dict(source=source, old_snapshot="c11dc3e6", old_version="0.0.59", player=PLAYER,
                author_versions=docs.GUIDE["crates"], external_reachability="not_checked",
                licenses=licenses, generator_sha256=sha256(Path(__file__).read_bytes()).hexdigest(),
                registry_sha256=pins["registry_sha256"], manifest_sha256=player["manifest_sha256"],
                example=example, excluded_targets=blocked, plugin_minima=versions,
                installers=files, installers_verified=artifacts is not None,
                selections=SELECTION, publication_authorized=False)


def verify_downloads(artifacts, player, keys):
    require(artifacts.resolve() == artifacts.absolute(), "redirected release directory")
    verified = legacy.verify_release(artifacts, player, keys)
    required = {name for name in player["downloads"] if not name.endswith(".delta.zip")}
    require(len(required) == 6 and required.issubset(verified), "incomplete verified downloads")
    return legacy.read_pinned(artifacts / "player", "latest.json", player["manifest_sha256"], 1 << 20)


def link(href, label):
    return f'<a href="{escape(href)}">{escape(label)}</a>'


def html(lang, title, body, revision):
    label = "未发布预览" if lang == "zh-CN" else "Unpublished preview"
    return (f'<!doctype html><html lang="{lang}"><meta charset="utf-8">'
            '<meta name="robots" content="noindex,nofollow"><meta name="referrer" content="no-referrer">'
            '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; base-uri \'none\'">'
            f'<title>{escape(title)} · {label}</title><body><header>codex/iris-next · {label} · r{revision}</header>'
            f'<main><h1>{escape(title)}</h1>{body}</main></body></html>\n')


def paragraphs(*lines):
    return "".join("<p>" + escape(line.replace("\x60", "")) + "</p>" for line in lines)


def user_guide(lang, lines, report):
    zh = lang == "zh-CN"
    first = "首次打开" if zh else "first-launch"
    settings = "设置 → 常规 → 账号与诊断" if zh else "Settings → General → Account & diagnostics"
    require(settings in lines[69], "wrong privacy controls")
    permission = lines[62].split("**：" if zh else "**: ")[1].split("[" if zh else " [")[0]
    no_endpoint = lines[76].split("Go 服务端" if zh else " The Go service")[0]
    body = f'<h2 id="plugins">{"插件" if zh else "Plugins"}</h2>' + paragraphs(permission, lines[125])
    body += f'<h2 id="privacy">{escape(settings)}</h2>' + paragraphs(
        lines[71], lines[73][2:], lines[74][2:], no_endpoint)
    body += f'<h2 id="{first}">{"安装" if zh else "Install"}</h2>'
    body += paragraphs(lines[37].split("，" if zh else ". ")[0] + ("。" if zh else "."))
    if not report["installers_verified"]:
        body += paragraphs("仅核对文件名，未验证安装包，下载关闭。" if zh else
                           "Filenames only. Downloads are disabled until all installers are verified.")
    for i in (33, 34, 35):
        platform, file = lines[i].strip("|").split("|")
        name = file.split("\x60")[1].replace("<版本>" if zh else "<version>", PLAYER)
        archive = name.removesuffix(".dmg").removesuffix("-setup.exe") + ".zip"
        body += "<h3>" + escape(platform.strip()) + "</h3>"
        for package in (name, archive):
            require(package in report["installers"], "wrong platform or version")
            url = f"{REPOSITORY}/releases/download/v{PLAYER}/{package}"
            body += "<p>" + (link(url, package) if report["installers_verified"] else escape(package)) + "</p>"
    body += '<h2 id="license">' + ("许可" if zh else "License") + "</h2>"
    # Released files keep their own terms. The README describes later versions.
    if zh:
        body += paragraphs(f"Iris {PLAYER} 可选择 MIT 或 Apache-2.0 许可。",
                           lines[205].split("许可发布。")[1].split("详见")[0])
    else:
        body += paragraphs(f"Iris {PLAYER} is licensed under MIT or Apache-2.0, at your option.",
                           lines[200].split(" See [")[0])
    return body


def legacy_routes(lang, lines):
    zh = lang == "zh-CN"
    first = "首次打开" if zh else "first-launch"
    root = "iris-website/" + ("" if zh else "en/") + "guide/"
    for route, target in (("getting-started", ""), ("install", "#" + first), ("plugins", "#plugins"),
                          ("privacy", "#privacy"), ("whats-new", "#history")):
        old_url = f"https://iris-plugins.github.io/{root}{route}/"
        require(old_url in "\n".join(lines.values()), "missing old guide route")
        yield f"{root}{route}/index.html", target


def pages(selected, report, revision, *, withdrawn=False):
    result = {}
    for lang, name in LANGUAGES.items():
        zh = lang == "zh-CN"
        switch = link("../en/index.html", "English") if zh else link("../zh-CN/index.html", "简体中文")
        notice = "此版已撤回，下载关闭。" if zh else "This release was withdrawn. Downloads are disabled."
        label = "使用文档" if zh else "User guide"
        title = "Iris" if withdrawn else f"Iris {PLAYER}"
        first = "首次打开" if zh else "first-launch"
        for alias, target in legacy_routes(lang, selected[name]):
            relative = posixpath.relpath(f"{lang}/index.html", posixpath.dirname(alias)) + target
            body = paragraphs(notice) if withdrawn else link(relative, label)
            if target == "#" + first:
                body = f'<section id="{first}">{body}</section>'
            result[alias] = html(lang, title, body, revision)
        if withdrawn:
            result[f"{lang}/index.html"] = html(lang, title, switch + paragraphs(notice), revision)
            continue
        require(REPORT in selected["SECURITY.md"][7 if zh else 36], "invalid reporting route")
        body = switch + user_guide(lang, selected[name], report)
        body += link(REPORT, "私密报告安全问题" if zh else "Report a vulnerability privately")
        body += '<h2 id="history">' + ("版本记录" if zh else "Release history") + "</h2>"
        if zh:
            body += paragraphs("此版发行说明及两份作者指南缺少获准的中文译文。")
        else:
            body += paragraphs(*(line.removeprefix("- ") for line in selected["CHANGELOG.md"]))
            for crate, version in docs.GUIDE["crates"].items():
                text = selected[f"crates/{crate}/README.md"]
                excerpt = text[5].split(" See ")[0] if crate == "iris-api" else (
                    "Rust crates " + text[15].split("Rust crates ")[1].split(" See ")[0])
                instruction = ("Use " + text[5].split(". Use ")[1] if crate == "iris-api"
                               else "The manifest declares the minimum wire API.")
                info = paragraphs(excerpt, instruction)
                info += link(report["example"], "Markdown notebook example") + " · " + link("index.html#plugins", label)
                result[f"en/{crate}.html"] = html(lang, f"{crate} {version}", info, revision)
                body += "<p>" + link(f"{crate}.html", f"{crate} {version}") + "</p>"
        result[f"{lang}/index.html"] = html(lang, title, body, revision)
    result["index.html"] = html("en", "Iris", link("en/index.html", "English") + " · " +
                                link("zh-CN/index.html", "简体中文"), revision)
    return result


def append_erratum(draft, selected, verified_manifest, *, reviewed_notes, decision, issued, revision):
    """Interlink reviewed historical wording and a correction without editing signed bytes.

    Only used with isolated fixtures. A release signature never approves arbitrary
    manifest text for export. Both excerpts must be separately selected by the caller.
    """
    manifest = parse_evidence_json(verified_manifest)
    require(manifest["version"] == PLAYER and manifest["tag"] == "v" + PLAYER
            and type(revision) is int and revision > 1 and re.fullmatch(r"M\d+-\d+[a-z]+", decision)
            and set(reviewed_notes) == set(LANGUAGES) and date.fromisoformat(issued).isoformat() == issued,
            "wrong erratum scope")
    for lang, name in LANGUAGES.items():
        old = reviewed_notes[lang]
        require(old and manifest["notes"].splitlines().count(old) == 1, "unreviewed or ambiguous historical text")
        zh = lang == "zh-CN"
        guide = f"{lang}/index.html"
        history = "历史说明" if zh else "Original notes"
        correction = "勘误" if zh else "Correction"
        require('<h2 id="history">' in draft[guide], "no applicable release history")
        draft[guide] = draft[guide].replace(
            "</main>", f'<p>{link("history.html", history)} · {link("erratum.html", correction)}</p></main>')
        identity = (f"Iris {PLAYER} · {issued} · {decision} · ADR 0005 §3 · "
                    f"SHA256 {sha256(verified_manifest).hexdigest()}")
        original = paragraphs(identity, old) + link("erratum.html", correction)
        fixed = paragraphs(identity, selected[name][125]) + link("history.html", history)
        fixed += " · " + link("index.html#plugins", "授权说明" if zh else "Permission policy")
        draft[f"{lang}/history.html"] = html(lang, history, original, revision)
        draft[f"{lang}/erratum.html"] = html(lang, correction, fixed, revision)


class PageReferences(HTMLReferences):
    """A static document must not submit, fetch or suggest a download on its own."""
    tags = frozenset(("html head title body header footer nav main section article div h1 h2 h3 "
                      "p ol ul li strong small span code pre details summary dl dt dd").split())

    def __init__(self, css):
        super().__init__()
        self.css = css
        self.in_style = False

    def handle_starttag(self, tag, attrs):
        allowed = {"id", "class", "lang", "aria-label", "aria-current", "aria-hidden"}
        if tag == "meta":
            allowed = {"charset", "http-equiv", "name", "content"}
            require(dict(attrs).get("http-equiv", "") in {"", "Content-Security-Policy"}, "unexpected metadata")
        elif tag == "a":
            allowed |= {"href", "hreflang"}
            require(dict(attrs).get("href"), "missing link")
        elif tag == "style":
            require(self.css and not attrs, "unexpected style")
            self.in_style = True
        else:
            require(tag in self.tags, "unexpected resource or path")
        require(len(attrs) == len(dict(attrs)) and all(k in allowed and v for k, v in attrs),
                "unexpected page attribute")
        require("id" not in dict(attrs) or dict(attrs)["id"] not in self.ids, "duplicate anchor")
        super().handle_starttag(tag, attrs)

    def handle_data(self, data):
        if self.in_style:
            require(data == self.css, "unexpected stylesheet")

    def handle_endtag(self, tag):
        if tag == "style":
            self.in_style = False


def check_links(draft, report, *, offline=False):
    css = None
    if offline:
        from offline_site import STYLE
        css = STYLE
    allowed = set() if offline else {REPORT, report["example"]}
    if not offline and report["installers_verified"]:
        allowed.update(f"{REPOSITORY}/releases/download/v{PLAYER}/{name}" for name in report["installers"])
    # All inline markup comes from the renderer. No images, scripts, redirects,
    # arbitrary local resources or query-based navigation were reviewed.
    refs = {}
    for name, text in draft.items():
        page = PageReferences(css)
        page.feed(text)
        page.close()
        refs[name] = page
    for name, page in refs.items():
        require(re.fullmatch(r"(?:[\w-]+/)*[\w-]+\.html", name)
                and not re.search(r"<(?:img|script|iframe|base)\b|http-equiv=[\"']?refresh", draft[name], re.I),
                "unexpected resource or path")
        for _, href in page.links:
            if href in allowed:
                continue
            require(re.fullmatch(r"(?:\.\./)*(?:[\w-]+/)*[\w-]+\.html(?:#[\w-]+)?", href), "unapproved navigation")
            path, _, anchor = href.partition("#")
            if anchor:
                target = posixpath.normpath(posixpath.join(posixpath.dirname(name), path))
                require(target in refs and anchor in refs[target].ids, "missing fragment")
    require(not list(link_errors(draft, set(draft))), "broken internal link")
    if offline:
        require("index.html" in refs, "missing offline index")
        seen = set()
        pending = {"index.html"}
        while pending:
            name = pending.pop()
            seen.add(name)
            for _, link in refs[name].links:
                path = posixpath.join(posixpath.dirname(name), link.partition("#")[0])
                target = posixpath.normpath(path)
                if target not in seen:
                    pending.add(target)
        require(seen == refs.keys(), "unreachable offline page")


@dataclass(frozen=True)
class Review:
    """Held by the caller, never obtained from the untrusted cached site."""
    revision: int
    issued: int
    expires: int
    previous: str | None
    withdrawn: bool
    erratum: str | None
    files: tuple[tuple[str, int, str], ...]

    @property
    def identity(self):
        return digest(json.dumps(vars(self), sort_keys=True))


def inventory(draft):
    return tuple(sorted((name, len(text.encode()), digest(text)) for name, text in draft.items()))


def prepare(report, *, now, previous=None, withdrawn=False, erratum=None):
    """Only reviewed inputs can define a new expected tree. No caller-supplied page list."""
    revision = 1 if previous is None else previous.revision + 1
    require(type(now) is int and (previous is None or now >= previous.issued), "clock rollback")
    require(not (previous and previous.withdrawn and not withdrawn), "withdrawn version")
    require(not (erratum and withdrawn), "cannot restore withdrawn notes")
    selected = sources()
    draft = pages(selected, report, revision, withdrawn=withdrawn)
    correction = None
    if erratum:
        require(sha256(erratum["verified_manifest"]).hexdigest() == report["manifest_sha256"]
                and report["installers_verified"], "wrong signed manifest")
        append_erratum(draft, selected, revision=revision, **erratum)
        correction = digest(json.dumps([report["manifest_sha256"], erratum["issued"],
                                        erratum["decision"], erratum["reviewed_notes"]], sort_keys=True))
    if previous and previous.erratum and not withdrawn:
        require(previous.erratum == correction, "lost correction")
    check_links(draft, report)
    review = Review(revision, now, now + 3600, previous.identity if previous else None,
                    withdrawn, correction, inventory(draft))
    return draft, review


def stage(directory, draft, review, *, now):
    """Write only a new tree, never overlay a previous revision or its caches."""
    require(active_at(review, now) and inventory(draft) == review.files, "expired or unreviewed preview")
    require(directory.resolve() == directory.absolute(), "redirected preview")
    directory = directory.absolute()
    directory.mkdir(mode=0o700)
    for name, text in draft.items():
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as handle:
            handle.write(text.encode())
    return readback(directory, review, now=now)


def active_at(review, now):
    return type(now) is int and review.issued <= now < review.expires


def readback(directory, active, *, now):
    """Validate every file against the active review, including stale search data."""
    require(active_at(active, now), "expired or future review")
    require(directory.is_dir() and directory.resolve() == directory.absolute(), "missing or redirected preview")
    directory = directory.absolute()
    expected = {name: (size, checksum) for name, size, checksum in active.files}
    parents = {p.as_posix() for name in expected for p in Path(name).parents}

    def visit(root):
        for path in root.iterdir():
            name = path.relative_to(directory).as_posix()
            require(not path.is_symlink() and path.resolve() == path, "redirected file")
            if path.is_dir():
                require(name in parents, "extra directory")
                visit(path)
                continue
            require(name in expected and path.is_file() and path.stat().st_nlink == 1, "extra or linked file")
            size, checksum = expected.pop(name)
            require(path.stat().st_size == size, "wrong cached size")
            legacy.read_pinned(path.parent, path.name, checksum, size)

    visit(directory)
    require(not expected, "missing cached file")
    return active.identity


def prepare_offline(*, now, assemblies=(), withdrawn=(), packages=None, check_manifest=False, captures=None):
    """Rebuild facts from pinned inputs. A cached site cannot enable downloads."""
    import offline_site
    selected = sources()
    report = inspect_inputs(selected)
    data = offline_site.facts(report, assemblies, withdrawn, packages, check_manifest=check_manifest, captures=captures)
    routes = {lang: list(legacy_routes(lang, selected[name])) for lang, name in LANGUAGES.items()}

    def build(details, previous=None):
        draft = offline_site.render(details, selected, routes)
        check_links(draft, report, offline=True)
        review = Review(1 if previous is None else previous.revision + 1, now, now + 3600,
                        previous.identity if previous else None, bool(details["withdrawn"]), None, inventory(draft))
        return draft, review

    previous = build(dict(data, withdrawn=[]))[1] if withdrawn else None
    draft, review = build(data, previous)
    return draft, review, data


def export_offline(directory, assemblies=(), withdrawn=(), packages=None, *, check_manifest=False, captures=None,
                   check_site=False):
    from scripts.release import next_install
    directory = Path(directory).absolute()
    if check_site:
        next_install._directory(directory)
    else:
        for folder, _ in assemblies:
            next_install._fresh(directory, next_install._directory(Path(folder)))
        if packages:
            next_install._fresh(directory, next_install._directory(Path(packages[0])))
        if captures:
            next_install._fresh(directory, next_install._directory(captures["captures"]))
    draft, review, data = prepare_offline(now=int(time.time()), assemblies=assemblies, withdrawn=withdrawn,
                                         packages=packages, check_manifest=check_manifest, captures=captures)
    now = int(time.time())
    read = readback(directory, review, now=now) if check_site else stage(directory, draft, review, now=now)
    return dict(data, index=str(directory / "index.html"), review=vars(review), readback=read, cache_only=check_site)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--keep", action="store_true", help="keep a private temporary preview for local inspection")
    parser.add_argument("--artifacts", type=Path, help="optional local legacy_snapshot directory with all six installers")
    destination = parser.add_mutually_exclusive_group()
    destination.add_argument("--offline", type=Path, metavar="NEW_DIR", help="write a self-contained bilingual Next review")
    destination.add_argument("--check-site", type=Path, metavar="DIR",
                             help="compare every cached page with a fresh render without writing")
    parser.add_argument("--assembly", nargs=2, action="append", default=[], metavar=("DIR", "BUILD_SHA256"),
                        help="check a next_install assembly with an independently retained build digest")
    parser.add_argument("--packages", nargs=3, metavar=("DIR", "INVENTORY", "INVENTORY_SHA256"),
                        help="compare exactly seven local desktop files to a separately pinned redelivery inventory")
    parser.add_argument("--check-manifest", action="store_true",
                        help="also require the update manifest and any delta files in --packages DIR (no signature check)")
    parser.add_argument("--withdraw", action="append", default=[], metavar="TARGET",
                        help="rehearse a withdrawal (all, windows-x86_64, macos-arm64, macos-x86_64 or linux-x86_64)")
    group = parser.add_argument_group("Signed bilingual captures", "Supply all redelivery controls together, as in scripts/release/redelivery.py.")
    controls = ("captures", "receipt", "artifact", "support", "next_keys", "receipt_sha256",
                "next_keys_sha256", "revision", "version", "build")
    for name in controls:
        kind = Path if name in controls[:5] else int if name == "build" else str
        group.add_argument("--" + name.replace("_", "-"), type=kind)
    group.add_argument("--publishers", type=Path)
    group.add_argument("--publishers-sha256")
    args = parser.parse_args(argv)
    captures = {k: vars(args)[k] for k in controls if vars(args)[k] is not None}
    if captures and (len(captures) != len(controls) or args.packages or args.assembly or args.check_manifest):
        parser.error("use all signed capture controls together without --packages, --check-manifest or --assembly")
    if args.publishers is not None or args.publishers_sha256 is not None:
        if not captures or args.publishers is None or args.publishers_sha256 is None:
            parser.error("use --publishers and --publishers-sha256 together with the signed captures")
        captures.update(publishers=args.publishers, publishers_sha256=args.publishers_sha256)
    if args.check_manifest and not args.packages:
        parser.error("--check-manifest requires --packages")
    if args.offline is not None or args.check_site is not None:
        if args.keep or args.artifacts:
            parser.error("Next review is separate from the historical --keep/--artifacts rehearsal")
        try:
            result = export_offline(args.offline or args.check_site, args.assembly, args.withdraw, args.packages,
                                    check_manifest=args.check_manifest, captures=captures or None,
                                    check_site=args.check_site is not None)
        except (ValueError, OSError, KeyError, TypeError, RecursionError, OverflowError, subprocess.SubprocessError) as error:
            # Do not echo private paths, approval data or subprocess diagnostics.
            reason = "invalid or changed inputs or output"
            if type(error) is ValueError and not (captures or args.packages):
                reason = str(error)
            parser.exit(1, f"Offline preview failed: {reason}\n")
        print(json.dumps(result, indent=2, sort_keys=True))
        return
    if args.assembly or args.withdraw or args.packages or captures:
        parser.error("Next material and withdrawal checks require --offline or --check-site")
    selected = sources()
    report = inspect_inputs(selected, args.artifacts)
    draft, review = prepare(report, now=int(time.time()))
    with tempfile.TemporaryDirectory(prefix="iris-preview-") as root:
        directory = Path(root).resolve() / "site"
        stage(directory, draft, review, now=int(time.time()))
        if args.keep:
            saved = Path(tempfile.mkdtemp(prefix="iris-review-")).resolve() / "site"
            os.rename(directory, saved)
            report["index"] = str(saved / "index.html")
            directory = saved
        report["review"] = vars(review)
        report["readback"] = readback(directory, review, now=int(time.time()))
        print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
