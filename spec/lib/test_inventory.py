from pathlib import Path
import tempfile
import unittest
from inventory import validate


class Inventory(unittest.TestCase):
    def test_inventory_contract(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "trace.ndjson"
            path.write_text("{}\n")
            expected = dict(test="callback", platform="linux", build="spec-trace", producers=["p"])
            actual = expected | dict(run="42", source_status="success", failures=0, files=[str(path)])
            validate([expected], [actual], "42")
            cases = [[], [actual, actual]]
            for patch in (dict(run="43"), dict(platform="macos"), dict(test="wrong"),
                          dict(build="ordinary"), dict(producers=[]), dict(files=[]),
                          dict(source_status="skipped"), dict(failures=1)):
                cases.append([actual | patch])
            for rows in cases:
                with self.subTest(rows=rows), self.assertRaises(ValueError):
                    validate([expected], rows, "42")
            path.write_text("")
            with self.assertRaisesRegex(ValueError, "empty"):
                validate([expected], [actual], "42")
