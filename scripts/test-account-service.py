#!/usr/bin/env python3
"""Exercise the desktop client with a disposable profile and a loopback HTTPS fixture."""
import argparse
import json
import os
from pathlib import Path
import runpy
import ssl
import subprocess
import sys
import tempfile
from threading import Thread
import time

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))
from legacy_snapshot import require_frozen_checkout  # noqa: E402
ui = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
AccountFixture = runpy.run_path(str(ROOT / "scripts/tests/account_fixture.py"))["AccountFixture"]
wait, check = ui["wait"], ui["check"]


def certificates(folder):
    # Only this test process and the player it launches use the temporary CA.
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=folder, check=True, stdout=subprocess.DEVNULL,
                       stderr=subprocess.PIPE)

    params = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"]
    openssl("req", "-x509", *params, "-keyout", "ca.key", "-out", "ca.pem", "-days", "1",
            "-subj", "/CN=Iris test CA", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-addext", "subjectKeyIdentifier=hash")
    openssl("req", "-new", *params, "-keyout", "local.key", "-out", "local.csr", "-subj", "/CN=127.0.0.1")
    (folder / "server.ext").write_text(
        "subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n"
        "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n"
    )
    openssl("x509", "-req", "-in", "local.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "local.pem", "-days", "1", "-extfile", "server.ext")
    os.environ["SSL_CERT_FILE"] = str(folder / "ca.pem")
    os.environ.pop("SSL_CERT_DIR", None)


def exercise(binary, profile, folder, service):
    with ui["IrisHarnessSession"](binary, profile=profile) as session:
        ui["focus_test_window"](session)
        ui["open_account_settings"](session)

        def controls():
            return ui["interaction"](session)["account_actions"]

        logout, _ = wait(controls, all, "HTTPS session restore")
        ui["click"](session, logout, target="settings-window ")
        wait(lambda: len(service.sessions), lambda n: n == 0, "session revocation")
        wait(controls, lambda c: c[0] is None, "guest view")
        check("iris:account" not in json.loads((folder / "vault.json").read_text()), "retained login")
        print("Session restored and revoked, profile signed out", flush=True)
        ui["close_settings"](session)
        bad = folder / "private-filename.mp4"
        bad.write_bytes(b"invalid video")
        session.send(f"open {bad}")
        wait(lambda: list((folder / "logs").rglob("*.jsonl")),
             lambda paths: any("media_error" in p.read_text() for p in paths), "real playback error")
        activity, _ = ui["open_account_settings"](session)
        _, send = wait(controls, lambda c: c[1], "manual report control")
        ui["click"](session, send, target="settings-window ")
        wait(lambda: len(service.reports), lambda n: n == 1, "manual report received")
        report = service.reports[0]
        check(any(e["event"] == "media_error" for e in report["entries"]), "report is missing playback error")
        check("private-filename" not in str(report) and "installation_id" not in report, "report leaked data")
        check(not service.activity, "manual report counted a visit")
        print("Redacted playback report received before first heartbeat", flush=True)
        wait(lambda: len(service.activity), lambda n: n == 1, "guest activity", timeout=128, interval=0.5)
        heartbeat = service.activity[0]
        saved = json.loads((folder / "telemetry.json").read_text())
        check(heartbeat["installation_id"] == saved["installation_id"], "unexpected installation ID")
        check(any(e["event"] == "media_error" for e in heartbeat["errors"]), "missing error summary")
        ui["click"](session, activity, target="settings-window ")
        wait(controls, lambda c: c[1] is None, "manual upload disabled")
        ui["close_settings"](session)
        ui["close_last_window"](session, "service", shortcut="cmd-w" if ui["MOD"] == "cmd" else None)
        print("Guest heartbeat, error summary and opt-out verified", flush=True)
    # A new install would definitely send another heartbeat if the opt-out were lost.
    (folder / "telemetry.json").unlink()
    with ui["IrisHarnessSession"](binary, profile=profile) as session:
        check("telemetry_enabled = false" in (folder / "settings.conf").read_text(), "opt-out lost")
        time.sleep(65)
        ui["interaction"](session)
        check(not (folder / "telemetry.json").exists(), "installation ID created after opt-out")
        check(service.upload_attempts == 2, "unexpected uploads before or after opt-out")
        ui["close_last_window"](session, "opt-out", shortcut="cmd-w" if ui["MOD"] == "cmd" else None)
        print("No new ID or reports after relaunch with telemetry disabled")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="devtools Iris pinned to https://127.0.0.1:38745")
    args = parser.parse_args()
    try:
        require_frozen_checkout(
            ROOT,
            "test-account-service.py",
            replacement="cargo test --locked -p iris --bin iris -- ui::account",
        )
    except ValueError as error:
        parser.error(str(error))
    profile = tempfile.TemporaryDirectory(prefix="iris-account-service-")
    with profile as temp:
        folder = Path(temp)
        certificates(folder)
        (folder / "settings.conf").write_text("locale=zh-CN\nui_size=standard\nauto_update=off\n")
        with AccountFixture(38745) as service:
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(folder / "local.pem", folder / "local.key")
            service.socket = context.wrap_socket(service.socket, server_side=True)
            origin = f"https://127.0.0.1:{service.server_port}"
            credentials = json.dumps({"session": service.sign_in("google"), "github": None})
            with (folder / "vault.json").open("x") as vault:
                json.dump({"iris:account": {origin: credentials}}, vault)
            thread = Thread(target=service.serve_forever)
            thread.start()
            try:
                exercise(args.bin.resolve(), profile, folder, service)
            finally:
                service.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
