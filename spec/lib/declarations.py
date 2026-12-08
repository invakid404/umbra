"""Discover tagged tests and derive unique artifact inventories."""
import hashlib
import json
from pathlib import Path

FILES = ["events.ndjson", "capture.json", "clock.json", "clock.log", "test.log", "identity.json"]
KEY = ("model", "profile", "test", "platform")


def key(row):
    return tuple(row[name] for name in KEY)


def artifact_name(row):
    digest = hashlib.sha256(json.dumps(key(row)).encode()).hexdigest()
    return "protocol-trace-" + digest


def plan(root):
    rows = []
    seen = set()
    for path in sorted(Path(root).glob("*/traced-tests.json")):
        for declaration in json.loads(path.read_text()):
            if declaration["model"] != path.parent.name:
                raise ValueError("declaration model differs from directory")
            for platform in declaration["platforms"]:
                row = declaration | {
                    "platform": platform, "build": ",".join(declaration["features"]),
                    "files": FILES, "directory": str(path.parent),
                    "runner": {"macos": "macos-15", "linux": "ubuntu-latest"}[platform],
                }
                if key(row) in seen:
                    raise ValueError("duplicate declared trace key")
                seen.add(key(row))
                row["artifact"] = artifact_name(row)
                rows.append(row)
    if not rows:
        raise ValueError("empty traced-test declarations")
    return rows
