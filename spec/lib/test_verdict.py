import unittest
from ordering import prepare
from verdict import interpret


class Verdict(unittest.TestCase):
    def setUp(self):
        self.events = prepare([
            dict(producer="a", seq=1, monotonic_ns=1),
            dict(producer="a", seq=2, monotonic_ns=2)])
        self.result = dict(resource_failure=None, state_directory_removed=True,
                           states=4, exit=12)

    def test_only_named_complete_witness_accepts(self):
        text = ('<<"frontier-summary", 2, {}>>\n'
                '<<"terminal-witness", 2, {}>>\nInvariant NoFullTrace is violated.')
        self.assertTrue(interpret(self.events, self.result, text)["accepted"])
        for bad in (text.replace("NoFullTrace", "Other"),
                    text.replace('2, {}', '1, {2}'),
                    text.replace("terminal-witness", "missing-terminal")):
            self.assertFalse(interpret(self.events, self.result, bad)["accepted"])

    def test_resource_failure_never_accepts(self):
        result = self.result | {"resource_failure": "disk"}
        text = '<<"frontier-summary", 2, {}>>\nInvariant NoFullTrace is violated.'
        self.assertTrue(interpret(self.events, result, text)["no_verdict"])

    def test_rejection_names_first_unmatched(self):
        text = ('<<"frontier-summary", 1, {2}>>\n'
                'Model checking completed. No error has been found.')
        result = interpret(self.events, self.result | {"exit": 0}, text)
        self.assertTrue(result["rejected"])
        self.assertEqual(result["first_unmatched"]["seq"], 2)

    def test_invalid_frontier_count_fails(self):
        with self.assertRaises(ValueError):
            interpret(self.events, self.result, '<<"frontier-summary", 1, {}>>')

    def test_trace_closure_exhaustion_no_verdict(self):
        result = interpret(self.events, self.result,
                           "Invariant ClosureWithinBound is violated.")
        self.assertTrue(result["no_verdict"])
        self.assertTrue(result["closure_exhausted"])
