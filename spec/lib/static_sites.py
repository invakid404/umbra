"""Compare parsed source observations in both directions with a model manifest."""
import argparse
import json
from pathlib import Path
import subprocess


def validate(actual, manifest):
    observed = set(manifest["observable"])
    internal = set(manifest["internal"])
    if observed & internal or observed | internal != set(manifest["actions"]):
        raise ValueError("all actions must be explicitly observable or internal")
    if {site["action"] for site in actual} != observed:
        raise ValueError("mapped actions and source sites differ")
    normalize = lambda rows: sorted(json.dumps(row, sort_keys=True) for row in rows)
    if normalize(actual) != normalize(manifest["sites"]):
        raise ValueError("site missing, added, or enclosing conditions changed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--parser", required=True)
    parser.add_argument("manifest", type=Path)
    args = parser.parse_args()
    manifest = json.loads(args.manifest.read_text())
    actual = json.loads(subprocess.check_output(
        [args.parser, *manifest["source_files"]], text=True))
    validate(actual, manifest)
    print(f"checked {len(actual)} source sites")


if __name__ == "__main__":
    main()
