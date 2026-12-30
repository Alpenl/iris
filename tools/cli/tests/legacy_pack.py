r"""Repack the eleven locked Wasm examples with a trusted standalone CLI.

  python3 -B tools/cli/tests/legacy_pack.py --cli /absolute/iris-cli \
      --wasm-examples /absolute/legacy-build-output --wasm-lock-sha256 REVIEWED_SHA256 \
      [--validator /absolute/validate-manifest]

Requires the frozen Git objects and legacy_build.py's independently checked
local rebuilds. Uses private temporary projects. Never runs Cargo, guest code
or an installer. A successful report covers local packaging only.
"""
from hashlib import sha256
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

if __package__:
    from . import legacy_packages as check
else:
    import legacy_packages as check

require = check.legacy.require


def tool(binary, name, examples):
    check.regular(binary)
    require(binary.is_absolute() and binary.name in {name, name + ".exe"}
            and not binary.resolve().is_relative_to(examples.resolve()), "independent tool required")
    return check.file_sha256(binary)


def invoke(cli, digest, root, *args, status=0):
    env = {key: str(root) for key in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]
    check.regular(cli)
    require(check.file_sha256(cli) == digest, "CLI replaced")
    with tempfile.TemporaryFile(dir=root) as stdout:
        proc = subprocess.run([cli, *args], cwd=root, env=env, timeout=20, stdin=subprocess.DEVNULL,
                              stdout=stdout, stderr=subprocess.DEVNULL, check=False)
        stdout.seek(0)
        raw = stdout.read((1 << 20) + 1)
    require(proc.returncode == status and len(raw) <= 1 << 20 and check.file_sha256(cli) == digest,
            "unexpected CLI exit or tool change")
    result = check.parse_evidence_json(raw)
    require(result["ok"] is (status == 0), "wrong status")
    return result


def repack(root, row, original, manifest, previous, cli, validator, report):
    # Restore the source spelling from Git. Keep only the locked build
    # artifact outside the project, as in the original workspace recipe.
    archive = root / "original.irisplugin"
    archive.write_bytes(original)
    project, output = root / "project", root / "out"
    expected = check.plugin.extract_archive_safely(archive, project)
    module = root / "build.wasm"
    (project / "plugin.wasm").rename(module)
    require(sha256(manifest).hexdigest() == row["manifest_sha256"], "source changed")
    (project / "plugin.json").write_bytes(manifest)
    wanted = row["wasm_sha256"]
    require(sha256(expected["plugin.wasm"]).hexdigest() == wanted, "entry changed")
    args = ("--wasm", module.name, "--wasm-sha256")
    report["reason"] = "pack"
    built = invoke(*cli, root, "pack", "--out", "out", *args, wanted, project.name)
    name = f"{row['id']}-v{row['version']}.irisplugin"
    require(built["archive"] == name and built["wasm_sha256"] == wanted
            and built["wasm_digest_matched"] is True and built["digest_matched"] is False,
            "wrong selected module")
    report["reason"] = "substitution"
    error = invoke(*cli, root, "pack", "--out", "refused", *args, previous, project.name, status=1)
    require(error["diagnostics"][0]["field"] == "wasm_sha256" and not os.path.lexists(root / "refused"),
            "another example's digest accepted")
    report["reason"] = "archive_bytes"
    data = check.external_archive(output, name, built["sha256"])
    digest = sha256(data).hexdigest()
    require((output / "SHA256SUMS").read_bytes() == f"{digest}  {name}\n".encode()
            and {p.name for p in output.iterdir()} == {name, "SHA256SUMS"}, "wrong output")
    stage = root / "checked"
    require(check.plugin.extract_archive_safely(output / name, stage) == expected, "package inputs changed")
    require(not os.path.lexists(project / "plugin.wasm") and module.read_bytes() == expected["plugin.wasm"]
            and (project / "plugin.json").read_bytes() == manifest
            and all((project / key).read_bytes() == value for key, value in expected.items()
                    if key.startswith("assets/")), "source modified")
    report["reason"] = "readback"
    checked = invoke(*cli, root, "check", "--sha256", digest, output.name + "/" + name)
    require(checked["digest_matched"] is True, "archive digest missing")
    for result in (built, checked):
        require(result["sha256"] == digest and result["id"] == row["id"] and result["version"] == row["version"]
                and result["minimum_api"] == row["api_version"] and result["permissions"] == row["permissions"]
                and result["api_version"] == check.plugin.PLUGIN_API_VERSION
                and result["wasm_check"] == "sections_imports_exports"
                and result["signed"] is False and result["publishable"] is False and result["grants"] == []
                and result["verification"] == "UNVERIFIED" and result["runtime_executed"] is False,
                "wrong archive identity, permissions or verification scope")
    if validator:
        report["reason"] = "validator"
        check.validate_sdk(validator[0], stage, check.parse_evidence_json(expected["plugin.json"]), False, validator[1])
    return dict(id=row["id"], version=row["version"], minimum_api=row["api_version"],
                rebuild_sha256=row["sha256"], candidate_sha256=digest, wasm_sha256=wanted)


def run(cli, examples, pin, validator=None):
    report = dict(ok=False, scope="legacy_wasm_pack", packages=[], reason="frozen_inventory",
                  installed=False, runtime_tested=False, shipped_binary=False, acceptance=False)
    try:
        source, _, snapshot, _ = check.inventory()
        records = [r for r in snapshot["examples"] if r["kind"] == "wasm"]
        names = {r["id"] + ".irisplugin" for r in records}
        options = check.Options(wasm_examples=examples, wasm_lock_sha256=pin)
        locks = check.locked_examples(options, names, source, snapshot)
        require(len(records) == len(names) == 11 and check.BUILD in locks, "incomplete rebuild")
        rows = [check.review(source, "example", r, options, locks=locks) for r in records]
        require(all(r["status"] == "checked" for r in rows)
                and len({r["wasm_sha256"] for r in rows}) == 11, "replaced input")
        by_id = {r["id"]: r for r in rows}
        minutes, study = by_id["example.minutes"], by_id["example.study"]
        link = check.combination(minutes, study)
        require(minutes["optional_dependencies"][0]["contract"] == {"id": "notes.append", "version": 1}
                and link["optional_links"] == [dict(consumer="example.minutes", provider="example.study",
                                                   version_satisfied=True, contract_satisfied=True)],
                "optional notes handoff changed")
        report.update(source=source, wasm_lock_sha256=pin, reason="tools")
        cli = (cli, tool(cli, "iris-cli", examples))
        if validator:
            validator = (validator, tool(validator, "validate-manifest", examples))
        report.update(cli_sha256=cli[1], validator_sha256=validator and validator[1])
        for index, row in enumerate(rows):
            report.update(reason="input", current=row["id"])
            original = check.external_archive(examples, row["id"] + ".irisplugin", row["sha256"])
            manifest = check.frozen(source, records[index]["path"])
            with tempfile.TemporaryDirectory(prefix="iris-legacy-pack-") as tmp:
                item = repack(Path(tmp), row, original, manifest, rows[index - 1]["wasm_sha256"], cli, validator, report)
                report["packages"].append(item)
        report.pop("current")
        report.update(ok=True, reason=None, notes=link, sdk_checked=bool(validator))
    except check.INVALID + (IndexError,):
        pass  # Do not relay paths, untrusted text, or tool diagnostics.
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--wasm-examples", type=Path, required=True)
    parser.add_argument("--wasm-lock-sha256", required=True)
    parser.add_argument("--validator", type=Path)
    args = parser.parse_args()
    result = run(args.cli, args.wasm_examples, args.wasm_lock_sha256, args.validator)
    print(json.dumps(result, sort_keys=True, allow_nan=False))
    raise SystemExit(0 if result["ok"] else 1)
