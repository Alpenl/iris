"""Exercise an installed iris-cli and an explicitly selected offline Deno."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


def verify_reload(cli: Path, deno: Path, home: Path, env: dict[str, str]) -> None:
    source = home / "tsx/panel.tsx"
    original = source.read_bytes()
    stop = home / "stop"

    def save(content: bytes) -> None:
        staged = home / "edit"
        staged.write_bytes(content)
        staged.replace(source)

    args = [cli, "dev", "--deno", deno, "--watch", "20", "--stop-file", "stop", "tsx"]
    with subprocess.Popen(
        args, cwd=home, env=env, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    ) as proc:
        def event(state: str, revision: int, label: str) -> dict:
            raw = proc.stdout.readline()
            assert raw and b"private-source" not in raw and str(home).encode() not in raw
            report = json.loads(raw)
            assert (report["state"], report["revision"]) == (state, revision), report
            assert report["ok"] == (state != "rejected"), report
            assert report["runtime_executed"] is True, report
            panel = report["preview"]
            assert panel["focus"] == "mark" and panel["controls"][1]["label"] == label
            return report

        try:
            event("ready", 1, "标记片段")
            updated = original.replace("标记片段".encode(), b"Listen")
            save(updated)
            second = event("reloaded", 2, "Listen")
            save(original + b'\nexport const broken: number = "private-source";\n')
            failure = event("rejected", 2, "Listen")
            assert failure["diagnostics"][0]["field"] == "types"
            assert second["preview"] == failure["preview"]
            save(original)
            event("reloaded", 3, "标记片段")
            stop.touch()
            assert event("stopped", 3, "标记片段")["stop_reason"] == "cancelled"
            assert proc.wait(timeout=5) == 0 and not proc.stderr.read()
        finally:
            if proc.poll() is None:
                stop.touch()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
    assert source.read_bytes() == original
    assert not list(home.glob(".iris-author-*"))


def verify(cli: Path, deno: Path, home: Path) -> None:
    env = {key: os.environ[key] for key in ("SystemRoot",) if key in os.environ}
    scratch = str(home.parent)
    env.update(HOME=str(home), TMPDIR=scratch, TEMP=scratch, TMP=scratch)

    def run(*args: str, status=0, environment=env) -> dict:
        result = subprocess.run(
            [cli, *args], cwd=home, env=environment, timeout=60, capture_output=True, check=False,
        )
        assert result.returncode == status, (args, result.returncode, result.stdout, result.stderr)
        assert not result.stderr
        assert b"private-source" not in result.stdout and str(home).encode() not in result.stdout
        return json.loads(result.stdout)

    tool = ("--deno", str(deno))
    for kind, entry in [
        ("js", "mark.js"), ("viewer", "pages.js"), ("counter", "plugin.json"), ("config", "plugin.json"),
        ("ts", "main.ts"), ("tsx", "panel.tsx"), ("jsx", "panel.jsx"),
    ]:
        target = entry if kind in ("js", "viewer") else kind
        source = home / target if kind in ("js", "viewer") else home / target / entry
        run("create", "--template", kind, target)
        original = source.read_bytes()
        run("create", "--template", kind, target, status=1)
        lint = run("lint", *tool, target)
        assert lint["runtime_executed"] is False
        checked = run("check", *tool, target)
        assert checked["runtime_executed"] is False
        preview = run("dev", *tool, target)
        assert preview["ok"] and preview["preview"]["controls"]
        if kind == "config":
            assert preview["runtime_executed"] is False and preview["grants"] == []
            sdk = str(Path(__file__).resolve().parents[3] / "tests/fixtures/sdk")
            run("check", "--sdk-reference", sdk)
            scenario = ("test", "--expect-position", "124.75", "--sdk-reference", sdk, target)
            assert run(*scenario)["preview"]["sample_seek_target_seconds"] == 124.75
            wrong_step = json.loads(original)
            wrong_step["preset"]["playback"]["seek_step"] = 10
            source.write_text(json.dumps(wrong_step), encoding="utf-8")
            run("check", target)
            issue = run(*scenario, status=1)["diagnostics"][0]
            assert issue["field"] == "preset.playback.seek_step"
            source.write_bytes(original)
        else:
            assert preview["runtime_executed"] is True
            tested = run("test", *tool, target)
            assert tested["runtime_executed"] is True
            assert tested["checks"]["sandbox_isolation"]["passed"] is True
            pack_dir = f"packed-{kind}"
            packed = run("pack", "--out", pack_dir, *tool, target)
            assert packed["runtime_executed"] is False
            assert packed["entry"] == "plugin.js"
            archive = f"{pack_dir}/{packed['archive']}"
            # Packed archive executes with zero Deno!
            arch_test = run("test", "--sha256", packed["sha256"], archive)
            assert arch_test["runtime_executed"] is True

        run("fmt", "--check", *tool, target)
        assert source.read_bytes() == original

        if kind == "viewer":
            # Sandboxed authors may place all per-process data under HOME.
            # Deno requires a private workspace outside the source directory.
            local = home / ".tmp"
            local.mkdir()
            for folder in (home, local, home.parent / "missing"):
                nested = env | dict.fromkeys(("TMPDIR", "TMP", "TEMP"), str(folder))
                assert run("check", target, environment=nested)["experimental"]
                for command in (("fmt", "--check"), ("fmt", "--write"), ("check",), ("dev",),
                                ("pack", "--out", "blocked")):
                    issue = run(*command, *tool, target, status=1, environment=nested)["diagnostics"][0]
                    assert issue["code"] == "IRIS-PLUGIN-002" and issue["field"] == "toolchain"
                    assert "temporary directory" in issue["reason"] and "outside" in issue["hint"], issue
                    assert ("inside" in issue["reason"]) == folder.exists(), issue
                assert not (home / "blocked").exists()
                assert source.read_bytes() == original and not list(local.iterdir())
            local.rmdir()
            # A syntactically valid, already-formatted script may still violate
            # a pinned Deno lint rule. Never rewrite it or echo the diagnostic.
            flagged = original.replace(b"  const blocks", (
                b'  if (/\\u0000/.test(text)) return { body: "private-source" };\n'
                b"  const blocks"
            ))
            source.write_bytes(flagged)
            assert run("check", target)["experimental"]
            for command in (("fmt", "--check"), ("fmt", "--write"), ("lint",), ("check",)):
                issue = run(*command, *tool, target, status=1)["diagnostics"][0]
                assert issue["field"] == "source.lint.no-control-regex", issue
                assert issue["code"] == "IRIS-PLUGIN-003" and issue["line"] == 4
                assert source.read_bytes() == flagged
            source.write_bytes(original)
            run("fmt", "--check", *tool, target)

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
            static_ok = run("check", *tool, target)
            assert static_ok["runtime_executed"] is False
            source.write_bytes(original)

        if kind == "ts":
            # The same generated type declarations must accept the reference
            # wire examples and reject the same numbers in a different unit.
            sdk = Path(__file__).resolve().parents[3] / "tests/fixtures/sdk/0.0.9"
            definitions = (sdk / "bindings.d.ts").read_bytes()
            commands = (sdk / "commands.json").read_bytes().strip()
            consumer = original + definitions + b"\nexport const samples: SeekCommand[] = " + commands + b";\n"
            source.write_bytes(consumer)
            run("check", *tool, target)
            source.write_bytes(consumer.replace(b'"seconds": 120.0', b'"milliseconds": 120000.0'))
            problem = run("check", *tool, target, status=1)["diagnostics"][0]
            assert problem["field"] == "types"
            source.write_bytes(original + b'\nexport const broken: number = "private-source";\n')
            problem = run("check", *tool, target, status=1)["diagnostics"][0]
            assert problem["field"] == "types" and problem["line"] > 0
            # Type-check the exported script bindings in the same pinned
            # project as the author. No imports or project tool hooks.
            view_types = (sdk.parent / "0.0.10/bindings.d.ts").read_bytes()
            script = (home / "pages.js").read_bytes().replace(
                b"open(view)", b"open(view: ScriptViewerContext): ScriptViewerPage"
            )
            typed = script + view_types
            source.write_bytes(typed)
            run("lint", *tool, target)
            run("check", *tool, target)
            (home / "example.srt").write_bytes("1\nProof\n\n2\n第二段".encode())
            checked = run("test", *tool, "--sample-file", "example.srt", target)
            blocks = checked["checks"]["semantic_controls_and_execution"]["viewer_blocks"]
            assert [b["text"] for b in blocks] == ["1\nProof", "2\n第二段"]
            source.write_bytes(typed.replace(b"maxBytes: 16384", b'maxBytes: "16384"'))
            assert run("check", *tool, target, status=1)["diagnostics"][0]["field"] == "types"
            missing = typed.replace(b"export function open", b"// export function open(view) {}\n"
                                    b"export function close")
            source.write_bytes(missing)
            for command in ("lint", "check"):
                assert run(command, *tool, target, status=1)["diagnostics"][0]["field"] == "entry"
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
    verify_reload(cli, deno, home, env)
    assert not list(home.parent.glob(".iris-author-*"))
    print("Verified seven offline starters, formatting, packaging, sandboxed dev/test, refusal cases and reload recovery.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--deno", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("checks require Python assertions")
    with TemporaryDirectory(prefix="iris-offline-") as home:
        project = Path(home) / "project"
        project.mkdir()
        verify(args.cli.resolve(strict=True), args.deno.resolve(strict=True), project)


if __name__ == "__main__":
    main()
