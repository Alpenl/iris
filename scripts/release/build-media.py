#!/usr/bin/env python3
"""Pinned LGPL media SDK. Run on macOS, Linux cross-host, or Windows/MSYS2.

Prerequisites: Python >=3.12, Meson 1.7.0, CMake >=3.27, Ninja, pkg-config,
make, nasm (x86_64), and a POSIX sh. macOS also needs Xcode command line tools.
Windows native builds need MSYS2 sh/make/pkgconf in PATH, NOT MSYS2 media libs.
The Windows target uses checksum-pinned LLVM-MinGW, including on Linux/WSL.
"""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
from pathlib import PureWindowsPath
import platform
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tarfile
import urllib.parse
import urllib.request
import zipfile

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[2]
LOCK = ROOT / "scripts/release/sources.lock.json"
SOURCE_LICENSES = frozenset({
    "LGPL-2.1-only", "LGPL-2.1-or-later", "FTL", "MIT", "ISC", "BSD-2-Clause",
    "BSD-3-Clause", "Zlib", "Apache-2.0", "Apache-2.0 WITH LLVM-exception",
    "BSD-3-Clause AND MIT AND Apache-2.0", "Apache-2.0 OR MIT",
    "MIT AND Apache-2.0", "ZPL-2.1 AND BSD-3-Clause AND MIT",
})


def https_url(value):
    url = urllib.parse.urlsplit(value)
    if url.scheme != "https" or not url.hostname or url.username is not None or url.password is not None or url.fragment:
        raise RuntimeError(f"An HTTPS URL without user info or fragments is required: {value!r}")
    return url


def validate_lock(lock):
    def validate_pin(name, pin):
        if not re.fullmatch(r"[0-9a-f]{64}", pin["sha256"]):
            raise RuntimeError(f"Invalid source checksum: {name}")
        return https_url(pin["url"])

    for name, pin in lock["sources"].items():
        url = validate_pin(name, pin)
        revision = pin["revision"]
        if not re.fullmatch(r"[0-9a-f]{40}", revision) or not url.path.endswith("/" + revision) or url.query:
            raise RuntimeError(f"Source URL must point to a full revision: {name}")
        if pin["license"] not in SOURCE_LICENSES:
            raise RuntimeError(f"Disallowed source license: {name}: {pin['license']}")
    for name in ("windows_toolchain", "linux_windows_toolchain"):
        validate_pin(name, lock[name])


class HttpsRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        https_url(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def run(args, cwd=None, env=None):
    print("+", shlex.join(map(str, args)), flush=True)
    result = subprocess.run(list(map(str, args)), cwd=cwd, env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, encoding="utf-8", errors="replace")
    if result.returncode:
        print(result.stdout, file=sys.stderr, flush=True)
        raise subprocess.CalledProcessError(result.returncode, args, output=result.stdout)
    return result.stdout


def download(pin, destination):
    if not destination.exists():
        client = urllib.request.build_opener(HttpsRedirect())
        with client.open(pin["url"], timeout=180) as response, destination.open("wb") as out:
            shutil.copyfileobj(response, out)
    with destination.open("rb") as fh:
        digest = hashlib.file_digest(fh, "sha256").hexdigest()
    if digest != pin["sha256"]:
        raise RuntimeError(f"Checksum mismatch: {destination}: {digest}")


def extract(archive, destination, strip_root=True):
    destination.mkdir(parents=True)
    if zipfile.is_zipfile(archive):
        destination = destination.resolve()
        with zipfile.ZipFile(archive) as z:
            entries = []
            seen = {}
            for info in z.infolist():
                name = info.filename
                if not name or "\x00" in name or "\\" in name:
                    raise RuntimeError(f"Unsafe ZIP member path: {name!r}")
                is_directory = info.is_dir() or name.endswith("/")
                path_name = name[:-1] if is_directory else name
                if not path_name or path_name.startswith("/"):
                    raise RuntimeError(f"Unsafe ZIP member path: {name!r}")
                windows_name = PureWindowsPath(path_name)
                if windows_name.drive or windows_name.is_absolute():
                    raise RuntimeError(f"Unsafe ZIP member path: {name!r}")
                parts = path_name.split("/")
                if any(part in ("", ".", "..") for part in parts):
                    raise RuntimeError(f"Unsafe ZIP member path: {name!r}")
                mode = (info.external_attr >> 16) & 0xFFFF
                if stat.S_ISLNK(mode):
                    raise RuntimeError(f"Unexpected symlink in ZIP member: {name!r}")
                if strip_root:
                    parts = parts[1:]
                if not parts:
                    continue
                target = (destination / Path(*parts)).resolve()
                if not target.is_relative_to(destination):
                    raise RuntimeError(f"Unsafe ZIP member path: {name!r}")
                key = "/".join(part.casefold() for part in parts)
                if key in seen:
                    raise RuntimeError(f"Duplicate ZIP member path: {name!r}")
                if any(key.startswith(prefix + "/") for prefix, is_dir in seen.items() if not is_dir):
                    raise RuntimeError(f"ZIP member has a file parent: {name!r}")
                if not is_directory and any(existing.startswith(key + "/") for existing in seen):
                    raise RuntimeError(f"ZIP member is a file parent: {name!r}")
                seen[key] = is_directory
                entries.append((info, target, is_directory))
            for info, target, is_directory in entries:
                if is_directory:
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                with z.open(info) as source, target.open("wb") as output:
                    shutil.copyfileobj(source, output)
        return
    with tarfile.open(archive) as tar:
        members = tar.getmembers()
        for member in members:
            if strip_root:
                member.name = member.name.partition("/")[2]
        tar.extractall(destination, members=[m for m in members if m.name], filter="data")


def source_archive(source, destination, epoch):
    def normalize(info):
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = epoch
        return info
    with destination.open("wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=epoch) as gz:
        with tarfile.open(fileobj=gz, mode="w") as tar:
            for item in sorted(source.rglob("*")):
                if item.is_file() or item.is_symlink():
                    tar.add(item, arcname=str(item.relative_to(source)), recursive=False, filter=normalize)


# --resume reuses the extracted sources. Fail on a changed or ambiguous site.
def adapt_mpv(text, upstream, embedded, feature):
    if text.count(upstream) + text.count(embedded) != 1:
        raise RuntimeError(f"Review the pinned mpv {feature} source")
    return text.replace(upstream, embedded)


def prepare_mpv_track_switch(mpv):
    # mpv d11ffba on both targets. Keep the exact changes in the archived sources.
    seek = "    in->seek_flags = SEEK_HR;\n    in->seek_pts = start_ts;"
    for path, changes in (
        # Requesting the first packet can precede execute_seek(). Retire the
        # old prefetch EOF under the same lock as the new refresh seek.
        (mpv / "demux/demux.c", [
            (f"    in->seeking = true;\n{seek}",
             f"    in->seeking = true;\n    in->eof = false;\n{seek}"),
        ]),
        # A paused clock must not subtract the discarded output's saved latency.
        (mpv / "audio/out/buffer.c", [
            # Both WASAPI and CoreAudio pull a full device buffer. Pausing on
            # the last read clips even a whole short sound after silent priming.
            ("""    if (pos > 0)
        p->end_time_ns = out_time_ns;

    if (pos < samples && p->playing && !p->paused) {""",
             """    // A short read can leave media queued. At startup the device clock
    // can stand still between callbacks, so use its latest presentation
    // time and subtract all silence submitted since the last media frame.
    if (p->playing && !p->paused && (pos > 0 || p->end_time_ns)) {
        if (pos > 0)
            p->trailing_silence = 0;
        p->trailing_silence += samples - pos;
        double padding = p->trailing_silence / (double)ao->samplerate;
        p->end_time_ns = out_time_ns - MP_TIME_S_TO_NS(padding);
    }

    if (pos < samples && p->playing && !p->paused && p->end_time_ns <= mp_time_ns()) {"""),
            ("    p->hw_paused = false;\n    p->end_time_ns = 0;",
             "    p->hw_paused = false;\n    p->prepause_state = (struct mp_pcm_state){0};\n    p->end_time_ns = 0;"),
            # Pull outputs either keep their samples (WASAPI) or reset
            # the device (CoreAudio). Neither delay ticks while paused.
            ("""    int64_t end_time_ns;        // absolute output time of last played sample
    int64_t queued_time_ns;     // duration of samples that have been queued to
                                // the device but have not been played.
                                // This field is only set in ao_set_paused(),
                                // and is considered as a temporary solution;
                                // DO NOT USE IT IN OTHER PLACES.""",
             "    int64_t end_time_ns; // absolute output time, or remaining duration while hw_paused\n"
             "    int64_t trailing_silence; // number of padded samples after the last media frame"),
            ("        int64_t now = mp_time_ns();",
             "        int64_t now = p->hw_paused ? 0 : mp_time_ns();"),
            ("""                is_hw_paused = p->hw_paused = !!ao->driver->set_pause;
            }""",
             """                is_hw_paused = p->hw_paused = !!ao->driver->set_pause;
                p->end_time_ns = is_hw_paused ? p->end_time_ns - mp_time_ns() : 0;
            }"""),
            ("""            is_hw_paused = p->hw_paused;
            p->hw_paused = false;""",
             """            is_hw_paused = p->hw_paused;
            if (is_hw_paused)
                p->end_time_ns += mp_time_ns();
            p->hw_paused = false;"""),
            ("""        if (is_hw_paused) {
            if (paused) {
                ao->driver->set_pause(ao, true);
                p->queued_time_ns = p->end_time_ns - mp_time_ns();
            } else {
                p->end_time_ns = p->queued_time_ns + mp_time_ns();
                ao->driver->set_pause(ao, false);
            }
        } else {""",
             """        if (is_hw_paused) {
            ao->driver->set_pause(ao, paused);
        } else {"""),
        ]),
        # Truncating a floating-point sample index can replay one sample per
        # track switch. Use the nearest sample for both sides of a shared cut.
        (mpv / "audio/aframe.c", [
            ("int skip = (start - f->pts) * rate;", "int skip = lrint((start - f->pts) * rate);"),
            ("int new = (end - f->pts) * rate;", "int new = lrint((end - f->pts) * rate);"),
        ]),
        # The resampler emits output seconds. Both its delay and the
        # duration of the new frame must be converted to media seconds.
        (mpv / "filters/f_swresample.c", [
            ("    double current_pts;",
             "    double current_pts, in_speed;"),
            ("""        p->current_pts = mp_aframe_end_pts(in);
        mp_aframe_skip_samples(in, consume_in);
    }

    if (out_samples) {
        if (p->current_pts != MP_NOPTS_VALUE) {
            double delay = get_delay(p) * mp_aframe_get_speed(out) +
                           mp_aframe_duration(out) +
                           (p->input ? mp_aframe_duration(p->input) : 0);
            mp_aframe_set_pts(out, p->current_pts - delay);
            mp_aframe_mul_speed(out, p->speed);""",
             """        mp_aframe_mul_speed(out, p->speed);
        // Draining copies out_fmt without an input. Use the time base and
        // end of the consumed samples, even if a new frame is pending.
        mp_aframe_set_speed(p->out_fmt, mp_aframe_get_speed(out));
        p->in_speed = mp_aframe_get_speed(in);
        mp_aframe_skip_samples(in, consume_in);
        p->current_pts = mp_aframe_get_pts(in);
    }

    if (out_samples) {
        if (p->current_pts != MP_NOPTS_VALUE) {
            double delay = mp_aframe_duration(out);
            if (in)
                delay += get_delay(p) * mp_aframe_get_speed(out);
            mp_aframe_set_pts(out, p->current_pts - delay);"""),
            ("            !p->avrctx)",
             """            !p->avrctx ||
            (p->in_speed != mp_aframe_get_speed(input) && get_delay(p) > 0))"""),
        ]),
        # Changing the requested speed does not retime samples already
        # queued. Keep their time base with the written PTS on the AO chain.
        (mpv / "player/core.h", [
            ("    bool underrun;      // for cache pause logic\n};",
             """    bool underrun;      // for cache pause logic
    struct ao_speed_span {
        double speed, seconds;
    } *speeds;
    int num_speeds;
};"""),
            ("""int reinit_audio_filters(struct MPContext *mpctx);
double playing_audio_pts(struct MPContext *mpctx);""",
             """int reinit_audio_filters(struct MPContext *mpctx);
void audio_update_pause(struct MPContext *mpctx);
double playing_audio_pts(struct MPContext *mpctx);"""),
        ]),
        (mpv / "player/playloop.c", [
            ("""        if (mpctx->ao) {
            bool eof = mpctx->audio_status == STATUS_EOF;
            ao_set_paused(mpctx->ao, internal_paused, eof);
        }""",
             """        if (mpctx->ao)
            audio_update_pause(mpctx);"""),
        ]),
        (mpv / "player/audio.c", [
            ("""    bool eof = mpctx->audio_status == STATUS_EOF;
    ao_set_paused(mpctx->ao, get_internal_paused(mpctx), eof);""",
             """    audio_update_pause(mpctx);"""),
            ("""// Return pts value corresponding to the start point of audio written to the
// ao queue so far.""",
             """// Only actual samples have media time. A restarted device may report
// additional latency before the first submitted sample reaches the DAC.
static void trim_audio_spans(struct ao_chain *c)
{
    if (!c->num_speeds)
        return;
    double left = ao_get_delay(c->ao);
    int n = 0;
    while (n < c->num_speeds && left > 0) {
        struct ao_speed_span *span = &c->speeds[n++];
        span->seconds = MPMIN(left, span->seconds);
        left -= span->seconds;
    }
    c->num_speeds = n;
}

void audio_update_pause(struct MPContext *mpctx)
{
    bool paused = get_internal_paused(mpctx);
    ao_set_paused(mpctx->ao, paused, mpctx->audio_status == STATUS_EOF);
    if (paused && mpctx->ao_chain && mpctx->ao_chain->ao == mpctx->ao)
        trim_audio_spans(mpctx->ao_chain);
}

// End timestamp of the audio submitted to the output queue."""),
            ("    ao_c->last_out_pts = MP_NOPTS_VALUE;\n    ao_c->out_eof = false;",
             "    ao_c->last_out_pts = MP_NOPTS_VALUE;\n    ao_c->num_speeds = 0;\n    ao_c->out_eof = false;"),
            ("    return pts - mpctx->audio_speed * ao_get_delay(mpctx->ao);",
             """    struct ao_chain *c = mpctx->ao_chain;
    double delay = ao_get_delay(mpctx->ao);
    for (int i = 0; i < c->num_speeds && delay > 0; i++) {
        double part = MPMIN(delay, c->speeds[i].seconds);
        pts -= part * c->speeds[i].speed;
        delay -= part;
    }
    return pts;"""),
            ("        double real_samplerate = mp_aframe_get_rate(af) / mpctx->audio_speed;",
             "        double real_samplerate = mp_aframe_get_effective_rate(af);"),
            # Reusing the AO skips the normal open path. Notify clients when
            # the new input parameters are ready, just as for a new AO.
            ("        ao_chain_set_ao(ao_c, mpctx->ao);\n        talloc_free(out_fmt);",
             "        ao_chain_set_ao(ao_c, mpctx->ao);\n"
             "        mp_notify(mpctx, MPV_EVENT_AUDIO_RECONFIG, NULL);\n        talloc_free(out_fmt);"),
            # During paused prefill no samples have played. AO delay counts
            # samples, but the decoded tail includes container PTS smoothing.
            # Advancing from that tail moves the next cut on every switch.
            ("        ao_c->last_out_pts = mp_aframe_end_pts(af);\n        update_throttle(mpctx);",
             """        // AO latency is in output seconds. Map each continuous PCM
        // frame to the media time it covers, including any PTS correction
        // in that frame, never in samples still playing ahead of it.
        double seconds = samples / (double)mp_aframe_get_rate(af);
        double speed = mp_aframe_get_speed(af);
        bool first = ao_c->last_out_pts == MP_NOPTS_VALUE;
        double prev = first ? startpts : ao_c->last_out_pts;
        double pts = mp_aframe_get_pts(af);
        bool continuous = prev != MP_NOPTS_VALUE && pts != MP_NOPTS_VALUE &&
            af_fmt_is_pcm(mp_aframe_get_format(af)) &&
            fabs(pts - prev) <= (first ? 0.5 / real_samplerate : MP_PTS_ROUNDING_TOLERANCE);
        if (continuous && startpts != MP_NOPTS_VALUE && get_internal_paused(mpctx)) {
            ao_c->last_out_pts = prev + samples / real_samplerate;
        } else {
            ao_c->last_out_pts = mp_aframe_end_pts(af);
            if (continuous && !first && pts != prev && ao_c->last_out_pts > prev)
                speed = (ao_c->last_out_pts - prev) / seconds;
        }
        if (!ao_c->num_speeds || ao_c->speeds[0].speed != speed) {
            trim_audio_spans(ao_c);
            MP_TARRAY_INSERT_AT(ao_c, ao_c->speeds, ao_c->num_speeds, 0,
                                (struct ao_speed_span){.speed = speed});
        }
        ao_c->speeds[0].seconds += seconds;
        update_throttle(mpctx);"""),
        ]),
    ):
        original = updated = path.read_text(encoding="utf-8")
        for upstream, embedded in changes:
            updated = adapt_mpv(updated, upstream, embedded, path.name)
        if original != updated:
            path.write_text(updated, encoding="utf-8", newline="\n")


def windows_wasapi_source(text):
    # mpv d11ffba. A shared endpoint can consume the entire initial buffer
    # inside Start, before the client can service its first render event.
    # Prime with silence so that a startup gap cannot split the first PCM block.
    text = adapt_mpv(text, """    thread_reset(ao);
    thread_feed(ao);
    thread_unpause(ao);""", """    thread_reset(ao);
    if (state->share_mode == AUDCLNT_SHAREMODE_SHARED) {
        UINT32 frames = state->bufferFrameCount;
        BYTE *data;
        HRESULT hr = IAudioRenderClient_GetBuffer(state->pRenderClient, frames, &data);
        if (SUCCEEDED(hr))
            hr = IAudioRenderClient_ReleaseBuffer(state->pRenderClient, frames,
                                                   AUDCLNT_BUFFERFLAGS_SILENT);
        if (FAILED(hr)) {
            MP_ERR(ao, "Error priming shared audio: %s\\n", mp_HRESULT_to_str(hr));
            ao_request_reload(ao);
            return;
        }
    } else {
        thread_feed(ao);
    }
    thread_unpause(ao);""", "WASAPI shared startup")
    # The device clock includes the silent buffer. sample_count starts at
    # the first media write, so the existing under-run check still reports
    # every starvation after media delivery begins.
    return adapt_mpv(text, """    INT64 diff = sample_count - sample_position;
    *delay_ns = diff * 1e9 / state->format.Format.nSamplesPerSec;""", """    INT64 diff = sample_count - sample_position;
    if (state->share_mode == AUDCLNT_SHAREMODE_SHARED)
        diff += state->bufferFrameCount; // silent pre-roll, once per Reset
    *delay_ns = diff * 1e9 / state->format.Format.nSamplesPerSec;""", "WASAPI clock")


def macos_libmpv_sources(meson, stream):
    # mpv d11ffba couples its Swift clipboard and standalone app to Cocoa.
    # Iris supplies its own CGL context. Keep the CoreAudio string helpers and
    # VideoToolbox interop without importing mpv's UI or its Swift runtime.
    upstream = """videotoolbox_gl = get_option('videotoolbox-gl').require(
    features['gl-cocoa'] or features['ios-gl'],
    error_message: 'gl-cocoa nor ios-gl could be found!',
)"""
    embedded = """sources += files('osdep/utils-mac.c')
dependencies += dependency('appleframeworks', modules: ['OpenGL', 'CoreVideo', 'IOSurface'])
videotoolbox_gl = get_option('videotoolbox-gl').require(
    darwin and plain_gl.allowed() and not features['cocoa'],
    error_message: 'Iris requires embedded macOS OpenGL without the mpv application UI',
)"""
    meson = adapt_mpv(meson, upstream, embedded, "VideoToolbox")
    # Finder launches need CFLocale preferences for automatic subtitle selection.
    meson = adapt_mpv(meson, "sources += files('osdep/language-posix.c')",
                      "sources += files('osdep/language-mac.c')", "language")
    # Darwin's network-volume read-ahead control is independent of the UI.
    read_ahead = "\n        if (fcntl(p->fd, F_RDAHEAD, 0) < 0)"
    stream = adapt_mpv(stream, "#if HAVE_COCOA" + read_ahead,
                       "#if HAVE_DARWIN && defined(F_RDAHEAD)" + read_ahead, "read-ahead")
    return meson, stream


def uavs3d_version_script(version, revision):
    # The upstream version script runs Git in the build directory. A source archive
    # has no repository and must not inherit the enclosing Iris checkout's revision.
    for key, value in (("VER_R", "0"), ("VER_L", "0"), ("VER_SHA1", revision)):
        version, count = re.subn(rf"^{key}=.*$", f"{key}={value}", version, flags=re.M)
        if count != 1:
            raise RuntimeError(f"Unexpected uavs3d version script: {key}")
    return version


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=["windows-x86_64", "macos-arm64", "macos-x86_64"])
    parser.add_argument("--work", type=Path, default=ROOT / "target/media-build")
    parser.add_argument("--output", type=Path, default=ROOT / "target/media-sdk")
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    parser.add_argument("--resume", action="store_true", help="Resume completed stages in this exact work/output pair")
    args = parser.parse_args()
    windows = args.target.startswith("windows")
    if not windows and platform.system() != "Darwin":
        parser.error("macOS SDK must be built on macOS")
    arch = "x86_64" if windows else args.target.removeprefix("macos-")
    if not windows and platform.machine() not in ({"arm64", "aarch64"} if arch == "arm64" else {"x86_64"}):
        parser.error("Use a native macOS runner for each architecture; Intel must not be silently skipped")
    work, output = args.work.resolve(), args.output.resolve()
    if (output.exists() or (work / "build").exists()) and not args.resume:
        parser.error("Use fresh paths or --resume for this exact work/output pair")
    if " " in str(work) or " " in str(output):
        parser.error("Native media toolchains require paths without spaces")
    work.mkdir(parents=True, exist_ok=True)
    output.mkdir(parents=True, exist_ok=args.resume)
    cache = work / "downloads"
    src = work / "sources"
    cache.mkdir(exist_ok=True)
    src.mkdir(exist_ok=args.resume)
    prefix = output / "prefix"
    prefix.mkdir(exist_ok=args.resume)
    evidence = output / "compliance"
    evidence.mkdir(exist_ok=args.resume)
    lock = json.loads(LOCK.read_text(encoding="utf-8"))
    validate_lock(lock)
    epoch = lock["source_date_epoch"]
    identity_path = work / "build-identity.json"
    # A completed ninja stamp must never mask a changed source adaptation.
    identity = {"target": args.target, "output": str(output),
                "recipe": hashlib.sha256(Path(__file__).read_bytes() + LOCK.read_bytes()).hexdigest()}
    if identity_path.exists() and json.loads(identity_path.read_text(encoding="utf-8")) != identity:
        parser.error("Resume target/output or recipe does not match the original build")
    identity_path.write_text(json.dumps(identity), encoding="utf-8", newline="\n")
    env = os.environ.copy()
    # Never discover Homebrew, MSYS2 or host media dependencies via pkg-config/CMake.
    env.update(SOURCE_DATE_EPOCH=str(epoch), LC_ALL="C", TZ="UTC", PKG_CONFIG_PATH="",
               PKG_CONFIG_LIBDIR=str(prefix / "lib/pkgconfig"), CMAKE_PREFIX_PATH=str(prefix))
    for key in ("CPATH", "LIBRARY_PATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH", "LDFLAGS", "CFLAGS", "CXXFLAGS"):
        env.pop(key, None)
    records = []
    stamps = work / "completed-commands"
    stamps.mkdir(exist_ok=True)
    def execute(command, cwd=None):
        key = hashlib.sha256((str(cwd) + json.dumps(list(map(str, command)))).encode("utf-8")).hexdigest()
        stamp = stamps / key
        if args.resume and stamp.exists():
            return stamp.read_text(encoding="utf-8")
        try:
            text = run(command, cwd, env)
        except subprocess.CalledProcessError as failure:
            with (evidence / "commands.log").open("a", encoding="utf-8", newline="\n") as log:
                log.write("FAILED $ " + shlex.join(map(str, command)) + "\n" + failure.output + "\n")
            raise
        with (evidence / "commands.log").open("a", encoding="utf-8", newline="\n") as log:
            log.write("$ " + shlex.join(map(str, command)) + "\n" + text + "\n")
        stamp.write_text(text, encoding="utf-8", newline="\n")
        print(text, flush=True)
        return text
    for tool in ("meson", "cmake", "ninja", "pkg-config", "make", "sh"):
        if not shutil.which(tool):
            raise RuntimeError(f"Required build tool not found: {tool}")
    if arch == "x86_64" and not shutil.which("nasm"):
        raise RuntimeError("nasm is required for x86_64 SIMD")
    toolchain = None
    cmake_platform = []
    meson_platform = []
    ff_platform = []
    if windows:
        pin = lock["windows_toolchain" if os.name == "nt" else "linux_windows_toolchain"]
        archive = cache / ("toolchain.zip" if os.name == "nt" else "toolchain.tar.xz")
        download(pin, archive)
        if not (work / "toolchain").exists():
            extract(archive, work / "toolchain", strip_root=False)
        toolchain = work / "toolchain" / pin["directory"]
        env["PATH"] = str(toolchain / "bin") + os.pathsep + env["PATH"]
        cc, cxx = "x86_64-w64-mingw32-clang", "x86_64-w64-mingw32-clang++"
        cross = work / "windows.ini"
        cross.write_text(
            "[binaries]\nc = '" + cc + "'\ncpp = '" + cxx + "'\nar = 'llvm-ar'\nstrip = 'llvm-strip'\n"
            "windres = 'x86_64-w64-mingw32-windres'\npkg-config = 'pkg-config'\n[host_machine]\nsystem = 'windows'\n"
            "cpu_family = 'x86_64'\ncpu = 'x86_64'\nendian = 'little'\n[properties]\nneeds_exe_wrapper = true\n",
            encoding="utf-8",
            newline="\n",
        )
        meson_platform = ["--cross-file", str(cross)]
        cmake_platform = ["-DCMAKE_SYSTEM_NAME=Windows", "-DCMAKE_RC_COMPILER=x86_64-w64-mingw32-windres"]
        ff_platform = ["--target-os=mingw32", "--arch=x86_64", "--enable-cross-compile",
                       "--cc=" + cc, "--cxx=" + cxx, "--ar=llvm-ar", "--ranlib=llvm-ranlib", "--strip=llvm-strip",
                       "--enable-d3d11va", "--enable-dxva2", "--enable-schannel"]
        # LLVM's permissive runtimes are statically linked; only our LGPL DLLs remain replaceable.
        env["LDFLAGS"] = "-static-libstdc++ -static-libgcc"
    else:
        cc, cxx = "clang", "clang++"
        env["MACOSX_DEPLOYMENT_TARGET"] = "11.0"
        env["LDFLAGS"] = "-Wl,-headerpad_max_install_names"
        cmake_platform = ["-DCMAKE_OSX_ARCHITECTURES=" + arch, "-DCMAKE_OSX_DEPLOYMENT_TARGET=11.0",
                          "-DCMAKE_INSTALL_NAME_DIR=@rpath",
                          "-DCMAKE_SHARED_LINKER_FLAGS=-Wl,-headerpad_max_install_names"]
        ff_platform = ["--arch=" + ("aarch64" if arch == "arm64" else arch), "--cc=clang", "--cxx=clang++",
                       "--enable-videotoolbox", "--enable-audiotoolbox", "--enable-securetransport",
                       "--install-name-dir=@rpath"]
    env.update(CC=cc, CXX=cxx)
    execute([cc, "--version"])
    for tool in ("meson", "cmake", "ninja", "pkg-config", "make"):
        records.append({"tool": tool, "version": execute([tool, "--version"]).splitlines()[0]})
    needed = list(lock["sources"])
    if not windows:
        needed = [n for n in needed if n not in {"shaderc", "spirv-cross", "spirv-headers", "spirv-tools", "glslang", "llvm-mingw", "mingw-w64", "llvm-runtime"}]
    for name in needed:
        pin = lock["sources"][name]
        archive = cache / (name + ".tar.gz")
        download(pin, archive)
        if not (src / name).exists():
            extract(archive, src / name)
    prepare_mpv_track_switch(src / "mpv")
    if windows:
        wasapi = src / "mpv/audio/out/ao_wasapi.c"
        original = wasapi.read_text(encoding="utf-8")
        updated = windows_wasapi_source(original)
        if updated != original:
            wasapi.write_text(updated, encoding="utf-8", newline="\n")
    # Prevent mpv's macOS meson.build from injecting /usr/local/lib ahead of our pinned SDK prefix.
    mpv_meson = src / "mpv/meson.build"
    mpv_meson_text = mpv_meson.read_text(encoding="utf-8")
    patched_mpv_meson = mpv_meson_text.replace(", '-L/usr/local/lib'", "")
    if "'-L/usr/local/lib'" in patched_mpv_meson:
        raise RuntimeError("Unexpected -L/usr/local/lib flag in mpv/meson.build")
    if not windows:
        stream = src / "mpv/stream/stream_file.c"
        stream_text = stream.read_text(encoding="utf-8")
        patched_mpv_meson, patched_stream = macos_libmpv_sources(patched_mpv_meson, stream_text)
        if patched_stream != stream_text:
            stream.write_text(patched_stream, encoding="utf-8", newline="\n")
    if patched_mpv_meson != mpv_meson_text:
        mpv_meson.write_text(patched_mpv_meson, encoding="utf-8", newline="\n")
    # Explicit vendoring, not network-capable Meson/CMake fallback downloads.
    for name, destination in (("fast-float", "fast_float"), ("glad", "glad"), ("jinja", "jinja"), ("markupsafe", "markupsafe"), ("vulkan-headers", "Vulkan-Headers")):
        target = src / "libplacebo/3rdparty" / destination
        if target.exists() and not any(target.iterdir()):
            target.rmdir()
        if not target.exists():
            shutil.copytree(src / name, target)
    shutil.copytree(src / "vulkan-headers/include", prefix / "include", dirs_exist_ok=True)
    env["PYTHONPATH"] = os.pathsep.join(str(src / n / suffix) for n, suffix in (("glad", "."), ("jinja", "src"), ("markupsafe", "src")))
    def meson(name, options):
        build = work / "build" / name
        command = ["meson", "setup", str(build), str(src / name), "--prefix=" + str(prefix),
                   "--libdir=lib", "--buildtype=release", "--default-library=shared", "--wrap-mode=nofallback",
                   "--auto-features=disabled", *meson_platform, *options]
        if windows:
            command += ["-Dc_link_args=['-static-libstdc++','-static-libgcc']", "-Dcpp_link_args=['-static-libstdc++','-static-libgcc']"]
        else:
            command += ["-Dc_link_args=['-Wl,-headerpad_max_install_names']", "-Dcpp_link_args=['-Wl,-headerpad_max_install_names']"]
        execute(command)
        if name == "libplacebo":
            # Required even with Vulkan disabled: its public ABI includes Vulkan types.
            execute(["meson", "setup", "--reconfigure", str(build), str(src / name),
                     "-Dc_args=-I" + str(src / "vulkan-headers/include")])
        execute(["meson", "compile", "-C", str(build), "-j", args.jobs])
        execute(["meson", "install", "-C", str(build)])
        shutil.copytree(build / "meson-info", evidence / (name + "-meson-info"), dirs_exist_ok=True)
        shutil.copy2(build / "meson-logs/meson-log.txt", evidence / (name + "-meson.log"))
    def cmake(name, options, *, target=None):
        build = work / "build" / name
        execute(["cmake", "-S", str(src / name), "-B", str(build), "-G", "Ninja",
                 "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_INSTALL_PREFIX=" + str(prefix), "-DCMAKE_INSTALL_LIBDIR=lib",
                 "-DCMAKE_C_COMPILER=" + cc, "-DCMAKE_CXX_COMPILER=" + cxx,
                 "-DCMAKE_POSITION_INDEPENDENT_CODE=ON", "-DCMAKE_FIND_USE_PACKAGE_REGISTRY=OFF",
                 "-DCMAKE_FIND_USE_SYSTEM_PACKAGE_REGISTRY=OFF", *cmake_platform, *options])
        execute(["cmake", "--build", str(build), "--parallel", args.jobs, *(["--target", target] if target else [])])
        execute(["cmake", "--install", str(build)])
        shutil.copy2(build / "CMakeCache.txt", evidence / (name + "-CMakeCache.txt"))
    meson("freetype", ["-Dzlib=internal", "-Dharfbuzz=disabled", "-Dbrotli=disabled", "-Dbzip2=disabled", "-Dpng=disabled", "-Dtests=disabled"])
    meson("fribidi", ["-Ddocs=false", "-Dbin=false", "-Dtests=false"])
    meson("harfbuzz", ["-Dfreetype=enabled", "-Dtests=disabled", "-Dutilities=disabled"])
    meson("libass", ["-Dfontconfig=disabled", "-Dlibunibreak=disabled", "-Dasm=" + ("enabled" if arch == "x86_64" else "disabled"),
                     "-Ddirectwrite=" + ("enabled" if windows else "disabled"), "-Dcoretext=" + ("disabled" if windows else "enabled")])
    meson("lcms2", ["-Dtests=disabled", "-Dutils=false", "-Dfastfloat=false", "-Dthreaded=false"])
    if windows:
        for name in ("glslang", "spirv-tools", "spirv-headers"):
            target = src / "shaderc/third_party" / name
            if target.exists() and not any(target.iterdir()):
                target.rmdir()
            if not target.exists():
                shutil.copytree(src / name, target)
        cmake("shaderc", ["-DSHADERC_SKIP_TESTS=ON", "-DSHADERC_SKIP_EXAMPLES=ON", "-DSHADERC_SKIP_COPYRIGHT_CHECK=ON",
                          "-DSHADERC_ENABLE_WERROR_COMPILE=OFF", "-DSPIRV_SKIP_EXECUTABLES=ON", "-DSPIRV_SKIP_TESTS=ON",
                          "-DENABLE_GLSLANG_BINARIES=OFF", "-DGLSLANG_TESTS=OFF", "-DBUILD_SHARED_LIBS=OFF",
                          "-DCMAKE_SHARED_LINKER_FLAGS=-static-libstdc++ -static-libgcc"])
        cmake("spirv-cross", ["-DSPIRV_CROSS_SHARED=ON", "-DSPIRV_CROSS_STATIC=OFF", "-DSPIRV_CROSS_CLI=OFF",
                              "-DSPIRV_CROSS_ENABLE_TESTS=OFF", "-DCMAKE_SHARED_LINKER_FLAGS=-static-libstdc++ -static-libgcc"])
    meson("libplacebo", ["-Ddemos=false", "-Dtests=false", "-Dopengl=enabled", "-Dlcms=enabled", "-Dglslang=disabled",
                        "-Dvulkan=disabled", "-Dd3d11=" + ("enabled" if windows else "disabled"),
                        "-Dshaderc=" + ("enabled" if windows else "disabled")])
    meson("dav1d", ["-Denable_tools=false", "-Denable_tests=false", "-Denable_examples=false", "-Denable_docs=false"])
    version_script = src / "uavs3d/version.sh"
    version = uavs3d_version_script(version_script.read_text(encoding="utf-8"), lock["sources"]["uavs3d"]["revision"])
    version_script.write_text(version, encoding="utf-8", newline="\n")
    # Use the static BSD decoder inside the replaceable avcodec library. The
    # 10-bit build also handles 8-bit streams. MinGW needs the target CPU for SIMD.
    cmake("uavs3d", ["-DCOMPILE_10BIT=ON", "-DBUILD_SHARED_LIBS=OFF", "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
                     *(["-DCMAKE_SYSTEM_PROCESSOR=x86_64"] if windows else [])], target="uavs3d")
    cmake("zlib", ["-DZLIB_BUILD_EXAMPLES=OFF", "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
                   "-DINSTALL_PKGCONFIG_DIR=" + str(prefix / "lib/pkgconfig")])
    if windows:
        # Upstream CMake installs libzlib.dll.a but its own zlib.pc specifies -lz.
        # Use the identical import table under pkg-config's canonical linker name.
        shutil.copy2(prefix / "lib/libzlib.dll.a", prefix / "lib/libz.dll.a")
    ffbuild = work / "build/ffmpeg"
    ffbuild.mkdir(exist_ok=args.resume)
    execute(["sh", str(src / "ffmpeg/configure"), "--prefix=" + str(prefix), "--libdir=" + str(prefix / "lib"),
             "--enable-shared", "--disable-static", "--disable-gpl", "--disable-version3", "--disable-nonfree",
             "--disable-autodetect", "--disable-programs", "--disable-doc", "--disable-avdevice",
             "--disable-debug", "--enable-pic", "--disable-chromaprint", "--enable-libdav1d", "--enable-libuavs3d", "--enable-zlib",
             "--pkg-config=pkg-config", "--extra-cflags=-I" + str(prefix / "include"),
             "--extra-ldflags=-L" + str(prefix / "lib") + ("" if windows else " -Wl,-headerpad_max_install_names"),
             *ff_platform], ffbuild)
    config = (ffbuild / "config.h").read_text(encoding="utf-8")
    for flag in ("GPL", "VERSION3", "NONFREE", "CHROMAPRINT"):
        if not re.search(r"^#define CONFIG_" + flag + r" 0$", config, re.M):
            raise RuntimeError("FFmpeg license configuration rejected: " + flag)
    components = (ffbuild / "config_components.h").read_text(encoding="utf-8")
    for capability in ("HEVC_DECODER", "LIBDAV1D_DECODER", "LIBUAVS3D_DECODER", "AVS3_PARSER", "AVS3_DEMUXER", "PNG_DECODER", "MJPEG_DECODER", "TIFF_DECODER", "WEBP_DECODER",
                       "MOV_DEMUXER", "SCALE_FILTER", "FORMAT_FILTER", "HFLIP_FILTER", "VFLIP_FILTER"):
        if not re.search(r"^#define CONFIG_" + capability + r" 1$", components, re.M):
            raise RuntimeError("Required media capability missing: " + capability)
    shutil.copy2(ffbuild / "config_components.h", evidence / "ffmpeg-config_components.h")
    execute(["make", "-j", args.jobs, *(["DLLTOOL=llvm-dlltool"] if windows else [])], ffbuild)
    if windows:
        # FFmpeg's MinGW make rule ignores import-library generator failures.
        # Generate and require every MSVC import library explicitly before installation.
        for name in ("avcodec", "avfilter", "avformat", "avutil", "swresample", "swscale"):
            definitions = list((ffbuild / ("lib" + name)).glob(name + "-*.def"))
            if len(definitions) != 1:
                raise RuntimeError("Missing FFmpeg export definition: " + name)
            execute(["llvm-dlltool", "-m", "i386:x86-64", "-d", str(definitions[0]), "-D", definitions[0].stem + ".dll",
                     "-l", str(ffbuild / ("lib" + name) / (name + ".lib"))])
    execute(["make", "install", *(["DLLTOOL=llvm-dlltool"] if windows else [])], ffbuild)
    for file in ("config.h", "ffbuild/config.mak", "ffbuild/config.log"):
        shutil.copy2(ffbuild / file, evidence / ("ffmpeg-" + Path(file).name))
    options = ["-Dgpl=false", "-Dlibmpv=true", "-Dcplayer=false", "-Dbuild-date=false", "-Dlua=disabled",
               "-Dlcms2=enabled", "-Dzlib=enabled", "-Dgl=enabled", "-Dplain-gl=enabled", "-Dvector=enabled",
               "-Dmanpage-build=disabled", "-Dhtml-build=disabled", "-Dpdf-build=disabled"]
    if windows:
        options += ["-Dwin32-threads=enabled", "-Dwasapi=enabled", "-Dd3d11=enabled", "-Dshaderc=enabled",
                    "-Dspirv-cross=enabled", "-Dd3d-hwaccel=enabled", "-Dgl-win32=enabled"]
    else:
        options += ["-Dswift-build=disabled", "-Dcocoa=disabled", "-Dgl-cocoa=disabled",
                    "-Dcoreaudio=enabled", "-Dvideotoolbox-gl=enabled"]
    meson("mpv", options)
    mpvoptions = json.loads((work / "build/mpv/meson-info/intro-buildoptions.json").read_text(encoding="utf-8"))
    values = {entry["name"]: entry["value"] for entry in mpvoptions}
    for name, expected in (("gpl", False), ("libmpv", True), ("cplayer", False), ("default_library", "shared")):
        if values.get(name) != expected:
            raise RuntimeError(f"mpv license configuration rejected: {name}")
    mpvconfig = (work / "build/mpv/config.h").read_text(encoding="utf-8")
    if not re.search(r"^#define HAVE_GPL 0$", mpvconfig, re.M):
        raise RuntimeError("mpv actual compiled configuration enables GPL")
    if not re.search(r"^#define HAVE_ZLIB 1$", mpvconfig, re.M):
        raise RuntimeError("mpv zlib support was not compiled")
    if windows and not re.search(r"^#define HAVE_D3D11 1$", mpvconfig, re.M):
        raise RuntimeError("D3D11 was not compiled")
    if not windows:
        for feature, expected in (("SWIFT", 0), ("COCOA", 0), ("GL", 1), ("COREAUDIO", 1), ("VIDEOTOOLBOX_GL", 1)):
            if not re.search(rf"^#define HAVE_{feature} {expected}$", mpvconfig, re.M):
                raise RuntimeError(f"Unexpected macOS libmpv configuration: HAVE_{feature} must be {expected}")
    shutil.copy2(work / "build/mpv/config.h", evidence / "mpv-config.h")
    # Some upstream versions omit this public header from their install list.
    # Install the unmodified header from the exact pinned corresponding source.
    shutil.copy2(src / "mpv/include/mpv/render_d3d11.h", prefix / "include/mpv/render_d3d11.h")
    if windows:
        dlls = list((prefix / "bin").glob("*mpv*.dll"))
        if len(dlls) != 1:
            raise RuntimeError("Expected exactly one libmpv DLL")
        symbols = execute(["llvm-readobj", "--coff-exports", str(dlls[0])])
        exports = re.findall(r"^\s+Name: (\w+)$", symbols, re.M)
        if "mpv_render_context_create" not in exports:
            raise RuntimeError("libmpv client exports missing")
        definition = prefix / "lib/mpv.def"
        definition.write_text(
            "LIBRARY " + dlls[0].name + "\nEXPORTS\n" + "\n".join(exports) + "\n",
            encoding="utf-8",
            newline="\n",
        )
        execute(["llvm-dlltool", "-m", "i386:x86-64", "-d", str(definition), "-l", str(prefix / "lib/mpv.lib")])
    else:
        prefix_root = prefix.as_posix().rstrip("/") + "/"
        for dylib in sorted((prefix / "lib").rglob("*.dylib")):
            if dylib.is_symlink() or not dylib.is_file():
                continue
            deps = [line.strip().rsplit(" (compatibility version ", 1)[0]
                    for line in execute(["otool", "-arch", arch, "-L", str(dylib)]).splitlines()[1:]]
            for dep in deps:
                if not (dep.startswith((prefix_root, "@rpath/", "@loader_path/", "/System/Library/", "/usr/lib/"))
                        or ("/" not in dep and (prefix / "lib" / dep).is_file())):
                    raise RuntimeError(f"External dylib leak in {dylib}: {dep}")
    licenses = evidence / "licenses"
    licenses.mkdir(exist_ok=args.resume)
    for name in needed:
        found = []
        for file in sorted((src / name).rglob("*")):
            if file.is_file() and re.match(r"(?i)(copying|copyright|licen[sc]e|notice|ftl)([.\-_].*)?$", file.name):
                relative = file.relative_to(src / name)
                target = licenses / name / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(file, target)
                found.append(str(relative))
        if not found:
            raise RuntimeError("No upstream license notices found: " + name)
    shutil.copy2(LOCK, evidence / LOCK.name)
    shutil.copytree(ROOT / "scripts/release", src / "iris-build-recipes", dirs_exist_ok=True, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    shutil.copytree(evidence, src / "build-evidence", dirs_exist_ok=True, ignore=shutil.ignore_patterns("corresponding-source.tar.gz"))
    source_archive(src, evidence / "corresponding-source.tar.gz", epoch)
    inventory = {}
    for p in sorted(prefix.rglob("*")):
        if p.is_file():
            with p.open("rb") as fh:
                inventory[p.relative_to(prefix).as_posix()] = hashlib.file_digest(fh, "sha256").hexdigest()
    manifest = {"schema": 1, "target": args.target, "host": platform.platform(), "source_date_epoch": epoch,
                "sources": {n: lock["sources"][n] for n in needed}, "tools": records,
                "ffmpeg": {"gpl": False, "version3": False, "nonfree": False, "chromaprint": False, "shared": True},
                "mpv": {"gpl": False, "libmpv": True, "cplayer": False, "d3d11": windows},
                "files": inventory, "signing": "unsigned media SDK; sign each library during application packaging"}
    (evidence / "build-manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    (evidence / "NOTICES.txt").write_text(
        "Iris media SDK: dynamically linked LGPL-2.1-or-later mpv, FFmpeg, libplacebo and FriBidi.\n"
        "No GPL, version3, nonfree, FFTW or Chromaprint components are enabled.\n"
        "FreeType is used under its FreeType License (FTL), not its alternate GPL license.\n"
        "This software uses the FreeType Project (https://freetype.org).\n"
        "Full upstream license and copyright notices are in licenses/. Exact sources, configuration, and recipes\n"
        "are in corresponding-source.tar.gz. You may replace the shared media libraries with compatible modified\n"
        "versions; reverse engineering for debugging such modifications is permitted under the LGPL.\n"
        "Apple Developer ID signatures can be removed and replaced by your own signatures for modified local builds.\n",
        encoding="utf-8",
        newline="\n",
    )
    print("Media SDK created:", output)


if __name__ == "__main__":
    main()
