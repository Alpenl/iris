"""Run the same Rust plugin tests via Cargo locally and via the compiled binaries in CI."""
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
LIBTEST_FORMAT = ("--format=pretty", "--color=never")

# The keys are Cargo test targets. Only the library needs a name filter.
PLUGIN_SUITES = {
    "lib": ("tests::guest_contracts::", "--ignored"),
    "plugin_v2_contracts": ("--include-ignored", "--test-threads=1"),
    "plugin_v2_read_memory": ("--include-ignored", "--test-threads=1"),
    "plugin_v2_official": ("--ignored", "--test-threads=1"),
    "plugin_v2_examples": ("--ignored",),
}


def configure_mpv_env(env: dict[str, str], windows: bool | None = None) -> dict[str, str]:
    is_windows = (os.name == "nt") if windows is None else windows
    if is_windows:
        if not env.get("MPV_LIB_DIR", "").strip():
            env["MPV_LIB_DIR"] = str(ROOT / "target/deps/mpv")
        mpv_dir = Path(env["MPV_LIB_DIR"])
        path_entries = [str(mpv_dir)]
        sibling_bin = mpv_dir.parent / "bin"
        if mpv_dir.name.lower() == "lib" and sibling_bin.is_dir():
            path_entries.insert(0, str(sibling_bin))
        env["PATH"] = os.pathsep.join([*path_entries, env.get("PATH", "")])
    return env


def plugin_test_args(suite: str) -> list[str]:
    # Capture test output so parallel writes cannot interleave with per-test status lines.
    return [*PLUGIN_SUITES[suite], *LIBTEST_FORMAT]


def successful_run(label: str, log: str) -> tuple[int, list[str]]:
    """Return a single, complete libtest run. Even zero matched tests exit 0."""
    lines = [line.strip() for line in log.splitlines() if line.strip()]
    starts = [i for i, line in enumerate(lines) if re.fullmatch(r"running \d+ tests?", line)]
    summaries = [line for line in lines if line.startswith("test result:")]
    if len(starts) == 1 and len(summaries) == 1 and summaries[0] == lines[-1]:
        count = int(lines[starts[0]].split()[1])
        if count and re.fullmatch(
            rf"test result: ok\. {count} passed; 0 failed; 0 ignored; 0 measured; "
            r"\d+ filtered out; finished in \d+(?:\.\d+)?s", summaries[0]
        ):
            return count, lines[starts[0] + 1:-1]
    raise ValueError(
        f"{label}: expected one complete, nonempty libtest run. "
        f"Check test names, filters and the pinned toolchain. Results: {summaries!r}"
    )


def passed_tests(label: str, log: str) -> set[str]:
    count, body = successful_run(label, log)
    names = [m[1] for line in body if (m := re.fullmatch(r"test (\S+)(?: - should panic)? \.\.\. ok", line))]
    if len(names) != count or len(set(names)) != count:
        raise ValueError(f"{label}: expected {count} distinct passing cases, got {names!r}")
    return set(names)


def run_plugin_suite(suite: str, env: dict[str, str], *, release: bool = False) -> None:
    target = ["--lib"] if suite == "lib" else ["--test", suite]
    cmd = ["cargo", "test", "--locked"]
    if release:
        cmd.append("--release")
    cmd.extend(["-p", "iris-plugin-host", *target, "--", *plugin_test_args(suite)])
    result = subprocess.run(cmd, cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
    print(result.stdout, end="", flush=True)
    result.check_returncode()
    passed_tests(suite, result.stdout)
