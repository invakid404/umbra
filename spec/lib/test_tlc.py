import contextlib
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import tlc


class Limits(unittest.TestCase):
    def exercise(self, *, sizes=None, free=None, seconds=None, states=3, mutate=False):
        sizes = sizes or [0, 0]
        free = free or [10 * tlc.GIB] * 5
        seconds = seconds or [0, 0.1, 0.2]
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            trace = root / "events.ndjson"
            trace.write_text("{}\n")
            model = root / "Trace.tla"
            config = root / "Trace.cfg"
            model.write_text("")
            config.write_text("")
            metadata = []

            class Child:
                returncode = 0

                def __init__(self, command, **kwargs):
                    metadata.append(Path(command[command.index("-metadir") + 1]))
                    assert command[1] == "-Xmx2g"
                    assert command[command.index("-checkpoint") + 1] == "0"
                    kwargs["stdout"].write(f"{states} distinct states found\n")
                    kwargs["stdout"].flush()
                    if mutate:
                        trace.write_text("changed\n")

                def poll(self):
                    return self.returncode

            with contextlib.ExitStack() as stack:
                stack.enter_context(patch.object(tlc, "verify"))
                stack.enter_context(patch.object(tlc, "compile_adapter", return_value="classpath"))
                stack.enter_context(patch.object(tlc.subprocess, "Popen", Child))
                stack.enter_context(patch.object(tlc.shutil, "disk_usage",
                                                side_effect=[SimpleNamespace(free=n) for n in free]))
                stack.enter_context(patch.object(tlc, "directory_bytes", side_effect=sizes))
                stack.enter_context(patch.object(tlc.time, "monotonic", side_effect=seconds))
                # Preserve real mktemp/df/du while Popen above is patched.
                real_output = self.real_output
                stack.enter_context(patch.object(tlc.subprocess, "check_output",
                                                side_effect=real_output))
                result = tlc.run(model, config, trace, root / "result", "tla", "community")
            self.assertTrue(metadata)
            self.assertFalse(metadata[0].exists())
            self.assertTrue(result["state_directory_removed"])
            return result

    def setUp(self):
        # check_output internally uses Popen; execute standard tools with run
        # through a saved implementation so the fake TLC child cannot affect them.
        import subprocess
        original_popen = subprocess.Popen

        def output(command, **kwargs):
            with original_popen(command, stdout=subprocess.PIPE) as child:
                data = child.communicate()[0]
                if child.returncode:
                    raise RuntimeError(command)
                return data.decode()
        self.real_output = output

    def test_normal_run_cleans_state(self):
        self.assertIsNone(self.exercise()["resource_failure"])

    def test_state_limit_during_run(self):
        self.assertIn("state", self.exercise(sizes=[tlc.GIB + 1] * 2)["resource_failure"])

    def test_final_size_is_checked(self):
        self.assertIn("final", self.exercise(sizes=[0, tlc.GIB + 1])["resource_failure"])

    def test_disk_floor(self):
        self.assertIn("space", self.exercise(free=[10 * tlc.GIB, 4 * tlc.GIB,
                                                 4 * tlc.GIB, 4 * tlc.GIB,
                                                 4 * tlc.GIB])["resource_failure"])

    def test_state_count_limit(self):
        self.assertIn("million", self.exercise(states=1_000_000)["resource_failure"])

    def test_time_limit(self):
        self.assertIn("120", self.exercise(seconds=[0, 121, 122])["resource_failure"])

    def test_input_change_refused(self):
        self.assertIn("changed", self.exercise(mutate=True)["resource_failure"])

    def test_preflight_six_gib(self):
        with self.assertRaisesRegex(RuntimeError, "6 GiB"):
            self.exercise(free=[5 * tlc.GIB])
