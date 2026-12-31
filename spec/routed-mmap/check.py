"""Check the source sites of every action, then run the shared bounded checker."""
import importlib.util
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location(
    "bounded_checker", ROOT.parent / "routed-request/check.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)
CHECKER.ROOT = ROOT
CHECKER.MODEL = "Cases.tla"


def check_sites():
    """Every action of Next names functions that the source still has."""
    model = (ROOT / "RoutedMmap.tla").read_text()
    following = model.split("\nNext ==\n", 1)[1].split("\nSpec ==", 1)[0]
    actions = set(re.findall(r"\\/\s*([A-Z]\w+)", following))
    manifest = json.loads((ROOT / "sites.json").read_text())
    if actions != set(manifest["functions"]):
        raise RuntimeError(f"actions without a site, or sites without an action: "
                           f"{sorted(actions ^ set(manifest['functions']))}")
    for action, sites in manifest["functions"].items():
        for file, names in sites.items():
            source = (ROOT.parents[1] / file).read_text()
            for name in names:
                form = rf"^static .*\b{name}\(" if file.endswith(".c") else \
                    rf"^\s*(pub(\([^)]*\))? )?(const |unsafe )*fn {name}\b"
                if not re.search(form, source, re.M):
                    raise RuntimeError(f"{action}: {file} has no function {name}")


if __name__ == "__main__":
    CHECKER.start(check_sites)
