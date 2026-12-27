#!/usr/bin/env python3
"""Total anonymous NyxID public page hits from a frontend nginx log stream."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import sys

MAX_LABELS = 128
MAX_LABEL_BYTES = 16 * 1024
MAX_RECORD_BYTES = 256
LABEL = re.compile(r"(en|zh):[a-z0-9][a-z0-9/-]{0,95}")


def load_labels(path):
    with path.open("rb") as inventory:
        encoded = inventory.read(MAX_LABEL_BYTES + 1)
    if len(encoded) > MAX_LABEL_BYTES:
        raise ValueError("public page inventory is too large")
    labels = json.loads(encoded)
    if (not isinstance(labels, list) or not 1 <= len(labels) <= MAX_LABELS
            or any(not isinstance(label, str) or not LABEL.fullmatch(label) for label in labels)
            or len(set(labels)) != len(labels)):
        raise ValueError("invalid public page inventory")
    return set(labels)


def tally(source, labels):
    counts = Counter()
    while line := source.readline(MAX_RECORD_BYTES + 1):
        if len(line) > MAX_RECORD_BYTES:
            # Discard the rest of an oversized line before recognizing another
            # record, even if its suffix happens to look like hit JSON.
            while not line.endswith(b"\n"):
                line = source.readline(MAX_RECORD_BYTES + 1)
                if not line:
                    break
            continue
        if not line.startswith(b"{"):
            continue
        try:
            row = json.loads(line)
        except (ValueError, RecursionError):
            continue
        if not isinstance(row, dict) or row.keys() != {"event", "page"}:
            continue
        page = row["page"]
        if row["event"] == "nyxid.public_page_hit" and isinstance(page, str) and page in labels:
            counts[page] += 1
    return {"total": sum(counts.values()), "pages": dict(sorted(counts.items()))}


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--labels", type=Path,
                      default=Path(__file__).resolve().parent.parent / "dist/public-page-hit-labels.json",
                      help="Label inventory from the serving frontend build")
    config = args.parse_args()
    try:
        labels = load_labels(config.labels)
    except (OSError, ValueError, RecursionError):
        args.error("could not load the serving build's public page label inventory")
    print(json.dumps(tally(sys.stdin.buffer, labels)))


if __name__ == "__main__":
    main()
