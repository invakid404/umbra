import copy
import json
from pathlib import Path
import unittest
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "lib"))
from check_trace import plugin
from trace_input import load

MODEL = Path(__file__).resolve().parent
SCHEMA = plugin(MODEL / "schema.py", "callback_schema_contracts")


class SchemaFields(unittest.TestCase):
    def setUp(self):
        manifest = json.loads((MODEL / "manifest.json").read_text())
        self.settings = manifest["profiles"]["callback"] | {
            "model": manifest["model"], "actions": manifest["actions"]}
        self.events, errors = load([MODEL / "fixtures/good.ndjson"], self.settings, "fixture")
        self.assertEqual(errors, [])

    def test_every_observation_rejects_other_registered_peers(self):
        SCHEMA.validate(copy.deepcopy(self.events), self.settings)
        for index, event in enumerate(self.events):
            for peer in self.settings["peers"]:
                if peer == event["context"]["peer"]:
                    continue
                events = copy.deepcopy(self.events)
                events[index]["context"]["peer"] = peer
                with self.subTest(action=event["action"], index=index, peer=peer):
                    with self.assertRaises(ValueError):
                        SCHEMA.validate(events, self.settings)

    def test_shared_class_cannot_override_context(self):
        for action in ("Send", "Transmitted", "ValidateResponse", "OperationError"):
            events = copy.deepcopy(self.events)
            event = next(e for e in events if e["action"] == action)
            event["context"]["class"] = "ReadMemory" if event["fields"]["class"] == "Decode" else "Decode"
            with self.subTest(action=action):
                with self.assertRaises(ValueError):
                    SCHEMA.validate(events, self.settings)

    def test_callback_field_types_and_bounds(self):
        SCHEMA.validate(copy.deepcopy(self.events), self.settings)
        for action, field, invalid in [
            ("Send", "task", "one"), ("Send", "thread", 2**64),
            ("DecodeStart", "abi_class", False),
            ("MemorySend", "task", 1),
            ("MemorySend", "task", {"native_id": 1}),
            ("MemorySend", "task", {"native_id": 1, "generation": -1}),
            ("OperationError", "error_kind", ["NotImplemented"]),
            ("OperationError", "error_kind", "x" * 257),
            ("ValidateResponse", "decoded_kind", {}),
            ("ValidateDecoded", "error", {}),
        ]:
            events = copy.deepcopy(self.events)
            next(e for e in events if e["action"] == action)["fields"][field] = invalid
            with self.subTest(action=action, field=field, invalid=invalid):
                with self.assertRaises(ValueError):
                    SCHEMA.validate(events, self.settings)
