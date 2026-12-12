"""Print the changelog section shared by GitHub Releases and the signed update manifest."""
import argparse
from pathlib import Path
import re


def changes_for_version(changelog: str, version: str) -> str:
    heading = f"[v{version}]"
    matches = []
    for section in re.split(r"(?m)^##[ \t]+", changelog)[1:]:
        title, _, body = section.partition("\n")
        if title.strip() == heading or title.startswith(heading + " "):
            matches.append(re.sub(r"(?m)^---\s*\Z", "", body).strip())
    if len(matches) != 1 or not matches[0]:
        raise ValueError(f"Expected one nonempty {heading} section in CHANGELOG.md")
    return matches[0]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", help="Workspace version without the v prefix")
    args = parser.parse_args()
    changelog = Path(__file__).resolve().parents[2] / "CHANGELOG.md"
    print(changes_for_version(changelog.read_text(encoding="utf-8"), args.version))
