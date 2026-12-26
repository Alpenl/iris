"""Loopback HTTP contract for the desktop tests. No external requests or real credentials."""
import base64
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import re
import secrets
from threading import Timer
from urllib.parse import parse_qsl, urlencode, urlsplit


PROVIDERS = {
    "google": "https://accounts.google.com/o/oauth2/v2/auth",
    "github": "https://github.com/login/oauth/authorize",
}


class AccountFixture(HTTPServer):
    def __init__(self, port=0):
        super().__init__(("127.0.0.1", port), Handler)
        self.sessions = {}
        self.linked = False
        self.pending = {}
        self.reports = []
        self.activity = []
        self.upload_attempts = 0

    def sign_in(self, provider):
        session = secrets.token_hex(32)
        self.sessions[session] = provider
        return session

    def profile(self, session):
        provider = self.sessions[session]
        return {
            "google": "Alice" if self.linked or provider == "google" else None,
            "github": "alice" if self.linked or provider == "github" else None,
            "github_app": "iris-fixture",
        }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 5

    def log_message(self, *args):
        pass  # Keep callback URLs and request data out of test logs.

    def reply(self, status, result=None, location=None):
        payload = json.dumps(result or {}).encode()
        self.send_response(status)
        if location:
            self.send_header("Location", location)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        url = urlsplit(self.path)
        query = dict(parse_qsl(url.query))
        state = query.get("state")
        flow = self.server.pending.get(state)
        if not flow or url.path != "/v1/auth/callback/" + flow["provider"]:
            return self.reply(400)
        if query.get("error") == "access_denied":
            del self.server.pending[state]
            result = {"error": "denied"}
        elif query.get("code") == "fixture-" + flow["provider"]:
            flow["code"] = query["code"]
            result = {"code": flow["code"]}
        else:
            return self.reply(400)
        target = f"http://127.0.0.1:{flow['port']}/callback?"
        self.reply(302, location=target + urlencode({"state": state, **result}))

    def do_POST(self):
        server = self.server
        upload = self.path in ("/v1/telemetry", "/v1/diagnostics")
        if upload:
            server.upload_attempts += 1
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 65536 or self.headers.get_content_type() != "application/json":
                return self.reply(400)
            body = json.loads(self.rfile.read(size))
        except ValueError:
            return self.reply(400)
        if not isinstance(body, dict):
            return self.reply(400)
        if upload:
            return self.upload(body)

        auth = self.headers.get("Authorization")
        session = auth.removeprefix("Bearer ") if auth else None
        if auth is not None and (not auth.startswith("Bearer ") or session not in server.sessions):
            return self.reply(401)
        if self.path == "/v1/auth/start" and body.keys() == {"provider", "port", "challenge"}:
            provider = body["provider"]
            if provider not in PROVIDERS or not isinstance(body["port"], int) or not 1 <= body["port"] <= 65535:
                return self.reply(400)
            state = secrets.token_hex(32)
            server.pending[state] = dict(body, session=session)
            query = urlencode({"state": state, "code_challenge": body["challenge"], "code_challenge_method": "S256"})
            return self.reply(200, {"state": state, "url": PROVIDERS[provider] + "?" + query})
        if self.path == "/v1/auth/exchange" and body.keys() == {"state", "code", "verifier"}:
            flow = server.pending.pop(body["state"], None)
            digest = hashlib.sha256(body["verifier"].encode()).digest()
            challenge = base64.urlsafe_b64encode(digest).decode().rstrip("=")
            if (not flow or flow["session"] != session or flow["challenge"] != challenge
                    or "code" not in flow or flow["code"] != body["code"]):
                return self.reply(400)
            provider = flow["provider"]
            if session is None:
                session = server.sign_in(provider)
            elif server.sessions[session] != provider and not server.linked:
                # Two fixed identities. Merging invalidates the other login.
                server.linked = True
                server.sessions = {session: server.sessions[session]}
            result = dict(server.profile(session), session=session)
            if provider == "github":
                result.update(github_token="ghu_fixture", github_expires_in=28800)
            return self.reply(200, result)
        if not body and session:
            if self.path == "/v1/auth/me":
                return self.reply(200, server.profile(session))
            if self.path == "/v1/auth/logout":
                del server.sessions[session]
                return self.reply(200)
        self.reply(400)

    def upload(self, body):
        if any(key in self.headers for key in ("Authorization", "Cookie", "Proxy-Authorization")):
            return self.reply(400)
        common = {"version", "os", "arch"}
        if self.path == "/v1/diagnostics":
            if (body.keys() != common | {"entries"} or not body["entries"]
                    or any(e.keys() != {"event", "code", "level", "elapsed_s"} for e in body["entries"])):
                return self.reply(400)
            self.server.reports.append(body)
            return self.reply(200, {"receipt": secrets.token_hex(8)})
        if (body.keys() != common | {"installation_id", "errors"}
                or not re.fullmatch("[0-9a-f]{32}", body["installation_id"])
                or any(e.keys() != {"event", "code", "count"} for e in body["errors"])):
            return self.reply(400)
        self.server.activity.append(body)
        self.reply(200)


if __name__ == "__main__":
    with AccountFixture() as server:
        print(f"http://127.0.0.1:{server.server_port}", flush=True)
        # Bound the child lifetime even if the Rust test runner was interrupted.
        Timer(120, server.shutdown).start()
        server.serve_forever()
