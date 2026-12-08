import itertools
import unittest

from ordering import candidates, plain_eligible, prepare, unmatched, validate_clock


def events(times, producers):
    counts = {}
    rows = []
    for time, producer in zip(times, producers):
        counts[producer] = counts.get(producer, 0) + 1
        rows.append(dict(monotonic_ns=time, producer=producer, seq=counts[producer]))
    return prepare(rows)


class Ordering(unittest.TestCase):
    def test_within_window_can_reorder(self):
        self.assertEqual(candidates(events([0, 50_000], ["a", "b"]), set()), {1, 2})

    def test_outside_window_strict_predecessor(self):
        self.assertEqual(candidates(events([0, 50_001], ["a", "b"]), set()), {1})

    def test_same_process_never_reorders(self):
        self.assertEqual(candidates(events([0, 1], ["a", "a"]), set()), {1})

    def test_no_transitive_tie_bucket(self):
        self.assertEqual(candidates(events([0, 40_000, 80_000], ["a", "b", "c"]), set()), {1, 2})

    def test_frontier_matches_plain_predicate(self):
        for producers in itertools.product("ab", repeat=5):
            rows = events([0, 25_000, 50_000, 75_000, 100_001], producers)
            pending = [frozenset()]
            visited = set()
            while pending:
                consumed = pending.pop()
                if consumed in visited:
                    continue
                visited.add(consumed)
                actual = candidates(rows, consumed)
                self.assertEqual(actual, plain_eligible(rows, consumed))
                pending.extend(consumed | {i} for i in actual)

    def test_deepest_frontier_tie_break(self):
        rows = events([0, 1, 2], ["a", "b", "c"])
        self.assertEqual(unmatched(rows, [{1}, {2, 3}, {1, 3}])["index"], 2)

    def clock(self, **patch):
        good = dict(run="r", platform="linux", samples=[[0, 10, 20]] * 64, bound_ns=20)
        validate_clock(good | patch, "r", "linux")

    def test_clock_valid(self):
        self.clock()

    def test_clock_missing(self):
        with self.assertRaises((ValueError, KeyError)):
            validate_clock({}, "r", "linux")
        with self.assertRaises(ValueError):
            self.clock(samples=[])

    def test_clock_bracket_violation(self):
        with self.assertRaises(ValueError):
            self.clock(samples=[[0, 30, 20]] * 64)

    def test_clock_above_window(self):
        with self.assertRaises(ValueError):
            self.clock(samples=[[0, 10, 50_001]] * 64, bound_ns=50_001)

    def test_clock_wrong_run(self):
        with self.assertRaises(ValueError):
            self.clock(run="other")

    def test_clock_wrong_platform_or_bound(self):
        for patch in (dict(platform="macos"), dict(bound_ns=21)):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                self.clock(**patch)

    def test_clock_single_scheduling_outlier(self):
        samples = [[0, 10, 20]] * 63 + [[0, 10, 100_000]]
        self.clock(samples=samples, bound_ns=20)
        self.clock(samples=[[0, 10, 20]] * 33 + [[0, 10, 100_000]] * 31, bound_ns=20)
        with self.assertRaises(ValueError):
            self.clock(samples=[[0, 10, 20]] * 32 + [[0, 10, 100_000]] * 32,
                       bound_ns=100_000)

    def test_clock_majority_wide(self):
        with self.assertRaises(ValueError):
            self.clock(samples=[[0, 10, 20]] * 31 + [[0, 10, 100_000]] * 33,
                       bound_ns=100_000)


if __name__ == "__main__":
    unittest.main()
