"""Check frozen 0.0.67 inputs without requiring Git history or the old Rust tree.

To audit the fixture, read its two source ranges at the recorded commit.
In ACTIONS, use the first argument of act and expand rating via
PHOTO_RATING_ACTIONS. In settings!, take only top-level field names before
the paired constraints. Check their owners against ownership_source.
"""
from collections import Counter
import json
from pathlib import Path
import re

BASELINE = Path(__file__).parent / "fixtures" / "iris-next-baseline.json"


def check_baseline(features: str) -> None:
    """Match both legacy columns by name and feature, independent of ordering."""
    frozen = json.loads(BASELINE.read_text(encoding="utf-8"))
    rows = {}
    for line in features.splitlines():
        if not line.startswith("| F"):
            continue
        cells = [cell.strip() for cell in line.strip("|").split("|")]
        key = cells[0]
        if len(cells) != 6 or key in rows:
            raise ValueError(f"FEATURES malformed or duplicate row: {key}")
        rows[key] = cells

    for column, kind, count in ((4, "actions", 100), (5, "settings", 98)):
        baseline = frozen[kind]
        names = [name for values in baseline.values() for name in values]
        if len(names) != count or len(set(names)) != count:
            raise ValueError(f"FEATURES fixture must contain {count} unique {kind}")
        for key in sorted(rows.keys() | baseline.keys()):
            expected = set(baseline.get(key, []))
            if key not in rows:
                raise ValueError(f"FEATURES missing {key} for {kind}: {sorted(expected)}")
            cell = rows[key][column]
            tokens = [] if cell == "—" else cell.split()
            if not cell or any(not re.fullmatch(r"`[a-z0-9_]+`", token) for token in tokens):
                raise ValueError(f"FEATURES {key} malformed {kind}: {cell!r}")
            actual = [token[1:-1] for token in tokens]
            if len(set(actual)) != len(actual):
                raise ValueError(f"FEATURES {key} duplicate {kind}: {cell}")
            missing, extra = expected - set(actual), set(actual) - expected
            if missing or extra:
                raise ValueError(f"FEATURES {key} {kind} missing {sorted(missing)}, extra {sorted(extra)}")
    # The document and notes extensions have no dedicated legacy action IDs.
    for key in ("F08", "F21", "F27", "F28"):
        if key not in rows or rows[key][1] != "移出":
            raise ValueError(f"FEATURES {key} migrated feature must remain marked 移出")
    disposition = Counter()
    for key, actions in frozen["actions"].items():
        disposition[rows[key][1]] += len(actions)
    if disposition != {"保留": 71, "重写": 25, "移出": 4}:
        raise ValueError(f"FEATURES changed action disposition: {dict(disposition)}")
