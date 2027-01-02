#!/usr/bin/env python3
"""Iris protocol-2 plugin developer CLI: scaffold (`init`), validate (`check`),
package (`pack`), preview in an isolated profile (`preview`, optionally with `--watch`),
watch & auto-rebuild/reload (`watch`), and trigger devtools hot-reload (`reload` / `open`)
over `IRIS_CONTROL`.

`check` and `pack` run the canonical Rust validator (the same `iris-api` contracts the
host loader enforces). When it is disabled or unavailable the result is reported as
`UNVERIFIED`, never as a verified pass.

Zero third-party dependencies (Python 3.11+ standard library only).
"""
import argparse
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
import zipfile

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
ROOT = SCRIPT_DIR.parent

PROTOCOL_VERSION = 2
ABI_VERSION = 2
PLUGIN_API_VERSION = "0.0.10"
SDK_CRATE_VERSION = "0.0.10"
API_CRATE_VERSION = "0.0.10"
# None of the built-in templates uses the experimental viewer contract.
TEMPLATE_API_VERSION = "0.0.9"
SCAFFOLD_PINS = {"iris-api": API_CRATE_VERSION, "iris-plugin-sdk": SDK_CRATE_VERSION}
MESSAGE_LIMIT = 64 * 1024
WASM_LIMIT = 16 * 1024 * 1024
EXPANDED_LIMIT = 64 * 1024 * 1024
PACKAGE_LIMIT = 32 * 1024 * 1024
ENTRY_LIMIT = 1024
WASM_MAGIC = b"\x00asm\x01\x00\x00\x00"
ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)
PINNED_TOOLCHAIN = "1.100.0"
TEMPLATES = ("basic", "source", "theme", "workbench")
WASM_TEMPLATES = ("basic", "source")
VALIDATOR_EXAMPLE = "validate-manifest"
VERIFIED, REJECTED, UNVERIFIED = "VERIFIED", "REJECTED", "UNVERIFIED"

KNOWN_CAPABILITIES = frozenset({
    "read_state",
    "control_playback",
    "media_source",
    "url_resolver",
    "media_enhance",
    "annotations",
    "secrets",
    "notifications",
    "ui_sidebar",
    "ui_dock_panel",
    "ui_text_changes",
    "insert_video_frame", "read_subtitle_cue", "transcribe_audio",
    "read_media_audio", "read_local_files", "read_selected_resource",
    "ui_status",
    "ui_overlay",
    "ui_toolbar",
    "ui_modal",
    "ui_theme",
    "upload_selection",
    "net_http",
    "net_ws",
    "net_tcp",
    "read_chapters",
    "subtitle_translate",
})

_RESERVED_STEMS = frozenset({"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"})


def _is_windows_reserved_stem(stem: str) -> bool:
    upper = stem.upper()
    if upper in _RESERVED_STEMS:
        return True
    return len(upper) == 4 and upper[:3] in ("COM", "LPT") and upper[3].isdigit()


def validate_plugin_id(plugin_id: str, *, allow_official: bool = False) -> None:
    if not isinstance(plugin_id, str) or not plugin_id:
        raise ValueError("plugin id must be a non-empty string")
    if len(plugin_id) > 64 or not plugin_id.isascii():
        raise ValueError(f"invalid plugin id {plugin_id!r}: must be <= 64 ASCII characters")
    if not (plugin_id[0].isalnum() and plugin_id[-1].isalnum()):
        raise ValueError(f"invalid plugin id {plugin_id!r}: must start and end with ASCII alphanumeric")
    if ".." in plugin_id:
        raise ValueError(f"invalid plugin id {plugin_id!r}: must not contain '..'")
    if not all(ch.isalnum() or ch in "._-" for ch in plugin_id):
        raise ValueError(f"invalid plugin id {plugin_id!r}: allowed characters are [A-Za-z0-9._-]")
    if any(_is_windows_reserved_stem(seg) for seg in plugin_id.split(".")):
        raise ValueError(f"invalid plugin id {plugin_id!r}: contains Windows reserved device name")
    if not allow_official and plugin_id.lower().startswith("iris."):
        raise ValueError(f"plugin id {plugin_id!r} uses reserved official namespace 'iris.*'")


def validate_archive_path(name: str) -> None:
    if not name or len(name) > 240 or not name.isascii():
        raise ValueError(f"invalid archive path {name!r}")
    if "\\" in name or name.startswith("/"):
        raise ValueError(f"invalid archive path {name!r}")
    trimmed = name.rstrip("/")
    if not trimmed:
        raise ValueError(f"invalid archive path {name!r}")
    for part in trimmed.split("/"):
        stem = part.split(".", 1)[0]
        if (
            not part
            or part in (".", "..")
            or part.endswith(".")
            or not all(ch.isalnum() or ch in "._-" for ch in part)
            or _is_windows_reserved_stem(stem)
        ):
            raise ValueError(f"invalid archive path segment in {name!r}")
    if name != "plugin.json" and name != "plugin.wasm" and not name.startswith("assets/"):
        raise ValueError(f"unsupported archive entry path {name!r} (only plugin.json, plugin.wasm, assets/* allowed)")


# The standalone packager has no Rust toolchain requirement for themes. Its field
# sets are checked against the API structs by test_iris_plugin_cli.py.
MANIFEST_FIELDS = {
    "plugin": """id name version protocol abi api_version author description entry permissions network local_files
                 commands viewport_gestures sources source_provider theme url_patterns sensitive_keys subscribe_events
                 settings_command_id preset workbench locales subtitle_transfer component_slots dock_panels
                 auto_rules dependencies delivery_contracts viewer""",
    "viewer": "experiment extensions magic_hex",
    "network": "net_public net_hosts public_ports tcp_targets",
    "host_rule": "host schemes ports",
    "commands": "id title subtitle shortcut_hint context_menu",
    "sources": "id name subtitle icon badge supports_search requires_auth auth_command_id configurable removable",
    "source_provider": "label short_name add_command_id",
    "workbench": "view window icons fonts direction auxiliary",
    "workbench.window": "frame initial_size",
    "workbench.auxiliary": "id view initial_size",
    "locales": "default_locale files",
    "subtitle_transfer": "mode endpoints max_payload_bytes disclosure",
    "dock_panels": "id title default_edge speech",
    "component_slots": "id slot_kind view title",
    "auto_rules": "id title description controls default_enabled",
    "dependencies": "id github_spec min_version feature feature_en contract",
    "delivery_contracts": "id version",
}


def _has_declarative_contribution(manifest: dict) -> bool:
    """Mirror `Manifest::validate`: an entry-less package must contribute declarative UI."""
    return (any(manifest.get(key) is not None for key in ("theme", "preset", "workbench"))
            or bool(manifest.get("component_slots")))


# Keep the serialized Rust type beside each declarative field. The standalone
# packer needs only these tables, never the checkout or a Rust toolchain.
UI_FIELD_TYPES = {
    "theme": {
        **dict.fromkeys("""name window_bg panel hover selected line line_strong text text_muted text_dim
                           text_faint accent accent_text danger overlay scrim titlebar_bg dock_bg sidebar_bg
                           card_bg timeline_track timeline_buffer timeline_fill timeline_ab timeline_marker
                           ui_font mono_font""".split(), "String"),
        **dict.fromkeys("""titlebar_height dock_height row_height corner_radius
                           corner_radius_md corner_radius_sm""".split(), "f32"),
        "mode": "ThemeMode", "shell": "UiShellSpec", "icons": "BTreeMap<String, String>",
        "fonts": "BTreeMap<String, String>", "direction": "LayoutDirection",
    },
    "theme.shell": {"hide_dividers": "bool", "floating_dock_max_width": "f32", "dock_margin": "f32"},
    "preset": {
        "name": "String", "description": "String", "icon": "String", "open_source_id": "String",
        "layout": "PresetLayoutSpec", "playback": "PresetPlaybackSpec",
    },
    "preset.layout": {
        "theme": "PresetThemeSpec", "window_frame": "PresetWindowFrame", "dock_style": "PresetDockStyle",
        "fit_window_to_video": "bool", "directory_side": "PresetSide", "directory_width": "f32",
        "directory_open": "bool", "sidebar_mode": "SidebarTab", "always_on_top": "bool",
        "photo_filmstrip": "bool", "osd_anchor": "PresetOsdAnchor", "window_size": "[f32; 2]",
        "exclusive_sidebar": "bool",
    },
    "preset.playback": {
        "speed": "f64", "on_eof": "PresetOnEof", "seek_step": "f64", "sub_scale": "f64",
        "sub_pos": "i64", "sub_border_size": "f64", "sub_shadow_offset": "f64",
        "sub_back_opacity": "u8", "sub_ass_override": "PresetAssOverride",
        "deinterlace": "DeinterlaceMode", "audio_channels": "AudioChannelsMode",
        "audio_eq_preset": "AudioEqPreset", "volume_boost": "bool", "audio_pitch_correction": "bool",
        "aspect": "AspectMode", "photo_default": "PresetPhotoDefault", "single_click_pause": "bool",
    },
}
MANIFEST_FIELDS.update({section: " ".join(fields) for section, fields in UI_FIELD_TYPES.items()})
UI_NON_OPTIONAL = {"theme.icons", "theme.fonts", "preset.name"}
UI_ENUMS = {
    "ThemeMode": ("dark", "light"),
    "LayoutDirection": ("ltr", "rtl"),
    "PresetThemeSpec": ("self", "graphite", "oled", "studio", "glacier", "daylight", "paper"),
    "PresetWindowFrame": ("standard", "frameless"),
    "PresetDockStyle": ("standard", "floating"),
    "PresetSide": ("left", "right"),
    "SidebarTab": ("browse", "playlist"),
    "PresetOsdAnchor": ("top_center", "top_left", "top_right", "bottom_center"),
    "PresetOnEof": ("pause", "next", "repeat_all", "loop", "shuffle"),
    "PresetAssOverride": ("no", "scale", "force", "strip"),
    "DeinterlaceMode": ("auto", "yes", "no"),
    "AudioChannelsMode": ("auto_safe", "stereo", "mono"),
    "AudioEqPreset": ("flat", "voice", "bass_boost", "cinema", "late_night"),
    "AspectMode": ("original", "ratio16x9", "ratio4x3", "ratio21x9", "fill_crop"),
    "PresetPhotoDefault": ("fit", "actual"),
}


def _valid_ui_value(kind, value):
    if kind in UI_ENUMS:
        if kind == "PresetThemeSpec" and isinstance(value, str):
            value = value.strip()
        return value in UI_ENUMS[kind]
    if kind == "bool":
        return type(value) is bool
    if kind == "String":
        return isinstance(value, str)
    if kind == "BTreeMap<String, String>":
        return isinstance(value, dict) and all(isinstance(k, str) and isinstance(v, str) for k, v in value.items())
    if kind == "[f32; 2]":
        return isinstance(value, list) and len(value) == 2 and all(_valid_ui_value("f32", v) for v in value)
    # Python treats bool as an int. Serde accepts integer literals for floats,
    # but not booleans or floating-point literals for integer fields.
    if kind == "u8":
        return type(value) is int and 0 <= value <= 255
    if kind == "i64":
        return type(value) is int and -(2**63) <= value < 2**63
    if kind in ("f32", "f64"):
        return type(value) in (int, float) and abs(value) <= (3.4028235e38 if kind == "f32" else sys.float_info.max)
    raise ValueError(f"unsupported declarative type {kind}")


def _check_fields(value, section):
    if not isinstance(value, dict):
        raise ValueError(f"{section} must be an object")
    unknown = sorted(value.keys() - set(MANIFEST_FIELDS[section].split()))
    if unknown:
        raise ValueError(f"unknown {section} fields: {', '.join(unknown)}")
    if section not in UI_FIELD_TYPES:
        return
    if section == "preset" and "name" not in value:
        raise ValueError("missing preset.name")
    for key, item in value.items():
        path = f"{section}.{key}"
        if item is None and path not in UI_NON_OPTIONAL:
            continue
        if path in UI_FIELD_TYPES:
            _check_fields(item, path)
        elif not _valid_ui_value(UI_FIELD_TYPES[section][key], item):
            raise ValueError(f"invalid {path}")


def _validate_manifest_fields(manifest):
    _check_fields(manifest, "plugin")
    if "viewer" in manifest:
        _check_fields(manifest["viewer"], "viewer")
    for section in ("source_provider", "theme", "preset", "workbench", "locales", "subtitle_transfer"):
        if manifest.get(section) is not None:
            _check_fields(manifest[section], section)
    workbench = manifest.get("workbench") or {}
    if workbench.get("window") is not None:
        _check_fields(workbench["window"], "workbench.window")
    network = manifest.get("network", {})
    _check_fields(network, "network")
    for parent, key, section in ((manifest, "sources", "sources"), (manifest, "commands", "commands"),
                                 (network, "net_hosts", "host_rule"), (network, "tcp_targets", "host_rule"),
                                 (workbench, "auxiliary", "workbench.auxiliary"),
                                 (manifest, "dock_panels", "dock_panels"),
                                 (manifest, "component_slots", "component_slots"),
                                 (manifest, "dependencies", "dependencies"),
                                 (manifest, "delivery_contracts", "delivery_contracts"),
                                 (manifest, "auto_rules", "auto_rules")):
        values = parent.get(key, [])
        if not isinstance(values, list):
            raise ValueError(f"{key} must be a list")
        for value in values:
            _check_fields(value, section)
            if key == "dependencies" and "contract" in value:
                _check_fields(value["contract"], "delivery_contracts")
    if (manifest.get("dependencies") or manifest.get("delivery_contracts")) and not compatible_api("0.1.7", manifest["api_version"]):
        raise ValueError("dependencies and delivery_contracts require API 0.1.7")


def _unique_object(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError("duplicate field in plugin.json")
    return value


def _reject_json_constant(token: str):
    raise ValueError(f"non-standard JSON constant not allowed: {token}")


def _has_disallowed_single_line_char(text: str) -> bool:
    for ch in text:
        code = ord(ch)
        if (
            code < 0x20
            or code in (0x7F, 0x061C, 0x200E, 0x200F, 0x2028, 0x2029, 0xFEFF)
            or (0x80 <= code <= 0x9F)
            or (0x202A <= code <= 0x202E)
            or (0x2066 <= code <= 0x2069)
        ):
            return True
    return False


def _strict_version(raw):
    if not isinstance(raw, str) or len(raw) > 32 or not re.fullmatch(
            r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", raw):
        return None
    parts = tuple(map(int, raw.split(".")))
    return parts if max(parts) < 2**64 else None

def compatible_api(required, host=PLUGIN_API_VERSION):
    """Mirror iris_api::check_api_compatibility for standalone, Rust-free packaging."""
    def floor(api):
        major, minor, _ = api
        if major:
            return (major, 0, 0)
        if minor == 1:
            return (0, 0, 3)
        return (0, minor, 0) if minor else api

    plugin, current = _strict_version(required), _strict_version(host)
    if current and plugin and current[:2] == (0, 0) and current[2] >= 9:
        return (plugin == (0, 0, 3) or (0, 1, 0) <= plugin <= (0, 1, 8)
                or (0, 0, 9) <= plugin <= current)
    return bool(plugin and current and plugin <= current and floor(plugin) == floor(current))


def _validate_dependencies(manifest):
    deps, contracts = manifest.get("dependencies", []), manifest.get("delivery_contracts", [])
    if len(deps) > 8 or len(contracts) > 8:
        raise ValueError("at most eight dependencies and eight receiving contracts")

    def contract_key(contract):
        validate_plugin_id(contract.get("id"), allow_official=True)
        if type(contract.get("version")) is not int or not 1 <= contract["version"] <= 65535:
            raise ValueError("invalid contract version")
        return contract["id"].lower(), contract["version"]

    if len({contract_key(c) for c in contracts}) != len(contracts):
        raise ValueError("duplicate delivery contract")
    seen = {manifest["id"].lower()}
    for dep in deps:
        validate_plugin_id(dep.get("id"), allow_official=True)
        pid = dep["id"].lower()
        if pid in seen:
            raise ValueError("duplicate or self dependency")
        seen.add(pid)
        if "contract" in dep:
            contract_key(dep["contract"])
        if _strict_version(dep.get("min_version")) is None:
            raise ValueError("invalid dependency min_version")
        for label in [dep.get("feature")] + ([dep["feature_en"]] if "feature_en" in dep else []):
            if (not isinstance(label, str) or not label.strip() or len(label.encode()) > 120
                    or _has_disallowed_single_line_char(label)):
                raise ValueError("invalid dependency feature")
        if pid.startswith("iris."):
            if "github_spec" in dep:
                raise ValueError("built-in dependencies must omit github_spec")
        else:
            source = dep.get("github_spec")
            match = isinstance(source, str) and re.fullmatch(
                r"([A-Za-z0-9][A-Za-z0-9-]{0,38})/([A-Za-z0-9._-]{1,100})", source)
            if (not match or match[1].endswith("-") or "--" in match[1] or match[2] in (".", "..")
                    or match[2].lower().endswith(".git")):
                raise ValueError("dependency github_spec must be unpinned owner/repo")


def _validate_viewer(manifest, permissions):
    declared = "viewer" in manifest
    if declared != ("read_selected_resource" in permissions):
        raise ValueError("viewer and read_selected_resource must be declared together")
    if not declared:
        return
    if manifest.get("entry") != "plugin.wasm" or not compatible_api("0.0.10", manifest["api_version"]):
        raise ValueError("viewer requires a plugin.wasm entry and api_version supporting 0.0.10")
    viewer = manifest["viewer"]
    if type(viewer.get("experiment")) is not int or viewer["experiment"] != 1:
        raise ValueError("viewer.experiment must be the integer 1")
    extensions = viewer.get("extensions", [])
    if (not isinstance(extensions, list) or len(extensions) > 16
            or not all(isinstance(s, str) and re.fullmatch(r"[a-z0-9]{1,16}", s) for s in extensions)
            or len(set(extensions)) != len(extensions)):
        raise ValueError("viewer.extensions must contain at most 16 distinct [a-z0-9]{1,16} suffixes")
    magic = viewer.get("magic_hex")
    if magic is not None and (not isinstance(magic, str) or not re.fullmatch(r"(?:[a-f0-9]{2}){1,32}", magic)):
        raise ValueError("viewer.magic_hex must encode 1 to 32 bytes as lowercase hex pairs")
    if not extensions and magic is None:
        raise ValueError("viewer requires at least one extension or a magic_hex prefix")


def validate_manifest(manifest: dict, *, allow_official: bool = False) -> None:
    if not isinstance(manifest, dict):
        raise ValueError("plugin.json must be a JSON object")
    if (type(manifest.get("protocol")) is not int or manifest["protocol"] != PROTOCOL_VERSION
            or type(manifest.get("abi")) is not int or manifest["abi"] != ABI_VERSION):
        raise ValueError(f"manifest must declare protocol={PROTOCOL_VERSION} and abi={ABI_VERSION}")
    if not compatible_api(manifest.get("api_version")):
        raise ValueError(f"manifest must declare api_version compatible with {PLUGIN_API_VERSION}")
    _validate_manifest_fields(manifest)
    subscribed = manifest.get("subscribe_events", [])
    permissions = manifest.get("permissions", [])
    if (not isinstance(subscribed, list) or len(subscribed) > 64
            or not all(isinstance(s, str) for s in subscribed) or len(set(subscribed)) != len(subscribed)):
        raise ValueError("invalid subscribe_events")
    for event in subscribed:
        try:
            validate_plugin_id(event, allow_official=True)
        except ValueError as exc:
            raise ValueError("invalid subscribe_events") from exc
    if "content" in subscribed and (not compatible_api("0.1.3", manifest["api_version"])
            or not manifest.get("entry") or not isinstance(permissions, list)
            or not any(p in permissions for p in ("ui_sidebar", "ui_modal"))):
        raise ValueError("content requires API 0.1.3, Wasm and a panel or modal permission")
    if isinstance(permissions, list) and "upload_selection" in permissions and (
            "content" not in subscribed or "net_http" not in permissions):
        raise ValueError("upload_selection requires content and net_http")
    validate_plugin_id(manifest.get("id", ""), allow_official=allow_official)
    _validate_dependencies(manifest)
    name = manifest.get("name")
    if not isinstance(name, str) or not name.strip() or len(name.encode("utf-8")) > 256:
        raise ValueError("manifest 'name' must be a non-empty string (<= 256 UTF-8 bytes)")
    if _has_disallowed_single_line_char(name):
        raise ValueError("manifest 'name' must be a single line without control or bidi characters")
    version = manifest.get("version")
    if not isinstance(version, str) or not version.strip() or len(version.encode("utf-8")) > 64:
        raise ValueError("manifest 'version' must be a non-empty string (<= 64 UTF-8 bytes)")
    if _has_disallowed_single_line_char(version):
        raise ValueError("manifest 'version' must not contain control or bidi characters")
    if any(ch in version for ch in "/\\:"):
        raise ValueError("manifest 'version' contains an invalid filename character")
    entry = manifest.get("entry")
    if entry is not None and entry != "plugin.wasm":
        raise ValueError(f"manifest 'entry' must be null or 'plugin.wasm', got {entry!r}")
    if not isinstance(permissions, list) or not all(isinstance(p, str) for p in permissions):
        raise ValueError("manifest 'permissions' must be a list of capability strings")
    if len(set(permissions)) != len(permissions):
        raise ValueError("manifest 'permissions' contains duplicate entries")
    unknown = sorted(set(permissions) - KNOWN_CAPABILITIES)
    if unknown:
        raise ValueError(f"manifest declares unknown permissions: {unknown}")
    _validate_viewer(manifest, permissions)
    if entry is None and not _has_declarative_contribution(manifest):
        raise ValueError(
            "declarative manifest (entry: null) must define 'theme', 'preset', 'workbench', or 'component_slots'"
        )

    gestures = manifest.get("viewport_gestures", {})
    if not isinstance(gestures, dict):
        raise ValueError("invalid viewport_gestures")
    if gestures:
        commands = [c.get("id") for c in manifest.get("commands", []) if isinstance(c, dict)]
        if (not compatible_api("0.1.6", manifest["api_version"]) or not manifest.get("entry")
                or not {"media_source", "control_playback"}.issubset(permissions)
                or gestures.keys() - {"swipe_up", "swipe_down", "swipe_left", "swipe_right", "double_click"}
                or any(not isinstance(v, str) or v not in commands for v in gestures.values())):
            raise ValueError("invalid viewport_gestures bindings")
    panels = manifest.get("dock_panels", [])
    events = manifest.get("subscribe_events", [])
    if not isinstance(events, list) or not all(isinstance(e, str) for e in events):
        raise ValueError("invalid subscribe_events")
    dock = "ui_dock_panel" in permissions
    text = "text_area" in events
    media_notes = set(permissions) & {"insert_video_frame", "read_subtitle_cue", "transcribe_audio"}
    if ("transcribe_audio" in permissions) != any(panel.get("speech") is not None for panel in panels):
        raise ValueError("speech requires transcribe_audio")
    if media_notes and (not dock or not text or "read_state" not in permissions
                        or set(permissions) & {"net_http", "net_tcp", "net_ws"}):
        raise ValueError("invalid media note permissions")
    if (dock != bool(panels) or dock != ("dock_panel" in events) or len(panels) > 4
            or ("ui_text_changes" in permissions and not text)
            or (text and not dock and "ui_sidebar" not in permissions)
            or ((dock or text) and (not entry or not compatible_api("0.1.4", manifest["api_version"])))):
        raise ValueError("invalid panel permissions, subscriptions, entry or API version")
    if "read_media_audio" in permissions and (
            not entry or "read_state" not in permissions
            or not compatible_api("0.1.5", manifest["api_version"])):
        raise ValueError("read_media_audio requires API 0.1.5, a Wasm entry and read_state")
    files = manifest.get("local_files", [])
    if not isinstance(files, list) or not all(isinstance(path, str) for path in files):
        raise ValueError("local_files must be a list of strings")
    if (("read_local_files" in permissions) != bool(files)
            or (files and (not entry or not compatible_api("0.1.5", manifest["api_version"])))):
        raise ValueError("read_local_files requires API 0.1.5, a Wasm entry and local_files")
    if len(files) > 8 or len(set(files)) != len(files) or not all(
            len(path.encode()) <= 256 and path.startswith("~/")
            and all(part and part[-1] not in ". " and not set(part) & set('\\:*?"<>|~')
                    and not _has_disallowed_single_line_char(part) for part in path[2:].split("/"))
            for path in files):
        raise ValueError("invalid local_files")
    seen = set()
    for panel in panels:
        key, title = panel.get("id"), panel.get("title")
        if (service := panel.get("speech")) is not None:
            if (not isinstance(service, dict) or set(service) != {"endpoint", "model"}
                    or not isinstance(service["endpoint"], str) or len(service["endpoint"]) > 240
                    or not re.fullmatch(r"(?:http://127\.0\.0\.1:\d+|https://[\w.-]+\.[\w.-]+(?::\d+)?)(?:/[\w.-]+)+", service["endpoint"], re.ASCII)
                    or not isinstance(service["model"], str) or not re.fullmatch(r"[\w.-]{1,80}", service["model"], re.ASCII)):
                raise ValueError("invalid speech endpoint or model")
            scheme, rest = service["endpoint"].split("://", 1)
            authority, path = rest.split("/", 1)
            host, _, port = authority.partition(":")
            if (any(part in {".", ".."} for part in path.split("/"))
                    or any(not part or "_" in part for part in host.split("."))
                    or (port and not (1024 if scheme == "http" else 1) <= int(port) <= 65535)):
                raise ValueError("invalid speech destination")
        validate_plugin_id(key, allow_official=True)
        if (key in seen or not isinstance(title, str) or not title.strip()
                or len(title.encode()) > 128 or _has_disallowed_single_line_char(title)
                or panel.get("default_edge", "right") not in ("left", "right", "top", "bottom")):
            raise ValueError("invalid dock panel")
        seen.add(key)

    def _validate_font_map(fonts: object, label: str) -> None:
        if not isinstance(fonts, dict):
            raise ValueError(f"{label} must be an object mapping font slots to asset paths")
        if len(fonts) > 2:
            raise ValueError(f"{label} allows at most 2 slots ('ui', 'mono')")
        for slot, asset_path in fonts.items():
            if slot not in ("ui", "mono"):
                raise ValueError(f"{label} slot {slot!r} must be 'ui' or 'mono'")
            if not isinstance(asset_path, str):
                raise ValueError(f"{label}.{slot} must be a string path")
            validate_archive_path(asset_path)
            lower = asset_path.lower()
            if not lower.startswith("assets/") or not (lower.endswith(".ttf") or lower.endswith(".otf")):
                raise ValueError(f"{label}.{slot} must point to a bundled assets/*.ttf or assets/*.otf file")

    theme = manifest.get("theme")
    if isinstance(theme, dict):
        for font_field in ("ui_font", "mono_font"):
            val = theme.get(font_field)
            if isinstance(val, str) and val.strip().lower().startswith("irf-"):
                raise ValueError(f"theme.{font_field} uses reserved scoped font prefix 'irf-'")
        theme_fonts = theme.get("fonts") or {}
        if theme_fonts:
            _validate_font_map(theme_fonts, "theme.fonts")
        if (theme_fonts or theme.get("direction") is not None) and not compatible_api("0.1.5", manifest["api_version"]):
            raise ValueError("theme.fonts and theme.direction require api_version >= 0.1.5")

    workbench = manifest.get("workbench")
    if isinstance(workbench, dict):
        wb_fonts = workbench.get("fonts") or {}
        if wb_fonts:
            _validate_font_map(wb_fonts, "workbench.fonts")
        wb_dir = workbench.get("direction")
        if wb_dir is not None and wb_dir not in ("ltr", "rtl"):
            raise ValueError("workbench.direction must be 'ltr' or 'rtl'")
        if (wb_fonts or wb_dir is not None) and not compatible_api("0.1.5", manifest["api_version"]):
            raise ValueError("workbench.fonts and workbench.direction require api_version >= 0.1.5")


def canonical_manifest_bytes(manifest: dict) -> bytes:
    data = (json.dumps(manifest, ensure_ascii=False, allow_nan=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    if len(data) > MESSAGE_LIMIT:
        raise ValueError(f"plugin.json exceeds MESSAGE_LIMIT ({MESSAGE_LIMIT} bytes)")
    return data


def crate_name_from_id(plugin_id: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", plugin_id.lower()).strip("-")
    if not slug or not slug[0].isalpha():
        slug = f"iris-plugin-{slug or 'custom'}"
    return slug


def _toml_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace('"', '\\"')


def _rust_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace('"', '\\"')


def _scaffold_sdk(target: Path, sdk_path: Path | None) -> None:
    """Make the guest buildable from its own checkout, including on a clean CI runner."""
    _copy_sdk_sources(target, sdk_path or ROOT / "crates/iris-plugin-sdk")


def _copy_sdk_sources(target: Path, sdk: Path) -> None:
    """Include the canonical validator with the same API sources used for the guest."""
    crates = {"iris-plugin-sdk": sdk, "iris-api": sdk.parent / "iris-api"}
    files = {}
    for name, src in crates.items():
        manifest = src / "Cargo.toml"
        if not manifest.is_file() or not (src / "src/lib.rs").is_file():
            raise ValueError(f"missing {name} source; pass --sdk-path /path/to/iris/crates/iris-plugin-sdk")
        package = tomllib.loads(manifest.read_text(encoding="utf-8")).get("package", {})
        if (package.get("name"), package.get("version")) != (name, SCAFFOLD_PINS[name]):
            raise ValueError(f"expected {name} {SCAFFOLD_PINS[name]} at {src}")
        # Never copy build artifacts or local config.
        for path in (manifest, src / "README.md", *(src / "src").rglob("*.rs")):
            files[Path(name) / path.relative_to(src)] = path
    example = sdk / "examples" / VALIDATOR_EXAMPLE
    for path in (example.with_suffix(".rs"), *example.glob("*.rs")):
        files[Path("iris-plugin-sdk") / path.relative_to(sdk)] = path
    files[Path("LICENSE-MIT")] = sdk.parent.parent / "LICENSE-MIT"

    vendor = target / "vendor"
    if vendor.is_symlink():
        raise ValueError("vendor must not be a symlink")
    for relative, src in files.items():
        dest = vendor / relative
        if (src.is_symlink() or not src.is_file() or dest.is_symlink()
                or dest.resolve() != vendor.resolve() / relative):
            raise ValueError(f"invalid SDK file: {relative}")
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dest)


def _write_scaffold_lock(build: Path, sdk: Path, *, sources_dir: str = "vendor") -> None:
    """Reuse the standalone guest's registry pins without invoking Rust during init."""
    fixture = sdk / "tests/fixtures/rust/Cargo.lock"
    header, *entries = fixture.read_text(encoding="utf-8").split("[[package]]")
    packages = {}
    for entry in entries:
        pkg = tomllib.loads(entry)
        if "source" in pkg:
            packages[(pkg["name"], pkg["version"])] = entry.strip()
    # The generated workspace also includes both vendored crates, so Cargo
    # resolves their dev dependencies, unlike the standalone guest fixture.
    manifests = [build / "Cargo.toml", *(build / sources_dir / name / "Cargo.toml" for name in SCAFFOLD_PINS)]
    for manifest in manifests:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        if "package" in data:
            name, version = data["package"]["name"], data["package"]["version"]
            deps = sorted(set(data.get("dependencies", {})) | set(data.get("dev-dependencies", {})))
            packages[name, version] = (f'name = "{name}"\nversion = "{version}"\ndependencies = [\n'
                                       + "".join(f' "{dep}",\n' for dep in deps) + "]")
    lock = header + "\n\n".join("[[package]]\n" + packages[key] for key in sorted(packages)) + "\n"
    (build / "Cargo.lock").write_text(lock, encoding="utf-8", newline="\n")


def _scaffold_config_validator(target: Path, sdk_path: Path | None) -> None:
    """Keep native validation tools confined to CI for declarative projects."""
    sdk = sdk_path or ROOT / "crates/iris-plugin-sdk"
    if sdk_path is None and not sdk.is_dir():
        print("warning: no SDK snapshot for CI validation. Local packaging remains available. "
              "Generate the template with --sdk-path to enable verified releases.", file=sys.stderr)
        return
    build = target / ".github/validator"
    _copy_sdk_sources(build, sdk)
    (build / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["vendor/iris-api", "vendor/iris-plugin-sdk"]\nresolver = "2"\n'
        '\n[workspace.package]\nedition = "2024"\nrust-version = "1.100"\nlicense = "MIT"\n'
        '\n[workspace.lints.rust]\nunsafe_op_in_unsafe_fn = "deny"\n',
        encoding="utf-8", newline="\n",
    )
    (build / "rust-toolchain.toml").write_text(
        f'[toolchain]\nchannel = "{PINNED_TOOLCHAIN}"\nprofile = "minimal"\n', encoding="utf-8", newline="\n"
    )
    _write_scaffold_lock(build, sdk)


def _render_cargo_toml(crate_name: str, version: str, description: str, *, sources_dir: str = "vendor") -> str:
    return f"""[workspace]
resolver = "2"
default-members = ["."]

[workspace.package]
edition = "2024"
rust-version = "1.100"
license = "MIT"

[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "deny"

[package]
name = "{_toml_escape(crate_name)}"
version = "{_toml_escape(version)}"
edition.workspace = true
rust-version.workspace = true
description = "{_toml_escape(description)}"

[lints]
workspace = true

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
iris-plugin-sdk = {{ path = "{_toml_escape(sources_dir)}/iris-plugin-sdk" }}

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
strip = "symbols"
"""


def _render_basic_lib_rs(plugin_id: str, name: str) -> str:
    title = _rust_escape(name)
    pid = _rust_escape(plugin_id)
    return f"""//! Iris protocol-2 basic plugin (`{pid}`): per-window status badge and command.

use iris_plugin_sdk::{{
    api::v2::{{ErrorCode, HostCommand, HostEvent}},
    client::Host,
    serde_json::Value,
    ui::{{StatusBadgeBuilder, toast}},
    window::WindowMap,
}};

#[derive(Default)]
struct WindowState {{
    clicks: u64,
}}

#[derive(Default)]
pub struct Plugin {{
    windows: WindowMap<WindowState>,
}}

impl Plugin {{
    pub fn on_event<H: Host>(
        &mut self,
        _host: &mut H,
        event: HostEvent<Value>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {{
        match event {{
            HostEvent::WindowClosed {{ window }} => {{
                self.windows.remove(window);
                Ok(Vec::new())
            }}
            HostEvent::Shutdown => {{
                self.windows.clear();
                Ok(Vec::new())
            }}
            HostEvent::Window {{
                window,
                generation,
                body,
            }} => Ok(self
                .windows
                .route(
                    window,
                    generation,
                    |state, _old, _new| state.clicks = 0,
                    |state| match *body {{
                        HostEvent::WindowOpened {{ .. }} | HostEvent::MediaOpened {{ .. }} => {{
                            vec![render_badge(state.clicks)]
                        }}
                        HostEvent::Command {{ id, .. }} | HostEvent::Action {{ id, .. }}
                            if id == "ping" =>
                        {{
                            state.clicks = state.clicks.saturating_add(1);
                            vec![
                                render_badge(state.clicks),
                                toast(format!("{title}: 已触发 {{}} 次", state.clicks)),
                            ]
                        }}
                        _ => Vec::new(),
                    }},
                )
                .unwrap_or_default()),
            _ => Ok(Vec::new()),
        }}
    }}
}}

fn render_badge(clicks: u64) -> HostCommand {{
    StatusBadgeBuilder::new("status", format!("{title} · {{clicks}}"))
        .tooltip("点击触发示例命令")
        .action("ping")
        .into_command()
}}

iris_plugin_sdk::export_typed_plugin!(Plugin, |plugin, event| {{
    let mut host = iris_plugin_sdk::client::WasmHost;
    plugin.on_event(&mut host, event)
}});

#[cfg(test)]
mod tests {{
    use super::Plugin;
    use iris_plugin_sdk::{{
        api::v2::{{Generation, HostCommand, HostEvent, Id}},
        testing::{{MockHost, scoped_event}},
    }};

    #[test]
    fn command_increments_badge_and_resets_on_generation_change() {{
        let mut plugin = Plugin::default();
        let mut host = MockHost::default();
        let gen0 = Generation::default();
        let gen1 = Generation {{
            media: Id(1),
            ..gen0
        }};

        let ping = HostEvent::Command {{
            id: "ping".into(),
            snapshot: None,
        }};
        let cmds = plugin
            .on_event(&mut host, scoped_event(1, gen0, ping.clone()))
            .unwrap();
        assert_eq!(cmds.len(), 2);
        assert!(matches!(&cmds[0], HostCommand::SetStatuses {{ badges }} if badges.len() == 1));
        assert!(matches!(cmds[1], HostCommand::ShowToast {{ .. }}));

        let cmds = plugin
            .on_event(&mut host, scoped_event(1, gen1, ping))
            .unwrap();
        match &cmds[0] {{
            HostCommand::SetStatuses {{ badges }} if badges.len() == 1 => {{
                assert!(badges[0].text.ends_with("1"));
            }}
            other => panic!("unexpected command: {{other:?}}"),
        }}

        assert!(
            plugin
                .on_event(&mut host, HostEvent::WindowClosed {{ window: Id(1) }})
                .unwrap()
                .is_empty()
        );
    }}
}}
"""


def _render_source_lib_rs(plugin_id: str, name: str) -> str:
    title = _rust_escape(name)
    pid = _rust_escape(plugin_id)
    return f"""//! Iris protocol-2 media source plugin (`{pid}`): virtual PCM source using SDK builders.

use iris_plugin_sdk::{{
    api::{{
        SourceEntryKind, SourceErrorKind,
        v2::{{ErrorCode, HostCommand, HostEvent, Id, stream::StreamContext}},
    }},
    client::Host,
    serde_json::Value,
    source::{{PageBuilder, SourceEntryBuilder, StreamBuilder, source_error}},
}};

pub const SAMPLE_SIZE: usize = 44 + 8000 * 2;
const ENTRY_ID: &str = "demo-tone";
const ENTRY_TITLE: &str = "示例音频（1 秒）";

fn wav_header() -> [u8; 44] {{
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&((SAMPLE_SIZE - 8) as u32).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&1u16.to_le_bytes());
    header[24..28].copy_from_slice(&8000u32.to_le_bytes());
    header[28..32].copy_from_slice(&16000u32.to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&((SAMPLE_SIZE - 44) as u32).to_le_bytes());
    header
}}

pub fn read_sample(offset: usize, len: usize) -> Option<Vec<u8>> {{
    if offset > SAMPLE_SIZE || len == 0 || len > iris_plugin_sdk::api::v2::CHUNK_LIMIT {{
        return None;
    }}
    let end = SAMPLE_SIZE.min(offset.saturating_add(len));
    let mut out = Vec::with_capacity(end - offset);
    if offset < 44 {{
        let header = wav_header();
        out.extend_from_slice(&header[offset..end.min(44)]);
    }}
    for i in offset.max(44)..end {{
        let n = (i - 44) / 2;
        let sample: i16 = if n % 20 < 10 {{ 800 }} else {{ -800 }};
        out.push(sample.to_le_bytes()[(i - 44) % 2]);
    }}
    Some(out)
}}

#[derive(Default)]
pub struct SourcePlugin;

impl SourcePlugin {{
    pub fn on_event<H: Host>(
        &mut self,
        host: &mut H,
        event: HostEvent<Value>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {{
        match event {{
            HostEvent::Window {{ body, .. }} => self.on_event(host, *body),
            HostEvent::SourceBrowse {{
                request_id,
                source_id,
                folder_id,
                query,
                ..
            }} => {{
                let matches = query
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(|q| q.is_empty() || ENTRY_TITLE.contains(q));
                let mut page = PageBuilder::new(source_id, "{title}").folder_id(folder_id);
                if matches {{
                    let entry = SourceEntryBuilder::media(ENTRY_ID, ENTRY_TITLE, SourceEntryKind::Audio)
                        .size(SAMPLE_SIZE as u64)
                        .duration(1.0)
                        .build();
                    let _ = page.try_push(entry)?;
                }}
                Ok(vec![page.into_command(request_id)])
            }}
            HostEvent::SourceResolve {{
                request_id,
                source_id,
                entry_id,
                ..
            }} => {{
                if source_id != "main" || entry_id != ENTRY_ID {{
                    return Ok(vec![source_error(
                        request_id,
                        "未找到请求的媒体条目",
                        SourceErrorKind::NotFound,
                        None,
                    )]);
                }}
                let context_blob = host.scoped_blob(b"source-v1")?.transfer();
                let cmd = StreamBuilder::random_access(
                    ENTRY_ID,
                    Some(SAMPLE_SIZE as u64),
                    StreamContext {{
                        version: Id(1),
                        blob: context_blob,
                        origin_grants: Vec::new(),
                        transports: Vec::new(),
                        expires_unix_ms: None,
                    }},
                )
                .source_entry(source_id, entry_id)
                .title(ENTRY_TITLE)
                .kind(SourceEntryKind::Audio)
                .into_command(request_id);
                Ok(vec![cmd])
            }}
            HostEvent::StreamInit {{ context_blob, .. }} => {{
                let _ = host.take_blob(context_blob)?;
                Ok(Vec::new())
            }}
            HostEvent::StreamRead {{
                request_id,
                resource_id,
                offset,
                len,
                ..
            }} => {{
                if resource_id != ENTRY_ID {{
                    host.fail_stream(request_id, ErrorCode::Denied)?;
                    return Ok(Vec::new());
                }}
                let Ok(start) = usize::try_from(offset.0) else {{
                    host.fail_stream(request_id, ErrorCode::RangeInvalid)?;
                    return Ok(Vec::new());
                }};
                match read_sample(start, len as usize) {{
                    Some(bytes) => {{
                        let eof = start + bytes.len() == SAMPLE_SIZE;
                        host.reply_stream(request_id, &bytes, eof)?;
                    }}
                    None => host.fail_stream(request_id, ErrorCode::RangeInvalid)?,
                }}
                Ok(Vec::new())
            }}
            _ => Ok(Vec::new()),
        }}
    }}
}}

iris_plugin_sdk::export_typed_plugin!(SourcePlugin, |plugin, event| {{
    let mut host = iris_plugin_sdk::client::WasmHost;
    plugin.on_event(&mut host, event)
}});

#[cfg(test)]
mod tests {{
    use super::{{ENTRY_ID, SAMPLE_SIZE, SourcePlugin, read_sample}};
    use iris_plugin_sdk::{{
        api::v2::{{Generation, HostCommand, HostEvent, Id}},
        testing::{{MockHost, scoped_event}},
    }};
    use std::collections::BTreeMap;

    #[test]
    fn browse_resolve_and_stream_sample_work() {{
        let mut plugin = SourcePlugin;
        let mut host = MockHost::default();
        let gen0 = Generation::default();

        let browse = HostEvent::SourceBrowse {{
            request_id: Id(1),
            source_id: "main".into(),
            folder_id: None,
            page: None,
            query: None,
            filters: BTreeMap::new(),
        }};
        let cmds = plugin
            .on_event(&mut host, scoped_event(1, gen0, browse))
            .unwrap();
        match cmds.as_slice() {{
            [HostCommand::ProvideSourcePage {{ page, .. }}] => {{
                assert_eq!(page.entries.len(), 1);
                assert_eq!(page.entries[0].id, ENTRY_ID);
            }}
            other => panic!("unexpected browse commands: {{other:?}}"),
        }}

        let resolve = HostEvent::SourceResolve {{
            request_id: Id(2),
            source_id: "main".into(),
            folder_id: None,
            entry_id: ENTRY_ID.into(),
            variant: None,
        }};
        let cmds = plugin
            .on_event(&mut host, scoped_event(1, gen0, resolve))
            .unwrap();
        assert!(matches!(
            cmds.as_slice(),
            [HostCommand::ResolveStream {{ request_id: Id(2), .. }}]
        ));
        assert_eq!(host.blobs.len(), 1);

        let full = read_sample(0, SAMPLE_SIZE).unwrap();
        assert_eq!(&full[..4], b"RIFF");
        assert_eq!(full.len(), SAMPLE_SIZE);
    }}
}}
"""


def _render_release_workflow(plugin_id: str, wasm: bool) -> str:
    workspace = "." if wasm else ".github/validator"
    build = f"""      - name: Install Rust toolchain
        run: |
          rustup toolchain install {PINNED_TOOLCHAIN} --profile minimal
          rustup default {PINNED_TOOLCHAIN}
          rustup target add wasm32-unknown-unknown
""" if wasm else ""
    tests = """      - name: Run unit tests
        run: cargo test --offline --locked
""" if wasm else ""
    return f"""name: Release Iris Plugin

on:
  pull_request:
  push:
    tags:
      - "v0.0.*"
  workflow_dispatch:
    inputs:
      publish_release:
        description: Publish the verified package for the selected v0.0.x tag
        type: boolean
        default: false

permissions:
  contents: read

jobs:
  package:
    runs-on: ubuntu-24.04
    outputs:
      sha256: ${{{{ steps.verify.outputs.sha256 }}}}
    steps:
      - name: Require a release tag before packaging for publication
        if: github.event_name == 'workflow_dispatch' && inputs.publish_release
        shell: bash
        run: |
          if [[ "$GITHUB_REF_TYPE" != tag || ! "$GITHUB_REF_NAME" =~ ^v0[.]0[.](0|[1-9][0-9]*)$ ]]; then
            echo "::error::Select a v0.0.x tag to publish, or clear publish_release to verify only."
            exit 1
          fi
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262
        with:
          persist-credentials: false
{build}      - name: Prepare locked dependencies
        working-directory: {workspace}
        run: cargo fetch --locked
{tests}      - name: Build standalone SDK validator
        working-directory: {workspace}
        run: cargo build --offline --locked -p iris-plugin-sdk --example {VALIDATOR_EXAMPLE} --target-dir "$RUNNER_TEMP/validator"
      - name: Validate and package deterministic .irisplugin and SHA256SUMS
        id: verify
        shell: bash
        run: |
          set -euo pipefail
          export IRIS_PLUGIN_VALIDATOR="$RUNNER_TEMP/validator/debug/examples/{VALIDATOR_EXAMPLE}"
          out="$RUNNER_TEMP/candidate"
          mkdir "$out"
          python3 -B .github/iris-plugin.py pack . --release --require-verified --out "$out"
          archives=("$out"/{plugin_id}-v*.irisplugin)
          [[ ${{#archives[@]}} == 1 ]]
          archive="${{archives[0]}}"
          python3 -B .github/iris-plugin.py check "$archive" --require-verified
          cd "$out"
          sha256sum -c SHA256SUMS
          echo "sha256=$(sha256sum "$archive" | cut -d' ' -f1)" >> "$GITHUB_OUTPUT"
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02
        with:
          name: verified-plugin
          path: ${{{{ runner.temp }}}}/candidate/
          if-no-files-found: error

  publish:
    needs: package
    if: github.event_name == 'workflow_dispatch' && inputs.publish_release && github.ref_type == 'tag'
    runs-on: ubuntu-24.04
    permissions:
      contents: write
    steps:
      - uses: actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093
        with:
          name: verified-plugin
      - name: Verify tag and publish only the approved bytes
        shell: bash
        env:
          EXPECTED: ${{{{ needs.package.outputs.sha256 }}}}
          GH_TOKEN: ${{{{ github.token }}}}
        run: |
          set -euo pipefail
          [[ "$GITHUB_REF_NAME" =~ ^v0[.]0[.](0|[1-9][0-9]*)$ ]]
          archive="{plugin_id}-$GITHUB_REF_NAME.irisplugin"
          printf '%s  %s\\n' "$EXPECTED" "$archive" | cmp - SHA256SUMS
          sha256sum -c SHA256SUMS
          gh release create "$GITHUB_REF_NAME" "$archive" SHA256SUMS --repo "$GITHUB_REPOSITORY" --verify-tag
"""


def _json_text(value) -> str:
    return json.dumps(value, ensure_ascii=False, indent=2) + "\n"


def _workbench_template(args: argparse.Namespace) -> tuple[dict, dict[str, str]]:
    """Pure declarative workbench scaffold: no Wasm, no Rust toolchain."""
    manifest = {
        "id": args.id,
        "name": args.name,
        "version": args.version,
        "api_version": TEMPLATE_API_VERSION,
        "protocol": PROTOCOL_VERSION,
        "abi": ABI_VERSION,
        "author": args.author,
        "description": f"{args.name} — Iris 声明式工作台插件。",
        "entry": None,
        "permissions": [],
        "workbench": {
            "view": "assets/player.json",
            "window": {"frame": "standard", "initial_size": [640, 400]},
            "icons": {"play": "assets/play.svg"},
            "auxiliary": [],
        },
        "locales": {
            "default_locale": "en",
            "files": {"en": "assets/locales/en.json", "zh-Hans": "assets/locales/zh-Hans.json"},
        },
    }
    view = {
        "kind": "flow",
        "id": "layout",
        "direction": "column",
        "background": "#101318",
        "children": [
            {"kind": "viewport", "id": "screen"},
            {
                "kind": "flow",
                "id": "controls",
                "direction": "row",
                "compact_below": 480.0,
                "gap": 8.0,
                "padding": 10.0,
                "children": [
                    {"kind": "button", "id": "transport", "action": "toggle_playback", "icon": "play",
                     "label": {"message_key": "player.play"}},
                    {"kind": "range", "id": "seek", "bind": "playback.position", "action": "seek_absolute",
                     "step": 5.0, "shape": {"kind": "bar", "width": 320.0, "height": 6.0, "radius": 3.0},
                     "hit_width": 20.0, "track": "dim", "fill": "accent",
                     "label": {"message_key": "player.seek"}},
                    {"kind": "text", "id": "clock", "bind": "playback.position", "format": "time",
                     "foreground": "muted"},
                    {"kind": "button", "id": "fullscreen", "action": "toggle_fullscreen",
                     "label": {"message_key": "player.fullscreen"}},
                ],
            },
        ],
    }
    files = {
        "assets/player.json": _json_text(view),
        "assets/play.svg": ('<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" '
                            'fill="currentColor"><polygon points="7 4 20 12 7 20 7 4"/></svg>\n'),
        "assets/locales/en.json": _json_text({"messages": {
            "player.fullscreen": "Fullscreen", "player.play": "Play / Pause", "player.seek": "Seek"}}),
        "assets/locales/zh-Hans.json": _json_text({"messages": {
            "player.fullscreen": "全屏", "player.play": "播放 / 暂停", "player.seek": "定位"}}),
    }
    return manifest, files


def cmd_init(args: argparse.Namespace) -> Path:
    validate_plugin_id(args.id)
    if not args.name.strip() or len(args.name.encode("utf-8")) > 256 or any(ord(c) < 32 for c in args.name):
        raise ValueError("--name must be a non-empty single-line string (<= 256 UTF-8 bytes)")
    if not _strict_version(args.version) or not args.version.startswith("0.0."):
        raise ValueError("new projects require a 0.0.x version")

    target = Path(args.dir)
    if target.exists() and any(target.iterdir()) and not args.force:
        raise FileExistsError(f"target directory {target} is not empty (pass --force to overwrite)")
    target.mkdir(parents=True, exist_ok=True)

    if args.template in WASM_TEMPLATES:
        _scaffold_sdk(target, args.sdk_path)
    else:
        _scaffold_config_validator(target, args.sdk_path)
    workflow_dir = target / ".github/workflows"
    workflow_dir.mkdir(parents=True, exist_ok=True)
    # Pin the same offline CLI that generated the project for its release workflow.
    shutil.copyfile(Path(__file__), workflow_dir.parent / "iris-plugin.py")
    (workflow_dir / "release.yml").write_text(
        _render_release_workflow(args.id, args.template in WASM_TEMPLATES), encoding="utf-8", newline="\n"
    )

    if args.template == "workbench":
        manifest, files = _workbench_template(args)
        validate_manifest(manifest)
        (target / "plugin.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
        )
        for rel, content in files.items():
            path = target / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8", newline="\n")
        (target / ".gitignore").write_text("/dist\n", encoding="utf-8", newline="\n")
        return target

    if args.template == "theme":
        manifest = {
            "id": args.id,
            "name": args.name,
            "version": args.version,
            "api_version": TEMPLATE_API_VERSION,
            "protocol": PROTOCOL_VERSION,
            "abi": ABI_VERSION,
            "author": args.author,
            "description": f"{args.name} — Iris 声明式主题插件。",
            "entry": None,
            "permissions": ["ui_theme"],
            "theme": {
                "name": args.name,
                "mode": "dark",
                "window_bg": "#15171C",
                "panel": "#1E222B",
                "accent": "#5AA9FF",
                "danger": "#F87171",
                "text": "#EEF2F8",
                "dock_bg": "#1B1F27EB",
                "timeline_fill": "#5AA9FF",
                "timeline_ab": "#EEF2F8",
                "corner_radius": 10.0,
            },
        }
        validate_manifest(manifest)
        (target / "plugin.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
        )
        (target / ".gitignore").write_text("/dist\n", encoding="utf-8", newline="\n")
        return target

    crate_name = crate_name_from_id(args.id)
    (target / "src").mkdir(parents=True, exist_ok=True)

    if args.template == "basic":
        manifest = {
            "id": args.id,
            "name": args.name,
            "version": args.version,
            "api_version": TEMPLATE_API_VERSION,
            "protocol": PROTOCOL_VERSION,
            "abi": ABI_VERSION,
            "author": args.author,
            "description": f"{args.name} — Iris Wasm 基础插件模板。",
            "entry": "plugin.wasm",
            "permissions": ["read_state", "ui_status", "notifications"],
            "commands": [
                {
                    "id": "ping",
                    "title": f"{args.name}：触发示例命令",
                    "context_menu": True,
                }
            ],
        }
        lib_rs = _render_basic_lib_rs(args.id, args.name)
    elif args.template == "source":
        manifest = {
            "id": args.id,
            "name": args.name,
            "version": args.version,
            "api_version": TEMPLATE_API_VERSION,
            "protocol": PROTOCOL_VERSION,
            "abi": ABI_VERSION,
            "author": args.author,
            "description": f"{args.name} — Iris Wasm 虚拟数据源插件模板。",
            "entry": "plugin.wasm",
            "permissions": ["media_source"],
            "sources": [
                {
                    "id": "main",
                    "name": args.name,
                    "supports_search": True,
                }
            ],
        }
        lib_rs = _render_source_lib_rs(args.id, args.name)
    else:
        raise ValueError(f"unknown template: {args.template}")

    validate_manifest(manifest)
    (target / "plugin.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    (target / "Cargo.toml").write_text(
        _render_cargo_toml(crate_name, args.version, manifest["description"]),
        encoding="utf-8",
        newline="\n",
    )
    (target / "rust-toolchain.toml").write_text(
        f'[toolchain]\nchannel = "{PINNED_TOOLCHAIN}"\ntargets = ["wasm32-unknown-unknown"]\n',
        encoding="utf-8",
        newline="\n",
    )
    _write_scaffold_lock(target, args.sdk_path or ROOT / "crates/iris-plugin-sdk")
    (target / "src/lib.rs").write_text(lib_rs, encoding="utf-8", newline="\n")
    (target / ".gitignore").write_text("/target\n/dist\n", encoding="utf-8", newline="\n")
    return target


def _collect_assets(plugin_dir: Path, seen_lower: set[str], total_bytes: int, entry_count: int) -> tuple[dict[str, bytes], int, int]:
    assets_dir = plugin_dir / "assets"
    if not assets_dir.exists() and not assets_dir.is_symlink():
        return {}, total_bytes, entry_count
    if assets_dir.is_symlink():
        raise ValueError("assets/ must not be a symlink")
    if not assets_dir.is_dir():
        raise ValueError("assets must be a directory")
    entry_count += 1
    if entry_count > ENTRY_LIMIT:
        raise ValueError(f"package entry count exceeds ENTRY_LIMIT ({ENTRY_LIMIT})")
    if "assets" in seen_lower:
        raise ValueError("case-insensitive duplicate archive entry: 'assets'")
    seen_lower.add("assets")

    collected: dict[str, bytes] = {}

    def walk(current: Path, rel_prefix: str, depth: int) -> None:
        nonlocal total_bytes, entry_count
        if depth > 16:
            raise ValueError("assets/ nesting depth exceeds limit (16)")
        with os.scandir(current) as it:
            entries = sorted(it, key=lambda e: e.name)
        for entry in entries:
            entry_count += 1
            if entry_count > ENTRY_LIMIT:
                raise ValueError(f"package entry count exceeds ENTRY_LIMIT ({ENTRY_LIMIT})")
            rel = f"{rel_prefix}/{entry.name}"
            validate_archive_path(rel)
            folded = rel.lower()
            if folded in seen_lower:
                raise ValueError(f"case-insensitive duplicate archive entry: {rel!r}")
            seen_lower.add(folded)
            entry_path = Path(entry.path)
            if entry.is_symlink():
                raise ValueError(f"symlink rejected in package assets: {rel!r}")
            if entry.is_dir(follow_symlinks=False):
                walk(entry_path, rel, depth + 1)
            elif entry.is_file(follow_symlinks=False):
                data = entry_path.read_bytes()
                total_bytes += len(data)
                if total_bytes > EXPANDED_LIMIT:
                    raise ValueError(f"expanded package size exceeds EXPANDED_LIMIT ({EXPANDED_LIMIT} bytes)")
                collected[rel] = data
            else:
                raise ValueError(f"unsupported filesystem object in assets: {rel!r}")

    walk(assets_dir, "assets", 1)
    return collected, total_bytes, entry_count


def _cargo_lib_name(plugin_dir: Path) -> str:
    cargo_toml = plugin_dir / "Cargo.toml"
    if cargo_toml.is_symlink() or not cargo_toml.is_file():
        raise FileNotFoundError(f"missing Cargo.toml in {plugin_dir}")
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    lib_name = data.get("lib", {}).get("name")
    if isinstance(lib_name, str) and lib_name.strip():
        return lib_name.strip().replace("-", "_")
    pkg_name = data.get("package", {}).get("name")
    if not isinstance(pkg_name, str) or not pkg_name.strip():
        raise ValueError(f"{cargo_toml} missing [package].name")
    return pkg_name.strip().replace("-", "_")


def _resolve_cargo_target_dir(plugin_dir: Path) -> Path:
    env_target = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_target:
        p = Path(env_target)
        return p if p.is_absolute() else (plugin_dir / p)
    return plugin_dir / "target"


def _build_or_find_wasm(plugin_dir: Path, *, release: bool, no_build: bool) -> bytes:
    profile_dir = "release" if release else "debug"
    direct_wasm = plugin_dir / "plugin.wasm"
    if no_build:
        if direct_wasm.is_symlink():
            raise ValueError("plugin.wasm must not be a symlink")
        if direct_wasm.is_file():
            return direct_wasm.read_bytes()
        lib_name = _cargo_lib_name(plugin_dir)
        candidate = _resolve_cargo_target_dir(plugin_dir) / "wasm32-unknown-unknown" / profile_dir / f"{lib_name}.wasm"
        if candidate.is_symlink():
            raise ValueError(f"{candidate} must not be a symlink")
        if not candidate.is_file():
            raise FileNotFoundError(f"built Wasm not found at {direct_wasm} or {candidate}")
        return candidate.read_bytes()

    lib_name = _cargo_lib_name(plugin_dir)
    # Cargo selects the workspace lock. Keep the artifact path stable for workspace members.
    target = _resolve_cargo_target_dir(plugin_dir).absolute()
    cmd = ["cargo", "build", "--offline", "--locked", "--target", "wasm32-unknown-unknown",
           "--target-dir", str(target)]
    if release:
        cmd.append("--release")
    subprocess.run(cmd, cwd=plugin_dir, check=True, env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))
    candidate = target / "wasm32-unknown-unknown" / profile_dir / f"{lib_name}.wasm"
    if candidate.is_symlink() or not candidate.is_file():
        raise FileNotFoundError(f"expected compiled Wasm at {candidate}")
    return candidate.read_bytes()


def _check_prefix_collisions(names: list[str]) -> None:
    folded = {name.lower() for name in names}
    for name in names:
        parent = name
        while "/" in parent:
            parent = parent.rsplit("/", 1)[0]
            if parent.lower() in folded:
                raise ValueError(f"file/directory prefix collision for {name!r}")


def _write_sha256sums(out_dir: Path, archive_name: str, archive_sha256: str) -> Path:
    sums_path = out_dir / "SHA256SUMS"
    entries: dict[str, str] = {}
    if sums_path.is_file():
        for raw_line in sums_path.read_text(encoding="utf-8").splitlines():
            line = raw_line.strip()
            if not line:
                continue
            parts = line.split(None, 1)
            if len(parts) == 2 and len(parts[0]) == 64:
                entries[parts[1].lstrip("*")] = parts[0]
    entries[archive_name] = archive_sha256
    text = "".join(f"{entries[name]}  {name}\n" for name in sorted(entries))
    sums_path.write_text(text, encoding="utf-8", newline="\n")
    return sums_path


def _stage_dev_dir(dev_dir: Path, parts: dict[str, bytes]) -> None:
    if dev_dir.is_symlink():
        raise ValueError(f"dev-dir {dev_dir} must not be a symlink")
    if dev_dir.exists():
        shutil.rmtree(dev_dir)
    dev_dir.mkdir(parents=True, exist_ok=True)
    for rel, data in sorted(parts.items()):
        dest = dev_dir / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)


def _read_manifest(plugin_dir: Path, *, allow_official: bool) -> dict:
    manifest_path = plugin_dir / "plugin.json"
    if manifest_path.is_symlink():
        raise ValueError("plugin.json must not be a symlink")
    if not manifest_path.is_file():
        raise FileNotFoundError(f"missing plugin.json in {plugin_dir}")
    raw_manifest = manifest_path.read_bytes()
    if len(raw_manifest) > MESSAGE_LIMIT:
        raise ValueError(f"plugin.json exceeds MESSAGE_LIMIT ({MESSAGE_LIMIT} bytes)")
    manifest = json.loads(
        raw_manifest.decode("utf-8"),
        object_pairs_hook=_unique_object,
        parse_constant=_reject_json_constant,
    )
    try:
        validate_manifest(manifest, allow_official=allow_official)
    except ValueError as err:
        raise ValueError(f"plugin.json: {err}") from err
    return manifest


def collect_package_parts(plugin_dir: Path, *, release: bool, no_build: bool,
                          allow_official: bool = False) -> tuple[dict, dict[str, bytes]]:
    """Validate the manifest locally and gather the exact archive contents."""
    if plugin_dir.is_symlink():
        raise ValueError(f"plugin directory {plugin_dir} must not be a symlink")
    if not plugin_dir.is_dir():
        raise FileNotFoundError(f"plugin directory not found: {plugin_dir}")
    manifest = _read_manifest(plugin_dir, allow_official=allow_official)

    manifest_bytes = canonical_manifest_bytes(manifest)
    parts: dict[str, bytes] = {"plugin.json": manifest_bytes}
    seen_lower = {"plugin.json"}
    total_bytes = len(manifest_bytes)
    entry_count = 1

    if manifest.get("entry") == "plugin.wasm":
        wasm_bytes = _build_or_find_wasm(plugin_dir, release=release, no_build=no_build)
        if not wasm_bytes.startswith(WASM_MAGIC):
            raise ValueError("plugin.wasm does not start with valid Wasm v1 magic header")
        if len(wasm_bytes) > WASM_LIMIT:
            raise ValueError(f"plugin.wasm exceeds WASM_LIMIT ({WASM_LIMIT} bytes)")
        total_bytes += len(wasm_bytes)
        if total_bytes > EXPANDED_LIMIT:
            raise ValueError(f"expanded package exceeds EXPANDED_LIMIT ({EXPANDED_LIMIT} bytes)")
        parts["plugin.wasm"] = wasm_bytes
        seen_lower.add("plugin.wasm")
        entry_count += 1
    else:
        stray_wasm = plugin_dir / "plugin.wasm"
        if stray_wasm.exists() or stray_wasm.is_symlink():
            raise ValueError("declarative plugin (entry: null) must not contain plugin.wasm")

    assets, total_bytes, entry_count = _collect_assets(plugin_dir, seen_lower, total_bytes, entry_count)
    parts.update(assets)
    _check_prefix_collisions(list(parts))
    return manifest, parts


def _write_tree(dest: Path, parts: dict[str, bytes]) -> None:
    for rel, data in sorted(parts.items()):
        path = dest / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


def _write_archive(archive_path: Path, parts: dict[str, bytes]) -> None:
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, data in sorted(parts.items()):
            info = zipfile.ZipInfo(name, ZIP_EPOCH)
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            archive.writestr(info, data)


def extract_archive_safely(archive: Path, dest: Path) -> dict[str, bytes]:
    """Extract an `.irisplugin` into `dest` after enforcing the host's path/size/entry rules."""
    if archive.is_symlink() or not archive.is_file():
        raise ValueError(f"{archive} must be a regular .irisplugin file")
    if archive.stat().st_size > PACKAGE_LIMIT:
        raise ValueError(f"archive exceeds PACKAGE_LIMIT ({PACKAGE_LIMIT} bytes)")
    parts: dict[str, bytes] = {}
    seen_lower: set[str] = set()
    total = 0
    try:
        zf = zipfile.ZipFile(archive)
    except zipfile.BadZipFile as err:
        raise ValueError(f"{archive} is not a valid ZIP archive: {err}") from err
    with zf:
        infos = zf.infolist()
        if len(infos) > ENTRY_LIMIT:
            raise ValueError(f"archive entry count exceeds ENTRY_LIMIT ({ENTRY_LIMIT})")
        for info in infos:
            name = info.filename
            validate_archive_path(name)
            if info.flag_bits & 0x1:
                raise ValueError(f"encrypted archive entry rejected: {name!r}")
            normalized = name.rstrip("/").lower()
            if normalized in seen_lower:
                raise ValueError(f"case-insensitive duplicate archive entry: {name!r}")
            seen_lower.add(normalized)
            if info.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                raise ValueError(f"unsupported compression for {name!r}")
            file_type = stat.S_IFMT(info.external_attr >> 16)
            if file_type == stat.S_IFLNK:
                raise ValueError(f"symlink rejected in archive: {name!r}")
            if file_type not in (0, stat.S_IFREG, stat.S_IFDIR):
                raise ValueError(
                    f"unsupported unix file mode (0o{file_type:o}) rejected in archive: {name!r}"
                )
            if info.is_dir():
                if info.file_size != 0:
                    raise ValueError(f"directory entry must have zero size: {name!r}")
                with zf.open(info) as handle:
                    if handle.read(1):
                        raise ValueError(f"directory entry must have zero size: {name!r}")
                continue
            if file_type == stat.S_IFDIR:
                raise ValueError(f"directory unix mode on non-directory entry: {name!r}")
            per_file_limit = (
                MESSAGE_LIMIT if name == "plugin.json"
                else (WASM_LIMIT if name == "plugin.wasm" else EXPANDED_LIMIT)
            )
            if info.file_size > per_file_limit:
                raise ValueError(f"archive entry exceeds size limit ({per_file_limit} bytes): {name!r}")
            total += info.file_size
            if total > EXPANDED_LIMIT:
                raise ValueError(f"expanded package size exceeds EXPANDED_LIMIT ({EXPANDED_LIMIT} bytes)")
            with zf.open(info) as handle:
                data = handle.read(info.file_size + 1)
            if len(data) != info.file_size:
                raise ValueError(f"archive entry size mismatch: {name!r}")
            parts[name] = data
    if "plugin.json" not in parts:
        raise ValueError("archive is missing plugin.json")
    if "plugin.wasm" in parts and not parts["plugin.wasm"].startswith(WASM_MAGIC):
        raise ValueError("plugin.wasm does not start with valid Wasm v1 magic header")
    _check_prefix_collisions(list(parts))
    _write_tree(dest, parts)
    return parts


class Validation:
    """Outcome of canonical validation: VERIFIED, REJECTED, or UNVERIFIED (never a silent pass)."""

    def __init__(self, status: str, validator: str | None, report: dict | None, reason: str | None):
        self.status = status
        self.validator = validator
        self.report = report
        self.reason = reason

    def as_dict(self) -> dict:
        return {"validation": self.status, "validator": self.validator, "reason": self.reason,
                "report": self.report}


def format_diagnostics(report: dict | None) -> str:
    lines = []
    for diag in (report or {}).get("diagnostics", []):
        where = diag.get("file") or "<package>"
        if diag.get("object_id"):
            where += f" [{diag['object_id']}]"
        if diag.get("field"):
            where += f" {diag['field']}"
        lines.append(f"  {where}: {diag.get('reason', '')} (hint: {diag.get('hint', '')})")
    return "\n".join(lines) or "  (no diagnostics reported)"


_CHECKOUT_VALIDATOR: dict[str, Path] = {}


def _build_checkout_validator() -> tuple[Path | None, str | None]:
    """Build the in-tree `iris-plugin-sdk` validator example once per process."""
    if "exe" in _CHECKOUT_VALIDATOR:
        return _CHECKOUT_VALIDATOR["exe"], None
    source = ROOT / "crates/iris-plugin-sdk/examples" / f"{VALIDATOR_EXAMPLE}.rs"
    if not source.is_file():
        return None, ("no canonical validator: not inside an Iris checkout "
                      "(pass --validator, --iris-bin, or set IRIS_PLUGIN_VALIDATOR)")
    cargo = shutil.which("cargo")
    if cargo is None:
        return None, "no canonical validator: cargo is not on PATH"
    proc = subprocess.run(
        [cargo, "build", "--locked", "--offline", "--quiet", "-p", "iris-plugin-sdk", "--example",
         VALIDATOR_EXAMPLE, "--message-format=json-render-diagnostics"],
        cwd=ROOT, capture_output=True, text=True, env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"),
    )
    if proc.returncode:
        tail = proc.stderr.strip().splitlines()
        detail = tail[-1] if tail else f"exit {proc.returncode}"
        return None, (f"offline validator build failed: {detail}. If dependencies are missing, "
                      "run scripts/check-project.py --prepare or pass --validator")
    for line in proc.stdout.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if (message.get("reason") == "compiler-artifact"
                and message.get("target", {}).get("name") == VALIDATOR_EXAMPLE
                and message.get("executable")):
            exe = Path(message["executable"])
            _CHECKOUT_VALIDATOR["exe"] = exe
            return exe, None
    return None, "cargo did not report the validator executable"


def _resolve_validator(
    args: argparse.Namespace, *, allow_iris_bin: bool = True
) -> tuple[str | None, list[str] | None, str | None]:
    """Return (kind, argv, unavailable_reason); kind is `validator` or `iris`."""
    if getattr(args, "no_verify", False):
        return None, None, "canonical validation disabled by --no-verify"
    explicit = getattr(args, "validator", None)
    use_iris_bin = allow_iris_bin and getattr(args, "subcommand", None) != "preview"
    iris_bin = getattr(args, "iris_bin", None) if use_iris_bin else None
    env_validator = os.environ.get("IRIS_PLUGIN_VALIDATOR", "").strip()
    for kind, raw in (("validator", explicit), ("iris", iris_bin), ("validator", env_validator or None)):
        if raw:
            path = Path(raw)
            if not path.is_file():
                raise FileNotFoundError(f"canonical validator not found: {path}")
            return kind, [str(path)], None
    exe, reason = _build_checkout_validator()
    if exe is None:
        return None, None, reason
    return "validator", [str(exe)], None


def run_canonical_validation(
    stage_dir: Path, args: argparse.Namespace, *, allow_iris_bin: bool = True
) -> Validation:
    kind, argv, reason = _resolve_validator(args, allow_iris_bin=allow_iris_bin)
    if kind is None or argv is None:
        return Validation(UNVERIFIED, None, None, reason)
    with tempfile.TemporaryDirectory(prefix="iris-plugin-check-") as tmp:
        if kind == "iris":
            archive = Path(tmp) / "package.irisplugin"
            tree = {p.relative_to(stage_dir).as_posix(): p.read_bytes()
                    for p in sorted(stage_dir.rglob("*")) if p.is_file()}
            _write_archive(archive, tree)
            command = [*argv, "--check-plugin-archive"]
            if getattr(args, "allow_official", False):
                command.append("--allow-official")
            command.append(str(archive))
        else:
            command = [*argv, "--dir", str(stage_dir)]
            if getattr(args, "allow_official", False):
                command.append("--allow-official")
        proc = subprocess.run(command, capture_output=True, text=True, encoding="utf-8")
    report = None
    if proc.returncode in (0, 1):
        try:
            report = json.loads(proc.stdout)
        except json.JSONDecodeError:
            report = None
    if not isinstance(report, dict) or not isinstance(report.get("ok"), bool) \
            or report["ok"] != (proc.returncode == 0):
        tail = (proc.stderr or proc.stdout).strip()[-400:]
        raise RuntimeError(f"canonical validator {argv[0]} failed (exit {proc.returncode}): {tail}")
    return Validation(VERIFIED if report["ok"] else REJECTED, argv[0], report, None)


def validate_parts(
    parts: dict[str, bytes], args: argparse.Namespace, *, allow_iris_bin: bool = True
) -> Validation:
    with tempfile.TemporaryDirectory(prefix="iris-plugin-stage-") as tmp:
        stage = Path(tmp) / "plugin"
        _write_tree(stage, parts)
        return run_canonical_validation(stage, args, allow_iris_bin=allow_iris_bin)


def _enforce_validation(validation: Validation, args: argparse.Namespace, subject: str) -> None:
    if validation.status == REJECTED:
        raise ValueError(f"canonical validation rejected {subject}:\n{format_diagnostics(validation.report)}")
    if validation.status == UNVERIFIED:
        if getattr(args, "require_verified", False):
            raise ValueError(f"IRIS-RELEASE-001: {UNVERIFIED}: {validation.reason} (--require-verified)")
        print(f"warning: {UNVERIFIED}: {validation.reason}", file=sys.stderr)


def _viewer_details(manifest):
    return {"experimental": True, "viewer": manifest["viewer"]} if "viewer" in manifest else {}


def cmd_check(args: argparse.Namespace) -> tuple[dict, int]:
    target = Path(args.path)
    if target.is_file() or target.suffix == ".irisplugin":
        with tempfile.TemporaryDirectory(prefix="iris-plugin-extract-") as tmp:
            dest = Path(tmp) / "plugin"
            extract_archive_safely(target, dest)
            # Preserve structured rejection diagnostics when a manifest fails
            # both the SDK/host and the standalone manifest checks.
            validation = run_canonical_validation(dest, args)
            if validation.status == REJECTED:
                report = validation.report or {}
                identity = report.get("plugin") or {}
                manifest = {"id": report.get("plugin_id", identity.get("id")),
                            "version": report.get("version", identity.get("version"))}
            else:
                manifest = _read_manifest(dest, allow_official=args.allow_official)
                if (manifest.get("entry") == "plugin.wasm") != (dest / "plugin.wasm").is_file():
                    raise ValueError("plugin.json entry does not match plugin.wasm in the archive")
    else:
        manifest, parts = collect_package_parts(target, release=not args.debug, no_build=args.no_build,
                                                allow_official=args.allow_official)
        validation = validate_parts(parts, args)
    result = {"id": manifest["id"], "version": manifest["version"], "path": str(target),
              **validation.as_dict(), **_viewer_details(manifest)}
    if validation.status == VERIFIED:
        return result, 0
    if validation.status == REJECTED:
        print(f"error: canonical validation rejected {target}:\n{format_diagnostics(validation.report)}",
              file=sys.stderr)
        return result, 1
    label = "error: IRIS-RELEASE-001" if args.require_verified else "warning"
    print(f"{label}: {UNVERIFIED}: {validation.reason}", file=sys.stderr)
    return result, 1 if args.require_verified else 0


def cmd_pack(args: argparse.Namespace) -> dict:
    plugin_dir = Path(args.dir)
    manifest, parts = collect_package_parts(plugin_dir, release=not args.debug, no_build=args.no_build)
    validation = validate_parts(parts, args)
    _enforce_validation(validation, args, str(plugin_dir))

    out_dir = Path(args.out) if args.out is not None else (plugin_dir / "dist")
    out_dir.mkdir(parents=True, exist_ok=True)
    archive_name = f"{manifest['id']}-v{manifest['version']}.irisplugin"
    archive_path = out_dir / archive_name
    _write_archive(archive_path, parts)

    archive_bytes = archive_path.read_bytes()
    if len(archive_bytes) > PACKAGE_LIMIT:
        archive_path.unlink(missing_ok=True)
        raise ValueError(f"archive exceeds PACKAGE_LIMIT ({PACKAGE_LIMIT} bytes)")

    archive_sha256 = hashlib.sha256(archive_bytes).hexdigest()
    sums_path = _write_sha256sums(out_dir, archive_name, archive_sha256)

    if args.dev_dir is not None:
        _stage_dev_dir(Path(args.dev_dir), parts)

    return {
        "id": manifest["id"],
        "version": manifest["version"],
        "archive": str(archive_path),
        "sha256": archive_sha256,
        "sha256sums": str(sums_path),
        "entries": sorted(parts),
        "validation": validation.status,
        "validator": validation.validator,
        **_viewer_details(manifest),
    }


PREVIEW_MARKER = ".iris-preview-profile"


def _resolve_iris_bin(explicit: Path | None) -> Path | None:
    raw = str(explicit) if explicit is not None else os.environ.get("IRIS_BIN", "").strip()
    if raw:
        return Path(raw)
    for profile in ("debug", "release"):
        candidate = ROOT / "target" / profile / ("iris.exe" if os.name == "nt" else "iris")
        if candidate.is_file():
            return candidate
    return None


def _prepare_preview_profile(requested: Path | None) -> Path:
    """Create (or reuse a previous preview's) disposable profile; never adopt a real profile."""
    if requested is None:
        profile = Path(tempfile.mkdtemp(prefix="iris-preview-"))
    else:
        profile = requested
        if profile.is_symlink():
            raise ValueError(f"preview profile {profile} must not be a symlink")
        if profile.exists() and any(profile.iterdir()) and not (profile / PREVIEW_MARKER).is_file():
            raise ValueError(f"refusing to use non-empty directory {profile} as a preview profile "
                             f"(no {PREVIEW_MARKER} marker); pass an empty or new directory")
        if profile.exists():
            shutil.rmtree(profile)
        profile.mkdir(parents=True)
    (profile / PREVIEW_MARKER).write_text("iris-plugin preview profile\n", encoding="utf-8")
    return profile.resolve()


def preview_environment(profile: Path, *, base_env: dict[str, str] | None = None) -> dict[str, str]:
    """Environment for an isolated Iris: every IRIS_* variable from the daily shell is dropped."""
    source = os.environ if base_env is None else base_env
    env = {k: v for k, v in source.items() if not k.upper().startswith("IRIS_")}
    control = (f"\\\\.\\pipe\\iris-preview-{secrets.token_hex(8)}" if os.name == "nt"
               else str(profile / "control.sock"))
    env.update({
        "IRIS_SETTINGS": str(profile / "settings.conf"),
        "IRIS_PLUGINS_V2": str(profile / "plugins-v2"),
        "IRIS_TEST_VAULT": str(profile / "test-vault.json"),
        "IRIS_CONTROL": control,
    })
    return env


def _stop_preview_process(proc: subprocess.Popen, *, terminate_timeout: float = 5.0) -> None:
    """Ensure a launched preview child process is terminated and reaped without leaking orphans."""
    if proc.poll() is None:
        try:
            proc.terminate()
        except OSError:
            pass
        try:
            proc.wait(timeout=terminate_timeout)
        except subprocess.TimeoutExpired:
            try:
                proc.kill()
            except OSError:
                pass
            try:
                proc.wait(timeout=terminate_timeout)
            except subprocess.TimeoutExpired:
                pass
    else:
        try:
            proc.wait(timeout=0)
        except (OSError, subprocess.TimeoutExpired):
            pass


def cmd_preview(args: argparse.Namespace) -> dict:
    plugin_dir = Path(args.dir)
    manifest, parts = collect_package_parts(plugin_dir, release=not args.debug, no_build=args.no_build)
    validation = validate_parts(parts, args, allow_iris_bin=False)
    _enforce_validation(validation, args, str(plugin_dir))

    profile = _prepare_preview_profile(args.profile_dir)
    cleanup_profile = args.profile_dir is None and not args.keep_profile
    proc: subprocess.Popen | None = None
    try:
        settings = ["plugin_developer_mode = true"]
        if not args.online:
            settings.append("auto_update = off")
        (profile / "settings.conf").write_text("\n".join(settings) + "\n", encoding="utf-8", newline="\n")
        (profile / "plugins-v2").mkdir(exist_ok=True)
        dev_dir = profile / "dev" / manifest["id"]
        _stage_dev_dir(dev_dir, parts)

        env = preview_environment(profile)
        iris_bin = _resolve_iris_bin(args.iris_bin)
        watch_enabled = bool(getattr(args, "watch", False))
        plan = {
            "id": manifest["id"],
            "profile": str(profile),
            "dev_dir": str(dev_dir),
            "offline": not args.online,
            "watch": watch_enabled,
            "env": {k: v for k, v in env.items() if k.startswith("IRIS_")},
            "command": [str(iris_bin)] if iris_bin is not None else None,
            "control_command": f"plugin_dev_open {dev_dir}",
            "validation": validation.status,
            "launched": False,
        }
        if args.dry_run:
            cleanup_profile = False
            return plan
        if iris_bin is None or not iris_bin.is_file():
            raise FileNotFoundError("Iris binary not found: pass --iris-bin or set IRIS_BIN "
                                    "(a devtools build is required for IRIS_CONTROL)")
        proc = subprocess.Popen([str(iris_bin)], env=env)
        deadline = time.monotonic() + args.timeout
        while True:
            try:
                _send_control_command(plan["control_command"], env["IRIS_CONTROL"], timeout=2.0)
                break
            except (OSError, RuntimeError, TimeoutError) as err:
                if proc.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(f"Iris preview did not accept the dev plugin: {err}") from err
                time.sleep(0.25)
        plan["launched"] = True
        if watch_enabled:
            interval = float(getattr(args, "interval", DEFAULT_WATCH_INTERVAL))
            debounce = float(getattr(args, "debounce", DEFAULT_WATCH_DEBOUNCE))
            watch_args = argparse.Namespace(
                dir=plugin_dir,
                plugin_id=manifest["id"],
                out=None,
                dev_dir=dev_dir,
                debug=args.debug,
                no_build=args.no_build,
                no_reload=False,
                control=env["IRIS_CONTROL"],
                timeout=args.timeout,
                interval=interval,
                debounce=debounce,
                once=False,
                skip_initial=True,
                validator=args.validator,
                iris_bin=None,
                no_verify=args.no_verify,
                require_verified=args.require_verified,
            )
            plan["watch_reloads"] = _watch_loop(
                plugin_dir,
                watch_args,
                control_endpoint=env["IRIS_CONTROL"],
                should_stop=lambda: proc.poll() is not None,
                allow_iris_bin=False,
                write_archive=False,
            )
        plan["exit_code"] = proc.wait()
        return plan
    finally:
        if proc is not None:
            _stop_preview_process(proc)
        if cleanup_profile:
            shutil.rmtree(profile, ignore_errors=True)


DEFAULT_WATCH_INTERVAL = 0.25
DEFAULT_WATCH_DEBOUNCE = 0.35
WATCH_IGNORE_DIRS = frozenset({
    "target",
    "dist",
    ".git",
    ".github",
    "__pycache__",
    "node_modules",
    "vendor",
})


def _is_ignored_watch_file(name: str) -> bool:
    return (
        name.startswith(".#")
        or name.endswith("~")
        or name.endswith(".swp")
        or name.endswith(".swo")
        or name.endswith(".tmp")
    )


def snapshot_plugin_tree(plugin_dir: Path) -> dict[str, tuple[int, int]]:
    """Capture `(mtime_ns, size)` for plugin manifest, Rust sources, and assets."""
    snap: dict[str, tuple[int, int]] = {}
    if not plugin_dir.is_dir():
        return snap
    for top_file in ("plugin.json", "Cargo.toml", "Cargo.lock", "plugin.wasm"):
        p = plugin_dir / top_file
        try:
            if not p.is_symlink() and p.is_file():
                st = p.stat()
                snap[top_file] = (st.st_mtime_ns, st.st_size)
        except OSError:
            continue
    for sub in ("src", "assets"):
        root = plugin_dir / sub
        if root.is_symlink() or not root.is_dir():
            continue
        stack: list[tuple[Path, str, int]] = [(root, sub, 0)]
        while stack:
            current, prefix, depth = stack.pop()
            if depth > 16:
                continue
            try:
                with os.scandir(current) as it:
                    entries = sorted(it, key=lambda e: e.name)
            except OSError:
                continue
            for entry in entries:
                if entry.is_symlink():
                    continue
                name = entry.name
                if entry.is_dir(follow_symlinks=False):
                    if name in WATCH_IGNORE_DIRS or name.startswith("."):
                        continue
                    stack.append((Path(entry.path), f"{prefix}/{name}", depth + 1))
                elif entry.is_file(follow_symlinks=False):
                    if _is_ignored_watch_file(name):
                        continue
                    try:
                        st = entry.stat(follow_symlinks=False)
                        snap[f"{prefix}/{name}"] = (st.st_mtime_ns, st.st_size)
                    except OSError:
                        continue
    return snap


class WatchDebouncer:
    """Coalesce rapid filesystem edits until the tree stays quiet for `debounce_s`."""

    def __init__(self, initial_snapshot: dict[str, tuple[int, int]], *, debounce_s: float):
        if debounce_s < 0:
            raise ValueError("--debounce must be >= 0")
        self._last_snapshot = dict(initial_snapshot)
        self._debounce_s = debounce_s
        self._dirty_since: float | None = None

    def observe(self, snapshot: dict[str, tuple[int, int]], now: float) -> bool:
        if snapshot != self._last_snapshot:
            self._last_snapshot = dict(snapshot)
            self._dirty_since = now
            if self._debounce_s == 0:
                self._dirty_since = None
                return True
            return False
        if self._dirty_since is not None and (now - self._dirty_since) >= self._debounce_s:
            self._dirty_since = None
            return True
        return False


def run_watch_cycle(
    plugin_dir: Path,
    args: argparse.Namespace,
    *,
    control_endpoint: str | None,
    allow_iris_bin: bool = True,
    write_archive: bool = True,
) -> dict:
    """Run one canonical check + pack/stage + live devtools `plugin_reload` cycle."""
    manifest, parts = collect_package_parts(
        plugin_dir,
        release=not args.debug,
        no_build=args.no_build,
    )
    validation = validate_parts(parts, args, allow_iris_bin=allow_iris_bin)
    _enforce_validation(validation, args, str(plugin_dir))

    plugin_id = getattr(args, "plugin_id", None) or manifest["id"]
    validate_plugin_id(plugin_id)

    archive_path: Path | None = None
    archive_sha256: str | None = None
    sums_path: Path | None = None
    if write_archive:
        out_dir = Path(args.out) if getattr(args, "out", None) is not None else (plugin_dir / "dist")
        out_dir.mkdir(parents=True, exist_ok=True)
        archive_name = f"{manifest['id']}-v{manifest['version']}.irisplugin"
        archive_path = out_dir / archive_name
        _write_archive(archive_path, parts)
        archive_bytes = archive_path.read_bytes()
        if len(archive_bytes) > PACKAGE_LIMIT:
            archive_path.unlink(missing_ok=True)
            raise ValueError(f"archive exceeds PACKAGE_LIMIT ({PACKAGE_LIMIT} bytes)")
        archive_sha256 = hashlib.sha256(archive_bytes).hexdigest()
        sums_path = _write_sha256sums(out_dir, archive_name, archive_sha256)

    dev_dir = Path(args.dev_dir) if getattr(args, "dev_dir", None) is not None else None
    if dev_dir is not None:
        _stage_dev_dir(dev_dir, parts)

    reload_target = dev_dir if dev_dir is not None else archive_path
    control_command: str | None = None
    reloaded = False
    if control_endpoint is not None and not getattr(args, "no_reload", False):
        if reload_target is not None:
            resolved = str(reload_target.resolve())
            if "\n" in resolved or "\r" in resolved:
                raise ValueError("reload path must not contain newline characters")
            control_command = f"plugin_reload {plugin_id} {resolved}"
        else:
            control_command = f"plugin_reload {plugin_id}"
        _send_control_command(control_command, control_endpoint, float(args.timeout))
        reloaded = True

    return {
        "ok": True,
        "id": plugin_id,
        "version": manifest["version"],
        "archive": str(archive_path) if archive_path is not None else None,
        "sha256": archive_sha256,
        "sha256sums": str(sums_path) if sums_path is not None else None,
        "dev_dir": str(dev_dir) if dev_dir is not None else None,
        "validation": validation.status,
        "validator": validation.validator,
        "reloaded": reloaded,
        "control_command": control_command,
    }


def _watch_loop(
    plugin_dir: Path,
    args: argparse.Namespace,
    *,
    control_endpoint: str | None,
    should_stop=None,
    max_cycles: int | None = None,
    sleep_fn=time.sleep,
    clock_fn=time.monotonic,
    allow_iris_bin: bool = True,
    write_archive: bool = True,
) -> list[dict]:
    interval = float(args.interval)
    debounce = float(args.debounce)
    if interval <= 0:
        raise ValueError("--interval must be > 0")
    if debounce < 0:
        raise ValueError("--debounce must be >= 0")

    events: list[dict] = []

    def run_once(trigger: str) -> bool:
        try:
            res = run_watch_cycle(
                plugin_dir,
                args,
                control_endpoint=control_endpoint,
                allow_iris_bin=allow_iris_bin,
                write_archive=write_archive,
            )
            res["trigger"] = trigger
            events.append(res)
            print(json.dumps(res, ensure_ascii=False), flush=True)
            return True
        except (
            ValueError,
            FileNotFoundError,
            RuntimeError,
            TimeoutError,
            OSError,
            subprocess.CalledProcessError,
        ) as err:
            err_rec = {"ok": False, "trigger": trigger, "error": str(err)}
            events.append(err_rec)
            print(f"[watch] {trigger} failed: {err}", file=sys.stderr, flush=True)
            return False

    if not getattr(args, "skip_initial", False):
        ok = run_once("initial")
        if getattr(args, "once", False):
            if not ok:
                raise RuntimeError(events[-1]["error"])
            return events
    elif getattr(args, "once", False):
        return events

    debouncer = WatchDebouncer(snapshot_plugin_tree(plugin_dir), debounce_s=debounce)
    cycles = 0
    try:
        while True:
            if should_stop is not None and should_stop():
                break
            if max_cycles is not None and cycles >= max_cycles:
                break
            sleep_fn(interval)
            snap = snapshot_plugin_tree(plugin_dir)
            if debouncer.observe(snap, clock_fn()):
                run_once("change")
                cycles += 1
    except KeyboardInterrupt:
        pass
    return events


def cmd_watch(args: argparse.Namespace) -> list[dict]:
    plugin_dir = Path(args.dir)
    if plugin_dir.is_symlink() or not plugin_dir.is_dir():
        raise FileNotFoundError(f"plugin directory not found: {plugin_dir}")
    control_endpoint = None if args.no_reload else _resolve_control_endpoint(args.control)
    return _watch_loop(
        plugin_dir,
        args,
        control_endpoint=control_endpoint,
        max_cycles=getattr(args, "max_cycles", None),
    )


def _load_control_client_class():
    client_script = SCRIPT_DIR / "control-client.py"
    spec = spec_from_file_location("iris_control_client", client_script)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"unable to load control client from {client_script}")
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.ControlClient


def _resolve_control_endpoint(explicit: str | None) -> str:
    endpoint = (explicit if explicit is not None else os.environ.get("IRIS_CONTROL", "")).strip()
    if not endpoint:
        raise ValueError("missing control endpoint: pass --control <endpoint> or set IRIS_CONTROL")
    return endpoint


def _send_control_command(command: str, endpoint: str, timeout: float) -> str:
    if "\n" in command or "\r" in command:
        raise ValueError("control command must not contain newline characters")
    control_client_cls = _load_control_client_class()
    with control_client_cls(endpoint, timeout=timeout) as client:
        client.send(command)
    return command


def cmd_reload(args: argparse.Namespace) -> str:
    validate_plugin_id(args.plugin_id)
    endpoint = _resolve_control_endpoint(args.control)
    if args.path is not None:
        resolved = str(Path(args.path).resolve())
        if "\n" in resolved or "\r" in resolved:
            raise ValueError("path must not contain newline characters")
        command = f"plugin_reload {args.plugin_id} {resolved}"
    else:
        command = f"plugin_reload {args.plugin_id}"
    return _send_control_command(command, endpoint, args.timeout)


def cmd_open(args: argparse.Namespace) -> str:
    endpoint = _resolve_control_endpoint(args.control)
    resolved = str(Path(args.path).resolve())
    if "\n" in resolved or "\r" in resolved:
        raise ValueError("path must not contain newline characters")
    return _send_control_command(f"plugin_dev_open {resolved}", endpoint, args.timeout)


def _add_validator_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--validator", type=Path, default=None,
                        help="Canonical validator executable (`validate-manifest --dir`); "
                             "defaults to $IRIS_PLUGIN_VALIDATOR or the in-checkout SDK example")
    parser.add_argument("--iris-bin", type=Path, default=None,
                        help="Validate with a built `iris --check-plugin-archive <archive>`")
    parser.add_argument("--no-verify", action="store_true",
                        help="Skip canonical validation; the result is reported as UNVERIFIED")
    parser.add_argument("--require-verified", action="store_true",
                        help="Fail unless canonical validation ran and VERIFIED the package")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="subcommand", required=True)

    p_init = sub.add_parser("init", help="Scaffold a new Iris protocol-2 plugin project")
    p_init.add_argument("dir", type=Path, help="Destination directory for the new plugin")
    p_init.add_argument("--id", required=True, help="Plugin ID (e.g. vendor.my-plugin; iris.* is reserved)")
    p_init.add_argument("--name", required=True, help="Human-readable plugin display name")
    p_init.add_argument(
        "--template",
        choices=TEMPLATES,
        default="basic",
        help="Plugin template: basic (Wasm), source (Wasm media source), theme, or workbench "
             "(declarative workbench; no Rust toolchain needed)",
    )
    p_init.add_argument("--sdk-path", type=Path, default=None, help="Use the API and SDK sources from this checkout (path to crates/iris-plugin-sdk)")
    p_init.add_argument("--version", default="0.0.1", help="Initial plugin version (0.0.x)")
    p_init.add_argument("--author", default="", help="Optional plugin author name")
    p_init.add_argument("--force", action="store_true", help="Allow scaffolding into a non-empty directory")

    p_pack = sub.add_parser("pack", help="Build and package a plugin into deterministic .irisplugin + SHA256SUMS")
    p_pack.add_argument("dir", type=Path, help="Plugin project or dev directory containing plugin.json")
    p_pack.add_argument("--out", type=Path, default=None, help="Output directory (default: <dir>/dist)")
    profile = p_pack.add_mutually_exclusive_group()
    profile.add_argument("--release", action="store_true", help="Build Wasm in release profile (default)")
    profile.add_argument("--debug", action="store_true", help="Build Wasm in debug profile")
    p_pack.add_argument("--no-build", action="store_true", help="Skip cargo build and use existing Wasm artifact")
    p_pack.add_argument("--dev-dir", type=Path, default=None, help="Also stage unpacked files for dev hot-reload")
    _add_validator_args(p_pack)

    p_check = sub.add_parser("check", help="Run canonical validation on a plugin directory or .irisplugin archive")
    p_check.add_argument("path", type=Path, help="Plugin project directory or .irisplugin archive")
    p_check.add_argument("--no-build", action="store_true", help="Skip cargo build and use existing Wasm artifact")
    p_check.add_argument("--debug", action="store_true", help="Use the debug Wasm profile")
    p_check.add_argument("--allow-official", action="store_true",
                         help="Accept the reserved iris.* namespace (bundled official plugins in this repository)")
    _add_validator_args(p_check)

    p_preview = sub.add_parser("preview", help="Launch Iris with a disposable isolated profile and load the plugin")
    p_preview.add_argument("dir", type=Path, help="Plugin project directory")
    p_preview.add_argument("--iris-bin", type=Path, default=None,
                           help="Iris devtools binary (defaults to $IRIS_BIN or target/{debug,release}/iris)")
    p_preview.add_argument("--profile-dir", type=Path, default=None,
                           help="Empty directory for the disposable profile (default: new temp dir)")
    p_preview.add_argument("--keep-profile", action="store_true", help="Keep the temporary profile after Iris exits")
    p_preview.add_argument("--online", action="store_true", help="Allow automatic update checks (offline by default)")
    p_preview.add_argument("--dry-run", action="store_true", help="Prepare the profile and print the launch plan only")
    p_preview.add_argument("--watch", action="store_true",
                           help="Watch plugin source/manifest/assets and auto-rebuild/reload while Iris runs")
    p_preview.add_argument("--interval", type=float, default=DEFAULT_WATCH_INTERVAL,
                           help="Watch polling interval in seconds (used with --watch)")
    p_preview.add_argument("--debounce", type=float, default=DEFAULT_WATCH_DEBOUNCE,
                           help="Watch quiet debounce window in seconds (used with --watch)")
    p_preview.add_argument("--no-build", action="store_true", help="Skip cargo build and use existing Wasm artifact")
    p_preview.add_argument("--debug", action="store_true", help="Use the debug Wasm profile")
    p_preview.add_argument("--timeout", type=float, default=30.0, help="Seconds to wait for the control endpoint")
    p_preview.add_argument("--validator", type=Path, default=None, help="Canonical validator executable")
    p_preview.add_argument("--no-verify", action="store_true", help="Skip canonical validation (reports UNVERIFIED)")
    p_preview.add_argument("--require-verified", action="store_true", help="Fail unless canonically VERIFIED")

    p_watch = sub.add_parser(
        "watch",
        help="Watch plugin files with debounce, run check + pack, and trigger live reload via IRIS_CONTROL",
    )
    p_watch.add_argument("dir", type=Path, help="Plugin project directory containing plugin.json")
    p_watch.add_argument("--plugin-id", default=None, help="Override installed plugin ID for reload (defaults to plugin.json id)")
    p_watch.add_argument("--out", type=Path, default=None, help="Output directory for packed .irisplugin (default: <dir>/dist)")
    p_watch.add_argument("--dev-dir", type=Path, default=None, help="Also stage unpacked files and reload from this dev dir")
    watch_profile = p_watch.add_mutually_exclusive_group()
    watch_profile.add_argument("--release", action="store_true", help="Build Wasm in release profile (default)")
    watch_profile.add_argument("--debug", action="store_true", help="Build Wasm in debug profile")
    p_watch.add_argument("--no-build", action="store_true", help="Skip cargo build and use existing Wasm artifact")
    p_watch.add_argument("--no-reload", action="store_true", help="Check and pack on edits without sending IRIS_CONTROL reload")
    p_watch.add_argument("--control", default=None, help="IRIS_CONTROL socket/pipe endpoint (defaults to $IRIS_CONTROL)")
    p_watch.add_argument("--timeout", type=float, default=10.0, help="Control endpoint timeout in seconds")
    p_watch.add_argument("--interval", type=float, default=DEFAULT_WATCH_INTERVAL, help="Polling interval in seconds")
    p_watch.add_argument("--debounce", type=float, default=DEFAULT_WATCH_DEBOUNCE, help="Debounce window in seconds")
    p_watch.add_argument("--once", action="store_true", help="Run a single check + pack + reload cycle and exit")
    p_watch.add_argument("--skip-initial", action="store_true", help="Wait for the first file edit instead of running immediately")
    _add_validator_args(p_watch)

    p_reload = sub.add_parser("reload", help="Trigger devtools hot-reload via IRIS_CONTROL")
    p_reload.add_argument("plugin_id", help="Installed user plugin ID to hot-reload")
    p_reload.add_argument("path", nargs="?", type=Path, default=None, help="Optional dev directory or .irisplugin path")
    p_reload.add_argument("--control", default=None, help="IRIS_CONTROL socket/pipe endpoint (defaults to $IRIS_CONTROL)")
    p_reload.add_argument("--timeout", type=float, default=10.0, help="Connection timeout in seconds")

    p_open = sub.add_parser("open", help="Open Host Permission Review for a local dev plugin via IRIS_CONTROL")
    p_open.add_argument("path", type=Path, help="Local dev directory or .irisplugin path")
    p_open.add_argument("--control", default=None, help="IRIS_CONTROL socket/pipe endpoint (defaults to $IRIS_CONTROL)")
    p_open.add_argument("--timeout", type=float, default=10.0, help="Connection timeout in seconds")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.subcommand == "init":
            created = cmd_init(args)
            print(f"Initialized {args.template} plugin '{args.id}' in {created}")
        elif args.subcommand == "pack":
            result = cmd_pack(args)
            print(json.dumps(result, ensure_ascii=False, indent=2))
        elif args.subcommand == "check":
            result, code = cmd_check(args)
            print(json.dumps(result, ensure_ascii=False, indent=2))
            return code
        elif args.subcommand == "preview":
            result = cmd_preview(args)
            print(json.dumps(result, ensure_ascii=False, indent=2))
        elif args.subcommand == "watch":
            cmd_watch(args)
        elif args.subcommand == "reload":
            sent = cmd_reload(args)
            print(f"Sent: {sent}")
        elif args.subcommand == "open":
            sent = cmd_open(args)
            print(f"Sent: {sent}")
        else:
            parser.error(f"unknown subcommand: {args.subcommand}")
    except (ValueError, FileNotFoundError, FileExistsError, RuntimeError, TimeoutError, OSError) as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
