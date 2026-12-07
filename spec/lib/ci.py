"""Small CI entry points: ordinary dependency isolation and artifact handoff."""
import argparse
import json
import os
from pathlib import Path
import subprocess

TEST = "provider::tests::abi_callbacks_can_use_the_paired_control_proxy_without_deadlock"
FILES = ["events.ndjson", "capture.json", "clock.json", "clock.log", "test.log", "identity.json"]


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


def artifact(directory):
    directory.mkdir(parents=True, exist_ok=True)
    identity = {"run": os.environ["UMBRA_SPEC_TRACE_RUN"],
                "platform": os.environ["TRACE_PLATFORM"]}
    (directory / "identity.json").write_text(json.dumps(identity) + "\n")
    capture = directory / "capture.json"
    failures = json.loads(capture.read_text())["failures"] if capture.exists() else -1
    status = "success" if all(os.environ.get(key) == "success" for key in
                              ("CLOCK_STATUS", "CALLBACK_STATUS")) else "failure"
    row = identity | dict(test=TEST, build="spec-trace", producers=["harness"],
                          source_status=status, failures=failures, files=FILES)
    (directory / "artifact.json").write_text(json.dumps(row, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["ordinary-graphs", "artifact"])
    parser.add_argument("--directory", type=Path)
    args = parser.parse_args()
    if args.command == "ordinary-graphs":
        ordinary_graphs()
    else:
        artifact(args.directory)


if __name__ == "__main__":
    main()
