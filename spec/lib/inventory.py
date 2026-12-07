"""Fail closed against the committed expected artifact inventory."""
import argparse
import json
from pathlib import Path


def validate(expected, actual, run):
    keys = ("test", "platform", "build", "producers")
    remaining = list(expected)
    if not remaining:
        raise ValueError("empty expected artifact inventory")
    seen = set()
    for artifact in actual:
        if artifact["run"] != run:
            raise ValueError("wrong-run artifact")
        identity = (artifact["test"], artifact["platform"])
        if identity in seen:
            raise ValueError("duplicate artifact")
        seen.add(identity)
        if artifact["source_status"] != "success":
            raise ValueError("failed or skipped source job")
        if artifact["failures"] != 0:
            raise ValueError("trace write failures")
        matching = [row for row in remaining if all(row[k] == artifact[k] for k in keys)]
        if len(matching) != 1:
            raise ValueError("wrong test/platform/build/producer artifact")
        remaining.remove(matching[0])
        files = artifact["files"]
        if not files or any(not Path(f).is_file() or Path(f).stat().st_size == 0 for f in files):
            raise ValueError("missing or empty artifact files")
    if remaining:
        raise ValueError("expected traces were not produced: " +
                         ", ".join(row["test"] + "/" + row["platform"] for row in remaining))


def inspect(manifest, directory, run):
    actual = []
    expected = json.loads(manifest.read_text())
    for path in directory.rglob("artifact.json"):
        row = json.loads(path.read_text())
        matching = [item for item in expected if item["platform"] == row["platform"]]
        if len(matching) != 1 or row["files"] != matching[0]["files"]:
            raise ValueError("artifact required file inventory differs")
        if any(Path(file).name != file for file in row["files"]):
            raise ValueError("artifact file must be a basename")
        identity = json.loads((path.parent / "identity.json").read_text())
        if identity != {"run": run, "platform": row["platform"]}:
            raise ValueError("artifact identity mismatch")
        capture = json.loads((path.parent / "capture.json").read_text())
        if capture != {"failures": 0, "reader_ok": True} or row["failures"] != 0:
            raise ValueError("capture reports failure")
        for name in ("clock.log", "test.log"):
            text = (path.parent / name).read_text()
            if text.count("test result: ok. 1 passed; 0 failed; 0 ignored;") != 1:
                raise ValueError(f"{name}: expected exactly one passing test")
        row["files"] = [str(path.parent / file) for file in row["files"]]
        actual.append(row)
    validate(expected, actual, run)
    print(f"verified {len(actual)} expected trace artifacts")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--run", required=True)
    args = parser.parse_args()
    inspect(args.manifest, args.directory, args.run)


if __name__ == "__main__":
    main()
