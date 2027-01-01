"""Prepare reviewable registration files outside the checkout. No installation or sign-off.

Each M5 candidate result additionally supplies a private delivery object:
support, next_keys, next_keys_sha256, build and optional publishers plus
publishers_sha256. Version comes from Cargo.toml. Before M5-2c supply files
(the complete staged file directory), runs and jobs. The artifact must contain
the exact next_checks identity from the push check and the redelivery object.
M5-2b also needs qualification and publication records tied to the raw
artifact SHA-256. M5-2c instead supplies captures and uses the registered
M5-2b receipt. Paths are relative to the batch and never enter a receipt.
"""
from hashlib import file_digest
import json
import subprocess
import tomllib

if __package__:
    from . import iris_tasks as tasks
else:
    import iris_tasks as tasks


def required_path(parent, value):
    tasks.require(isinstance(value, str) and value, "Missing input file")
    return parent / value


def check_delivery(root, rows, parent, artifact, record, inputs):
    """Compare private materials only after register eligibility has been checked."""
    if __package__:
        from .release import redelivery
    else:
        from release import redelivery

    key = record["task"]
    paths = {"support", "next_keys"}
    if key == "M5-2c":
        paths.add("captures")
    else:
        paths.update(("files", "runs", "jobs"))
        if key == "M5-2b":
            paths.update(("qualification", "publication"))
    pins = {"next_keys_sha256"}
    if isinstance(inputs, dict) and "publishers" in inputs:
        paths.add("publishers")
        pins.add("publishers_sha256")
    tasks.require(isinstance(inputs, dict) and inputs.keys() == paths | pins | {"build"}
                  and all(tasks.digest(inputs[k]) for k in pins),
                  f"Missing or unexpected private delivery controls: {key}")
    controls = {k: required_path(parent, inputs[k]) for k in paths}
    try:
        raw = redelivery.install._small(root / "Cargo.toml")
        version = tomllib.loads(raw.decode())["workspace"]["package"]["version"]
        controls.update({k: inputs[k] for k in pins}, artifact=artifact, version=version, build=inputs["build"])
        if key == "M5-2c":
            receipt = root / "docs" / rows["M5-2b"]["evidence_links"][0]
            redelivery.compare(**controls, receipt=receipt, receipt_sha256=receipt.stem, revision=record["revision"])
        else:
            redelivery.verify_staged(**controls, record=record)
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, OverflowError, subprocess.SubprocessError) as error:
        raise ValueError(f"Delivery comparison stopped for {key}. Review original files, pins and records.") from error


def prepare(root, head, batch, out):
    out = out.resolve()
    tasks.require(not out.is_relative_to(root.resolve()) and not out.exists() and out.parent.is_dir(),
                  "Use a fresh output directory outside the repository")
    data = tasks.parse_evidence_json(batch.read_text(encoding="utf-8"))
    shared = {"run_id", "performed_by", "review_id", "reviewed_by", "reviewed_on"}
    tasks.require(isinstance(data, dict) and data.keys() == shared | {"artifact", "results"}
                  and isinstance(data["results"], list) and data["results"], "Malformed batch")
    artifact_path = required_path(batch.parent, data["artifact"])
    tasks.require(not artifact_path.is_symlink() and artifact_path.is_file(), "Missing or redirected artifact file")
    with artifact_path.open("rb") as stream:
        artifact = file_digest(stream, "sha256").hexdigest()
    rows, approved = tasks.load_records(root, full=True, expected_head=head)
    proposals = {}
    delivery = None
    for result in data["results"]:
        tasks.require(isinstance(result, dict) and "summary" in result, "Missing summary")
        path = required_path(batch.parent, result["summary"])
        record = tasks.parse_evidence_json(path.read_text(encoding="utf-8"))
        tasks.require(isinstance(record, dict) and isinstance(record.get("task"), str), "Malformed summary")
        key = record["task"]
        tasks.require(key in rows and key not in proposals, f"Unknown or duplicate task: {key}")
        extra = {k: v for k, v in result.items() if k != "summary"}
        if key in tasks.CANDIDATE:
            controls = extra.pop("delivery", None)
            tasks.require(isinstance(controls, dict), f"Missing private delivery controls: {key}")
        tasks.require(extra.keys() <= {"baseline_sha256", "pptx", "enabled", "support_sha256"}
                      and record.keys() <= {"task", "schema", "base", "revision", "dirty", "checks",
                                            "packages", "inputs"}, f"Unexpected summary or override: {key}")
        record.update({k: data[k] for k in shared}, **extra, scope=rows[key]["scope"], artifact_sha256=artifact)
        if key in tasks.CANDIDATE:
            # A release phase can only consume previously registered inputs.
            tasks.require(len(data["results"]) == 1 and isinstance(record.get("enabled"), list),
                          "Register each release phase separately with its explicit enabled list")
            record["coverage_sha256"] = tasks.coverage_digest(rows, record["enabled"], key)
            delivery = (record, controls)
        proposals[key] = (json.dumps(record, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
    tasks.validate_proposal(root, head, rows, approved, proposals)
    if delivery is not None:
        check_delivery(root, rows, batch.parent, artifact_path, *delivery)
    tables = ("TASKS.md", "ACCEPTANCE.md")
    pages = tuple((root / "docs" / name).read_text(encoding="utf-8") for name in tables)
    files = {}
    for key, raw in proposals.items():
        rel = rows[key]["evidence_links"][0]
        pages = tasks.registration_pages(*pages, key, rel)
        tasks.require(pages, f"Cannot register: {key}")
        files[rel] = raw
    files.update({name: page.encode() for name, page in zip(tables, pages)})
    # The tables were read again after proposal validation. A concurrent
    # edit or checkout switch must not become part of the external draft.
    tasks.check_checkout(root, head)
    out.mkdir()
    for name, raw in files.items():
        target = out / "docs" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
    return {"prepared": list(proposals), "manual_review_required": True, "checkout_changed": False}


def execute(root, args, source):
    head, dirty = source
    tasks.require(head and dirty is False, "Need a clean checkout and identified revision")
    if args.operation == "audit":
        rows, approved = tasks.load_records(root, full=True, expected_head=head)
        result = {"history_audited": True, "revision": head, "tasks": len(rows), "approved": len(approved)}
    else:
        result = prepare(root, head, args.batch, args.out)
    print(json.dumps(result, sort_keys=True))
    return 0
