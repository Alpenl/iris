"""Run selected Rust suites via Cargo or the exact test executables of a workspace build."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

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


# Cargo emits one native harness for each built test target. Names are only
# unique within a crate (two relay benchmarks even share their leaf name).
Target = tuple[str, str]


PLUGIN_TARGETS = tuple(("iris-plugin-host", suite) for suite in PLUGIN_SUITES)
WORKSPACE_TARGETS = ["cargo", "test", "--locked", "--workspace", "--no-run",
                     "--message-format=json-render-diagnostics"]


def parse_workspace_test_executables(json_lines: str, required=PLUGIN_TARGETS) -> dict[Target, Path]:
    """Use this Cargo invocation's test artifacts, never files left in target/."""
    bins = {}
    for line in json_lines.splitlines():
        if not line.startswith("{"):
            continue
        msg = json.loads(line)
        if (msg.get("reason") != "compiler-artifact" or not msg.get("executable")
                or msg.get("profile", {}).get("test") is not True):
            continue
        # Example packages in particular have a different directory and crate name.
        with Path(msg["manifest_path"]).open("rb") as manifest:
            crate = tomllib.load(manifest)["package"]["name"]
        target = msg["target"]
        kinds = target["kind"]
        if "test" in kinds:
            name = target["name"]
        elif "lib" in kinds or "rlib" in kinds:
            name = "lib"
        else:
            name = f"{kinds[0]}:{target['name']}"
        key = crate, name
        path = Path(msg["executable"])
        if bins.setdefault(key, path) != path:
            raise RuntimeError(f"Ambiguous test executable for {key}: {bins[key]}, {path}")
    missing = [f"{crate}/{suite}" for crate, suite in required if (crate, suite) not in bins]
    if missing:
        raise RuntimeError(f"Missing compiled workspace test executables: {', '.join(missing)}")
    return bins


def resolve_workspace_test_executables(env: dict[str, str], required=PLUGIN_TARGETS) -> dict[Target, Path]:
    result = subprocess.run(
        WORKSPACE_TARGETS,
        cwd=ROOT,
        env=env,
        stdout=subprocess.PIPE,
        encoding="utf-8",
        errors="replace",
        check=True,
    )
    return parse_workspace_test_executables(result.stdout, required)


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
    elif sys.platform == "linux" and env.get("MPV_LIB_DIR", "").strip():
        # The build script emits -L, which does not affect the ELF loader.
        # Never introduce an empty entry (current working directory).
        sdk = str(Path(env["MPV_LIB_DIR"]).resolve())
        env["MPV_LIB_DIR"] = sdk
        previous = env.get("LD_LIBRARY_PATH", "")
        env["LD_LIBRARY_PATH"] = os.pathsep.join([sdk, previous]) if previous else sdk
    return env


def plugin_test_args(suite: str) -> list[str]:
    # Capture test output so parallel writes cannot interleave with per-test status lines.
    return [*PLUGIN_SUITES[suite], *LIBTEST_FORMAT]


def successful_run(label: str, log: str, *, allow_ignored: bool = False) -> tuple[int, list[str]]:
    """Return a single, complete libtest run. Even zero matched tests exit 0."""
    lines = [line.strip() for line in log.splitlines() if line.strip()]
    starts = [i for i, line in enumerate(lines) if re.fullmatch(r"running \d+ tests?", line)]
    summaries = [line for line in lines if line.startswith("test result:")]
    ignored_pat = r"\d+" if allow_ignored else "0"
    if len(starts) == 1 and len(summaries) == 1 and summaries[0] == lines[-1]:
        declared = int(lines[starts[0]].split()[1])
        summary_match = re.fullmatch(
            rf"test result: ok\. (\d+) passed; 0 failed; ({ignored_pat}) ignored; 0 measured; "
            r"\d+ filtered out; finished in \d+(?:\.\d+)?s",
            summaries[0],
        )
        if summary_match:
            passed = int(summary_match.group(1))
            ignored = int(summary_match.group(2))
            if passed > 0 and passed + ignored == declared:
                return passed, lines[starts[0] + 1:-1]
    raise ValueError(
        f"{label}: expected one complete, nonempty libtest run. "
        f"Check test names, filters and the pinned toolchain. Results: {summaries!r}"
    )


def passed_tests(label: str, log: str, *, allow_ignored: bool = False) -> set[str]:
    count, body = successful_run(label, log, allow_ignored=allow_ignored)
    names = [m[1] for line in body if (m := re.fullmatch(r"test (\S+)(?: - should panic)? \.\.\. ok", line))]
    if len(names) != count or len(set(names)) != count:
        raise ValueError(f"{label}: expected {count} distinct passing cases, got {names!r}")
    return set(names)


def require_filter_coverage(label: str, names: set[str], filters: tuple[str, ...]) -> None:
    """Fail closed if any requested test filter matched zero passing cases."""
    if not filters:
        return
    covered = {max((p for p in filters if name.startswith(p)), key=len, default=None) for name in names}
    missing = [prefix for prefix in filters if prefix not in covered]
    if missing:
        raise ValueError(f"{label}: no passing tests matched filter(s): {', '.join(missing)}")


def run_filtered_tests(
    package: str,
    *,
    target: tuple[str, ...] = (),
    features: tuple[str, ...] = (),
    filters: tuple[str, ...] = (),
    allow_ignored: bool = False,
    env: dict[str, str] | None = None,
) -> set[str]:
    cmd = ["cargo", "test", "--locked", "-p", package]
    for feat in features:
        cmd.extend(["--features", feat])
    cmd.extend(target)
    cmd.append("--")
    cmd.extend(filters)
    cmd.extend(LIBTEST_FORMAT)
    run_env = os.environ.copy() if env is None else env
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        env=run_env,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    print(result.stdout, end="", flush=True)
    result.check_returncode()
    label = f"{package} {' '.join(target)}".strip()
    names = passed_tests(label, result.stdout, allow_ignored=allow_ignored)
    require_filter_coverage(label, names, filters)
    return names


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


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run a single Cargo test target and require non-zero matched passes.")
    parser.add_argument("--package", "-p", required=True)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--lib", action="store_true")
    group.add_argument("--bin", dest="bin_target")
    group.add_argument("--test", dest="test_target")
    group.add_argument("--example", dest="example_target")
    parser.add_argument("--features", action="append", default=[])
    parser.add_argument("--filter", dest="filters", action="append", default=[])
    parser.add_argument("--allow-ignored", action="store_true")
    args = parser.parse_args(argv)
    if args.lib:
        target: tuple[str, ...] = ("--lib",)
    elif args.bin_target:
        target = ("--bin", args.bin_target)
    elif args.test_target:
        target = ("--test", args.test_target)
    else:
        target = ("--example", args.example_target)
    run_filtered_tests(
        args.package,
        target=target,
        features=tuple(args.features),
        filters=tuple(args.filters),
        allow_ignored=args.allow_ignored,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
