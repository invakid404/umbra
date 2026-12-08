import copy
import json
from pathlib import Path
import tempfile
import unittest

from trace_input import load


class InputContracts(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name) / "trace.ndjson"
        self.manifest = dict(model="example", actions=["Action"],
                             producers={"p": {"role": "Harness"}})
        common = dict(pid=1, producer="p", role="Harness", run="run", thread=1,
                      context={}, fields={})
        self.rows = [
            common | dict(model="trace", action="Start", seq=1, monotonic_ns=1),
            common | dict(model="example", action="Action", seq=2, monotonic_ns=2),
            common | dict(model="trace", action="End", seq=3, monotonic_ns=3,
                          fields={"count": 2, "failures": 0}),
        ]

    def read(self, rows=None, manifest=None):
        rows = self.rows if rows is None else rows
        self.path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        return load([self.path], manifest or self.manifest, "run")

    def change(self, index, **fields):
        rows = copy.deepcopy(self.rows)
        rows[index].update(fields)
        return rows

    def test_valid_trace(self):
        rows, errors = self.read()
        self.assertEqual(len(rows), 1)
        self.assertEqual(errors, [])

    def test_trace_missing_input(self):
        with self.assertRaisesRegex(ValueError, "missing trace"):
            load([self.path], self.manifest, "run")

    def test_trace_empty_input(self):
        self.path.write_text("")
        with self.assertRaisesRegex(ValueError, "empty trace"):
            load([self.path], self.manifest, "run")

    def test_trace_malformed_json(self):
        self.path.write_text("{bad}\n")
        with self.assertRaises(json.JSONDecodeError):
            load([self.path], self.manifest, "run")

    def test_trace_unknown_model(self):
        with self.assertRaisesRegex(ValueError, "unknown model"):
            self.read(self.change(1, model="unknown"))

    def test_trace_unknown_action(self):
        with self.assertRaisesRegex(ValueError, "unknown action"):
            self.read(self.change(1, action="Unknown"))

    def test_trace_absent_producer(self):
        manifest = self.manifest | {"producers": self.manifest["producers"] | {"q": {"role": "Peer"}}}
        self.assertIn("absent producer", self.read(manifest=manifest)[1])

    def test_trace_absent_end(self):
        self.assertIn("absent end", self.read(self.rows[:-1])[1])

    def test_end_without_start(self):
        manifest = self.manifest | {
            "producers": self.manifest["producers"] | {"q": {"role": "Harness"}}}
        end = self.rows[-1] | {
            "producer": "q", "seq": 1, "fields": {"count": 0, "failures": 0}}
        with self.assertRaisesRegex(ValueError, "absent producer start"):
            self.read(self.rows + [end], manifest)

    def test_trace_sequence_gap(self):
        with self.assertRaisesRegex(ValueError, "gap"):
            self.read(self.change(1, seq=4))

    def test_trace_sequence_duplicate(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.read(self.change(1, seq=1))

    def test_trace_backwards_timestamp(self):
        with self.assertRaisesRegex(ValueError, "backwards"):
            self.read(self.change(0, monotonic_ns=10))

    def test_trace_overflow(self):
        with self.assertRaisesRegex(ValueError, "overflow"):
            self.read(self.change(1, fields={"oversize": "x" * 4096}))

    def test_trace_wrong_role(self):
        with self.assertRaisesRegex(ValueError, "role"):
            self.read(self.change(1, role="Other"))

    def test_trace_wrong_run_identity(self):
        with self.assertRaisesRegex(ValueError, "run identity"):
            self.read(self.change(1, run="other"))

    def test_trace_write_failure_no_verdict(self):
        with self.assertRaisesRegex(ValueError, "write failure"):
            self.read(self.change(2, fields={"count": 2, "failures": 1}))

    def test_trace_cut_off(self):
        self.read()
        self.path.write_bytes(self.path.read_bytes()[:-1])
        self.assertIn("cut-off trace", load([self.path], self.manifest, "run")[1])

    def test_trace_terminal_prefix_refused(self):
        self.assertIn("absent end", self.read(self.rows[:-1])[1])

    def test_trace_unconsumed_suffix(self):
        rows = self.rows + [self.rows[1] | {"seq": 4, "monotonic_ns": 4}]
        with self.assertRaisesRegex(ValueError, "after end"):
            self.read(rows)
