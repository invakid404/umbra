import copy
import json
from pathlib import Path
import unittest
from check_trace import plugin
from trace_input import load

MODEL = Path(__file__).resolve().parents[1] / "routed-request"
SCHEMA = plugin(MODEL / "schema.py", "callback_schema_contracts")


class SchemaFields(unittest.TestCase):
    def setUp(self):
        manifest = json.loads((MODEL / "manifest.json").read_text())
        self.settings = manifest["profiles"]["callback"] | {
            "model": manifest["model"], "actions": manifest["actions"]}
        self.events, errors = load([MODEL / "fixtures/good.ndjson"], self.settings, "fixture")
        self.assertEqual(errors, [])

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
