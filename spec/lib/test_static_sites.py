import json
from pathlib import Path
import unittest
from static_sites import validate


class StaticSites(unittest.TestCase):
    def test_internal_declared(self):
        manifest = dict(observable=["m.Action"], internal=["m.Tick"],
                        actions=["m.Action", "m.Tick"],
                        sites=[dict(action="m.Action")])
        validate(manifest["sites"], manifest)
        with self.assertRaises(ValueError):
            validate(manifest["sites"], manifest | {"internal": []})

    def test_deleting_site_and_runtime_condition_fail(self):
        site = dict(action="m.Action", conditions=[])
        manifest = dict(observable=["m.Action"], internal=[], actions=["m.Action"], sites=[site])
        for actual in ([], [site | {"action": "m.Unknown"}],
                       [site | {"conditions": ["if enabled"]}]):
            with self.assertRaises(ValueError):
                validate(actual, manifest)

    def test_deleting_mapping_arm_fails(self):
        root = Path(__file__).resolve().parents[2]
        manifest = json.loads((root / "spec/routed-request/sites.json").read_text())
        mapping = (root / manifest["mapping"]).read_text()
        validate(manifest["sites"], manifest, mapping)
        arm = next(line for line in mapping.splitlines()
                   if 'e.action = "Send" ->' in line)
        deleted = mapping.replace(arm, "", 1)
        with self.assertRaisesRegex(ValueError, "source observations and model action arms differ"):
            validate(manifest["sites"], manifest, deleted)
