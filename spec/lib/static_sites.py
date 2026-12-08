"""Compare parsed source observations in both directions with a model manifest."""
import argparse
import json
import re
from pathlib import Path
import subprocess


def validate(actual, manifest, mapping=None):
    observed = set(manifest["observable"])
    internal = set(manifest["internal"])
    if observed & internal or observed | internal != set(manifest["actions"]):
        raise ValueError("all actions must be explicitly observable or internal")
    if {site["action"] for site in actual} != observed:
        raise ValueError("mapped actions and source sites differ")
    if mapping is not None:
        # TLA action labels are string literals in explicit CASE arms.
        code = "\n".join(line.split("\\*", 1)[0] for line in mapping.splitlines())
        actions = {manifest["model"] + "." + name
                   for name in re.findall(r'e\.action\s*=\s*"([^"]+)"\s*->', code)}
        if actions != observed:
            raise ValueError("source observations and model action arms differ")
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
    validate(actual, manifest, Path(manifest["mapping"]).read_text())
    print(f"checked {len(actual)} source sites")


if __name__ == "__main__":
    main()
