"""Offline SDK reference and standalone author projects."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shlex
import stat
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = Path("tests/fixtures/sdk")
API = Path("crates/iris-api")
SDK = Path("crates/iris-plugin-sdk")
EXAMPLE = Path("examples/plugins/notebook")
VIEWER = SDK / "examples/viewer"
SCRIPT_VIEWER = Path("tools/cli/templates/viewer.js")
GUEST_LOCK = SDK / "tests/fixtures/rust/Cargo.lock"
LEARNING = Path("tests/fixtures/learning")
CURRENT = "0.0.10"
PLAYBACK = "0.0.9"
LEGACY = "0.0.3"
FROZEN = "b0319076f31378304868380620feeb41e5c6814fe3b088624675e0c4797f66fa"
# Only these released methods are included in this reference. New public
# methods and experiments are not promoted by discovery or a glob.
COMMANDS = ("seek_absolute", "seek_relative", "seek_percent")
SOURCES = (
    "Cargo.lock", API / "Cargo.toml", SDK / "Cargo.toml", GUEST_LOCK,
    SDK / "README.md", API / "src/lib.rs", API / "src/v2/wire.rs", API / "src/v2/mod.rs",
    SDK / "src/client.rs", SDK / "src/ui.rs", SDK / "src/window.rs", SDK / "src/ops.rs",
    SDK / "src/lib.rs", EXAMPLE / "plugin.json", EXAMPLE / "Cargo.toml", EXAMPLE / "src/lib.rs",
    "examples/plugins/shared/playback.rs", "docs/PLUGINS.md", "docs/PLUGIN_PLAYBACK.md",
    "docs/PLUGIN_API_0_0_1_MIGRATION.md",
    API / "src/version.rs", API / "src/integer.rs", API / "src/v2/manifest.rs", API / "src/v2/viewer.rs",
    SDK / "src/viewer.rs", VIEWER / "Cargo.toml", VIEWER / "Cargo.lock", VIEWER / "plugin.json", SCRIPT_VIEWER,
)


class Drift(ValueError):
    def __init__(self, path, field, message, line=None):
        super().__init__(message)
        self.issue = {"file": str(path), "field": field, "reason": message, "code": "IRIS-PLUGIN-003"}
        if line is not None:
            self.issue["line"] = line


def require(test, path, field, reason):
    if not test:
        raise Drift(path, field, reason)


def read(root: Path, path, *, size_limit=None) -> bytes:
    current = root
    for part in Path(path).parts:
        current = current / part
        require(not current.is_symlink(), path, "path", "linked reference input")
    require(current.is_file(), path, "path", "missing reference input")
    if size_limit is None:
        return current.read_bytes()
    with current.open("rb") as file:
        data = file.read(size_limit + 1)
    require(len(data) <= size_limit, path, "generated", "unexpectedly large reference input")
    return data


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def between(source, path, start, end):
    text = source[Path(path)]
    index = text.find(start)
    stop = text.find(end, index + len(start))
    require(index >= 0 and stop > index, path, start, "missing public source or review boundary")
    return text[index:stop]


def registry_packages(packages, path):
    locked = {}
    for p in packages:
        if "source" not in p:
            continue
        identity = f"{p['name']}-{p['version']}"
        require(p["source"] == "registry+https://github.com/rust-lang/crates.io-index"
                and re.fullmatch("[a-f0-9]{64}", p.get("checksum", ""))
                and identity not in locked, path, "registry", "invalid registry pin")
        locked[identity] = p
    require(locked, path, "registry", "missing registry pins")
    return locked


def check_versions(source):
    for path in ("Cargo.lock", GUEST_LOCK, VIEWER / "Cargo.lock"):
        packages = tomllib.loads(source[Path(path)])["package"]
        for name in ("iris-api", "iris-plugin-sdk"):
            locked = [pkg for pkg in packages if pkg["name"] == name]
            require(len(locked) == 1 and locked[0]["version"] == CURRENT and "source" not in locked[0],
                    path, name, "expected one matching local package in the release lock")
            if name == "iris-plugin-sdk":
                require(locked[0].get("dependencies", []).count("iris-api") == 1,
                        path, name, "the locked SDK must resolve the candidate API")
        if path == VIEWER / "Cargo.lock":
            guest_lock = tomllib.loads(source[GUEST_LOCK])["package"]
            require(registry_packages(packages, path) == registry_packages(guest_lock, GUEST_LOCK),
                    path, "registry", "viewer and standalone SDK dependency locks disagree")
            guest = [pkg for pkg in packages if pkg["name"] == "iris-viewer-example"]
            require(len(guest) == 1 and guest[0].get("dependencies") == ["iris-plugin-sdk"]
                    and "source" not in guest[0] and guest[0]["version"] == "0.0.1",
                    path, "iris-viewer-example", "viewer must use the locked public SDK")
    for crate in (API, SDK):
        path = crate / "Cargo.toml"
        pkg = tomllib.loads(source[path])["package"]
        require((pkg["name"], pkg["version"]) == (crate.name, CURRENT),
                path, "package.version", "wrong release package for this snapshot")
    sdk = tomllib.loads(source[SDK / "Cargo.toml"])["dependencies"]
    require(sdk["iris-api"] == {"path": "../iris-api", "version": CURRENT},
            SDK / "Cargo.toml", "iris-api", "SDK lost its reviewed API dependency")
    for name, dep in sdk.items():
        if isinstance(dep, dict) and name != "iris-api":
            require("path" not in dep and not dep.get("package", name).startswith("iris-"),
                    SDK / "Cargo.toml", "dependencies", "unexpected internal SDK dependency")
    manifest = tomllib.loads(source[EXAMPLE / "Cargo.toml"])
    require(manifest["dependencies"] == {"iris-plugin-sdk": {"path": "../../../crates/iris-plugin-sdk"}},
            EXAMPLE / "Cargo.toml", "dependencies", "example must use the public SDK only")
    example = tomllib.loads(source[VIEWER / "Cargo.toml"])
    require(example["dependencies"] == {"iris-plugin-sdk": {"path": "../.."}}
            and example["package"]["name"] == "iris-viewer-example" and example["package"]["version"] == "0.0.1",
            VIEWER / "Cargo.toml", "dependencies", "viewer must use the public SDK only")
    for path, token in (
        (API / "src/lib.rs", f'pub const PLUGIN_API_VERSION: &str = "{CURRENT}";'),
        (API / "src/lib.rs", "pub const PROTOCOL_VERSION: u32 = 2;"),
        (API / "src/v2/mod.rs", "pub const ABI_VERSION: u32 = 2;"),
        (API / "src/v2/mod.rs", "pub const CHUNK_LIMIT: usize = 1024 * 1024;"),
        (API / "src/v2/mod.rs", "pub const MESSAGE_LIMIT: usize = 64 * 1024;"),
        (SDK / "src/lib.rs", "pub mod viewer;"),
        (SDK / "src/lib.rs", "pub use iris_api as api;"),
        (SDK / "README.md", 'init.supports("0.1.0", Capability::ReadState)'),
        (SDK / "README.md", 'iris-plugin-sdk = "=0.0.3"'),
        (Path("docs/PLUGINS.md"), 'iris-plugin-sdk = "=0.0.9"'),
        (Path("docs/PLUGINS.md"), "步长按秒计算"),
        (Path("docs/PLUGIN_PLAYBACK.md"), "宿主等播放器确认落点后再发送该事件"),
        (Path("docs/PLUGIN_API_0_0_1_MIGRATION.md"), 'iris-plugin-sdk = "=0.0.3"'),
    ):
        require(token in source[path], path, token, "release documentation or API declaration drift")


def methods(source):
    """Project the three simple release wrappers. Fail shut on any different form."""
    path = SDK / "src/ui.rs"
    ui = source[path].partition("pub mod playback {")[2]
    wire_path = API / "src/v2/wire.rs"
    wire = source[wire_path].partition('pub enum HostCommand {')[2]
    require('#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]'
            in source[wire_path], wire_path, "HostCommand", "command serialization changed")
    result = []
    for name in COMMANDS:
        declaration = list(re.finditer(
            rf"pub fn {name}\((\w+): f64\) -> HostCommand\s*\{{\s*HostCommand::(\w+)\s*"
            r"\{\s*(\w+)\s*\}\s*\}", ui))
        require(len(declaration) == 1, path, name, "missing wrapper or change to argument transformation")
        previous = ui[:declaration[0].start()].rstrip().splitlines()
        require(not previous or not previous[-1].strip().startswith("#["), path, name,
                "new method attribute requires review of gating, deprecation and migration")
        field, variant, argument = declaration[0].groups()
        require(field == argument and variant == "".join(s.title() for s in name.split("_")),
                path, name, "binding changed the command or payload")
        require(re.search(rf"\b{variant}\s*\{{\s*{field}: f64,\s*\}}", wire),
                wire_path, name, "wire field no longer matches the SDK")
        result.append((name, field))
    return result


def review_inputs(source, replay):
    """Fingerprint scoped implementation witnesses, not unrelated UI source.
    A changed witness requests review even if the Rust signature still compiles.
    """
    wire = API / "src/v2/wire.rs"
    ops = SDK / "src/ops.rs"
    fragments = [
        ("settled", wire, '/// Opt-in (`subscribe_events: ["seeked"]', "/// Opt-in ("),
        ("optional_method", SDK / "src/client.rs", "pub fn supports(", "/// Convenience wrappers"),
        ("unknown_event", SDK / "src/lib.rs", "pub fn is_unknown_event", "/// Static wire"),
        ("target", SDK / "src/window.rs", "pub fn route<R>(", "/// Temporarily detach"),
        ("cancel", ops, "pub fn cancel(", "/// Cancel every in-flight"),
        ("revocation", ops, "/// Clear all entries WITHOUT", "pub fn state_read("),
        ("example_position", "examples/plugins/shared/playback.rs", "pub fn position(", "pub fn timestamp("),
        ("example_seek", EXAMPLE / "src/lib.rs", "fn seeked_event_updates_saved_note_timestamp_while_paused()", "\n    }\n"),
        ("release_order", API / "src/version.rs", "pub fn supports(self,", "/// Parses a strict ASCII"),
        ("viewer_floor", API / "src/lib.rs", "pub const VIEWER_API:", "};"),
        ("viewer_gate", API / "src/v2/manifest.rs", "pub fn supports_viewer(", "pub fn has_content_api("),
        ("viewer_declaration", API / "src/v2/manifest.rs", "/// Experimental opt-in.", "pub commands: Vec<CommandSpec>"),
        ("viewer_validation", API / "src/v2/manifest.rs", "self.validate_viewer()?;", "if self.commands.len()"),
        ("viewer_event", wire, "ViewerInput {", "ComponentUse {"),
        ("viewer_command", wire, "ViewerResult {", "/// Only legal in the initiating component callback"),
        ("viewer_permission", wire, "Self::ViewerResult { .. } =>", "Self::ContentResult { .. } =>"),
    ]
    evidence = {}
    for label, path, start, end in fragments:
        fragment = between(source, path, start, end)
        evidence[label] = digest(" ".join(fragment.split()).encode())
    for label, path in (("decimal_wire", API / "src/integer.rs"), ("viewer_wire", API / "src/v2/viewer.rs"),
                        ("viewer_dispatch", SDK / "src/viewer.rs")):
        body = source[path].partition("#[cfg(test)]")[0]
        evidence[label] = digest(" ".join(body.split()).encode())
    # Restrict the witness to each selected match arm. Adding an unrelated
    # command in the same impl must not invalidate old release examples.
    authorized = between(source, wire, "pub fn authorized(", "Self::ShowToast")
    for method, field in methods(source):
        variant = "".join(word.title() for word in method.split("_"))
        arm = authorized.partition(f"Self::{variant} {{ .. }}")[2].partition("=>")[2].partition(",")[0]
        require(arm.strip(), wire, method, "missing grant check")
        evidence[method] = digest(f"{field}:f64 {' '.join(arm.split())}".encode())
    evidence["behavior"] = digest(replay)
    evidence["notebook_manifest"] = digest(source[EXAMPLE / "plugin.json"].encode())
    evidence["viewer_manifest"] = digest(source[VIEWER / "plugin.json"].encode())
    return "".join(f"{value}  {name}\n" for name, value in sorted(evidence.items())).encode()


def pretty(data):
    return (json.dumps(data, ensure_ascii=False, indent=2) + "\n").encode()


def page(version, english, plugin, functions):
    old = version == LEGACY
    other = PLAYBACK if old else LEGACY
    lang = "en" if english else "zh-Hans"
    title = "Playback reference" if english else "播放定位参考"
    links = [
        "[English](en.md)", "[简体中文](zh-Hans.md)",
        f"[{other}](../{other}/{lang}.md)", "[plugin.json](plugin.json)",
    ]
    lines = [f"# Iris {title} · {version}", "", " · ".join(links), "",
             f"{plugin['id']} · {plugin['version']} · API {plugin['api_version']} · ABI {plugin['abi']}", ""]
    if old:
        lines += [
            "This is the original watch-stats manifest from Iris v0.0.43. Keep its declared minimum."
            if english else "这是 Iris v0.0.43 的 watch-stats 原始清单。兼容检查保留它声明的最低版本。",
            "",
            "The Rust SDK for this historical release was 0.0.3. The manifest alone cannot verify the original binary."
            if english else "原版 Rust SDK 为 0.0.3。此处保留清单，原始二进制的运行行为仍需另验。",
        ]
    else:
        lines += [
            "Use the locked iris-plugin-sdk 0.0.9. The examples cover the following public methods only."
            if english else "使用锁定的 iris-plugin-sdk 0.0.9。本页只覆盖下列公开方法。",
            "", "[Rust](bindings.rs) · [TypeScript](bindings.d.ts) · [JSON](commands.json) · [Replay](../replay.rs)", "",
        ]
        for name, field in functions:
            lines.append(f"- iris_plugin_sdk::ui::playback::{name}({field}: f64)")
        lines += [
            "",
            "Absolute and relative positions use seconds. The percentage command uses percent. All three require control_playback."
            if english else "绝对定位和相对定位以秒计，百分比定位使用百分数。三者都需要 control_playback。",
            "",
            "A request for 120 seconds does not confirm arrival. Subscribe to seeked. The [settled event](settled.json) reports 119.75 seconds for window 2. Preserve its generation and leave window 1 unchanged."
            if english else "请求定位到 120 秒后，订阅 seeked 并等待确认。[落点事件](settled.json)给出窗口 2 的实际位置 119.75 秒。保留事件代次，不改变窗口 1。",
            "",
            "Probe optional operations with Init::supports. Ignore an [unknown event](optional.json). An unknown required permission prevents loading."
            if english else "先用 Init::supports 探测可选操作。遇到[未知事件](optional.json)可以忽略。声明未知必需权限时拒绝加载。",
            "",
            "For SDK tasks, PendingOps::cancel closes a live handle once. After revocation use clear_revoked without another close."
            if english else "对于 SDK 异步任务，PendingOps::cancel 关闭活跃句柄一次。已撤销的句柄使用 clear_revoked 清理，不再关闭。",
        ]
    return ("\n".join(lines) + "\n").encode()


def viewer_page(english, script):
    lang = "en" if english else "zh-Hans"
    title = "Selected resource viewer" if english else "查看用户选中的资源"
    lines = [
        f"# Iris {title} · {CURRENT}", "",
        f"[English](en.md) · [简体中文](zh-Hans.md) · [{PLAYBACK}](../{PLAYBACK}/{lang}.md) · "
        f"[{LEGACY}](../{LEGACY}/{lang}.md)", "",
        "[plugin.json](plugin.json) · [Rust](bindings.rs) · [TypeScript](bindings.d.ts) · [Replay](../replay.rs)", "",
    ]
    if english:
        lines += [
            "## Experiment 1 · SDK 0.0.10", "",
            "This candidate uses protocol 2 and ABI 2. A Wasm viewer needs API 0.0.10. Existing plugins "
            "can keep their original minimum without republishing. The 0.0.10 host accepts 0.0.3, "
            "0.1.0 through 0.1.8, 0.0.9 and 0.0.10.",
            "",
            "Declare viewer.experiment = 1 and read_selected_resource together. The host matches magic_hex "
            "before any suffix. Opening requires a fresh user grant. A match alone gives no access.",
            "",
            "## Replay two lines", "",
            "The SDK example displays both lines from one block, one line at a time. "
            "This replay requests a second block to exercise the read command.", "",
            "1. Pass the [window event](viewer_input.json) to iris_plugin_sdk::viewer::dispatch. The host "
            "supplies the 12 bytes of `first\\nsecond` in Blob 21. IDs, sizes and offsets use unsigned decimal "
            "strings. No path or credentials cross the boundary.",
            "2. The [read result](viewer_read.json) asks for six bytes at offset 6. Reply once to request 11. "
            "For this exercise the host sends a second input with request 12, Blob 22, offset 6 and length 6. "
            "Keep the same window, generation and line-2 locator.",
            "3. Return the [display result](viewer_display.json) for request 12. Only this reply commits plain "
            "text. Discard stale requests and partial output on cancellation or loss of permission.",
            "",
            "One opening allows eight blocks and 4 MiB total, including the first block. Each block is at most "
            "1 MiB and each control message at most 64 KiB. These offline samples cannot confirm a live grant.",
        ]
    else:
        lines += [
            "## 实验 1 · SDK 0.0.10", "",
            "此候选使用协议 2 和 ABI 2。仅使用新查看器的 Wasm 插件需声明 API 0.0.10。"
            "旧插件保留原最低要求，无需为此重发。0.0.10 宿主接纳 0.0.3、0.1.0 至 0.1.8、0.0.9 和 0.0.10。",
            "",
            "同时声明 viewer.experiment = 1 和 read_selected_resource。宿主优先核对 magic_hex。"
            "匹配成功后仍需用户为本次打开授权。",
            "",
            "## 回放两行文本", "",
            "SDK 示例用一个数据块逐行显示文本。本次回放额外请求第二块，验证续读命令。", "",
            "1. 将[窗口事件](viewer_input.json)交给 iris_plugin_sdk::viewer::dispatch。"
            "宿主通过 Blob 21 提供 `first\\nsecond` 共 12 字节。标识、大小和偏移使用无符号十进制字符串。"
            "插件拿不到路径或凭据。",
            "2. 对请求 11 只回复一次。[续读结果](viewer_read.json)从偏移 6 再读 6 字节。"
            "本例第二次输入使用请求 12、Blob 22、偏移 6 和长度 6。窗口、代次和定位键 line-2 保持不变。",
            "3. 向请求 12 返回[显示结果](viewer_display.json)，此时才提交纯文本。"
            "取消或撤权时丢弃旧请求和未完成输出。",
            "",
            "每次打开含首块最多 8 块、总计 4 MiB，单块最多 1 MiB，单条控制消息最多 64 KiB。"
            "离线回放不验证真实授权。",
        ]
    lines += [
        "",
        "## Run the JavaScript viewer" if english else "## 运行 JavaScript 查看器",
        "",
        "Use a new folder and synthetic UTF-8 text. Successful previews and tests print the page."
        if english else "请在空目录里使用合成的 UTF-8 样本。预览和测试成功后会输出页面正文。",
        "",
        "```sh",
        "iris-cli create --template viewer pages.js",
        "printf '1\\nFirst line\\n\\n2\\nSecond line\\n' > sample.srt",
        "iris-cli check pages.js",
        "iris-cli dev --sample-file sample.srt pages.js",
        "iris-cli test --sample-file sample.srt pages.js",
        "iris-cli pack --out candidate pages.js",
        "```",
        "",
        "The generated `pages.js` contains this complete example."
        if english else "生成的 `pages.js` 包含以下完整示例。",
        "",
        "```js", script.rstrip("\n"), "```",
        "",
    ]
    if english:
        lines += [
            'Keep exactly one viewer. To match `BOOK#` without a suffix, replace `"extensions":["srt"]` '
            'with `"magic_hex":"424f4f4b23"`. Run `printf "BOOK#First" > sample` and '
            '`iris-cli preview --sample-file sample pages.js`. The prefix takes precedence over the suffix. '
            'Without `--sample-file` the CLI offers a two-block SRT sample. A watch session keeps its initial bytes.',
            "",
            "Each `open(view)` gets a new read-only cursor. `view.resource.readText({maxBytes: 16384})` reads "
            "the next UTF-8 segment within a positive byte limit. Include the entire prefix on the first read. "
            "Read at least once and return plain text, `{title, body}` or a list of text elements. "
            "The host inserts a blank line between blocks. Keep the page within 32 KiB and the encoded "
            "reply within 64 KiB. The guest receives no path, network or account access.",
            "",
            "The CLI emits `entry: \"plugin.js\"`, `viewer.experiment = 1` and the required "
            "`read_selected_resource` declaration. Use `iris-cli check` for that package. "
            "The Rust SDK manifest example expects `plugin.wasm` for viewers. To test a Wasm viewer use "
            "`cargo test --offline --locked --lib --tests` with `MockHost` in the Rust starter. "
            "CLI preview and test execute only script entries.",
        ]
    else:
        lines += [
            '只声明一个查看器。要识别以 `BOOK#` 开头且无扩展名的文本，把 `"extensions":["srt"]` 换成 '
            '`"magic_hex":"424f4f4b23"`。运行 `printf "BOOK#First" > sample` 和 '
            '`iris-cli preview --sample-file sample pages.js`。文件头优先于扩展名。省略 `--sample-file` '
            '时使用内置的双段 SRT。热重载会话始终使用初次选择的内容。',
            "",
            "每次 `open(view)` 从头只读。`view.resource.readText({maxBytes: 16384})` 按指定的正字节数上限"
            "顺序读取 UTF-8 文本，首次读取应包含完整文件头。至少读一次，返回纯文本、`{title, body}` 或文本列表。"
            "宿主在块之间插入空行。正文最多 32 KiB，编码后的整条回复最多 64 KiB。"
            "脚本拿不到路径、网络权限或账号。",
            "",
            "CLI 生成 `entry: \"plugin.js\"`、`viewer.experiment = 1` 和必需的 `read_selected_resource` 声明。"
            "脚本包用 `iris-cli check` 校验。Rust SDK 清单示例要求查看器入口为 `plugin.wasm`。"
            "测试 Wasm 查看器时，在 Rust 起步工程内用 `cargo test --offline --locked --lib --tests` "
            "和 `MockHost` 回放。CLI 预览与测试只运行脚本入口。",
        ]
    return ("\n".join(lines) + "\n").encode()


def viewer_artifacts(manifest, envelope, script):
    folder = CURRENT + "/"
    return {
        folder + "plugin.json": manifest,
        folder + "en.md": viewer_page(True, script),
        folder + "zh-Hans.md": viewer_page(False, script),
        folder + "viewer_input.json": pretty({
            **envelope, "body": {"event": "viewer_input", "input": {
                "request_id": "11", "size": "12", "offset": "0", "blob": "21", "len": 12, "locator": "line-2"}}}),
        folder + "viewer_read.json": pretty({
            "command": "viewer_result", "request_id": "11", "result": {"kind": "read", "offset": "6", "len": 6}}),
        folder + "viewer_display.json": pretty({
            "command": "viewer_result", "request_id": "12", "result": {
                "kind": "display", "title": "Two lines", "text": "second", "locator": "line-2",
                "previous": "line-1", "next": None}}),
        folder + "bindings.rs": (
            "// API 0.0.10, viewer experiment 1. The SDK validates each callback.\n"
            "pub use iris_plugin_sdk::viewer::{ViewerInput, ViewerResult, ViewerSpec, dispatch};\n"
        ).encode(),
        folder + "bindings.d.ts": (
            "// Viewer experiment 1. Wire examples only. The host validates grants and ranges.\n"
            "export type ViewerInput = { request_id: string; size: string; offset: string; blob: string; "
            "len: number; locator?: string | null };\n"
            "export type ViewerResult =\n"
            '  | { kind: "read"; offset: string; len: number }\n'
            '  | { kind: "display"; title: string; text: string; locator: string; '
            'previous?: string | null; next?: string | null };\n'
            'export type ViewerCommand = { command: "viewer_result"; request_id: string; result: ViewerResult };\n'
            "\n// Experimental script viewer. A fresh read-only context is granted for one open(view).\n"
            "export type ScriptViewerNode = { readonly viewerNode: unique symbol };\n"
            "export type ScriptViewerContext = {\n"
            "  readonly resource: { readText(options?: { maxBytes?: number }): string };\n"
            "  readonly ui: {\n"
            "    text(value: string): ScriptViewerNode;\n"
            "    list<T>(items: T[], render: (item: T, index: number) => ScriptViewerNode): ScriptViewerNode;\n"
            "  };\n"
            "};\n"
            "export type ScriptViewerPage = string | ScriptViewerNode\n"
            "  | { title?: string; body: string }\n"
            "  | { title?: string; blocks: { kind?: string; text: string }[] };\n"
        ).encode(),
    }


def inputs(root):
    source = {Path(p): read(root, p).decode("utf-8") for p in SOURCES}
    check_versions(source)
    functions = methods(source)
    fixtures = root / FIXTURES
    frozen = read(fixtures, f"{LEGACY}/plugin.json")
    require(digest(frozen) == FROZEN, f"{LEGACY}/plugin.json", "sha256", "v0.0.43 original changed")
    replay = read(fixtures, "replay.rs")
    notebook = source[EXAMPLE / "plugin.json"].encode()
    for raw, version in [(frozen, LEGACY), (notebook, PLAYBACK)]:
        manifest = json.loads(raw)
        require(manifest["api_version"] == version, f"{version}/plugin.json", "api_version",
                "unexpected change to the minimum interface")
        for field, value in [("subscribe_events", "seeked"), ("permissions", "control_playback")]:
            require(value in manifest[field], f"{version}/plugin.json", field, "example cannot use the seek sample")
    viewer = source[VIEWER / "plugin.json"].encode()
    spec = json.loads(viewer)
    require(spec["api_version"] == CURRENT, VIEWER / "plugin.json", "api_version",
            "selected resource access requires the experimental API")
    require(spec["protocol"] == spec["abi"] == 2 and spec["entry"] == "plugin.wasm"
            and spec["permissions"] == ["read_selected_resource"]
            and spec["viewer"] == {"experiment": 1, "magic_hex": b"first\n".hex()},
            VIEWER / "plugin.json", "viewer", "expected only the reviewed viewer grant and prefix")
    return source, functions, replay, frozen, notebook, viewer


def generate(root: Path) -> dict[str, bytes]:
    source, functions, replay, frozen, notebook, viewer = inputs(root)
    evidence = review_inputs(source, replay)
    expected = read(root / FIXTURES, "reviewed.sha256")
    if evidence != expected:
        old = expected.decode().splitlines()
        new = evidence.decode().splitlines()
        changed = next((line.split()[-1] for line in new if line not in old), "reviewed.sha256")
        raise Drift("reviewed.sha256", changed, "release witness changed, review compatibility before regeneration")
    artifacts = {"replay.rs": replay, "reviewed.sha256": evidence,
                 f"{LEGACY}/plugin.json": frozen, f"{PLAYBACK}/plugin.json": notebook}
    artifacts["README.md"] = (
        "# Iris SDK\n\n"
        f"- {CURRENT} · Viewer experiment 1 / 查看器实验 1 · [English]({CURRENT}/en.md) · [简体中文]({CURRENT}/zh-Hans.md)\n"
        f"- {PLAYBACK} · [English]({PLAYBACK}/en.md) · [简体中文]({PLAYBACK}/zh-Hans.md)\n"
        f"- {LEGACY} · [English]({LEGACY}/en.md) · [简体中文]({LEGACY}/zh-Hans.md)\n\n"
        "The [offline SDK tests](replay.rs) exercise selected playback bindings, grants, "
        "event routing and cancellation. The historical manifest comes from Iris v0.0.43, "
        "commit 4f9fd0b0ba880c9af1a309bced22805010ffbb82, examples/plugins/watch-stats.\n\n"
        "[离线 SDK 测试](replay.rs)覆盖选定的播放绑定、授权、事件路由和取消。"
        "旧清单取自 Iris v0.0.43 的 watch-stats 示例。原包、播放器和站点部署需另验。\n"
    ).encode()
    for version, raw in ((LEGACY, frozen), (PLAYBACK, notebook)):
        for lang in ("en", "zh-Hans"):
            artifacts[f"{version}/{lang}.md"] = page(version, lang == "en", json.loads(raw), functions)
    samples = [{"command": name, field: value}
               for (name, field), value in zip(functions, (120.0, -5.0, 50.0), strict=True)]
    artifacts[f"{PLAYBACK}/commands.json"] = pretty(samples)
    generation = {"media": "3", "seek": "9", "context": "4"}
    envelope = {"event": "window", "window": "2", "generation": generation}
    artifacts[f"{PLAYBACK}/settled.json"] = pretty({
        **envelope, "body": {"event": "seeked", "generation": generation, "position": 119.75}})
    artifacts[f"{PLAYBACK}/optional.json"] = pretty({
        **envelope, "body": {"event": "future_event_not_in_this_release"}})
    exports = ", ".join(sorted(name for name, _ in functions))
    artifacts[f"{PLAYBACK}/bindings.rs"] = (
        "// Generated by tools/cli/sdk_reference.py from public playback wrappers.\n"
        f"pub use iris_plugin_sdk::ui::playback::{{{exports}}};\n").encode()
    declarations = [
        "// Generated wire examples only. These types add no runtime capabilities.",
        "export type SeekCommand =",
        *[f'  | {{ command: "{name}"; {field}: number }}' for name, field in functions],
    ]
    artifacts[f"{PLAYBACK}/bindings.d.ts"] = ("\n".join(declarations) + ";\n").encode()
    artifacts.update(viewer_artifacts(viewer, envelope, source[SCRIPT_VIEWER]))
    return artifacts


def verify(root: Path, snapshot: Path) -> dict[str, bytes]:
    expected = generate(root)
    require(not snapshot.is_symlink(), "snapshot", "path", "linked snapshot")
    for relative, data in expected.items():
        actual = read(snapshot, relative, size_limit=len(data) + 4096)
        if data != actual:
            lines = list(zip(data.splitlines(), actual.splitlines()))
            line = next((i for i, (a, b) in enumerate(lines, 1) if a != b), len(lines) + 1)
            raise Drift(relative, "generated", "stale or modified release reference", line)
    for relative, data in expected.items():
        if relative.endswith(".md"):
            for href in re.findall(r"\]\(([^)]+)\)", data.decode()):
                target = (snapshot / relative).parent / href
                require(target.is_file() and target.resolve().is_relative_to(snapshot.resolve()),
                        relative, href, "broken or non-local reference link")
    for path in snapshot.rglob("*"):
        key = path.relative_to(snapshot).as_posix()
        require(not path.is_symlink() and (path.is_dir() or key in expected),
                key, "public", "unexpected file outside the stable release set")
    return expected


LEARNING_PROJECTS = (
    ("notebook", PLAYBACK, ("src/lib.rs",)),
    ("highlights", PLAYBACK, ("src/lib.rs", "src/tests.rs")),
    ("culling", PLAYBACK, ("src/lib.rs", "src/tests.rs")),
    ("document-viewer", CURRENT, ("src/lib.rs", "src/tests.rs")),
)


def learning_files(root: Path, tools: dict) -> dict[str, bytes]:
    """Only the four candidate guest projects, never a local build or user work tree."""
    baseline = tomllib.loads(read(root, SDK / "tests/fixtures/rust/Cargo.lock").decode())
    public = [p for p in baseline["package"] if p["name"] != "iris-v2-contract-guest"]
    files = {"README.md": read(root, "tools/cli/templates/learning.md", size_limit=16384)}
    for name, expected_api, sources in LEARNING_PROJECTS:
        project = LEARNING / name
        crate = f"studio-{name}"
        plugin = read(root, project / "plugin.json", size_limit=65536)
        info = json.loads(plugin.decode(), object_pairs_hook=tools["_unique_object"],
                          parse_constant=tools["_reject_json_constant"])
        tools["validate_manifest"](info)
        require((info["id"], info["version"], info["api_version"], info["entry"])
                == (f"studio.{name}", "0.0.1", expected_api, "plugin.wasm"),
                project / "plugin.json", "id", "unexpected learning project identity or API")
        # Moving the SDK must not turn it into a guest workspace member. Cargo
        # would then include its dev dependencies and invalidate the guest lock.
        path = project / "Cargo.toml"
        data = read(root, path, size_limit=16384)
        manifest = tomllib.loads(data.decode())
        package = manifest["package"]
        original = "../../../../crates/iris-plugin-sdk"
        require(set(manifest) == {"package", "lib", "dependencies", "workspace", "profile"}
                and set(package) == {"name", "version", "edition", "rust-version", "publish"}
                and package["name"] == crate and package["version"] == info["version"]
                and package["publish"] is False and manifest["workspace"] == {}
                and manifest["lib"] == {"crate-type": ["cdylib"]}
                and manifest["dependencies"] == {"iris-plugin-sdk": {"path": original, "version": f"={CURRENT}"}}
                and data.count(original.encode()) == 1,
                path, "dependencies", "expected a standalone project using only the pinned public SDK")
        lock_path = project / "Cargo.lock"
        lock = read(root, lock_path, size_limit=65536)
        locked = tomllib.loads(lock.decode())
        guest = {"name": crate, "version": info["version"], "dependencies": ["iris-plugin-sdk"]}
        require(locked["version"] == baseline["version"]
                and [p for p in locked["package"] if p["name"] == crate] == [guest]
                and [p for p in locked["package"] if p["name"] != crate] == public,
                lock_path, "package", "restore the project's original offline dependency lock")
        files[f"{name}/Cargo.toml"] = data.replace(original.encode(), b"../vendor/iris-plugin-sdk")
        files[f"{name}/Cargo.lock"] = lock
        files[f"{name}/plugin.json"] = plugin
        for source in sources:
            files[f"{name}/{source}"] = read(root, project / source, size_limit=65536)
    return files


_METADATA_WRAPPER_PY = """import hashlib
import os
import subprocess
import sys

args = sys.argv[1:]
rustc = args[0]
rest = args[1:]
crate = ""
target = "host"
types = []
i = 0
while i < len(rest):
    arg = rest[i]
    if arg == "--crate-name" and i + 1 < len(rest):
        crate = rest[i + 1]
        i += 2
        continue
    if arg == "--target" and i + 1 < len(rest):
        target = rest[i + 1]
        i += 2
        continue
    if arg == "--crate-type" and i + 1 < len(rest):
        types.append(rest[i + 1])
        i += 2
        continue
    i += 1
version = os.environ.get("CARGO_PKG_VERSION", "")
seed = f"{crate}|{version}|{target}|{','.join(sorted(types))}".encode("utf-8")
stable = hashlib.sha256(seed).hexdigest()[:16]
out = []
i = 0
while i < len(rest):
    arg = rest[i]
    if arg == "-C" and i + 1 < len(rest) and rest[i + 1].startswith("metadata="):
        out.extend(["-C", f"metadata={stable}"])
        i += 2
        continue
    if arg.startswith("-Cmetadata="):
        out.append(f"-Cmetadata={stable}")
        i += 1
        continue
    out.append(arg)
    i += 1
raise SystemExit(subprocess.call([rustc, *out]))
"""


def _write_metadata_wrapper(target_dir: Path) -> Path:
    """Create a portable RUSTC_WRAPPER that makes `-C metadata` path-independent."""
    target_dir.mkdir(parents=True, exist_ok=True)
    script = target_dir / "rustc_meta_wrapper.py"
    script.write_text(_METADATA_WRAPPER_PY, encoding="utf-8")
    if os.name == "nt":
        launcher = target_dir / "rustc_meta_wrapper.cmd"
        launcher.write_text(
            f'@"{sys.executable}" -B "{script}" %*\r\n', encoding="utf-8"
        )
        return launcher
    launcher = target_dir / "rustc_meta_wrapper.sh"
    launcher.write_text(
        f"#!/bin/sh\nexec {shlex.quote(sys.executable)} -B {shlex.quote(str(script))} \"$@\"\n",
        encoding="utf-8",
    )
    launcher.chmod(launcher.stat().st_mode | stat.S_IXUSR)
    return launcher


def build_reproducible_wasm(
    project_dir: Path,
    target_dir: Path,
    *,
    workspace_root: Path | None = None,
    cargo_home: Path | None = None,
    rustup_home: Path | None = None,
    toolchain_bin: Path | None = None,
) -> Path:
    """Build a standalone guest crate to wasm32-unknown-unknown with full path remapping."""
    raw_project_dir = project_dir.absolute()
    raw_workspace_root = (workspace_root or project_dir.parent).absolute()
    project_dir = raw_project_dir.resolve()
    target_dir = target_dir.resolve()
    workspace_root = raw_workspace_root.resolve()
    manifest_path = project_dir / "Cargo.toml"
    lock_path = project_dir / "Cargo.lock"
    require(manifest_path.is_file() and lock_path.is_file(), manifest_path, "path",
            "expected standalone Cargo.toml and Cargo.lock")
    crate_name = tomllib.loads(manifest_path.read_text(encoding="utf-8"))["package"]["name"]

    resolved_cargo_home = (
        cargo_home.resolve()
        if cargo_home is not None
        else Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo").resolve()
    )
    resolved_rustup_home = (
        rustup_home.resolve()
        if rustup_home is not None
        else Path(os.environ.get("RUSTUP_HOME") or Path.home() / ".rustup").resolve()
    )
    wrapper = _write_metadata_wrapper(target_dir)
    env = {
        k: os.environ[k]
        for k in ("SystemRoot", "SYSTEMROOT", "LIB", "LIBPATH", "INCLUDE", "SDKROOT", "PATH")
        if k in os.environ
    }
    if toolchain_bin is not None:
        env["PATH"] = os.pathsep.join((str(toolchain_bin.resolve()), env.get("PATH", os.defpath)))
    env.update(
        CARGO_HOME=str(resolved_cargo_home),
        RUSTUP_HOME=str(resolved_rustup_home),
        CARGO_NET_OFFLINE="true",
        CARGO_INCREMENTAL="0",
        CARGO_TARGET_DIR=str(target_dir),
        CARGO_PROFILE_RELEASE_DEBUG="0",
        CARGO_PROFILE_RELEASE_STRIP="symbols",
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS="1",
        CARGO_PROFILE_RELEASE_PANIC="abort",
        RUSTUP_AUTO_INSTALL="0",
        RUSTC_WRAPPER=str(wrapper),
    )
    rustc = "rustc.exe" if os.name == "nt" else "rustc"
    cargo = "cargo.exe" if os.name == "nt" else "cargo"
    if toolchain_bin is not None:
        rustc = str(toolchain_bin.resolve() / rustc)
        cargo = str(toolchain_bin.resolve() / cargo)
        env["RUSTC"] = rustc

    sysroot_out = subprocess.run(
        [rustc, "--print", "sysroot"], cwd=project_dir, env=env,
        capture_output=True, stdin=subprocess.DEVNULL, text=True, check=True, timeout=30,
    ).stdout.strip()
    sysroot = Path(sysroot_out).resolve()
    target_lib = sysroot / "lib/rustlib/wasm32-unknown-unknown/lib"
    require(any(target_lib.glob("libstd-*.rlib")), target_lib, "target",
            "preinstalled wasm32-unknown-unknown std library required")
    version_out = subprocess.run(
        [rustc, "-vV"], cwd=project_dir, env=env,
        capture_output=True, stdin=subprocess.DEVNULL, text=True, check=True, timeout=30,
    ).stdout
    commit_match = re.search(r"^commit-hash:\s*([0-9a-f]+)", version_out, re.MULTILINE)
    commit_hash = commit_match.group(1) if commit_match else "unknown"

    flags: list[str] = []
    seen_flags: set[str] = set()

    def add_remap(src: Path, dest: str):
        for form in (str(src), src.as_posix()):
            flag = f"--remap-path-prefix={form}={dest}"
            if flag not in seen_flags:
                seen_flags.add(flag)
                flags.append(flag)

    add_remap(raw_workspace_root, "/project")
    add_remap(workspace_root, "/project")
    if not project_dir.is_relative_to(workspace_root):
        add_remap(raw_project_dir, "/project/guest")
        add_remap(project_dir, "/project/guest")
    add_remap(resolved_cargo_home, "/cargo")
    reg_src = resolved_cargo_home / "registry/src"
    if reg_src.is_dir():
        for idx_dir in sorted(reg_src.iterdir()):
            if idx_dir.is_dir():
                add_remap(idx_dir, "/cargo/deps")
    add_remap(resolved_rustup_home, "/rustup")
    add_remap(sysroot, "/rustup-sysroot")
    rust_src = sysroot / "lib/rustlib/src/rust"
    if rust_src.is_dir():
        add_remap(rust_src, f"/rustc/{commit_hash}")
    if os.name == "nt":
        for rs in sorted(workspace_root.rglob("*.rs")):
            rel = rs.relative_to(workspace_root).as_posix()
            add_remap(rs, f"/project/{rel}")
            win_rel = rel.replace("/", "\\")
            flag = f"--remap-path-prefix={win_rel}=/project/{rel}"
            if flag not in seen_flags:
                seen_flags.add(flag)
                flags.append(flag)
        if reg_src.is_dir():
            for idx_dir in sorted(reg_src.iterdir()):
                if not idx_dir.is_dir():
                    continue
                for rs in sorted(idx_dir.rglob("*.rs")):
                    add_remap(rs, f"/cargo/deps/{rs.relative_to(idx_dir).as_posix()}")

    flags.extend(["-C", "debuginfo=0", "-C", "strip=symbols", "-C", "codegen-units=1", "-C", "panic=abort"])
    if os.name == "nt":
        args_file = target_dir / "reproducible-remap.args"
        args_file.write_bytes(("\n".join(flags) + "\n").encode("utf-8"))
        env["CARGO_ENCODED_RUSTFLAGS"] = f"@{args_file}"
    else:
        env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)

    subprocess.run(
        [
            cargo, "build", "--offline", "--locked", "--release",
            "--target", "wasm32-unknown-unknown",
            "--manifest-path", str(manifest_path),
            "--target-dir", str(target_dir),
        ],
        cwd=project_dir, env=env, stdin=subprocess.DEVNULL,
        capture_output=True, text=True, check=True, timeout=300,
    )
    wasm_path = target_dir / "wasm32-unknown-unknown/release" / (crate_name.replace("-", "_") + ".wasm")
    require(wasm_path.is_file() and wasm_path.stat().st_size > 8, wasm_path, "entry",
            "missing compiled wasm32 output")
    return wasm_path


def export_learning(target: Path, artifacts: dict[str, bytes]):
    """Prepare the complete public bundle before touching a new or empty directory."""
    # For an explicit "." the staging directory must still be a sibling.
    target = target.absolute()

    def check_empty():
        try:
            metadata = target.lstat()
        except FileNotFoundError:
            return
        require(stat.S_ISDIR(metadata.st_mode)
                and not getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
                and not any(target.iterdir()), "destination", "path", "choose a new or empty unlinked directory")

    check_empty()
    tools = runpy.run_path(str(ROOT / "scripts/iris-plugin.py"))
    files = learning_files(ROOT, tools)
    files.update({f"reference/{key}": data for key, data in artifacts.items()})
    # Reuse the validator's virtual workspace, license files and independent
    # registry pins. Do not export workflows, signing tools or a parent checkout.
    with tempfile.TemporaryDirectory(dir=target.parent) as scratch:
        tools["_scaffold_config_validator"](Path(scratch), ROOT / SDK)
        bundle = Path(scratch) / ".github/validator"
        for name, data in files.items():
            path = bundle / name
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("xb") as file:
                file.write(data)
        check_empty()
        if not target.exists():
            bundle.rename(target)
            return
        # Preserve the caller's existing empty directory and never overwrite
        # a competing writer's file. Create parents before their children.
        for item in sorted(bundle.rglob("*")):
            output = target / item.relative_to(bundle)
            if item.is_dir():
                output.mkdir()
            else:
                with output.open("xb") as file:
                    file.write(item.read_bytes())


def verify_vendor(directory: Path, lock: bytes):
    """Require the exact registry crates and every file emitted by Cargo."""
    locked = registry_packages(tomllib.loads(lock.decode())["package"], "Cargo.lock")
    require(directory.is_dir() and not directory.is_symlink()
            and {p.name for p in directory.iterdir()} == locked.keys(),
            "rust-vendor", "registry", "missing or unexpected vendored dependency")
    for key, package in locked.items():
        folder = directory / key
        require(folder.is_dir() and not folder.is_symlink(), key, "path", "invalid crate directory")
        record = json.loads(read(folder, ".cargo-checksum.json"))
        require(isinstance(record, dict) and record.get("package") == package["checksum"],
                key, "checksum", "vendored package differs from Cargo.lock")
        actual = {}
        for path in folder.rglob("*"):
            require(not path.is_symlink() and (path.is_file() or path.is_dir()),
                    key, "path", "non-regular vendored input")
            name = path.relative_to(folder).as_posix()
            if path.is_file() and name != ".cargo-checksum.json":
                with path.open("rb") as stream:
                    actual[name] = hashlib.file_digest(stream, "sha256").hexdigest()
        require("Cargo.toml" in actual and record.get("files") == actual,
                key, "checksum", "vendored file missing, changed or unlisted")
        crate = tomllib.loads(read(folder, "Cargo.toml").decode())["package"]
        require(all(crate.get(k) == package[k] for k in ("name", "version")),
                key, "registry", "crate identity differs from Cargo.lock")


def check_cargo(cargo: Path, target: Path):
    require(cargo.is_absolute() and cargo.is_file() and os.access(cargo, os.X_OK)
            and not cargo.resolve().is_relative_to(target.resolve()),
            "tool", "cargo", "use an absolute trusted Cargo executable outside the output")


def vendor_dependencies(target: Path, cargo: Path):
    """Explicit, offline-only dependency export. No build or guest code runs here."""
    check_cargo(cargo, target)
    lock = read(target, "Cargo.lock")
    env = {k: os.environ[k] for k in (
        "HOME", "USERPROFILE", "RUSTUP_HOME", "CARGO_HOME", "CARGO_TARGET_DIR",
        "PATH", "SYSTEMROOT", "TEMP", "TMP", "TMPDIR",
    ) if k in os.environ}
    env.update(CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0", CARGO_TERM_COLOR="never")
    with tempfile.TemporaryDirectory(prefix=".iris-deps-", dir=target) as raw:
        stage = Path(raw)
        try:
            result = subprocess.run(
                [cargo, "vendor", "--offline", "--locked", "--versioned-dirs",
                 "--manifest-path", target.resolve() / "Cargo.toml", "rust-vendor"],
                cwd=stage, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=120,
            )
        except (subprocess.TimeoutExpired, OSError) as error:
            raise Drift("tool", "cargo", "offline dependency export unavailable") from error
        require(result.returncode == 0 and read(target, "Cargo.lock") == lock,
                "Cargo.lock", "registry", "offline export failed, check lock and preloaded registry crates")
        config = tomllib.loads(result.stdout.decode())
        require(config == {"source": {"crates-io": {"replace-with": "vendored-sources"},
                                     "vendored-sources": {"directory": "rust-vendor"}}},
                "rust-vendor", "cargo", "unexpected dependency source configuration")
        verify_vendor(stage / "rust-vendor", lock)
        (target / ".cargo").mkdir()
        (stage / "rust-vendor").rename(target / "rust-vendor")
        with (target / ".cargo/config.toml").open("xb") as file:
            file.write(result.stdout.strip().replace(b"\r\n", b"\n") + b"\n\n[net]\noffline = true\n")


def write_rust_project(target: Path, artifacts: dict[str, bytes], *, root: Path, sources_dir: str, viewer: bool):
    """Use the same editable guest and lock for a standalone export and a full SDK handoff."""
    # Only run the maintained scaffold, never Python from the source or snapshot supplied by a caller.
    tools = runpy.run_path(str(ROOT / "scripts/iris-plugin.py"))
    if viewer:
        crate = tomllib.loads(read(root, VIEWER / "Cargo.toml").decode())["package"]
        manifest = tools["_render_cargo_toml"](crate["name"], crate["version"], "Selected resource viewer",
                                              sources_dir=sources_dir)
        manifest = manifest.replace("[package]\n", "[package]\npublish = false\n", 1)
    else:
        manifest = tools["_render_cargo_toml"]("iris-reference-test", "0.0.1", "Public SDK replay",
                                              sources_dir=sources_dir)
    (target / "Cargo.toml").write_bytes(manifest.encode())
    tools["_write_scaffold_lock"](target, root / SDK, sources_dir=sources_dir)
    source = target / "src"
    source.mkdir()
    destination = source
    if viewer:
        # Keep the editable project separate from the reference inputs.
        # Cargo picks up the original example's unit tests and the shared
        # SDK replay without adding any guest dependencies.
        for name in ("lib.rs", "tests.rs"):
            (source / name).write_bytes(read(root, VIEWER / "src" / name, size_limit=65536))
        (target / "plugin.json").write_bytes(artifacts[f"{CURRENT}/plugin.json"])
        (target / "README.md").write_bytes(read(root, "tools/cli/templates/viewer.md"))
        (target / "tests").mkdir()
        (target / "tests/reference.rs").write_bytes(b'#[path = "../reference/replay.rs"]\nmod replay;\n')
        destination = target / "reference"
        destination.mkdir()
    else:
        (source / "lib.rs").write_bytes(b"#[cfg(test)]\nmod replay;\n")
    write_reference(destination, artifacts)


def export(target: Path, artifacts: dict[str, bytes], *, consumer=False, viewer=False):
    """Always create a new destination. Never update the baseline in place."""
    target.mkdir()
    if consumer or viewer:
        tools = runpy.run_path(str(ROOT / "scripts/iris-plugin.py"))
        tools["_scaffold_sdk"](target, ROOT / SDK)
        write_rust_project(target, artifacts, root=ROOT, sources_dir="vendor", viewer=viewer)
    else:
        write_reference(target, artifacts)


def write_reference(destination: Path, artifacts: dict[str, bytes]):
    for name, data in artifacts.items():
        path = destination / name
        path.parent.mkdir(exist_ok=True)
        with path.open("xb") as file:
            file.write(data)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--snapshot", type=Path, help="compare another copy to the reviewed source")
    group.add_argument("--emit", type=Path, help="generate into a new directory for review")
    group.add_argument("--export-example", type=Path, help="create a new locked offline SDK test project")
    group.add_argument("--export-viewer", type=Path, help="create an editable offline Wasm viewer with SDK tests")
    group.add_argument("--export-learning", type=Path, metavar="DIR",
                       help="export both learning plugins and the SDK to a new or empty directory")
    parser.add_argument("--vendor-cargo", type=Path, metavar="ABSOLUTE_CARGO",
                        help="include locked registry sources from the offline cache in a viewer or example")
    args = parser.parse_args()
    try:
        artifacts = generate(ROOT) if args.emit else verify(ROOT, args.snapshot or ROOT / FIXTURES)
        target = args.emit or args.export_example or args.export_viewer
        if args.vendor_cargo:
            require(args.export_example or args.export_viewer, "tool", "cargo",
                    "use --vendor-cargo with --export-viewer or --export-example")
            check_cargo(args.vendor_cargo, target)
        if args.export_learning:
            export_learning(args.export_learning, artifacts)
        elif target:
            if target.exists() or target.is_symlink():
                raise FileExistsError
            with tempfile.TemporaryDirectory(dir=target.parent, prefix=".iris-export-") as temp:
                project = Path(temp) / "project"
                export(project, artifacts, consumer=args.export_example is not None, viewer=args.export_viewer is not None)
                if args.vendor_cargo:
                    vendor_dependencies(project, args.vendor_cargo)
                target.mkdir()
                for item in project.iterdir():
                    item.rename(target / item.name)
    except Drift as error:
        print(json.dumps({"ok": False, "diagnostics": [error.issue]}))
        return 1
    except (KeyError, TypeError, OSError, ValueError) as error:
        print(json.dumps({"ok": False, "diagnostics": [{"code": "IRIS-PLUGIN-003",
                          "field": "reference", "reason": type(error).__name__}]}))
        return 1
    scope = "viewer_project" if args.export_viewer else "generated" if args.emit else "reference_drift"
    print(json.dumps({"ok": True, "files": len(artifacts), "api_versions": [LEGACY, PLAYBACK, CURRENT],
                      "scope": "learning_projects" if args.export_learning else scope,
                      "consumer_created": bool(args.export_example or args.export_viewer or args.export_learning),
                      "registry_vendored": bool(args.vendor_cargo),
                      "runtime_tested": False}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
