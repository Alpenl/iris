"""Isolated CPU probe of two local binary word2vec searches. No product grants."""
import argparse
from contextlib import ExitStack, contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import re
import runpy
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))
import test_component_probe as isolation

sample = runpy.run_path(str(SCRIPTS / "benchmark-plugin-v2.py"))["sample_process_metrics"]
BLOCK = 1 << 20
RESERVE = 16 << 20  # scheduling reservation per CPU worker, not a measured RSS
REPLY = struct.Struct("<QQdQQ")
Y4M = b"YUV4MPEG2 W1280 H720 F30:1 Ip A1:1 C420jpeg\n"
FRAME = b"FRAME\n"
PIXELS = 1280 * 720
PLAY_BYTES = len(Y4M) + 30 * (len(FRAME) + PIXELS * 3 // 2)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def admit(args, home):
    require(args.device == "cpu", "unsupported device, no fallback")
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._+-]{0,127}", args.license)
            and args.accept_license == args.license, "license not accepted")
    require(re.fullmatch("[a-f0-9]{64}", args.sha256) and 0 < args.bytes <= 8 << 30,
            "invalid expected digest or length")
    require(args.memory_mib > 0 and args.disk_mib > 0, "invalid budget")
    disk = args.bytes + (PLAY_BYTES if args.playback else 0)
    require(disk <= (args.disk_mib << 20) and disk <= shutil.disk_usage(home).free,
            "insufficient staging space")
    slots = min(2, os.cpu_count() or 1, (args.memory_mib << 20) // RESERVE)
    require(slots > 0, "insufficient worker budget")
    require(isolation.supported(), "native isolation unavailable")
    return slots


def stage(args, dst):
    # Do not reopen the selected path for either search. A replacement or a
    # partial read cannot affect an already verified, private snapshot.
    path = args.model
    require(path.is_absolute() and not str(path).startswith(("//", "\\\\")),
            "select an absolute local path")
    before = path.lstat()
    require(stat.S_ISREG(before.st_mode) and before.st_size == args.bytes
            and not (getattr(before, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT),
            "not the selected regular file")
    digest = hashlib.sha256()
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as source:
        require(os.path.samestat(before, os.fstat(source.fileno())), "model replaced")
        while dst.tell() < args.bytes:
            block = source.read(min(BLOCK, args.bytes - dst.tell()))
            require(block and dst.write(block) == len(block), "short model")
            digest.update(block)
        after = os.fstat(source.fileno())
        require(not source.read(1) and os.path.samestat(after, path.lstat())
                and before.st_mtime_ns == after.st_mtime_ns and digest.hexdigest() == args.sha256,
                "model changed or unapproved")
    dst.seek(0)
    header = dst.readline(64)
    require(re.fullmatch(rb"[1-9][0-9]{0,9} [1-9][0-9]{0,3}\n", header), "invalid word2vec header")
    rows, width = map(int, header.split())
    size = args.bytes - len(header)
    require(1 <= width <= 4096 and rows >= 2 and rows * (3 + width * 4) <= size <= rows * (514 + width * 4),
            "invalid embedding shape")
    require(all(0 <= n < rows for n in args.rows) and args.rows[0] != args.rows[1],
            "choose two distinct zero-based rows")
    return size, rows, width


@contextmanager
def engine(home):
    worker = home / ("vectors.exe" if os.name == "nt" else "vectors")
    (home / "neighbor").write_bytes(b"unrelated")
    subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-Copt-level=2", "-Cstrip=symbols",
                    "tests/probes/model/worker.rs", "-o", worker], cwd=ROOT, check=True, timeout=60,
                   env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))
    with ExitStack() as stack:
        sid = stack.enter_context(isolation.windows.profile(worker)) if os.name == "nt" else None
        yield worker, sid


def write(child, message):
    view = memoryview(message)
    while view:
        sent = child.stdin.write(view)
        require(sent, "worker input closed")
        view = view[sent:]
    child.stdin.flush()


def receive(child, count):
    message = isolation.read_pipe(child.stdout, count, timeout=5, phase="model slice")
    require(len(message) == count, "worker refused the input or stopped")
    return message


def expect(child, byte):
    require(receive(child, 1) == byte, "unexpected worker state")


def reap(child):
    if child.poll() is None:
        child.kill()
    child.wait(timeout=3)


def metrics(child):
    proc = SimpleNamespace(_handle=child.handle) if os.name == "nt" else child
    return sample(proc)


def playback(home, workers):
    """Observe a real frame before applying pressure. No GUI, audio or user media."""
    binary = shutil.which("mpv")
    require(binary, "mpv unavailable")
    args = [binary, "--no-config", "--vo=null", "--ao=null", "--hwdec=no", "--no-osc",
            "--no-load-scripts", "--no-ytdl", "--no-input-default-bindings", "--no-sub-auto",
            "--no-audio-file-auto", "--no-resume-playback", "--no-save-position-on-quit",
            "--term-status-msg=IRIS_${estimated-frame-number}_DROP_${frame-drop-count}", "-"]
    env = {"HOME": str(home), "TMPDIR": str(home)}
    if os.name == "nt":
        env.update(SystemRoot=os.environ["SystemRoot"], USERPROFILE=str(home), TEMP=str(home), TMP=str(home))
    with tempfile.TemporaryFile(dir=home) as clip:
        clip.write(Y4M)
        for i in range(30):
            clip.write(FRAME + bytes([96 + i]) * PIXELS + b"\x80" * (PIXELS // 2))
        clip.seek(0)
        file_bytes = os.fstat(clip.fileno()).st_size
        require(file_bytes == PLAY_BYTES, "incomplete playback sample")
        with subprocess.Popen(args, cwd=home, env=env, stdin=clip, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT) as player:
            try:
                log = bytearray()
                while b"IRIS_0_DROP_0" not in log:
                    require(len(log) < 2048, "first playback frame not observed")
                    log.extend(receive(player, 1))
                before = [metrics(c)[2] for c in workers]
                for child in workers:
                    write(child, b"P")
                    expect(child, b"W")
                require(player.poll() is None, "no overlap with playback")
                log.extend(isolation.read_pipe(player.stdout, 4096, timeout=5, phase="playback"))
                require(player.wait(timeout=3) == 0 and len(log) < 4096, "incomplete playback")
                after = [metrics(c)[2] for c in workers]
            finally:
                reap(player)
    frames = [(int(i), int(n)) for i, n in re.findall(rb"IRIS_(\d+)_DROP_(\d+)", log)]
    require(frames and frames[0][0] == 0 and frames[-1][0] == 29, "incomplete frame range")
    return dict(backend="mpv null output", raw_pixels_bps=PIXELS * 12 * 30,
                frames_observed=len(set(i for i, _ in frames)), dropped=max(n for _, n in frames),
                waiting_workers=len(workers), clip_file_bytes=file_bytes,
                worker_cpu_seconds_sampled=[b - a if None not in (a, b) else None
                                            for a, b in zip(before, after)])


def batch(args, engine_info, source, shape, indices):
    """Each child owns its private query. No credit is returned before wait()."""
    binary, sid = engine_info
    size, rows, width = shape
    start = time.monotonic()
    active = {}
    jobs = {i: dict(query=args.rows[i], cpu_seconds_sampled=None) for i in indices}
    times = {}
    overlap = {}
    peak = 0
    player = None

    def measure():
        nonlocal peak
        total = 0
        for i, child in active.items():
            rss, _, cpu = metrics(child)
            require(rss, "worker memory unavailable")
            total += rss
            if cpu is not None:
                jobs[i]["cpu_seconds_sampled"] = cpu
        peak = max(peak, total)
        require(peak <= args.memory_mib << 20, "worker memory budget exceeded")

    with ExitStack() as cleanup:
        for i in indices:
            argv = list(map(str, (size, rows, width, args.rows[i], i)))
            child = cleanup.enter_context(isolation.start_worker(binary, argv, control=False, sid=sid))
            cleanup.callback(reap, child)
            expect(child, b"D")
            active[i] = child
            if i == 1:
                # Explicit interaction preempts just the background request.
                write(child, b"I")
                expect(child, b"W")
        measure()
        for phase in ("validate", "infer"):
            infer = phase == "infer"
            then = measured = time.monotonic()
            overlap[phase] = 0
            source.seek(0)
            digest = hashlib.sha256(source.read(args.bytes - size))
            progress = {i: 0 for i in active}
            for offset in range(0, size, BLOCK):
                require(time.monotonic() - start < 300, "probe deadline exceeded")
                # A multi-block model yields between real inference slices.
                # A one-block search or cancellation yields before starting.
                pause_at = BLOCK if size > BLOCK and args.action == "complete" else 0
                if infer and args.playback and offset == pause_at:
                    player = playback(binary.parent, active.values())
                    player["rows_before_wait"] = list(progress.values())
                count = min(BLOCK, size - offset)
                data = source.read(count)
                require(len(data) == count, "short staged model")
                digest.update(data)
                # Stage each block first. Both workers must get their turn
                # before the host waits for either one's calculation.
                for child in active.values():
                    write(child, b"R")
                    expect(child, b"R")
                    write(child, data)
                    expect(child, b"A")
                for child in active.values():
                    write(child, b"G")
                if infer and offset == 0:
                    for i in list(active):
                        if args.action == "revoke" or (args.action == "cancel-first" and i == 0):
                            child = active.pop(i)
                            child.terminate()
                            require(child.wait(timeout=3) != 0, "stop was not acknowledged")
                            jobs[i]["stopped"] = args.action
                if not active:
                    break
                spans = []
                for i, child in active.items():
                    seen, match, score, begin, end = REPLY.unpack(receive(child, REPLY.size))
                    require(progress[i] <= seen <= rows and begin <= end, "invalid slice receipt")
                    progress[i] = seen
                    spans.append((begin, end))
                    final = offset + count == size
                    if final:
                        require(seen == rows, "wrong row count")
                    if final and infer:
                        require(match < rows and match != args.rows[i] and math.isfinite(score)
                                and -1 <= score <= 1, "invalid neighbour")
                        jobs[i].update(neighbour=match, cosine=score)
                    else:
                        require((match, score) == (0, 0.0), "premature result")
                if len(spans) == 2:
                    overlap[phase] += max(0, min(b for _, b in spans) - max(a for a, _ in spans))
                if time.monotonic() - measured >= 0.1:
                    measure()
                    measured = time.monotonic()
            if active:
                require(digest.hexdigest() == args.sha256, "staged model changed")
                measure()
            times[phase] = round((time.monotonic() - then) * 1000, 3)
        for child in active.values():
            write(child, b"Q")
            require(child.wait(timeout=3) == 0 and not isolation.read_pipe(child.stdout, 1),
                    "worker did not close")
    return dict(jobs=list(jobs.values()), playback=player, elapsed_ms=times,
                peak_sampled_worker_rss_bytes=peak, slice_wall_overlap_ns=overlap,
                workers_reaped=len(jobs))


def run(args):
    with tempfile.TemporaryDirectory() as directory:
        home = Path(directory).resolve()
        slots = admit(args, home)
        with tempfile.TemporaryFile(dir=home) as snapshot:
            shape = stage(args, snapshot)
            disk = os.fstat(snapshot.fileno()).st_size
            require(disk == args.bytes, "incomplete staged model")
            with engine(home) as info:
                worker_digest = hashlib.sha256(info[0].read_bytes()).hexdigest()
                groups = []
                for first in range(0, 2, slots):
                    indices = range(first, min(2, first + slots))
                    groups.append(batch(args, info, snapshot, shape, indices))
                    if args.action == "revoke":
                        break  # queued work cannot outlive this model authorization
    clip = max((g["playback"] or {}).get("clip_file_bytes", 0) for g in groups)
    return dict(scope="isolated CPU, binary word2vec, two private queries", device=args.device,
                worker_sha256=worker_digest, input_sha256=args.sha256, input_bytes=args.bytes,
                rows=shape[1], dimensions=shape[2], worker_slots=slots, batches=groups,
                model_unloaded=snapshot.closed, gpu_memory_bytes=None,
                peak_model_and_clip_file_bytes=disk + clip,
                limits="Worker RSS and CPU sampled per phase and at slice boundaries. "
                       "Disk is logical staged file length. No GPU, display, Iris UI or licensing verdict.")


def parser():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--model", type=Path, required=True)
    cli.add_argument("--sha256", required=True, help="independently approved lowercase model digest")
    cli.add_argument("--bytes", type=int, required=True)
    cli.add_argument("--license", required=True, help="approved license identifier")
    cli.add_argument("--accept-license", required=True, help="repeat the license only if authorized")
    cli.add_argument("--rows", type=int, nargs=2, required=True, help="two distinct zero-based query rows")
    cli.add_argument("--device", required=True, help="only cpu is available")
    cli.add_argument("--disk-mib", type=int, required=True, help="model and optional generated clip")
    cli.add_argument("--memory-mib", type=int, required=True, help="worker reservation and sampled RSS cap")
    cli.add_argument("--playback", action="store_true", help="also run installed mpv with null output")
    cli.add_argument("--action", choices=("complete", "cancel-first", "revoke"), default="complete")
    return cli


if __name__ == "__main__":
    options = parser().parse_args()
    try:
        print(json.dumps(run(options), allow_nan=False, indent=2))
    except (ValueError, OSError, RuntimeError, subprocess.SubprocessError) as error:
        # Paths and model text do not belong in a shared report.
        reason = str(error) if type(error) is ValueError else type(error).__name__
        sys.exit(f"model probe refused ({reason})")
