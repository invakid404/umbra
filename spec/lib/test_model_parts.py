"""The hosted job runs each model's configurations in parts."""
import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "bounded_checker", Path(__file__).resolve().parents[1] / "routed-request/check.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


class Parts(unittest.TestCase):
    def test_each_row_is_in_one_part(self):
        rows = list(range(27))
        for count in (1, 2, 3, 27):
            parts = [CHECKER.part(rows, f"{i + 1}/{count}") for i in range(count)]
            self.assertEqual(sorted(sum(parts, [])), rows)

    def test_no_part(self):
        for name in ("", "0/3", "4/3", "1", "1/0", "1/3 "):
            with self.assertRaises(ValueError):
                CHECKER.part([1], name)


if __name__ == "__main__":
    unittest.main()
