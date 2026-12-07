"""Exercise termination against a real child and real mktemp state directory."""
import json
import os
from pathlib import Path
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
