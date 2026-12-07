from pathlib import Path
import tempfile
import unittest
from inventory import validate
from inventory import inspect
import json


class Inventory(unittest.TestCase):
    def test_exact_one_test(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = ["capture.json", "identity.json", "clock.log", "test.log"]
            expected = dict(model="example", profile="sample", test="callback", platform="linux", build="spec-trace",
                            producers=["p"], files=files)
            artifact = expected | dict(run="42", source_status="success", failures=0)
            manifest = root / "expected.json"
            manifest.write_text(json.dumps([expected]))
            contents = {
                "artifact.json": json.dumps(artifact),
                "capture.json": '{"failures":0,"reader_ok":true}',
                "identity.json": '{"run":"42","platform":"linux"}',
                "clock.log": "test result: ok. 1 passed; 0 failed; 0 ignored;\n",
                "test.log": "test result: ok. 1 passed; 0 failed; 0 ignored;\n",
            }
            for name, value in contents.items():
                (root / name).write_text(value)
            inspect(manifest, root, "42")
            for name, value in [
                ("artifact.json", json.dumps(artifact | {"files": ["test.log"]})),
                ("capture.json", '{"failures":1,"reader_ok":true}'),
                ("capture.json", '{"failures":0,"reader_ok":false}'),
                ("identity.json", '{"run":"41","platform":"linux"}'),
                ("clock.log", "test result: ok. 0 passed; 0 failed;\n"),
                ("test.log", "test result: ok. 1 passed; 0 failed; 1 ignored;\n"),
                ("test.log", contents["test.log"] * 2),
            ]:
                with self.subTest(name=name, value=value):
                    (root / name).write_text(value)
                    with self.assertRaises(ValueError):
                        inspect(manifest, root, "42")
                    (root / name).write_text(contents[name])

    def refusal(self, patch=None, *, copies=1, empty=False):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "trace.ndjson"
            path.write_text("" if empty else "{}\n")
            expected = dict(model="example", profile="sample", test="callback", platform="linux", build="spec-trace", producers=["p"])
            actual = expected | dict(run="42", source_status="success", failures=0, files=[str(path)])
            if patch:
                actual.update(patch)
            with self.assertRaises(ValueError):
                validate([expected], [actual] * copies, "42")

    def test_artifact_missing(self):
        self.refusal(copies=0)

    def test_artifact_empty(self):
        self.refusal(empty=True)

    def test_artifact_duplicate(self):
        self.refusal(copies=2)

    def test_artifact_wrong_platform(self):
        self.refusal(dict(platform="macos"))

    def test_artifact_wrong_run(self):
        self.refusal(dict(run="43"))

    def test_fork_dependency_skipped(self):
        self.refusal(dict(source_status="skipped"))

    def test_artifact_wrong_test_build_producer_and_failure(self):
        for patch in (dict(test="wrong"), dict(build="ordinary"), dict(producers=[]),
                      dict(files=[]), dict(failures=1)):
            with self.subTest(patch=patch):
                self.refusal(patch)
