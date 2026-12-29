"""Inventory local Git worktrees. Only completed, private rustc caches can be unlinked."""
from collections import Counter, defaultdict
from contextlib import ExitStack, contextmanager
import hashlib
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tomllib

GIB = 1 << 30
MIN_BINARY = 1 << 20
HASH_BUDGET = 8 * GIB
MAX_ENTRIES = 500_000
TARGET_ENV = ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")
LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
SESSION = re.compile(r"(s-[0-9a-z]{10}-[0-9a-z]{7})-[0-9a-z]{25}")
TABLES = {"dep-graph.bin", "query-cache.bin", "work-products.bin"}


def register(commands):
    commands.add_parser("disk", help="Inspect build space, active files and duplicate binaries across worktrees")
    clean = commands.add_parser("clean", allow_abbrev=False, help="Preview unused local Iris incremental caches")
    mode = clean.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="Only list candidates (default)")
    mode.add_argument("--apply", action="store_true", help="Remove verified idle sessions in this checkout only")


def check_build_space(root: Path):
    """Check the output volumes even before Cargo creates the requested directories."""
    value = os.environ.get("IRIS_MIN_FREE_GIB", "2")
    if not re.fullmatch(r"[0-9]{1,6}", value):
        raise ValueError("IRIS_MIN_FREE_GIB must be a non-negative integer")
    minimum = int(value)
    if not minimum:
        return
    target = os.environ.get("CARGO_TARGET_DIR") or os.environ.get("CARGO_BUILD_TARGET_DIR") or "target"
    for folder in {target, os.environ.get("CARGO_BUILD_BUILD_DIR") or target}:
        path = root / folder
        while True:
            try:
                free = shutil.disk_usage(path).free
                break
            except FileNotFoundError:
                if path.parent == path or os.path.lexists(path):
                    raise
                path = path.parent
        if free < minimum * GIB:
            raise ValueError(f"Only {free / GIB:.2f} GiB free for Cargo, need {minimum} GiB. "
                             "Inspect with scripts/dev.py disk or clean --dry-run.")


def _git(root, *args):
    env = {key: val for key, val in os.environ.items() if not key.startswith("GIT_")}
    return subprocess.check_output(["git", "--no-optional-locks", *args], cwd=root, env=env,
                                   stderr=subprocess.DEVNULL, timeout=30)


def _link(info):
    return stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT


def _trees(root):
    common = ("rev-parse", "--path-format=absolute", "--git-common-dir")
    repo = _git(root, *common)
    for field in _git(root, "worktree", "list", "--porcelain", "-z").split(b"\0"):
        if field.startswith(b"worktree "):
            tree = Path(os.fsdecode(field[9:]))
            # A stale entry may now contain a different checkout. Reject junctions too.
            try:
                if (tree.is_absolute() and not any(_link(p.lstat()) for p in [*reversed(tree.parents), tree, tree / ".git"])
                        and _git(tree, *common) == repo):
                    yield tree
                    continue
            except (OSError, subprocess.SubprocessError):
                pass
            print(f"Skipped unverifiable worktree {str(tree)!r}")


def _identity(info):
    return info.st_dev, info.st_ino


def _stamp(info):
    return _identity(info), info.st_size, info.st_nlink, info.st_mtime_ns, info.st_ctime_ns


def _active():
    """Ask only for device/inode IDs. A known open descriptor detects unusable lsof output."""
    try:
        with open(__file__, "rb") as sentinel:
            result = subprocess.run(["lsof", "-nP", "-F0Di"], capture_output=True, timeout=20)
            files = {(int(device, 16), int(inode)) for device, inode in
                     re.findall(rb"\x00D(0x[0-9a-fA-F]+)\x00i([0-9]+)\x00", result.stdout)}
            if not result.returncode and not result.stderr and _identity(os.fstat(sentinel.fileno())) in files:
                return files
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def _binary(name: str):
    return re.fullmatch(r"target/debug/(?:iris|deps/[\w]+-[0-9a-f]{16}|"
                        r"build/[\w-]+/[0-9a-f]{16}/out/[\w]+(?:-[0-9a-f]{16})?)(?:\.exe)?", name)


def _inventory(tree, active, seen, binaries, *, local=False):
    sizes, unsafe, busy = Counter(), Counter(), []
    device = tree.stat().st_dev
    todo = [tree / "target"] if local else [tree / "target", tree / "out"]
    entries = 0
    while todo:
        path = todo.pop()
        entries += 1
        if entries > MAX_ENTRIES:
            unsafe["entry-limit"] += 1
            break
        try:
            info = path.lstat()
            rel = path.relative_to(tree)
            if _link(info):
                unsafe["links"] += 1
            elif info.st_dev != device or len(rel.parts) > 32:
                unsafe["boundary"] += 1
            elif stat.S_ISDIR(info.st_mode):
                if os.path.lexists(path / ".git"):
                    unsafe["nested-git"] += 1
                else:
                    with os.scandir(path) as children:
                        for child in children:
                            if entries + len(todo) >= MAX_ENTRIES:
                                unsafe["entry-limit"] += 1
                                break
                            todo.append(path / child.name)
            elif stat.S_ISREG(info.st_mode):
                key = _identity(info)
                if active is not None and key in active:
                    busy.append(rel.as_posix())
                if info.st_nlink > 1:
                    unsafe["hardlinks"] += 1
                if key in seen:
                    continue
                seen.add(key)
                category = rel.parts[0]
                if category == "target" and len(rel.parts) > 2:
                    if rel.parts[1] in ("debug", "release", "v2-ci", "v2-contracts", "deps", "plugin-v2"):
                        category += "/" + rel.parts[1]
                    if category == "target/debug" and len(rel.parts) > 3 and rel.parts[2] in ("incremental", "deps", "build"):
                        category += "/" + rel.parts[2]
                sizes[category] += info.st_size
                if info.st_size >= MIN_BINARY and _binary(rel.as_posix()):
                    binaries[info.st_size].append((path, _stamp(info)))
            else:
                unsafe["special"] += 1
        except FileNotFoundError:
            if path.parent != tree:
                unsafe["changed"] += 1
        except OSError:
            unsafe["unreadable"] += 1
    state = "unknown" if active is None else str(len(busy))
    print(f"{str(tree)!r}  {sum(sizes.values())} bytes  active={state}  "
          + " ".join(f"{k}={v}" for k, v in sorted(unsafe.items())))
    print("  " + "  ".join(f"{k}={v}" for k, v in sorted(sizes.items())))
    for name in busy[:20]:
        print(f"  in use {name!r}")
    return unsafe, busy


def _duplicates(binaries):
    budget = HASH_BUDGET
    for size, group in sorted(binaries.items(), reverse=True):
        if len(group) < 2:
            continue
        by_digest = defaultdict(list)
        for path, stamp in group:
            if size > budget:
                print("Partial duplicate search (hash limit reached)")
                return
            budget -= size
            try:
                if any(_link(p.lstat()) for p in (path, *path.parents)) or _stamp(path.lstat()) != stamp:
                    raise ValueError
                with path.open("rb") as stream:
                    # Path and handle stamps can differ on Windows. Compare
                    # each with itself across the read, and keep the POSIX
                    # inode match. This report never authorizes deletion.
                    opened = _stamp(os.fstat(stream.fileno()))
                    if opened[1] != size or (os.name != "nt" and opened != stamp):
                        raise ValueError
                    digest = hashlib.file_digest(stream, "sha256").hexdigest()
                    if _stamp(os.fstat(stream.fileno())) != opened or _stamp(path.lstat()) != stamp:
                        raise ValueError
                by_digest[digest].append(path)
            except (OSError, ValueError):
                print(f"Skipped changed or unreadable binary {str(path)!r}")
        for digest, copies in by_digest.items():
            if len(copies) > 1:
                print(f"Duplicate debug/test binary {size} bytes each  sha256={digest}  (kept)")
                for path in copies:
                    print(f"  {str(path)!r}")


@contextmanager
def _opened(parent, name, *, folder=False, lock=False):
    flags = (os.O_RDWR if lock else os.O_RDONLY) | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(name, flags | (os.O_DIRECTORY if folder else 0), dir_fd=parent)
    try:
        info = os.fstat(fd)
        if parent is not None and info.st_dev != os.fstat(parent).st_dev:
            raise ValueError("filesystem boundary")
        if not folder and (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_uid != os.getuid()):
            raise ValueError("expected a private regular file")
        if lock:
            import fcntl
            if info.st_size:
                raise ValueError("unexpected lock file")
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                if sys.platform.startswith("linux"):  # On macOS the two lock families conflict.
                    fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise ValueError(f"active build lock {name}") from error
        yield fd
    finally:
        os.close(fd)


def _read(parent, name, limit):
    with _opened(parent, name) as fd:
        if os.fstat(fd).st_size > limit:
            raise ValueError("unexpectedly large cache metadata")
        return os.read(fd, limit)


def _session(fd):
    """Reject the whole session on unknown entries. Never recursively remove a directory."""
    names = set(os.listdir(fd))
    if not TABLES <= names:
        return None
    products = _read(fd, "work-products.bin", 16 << 20)
    if names - TABLES != {os.fsdecode(n) for n in re.findall(rb"[0-9a-z]{25}\.o", products)}:
        return None
    files = {}
    for name in sorted(names, key=lambda n: (n != "dep-graph.bin", n)):
        with _opened(fd, name) as stream:
            header = os.read(stream, 48)
            if name in TABLES:
                if not re.match(rb"RSIC\x00\x00.\d+\.\d+\.\d+ \([0-9a-f]{9} \d{4}-\d{2}-\d{2}\)", header):
                    return None
            elif header[:4] not in (b"\xcf\xfa\xed\xfe", b"\x7fELF"):
                return None
            files[name] = _stamp(os.fstat(stream))
    return files


def _sessions(stack, debug, crates, locks):
    result = []
    incremental = stack.enter_context(_opened(debug, "incremental", folder=True))
    for crate in sorted(os.listdir(incremental)):
        name, _, suffix = crate.rpartition("-")
        if name not in crates or not re.fullmatch("[0-9a-z]{13}", suffix):
            continue
        with _opened(incremental, crate, folder=True) as parent:
            for session in sorted(os.listdir(parent)):
                match = SESSION.fullmatch(session)
                if not match:
                    continue
                lock = stack.enter_context(_opened(parent, match[1] + ".lock", lock=True))
                locks.add(_identity(os.fstat(lock)))
                fd = stack.enter_context(_opened(parent, session, folder=True))
                files = _session(fd)
                if files:
                    result.append((Path("target/debug/incremental") / crate / session, fd, files))
    return result


def _records(root):
    import acceptance_report as report

    if report.ROOT != root:
        raise ValueError("unverified acceptance root")
    records = report.collect(root / "target")["records"]
    if any(row["status"] == "invalid" for row in records.values()):
        raise ValueError("invalid evidence, run scripts/dev.py report")
    return records


def _clean(root, trees, apply):
    print("Apply" if apply else "Dry run (no changes)")
    if os.name != "posix" or not hasattr(os, "O_NOFOLLOW"):
        raise ValueError("safe cleanup unavailable on this platform")
    if any(os.environ.get(k) for k in (*TARGET_ENV, "IRIS_V2_PREBUILT_FIXTURES")):
        raise ValueError("custom/shared targets or fixtures are protected")
    if any(os.path.lexists(tree / "target") and _link((tree / "target").lstat()) for tree in trees):
        raise ValueError("linked or shared worktree target")
    if not os.path.lexists(root / "target"):
        print("No local target")
        return
    active = _active()
    if active is None:
        raise ValueError("lsof could not verify open files")
    seen = set()
    flags, busy = _inventory(root, active, seen, defaultdict(list), local=True)
    if busy or flags.keys() - {"hardlinks"}:
        raise ValueError("target in use, linked, changed or unreadable")
    if not (root / "target/debug/incremental").is_dir():
        print("No incremental caches")
        return
    if _git(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "target/debug/incremental"):
        raise ValueError("tracked or unignored cache contents")
    _git(root, "check-ignore", "-q", "--", "target/debug/incremental")
    with ExitStack() as stack:
        checkout = stack.enter_context(_opened(None, root, folder=True))
        manifest = tomllib.loads(_read(checkout, "Cargo.toml", 1 << 20).decode("utf-8"))
        members = manifest.get("workspace", {}).get("members", [])
        crates = {member.split("/")[1].replace("-", "_") for member in members
                  if isinstance(member, str) and re.fullmatch(r"crates/iris(?:-[a-z]+)*", member)}
        if "apps/desktop" in members:
            crates.add("iris")
        if "iris" not in crates or "crates/iris" in members:
            raise ValueError("unverified Iris workspace")
        target = stack.enter_context(_opened(checkout, "target", folder=True))
        debug = stack.enter_context(_opened(target, "debug", folder=True))
        locks = {_identity(os.fstat(stack.enter_context(_opened(debug, name, lock=True)))) for name in LOCKS}
        if not _read(target, "CACHEDIR.TAG", 4096).startswith(b"Signature: 8a477f597d28d172789f06886806bc55\n"):
            raise ValueError("unrecognized Cargo cache")
        # A copied or borrowed build tree can contain equally valid rustc signatures.
        dep_info = _read(debug, "iris.d", 4 << 20).replace(b"\\ ", b" ")
        if (not dep_info.startswith(os.fsencode(root / "target/debug/iris") + b": ")
                or os.fsencode(root / "apps/desktop/src/main.rs") not in dep_info):
            raise ValueError("cannot verify local Iris build origin")
        sessions = _sessions(stack, debug, crates, locks)
        for relative, _, files in sessions:
            print(f"Candidate {relative}  {sum(item[1] for item in files.values())} bytes")
        print(f"{len(sessions)} complete incremental sessions. Binaries, dependencies and receipts kept.")
        if not apply or not sessions:
            return
        before = _records(root)
        now = _active()
        candidates = {stamp[0] for _, _, files in sessions for stamp in files.values()}
        if now is None or not candidates <= seen or (seen - locks) & now:
            raise ValueError("target became active or open files unavailable")
        try:
            for relative, fd, files in sessions:
                if (_identity((root / relative).lstat()) != _identity(os.fstat(fd))
                        or _session(fd) != files):
                    raise ValueError("cache changed before removal")
                for name, stamp in files.items():
                    if _stamp(os.stat(name, dir_fd=fd, follow_symlinks=False)) != stamp:
                        raise ValueError("cache file changed before removal")
                    os.unlink(name, dir_fd=fd)
        finally:
            if _records(root) != before:
                raise ValueError("acceptance evidence changed during cleanup")
            count = sum(row["status"] != "not_run" for row in before.values())
            print(f"Acceptance evidence unchanged ({count} records present)")


def execute(args, root: Path) -> int:
    try:
        trees = list(_trees(root))
        if root not in trees:
            raise ValueError("unverified Git checkout")
        before = shutil.disk_usage(root).free
        print(f"Free before {before} bytes. Logical file sizes count hard links once. "
              "APFS clones may share storage.")
        if args.action == "disk":
            active, seen, binaries = _active(), set(), defaultdict(list)
            for tree in trees:
                _inventory(tree, active, seen, binaries)
            _duplicates(binaries)
        elif args.action == "clean":
            try:
                _clean(root, trees, args.apply)
            finally:
                print(f"Free after {shutil.disk_usage(root).free} bytes")
        return 0
    except KeyboardInterrupt:
        print("Cancelled", file=sys.stderr)
        return 130
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"dev {args.action} stopped: {error}", file=sys.stderr)
        return 1
