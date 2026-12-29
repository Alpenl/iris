"""Exercise an installed iris-cli and an explicitly selected offline Deno."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


def verify(cli: Path, deno: Path, home: Path) -> None:
    env = {key: os.environ[key] for key in ("SystemRoot",) if key in os.environ}
    env.update(HOME=str(home), TMPDIR=str(home), TEMP=str(home), TMP=str(home))

    def run(*args: str, status=0) -> dict:
        result = subprocess.run(
            [cli, *args], cwd=home, env=env, timeout=60, capture_output=True, check=False,
        )
        assert result.returncode == status, (args, result.returncode, result.stdout, result.stderr)
        assert not result.stderr
        assert b"private-source" not in result.stdout and str(home).encode() not in result.stdout
        return json.loads(result.stdout)

    tool = ("--deno", str(deno))
    for kind, entry in [
        ("js", "mark.js"), ("config", "plugin.json"), ("ts", "main.ts"),
        ("tsx", "panel.tsx"), ("jsx", "panel.jsx"),
    ]:
        target = entry if kind == "js" else kind
        source = home / target if kind == "js" else home / target / entry
        run("create", "--template", kind, target)
        original = source.read_bytes()
        run("create", "--template", kind, target, status=1)
        run("lint", *tool, target)
        run("check", *tool, target)
        run("fmt", "--check", *tool, target)
        assert source.read_bytes() == original

        dirty = original + b"\n  \n"
        source.write_bytes(dirty)
        problem = run("fmt", *tool, target, status=1)["diagnostics"][0]
        assert problem["field"] == "format" and problem["line"] > 0
        assert source.read_bytes() == dirty
        run("fmt", "--write", *tool, target)
        assert source.read_bytes() == original
        run("fmt", "--check", *tool, target)

        if kind in ("jsx", "tsx"):
            bad = original.replace(' label="标记片段"'.encode(), b"")
            source.write_bytes(bad)
            error = run("check", *tool, target, status=1)["diagnostics"][0]
            assert error["field"] == "button.label" and error["code"] == "IRIS-UI-002"
            source.write_bytes(original.replace(b"bookmark.add", b"network.read"))
            assert run("lint", *tool, target, status=1)["diagnostics"][0]["field"] == "button.command"
            source.write_bytes(original)

        if kind in ("js", "ts"):
            for invalid in [
                original.replace(b"bookmark.add", b"network.read"),
                original + b'\nimport "./untrusted.ts";\n',
                original + b'\nfetch("private-source");\n',
                original + b'\n// deno-lint-ignore-file\n',
            ]:
                source.write_bytes(invalid)
                run("check", *tool, target, status=1)
                run("fmt", "--write", *tool, target, status=1)
                assert source.read_bytes() == invalid
            # The source would fail immediately if executed. Static analysis must succeed.
            source.write_bytes(original + b'\nthrow new Error("private-source");\n')
            run("check", *tool, target)
            source.write_bytes(original)

        if kind == "ts":
            source.write_bytes(original + b'\nexport const broken: number = "private-source";\n')
            problem = run("check", *tool, target, status=1)["diagnostics"][0]
            assert problem["field"] == "types" and problem["line"] > 0
            source.write_bytes(original)
            for pin in (".deno-version", "deno.lock", "deno.json"):
                path = source.parent / pin
                expected = path.read_bytes()
                path.write_text("private-source", encoding="utf-8")
                error = run("check", *tool, target, status=1)["diagnostics"][0]
                assert error["file"] == pin and error["code"] == "IRIS-PLUGIN-002"
                path.unlink()
                run("fmt", "--write", *tool, target, status=1)
                path.write_bytes(expected)
        assert source.read_bytes() == original
        assert not list(home.glob(".iris-author-*"))
    print("Verified five offline starters, opt-in formatting, diagnostics and refusal cases.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--deno", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("checks require Python assertions")
    with TemporaryDirectory(prefix="iris-offline-") as home:
        verify(args.cli.resolve(strict=True), args.deno.resolve(strict=True), Path(home))


if __name__ == "__main__":
    main()
