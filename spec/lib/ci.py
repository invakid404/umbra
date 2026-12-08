"""Small CI entry points: ordinary dependency isolation and artifact handoff."""
import argparse
import json
import os
from pathlib import Path
import subprocess

from declarations import key, plan
from inventory import inspect


def ordinary_graphs():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"]))
    members = set(metadata["workspace_members"])
    for package in metadata["packages"]:
        if package["id"] not in members or package["name"] == "umbra-spec-trace":
            continue
        tree = subprocess.check_output(
            ["cargo", "tree", "-p", package["name"], "--prefix", "none"], text=True)
        if "umbra-spec-trace " in tree:
            raise ValueError(f"ordinary graph includes recorder: {package['name']}")
        print(f"ordinary graph isolated: {package['name']}")


def produce(root, directory, platform, run, artifact=None):
    failed = False
    selected = [row for row in plan(root) if row["platform"] == platform
                and (artifact is None or row["artifact"] == artifact)]
    if not selected:
        raise ValueError("no declared trace matches capture selection")
    for row in selected:
        output = directory / row["artifact"]
        output.mkdir(parents=True, exist_ok=False)
        identity = {"run": run, "platform": platform}
        (output / "identity.json").write_text(json.dumps(identity) + "\n")
        env = os.environ | {"UMBRA_SPEC_TRACE_OUTPUT": str(output.resolve()),
                            "UMBRA_SPEC_TRACE_RUN": run}
        commands = [
            ["cargo", "test", "-p", "umbra-spec-trace", "--features", "spec-trace",
             "--test", "clock", "cross_process_clock_spread", "--", "--exact",
             "--nocapture", "--test-threads=1"],
            ["cargo", "test", "-p", row["package"], *row["target"],
             "--features", row["build"], row["test"], "--", "--exact",
             "--nocapture", "--test-threads=1"],
        ]
        status = "success"
        for name, command in zip(("clock.log", "test.log"), commands):
            with (output / name).open("w") as log:
                code = subprocess.run(command, env=env, stdout=log,
                                      stderr=subprocess.STDOUT).returncode
            print((output / name).read_text(), flush=True)
            if code:
                status = "failure"
                break
        capture = output / "capture.json"
        failures = json.loads(capture.read_text())["failures"] if capture.exists() else -1
        artifact = row | identity | {"source_status": status, "failures": failures}
        (output / "artifact.json").write_text(json.dumps(artifact, indent=2) + "\n")
        failed |= status != "success"
    return int(failed)


def validate_traces(root, directory, run, output):
    from check_trace import check
    actual = inspect(root, directory, run)
    expected = {key(row): row for row in plan(root)}
    failed = False
    for artifact in actual:
        row = expected[key(artifact)]
        source = Path(artifact["_directory"])
        print("Checking", row["model"], row["profile"], row["test"], row["platform"], flush=True)
        result = check(Path(row["directory"]), row["profile"], [source / "events.ndjson"],
                       json.loads((source / "clock.json").read_text()),
                       json.loads((source / "identity.json").read_text()),
                       output / row["artifact"], os.environ["TLA_JAR"],
                       os.environ["COMMUNITY_JAR"], os.environ["JAVA"], os.environ["JAVAC"])
        failed |= not result["accepted"]
        print(json.dumps(result, sort_keys=True), flush=True)
    return int(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["ordinary-graphs", "plan", "matrix", "produce", "validate"])
    parser.add_argument("--root", type=Path, default=Path("spec"))
    parser.add_argument("--directory", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--platform")
    parser.add_argument("--run")
    parser.add_argument("--artifact")
    args = parser.parse_args()
    if args.command == "ordinary-graphs":
        ordinary_graphs()
    elif args.command == "plan":
        print(json.dumps(plan(args.root), indent=2))
    elif args.command == "matrix":
        print(json.dumps({"include": plan(args.root)}, separators=(",", ":")))
    elif args.command == "produce":
        return produce(args.root, args.directory, args.platform, args.run, args.artifact)
    else:
        return validate_traces(args.root, args.directory, args.run, args.output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
