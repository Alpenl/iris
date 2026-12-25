#!/usr/bin/env python3
"""Optional local English speech endpoint for the study plugin. No audio is saved."""
import io
import json
import wave
from email import policy
from email.parser import BytesParser
from http.server import BaseHTTPRequestHandler, HTTPServer


def local_recognizer():
    from pocketsphinx import Decoder
    decoder = Decoder()

    def recognize(pcm):
        decoder.start_utt()
        try:
            decoder.process_raw(pcm, False, True)
        finally:
            decoder.end_utt()
        hypothesis = decoder.hyp()
        return {"text": hypothesis.hypstr if hypothesis else ""}

    return recognize


def handler(recognize, *, language=None):
    class Speech(BaseHTTPRequestHandler):
        timeout = 10

        def log_message(self, *args):
            pass

        def do_POST(self):
            if (self.path != "/v1/audio/transcriptions"
                    or self.headers.get("Host") != f"127.0.0.1:{self.server.server_port}"
                    or "Origin" in self.headers or "Transfer-Encoding" in self.headers):
                return self.send_error(403)
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 260000 or self.headers.get_content_type() != "multipart/form-data":
                    return self.send_error(400)
                mime = f"Content-Type: {self.headers['Content-Type']}\r\n\r\n".encode()
                parts = BytesParser(policy=policy.default).parsebytes(mime + self.rfile.read(size))
                fields = {part.get_param("name", header="Content-Disposition"): part.get_payload(decode=True)
                          for part in parts.iter_parts()}
                if fields.pop("language", None) != language:
                    return self.send_error(400)
                if set(fields) != {"model", "file"} or fields["model"] != b"pocketsphinx-en-us":
                    return self.send_error(400)
                with wave.open(io.BytesIO(fields["file"])) as wav:
                    if ((wav.getnchannels(), wav.getframerate(), wav.getsampwidth()) != (1, 16000, 2)
                            or not 0 < wav.getnframes() <= 240000):
                        return self.send_error(400)
                    pcm = wav.readframes(wav.getnframes())
                    if len(pcm) != wav.getnframes() * 2:
                        return self.send_error(400)
            except (TypeError, ValueError, EOFError, wave.Error):
                return self.send_error(400)
            body = json.dumps(recognize(pcm)).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    return Speech


if __name__ == "__main__":
    with HTTPServer(("127.0.0.1", 8178), handler(local_recognizer())) as server:
        print("Listening locally on 127.0.0.1 port 8178. Press Ctrl+C to stop.")
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
