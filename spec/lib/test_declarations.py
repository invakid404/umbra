import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

from inventory import inspect


class DeclarationHandoff(unittest.TestCase):
    def test_producer_commands_and_metadata_follow_declarations(self):
        from ci import produce
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            model = root / "models" / "new-model"
            model.mkdir(parents=True)
            rows = [dict(model="new-model", profile="p", package="new-crate",
                         target=["--test", "integration"], test=name,
                         features=["spec-trace", "probe"], platforms=["linux"],
                         producers=["custom"]) for name in ("first", "second")]
            (model / "traced-tests.json").write_text(json.dumps(rows))
            commands = []

            def execute(command, *, env, stdout, stderr):
                commands.append(command)
                output = Path(env["UMBRA_SPEC_TRACE_OUTPUT"])
                stdout.write("test result: ok. 1 passed; 0 failed; 0 ignored;\n")
                for name in ("events.ndjson", "clock.json"):
                    (output / name).write_text("{}\n")
                (output / "capture.json").write_text('{"failures":0,"reader_ok":true}')
                return SimpleNamespace(returncode=0)

            with patch("ci.subprocess.run", side_effect=execute):
                self.assertEqual(produce(root / "models", root / "output", "linux", "run"), 0)
            for command, name in zip(commands[1::2], ("first", "second")):
                self.assertIn(name, command)
                self.assertIn("new-crate", command)
                self.assertIn("spec-trace,probe", command)
                self.assertIn("integration", command)
                self.assertIn("--exact", command)
            self.assertEqual(len(inspect(root / "models", root / "output", "run")), 2)
            from declarations import plan
            selected = plan(root / "models")[1]
            commands.clear()
            with patch("ci.subprocess.run", side_effect=execute):
                self.assertEqual(produce(root / "models", root / "selected", "linux",
                                         "run", selected["artifact"]), 0)
            self.assertEqual(len(commands), 2)
            self.assertIn("second", commands[1])
            with self.assertRaisesRegex(ValueError, "no declared trace"):
                produce(root / "models", root / "absent", "linux", "run", "unknown")

    def test_second_model_two_tests_plan_and_inventory(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            models = root / "models"
            for model, tests in (("first", ["one"]), ("second", ["two", "three"])):
                folder = models / model
                folder.mkdir(parents=True)
                rows = [dict(model=model, profile="sample", package="sample",
                             target=["--lib"], test=test, features=["spec-trace"],
                             platforms=["linux"], producers=["p"]) for test in tests]
                (folder / "traced-tests.json").write_text(json.dumps(rows))
            planned = json.loads(subprocess.check_output(
                [sys.executable, str(Path(__file__).with_name("ci.py")), "plan",
                 "--root", str(models)], text=True))
            self.assertEqual(len(planned), 3)
            self.assertEqual(len({row["artifact"] for row in planned}), 3)
            matrix = json.loads(subprocess.check_output(
                [sys.executable, str(Path(__file__).with_name("ci.py")), "matrix",
                 "--root", str(models)], text=True))
            self.assertEqual(matrix["include"], planned)
            self.assertEqual({row["runner"] for row in planned}, {"ubuntu-latest"})
            artifacts = root / "artifacts"
            for row in planned:
                folder = artifacts / row["artifact"]
                folder.mkdir(parents=True)
                for name in row["files"]:
                    (folder / name).write_text("{}\n")
                for name in ("clock.log", "test.log"):
                    (folder / name).write_text(
                        "test result: ok. 1 passed; 0 failed; 0 ignored;\n")
                (folder / "identity.json").write_text('{"run":"r","platform":"linux"}')
                (folder / "capture.json").write_text('{"failures":0,"reader_ok":true}')
                (folder / "artifact.json").write_text(json.dumps(
                    row | dict(run="r", source_status="success", failures=0)))
            self.assertEqual(len(inspect(models, artifacts, "r")), 3)
            selected = artifacts / planned[-1]["artifact"] / "artifact.json"
            data = selected.read_text()
            selected.unlink()
            with self.assertRaisesRegex(ValueError, "not produced"):
                inspect(models, artifacts, "r")
            selected.write_text(data)
            duplicate = artifacts / "duplicate"
            import shutil
            shutil.copytree(selected.parent, duplicate)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                inspect(models, artifacts, "r")

    def test_duplicate_declaration_key(self):
        from declarations import plan
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            folder = root / "sample"
            folder.mkdir()
            row = dict(model="sample", profile="p", test="t", features=["spec-trace"],
                       platforms=["linux"], package="pkg", target=["--lib"], producers=["p"])
            (folder / "traced-tests.json").write_text(json.dumps([row, copy.deepcopy(row)]))
            with self.assertRaisesRegex(ValueError, "duplicate"):
                plan(root)
