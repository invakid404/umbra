"""Transport-independent trace envelope and producer completeness checks."""
import json
from pathlib import Path


def load(paths, manifest, run):
    rows = []
    seen = {}
    ended = set()
    problems = []
    required = set(manifest["producers"])
    for path in paths:
        path = Path(path)
        if not path.is_file():
            raise ValueError(f"missing trace: {path.name}")
        data = path.read_bytes()
        if not data:
            raise ValueError(f"empty trace: {path.name}")
        if not data.endswith(b"\n"):
            problems.append("cut-off trace")
        for line in data.splitlines():
            if len(line) + 1 > 4096:
                raise ValueError("event overflow")
            event = json.loads(line)
            keys = {"model", "action", "seq", "monotonic_ns", "pid", "producer",
                    "role", "run", "thread", "context", "fields"}
            if not isinstance(event, dict) or set(event) != keys:
                raise ValueError("unknown or absent envelope fields")
            if event["run"] != run:
                raise ValueError("wrong run identity")
            producer = event["producer"]
            if producer not in required:
                raise ValueError("unexpected producer")
            if event["role"] != manifest["producers"][producer]["role"]:
                raise ValueError("wrong role")
            for name in ("seq", "monotonic_ns", "pid", "thread"):
                if type(event[name]) is not int or not 0 < event[name] < 2**63:
                    raise ValueError(f"invalid {name}")
            if not isinstance(event["context"], dict) or not isinstance(event["fields"], dict):
                raise ValueError("invalid event fields/context")
            previous = seen.get(producer)
            expected = 1 if previous is None else previous["seq"] + 1
            if event["seq"] != expected:
                raise ValueError("sequence gap or duplicate")
            if previous and (event["monotonic_ns"] < previous["monotonic_ns"]
                             or event["pid"] != previous["pid"]):
                raise ValueError("backwards timestamp or changed pid")
            if producer in ended:
                raise ValueError("event after end")
            seen[producer] = event
            if event["model"] == "trace":
                if event["action"] == "Start" and expected == 1:
                    continue
                if event["action"] == "End":
                    if previous is None:
                        raise ValueError("absent producer start")
                    if event["fields"] != {"count": event["seq"] - 1, "failures": 0}:
                        raise ValueError("end count mismatch or write failure")
                    ended.add(producer)
                    continue
                raise ValueError("invalid lifecycle record")
            if previous is None:
                raise ValueError("absent producer start")
            if event["model"] != manifest["model"]:
                raise ValueError("unknown model")
            if event["action"] not in manifest["actions"]:
                raise ValueError("unknown action")
            rows.append(event)
    if not rows:
        raise ValueError("empty protocol trace")
    if set(seen) != required:
        problems.append("absent producer")
    if ended != required:
        problems.append("absent end")
    return rows, problems
