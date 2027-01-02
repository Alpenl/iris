#!/usr/bin/env python3
"""Ordinary-build real-package verification probes for Batch 3 (Mac & Windows Vicon).

Drives the ordinary `iris` binary (zero `devtools`) and ordinary `iris` test
binary against real Ed25519-signed `.irisplugin` archives using an isolated
disposable test keypair and temporary profile directory. Never modifies user
profiles or formal trust stores.

Subcommands:
  prepare-packages  Build/transpile/pack and Ed25519-sign Batch 3 .irisplugin archives
  probe-v01         Probe 1: zero-plugin baseline (local/extensionless/WebDAV PDF refused,
                    zero iris-pdf-worker spawned, .pptx notice preserved)
  probe-scripts     Probe 2: M0-6a + M3-1b signed JS & compiled TSX packages
  probe-pdf         Probe 3: M3-2c extracted PDF viewer full lifecycle with iris-pdf-worker
  all               Run Probe 1 + Probe 2 + Probe 3 end-to-end
"""
from __future__ import annotations

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import shutil
import struct
import subprocess
import sys
import tempfile
from threading import Lock, Thread
import tomllib
import zlib

if __package__:
    from . import rust_tests
else:
    import rust_tests


REPO_ROOT = Path(__file__).resolve().parents[1]

# ---------------------------------------------------------------------------
# Pure-Python stdlib RFC 8032 Ed25519 (works identically on Mac & Vicon
# embedded Python 3.12 with zero pip or openssl CLI dependencies)
# ---------------------------------------------------------------------------
_P = 2**255 - 19
_L = 2**252 + 27742317777372353535851937790883648493
_D = (-121665 * pow(121666, _P - 2, _P)) % _P
_I = pow(2, (_P - 1) // 4, _P)


def _recover_x(y: int, sign: int) -> int:
    x2 = (y * y - 1) * pow(_D * y * y + 1, _P - 2, _P) % _P
    x = pow(x2, (_P + 3) // 8, _P)
    if (x * x - x2) % _P != 0:
        x = (x * _I) % _P
    if (x & 1) != sign:
        x = _P - x
    return x


_BY = 4 * pow(5, _P - 2, _P) % _P
_BX = _recover_x(_BY, 0)
_G = (_BX, _BY, 1, _BX * _BY % _P)


def _pt_add(p1: tuple[int, int, int, int], p2: tuple[int, int, int, int]) -> tuple[int, int, int, int]:
    x1, y1, z1, t1 = p1
    x2, y2, z2, t2 = p2
    a = (y1 - x1) * (y2 - x2) % _P
    b = (y1 + x1) * (y2 + x2) % _P
    c = t1 * 2 * _D * t2 % _P
    d = z1 * 2 * z2 % _P
    e, f, g, h = (b - a) % _P, (d - c) % _P, (d + c) % _P, (b + a) % _P
    return (e * f % _P, g * h % _P, f * g % _P, e * h % _P)


def _pt_mul(scalar: int, pt: tuple[int, int, int, int] = _G) -> tuple[int, int, int, int]:
    q = (0, 1, 1, 0)
    while scalar > 0:
        if scalar & 1:
            q = _pt_add(q, pt)
        pt = _pt_add(pt, pt)
        scalar >>= 1
    return q


def _pt_enc(pt: tuple[int, int, int, int]) -> bytes:
    x, y, z, _ = pt
    zi = pow(z, _P - 2, _P)
    x = x * zi % _P
    y = y * zi % _P
    out = bytearray(y.to_bytes(32, "little"))
    out[31] |= (x & 1) << 7
    return bytes(out)


def _pt_dec(data: bytes) -> tuple[int, int, int, int] | None:
    """RFC 8032 canonical Ed25519 point decoding."""
    if len(data) != 32:
        return None
    y = int.from_bytes(data, "little") & ((1 << 255) - 1)
    sign = data[31] >> 7
    if y >= _P:
        return None
    x2 = (y * y - 1) * pow(_D * y * y + 1, _P - 2, _P) % _P
    if x2 == 0:
        if sign != 0:
            return None
        x = 0
    else:
        x = pow(x2, (_P + 3) // 8, _P)
        if (x * x - x2) % _P != 0:
            x = (x * _I) % _P
        if (x * x - x2) % _P != 0:
            return None
        if (x & 1) != sign:
            x = _P - x
    return (x, y, 1, x * y % _P)


def _pt_eq(p1: tuple[int, int, int, int], p2: tuple[int, int, int, int]) -> bool:
    x1, y1, z1, _ = p1
    x2, y2, z2, _ = p2
    return (x1 * z2 - x2 * z1) % _P == 0 and (y1 * z2 - y2 * z1) % _P == 0


def ed25519_pubkey(seed: bytes) -> bytes:
    if len(seed) != 32:
        raise ValueError("Ed25519 seed must be 32 bytes")
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    return _pt_enc(_pt_mul(a))


def ed25519_sign(seed: bytes, message: bytes) -> bytes:
    if len(seed) != 32:
        raise ValueError("Ed25519 seed must be 32 bytes")
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    prefix = h[32:]
    pk = _pt_enc(_pt_mul(a))
    r = int.from_bytes(hashlib.sha512(prefix + message).digest(), "little") % _L
    r_enc = _pt_enc(_pt_mul(r))
    k = int.from_bytes(hashlib.sha512(r_enc + pk + message).digest(), "little") % _L
    s = (r + k * a) % _L
    return r_enc + s.to_bytes(32, "little")


def ed25519_verify(public_key: bytes, message: bytes, signature: bytes) -> bool:
    """Strict RFC 8032 Ed25519 signature verification (rejects non-canonical s, invalid points, and small-order keys)."""
    if len(public_key) != 32 or len(signature) != 64:
        return False
    s = int.from_bytes(signature[32:], "little")
    if s >= _L:
        return False
    a_pt = _pt_dec(public_key)
    r_pt = _pt_dec(signature[:32])
    if a_pt is None or r_pt is None:
        return False
    if _pt_eq(_pt_mul(8, a_pt), (0, 1, 1, 0)):
        return False
    k = int.from_bytes(hashlib.sha512(signature[:32] + public_key + message).digest(), "little") % _L
    return _pt_eq(_pt_mul(s, _G), _pt_add(r_pt, _pt_mul(k, a_pt)))


def stored_zip(entries: list[tuple[str, bytes]]) -> bytes:
    """Create a deterministic Stored-only ZIP matching irisplugin archive rules."""
    out = bytearray()
    central = bytearray()
    for name, data in sorted(entries, key=lambda item: item[0]):
        nb = name.encode("utf-8")
        offset = len(out)
        crc = zlib.crc32(data) & 0xFFFFFFFF
        out += struct.pack(
            "<IHHHHHIIIHH",
            0x04034B50,
            20,
            0,
            0,
            0,
            0x0021,
            crc,
            len(data),
            len(data),
            len(nb),
            0,
        )
        out += nb + data
        central += struct.pack(
            "<IHHHHHHIIIHHHHHII",
            0x02014B50,
            0x0314,
            20,
            0,
            0,
            0,
            0x0021,
            crc,
            len(data),
            len(data),
            len(nb),
            0,
            0,
            0,
            0,
            0x81A40000,
            offset,
        )
        central += nb
    cd_offset = len(out)
    out += central
    out += struct.pack(
        "<IHHHHIIH",
        0x06054B50,
        0,
        0,
        len(entries),
        len(entries),
        len(central),
        cd_offset,
        0,
    )
    return bytes(out)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sign_release(
    out_dir: Path,
    seed: bytes,
    *,
    plugin_id: str,
    version: str,
    repository: str,
    archive_bytes: bytes,
) -> dict[str, str]:
    rel_dir_name = f"release/{plugin_id}-{version}"
    rel_dir = out_dir / rel_dir_name
    rel_dir.mkdir(parents=True, exist_ok=True)
    archive_name = f"{plugin_id}-v{version}.irisplugin"
    (rel_dir / archive_name).write_bytes(archive_bytes)
    digest_hex = sha256_bytes(archive_bytes)
    sums = f"{digest_hex}  {archive_name}\n".encode("ascii")
    sig = ed25519_sign(seed, sums)
    (rel_dir / "SHA256SUMS").write_bytes(sums)
    (rel_dir / "SHA256SUMS.sig").write_bytes(sig)
    return {
        "plugin_id": plugin_id,
        "version": version,
        "repository": repository,
        "archive": archive_name,
        "sha256_hex": digest_hex,
        "public_key_hex": ed25519_pubkey(seed).hex(),
        "release_dir": rel_dir_name,
    }


def transpile_tsx(deno_bin: Path, tsx_path: Path, work_dir: Path) -> bytes:
    """Transpile TSX to JS via pinned Deno offline with zero network/npm access."""
    src_copy = work_dir / "panel.tsx"
    out_js = work_dir / "panel.js"
    src_copy.write_bytes(tsx_path.read_bytes())
    env = {
        k: os.environ[k]
        for k in ("PATH", "LANG", "LC_ALL", "SystemRoot", "WINDIR")
        if k in os.environ
    }
    env.update(
        HOME=str(work_dir),
        TMP=str(work_dir),
        TEMP=str(work_dir),
        TMPDIR=str(work_dir) + os.sep,
        DENO_DIR=str(work_dir / "deno-cache"),
        DENO_NO_UPDATE_CHECK="1",
    )
    subprocess.run(
        [
            str(deno_bin),
            "transpile",
            "--no-config",
            "--no-lock",
            "--no-remote",
            "--no-npm",
            "--source-map=none",
            "-o",
            str(out_js),
            str(src_copy),
        ],
        cwd=work_dir,
        env=env,
        check=True,
        capture_output=True,
        timeout=30,
    )
    return out_js.read_bytes()


def build_pdf_viewer_wasm(repo_root: Path, target_dir: Path | None) -> bytes:
    """Compile tests/fixtures/learning/document-viewer to wasm32-unknown-unknown offline."""
    manifest = repo_root / "tests/fixtures/learning/document-viewer/Cargo.toml"
    env = dict(os.environ)
    env["CARGO_NET_OFFLINE"] = "true"
    if target_dir is not None:
        env["CARGO_TARGET_DIR"] = str(target_dir)
    subprocess.run(
        [
            "cargo",
            "build",
            "--offline",
            "--locked",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
            "--manifest-path",
            str(manifest),
        ],
        cwd=repo_root,
        env=env,
        check=True,
        capture_output=True,
        timeout=180,
    )
    base_target = target_dir if target_dir is not None else (repo_root / "target")
    crate_name = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["name"].replace("-", "_")
    wasm_path = base_target / "wasm32-unknown-unknown/release" / f"{crate_name}.wasm"
    if not wasm_path.is_file():
        raise FileNotFoundError(f"built PDF viewer wasm not found at expected path: {wasm_path}")
    return wasm_path.read_bytes()


def prepare_packages(
    out_dir: Path,
    *,
    deno_bin: Path | None = None,
    pdf_wasm_path: Path | None = None,
    cargo_target_dir: Path | None = None,
    skip_pdf_build: bool = False,
    allow_stub_tsx: bool = False,
) -> dict:
    """Pack and Ed25519-sign all Batch 3 real .irisplugin archives into `out_dir`."""
    if deno_bin is None and not allow_stub_tsx:
        raise ValueError(
            "--deno is required to transpile tools/cli/templates/panel.tsx; "
            "pass allow_stub_tsx=True / --allow-stub-tsx only for offline unit tests"
        )
    out_dir.mkdir(parents=True, exist_ok=True)
    seed = secrets.token_bytes(32)

    # 1. demo.counter (JS template)
    counter_manifest = (REPO_ROOT / "tools/cli/templates/counter.plugin.json").read_bytes()
    counter_js = (REPO_ROOT / "tools/cli/templates/counter.js").read_bytes()
    counter_zip = stored_zip([("plugin.json", counter_manifest), ("plugin.js", counter_js)])
    counter_spec = sign_release(
        out_dir,
        seed,
        plugin_id="demo.counter",
        version="0.0.1",
        repository="probe/demo-counter",
        archive_bytes=counter_zip,
    )

    # 2. demo.tsx-panel (real Deno-transpiled panel.tsx; stub allowed only when explicitly opted in)
    tsx_source_path = REPO_ROOT / "tools/cli/templates/panel.tsx"
    tsx_source_sha256 = sha256_file(tsx_source_path)
    tsx_manifest = json.dumps(
        {
            "id": "demo.tsx-panel",
            "name": "TSX Panel",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["ui_sidebar", "annotations"],
        },
        separators=(",", ":"),
    ).encode("utf-8")
    if deno_bin is not None:
        with tempfile.TemporaryDirectory(prefix="iris-tsx-") as tmp:
            tsx_js = transpile_tsx(deno_bin, tsx_source_path, Path(tmp).resolve())
    else:
        tsx_js = (
            'export function panel(ui) {\n'
            '  return {\n'
            '    layout: ["restore", "mark", "close"],\n'
            '    button: createElement(ui.Button, { id: "mark", label: "标记片段", command: "bookmark.add" }),\n'
            '  };\n'
            '}\n'
        ).encode("utf-8")
    tsx_zip = stored_zip([("plugin.json", tsx_manifest), ("plugin.js", tsx_js)])
    tsx_spec = sign_release(
        out_dir,
        seed,
        plugin_id="demo.tsx-panel",
        version="0.0.1",
        repository="probe/demo-tsx-panel",
        archive_bytes=tsx_zip,
    )

    # 3. hostile.loop (signed hostile script)
    hostile_manifest = json.dumps(
        {
            "id": "hostile.loop",
            "name": "Hostile Loop",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["notifications"],
            "commands": [{"id": "hostile.loop", "title": "Loop"}],
        },
        separators=(",", ":"),
    ).encode("utf-8")
    hostile_zip = stored_zip(
        [("plugin.json", hostile_manifest), ("plugin.js", b"export function run() { while (true) {} }")]
    )
    hostile_spec = sign_release(
        out_dir,
        seed,
        plugin_id="hostile.loop",
        version="0.0.1",
        repository="probe/hostile-loop",
        archive_bytes=hostile_zip,
    )

    scripts_probe = {
        "counter": counter_spec,
        "tsx_panel": tsx_spec,
        "hostile": hostile_spec,
        "deno_transpiled": deno_bin is not None,
        "tsx_source_sha256": tsx_source_sha256,
        "tsx_stub_used": deno_bin is None,
    }
    (out_dir / "scripts_probe.json").write_text(
        json.dumps(scripts_probe, indent=2, sort_keys=True), encoding="utf-8"
    )

    pdf_probe = None
    if not skip_pdf_build:
        if pdf_wasm_path is not None:
            wasm_bytes = pdf_wasm_path.read_bytes()
        else:
            wasm_bytes = build_pdf_viewer_wasm(REPO_ROOT, cargo_target_dir)
        base_manifest = json.loads(
            (REPO_ROOT / "tests/fixtures/learning/document-viewer/plugin.json").read_text(
                encoding="utf-8"
            )
        )
        m1 = json.dumps({**base_manifest, "version": "0.0.1"}, separators=(",", ":")).encode("utf-8")
        m2 = json.dumps({**base_manifest, "version": "0.0.2"}, separators=(",", ":")).encode("utf-8")
        v1_spec = sign_release(
            out_dir,
            seed,
            plugin_id=base_manifest["id"],
            version="0.0.1",
            repository="probe/document-viewer",
            archive_bytes=stored_zip([("plugin.json", m1), ("plugin.wasm", wasm_bytes)]),
        )
        v2_spec = sign_release(
            out_dir,
            seed,
            plugin_id=base_manifest["id"],
            version="0.0.2",
            repository="probe/document-viewer",
            archive_bytes=stored_zip([("plugin.json", m2), ("plugin.wasm", wasm_bytes)]),
        )
        pdf_probe = {"v1": v1_spec, "v2": v2_spec}
        (out_dir / "pdf_probe.json").write_text(
            json.dumps(pdf_probe, indent=2, sort_keys=True), encoding="utf-8"
        )

    return {
        "packages_dir": str(out_dir),
        "deno_transpiled": deno_bin is not None,
        "scripts": scripts_probe,
        "pdf": pdf_probe,
    }


def verify_signed_spec(packages_dir: Path, spec: dict[str, str]) -> Path:
    archive = packages_dir / spec["release_dir"] / spec["archive"]
    if not archive.is_file():
        raise FileNotFoundError(f"missing signed archive: {archive}")
    actual = sha256_file(archive)
    if actual != spec["sha256_hex"]:
        raise ValueError(f"SHA-256 mismatch for {archive}: expected {spec['sha256_hex']}, got {actual}")
    sums = packages_dir / spec["release_dir"] / "SHA256SUMS"
    sig = packages_dir / spec["release_dir"] / "SHA256SUMS.sig"
    if not sums.is_file() or not sig.is_file():
        raise ValueError(f"missing SHA256SUMS or SHA256SUMS.sig under {sums.parent}")
    sums_bytes = sums.read_bytes()
    expected_sums = f"{spec['sha256_hex']}  {spec['archive']}\n".encode("ascii")
    if sums_bytes != expected_sums:
        raise ValueError(f"SHA256SUMS content mismatch under {sums.parent}")
    sig_bytes = sig.read_bytes()
    try:
        public_key = bytes.fromhex(spec["public_key_hex"])
    except (KeyError, TypeError, ValueError) as exc:
        raise ValueError(f"invalid public_key_hex for {archive}") from exc
    if len(sig_bytes) != 64 or not ed25519_verify(public_key, sums_bytes, sig_bytes):
        raise ValueError(f"invalid Ed25519 signature in {sig}")
    return archive


def find_windows_powershell(env: dict[str, str]) -> str:
    """Prefer inbox Windows PowerShell 5.1 (guaranteed UIAutomationClient GAC) over pwsh."""
    sys_root = env.get("SystemRoot") or env.get("SYSTEMROOT") or os.environ.get("SystemRoot")
    if sys_root:
        inbox = Path(sys_root) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        if inbox.is_file():
            return str(inbox)
    shell = shutil.which("powershell") or shutil.which("pwsh")
    if not shell:
        raise RuntimeError("PowerShell not available for Windows UIA check")
    return shell


def verify_ordinary_binary_baseline(iris_bin: Path, root: Path, env: dict[str, str]) -> None:
    """Verify `iris_bin` is an ordinary (non-devtools) binary passing startup and rejecting `--dev-profile`."""
    check = subprocess.run(
        [str(iris_bin), "--check-startup"],
        cwd=root,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=30,
    )
    if check.returncode != 0 or "startup ok, idle, closed" not in check.stdout:
        raise RuntimeError(f"ordinary binary --check-startup failed: {check.stdout} {check.stderr}")
    dev_reject = subprocess.run(
        [str(iris_bin), "--dev-profile", str(root)],
        cwd=root,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=15,
    )
    if (
        dev_reject.returncode == 0
        or "temporary profile selection rejected" in dev_reject.stderr
        or "usage: iris " not in dev_reject.stderr
    ):
        raise RuntimeError(
            "ordinary iris binary MUST reject --dev-profile with usage error (not devtools): "
            f"exit={dev_reject.returncode} stderr={dev_reject.stderr!r}"
        )


def isolated_env(root: Path, extra: dict[str, str] | None = None) -> dict[str, str]:
    env = {
        k: os.environ[k]
        for k in ("PATH", "SystemRoot", "WINDIR", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "LANG", "LC_ALL")
        if k in os.environ
    }
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR"):
        env[key] = str(root)
    if extra:
        env.update(extra)
    return env


def run_exact_rust_test(
    binary: Path, test_name: str, env: dict[str, str], cwd: Path, *, protected_output: tuple[str, ...] = (),
) -> str:
    command = [str(binary), "--ignored", "--exact", test_name, "--test-threads=1", *rust_tests.LIBTEST_FORMAT]
    if protected_output:
        # Include libtest's captured output even when the test succeeds.
        command.append("--show-output")
    result = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        capture_output=True,
        timeout=180,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if any(value and (value in result.stdout or value in result.stderr) for value in protected_output):
        raise RuntimeError("protected probe data appeared in the test output")
    try:
        if result.returncode != 0:
            raise ValueError(f"non-zero exit {result.returncode}")
        count, body = rust_tests.successful_run(test_name, result.stdout)
        if count != 1 or f"test {test_name} ... ok" not in body:
            raise ValueError(f"expected exact single passing test `{test_name}`")
    except ValueError as err:
        if protected_output:
            raise RuntimeError(f"protected probe failed (exit {result.returncode}), output withheld") from None
        raise RuntimeError(
            f"exact test `{test_name}` failed (exit {result.returncode}; {err}):\n"
            f"STDOUT:\n{result.stdout}\nSTDERR:\n{result.stderr}"
        ) from None
    return result.stdout


def minimal_pdf_bytes() -> bytes:
    return (
        b"%PDF-1.4\n"
        b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n"
        b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n"
        b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >> endobj\n"
        b"xref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n"
        b"0000000058 00000 n \n0000000115 00000 n \n"
        b"trailer << /Size 4 /Root 1 0 R >>\nstartxref\n184\n%%EOF\n"
    )


def _start_webdav_pdf_server(pdf_bytes: bytes) -> tuple[ThreadingHTTPServer, int]:
    digest = sha256_bytes(pdf_bytes)
    lock = Lock()
    requests_log: list[tuple[str, str]] = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *unused):
            pass

        def do_PROPFIND(self):
            with lock:
                requests_log.append(("PROPFIND", self.path))
            if self.path != "/dav/":
                self.send_error(404)
                return
            size = int(self.headers.get("Content-Length", "0"))
            if size > 0:
                self.rfile.read(size)
            body = (
                '<multistatus xmlns="DAV:">'
                f"<response><href>/dav/remote.pdf</href><propstat><prop>"
                f"<getcontentlength>{len(pdf_bytes)}</getcontentlength>"
                f'<getetag>"{digest}"</getetag>'
                "</prop><status>HTTP/1.1 200 OK</status></propstat></response>"
                "</multistatus>"
            ).encode("utf-8")
            self.send_response(207)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            with lock:
                requests_log.append(("GET", self.path))
            if self.path != "/dav/remote.pdf":
                self.send_error(404)
                return
            self.send_response(206)
            self.send_header("ETag", f'"{digest}"')
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(pdf_bytes)))
            self.send_header("Content-Range", f"bytes 0-{len(pdf_bytes) - 1}/{len(pdf_bytes)}")
            self.end_headers()
            self.wfile.write(pdf_bytes)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.requests_log = requests_log  # type: ignore[attr-defined]
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, server.server_address[1]


WINDOWS_V01_UIA = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]::Descendants
$types = [System.Windows.Automation.ControlType]
$invokePat = [System.Windows.Automation.InvokePattern]::Pattern
$valuePat = [System.Windows.Automation.ValuePattern]::Pattern
$player = [Diagnostics.Process]::GetProcessById([int]$env:IRIS_UIA_PID)

function Assert-NoPdfWorker {
    $workers = @(Get-Process -Name 'iris-pdf-worker' -ErrorAction SilentlyContinue)
    if ($workers.Count -gt 0) {
        throw "unexpected iris-pdf-worker running during zero-plugin V01 baseline ($($workers.Count))"
    }
}

function Wait-Window {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-NoPdfWorker
        if ($player.HasExited) { throw 'player exited early' }
        $player.Refresh()
        if ($player.MainWindowHandle -ne [IntPtr]::Zero) {
            return $element::FromHandle($player.MainWindowHandle)
        }
        Start-Sleep -Milliseconds 60
    } while ($timer.ElapsedMilliseconds -lt 10000)
    throw 'timed out waiting for main window'
}

function Find-Id($root, $id) {
    $cond = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
    try {
        $node = $root.FindFirst($scope, $cond)
        if ($node -and $node.Current.ProcessId -eq $player.Id) { return $node }
    } catch [System.Windows.Automation.ElementNotAvailableException] {}
    return $null
}

function Wait-Id($root, $id, $timeoutMs = 10000) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-NoPdfWorker
        if ($player.HasExited) { throw "player exited waiting for $id" }
        $node = Find-Id $root $id
        if ($node) { return $node }
        Start-Sleep -Milliseconds 70
    } while ($timer.ElapsedMilliseconds -lt $timeoutMs)
    throw "timed out waiting for AutomationId: $id"
}

function Wait-Text($root, $expected) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-NoPdfWorker
        if ($player.HasExited) { throw 'player exited while waiting for text' }
        $all = $root.FindAll($scope, [System.Windows.Automation.Condition]::TrueCondition)
        foreach ($node in $all) {
            try {
                $name = $node.Current.Name
                if ($node.Current.ProcessId -eq $player.Id -and
                    $null -ne $name -and $name.Contains($expected)) {
                    return $node
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        Start-Sleep -Milliseconds 80
    } while ($timer.ElapsedMilliseconds -lt 10000)
    throw "timed out waiting for UIA text: $expected"
}

$win = Wait-Window
if ($env:IRIS_V01_MODE -eq 'webdav-zero-provider') {
    if (-not $env:IRIS_V01_WEBDAV_URL) { throw 'missing IRIS_V01_WEBDAV_URL' }
    (Wait-Id $win 'open-palette').GetCurrentPattern($invokePat).Invoke()
    $search = Wait-Id $win 'palette-search'
    $search.GetCurrentPattern($valuePat).SetValue('webdav')
    $sourcesBtn = Wait-Id $win 'palette-sources'
    $sourcesBtn.GetCurrentPattern($invokePat).Invoke()
    Start-Sleep -Milliseconds 250
    Assert-NoPdfWorker
    if (Find-Id $win 'source-address') {
        throw 'unexpected source-address input in zero-plugin profile without installed WebDAV provider'
    }
    [Console]::WriteLine('v01-uia-ok: webdav-zero-provider')
} else {
    $expected = $env:IRIS_V01_EXPECT
    $null = Wait-Text $win $expected
    Assert-NoPdfWorker
    [Console]::WriteLine("v01-uia-ok: $expected")
}
"""


def run_v01_windows_uia(
    iris_bin: Path,
    profile_dir: Path,
    sample_file: Path | None,
    expected_text: str,
    env: dict[str, str],
    *,
    mode: str = "sample",
    webdav_url: str | None = None,
) -> None:
    cmd = [str(iris_bin), "--profile-dir", str(profile_dir)]
    if sample_file is not None:
        cmd.append(str(sample_file))
    stdout_log = profile_dir.parent / f"v01-{mode}-stdout.log"
    stderr_log = profile_dir.parent / f"v01-{mode}-stderr.log"
    with stdout_log.open("wb") as out_fh, stderr_log.open("wb") as err_fh:
        proc = subprocess.Popen(
            cmd,
            cwd=profile_dir,
            env=env,
            stdout=out_fh,
            stderr=err_fh,
        )
        try:
            ps_env = dict(env)
            ps_env["IRIS_UIA_PID"] = str(proc.pid)
            ps_env["IRIS_V01_EXPECT"] = expected_text
            ps_env["IRIS_V01_MODE"] = mode
            if webdav_url:
                ps_env["IRIS_V01_WEBDAV_URL"] = webdav_url
            shell = find_windows_powershell(env)
            check = subprocess.run(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", WINDOWS_V01_UIA],
                env=ps_env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
            )
            if check.returncode != 0 or "v01-uia-ok:" not in check.stdout:
                label = sample_file.name if sample_file is not None else mode
                raise RuntimeError(
                    f"Windows UIA V01 check failed for {label}: "
                    f"stdout={check.stdout!r} stderr={check.stderr!r}"
                )
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


def probe_v01(iris_bin: Path, *, windows_uia: bool = False, baseline_only: bool = False) -> dict:
    iris_bin = iris_bin.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-v01-") as tmp:
        root = Path(tmp).resolve()
        profile_dir = root / "profile"
        profile_dir.mkdir(mode=0o700)
        env = isolated_env(root)

        # 1-2. Ordinary binary startup check + non-devtools --dev-profile usage rejection
        verify_ordinary_binary_baseline(iris_bin, root, env)

        # 3. Initialize and verify fresh zero-plugin ordinary profile
        init = subprocess.run(
            [str(iris_bin), "--profile-dir", str(profile_dir), "--init-profile"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
        if init.returncode != 0 or "profile initialized" not in init.stdout:
            raise RuntimeError(f"--init-profile failed: {init.stdout} {init.stderr}")

        verify = subprocess.run(
            [str(iris_bin), "--profile-dir", str(profile_dir), "--verify-profile"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
        if verify.returncode != 0 or "profile verified" not in verify.stdout:
            raise RuntimeError(f"--verify-profile failed: {verify.stdout} {verify.stderr}")

        if not windows_uia:
            if not baseline_only:
                raise RuntimeError(
                    "probe-v01 requires --windows-uia to verify local/extensionless/WebDAV PDF refusal, "
                    "PPTX notice, and zero iris-pdf-worker; pass --baseline-only to run startup/profile "
                    "checks only (reports passed=false)"
                )
            return {
                "probe": "v01",
                "ordinary_binary": str(iris_bin),
                "dev_profile_rejected": True,
                "profile_initialized_and_verified": True,
                "baseline_only": True,
                "v01_samples_verified": False,
                "windows_uia_checks": [],
                "passed": False,
            }

        # 4. Prepare sample local .pdf, extensionless %PDF-, and .pptx
        pdf_bytes = minimal_pdf_bytes()
        sample_pdf = root / "sample.pdf"
        extless_pdf = root / "opaque-pdf"
        sample_pptx = root / "slides.pptx"
        sample_pdf.write_bytes(pdf_bytes)
        extless_pdf.write_bytes(pdf_bytes)
        sample_pptx.write_bytes(b"PK\x03\x04pptx-sample")

        uia_checks = []
        if sys.platform != "win32":
            raise RuntimeError("--windows-uia requires Windows")
        server, port = _start_webdav_pdf_server(pdf_bytes)
        try:
            run_v01_windows_uia(
                iris_bin,
                profile_dir,
                sample_pdf,
                "没有适用于此项的已核验查看器",
                env,
            )
            uia_checks.append("local_pdf_refused_zero_worker")
            run_v01_windows_uia(
                iris_bin,
                profile_dir,
                extless_pdf,
                "没有适用于此项的已核验查看器",
                env,
            )
            uia_checks.append("extensionless_pdf_refused_zero_worker")
            run_v01_windows_uia(
                iris_bin,
                profile_dir,
                sample_pptx,
                "未启用 PPTX 转换",
                env,
            )
            uia_checks.append("pptx_notice_preserved")
            run_v01_windows_uia(
                iris_bin,
                profile_dir,
                None,
                "",
                env,
                mode="webdav-zero-provider",
                webdav_url=f"http://127.0.0.1:{port}/dav/",
            )
            if server.requests_log:  # type: ignore[attr-defined]
                raise RuntimeError(
                    f"unexpected loopback WebDAV traffic in zero-plugin V01 baseline: {server.requests_log}"  # type: ignore[attr-defined]
                )
            uia_checks.append("webdav_zero_provider_zero_egress")
        finally:
            server.shutdown()
            server.server_close()
        # Original files untouched
        if sample_pdf.read_bytes() != pdf_bytes or extless_pdf.read_bytes() != pdf_bytes:
            raise RuntimeError("original PDF bytes were modified during V01 probe")

        return {
            "probe": "v01",
            "ordinary_binary": str(iris_bin),
            "dev_profile_rejected": True,
            "profile_initialized_and_verified": True,
            "baseline_only": False,
            "v01_samples_verified": True,
            "webdav_loopback_requests": len(server.requests_log),  # type: ignore[attr-defined]
            "windows_uia_checks": uia_checks,
            "passed": True,
        }


def probe_scripts(desktop_test: Path, packages_dir: Path, *, allow_stub_tsx: bool = False) -> dict:
    desktop_test = desktop_test.resolve(strict=True)
    packages_dir = packages_dir.resolve(strict=True)
    spec = json.loads((packages_dir / "scripts_probe.json").read_text(encoding="utf-8"))
    deno_transpiled = bool(spec.get("deno_transpiled"))
    if not deno_transpiled and not allow_stub_tsx:
        raise ValueError(
            "scripts_probe.json was not built with real Deno TSX transpilation (deno_transpiled != true)"
        )
    digests = {}
    for key in ("counter", "tsx_panel", "hostile"):
        verify_signed_spec(packages_dir, spec[key])
        digests[spec[key]["plugin_id"]] = spec[key]["sha256_hex"]

    with tempfile.TemporaryDirectory(prefix="iris-b3-scripts-") as tmp:
        root = Path(tmp).resolve()
        env = isolated_env(root, {"IRIS_BATCH3_PROBE_DIR": str(packages_dir)})
        run_exact_rust_test(
            desktop_test,
            "ui::plugins::script_panel::tests::probe_batch3_external_signed_scripts",
            env,
            root,
        )

    for key in ("counter", "tsx_panel", "hostile"):
        verify_signed_spec(packages_dir, spec[key])

    return {
        "probe": "scripts",
        "deno_transpiled": deno_transpiled,
        "tsx_source_sha256": spec.get("tsx_source_sha256"),
        "archives": digests,
        "runtime_executed": True,
        "tests_passed": 1,
        "passed": True,
    }


def probe_pdf(desktop_test: Path, pdf_worker: Path, packages_dir: Path) -> dict:
    desktop_test = desktop_test.resolve(strict=True)
    pdf_worker = pdf_worker.resolve(strict=True)
    packages_dir = packages_dir.resolve(strict=True)
    spec = json.loads((packages_dir / "pdf_probe.json").read_text(encoding="utf-8"))
    digests = {}
    for key in ("v1", "v2"):
        verify_signed_spec(packages_dir, spec[key])
        digests[f"{spec[key]['plugin_id']}@{spec[key]['version']}"] = spec[key]["sha256_hex"]

    with tempfile.TemporaryDirectory(prefix="iris-b3-pdf-") as tmp:
        root = Path(tmp).resolve()
        env = isolated_env(
            root,
            {
                "IRIS_BATCH3_PROBE_DIR": str(packages_dir),
                "IRIS_PDF_WORKER_BIN": str(pdf_worker),
                "IRIS_REQUIRE_PDF_WORKER": "1",
            },
        )
        run_exact_rust_test(
            desktop_test,
            "ui::plugins::script_panel::tests::probe_batch3_external_signed_pdf_viewer",
            env,
            root,
        )

    for key in ("v1", "v2"):
        verify_signed_spec(packages_dir, spec[key])

    return {
        "probe": "pdf",
        "archives": digests,
        "pdf_worker": str(pdf_worker),
        "runtime_executed": True,
        "tests_passed": 1,
        "passed": True,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    prep = sub.add_parser("prepare-packages")
    prep.add_argument("--out", type=Path, required=True)
    prep.add_argument("--deno", type=Path, default=None)
    prep.add_argument("--pdf-wasm", type=Path, default=None)
    prep.add_argument("--cargo-target-dir", type=Path, default=None)
    prep.add_argument("--skip-pdf-build", action="store_true")
    prep.add_argument("--allow-stub-tsx", action="store_true")

    v01 = sub.add_parser("probe-v01")
    v01.add_argument("--iris-bin", type=Path, required=True)
    v01.add_argument("--windows-uia", action="store_true")
    v01.add_argument("--baseline-only", action="store_true")

    scr = sub.add_parser("probe-scripts")
    scr.add_argument("--desktop-test", type=Path, required=True)
    scr.add_argument("--packages-dir", type=Path, required=True)
    scr.add_argument("--allow-stub-tsx", action="store_true")

    pdf = sub.add_parser("probe-pdf")
    pdf.add_argument("--desktop-test", type=Path, required=True)
    pdf.add_argument("--pdf-worker", type=Path, required=True)
    pdf.add_argument("--packages-dir", type=Path, required=True)

    run_all = sub.add_parser("all")
    run_all.add_argument("--iris-bin", type=Path, required=True)
    run_all.add_argument("--desktop-test", type=Path, required=True)
    run_all.add_argument("--pdf-worker", type=Path, required=True)
    run_all.add_argument("--packages-dir", type=Path, default=None)
    run_all.add_argument("--deno", type=Path, default=None)
    run_all.add_argument("--pdf-wasm", type=Path, default=None)
    run_all.add_argument("--cargo-target-dir", type=Path, default=None)
    run_all.add_argument("--windows-uia", action="store_true")
    run_all.add_argument("--baseline-only", action="store_true")
    run_all.add_argument("--allow-stub-tsx", action="store_true")

    args = parser.parse_args(argv)
    try:
        if args.command == "prepare-packages":
            summary = prepare_packages(
                args.out.resolve(),
                deno_bin=args.deno.resolve(strict=True) if args.deno else None,
                pdf_wasm_path=args.pdf_wasm.resolve(strict=True) if args.pdf_wasm else None,
                cargo_target_dir=args.cargo_target_dir.resolve() if args.cargo_target_dir else None,
                skip_pdf_build=args.skip_pdf_build,
                allow_stub_tsx=args.allow_stub_tsx,
            )
        elif args.command == "probe-v01":
            summary = probe_v01(args.iris_bin, windows_uia=args.windows_uia, baseline_only=args.baseline_only)
        elif args.command == "probe-scripts":
            summary = probe_scripts(args.desktop_test, args.packages_dir, allow_stub_tsx=args.allow_stub_tsx)
        elif args.command == "probe-pdf":
            summary = probe_pdf(args.desktop_test, args.pdf_worker, args.packages_dir)
        elif args.command == "all":
            if args.packages_dir is not None:
                pkg_dir = args.packages_dir.resolve(strict=True)
                summary = {
                    "v01": probe_v01(args.iris_bin, windows_uia=args.windows_uia, baseline_only=args.baseline_only),
                    "scripts": probe_scripts(args.desktop_test, pkg_dir, allow_stub_tsx=args.allow_stub_tsx),
                    "pdf": probe_pdf(args.desktop_test, args.pdf_worker, pkg_dir),
                }
            else:
                with tempfile.TemporaryDirectory(prefix="iris-b3-pkgs-") as tmp:
                    pkg_dir = Path(tmp).resolve()
                    prep_info = prepare_packages(
                        pkg_dir,
                        deno_bin=args.deno.resolve(strict=True) if args.deno else None,
                        pdf_wasm_path=args.pdf_wasm.resolve(strict=True) if args.pdf_wasm else None,
                        cargo_target_dir=args.cargo_target_dir.resolve() if args.cargo_target_dir else None,
                        allow_stub_tsx=args.allow_stub_tsx,
                    )
                    summary = {
                        "prepared": prep_info,
                        "v01": probe_v01(args.iris_bin, windows_uia=args.windows_uia, baseline_only=args.baseline_only),
                        "scripts": probe_scripts(args.desktop_test, pkg_dir, allow_stub_tsx=args.allow_stub_tsx),
                        "pdf": probe_pdf(args.desktop_test, args.pdf_worker, pkg_dir),
                    }
        else:
            parser.error(f"unknown command: {args.command}")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.stderr.write(f"batch3 probe failed: {error}\n")
        return 1

    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
