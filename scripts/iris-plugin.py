#!/usr/bin/env python3
"""Iris protocol-2 plugin developer CLI: scaffold (`init`), package (`pack`),
and trigger devtools hot-reload (`reload` / `open`) over `IRIS_CONTROL`.

Zero third-party dependencies (Python 3.11+ standard library only).
"""
import argparse
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tomllib
import zipfile

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
ROOT = SCRIPT_DIR.parent

PROTOCOL_VERSION = 2
ABI_VERSION = 2
PLUGIN_API_VERSION = "0.0.2"
MESSAGE_LIMIT = 64 * 1024
WASM_LIMIT = 16 * 1024 * 1024
EXPANDED_LIMIT = 64 * 1024 * 1024
PACKAGE_LIMIT = 32 * 1024 * 1024
ENTRY_LIMIT = 1024
WASM_MAGIC = b"\x00asm\x01\x00\x00\x00"
ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)
PINNED_TOOLCHAIN = "1.100.0"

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
    "ui_status",
    "ui_overlay",
    "ui_toolbar",
    "ui_modal",
    "ui_theme",
    "net_http",
    "net_ws",
    "net_tcp",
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
    "plugin": """id name version protocol abi api_version author description entry permissions network
                 commands sources source_provider theme url_patterns sensitive_keys subscribe_events
                 settings_command_id preset""",
    "network": "net_public net_hosts public_ports tcp_targets",
    "host_rule": "host schemes ports",
    "commands": "id title subtitle shortcut_hint context_menu",
    "sources": "id name subtitle icon badge supports_search requires_auth auth_command_id configurable removable",
    "source_provider": "label short_name add_command_id",
}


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
UI_NON_OPTIONAL = {"theme.icons", "preset.name"}
UI_ENUMS = {
    "ThemeMode": ("dark", "light"),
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
    for section in ("source_provider", "theme", "preset"):
        if manifest.get(section) is not None:
            _check_fields(manifest[section], section)
    network = manifest.get("network", {})
    _check_fields(network, "network")
    for parent, key, section in ((manifest, "sources", "sources"), (manifest, "commands", "commands"),
                                 (network, "net_hosts", "host_rule"), (network, "tcp_targets", "host_rule")):
        values = parent.get(key, [])
        if not isinstance(values, list):
            raise ValueError(f"{key} must be a list")
        for value in values:
            _check_fields(value, section)


def _unique_object(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError("duplicate field in plugin.json")
    return value


def validate_manifest(manifest: dict, *, allow_official: bool = False) -> None:
    if not isinstance(manifest, dict):
        raise ValueError("plugin.json must be a JSON object")
    if (type(manifest.get("protocol")) is not int or manifest["protocol"] != PROTOCOL_VERSION
            or type(manifest.get("abi")) is not int or manifest["abi"] != ABI_VERSION):
        raise ValueError(f"manifest must declare protocol={PROTOCOL_VERSION} and abi={ABI_VERSION}")
    if manifest.get("api_version") != PLUGIN_API_VERSION:
        raise ValueError(f"manifest must declare api_version={PLUGIN_API_VERSION}")
    _validate_manifest_fields(manifest)
    validate_plugin_id(manifest.get("id", ""), allow_official=allow_official)
    name = manifest.get("name")
    if not isinstance(name, str) or not name.strip() or len(name.encode("utf-8")) > 256:
        raise ValueError("manifest 'name' must be a non-empty string (<= 256 UTF-8 bytes)")
    if any(ord(ch) < 32 for ch in name):
        raise ValueError("manifest 'name' must be a single line without control characters")
    version = manifest.get("version")
    if not isinstance(version, str) or not version.strip() or len(version.encode("utf-8")) > 64:
        raise ValueError("manifest 'version' must be a non-empty string (<= 64 UTF-8 bytes)")
    if any(ord(ch) < 32 for ch in version):
        raise ValueError("manifest 'version' must not contain control characters")
    if any(ch in version for ch in "/\\:"):
        raise ValueError("manifest 'version' contains an invalid filename character")
    entry = manifest.get("entry")
    if entry is not None and entry != "plugin.wasm":
        raise ValueError(f"manifest 'entry' must be null or 'plugin.wasm', got {entry!r}")
    if entry is None and manifest.get("theme") is None and manifest.get("preset") is None:
        raise ValueError("declarative manifest (entry: null) must define 'theme' or 'preset'")
    permissions = manifest.get("permissions", [])
    if not isinstance(permissions, list) or not all(isinstance(p, str) for p in permissions):
        raise ValueError("manifest 'permissions' must be a list of capability strings")
    if len(set(permissions)) != len(permissions):
        raise ValueError("manifest 'permissions' contains duplicate entries")
    unknown = sorted(set(permissions) - KNOWN_CAPABILITIES)
    if unknown:
        raise ValueError(f"manifest declares unknown permissions: {unknown}")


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
    sdk = sdk_path or ROOT / "crates/iris-plugin-sdk"
    crates = {"iris-plugin-sdk": sdk, "iris-api": sdk.parent / "iris-api"}
    files = {}
    for name, src in crates.items():
        manifest = src / "Cargo.toml"
        if not manifest.is_file() or not (src / "src/lib.rs").is_file():
            raise ValueError(f"missing {name} source; pass --sdk-path /path/to/iris/crates/iris-plugin-sdk")
        package = tomllib.loads(manifest.read_text(encoding="utf-8")).get("package", {})
        if (package.get("name"), package.get("version")) != (name, PLUGIN_API_VERSION):
            raise ValueError(f"expected {name} {PLUGIN_API_VERSION} at {src}")
        # Only include the two crates' source and notices. Never copy build artifacts or local config.
        for path in (manifest, src / "README.md", *(src / "src").rglob("*.rs")):
            files[Path(name) / path.relative_to(src)] = path
    for notice in ("LICENSE-APACHE", "LICENSE-MIT"):
        files[Path(notice)] = sdk.parent.parent / notice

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


def _render_cargo_toml(crate_name: str, version: str, description: str) -> str:
    return f"""[workspace]
resolver = "2"
default-members = ["."]

[workspace.package]
edition = "2024"
rust-version = "1.100"
license = "MIT OR Apache-2.0"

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
iris-plugin-sdk = {{ path = "vendor/iris-plugin-sdk" }}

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
    build = f"""      - name: Install Rust toolchain
        run: |
          rustup toolchain install {PINNED_TOOLCHAIN} --profile minimal
          rustup default {PINNED_TOOLCHAIN}
          rustup target add wasm32-unknown-unknown
      - name: Run unit tests
        run: cargo test
""" if wasm else ""
    return f"""name: Release Iris Plugin

on:
  push:
    tags:
      - "v*"
  workflow_dispatch:

permissions:
  contents: write

jobs:
  package:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
{build}      - name: Validate and package deterministic .irisplugin and SHA256SUMS
        run: python3 -B .github/iris-plugin.py pack . --release
      - name: Publish GitHub Release
        if: startsWith(github.ref, 'refs/tags/')
        uses: softprops/action-gh-release@v2
        with:
          files: |
            dist/{plugin_id}-v*.irisplugin
            dist/SHA256SUMS
"""


def cmd_init(args: argparse.Namespace) -> Path:
    validate_plugin_id(args.id)
    if not args.name.strip() or len(args.name.encode("utf-8")) > 256 or any(ord(c) < 32 for c in args.name):
        raise ValueError("--name must be a non-empty single-line string (<= 256 UTF-8 bytes)")
    if not args.version.strip() or len(args.version.encode("utf-8")) > 64 or any(ord(c) < 32 for c in args.version):
        raise ValueError("--version must be a non-empty single-line string (<= 64 UTF-8 bytes)")

    target = Path(args.dir)
    if target.exists() and any(target.iterdir()) and not args.force:
        raise FileExistsError(f"target directory {target} is not empty (pass --force to overwrite)")
    target.mkdir(parents=True, exist_ok=True)

    if args.template != "theme":
        _scaffold_sdk(target, args.sdk_path)
    workflow_dir = target / ".github/workflows"
    workflow_dir.mkdir(parents=True, exist_ok=True)
    # Pin the same offline CLI that generated the project for its release workflow.
    shutil.copyfile(Path(__file__), workflow_dir.parent / "iris-plugin.py")
    (workflow_dir / "release.yml").write_text(
        _render_release_workflow(args.id, args.template != "theme"), encoding="utf-8", newline="\n"
    )

    if args.template == "theme":
        manifest = {
            "id": args.id,
            "name": args.name,
            "version": args.version,
            "api_version": PLUGIN_API_VERSION,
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
            "api_version": PLUGIN_API_VERSION,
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
            "api_version": PLUGIN_API_VERSION,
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
    cmd = ["cargo", "build", "--target", "wasm32-unknown-unknown"]
    if release:
        cmd.append("--release")
    subprocess.run(cmd, cwd=plugin_dir, check=True)
    candidate = _resolve_cargo_target_dir(plugin_dir) / "wasm32-unknown-unknown" / profile_dir / f"{lib_name}.wasm"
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


def cmd_pack(args: argparse.Namespace) -> dict:
    plugin_dir = Path(args.dir)
    if plugin_dir.is_symlink():
        raise ValueError(f"plugin directory {plugin_dir} must not be a symlink")
    if not plugin_dir.is_dir():
        raise FileNotFoundError(f"plugin directory not found: {plugin_dir}")

    manifest_path = plugin_dir / "plugin.json"
    if manifest_path.is_symlink():
        raise ValueError("plugin.json must not be a symlink")
    if not manifest_path.is_file():
        raise FileNotFoundError(f"missing plugin.json in {plugin_dir}")
    raw_manifest = manifest_path.read_bytes()
    if len(raw_manifest) > MESSAGE_LIMIT:
        raise ValueError(f"plugin.json exceeds MESSAGE_LIMIT ({MESSAGE_LIMIT} bytes)")
    manifest = json.loads(raw_manifest.decode("utf-8"), object_pairs_hook=_unique_object)
    validate_manifest(manifest)

    manifest_bytes = canonical_manifest_bytes(manifest)
    parts: dict[str, bytes] = {"plugin.json": manifest_bytes}
    seen_lower = {"plugin.json"}
    total_bytes = len(manifest_bytes)
    entry_count = 1

    if manifest.get("entry") == "plugin.wasm":
        wasm_bytes = _build_or_find_wasm(
            plugin_dir,
            release=not args.debug,
            no_build=args.no_build,
        )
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

    out_dir = Path(args.out) if args.out is not None else (plugin_dir / "dist")
    out_dir.mkdir(parents=True, exist_ok=True)
    archive_name = f"{manifest['id']}-v{manifest['version']}.irisplugin"
    archive_path = out_dir / archive_name

    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, data in sorted(parts.items()):
            info = zipfile.ZipInfo(name, ZIP_EPOCH)
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            archive.writestr(info, data)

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
    }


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


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="subcommand", required=True)

    p_init = sub.add_parser("init", help="Scaffold a new Iris protocol-2 plugin project")
    p_init.add_argument("dir", type=Path, help="Destination directory for the new plugin")
    p_init.add_argument("--id", required=True, help="Plugin ID (e.g. vendor.my-plugin; iris.* is reserved)")
    p_init.add_argument("--name", required=True, help="Human-readable plugin display name")
    p_init.add_argument(
        "--template",
        choices=("basic", "source", "theme"),
        default="basic",
        help="Plugin template: basic, source, or theme",
    )
    p_init.add_argument("--sdk-path", type=Path, default=None, help="Use the API and SDK sources from this checkout (path to crates/iris-plugin-sdk)")
    p_init.add_argument("--version", default="0.1.0", help="Initial plugin semver version")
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
