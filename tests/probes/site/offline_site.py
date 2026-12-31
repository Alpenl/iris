"""Private, disconnected walkthrough for comparing candidate files and the shipped guide.

Only verification results and fixed copy go into HTML. The site never carries
a program, a signed receipt, a public URL, a local path or an activation control.
"""
from base64 import b64encode
from hashlib import sha256
from html import escape
from io import BytesIO
from pathlib import Path
import posixpath
import re
from zipfile import ZipFile

from scripts import iris_tasks, official_source
from scripts.legacy_snapshot import require
from scripts.release import next_install as install
from scripts.run_evidence import parse_evidence_json
import site_delivery


STYLE = install._small(Path(__file__).resolve().with_name("offline.css")).decode().replace("\r\n", "\n")
require(not re.search(r"@import|url\s*\(|[<>]", STYLE, re.I), "external or embedded resource in offline style")
STYLE_HASH = b64encode(sha256(STYLE.encode()).digest()).decode()
# The desktop receipt distinguishes seven downloads from six installation
# forms. In particular, both Mac files contain the same kind of app.
PLATFORMS = {
    "windows-x86_64": ("Windows", "x64", ("windows-x64-installer", "windows-x64-zip")),
    "macos-arm64": ("macOS", "Apple silicon · arm64", ("macos-arm64-dmg", "macos-arm64-zip")),
    "macos-x86_64": ("macOS", "Intel · x86_64", ("macos-x64-dmg", "macos-x64-zip")),
    "linux-x86_64": ("Linux", "x86_64", ("linux-x64-appimage",)),
}
NAV = {
    "index": ("平台", "Platforms"),
    "guide": ("上手教程", "First steps"),
    "privacy": ("隐私", "Privacy"),
    "recovery": ("恢复", "Recovery"),
    "history": ("历史版本", "History"),
    "licenses": ("署名与许可", "Licenses"),
}


def assemblies(inputs):
    """Verify the local assembly itself. An unsigned layout never proves an installer."""
    identity = None
    verified = {}
    for directory, pin in inputs:
        item = install.verify(Path(directory), pin)
        require(item["stage"] == "offline-unsigned" and item["release_eligible"] is False,
                "unsupported assembly")
        layout = item["identity"]
        target = layout["platform"] + "-" + layout["arch"]
        form = layout["install_type"]
        current = (item["version"], item["build"], item["commit"], layout["channel"])
        require(not identity or current == identity, "mixed candidate identities")
        identity = current
        require(target in PLATFORMS and form in install.FORMS[target], "unexpected installation target")
        forms = verified.setdefault(target, {})
        require(form not in forms, "duplicate assembly")
        forms[form] = pin
    return identity, verified


def bundled():
    spec = official_source._inventory(official_source.ROOT)
    contents = official_source._artifacts(official_source.ROOT / official_source.PLUGINS, spec, embedded=True)
    rows = []
    for item in parse_evidence_json(contents["index.json"])["packages"]:
        with ZipFile(BytesIO(contents[item["file"]])) as archive:
            manifest = parse_evidence_json(archive.read("plugin.json"))
        require(all(manifest[field] == item[field] for field in ("id", "version")), "wrong bundled manifest")
        rows.append((item["id"], item["version"], manifest["api_version"]))
    return rows


def facts(report, inputs, withdrawn, packages, *, check_manifest=False, captures=None):
    roles = [r for _, _, formats in PLATFORMS.values() for r in formats]
    require(len(roles) == len(iris_tasks.RELEASE_FILES) and set(roles) == iris_tasks.RELEASE_FILES
            and set(PLATFORMS) == set(install.FORMS), "unreviewed platform or download type")
    require(len(set(withdrawn)) == len(withdrawn)
            and (list(withdrawn) == ["all"] or set(withdrawn) <= PLATFORMS.keys()), "invalid withdrawal scope")
    require(sum(map(bool, (inputs, packages, captures))) <= 1,
            "review assemblies, desktop packages and signed captures separately")
    require(not check_manifest or packages, "manifest field review requires desktop packages")
    identity, verified = assemblies(inputs)
    checked = {}
    manifest = readback = inventory_pin = None
    if packages:
        identity, checked, manifest = site_delivery.package_files(packages, report["source"], check_manifest)
        inventory_pin = packages[2]
    elif captures:
        identity, checked, manifest, readback = site_delivery.captures(captures, report["source"])
        inventory_pin = readback["inventory_sha256"]
    return dict(candidate=identity, assemblies=verified, packages=checked, downloads_enabled=False, publication_authorized=False,
                inventory_sha256=inventory_pin, manifest_sha256=manifest, asset_fields_checked=bool(manifest),
                manifest_signature_checked=bool(readback),
                comparison=readback, feed_decoded=False, public_fetch_verified=False, platform_signatures_checked=False,
                signatures_checked=False, installation_verified=False, manual_review_required=True, release_eligible=False,
                withdrawn=sorted(PLATFORMS if "all" in withdrawn else withdrawn),
                legacy_version=report["player"], licenses=report["licenses"], bundled=bundled(),
                historical_minimums=report["plugin_minima"], legacy_downloads_verified=False)


def _section(title, *text, anchor=""):
    attr = f' id="{anchor}"' if anchor else ""
    return f'<section{attr}><h2>{escape(title)}</h2>' + "".join(f"<p>{escape(t)}</p>" for t in text) + "</section>"


def _stamp(tr, data):
    identity = data["candidate"]
    if identity:
        version, build, _, channel = identity
        kind = tr("本地文件", "Local files") if data["packages"] else tr("本地装配", "Local assembly")
        stamp = f'{kind} · {channel} · {version} · {tr("构建", "build")} {build}'
    else:
        stamp = tr("尚未提供候选文件", "No candidate files supplied")
    return f'<p class="stamp">{escape(stamp)}</p>'


def _platforms(tr, data, prefix=""):
    body = '<div class="grid">'
    formats = {"installer": tr("安装程序", "Setup"), "dmg": "DMG",
               "appimage": "AppImage", "zip": "ZIP"}
    for target, (name, arch, roles) in PLATFORMS.items():
        paused = target in data["withdrawn"]
        state = tr("撤回演练", "Withdrawal drill") if paused else tr("不可下载", "Unavailable")
        body += (f'<article id="{target}"><span class="state">{state}</span>'
                 f'<h2>{name}</h2><p class="arch">{arch}</p>')
        if paused:
            body += "<p>" + tr("此平台的安装说明已暂停。", "Installation guidance is paused for this platform.") + "</p>"
            body += f'<p><a href="{prefix}recovery.html#withdrawal">{tr("查看恢复说明", "Recovery guidance")}</a></p>'
        else:
            labels = [formats[r.rsplit("-", 1)[1]] for r in roles]
            heading = tr("清单中的文件", "Inventory formats") if data["packages"] else tr("计划提供", "Planned formats")
            body += "<p>" + heading + " · " + " / ".join(labels) + "</p>"
            forms = data["assemblies"].get(target)
            if data["packages"]:
                for role in roles:
                    file = data["packages"][role]
                    body += (f'<details><summary>{escape(file["name"])}</summary>'
                             f'<p>{file["size"]:,} {tr("字节", "bytes")}</p>'
                             f'<p>SHA-256 <code>{file["sha256"]}</code></p></details>')
                body += "<p>" + tr("文件大小和摘要与所给清单相符。", "Sizes and digests match the supplied inventory.") + "</p>"
            elif forms:
                body += '<p class="verified">' + tr("已校对未签名装配", "Unsigned layout checked") + " · "
                body += ", ".join(sorted(forms)) + "</p>"
            else:
                body += "<p>" + tr("尚未核验本地实物。", "No local package verified.") + "</p>"
            label = tr("核对安装说明", "Check installation instructions")
            body += f'<p><a href="{prefix}guide.html#install-{target}">{label} · {name} {arch}</a></p>'
        body += "</article>"
    body += "</div>"
    if data["manifest_sha256"]:
        proof = (tr("两种语言的本地副本均通过清单签名核对。", "The manifest signature matched in both local captures.")
                 if data["manifest_signature_checked"] else
                 tr("未核对清单签名。", "The manifest signature was not checked."))
        body += _section(tr("更新清单中的文件", "Files in the update manifest"),
                         tr("版本、安装文件名、地址、大小及摘要与所给清单对应。",
                            "Version, package names, addresses, sizes and digests match the supplied inventory."),
                         tr("清单 SHA-256 ", "Manifest SHA-256 ") + data["manifest_sha256"],
                         proof + " " + tr("尚未验证客户端能否识别此清单或执行更新。",
                                         "The client's ability to read this feed and update remains unverified."))
    return body + _section(
        tr("如何选架构", "Choosing an architecture"),
        tr("请在系统信息里确认处理器。只核对匹配且未撤回的项目。没有对应项目时请暂停。",
           "Check your processor in system information. Review only matching options that have not been withdrawn. Stop if none match."),
        tr("这里仅供离线核对。安装、平台签名、发行方身份、平台兼容性与发布资格仍待验证。",
           "For local comparison only. Installation, platform signatures, publisher identity, platform support and release approval remain unverified."))


def _guide(tr, data):
    body = _section(tr("01　核对安装形式", "01　Check the package"),
                    tr("以下为待实测的核对步骤。先比对系统、架构、渠道、版本与构建号。撤回项目请只读恢复说明。",
                       "These checks await device testing. Match the system, architecture, channel, version and build first. For withdrawn items, use the recovery guide only."))
    instructions = {
        "windows": tr("Windows 的安装程序优先供当前用户安装。免安装 ZIP 使用独立的更新路径。文件关联和缩略图由用户选择，缩略图仅在安装版注册。",
                      "Windows Setup is the recommended per-user installation. The standalone ZIP has a separate update path. File associations are optional. Only Setup can offer thumbnail registration."),
        "macos": tr("首次安装首选本架构 DMG。更新 ZIP 必须包含同一架构、同一签名的应用。分别核对 Finder 集成、离线打开和替换后启动。",
                    "Use the matching DMG for initial installation. The update ZIP must contain the same signed app for this architecture. Check Finder integration, offline launch and restart after replacement."),
        "linux": tr("首选 AppImage。核对 FUSE、Wayland 和 X11。若无法挂载，单独验证解包运行。解包版仅支持手动更新。",
                    "Check the preferred AppImage with FUSE, Wayland and X11. If mounting fails, check extracted operation separately. The extracted application requires manual updates."),
    }
    for target, (system, arch, _) in PLATFORMS.items():
        if target not in data["withdrawn"]:
            body += _section(f"{system} · {arch}", instructions[target.split("-")[0]], anchor="install-" + target)
    if len(data["withdrawn"]) == len(PLATFORMS):
        return body + f'<p><a href="recovery.html#withdrawal">{tr("查看恢复说明", "Recovery guidance")}</a></p>'
    body += _section(tr("02　第一次打开", "02　Open a local file"),
                     tr("在隔离资料中断网测试。将本地视频拖入空窗或选择打开文件，确认可以播放、暂停和切换字幕，无需登录。",
                        "Use an isolated profile with the network disconnected. Drop a local video into the empty window or choose Open File. Check playback, pause and subtitles without signing in."),
                     tr("先备份旧资料和作品。试用导入时只操作副本，查看差异后再确认。解压程序不会自动启用便携资料。",
                        "Back up the old profile and your work. Try importing a copy and review the differences first. Extracting the program does not enable a portable profile."))
    body += _section(tr("03　核对插件权限", "03　Review plugin permissions"),
                     tr("请在 Next 中检查随附插件是否仍需单独授权。启用前查看来源与用途，拒绝不需要的权限。以下最低接口来自本地两份随附包，未验证候选宿主的实际兼容性。",
                        "For Next, check that bundling grants no permissions. Review the source and purpose, then decline unnecessary access. These minimum APIs come from the two local bundled archives. Candidate compatibility remains untested."))
    for name, version, api in data["bundled"]:
        body += f'<p class="row"><code>{escape(name)} {escape(version)}</code><span>{tr("最低 API", "Minimum API")} {escape(api)}</span></p>'
    return body


def _privacy(tr):
    return _section(tr("Next 设计目标 · 待实测", "Next design · pending verification"),
                    tr("使用统计与自动错误摘要应分别默认关闭。主动反馈需要单独确认。登录不自动开启同步，也不授予插件权限。",
                       "Usage statistics and automatic error summaries should each be off by default. Sending feedback requires separate confirmation. Signing in should not enable sync or grant plugin access."),
                    tr("复核导入、恢复备份及更换设备后的选择。旧设备上的同意不能代替新设备上的确认。",
                       "Recheck these choices after import, restore or a device change. Consent on one device must not stand in for a decision on another.")) + _section(
        tr("本地页面", "This offline site"),
        tr("本预览不联网、不收集浏览记录，也不会改变账号、授权或更新设置。版本记录中的旧版默认值仅供对照。",
           "This preview makes no network requests, collects no browsing data and changes no account, permission or update settings. Historical defaults apply only to the older release."))


def _recovery(tr, data):
    paused = [PLATFORMS[key][0] + " " + PLATFORMS[key][1] for key in data["withdrawn"]]
    message = (tr("本地撤回演练", "Local withdrawal drill") + " · " + " / ".join(paused) if paused else
               tr("当前没有模拟撤回。所有下载仍关闭。", "No withdrawal is simulated. Downloads remain disabled."))
    return _section(tr("先暂停", "Pause first"), message,
                    tr("停止安装或更新。不要打开已撤回的缓存包。记录系统、架构、渠道和版本，保留原程序。",
                       "Stop installing or updating. Do not open cached copies of withdrawn files. Note the system, architecture, channel and version. Keep the original application."), anchor="withdrawal") + _section(
        tr("保护新作品", "Keep recent work"),
        tr("保留旧资料与最近的编辑，分别备份。若两边都有改动，先导出各自副本，不要覆盖或合并原件。",
           "Keep separate backups of the old profile and recent edits. If both changed, export a copy of each before attempting any recovery.")) + _section(
        tr("再核对恢复点", "Check the recovery point"),
        tr("旧站或旧版本可能仍指向撤回文件。先核验来源、撤销状态和资料兼容性。任一项不明就保持暂停，等待经复验的修正版。",
           "Older pages or builds may still point to withdrawn files. Confirm the source, revocation status and profile compatibility first. If any check is uncertain, wait for a verified fix."),
        tr("此处只演练提示，不切换站点或程序，不处理本机资料。",
           "This exercise changes no website, program or profile."))


def _history(tr, data, lines):
    version = data["legacy_version"]
    controls = tr("设置 → 常规 → 账号与诊断", "Settings → General → Account & diagnostics")
    require(controls in lines[69], "wrong historical privacy controls")
    body = _section(tr("旧版安装记录", "Earlier installers") + " · Iris " + version,
                    tr("旧版仅列 Windows x64 和两种 Mac 架构，未发行 Linux 包。这里不提供历史安装文件。",
                       "The earlier release listed Windows x64 and both Mac architectures. It did not ship a Linux package. Historical installers are unavailable here."),
                    anchor=tr("首次打开", "first-launch"))
    body += _section(tr("发行记录", "Release record"),
                     tr(f"旧站仓库快照记录 0.0.59，与播放器基线 {version} 不同。尚未核对在线页面。切回前需逐项复查版本、旧链接和撤回记录。",
                        f"The site repository snapshot lists 0.0.59, while the player baseline is {version}. The live site has not been checked. Review versions, old links and withdrawals before switching back."),
                     tr("旧站链接停留在本地，不会切换公开站点。",
                        "Old links stay local and cannot switch the public site."), anchor="history")
    body += _section(tr("旧版隐私默认值", "Historical privacy defaults"), controls,
                     lines[71], lines[76].split(tr("Go 服务端", " The Go service"))[0], anchor="privacy")
    body += _section(tr("旧版插件最低要求", "Historical plugin requirements"),
                     lines[125].replace(chr(96), ""), tr("以下六项为当时目录中的最低要求，不能证明当前可安装。", "These six records describe the old catalog only. They do not establish that a package can be installed today."), anchor="plugins")
    for name, info in sorted(data["historical_minimums"].items()):
        body += (f'<p class="row"><code>{escape(name)}</code><span>Iris {escape(info["min_iris_version"])}'
                 f' · API {escape(info["api_version"])}</span></p>')
    return body


def _licenses(tr, data):
    body = _section(tr("本体", "Application"), "Copyright (c) 2026 Alpenl",
                    tr("v0.0.67 可选择 MIT 或 Apache-2.0，之后的版本只用 MIT。下列 SHA-256 对应已与历史来源比对的两份许可文本。",
                       "v0.0.67 is offered under MIT or Apache-2.0; later versions use MIT only. The SHA-256 values below identify the two license texts compared with their historical sources."))
    for name, value in sorted(data["licenses"].items()):
        body += f'<p class="row"><strong>{name}</strong><code>{value}</code></p>'
    return body + _section(tr("媒体库与对应源码", "Media libraries and source"),
                           tr("历史发行版动态链接 LGPL 媒体库。核对候选包时，还需检查 compliance/ 中的第三方许可、构建配置和对应源码清单。此处未验证候选包的完整许可材料。",
                              "Historical builds dynamically linked LGPL media libraries. Check the candidate’s compliance/ directory for third-party terms, build configuration and source inventory. Candidate license coverage remains unverified."))


def _legacy_links(tr, lang, routes):
    labels = {"getting-started": tr("开始使用", "Getting started"), "install": tr("安装", "Installation"),
              "plugins": tr("插件", "Plugins"), "privacy": tr("隐私", "Privacy"),
              "whats-new": tr("发行记录", "What's new")}
    links = []
    for old, anchor in routes:
        route = old.split("/")[-2]
        href = posixpath.relpath(old, lang) + (anchor if route == "install" else "")
        links.append(f'<li><a href="{escape(href)}">{escape(labels[route])}</a></li>')
    title = tr("在本地检查旧链接", "Try historical links offline")
    return f'<section><h2>{title}</h2><ul>{"".join(links)}</ul></section>'


def render(data, selected, aliases):
    result = {}
    # Include even the identity of non-displayed inputs (e.g. commit, digest
    # and withdrawal scope) in each page. Never expose local paths or notes.
    binding = sha256(install.encode(data)).hexdigest()

    def page(path, lang, current, title, body):
        zh = lang == "zh-Hans"
        other = "en" if zh else "zh-Hans"
        root = posixpath.dirname(path)
        def href(locale, key):
            return posixpath.relpath(f"{locale}/{key}.html", root or ".")

        nav = []
        for key, pair in NAV.items():
            active = ' aria-current="page"' if current == key else ""
            nav.append(f'<a href="{href(lang, key)}"{active}>{pair[0 if zh else 1]}</a>')
        switch = f'<a lang="{other}" hreflang="{other}" href="{href(other, current)}">{"English" if zh else "简体中文"}</a>'
        status = "仅供离线核对 · 未发布 · 不可下载" if zh else "Offline review only · Unpublished · Downloads disabled"
        note = "平台与安装说明均待实机验证。" if zh else "Platform and installation instructions await device testing."
        pause = ""
        if data["withdrawn"]:
            label = "查看撤回演练" if zh else "Review the withdrawal drill"
            pause = f'<a class="alert" href="{href(lang, "recovery")}#withdrawal">{label}</a>'
        policy = f"default-src 'none'; base-uri 'none'; form-action 'none'; style-src 'sha256-{STYLE_HASH}'"
        result[path] = (
            f'<!doctype html><html lang="{lang}"><head><meta charset="utf-8">'
            f'<meta name="iris-review" content="{binding}">'
            '<meta name="viewport" content="width=device-width, initial-scale=1">'
            '<meta name="robots" content="noindex,nofollow"><meta name="referrer" content="no-referrer">'
            f'<meta http-equiv="Content-Security-Policy" content="{policy}">'
            f'<title>{escape(title)} · Iris Next · {status}</title><style>{STYLE}</style></head>'
            f'<body><header><div class="brand"><a href="{href(lang, "index")}"><span aria-hidden="true">▶</span> Iris Next</a>{switch}</div>'
            f'<nav aria-label="{"导览" if zh else "Main navigation"}">{"".join(nav)}</nav></header>'
            f'<main><div class="notice"><strong>{status}</strong>{pause}</div>'
            f'<h1>{escape(title)}</h1>{_stamp(tr, data)}{body}</main><footer>{note}</footer></body></html>' + "\n")

    for lang, source in (("zh-Hans", "README.zh-CN.md"), ("en", "README.md")):
        zh = lang == "zh-Hans"
        def tr(cn, en):
            return cn if zh else en

        routes = aliases["zh-CN" if zh else "en"]
        sections = {"index": _platforms(tr, data), "guide": _guide(tr, data),
                    "privacy": _privacy(tr), "recovery": _recovery(tr, data),
                    "history": _history(tr, data, selected[source]) + _legacy_links(tr, lang, routes),
                    "licenses": _licenses(tr, data)}
        for key, body in sections.items():
            title = tr(*NAV[key]) if key != "index" else tr("选择系统与架构", "Find your platform")
            page(f"{lang}/{key}.html", lang, key, title, body)
            if zh and key == "index":
                page("index.html", lang, key, title, _platforms(tr, data, lang + "/"))
        for old, anchor in routes:
            key = "recovery" if data["withdrawn"] else "history"
            target = posixpath.relpath(f"{lang}/{key}.html", posixpath.dirname(old))
            fragment = "#withdrawal" if key == "recovery" else anchor
            body = _section(tr("旧链接", "Previous address"),
                            tr("此页仅保留旧入口。它不会转到在线站点或提供安装包。",
                               "This local copy keeps the old address. It cannot open a live site or offer an installer."),
                            anchor=tr("首次打开", "first-launch") if "/install/" in old else "")
            body += f'<p><a href="{target}{fragment}">{tr(*NAV[key])}</a></p>'
            page(old, lang, key, tr("历史入口", "Historical link"), body)
    return result
