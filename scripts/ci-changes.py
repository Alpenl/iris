#!/usr/bin/env python3
"""Preview the Checks workflow for a change, or classify a GitHub event."""
import argparse
import ast
from pathlib import Path
import re
import subprocess
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[1]
PLUGIN_BUILDER = "scripts/build-official-plugins.py"
REBUILD_FILES = {
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain.toml",
    PLUGIN_BUILDER,
    "scripts/official_source.py",
    # The official source verifier imports its file and directory checks here.
    "scripts/release/next_install.py",
    "scripts/release/next_install_layout.py",
    "scripts/run-plugin-v2-ci.py",
    "scripts/run_evidence.py",
    "scripts/release/plugin_runtime.py",
    "scripts/rust_tests.py",
    "scripts/ci-changes.py",
    ".github/workflows/check.yml",
}
# Apart from discovered unit tests, only these exact paths qualify.
SCRIPT_INPUTS = {
    # test_package.py checks distribution promises and the versioned release notes.
    "CHANGELOG.md",
    "README.md",
    "README.zh-CN.md",
    # tests/probes/site/preview.py (via test_site_preview.py) pins SECURITY.md
    # reporting lines; check-project.py (IRIS-ARCH-009) checks docs/ARCHITECTURE.md
    # section 6; test_official_packages.py checks docs/PRODUCT.md. documentation.yml
    # does not run those gates.
    "SECURITY.md",
    "docs/ARCHITECTURE.md",
    "docs/DECISIONS.md",
    "docs/GOVERNANCE.md",
    "docs/PLUGIN_V2_ARCHITECTURE.md",
    "docs/PRODUCT.md",
    "docs/TESTING.md",
    # tools/cli/sdk_reference.py reads these as release inputs. The separate
    # documentation workflow does not run scripts/test_sdk_reference.py.
    "docs/PLUGINS.md",
    "docs/PLUGIN_PLAYBACK.md",
    "docs/PLUGIN_API_0_0_1_MIGRATION.md",
    "scripts/benchmark-plugin-v2.py",
    "scripts/performance.py",
    "scripts/bench_photo.py",
    "scripts/dev_disk.py",
    "scripts/test-folder-skips.py",
    "scripts/test-photo-mode.py",
    "scripts/test-photo-culling.py",
    "scripts/test-photo-pipeline.py",
    "scripts/test-photo-matrix.py",
    "scripts/test-photo-detail.py",
    "scripts/photo_matrix.py",
    "scripts/photo_matrix_heic.swift",
    "scripts/acceptance_bundle.py",
    "scripts/check-project.py",
    "scripts/docs_baseline.py",
    "scripts/legacy_snapshot.py",
    "scripts/fixtures/iris-legacy-release.json",
    "scripts/fixtures/iris-next-resources.json",
    "scripts/iris_tasks.py",
    "scripts/iris_evidence.py",
    ".agents/skills/iris-task/SKILL.md",
    ".agents/skills/iris-fix/SKILL.md",
    ".agents/skills/iris-review/SKILL.md",
    ".agents/skills/iris-handoff/SKILL.md",
    "scripts/fixtures/iris-next-baseline.json",
    "scripts/fixtures/iris-next-acceptance.json",
    "scripts/check-windows-installer.py",
    "scripts/ci-deps-hash.py",
    "scripts/control-client.py",
    "scripts/icc-report.py",
    "scripts/iris-plugin.py",
    "scripts/make-photo-test-media.sh",
    "scripts/make-webp-test-media.py",
    "scripts/_script_loader.py",
    "scripts/photo-harness.py",
    "scripts/photo_frames.py",
    "scripts/plugin-ui-harness.py",
    "scripts/plugin_ui_codecs.py",
    "scripts/plugin_ui_validators.py",
    "scripts/release/build-delta.py",
    "scripts/release/build-latest-manifest.py",
    "scripts/release/check-release-gate.py",
    "scripts/release/install-inno.ps1",
    "scripts/release/package.py",
    "scripts/release/package_manifest.py",
    "scripts/release/publish_release.py",
    "scripts/release/release_notes.py",
    "scripts/release/sign-latest-manifest.py",
    "scripts/release/sign-windows.ps1",
    "scripts/release/verify_payload.py",
    "scripts/release/verify_upgrade.py",
    "scripts/release/windows-installer.iss",
    ".github/workflows/cleanup-pr-caches.yml",
    ".github/workflows/media-sdk-release.yml",
    ".github/workflows/release-build.yml",
    ".github/workflows/release-cache-warm.yml",
    ".github/workflows/release-compile.yml",
    ".github/workflows/release-package.yml",
    ".github/workflows/release-policy.yml",
}


class Selection(NamedTuple):
    docs_only: bool
    scripts_only: bool
    official_plugins_changed: bool
    reason: str


def full_rebuild(reason: str) -> Selection:
    return Selection(False, False, True, f"Full checks with official plugin rebuild. {reason}")


def official_crates(source: bytes) -> tuple[str, ...]:
    # Inspect the selected revision without executing its build script.
    for node in ast.parse(source).body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == "OFFICIAL_SOURCE_CRATES" for t in node.targets
        ):
            names = ast.literal_eval(node.value)
            if isinstance(names, tuple) and names and all(isinstance(n, str) and n for n in names):
                return names
    raise ValueError("missing official source list")


# These fixtures and native sandbox probes require platform builds (including
# linux-native for Landlock/seccomp), but never enter an official bundle.
WINDOW_FIXTURES = frozenset({
    "scripts/test_component_probe.py",
    "tests/probes/component/worker.rs",
    "tests/probes/media/generate.py", "tests/probes/media/timeline.mkv",
    "tests/probes/plugin_ui/command.js", "tests/probes/plugin_ui/panel.jsx",
    "tests/probes/plugin_ui/plugin.json",
})


def classify(paths: list[str], crates: tuple[str, ...]) -> Selection:
    if not paths:
        return full_rebuild("No changed files detected.")
    rebuild_dirs = (".cargo/", "Resources/OfficialSource/", "Resources/Plugins/", "contracts/", "sdk/", "plugins/bundled/",
                    *(f"crates/{name}/" for name in crates))
    script = other = None
    for path in paths:
        if path in REBUILD_FILES or path.startswith(rebuild_dirs):
            return full_rebuild(f"Build input or check policy changed at {path!a}.")
        if path in WINDOW_FIXTURES:
            other = other or path
        # Match the top-level unittest discovery in check-project.py.
        elif path in SCRIPT_INPUTS or re.fullmatch(r"scripts/test_[A-Za-z0-9_]+\.py", path):
            script = script or path
        elif path.isprintable() and re.fullmatch(r"(?:docs/.*|[^/]+)\.md", path):
            continue
        elif (path.startswith(("scripts/", ".agents/", ".github/", "docs/", "examples/plugins/"))
              or (path.startswith("apps/desktop/src/ui/") and path.endswith(".rs"))):
            other = other or path
        else:
            # Newly introduced production inputs (including apps and tools)
            # cannot skip the rebuild until their impact is known.
            return full_rebuild(f"Unknown build impact at {path!a}.")
    if other:
        return Selection(False, False, False, f"Full checks. {other!a} needs the platform builds.")
    if script:
        return Selection(False, True, False, f"Script checks. {script!a} needs project and packaging tests.")
    return Selection(True, False, False, "Docs only. All changed files are Markdown under docs/ or at the root.")


def git(*args: str) -> bytes:
    return subprocess.check_output(
        ["git", "--no-optional-locks", *args], cwd=ROOT, stderr=subprocess.PIPE,
    )


def commit(revision: str) -> str:
    return git("rev-parse", "--verify", "--end-of-options", revision + "^{commit}").decode("ascii").strip()


def paths_z(raw: bytes) -> list[str]:
    paths = raw.decode("utf-8", "surrogateescape").split("\0")
    if paths.pop() or not all(paths):
        raise ValueError("malformed git path list")
    return paths


def diff_paths(*revisions: str) -> list[str]:
    # A rename out of a protected directory must include its deleted source.
    return paths_z(git(
        "diff", "--name-only", "--no-renames", "--no-ext-diff", "--no-textconv", "-z", *revisions, "--",
    ))


def pure_registration(paths: list[str], base: str, head: str) -> bool:
    """Only a verified batch or continuation of the same candidate skips platform builds."""
    tables = {"docs/TASKS.md", "docs/ACCEPTANCE.md"}
    added = set(paths) - tables
    if not added or not tables.issubset(paths) or head != commit("HEAD") or git("status", "--porcelain"):
        return False
    keys = set()
    for path in added:
        match = re.fullmatch(r"docs/records/(M[0-9]+-[0-9]+[a-z]+)/[0-9a-f]{64}\.json", path)
        if not match or match[1] in keys:
            return False
        keys.add(match[1])
    from iris_tasks import load_records, registration_keys

    _, approved = load_records(ROOT)
    candidates = {approved[key]["revision"] for key in keys if key in approved}
    if len(candidates) != 1 or not keys <= approved.keys():
        return False
    candidate, = candidates
    try:
        before = set() if base == candidate else registration_keys(ROOT, candidate, base)
        after = registration_keys(ROOT, candidate, head)
        return not before.intersection(keys) and before | keys == after
    except ValueError:
        # A shallow PR or a mixed edit cannot prove the shortcut. Run platform checks.
        return False


def select(event: str | None, base: str | None, head: str | None) -> Selection:
    if event is not None and event != "pull_request":
        return full_rebuild(f"Event {event!a} always runs the complete workflow.")

    failure = "Could not resolve the requested revisions."
    try:
        if event == "pull_request":
            failure = "Both PR merge parents must be available."
            head = commit("HEAD")
            base = commit(head + "^1")
            commit(head + "^2")
        elif base is not None:
            base, head = commit(base), commit(head if head is not None else "HEAD")

        failure = "Could not list changed files."
        if base is None:
            # A working-tree undo must not hide a change staged for the next commit.
            paths = diff_paths("--cached", "HEAD") + diff_paths()
            paths.extend(paths_z(git("ls-files", "--others", "--exclude-standard", "-z")))
        else:
            paths = diff_paths(base, head)

        failure = "Could not verify the official plugin input list."
        source = git("show", f"{head}:{PLUGIN_BUILDER}") if head else (ROOT / PLUGIN_BUILDER).read_bytes()
        crates = official_crates(source)
        failure = "Could not verify the registration against its candidate."
        if base and head and pure_registration(paths, base, head):
            return Selection(False, True, False, "Script checks. Verified registration for one candidate.")
        return classify(paths, crates)
    except (OSError, subprocess.CalledProcessError, ImportError, ValueError, SyntaxError):
        return full_rebuild(failure)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--local", action="store_true", help=(
        "Check HEAD against the index, the index against the working tree, "
        "and non-ignored untracked files."
    ))
    mode.add_argument("--base", help="Compare two committed trees, starting at this revision.")
    mode.add_argument("--event", help="GitHub event name. Only pull_request may skip jobs.")
    parser.add_argument("--head", help="End revision for --base (default HEAD).")
    parser.add_argument("--github-output", type=Path, help="Append the three job outputs in --event mode.")
    args = parser.parse_args()
    if args.head is not None and args.base is None:
        parser.error("--head requires --base")
    if args.github_output and args.event is None:
        parser.error("--github-output requires --event")

    result = select(args.event, args.base, args.head)
    outputs = (
        f"docs_only={str(result.docs_only).lower()}\n"
        f"scripts_only={str(result.scripts_only).lower()}\n"
        f"official_plugins_changed={str(result.official_plugins_changed).lower()}\n"
    )
    print(result.reason)
    print(outputs, end="")
    if args.github_output:
        with args.github_output.open("a", encoding="utf-8", newline="\n") as stream:
            stream.write(outputs)


if __name__ == "__main__":
    main()
