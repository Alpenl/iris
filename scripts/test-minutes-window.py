#!/usr/bin/env python3
"""Check the minutes panel: background progress, stop, resume, summary, evidence and restore."""
import argparse
import json
import os
import runpy
import subprocess
import tempfile
import threading
import time
from http.server import HTTPServer
from pathlib import Path

driver = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
speech = runpy.run_path(str(Path(__file__).with_name("study-local-asr.py")))
wait, reply = driver["wait"], driver["reply"]


PACKAGE = "example.study"
SECONDS = 58
SEGMENTS = 7
# A pause around every eighth second, where segments must end. The audio stops at 53 s, before the video.
TONE = "sine=frequency={}:duration=53,volume=0:enable='between(mod(t,8),7.7,8)+between(mod(t,8),0,0.3)'"


class Service:
    """Answers one request for every permit, so a test decides how far a task gets."""

    def __init__(self):
        self.received = []
        self.permits = threading.Semaphore(0)
        self.silent = self.broken = False
        self.failures = 0

    def recognize(self, pcm):
        self.received.append(len(pcm))
        assert self.permits.acquire(timeout=40), "request was never released"
        if self.failures:
            self.failures -= 1
            return {}
        if self.broken:
            return {}
        if self.silent:
            return {"text": ""}
        return {"text": f"第 {len(self.received)} 次请求。我们决定周四发布测试版本。由小林负责整理反馈。"}

    def release(self, count=1):
        self.permits.release(count)


def near(ms, expected):
    """Segments end anywhere inside the 0.6 s pause."""
    return abs(ms - expected) <= 300


def panel_state(session, panel="minutes"):
    state = json.loads(reply(session, "panel-state"))
    mounts = [p["id"] for p in state["panels"] if p["panel"] == panel]
    return next((d for d in state["docs"] if d["mount"] in mounts), {})


def click(session, name):
    """Click a control of the minutes panel by the name it is drawn under."""
    spot = wait(lambda: panel_state(session), lambda d: d.get("controls", {}).get(name, [0, 0, 0, 0])[2] > 0, name)
    x, y, w, h = spot["controls"][name]
    assert "failed" not in reply(session, f"click {x + w / 2:.0f} {y + h / 2:.0f}")
    # State can be published before the new controls have been painted.
    time.sleep(0.4)


def keys(session, *strokes):
    for stroke in strokes:
        driver["key"](session, stroke)


def record_file(session):
    return next(session.private_dir.rglob("*.minutes/*.json"))


def record_on_disk(session):
    return json.loads(record_file(session).read_text(encoding="utf-8"))


def note_on_disk(session):
    """The notebook as the plugin stored it, or nothing before its first save."""
    for file in session.private_dir.rglob("*"):
        if file.is_file() and file.stat().st_size < 1 << 20:
            data = file.read_bytes()
            if b"#t=" in data and b"notebook" in data:
                return data.decode("utf-8", "replace")
    return ""


def show(session, panel):
    session.send(f"panel-open {PACKAGE} {panel}")
    session.wait_for("[iris/control] panel-state ")
    time.sleep(0.4)


def open_minutes(session, movie):
    driver["focus_test_window"](session)
    session.open_and_wait(movie)
    assert session.pause_playback()
    session.send("mpv seek 5 absolute+exact")
    session.resize(1160, 740)
    show(session, "minutes")
    wait(lambda: panel_state(session), lambda d: d.get("archive_ready"), "minutes record ready")


def fullscreen(session, on):
    driver["key"](session, "f")
    want = f" fullscreen={str(on).lower()} "
    wait(lambda: reply(session, "state"), lambda r: want in r, want.strip())
    time.sleep(1)


def snapper(session, output):
    def snap(name):
        if output:
            assert session.snap(output / f"{name}.png")

    return snap


def plays_from(session, seconds, label):
    wait(lambda: float(session.get_prop("time-pos")), lambda pos: abs(pos - seconds) < 0.15, label)
    assert session.get_prop("pause") == "yes"


def exercise(session, movie, endpoint, service, output):
    received = service.received
    (session.private_dir / "speech-endpoints.json").write_text(json.dumps([endpoint]), encoding="utf-8")
    driver["focus_test_window"](session)
    session.install_dev_plugin(
        Path(f"target/plugin-v2/examples/{PACKAGE}.irisplugin").resolve(),
        expected_plugin_id=PACKAGE,
    )
    open_minutes(session, movie)
    doc = lambda: panel_state(session)
    snap = snapper(session, output)

    def reaches(ms, label):
        return wait(doc, lambda d: near(d["saved"], ms) and d["working"], label)

    snap("start")
    click(session, "speech")
    snap("start-services")
    click(session, "speech-1")
    assert not received and not doc()["working"]
    click(session, "voices")
    snap("start-voices")
    click(session, "voices-none")
    click(session, "start")
    assert wait(doc, lambda d: d["working"], "task started")["page"] == "transcript"
    session.send("mpv seek 17 absolute+exact")
    service.release()
    reaches(8000, "first segment on disk")
    show(session, "study")
    service.release()
    reaches(16000, "keeps going behind the notes tab")
    snap("behind-notes")
    show(session, "minutes")
    snap("beside-notes")
    fullscreen(session, True)
    service.release()
    reaches(24000, "keeps going in fullscreen")
    fullscreen(session, False)
    assert doc()["lines"] == 3 and doc()["line"] == 2
    snap("working")
    click(session, "page-summary")
    snap("working-summary")

    # The fourth request is in flight. Stopping drops it and keeps the first three.
    wait(lambda: len(received), lambda n: n == 4, "fourth request")
    click(session, "stop")
    stopped = wait(doc, lambda d: not d["working"] and d["archive_ready"], "stopped")
    service.release()
    assert near(stopped["saved"], 24000) and (stopped["lines"], stopped["coverage"]) == (3, [stopped["saved"], 58000]), stopped
    snap("stopped")
    click(session, "summarize")
    wait(doc, lambda d: d["highlights"] and not d["working"], "summary of the first part", timeout=30)
    time.sleep(0.4)
    snap("partial-summary")

    # The second action has no owner yet. A task must wait for the open edit.
    click(session, "action-1")
    snap("picked-action")
    click(session, "edit")
    assert doc()["editing"]
    keys(session, "a", "b")
    snap("edit-action")
    click(session, "resume")
    state = doc()
    assert state["editing"] and not state["working"], state
    click(session, "edit-done")
    wait(lambda: record_on_disk(session)["highlights"]["actions"][1], lambda a: a["owner"] == "ab" and a["edited"], "owner on disk")
    assert not doc()["editing"]
    # Escape gives up. Enter saves. Leaving for another line saves too.
    click(session, "page-transcript")
    original = [line["text"] for line in record_on_disk(session)["lines"]]
    texts = lambda: [line["text"] for line in record_on_disk(session)["lines"]]
    click(session, "line-0")
    click(session, "edit")
    keys(session, "x")
    snap("edit-line")
    driver["key"](session, "escape")
    wait(doc, lambda d: not d["editing"], "escape closes the edit")
    click(session, "edit")
    keys(session, "y", "enter")
    wait(texts, lambda t: t == [original[0] + "y", *original[1:]], "line on disk")
    click(session, "edit")
    keys(session, "z")
    click(session, "line-1")
    wait(texts, lambda t: t == [original[0] + "yz", *original[1:]], "line saved on the way out")
    click(session, "edit")
    keys(session, driver["MOD"] + "-a", "backspace")
    click(session, "edit-done")
    assert doc()["editing"], "an empty line must not be saved"
    click(session, "edit-cancel")
    assert not doc()["editing"] and texts()[1:] == original[1:]
    click(session, "line-1")
    print("PASS a corrected line and a named owner on disk, escape, and an empty text")
    click(session, "resume")
    service.release()
    resumed = reaches(32000, "resumed")
    assert resumed["highlights"] and resumed["done"] == [], "only the reworded action outlives the old summary"
    kept = record_on_disk(session)["highlights"]
    assert not kept["overview"] and [a["owner"] for a in kept["actions"]] == ["ab"], kept
    click(session, "page-summary")
    snap("kept-action")
    click(session, "page-transcript")
    service.release(SEGMENTS - 4)
    done = wait(doc, lambda d: d["highlights"] and not d["working"], "finished and summarized", timeout=60)
    assert (done["saved"], done["lines"], len(received)) == (58000, SEGMENTS, SEGMENTS + 1), (done, received)
    assert done["page"] == "transcript", "a finished summary must not turn the page"
    record = record_on_disk(session)
    assert record["lines"][0]["text"].endswith("yz") and [a["owner"] for a in record["highlights"]["actions"]] == ["小林", "ab"], record
    assert all(near(line["ms"], i * 8000) for i, line in enumerate(record["lines"])), record
    time.sleep(0.4)
    snap("fresh")
    print("PASS hidden tab, fullscreen, stop, partial summary, resume, and an automatic summary")

    click(session, "look")
    assert doc()["page"] == "summary"
    snap("summary")
    click(session, "tick-0")
    wait(lambda: record_on_disk(session), lambda r: r.get("done") == [0], "tick on disk")
    click(session, "decision-0")
    assert doc()["pick"] == "decision-0"
    snap("evidence")
    click(session, "decision-time-0")
    plays_from(session, 16, "play from where it was settled")
    click(session, "quote-1")
    plays_from(session, 8, "play from the quoted line")
    click(session, "in-transcript")
    state = doc()
    assert (state["page"], state["pick"], state["follow"]) == ("transcript", "line-2", False), state
    snap("in-transcript")
    click(session, "line-3")
    plays_from(session, 24, "play from a line")
    state = wait(doc, lambda d: d["line"] == 3, "current line")
    assert (state["pick"], state["follow"]) == ("line-3", True), state
    click(session, "line-3")
    assert doc()["pick"] == ""
    print("PASS ticked action, unfolded evidence, and playback from lines")

    # The note is a tab behind the minutes. It takes items without coming to the front.
    note = lambda: panel_state(session, "study")
    saved = lambda size: wait(note, lambda d: d.get("bytes", 0) > size and d["accepted"] == d["revision"], "note saved")["bytes"]
    click(session, "line-1")
    click(session, "excerpt")
    snap("noted")
    size = saved(0)
    assert "第 2 次请求" in note_on_disk(session)
    click(session, "page-summary")
    for name in ("decision-0", "action-0", "action-1"):
        click(session, name)
        click(session, "excerpt")
        size = saved(size)
    click(session, "action-1")
    assert doc()["pick"] == ""
    snap("before-all")
    click(session, "excerpt")
    saved(size)
    text = note_on_disk(session)
    assert "- [x] [00:00:1" in text, text
    assert "发布测试版本。（ab · 会后）" in text and "## 章节" in text, text
    show(session, "study")
    snap("note")
    show(session, "minutes")
    print("PASS a line, a conclusion, actions and the whole summary in the note")

    # A corrected line leaves what cites it waiting for a look.
    count = len(received)
    click(session, "page-transcript")
    click(session, "line-0")
    click(session, "edit")
    keys(session, "q", "enter")
    notes = lambda: record_on_disk(session)["highlights"]
    stale = lambda: [bool(item.get("stale")) for item in notes()["decisions"] + notes()["actions"]]
    wait(stale, lambda s: s == [False, True, False, True], "doubted claims on disk")
    click(session, "page-summary")
    snap("stale")
    click(session, "action-1")
    session.resize(540, 740)
    time.sleep(0.6)
    snap("narrow")
    controls = doc()["controls"]
    for name in ("excerpt", "copy", "edit", "renew-action-1", "keep-action-1"):
        x, _, w, _ = controls[name]
        assert w > 0 and x + w <= 540, (name, controls[name])
    session.resize(1160, 740)
    time.sleep(0.6)
    click(session, "action-1")
    click(session, "keep-action-1")
    wait(stale, lambda s: s == [False, True, False, False], "confirmed action on disk")
    click(session, "renew-decision-1")
    wait(lambda: notes()["decisions"][1]["text"], lambda t: t == "反馈统一由小林收。", "updated conclusion")
    assert not any(stale()) and record_on_disk(session)["done"] == [0] and len(received) == count
    wait(doc, lambda d: not d["working"], "update finished")
    snap("updated")
    click(session, "page-transcript")
    print("PASS a corrected line, a confirmed action and an updated conclusion")

    # In a low window the line being played is out of sight until the time is clicked.
    session.send("mpv seek 50 absolute+exact")
    wait(doc, lambda d: d["line"] == 6, "last line")
    click(session, "page-summary")
    click(session, "decision-0")
    click(session, "in-transcript")
    session.resize(1160, 420)
    time.sleep(0.6)
    assert not doc()["follow"]
    snap("away")
    click(session, "back")
    assert doc()["follow"] and "line-6" in doc()["controls"], doc()
    snap("back")
    session.resize(1160, 740)
    click(session, "page-summary")
    print("PASS the time leads back to the line being played")

    click(session, "renew-open")
    snap("renew")
    click(session, "renew-scratch")
    click(session, "renew")
    service.release()
    wait(doc, lambda d: d["lines"] == 1, "restarted from the beginning")
    wait(lambda: len(received), lambda n: n == SEGMENTS + 3, "second request of the restart")
    click(session, "stop")
    kept = wait(doc, lambda d: not d["working"] and d["archive_ready"], "restart stopped")
    service.release()
    assert (kept["saved"], kept["lines"], kept["highlights"], kept["done"]) == (58000, SEGMENTS, True, [0]), kept
    service.broken = True
    count = len(received)
    click(session, "renew-open")
    click(session, "renew-scratch")
    click(session, "renew")
    service.release(3)
    failed = wait(doc, lambda d: "again" in d["controls"] and not d["working"], "failed restart")
    service.broken = False
    assert len(received) == count + 3, "a segment is sent again twice before the task gives up"
    assert (failed["saved"], failed["highlights"], failed["done"]) == (58000, True, [0]), failed
    snap("failed-restart")
    count = len(received)
    click(session, "renew-open")
    click(session, "renew")
    again = wait(doc, lambda d: "look" in d["controls"] and not d["working"], "summarized again", timeout=30)
    assert again["highlights"] and again["done"] == [0] and len(received) == count, again
    actions = record_on_disk(session)["highlights"]["actions"]
    assert [a["owner"] for a in actions] == ["小林", "ab"], actions

    # Another track takes over while a line is open. The first record still gets the text.
    click(session, "page-transcript")
    click(session, "line-1")
    click(session, "edit")
    keys(session, "w")
    session.send("mpv set aid 2")
    wait(lambda: record_on_disk(session)["lines"][1]["text"], lambda t: t.endswith("w"), "typed text kept on a track change")
    session.send("mpv set aid 1")
    wait(doc, lambda d: d["archive_ready"] and d["lines"] == SEGMENTS, "back on the first track")
    print("PASS an abandoned restart keeps the old record, and a new summary keeps the tick")

    # The tone has no voices, so two people are written into the closed record.
    session.send("mpv set aid 2")
    wait(doc, lambda d: d["archive_ready"] and d["lines"] == 0, "the record is closed")
    file = record_file(session)
    record = record_on_disk(session)
    record["people"] = ["人物 1", "人物 2"]
    for line, speaker in zip(record["lines"], (0, 0, 1, None, 1, 0, 1)):
        if speaker is not None:
            line["speaker"] = speaker
    file.write_text(json.dumps(record, ensure_ascii=False), encoding="utf-8")
    session.send("mpv set aid 1")
    wait(doc, lambda d: d["archive_ready"] and d["lines"] == SEGMENTS, "a record with people")
    click(session, "page-transcript")
    who = lambda: (record_on_disk(session)["people"], [line.get("speaker") for line in record_on_disk(session)["lines"]])
    time.sleep(0.4)
    snap("people")
    assert "speaker-1" not in doc()["controls"], "the name only shows where someone else starts"
    click(session, "speaker-2")
    keys(session, driver["MOD"] + "-a", "a", "c")
    snap("rename")
    keys(session, "enter")
    wait(who, lambda w: w == (["人物 1", "ac"], [0, 0, 1, None, 1, 0, 1]), "a new name everywhere")
    click(session, "speaker-3")
    snap("unknown-speaker")
    click(session, "person-1")
    click(session, "edit-done")
    wait(who, lambda w: w[1] == [0, 0, 1, 1, 1, 0, 1], "one line gets its speaker")
    click(session, "speaker-0")
    click(session, "person-1")
    snap("merge")
    click(session, "edit-done")
    wait(who, lambda w: w == (["ac"], [0] * SEGMENTS), "one name makes one person")
    time.sleep(0.4)
    assert "speaker-0" not in doc()["controls"], "a single speaker needs no name"
    print("PASS a renamed person, a speaker for one line, and two people made one")


def exercise_reopen(session, movie, service, output):
    received = service.received
    count = len(received)
    open_minutes(session, movie)
    doc = lambda: panel_state(session)
    snap = snapper(session, output)
    restored = wait(doc, lambda d: d.get("lines") == SEGMENTS and d.get("highlights"), "restored after relaunch")
    assert restored["coverage"] == [58000, 58000] and restored["done"] == [0] and len(received) == count
    time.sleep(0.4)
    click(session, "chapter-1")
    plays_from(session, 24, "play from a chapter")

    # The note is not open yet in this run. It opens behind the minutes.
    assert not panel_state(session, "study")
    click(session, "decision-1")
    click(session, "excerpt")
    wait(lambda: panel_state(session, "study"), lambda d: d.get("revision", 0) > 1 and d["accepted"] == d["revision"], "note opened and saved")
    text = note_on_disk(session)
    assert text.count("反馈统一由一个人收。") == 2 and "## 章节" in text, text
    assert doc()["pick"] == "decision-1" and "excerpt" in doc()["controls"]
    snap("note-opened-behind")

    click(session, "page-transcript")
    session.send("mpv set aid 2")
    wait(doc, lambda d: d["archive_ready"] and d["lines"] == 0, "different audio track record")
    time.sleep(0.4)
    click(session, "speech")
    click(session, "speech-1")
    click(session, "summary")
    click(session, "summary-none")
    snap("start-without-summary")
    click(session, "start")
    service.release()
    wait(doc, lambda d: near(d["saved"], 8000), "second track segment")
    wait(lambda: len(received), lambda n: n == count + 2, "request in flight")
    # The close button is the last one in the header.
    assert "failed" not in reply(session, "click 1141 54")
    wait(doc, lambda d: not d, "close the panel")
    service.release()
    show(session, "minutes")
    part = wait(doc, lambda d: d.get("archive_ready"), "reopened panel")
    assert near(part["saved"], 8000) and (part["lines"], part["working"]) == (1, False), part
    assert len(received) == count + 2
    click(session, "speech")
    snap("resume-services")
    click(session, "speech-1")
    service.failures = 2
    count = len(received)
    click(session, "resume")
    service.release(SEGMENTS + 1)
    raw = wait(doc, lambda d: d["saved"] == 58000 and not d["working"], "finished without a summary")
    assert not raw["highlights"] and raw["lines"] == SEGMENTS, raw
    assert len(received) == count + SEGMENTS + 1, "two failures are sent again without stopping"
    click(session, "page-summary")
    assert doc()["page"] == "summary"
    snap("transcript-only")

    session.send("mpv set aid 3")
    wait(doc, lambda d: d["archive_ready"] and d["lines"] == 0, "third audio track record")
    time.sleep(0.4)
    service.silent = True
    click(session, "track")
    snap("start-tracks")
    click(session, "start")
    service.release(SEGMENTS)
    silent = wait(doc, lambda d: d["saved"] == 58000 and not d["working"], "silent track")
    assert silent["lines"] == 0 and not silent["highlights"], silent
    time.sleep(0.4)
    snap("silent")
    click(session, "track-1")
    wait(doc, lambda d: d["archive_ready"] and d["lines"] == SEGMENTS, "restore first audio track")
    print("PASS restart restore, chapters, track isolation, a closed panel keeps its part, and a silent track")


def install_mock_codex(directory):
    executable = Path(directory) / "codex"
    executable.write_text(
        """#!/usr/bin/env python3
import json
from pathlib import Path
import sys

args = sys.argv[1:]
assert '--ephemeral' in args and '--ignore-user-config' in args
prompt = sys.stdin.read()
result = Path(args[args.index('--output-last-message') + 1])
if '{"item"' in prompt:
    request = json.loads(prompt[prompt.index('{"item"'):])
    assert [s['id'] for s in request['segments']] == [0] and request['segments'][0]['text'].endswith('yzq')
    assert request['item']['decisions'][0]['text'] and not request['item']['actions']
    decision = {'text': '反馈统一由小林收。', 'agreed': 0, 'sources': [0]}
    result.write_text(json.dumps({'overview': [], 'decisions': [decision], 'actions': [], 'chapters': []}), encoding='utf-8')
    sys.exit()
segments = json.loads(prompt[prompt.index('[{'):])
assert [segment['id'] for segment in segments] == list(range(len(segments)))
assert all('text' in segment for segment in segments)
output = {
    'overview': [{'text': '周四发版并汇总反馈。', 'sources': [1, 2]}],
    'decisions': [
        {'text': '周四先发布测试版本，正式版本等反馈整理完再定日期。', 'agreed': 2, 'sources': [1, 2]},
        {'text': '反馈统一由一个人收。', 'agreed': 0, 'sources': [0]},
    ],
    'actions': [
        {'text': '整理测试版本的反馈。', 'owner': '小林', 'due': '周五前', 'sources': [2]},
        {'text': '发布测试版本。', 'owner': '', 'due': '会后', 'sources': [0]},
    ],
    'chapters': [
        {'text': '发版时间', 'sources': [0]},
        {'text': '反馈怎么收', 'sources': [len(segments) // 2]},
    ],
}
result.write_text(json.dumps(output), encoding='utf-8')
""",
        encoding="utf-8",
    )
    executable.chmod(0o700)
    os.environ["PATH"] = f"{directory}{os.pathsep}{os.environ.get('PATH', '')}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=Path("target/debug/iris"))
    parser.add_argument("--output", type=Path, help="save screenshots here")
    args = parser.parse_args()
    if args.output:
        args.output.mkdir(parents=True, exist_ok=True)
    service = Service()

    profile = tempfile.TemporaryDirectory()
    with profile, tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), speech["handler"](service.recognize)) as server:
        install_mock_codex(tmp)
        movie = Path(tmp) / "minutes.mp4"
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", f"color=size=480x270:rate=12:duration={SECONDS}",
             "-f", "lavfi", "-i", TONE.format(440),
             "-f", "lavfi", "-i", TONE.format(660),
             "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "2:a", "-c:v", "libx264", "-c:a", "aac", str(movie)],
            check=True,
        )
        worker = threading.Thread(target=server.serve_forever)
        worker.start()
        try:
            with driver["IrisHarnessSession"](args.bin.resolve(), profile=profile) as session:
                exercise(session, movie, {
                    "endpoint": f"http://127.0.0.1:{server.server_port}/v1/audio/transcriptions",
                    "model": "pocketsphinx-en-us",
                }, service, args.output)
            with driver["IrisHarnessSession"](args.bin.resolve(), profile=profile) as session:
                exercise_reopen(session, movie, service, args.output)
        finally:
            service.release(20)
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    main()
