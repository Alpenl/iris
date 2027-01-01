#!/usr/bin/env python3
"""Compare explicitly named checkouts before handing off work. Prints local JSON only.

The first --tree is the candidate or integration checkout. Use --base TREE for
a shared staged baseline, otherwise each checkout starts at its HEAD tree.
--tested compares a previous inventory in the same tree order, never a test verdict.
--pending RUN PID names a validation on the first tree. Repeat it on resumption
to observe that PID again. A missing process still needs its result checked.
Exit 0 means no detected conflict, 1 requires follow-up and 2 means inspection
failed. This command neither runs tests nor approves their results.
"""

import argparse
from collections import defaultdict
from datetime import datetime
import hashlib
from itertools import zip_longest
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import unicodedata

if __package__:
    from .dev_disk import _link, _stamp
    from .iris_tasks import TASK
    from .run_evidence import COMMIT, DIGEST, parse_evidence_json
else:
    from dev_disk import _link, _stamp
    from iris_tasks import TASK
    from run_evidence import COMMIT, DIGEST, parse_evidence_json


class InspectionError(ValueError):
    """Static diagnostic without private paths or process details."""


def require(condition, message):
    if not condition:
        raise InspectionError(message)


def label(value):
    require(isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,63}", value),
            "expected an anonymous identifier")
    return value.lower()


def repository(value):
    owner, project = value.split("/")
    return f"{label(owner)}/{label(project)}"


def git(root, *args, data=None):
    # No worktree discovery, inherited index, fsmonitor hook or lazy fetch.
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
    env.update(GIT_NO_LAZY_FETCH="1", GIT_ALLOW_PROTOCOL="", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_CONFIG_NOSYSTEM="1")
    return subprocess.check_output(
        ["git", "--no-optional-locks", "--no-replace-objects", "--git-dir=.git", "--work-tree=.",
         "-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false", *args],
        cwd=root, env=env, input=data, timeout=30, stderr=subprocess.DEVNULL,
    )


def object_hash(algorithm, kind, size):
    return hashlib.new(algorithm, f"{kind} {size}\0".encode(), usedforsecurity=False)


def tree_id(entries, algorithm):
    """Compute Git's tree ID in memory. git write-tree would mutate the object store."""
    folders = {}
    for path, (mode, oid) in entries.items():
        *parents, name = os.fsencode(path).split(b"/")
        folder = folders
        for parent in parents:
            folder = folder.setdefault(parent, {})
        folder[name] = (mode, oid)

    def encode(folder):
        items = []
        for name, value in folder.items():
            nested = isinstance(value, dict)
            mode, oid = ("40000", encode(value)) if nested else value
            items.append((name + (b"/" if nested else b""),
                          mode.encode() + b" " + name + b"\0" + bytes.fromhex(oid)))
        data = b"".join(row for _, row in sorted(items))
        digest = object_hash(algorithm, "tree", len(data))
        digest.update(data)
        return digest.hexdigest()

    return encode(folders)


def entries(raw, *, index):
    result = {}
    require(not raw or raw.endswith(b"\0"), "truncated Git entries")
    for line in raw.split(b"\0")[:-1]:
        attrs, path = line.split(b"\t", 1)
        mode, value, stage = attrs.decode("ascii").split()
        if index:
            require(stage == "0", "unmerged index")
            oid = value
        else:
            require(value == "blob", "unsupported nested repository")
            oid = stage
        name = os.fsdecode(path)
        require(mode in ("100644", "100755") and name not in result, "linked or ambiguous entry")
        result[name] = mode, oid
    return result


def metadata(root):
    require((root / ".git").exists() and not _link((root / ".git").lstat()), "expected a checkout root")
    head, tree, branch = git(root, "rev-parse", "HEAD", "HEAD^{tree}", "--abbrev-ref", "HEAD").decode().splitlines()
    index = entries(git(root, "ls-files", "--stage", "-z"), index=True)
    extra = git(root, "ls-files", "--others", "--exclude-standard", "-z").split(b"\0")[:-1]
    return head, tree, branch, index, sorted(map(os.fsdecode, extra))


def checkout_endings(root, index, content, algorithm):
    """Do not count the repository's expected CRLF checkout as a local edit."""
    changed = sorted(p for p in index.keys() & content.keys() if index[p] != content[p])
    if not changed:
        return []
    attrs = git(root, "check-attr", "--cached", "-z", "--stdin", "eol",
                data=b"".join(os.fsencode(p) + b"\0" for p in changed)).split(b"\0")
    require(len(attrs) == len(changed) * 3 + 1, "incomplete Git attributes")
    converted = []
    for name, ending in zip(changed, attrs[2::3], strict=True):
        if ending == b"crlf" and index[name][0] == content[name][0]:
            expected = git(root, "cat-file", "blob", index[name][1]).replace(b"\n", b"\r\n")
            digest = object_hash(algorithm, "blob", len(expected))
            digest.update(expected)
            if content[name][1] == digest.hexdigest():
                converted.append(name)
    return converted


def source_identity(info):
    # On Windows CPython 3.12 can report creation time for lstat().st_ctime_ns
    # and change time for fstat().st_ctime_ns on the same unchanged file.
    # Compare creation times across APIs, and change times within each API.
    clock = info.st_ctime_ns
    if sys.platform == "win32":
        clock = getattr(info, "st_birthtime_ns", clock)
    return (info.st_dev, info.st_ino, info.st_mode, info.st_nlink,
            info.st_size, info.st_mtime_ns, clock)


def source_stamp(root, name):
    parts = Path(name).parts
    require(parts and not Path(name).anchor and ".." not in parts, "invalid source path")
    path = root
    try:
        for part in parts:
            path /= part
            info = path.lstat()
            require(not _link(info), "linked source or directory")
    except (FileNotFoundError, NotADirectoryError):
        return None
    require(stat.S_ISREG(info.st_mode), "expected a regular source file")
    return source_identity(info), info.st_ctime_ns


def checkout(root, base):
    root = root.resolve(strict=True)
    info = root.stat()
    identity = hashlib.sha256(os.fsencode(root) + f"\0{info.st_dev}:{info.st_ino}".encode()).hexdigest()
    before = metadata(root)
    head, tree, branch, index, extra = before
    algorithm = "sha1" if len(head) == 40 else "sha256"
    base = base or tree
    require(COMMIT.fullmatch(base), "base must be a full Git tree ID")
    baseline = entries(git(root, "ls-tree", "-rz", "--full-tree", base), index=False)
    require(tree_id(baseline, algorithm) == base, "baseline tree mismatch")
    content, stamps = {}, {}
    for name in sorted(index.keys() | set(extra)):
        stamp = stamps[name] = source_stamp(root, name)
        if stamp is None:
            require(name in index, "untracked source disappeared")
            continue
        with (root / name).open("rb") as stream:
            info = os.fstat(stream.fileno())
            require(source_identity(info) == stamp[0], "source changed while opening")
            digest = object_hash(algorithm, "blob", info.st_size)
            for chunk in iter(lambda: stream.read(256 * 1024), b""):
                digest.update(chunk)
            end = os.fstat(stream.fileno())
            require(_stamp(end) == _stamp(info) and end.st_mode == info.st_mode,
                    "source changed while reading")
        mode = "100755" if info.st_mode & stat.S_IXUSR else "100644"
        if os.name == "nt" and name in index:
            mode = index[name][0]
        content[name] = mode, digest.hexdigest()
    converted = checkout_endings(root, index, content, algorithm)
    require(before == metadata(root) and all(source_stamp(root, n) == s for n, s in stamps.items()),
            "checkout changed during inspection")

    def changes(left, right, exclude=()):
        return {p: list(right[p]) if p in right else None for p in sorted(left.keys() | right.keys())
                if left.get(p) != right.get(p) and p not in exclude}

    return {
        "checkout": identity, "branch": branch, "head": head,
        "base": base, "index": tree_id(index, algorithm), "source": tree_id(content, algorithm),
        "staged": changes(baseline, index), "working": changes(index, content, converted),
        "checkout_crlf": converted, "untracked": extra,
    }


def overlaps(trees):
    owners = defaultdict(list)
    for i, item in enumerate(trees, 1):
        for name in sorted(item["staged"].keys() | item["working"].keys()):
            owners[unicodedata.normalize("NFC", name).casefold()].append([i, name])
    return [group for group in owners.values() if len(group) > 1]


def difference(previous, current):
    require(DIGEST.fullmatch(previous["checkout"]) and all(COMMIT.fullmatch(previous[k])
            for k in ("head", "base", "index", "source")), "invalid tested snapshot")
    changed = [key for key in ("checkout", "branch", "head", "base", "index", "source")
               if previous[key] != current[key]]
    paths = set(previous["checkout_crlf"]) ^ set(current["checkout_crlf"])
    paths.update(set(previous["untracked"]) ^ set(current["untracked"]))
    for key in ("staged", "working"):
        old, new = previous[key], current[key]
        paths.update(name for name in old.keys() | new.keys()
                     if name not in old or name not in new or old[name] != new[name])
    require(all(isinstance(p, str) and p and not Path(p).anchor and ".." not in Path(p).parts
                for p in paths), "invalid snapshot paths")
    return {"changed": changed, "paths": sorted(paths)}


def compare(saved, trees):
    require(isinstance(saved, list) and saved and all(isinstance(item, dict) for item in saved),
            "invalid tested inventory")
    changes = []
    for i, (previous, current) in enumerate(zip_longest(saved, trees), 1):
        if previous is None or current is None:
            changes.append(dict(tree=i, changed=["added" if previous is None else "removed"], paths=[]))
            continue
        diff = difference(previous, current)
        if diff["changed"] or diff["paths"]:
            changes.append(dict(tree=i, **diff))
    return changes


def process_start(pid):
    """Observe only the requested PID. Even a matching timestamp is not a receipt."""
    try:
        if sys.platform == "win32":
            command = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                       f"(Get-Process -Id {pid} -ErrorAction Stop).StartTime.ToUniversalTime().ToString('o')"]
        else:
            command = ["ps", "-p", str(pid), "-o", "lstart=", "-o", "stat="]
        value = subprocess.check_output(command, env=dict(os.environ, LC_ALL="C", TZ="UTC"),
                                        stderr=subprocess.DEVNULL, timeout=5).decode("ascii").strip()
        if sys.platform == "win32":
            return datetime.fromisoformat(value).isoformat()
        start, status = value.rsplit(None, 1)
        if not status.startswith("Z"):
            return datetime.strptime(start, "%a %b %d %H:%M:%S %Y").isoformat() + "Z"
    except (ValueError, OSError, subprocess.SubprocessError):
        pass
    return None


def outstanding(requests, old, source):
    label_pattern = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
    pending = {}
    for label, record in old.items():
        pid, start = record["pid"], record["started"]
        require(label_pattern.fullmatch(label) and type(pid) is int and 0 < pid <= 2**32 - 1
                and record["status"] in ("observed", "unknown", "check-result", "identity-mismatch")
                and DIGEST.fullmatch(record["input"])
                and (start is None or datetime.fromisoformat(start).tzinfo is not None),
                "invalid saved validation")
        changed = record["status"] == "identity-mismatch" or record["input"] != source
        pending[label] = dict(pid=pid, started=start, input=record["input"],
                              status="identity-mismatch" if changed else "check-result")
    seen = set()
    for label, value in requests:
        require(label_pattern.fullmatch(label) and label not in seen,
                "expected distinct validation IDs")
        seen.add(label)
        pid = int(value)
        require(0 < pid <= 2**32 - 1, "invalid PID")
        start = process_start(pid)
        status = "observed" if start else "unknown"
        if label in pending:
            prior = pending[label]
            if (prior["status"] == "identity-mismatch" or prior["pid"] != pid
                    or start and prior["started"] and prior["started"] != start):
                status = "identity-mismatch"
            elif prior["started"] is None:
                status = "unknown"
            # Retain the original observation even if the PID changed owners.
            prior["status"] = status
        else:
            pending[label] = dict(pid=pid, started=start, input=source, status=status)
    return pending


def validation_input(tree):
    target = [tree[key] for key in ("checkout", "branch", "head", "base", "index", "source")]
    return hashlib.sha256(json.dumps(target).encode()).hexdigest()


def inspect(args):
    require(re.fullmatch(TASK, args.task), "invalid task ID")
    trees = [checkout(root, args.base) for root in args.tree]
    require(len({row["checkout"] for row in trees}) == len(trees), "duplicate checkout")
    main = trees[0]
    comparison = None
    pending = {}
    if args.tested:
        saved = parse_evidence_json(args.tested.read_bytes())
        require(saved["task"] == args.task, "tested inventory belongs to another task")
        comparison = compare(saved["trees"], trees)
        pending = saved["outstanding"]
    pending = outstanding(args.pending, pending, validation_input(main))
    shared = overlaps(trees)
    drift = [i for i, row in enumerate(trees, 1) if row["head"] != main["head"] or row["base"] != main["base"]]
    blocked = bool(pending or shared or drift or comparison)
    return dict(task=args.task, trees=trees, overlaps=shared, different_bases=drift, comparison=comparison,
                outstanding=pending, manual_review_required=True, blocked=blocked)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--task", required=True)
    parser.add_argument("--tree", action="append", type=Path, required=True)
    parser.add_argument("--base", help="full Git tree ID of the common staged baseline")
    parser.add_argument("--tested", type=Path, help="inventory captured with the tested inputs")
    parser.add_argument("--pending", nargs=2, metavar=("RUN", "PID"), action="append", default=[])
    args = parser.parse_args(argv)
    try:
        report = inspect(args)
    except InspectionError as exc:
        print(f"Cannot inspect handoff. {exc}", file=sys.stderr)
        return 2
    except (OSError, subprocess.SubprocessError, ValueError, AttributeError, KeyError, IndexError,
            TypeError, OverflowError, RecursionError):
        print("Cannot verify checkout, saved inventory or validation identity.", file=sys.stderr)
        return 2
    print(json.dumps(report, sort_keys=True, indent=2))
    return int(report["blocked"])


if __name__ == "__main__":
    sys.exit(main())
