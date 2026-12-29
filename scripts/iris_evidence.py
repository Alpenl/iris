"""Prepare reviewable registration files outside the checkout. No execution or sign-off."""
from hashlib import file_digest
import json

if __package__:
    from . import iris_tasks as tasks
else:
    import iris_tasks as tasks


def required_path(parent, value):
    tasks.require(isinstance(value, str) and value, "Missing input file")
    return parent / value


def prepare(root, head, batch, out):
    out = out.resolve()
    tasks.require(not out.is_relative_to(root.resolve()) and not out.exists() and out.parent.is_dir(),
                  "Use a fresh output directory outside the repository")
    data = tasks.parse_evidence_json(batch.read_text(encoding="utf-8"))
    shared = {"run_id", "performed_by", "review_id", "reviewed_by", "reviewed_on"}
    tasks.require(isinstance(data, dict) and data.keys() == shared | {"artifact", "results"}
                  and isinstance(data["results"], list) and data["results"], "Malformed batch")
    with required_path(batch.parent, data["artifact"]).open("rb") as stream:
        artifact = file_digest(stream, "sha256").hexdigest()
    rows, approved = tasks.load_records(root, full=True, expected_head=head)
    proposals = {}
    for result in data["results"]:
        tasks.require(isinstance(result, dict) and "summary" in result, "Missing summary")
        path = required_path(batch.parent, result["summary"])
        record = tasks.parse_evidence_json(path.read_text(encoding="utf-8"))
        tasks.require(isinstance(record, dict) and isinstance(record.get("task"), str), "Malformed summary")
        key = record["task"]
        tasks.require(key in rows and key not in proposals, f"Unknown or duplicate task: {key}")
        extra = {k: v for k, v in result.items() if k != "summary"}
        tasks.require(extra.keys() <= {"baseline_sha256", "pptx", "enabled", "support_sha256"}
                      and record.keys() <= {"task", "schema", "base", "revision", "dirty", "checks",
                                            "packages", "inputs"}, f"Unexpected summary or override: {key}")
        record.update({k: data[k] for k in shared}, **extra, scope=rows[key]["scope"], artifact_sha256=artifact)
        if key in tasks.CANDIDATE:
            # A release phase can only consume previously registered inputs.
            tasks.require(len(data["results"]) == 1 and isinstance(record.get("enabled"), list),
                          "Register each release phase separately with its explicit enabled list")
            record["coverage_sha256"] = tasks.coverage_digest(rows, record["enabled"], key)
        proposals[key] = (json.dumps(record, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()
    tasks.validate_proposal(root, head, rows, approved, proposals)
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
