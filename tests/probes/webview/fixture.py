"""Synthetic probe inputs only. Never load an asset, URL or plugin supplied at runtime."""
from base64 import b64encode
from hashlib import sha256
import json
from pathlib import Path
import struct

HERE = Path(__file__).resolve().parent


def glb():
    a, b, c, d = (-.75, -.5, .5), (.75, -.5, .5), (0, -.5, -.5), (.25, .5, .25)
    points = (a, b, c, a, b, d, b, c, d, c, a, d)
    data = b"".join(struct.pack("<fff", *point) for point in points)
    scene = {
        "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "type": "VEC3", "count": len(points),
                       "min": list(map(min, zip(*points))), "max": list(map(max, zip(*points)))}],
        "bufferViews": [{"buffer": 0, "byteLength": len(data)}], "buffers": [{"byteLength": len(data)}],
    }
    text = json.dumps(scene, separators=(",", ":")).encode()
    text += b" " * (-len(text) % 4)
    return (struct.pack("<4sIII4s", b"glTF", 2, 28 + len(text) + len(data), len(text), b"JSON")
            + text + struct.pack("<I4s", len(data), b"BIN\x00") + data)


def page():
    model = (HERE / "model.js").read_text(encoding="utf-8")
    preview = (HERE / "preview.js").read_text(encoding="utf-8")
    script = model + '\nconst payload = "' + b64encode(glb()).decode() + '";\n' + preview
    digest = b64encode(sha256(script.encode()).digest()).decode()
    # The only script is sealed with the generated model; no general source,
    # fetch target or stylesheet is allowed. Host code independently gates navigation.
    html = (HERE / "page.html").read_text(encoding="utf-8")
    return html.replace("@SCRIPT_HASH@", digest).replace("@SCRIPT@", script).encode()
