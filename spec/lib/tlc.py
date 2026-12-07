"""One bounded TLC invocation. Resource failures never imply a verdict."""
import json
import contextlib
import functools
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile
import time

from tools import compile_adapter, sha256, verify

GIB = 1024 ** 3


@contextlib.contextmanager
def cancellation():
    """Unwind resource owners on termination, including unittest entry points."""
    previous = signal.getsignal(signal.SIGTERM)

    def terminate(signum, frame):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, terminate)
    try:
        yield
    finally:
        signal.signal(signal.SIGTERM, previous)


def cancellable(function):
    @functools.wraps(function)
    def wrapped(*args, **kwargs):
        with cancellation():
            return function(*args, **kwargs)
    return wrapped


def directory_bytes(path):
    total = 0
    for parent, _, names in os.walk(path):
        for name in names:
            try:
                total += (Path(parent) / name).stat().st_blocks * 512
            except FileNotFoundError:
                pass
    return total


def state_count(text):
    return max((int(n.replace(",", "")) for n in
                re.findall(r"([\d,]+) distinct states", text)), default=0)


@cancellable
def run(module, config, trace, output, tla, community, java="java", javac="javac"):
    module, config, trace = (Path(p).resolve() for p in (module, config, trace))
    output = Path(output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    (output / "df.txt").write_text(subprocess.check_output(
        ["df", "-k", str(output)], text=True))
    if shutil.disk_usage(output).free < 6 * GIB:
        raise RuntimeError("less than 6 GiB free before TLC")
    verify(tla, community)
    before = sha256(trace)
    with tempfile.TemporaryDirectory(prefix="trace-adapter-") as adapter:
        classpath = compile_adapter(tla, community, adapter, javac)
        verify(tla, community)
        # mktemp gives each invocation a fresh metadir outside the source tree.
        blocked = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
        state = None
        log_path = output / "tlc.log"
        peak, failure, child = 0, None, None
        started = time.monotonic()
        command = [str(java), "-Xmx2g", "-cp", classpath, "tlc2.TLC",
                   "-workers", "1", "-checkpoint", "0", "-metadir", str(state),
                   "-config", str(config), str(module)]
        try:
            state = Path(subprocess.check_output(["mktemp", "-d"], text=True).strip())
            command[command.index("-metadir") + 1] = str(state)
            signal.pthread_sigmask(signal.SIG_SETMASK, blocked)
            (output / "command.json").write_text(json.dumps(command) + "\n")
            with log_path.open("w") as log:
                try:
                    blocked = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
                    child = subprocess.Popen(command, cwd=module.parent, stdout=log,
                                             stderr=subprocess.STDOUT,
                                             preexec_fn=lambda: signal.pthread_sigmask(
                                                 signal.SIG_SETMASK, blocked))
                    signal.pthread_sigmask(signal.SIG_SETMASK, blocked)
                    while True:
                        peak = max(peak, directory_bytes(state))
                        elapsed = time.monotonic() - started
                        count = state_count(log_path.read_text(errors="replace"))
                        if peak > GIB:
                            failure = "state exceeds 1 GiB"
                        elif min(shutil.disk_usage(state).free,
                                 shutil.disk_usage(output).free) < 5 * GIB:
                            failure = "free space below 5 GiB"
                        elif elapsed >= 120:
                            failure = "TLC exceeds 120 seconds"
                        elif count >= 1_000_000:
                            failure = "TLC reaches 1 million states"
                        if failure or child.poll() is not None:
                            break
                        time.sleep(0.1)
                finally:
                    signal.pthread_sigmask(signal.SIG_SETMASK, blocked)
                    if child is not None and child.poll() is None:
                        child.terminate()
                        try:
                            child.wait(timeout=2)
                        except subprocess.TimeoutExpired:
                            child.kill()
                            child.wait()
            peak = max(peak, directory_bytes(state), int(subprocess.check_output(
                ["du", "-sk", str(state)], text=True).split()[0]) * 1024)
            elapsed = time.monotonic() - started
            text = log_path.read_text(errors="replace")
            count = state_count(text)
            if peak > GIB or count >= 1_000_000 or elapsed >= 120:
                failure = failure or "resource limit at final measurement"
            if min(shutil.disk_usage(state).free, shutil.disk_usage(output).free) < 5 * GIB:
                failure = failure or "free space below 5 GiB at final measurement"
            if sha256(trace) != before:
                failure = failure or "trace changed during TLC"
            result = dict(exit=child.returncode, states=count, seconds=elapsed,
                          peak_state_bytes=peak, resource_failure=failure,
                          trace_sha256=before)
        finally:
            signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
            if state is not None:
                shutil.rmtree(state)
            signal.pthread_sigmask(signal.SIG_SETMASK, blocked)
        result["state_directory_removed"] = not state.exists()
        (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        return result
