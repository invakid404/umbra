"""Exercise termination against a real child and real mktemp state directory."""
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import shutil
import subprocess
import sys
import tempfile
import time
import unittest


class Cancellation(unittest.TestCase):
    def test_sigterm_reaps_child_and_removes_metadir(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / "runner.py"
            script.write_text('''
import os, sys
from pathlib import Path
from types import SimpleNamespace
import tlc
root = Path(sys.argv[1])
tlc.verify = lambda *args: None
tlc.compile_adapter = lambda *args: "unused"
tlc.shutil.disk_usage = lambda path: SimpleNamespace(free=10 * tlc.GIB)
tlc.run(root / "Trace.tla", root / "Trace.cfg", root / "trace",
        root / "output", "unused", "unused", root / "fake-java")
''')
            child = root / "fake-java"
            child.write_text(
                "#!" + sys.executable + "\n"
                "import json, os, pathlib, signal, sys\n"
                "state = pathlib.Path(sys.argv[sys.argv.index('-metadir') + 1])\n"
                "(state / 'actual-state').write_text('state')\n"
                f"pathlib.Path({str(root / 'ready')!r}).write_text("
                "json.dumps({'pid': os.getpid(), 'state': str(state)}))\n"
                "signal.pause()\n")
            child.chmod(0o755)
            for name in ("Trace.tla", "Trace.cfg", "trace"):
                (root / name).write_text("{}\n")
            env = os.environ | {"PYTHONPATH": str(Path(__file__).parent.resolve())}
            with (root / "log").open("w") as log:
                parent = subprocess.Popen([sys.executable, str(script), str(root)],
                                          env=env, stdout=log, stderr=subprocess.STDOUT)
                ready = None
                try:
                    deadline = time.monotonic() + 10
                    while not (root / "ready").exists():
                        if parent.poll() is not None or time.monotonic() > deadline:
                            self.fail((root / "log").read_text())
                        time.sleep(0.01)
                    ready = json.loads((root / "ready").read_text())
                    parent.send_signal(signal.SIGTERM)
                    self.assertEqual(parent.wait(timeout=5), 128 + signal.SIGTERM)
                    self.assertFalse(Path(ready["state"]).exists())
                    with self.assertRaises(ProcessLookupError):
                        os.kill(ready["pid"], 0)
                finally:
                    if parent.poll() is None:
                        parent.kill()
                        parent.wait()
                    if ready is not None:
                        try:
                            os.kill(ready["pid"], signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        shutil.rmtree(ready["state"], ignore_errors=True)

    def test_sigterm_ends_each_model_checker_with_its_tlc(self):
        for model in ("park-signals", "routed-request"):
            with self.subTest(model=model), tempfile.TemporaryDirectory() as directory:
                self.model_checker(model, Path(directory).resolve())

    def model_checker(self, model, root):
        """The checker as CI starts it, with a stand-in for Java that waits."""
        spec = root / "repository/spec"
        for name in ("park-signals", "routed-request"):
            shutil.copytree(Path(__file__).parents[1] / name, spec / name)
        os.symlink(Path(__file__).resolve().parents[2] / "crates", root / "repository/crates")
        java = root / "fake-java"
        java.write_text(
            "#!" + sys.executable + "\n"
            "import os, pathlib, signal\n"
            f"ready = pathlib.Path({str(root / 'ready')!r})\n"
            "ready.with_suffix('.new').write_text(str(os.getpid()))\n"
            "ready.with_suffix('.new').rename(ready)\n"
            "signal.pause()\n")
        java.chmod(0o755)
        script = spec / model / "check.py"
        jar = root / "tools.jar"
        jar.write_text("stand-in")
        shared = spec / "routed-request/check.py"
        text = shared.read_text()
        pinned = re.search(r'^HASH = .*$', text, re.M)
        digest = hashlib.sha256(jar.read_bytes()).hexdigest()
        # Neither the pinned jar nor the free space of this machine is under test.
        self.assertEqual(text.count("6 * GIB"), 1)
        text = text.replace(pinned[0], f'HASH = "{digest}"').replace("6 * GIB", "0")
        shared.write_text(text)
        states = root / "states"
        states.mkdir()
        env = os.environ | {"JAVA": str(java), "TLA_JAR": str(jar),
                            "TLC_RESULTS": str(root / "results"), "TLC_STATE_ROOT": str(states)}
        child = None
        with (root / "log").open("w") as log:
            parent = subprocess.Popen([sys.executable, str(script)], env=env,
                                      stdout=log, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 10
                while not (root / "ready").exists():
                    if parent.poll() is not None or time.monotonic() > deadline:
                        self.fail((root / "log").read_text())
                    time.sleep(0.01)
                child = int((root / "ready").read_text())
                parent.send_signal(signal.SIGTERM)
                self.assertNotEqual(parent.wait(timeout=10), 0)
                with self.assertRaises(ProcessLookupError):
                    os.kill(child, 0)
                self.assertEqual(list(states.iterdir()), [])
            finally:
                if parent.poll() is None:
                    parent.kill()
                    parent.wait()
                if child is not None:
                    try:
                        os.kill(child, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
