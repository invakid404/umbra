"""Bounded TLC runner. Missing configurations are an error, never a pass."""
import hashlib
import contextlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent
MODEL = "RoutedRequest.tla"
GIB = 1024**3
STATE_LIMIT = min(GIB, int(os.environ.get("TLC_STATE_LIMIT_BYTES", GIB)))
if STATE_LIMIT < 0:
    raise ValueError("TLC_STATE_LIMIT_BYTES must be nonnegative")
JAVA = os.environ.get("JAVA", "java")
JAR = Path(os.environ.get("TLA_JAR", "tla2tools.jar"))
RESULTS = Path(os.environ.get("TLC_RESULTS", "results")).resolve()
HASH = "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"


def directory_bytes(path):
    total = 0
    for parent, _, names in os.walk(path):
        for name in names:
            try:
                total += (Path(parent) / name).stat().st_blocks * 512
            except FileNotFoundError:
                pass
    return total


@contextlib.contextmanager
def state_directory():
    root = os.environ["TLC_STATE_ROOT"]
    directory = subprocess.check_output(
        ["mktemp", "-d", str(Path(root) / "configuration-XXXXXX")], text=True
    ).strip()
    try:
        yield directory
    finally:
        shutil.rmtree(directory)


def run(config, expected_exit, required):
    df = subprocess.check_output(["df", "-k", "/"], text=True)
    (RESULTS / f"df-{config}.txt").write_text(df)
    if shutil.disk_usage("/").free < 6 * GIB:
        raise RuntimeError("S9: less than 6 GiB free before configuration")
    if not (ROOT / f"{config}.cfg").is_file():
        raise RuntimeError(f"missing configuration: {config}")
    output = RESULTS / f"model-{config}.log"
    started = time.monotonic()
    peak = 0
    stop = None
    # TemporaryDirectory removes the state directory on every normal/error exit.
    # SIGINT is handled by Python's exception unwinding and finally below.
    with state_directory() as state:
        command = [
            JAVA, "-Xmx2g", "-cp", str(JAR), "tlc2.TLC",
            "-workers", "1", "-checkpoint", "0", "-metadir", state,
            "-config", f"{config}.cfg", MODEL,
        ]
        with output.open("w") as log:
            child = subprocess.Popen(command, cwd=ROOT, stdout=log,
                                     stderr=subprocess.STDOUT)
            try:
                while True:
                    peak = max(peak, directory_bytes(state))
                    text = output.read_text(errors="replace")
                    counts = re.findall(r"([\d,]+) distinct states", text)
                    states = max((int(n.replace(",", "")) for n in counts),
                                 default=0)
                    elapsed = time.monotonic() - started
                    if peak > STATE_LIMIT:
                        stop = "state directory exceeds limit during sampling"
                    elif shutil.disk_usage("/").free < 5 * GIB:
                        stop = "free space below 5 GiB"
                    elif elapsed >= 120:
                        stop = "configuration exceeds 2 minutes"
                    elif states >= 1_000_000:
                        stop = "configuration reaches 1 million distinct states"
                    if stop or child.poll() is not None:
                        break
                    time.sleep(0.1)
            finally:
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait()
                peak = max(peak, directory_bytes(state))
        text = output.read_text(errors="replace")
        counts = re.findall(r"([\d,]+) distinct states", text)
        states = max((int(n.replace(",", "")) for n in counts), default=0)
        elapsed = time.monotonic() - started
        final_disk = int(subprocess.check_output(
            ["du", "-sk", state], text=True
        ).split()[0]) * 1024
        peak = max(peak, final_disk)
        if peak > STATE_LIMIT:
            stop = stop or "state directory exceeds limit at final measurement"
        valid = (stop is None and child.returncode == expected_exit
                 and required in text and states > 0
                 and states < 1_000_000 and elapsed < 120)
        result = dict(config=config, expected_exit=expected_exit,
                      actual_exit=child.returncode, required_output=required,
                      distinct_states=states, seconds=elapsed,
                      sampled_peak_state_bytes=peak,
                      final_state_directory_bytes=final_disk,
                      resource_failure=stop, matched=valid)
    result["state_directory_removed"] = not Path(state).exists()
    return result


def part(rows, name):
    """Those rows that part i of n runs: `name` is "i/n". Each row is in one part."""
    match = re.fullmatch(r"([1-9]\d*)/([1-9]\d*)", name)
    if not match or int(match[1]) > int(match[2]):
        raise ValueError(f"TLC_PART is no part: {name}")
    return rows[int(match[1]) - 1::int(match[2])]


def main():
    if hashlib.sha256(JAR.read_bytes()).hexdigest() != HASH:
        raise RuntimeError("tla2tools checksum mismatch")
    manifest = ROOT / "expectations.tsv"
    if not manifest.is_file():
        raise RuntimeError("model configurations and expectations not yet supplied")
    rows = [line.split("\t") for line in manifest.read_text().splitlines()
            if line and not line.startswith("#")]
    if not rows:
        raise RuntimeError("no configurations")
    if any(int(code) not in (0, 12, 13) for _, code, _ in rows):
        raise RuntimeError("only success, safety violation or liveness violation allowed")
    names = [name for name, _, _ in rows]
    files = {path.stem for path in ROOT.glob("*.cfg") if path.is_file()}
    missing_rows = files - set(names)
    missing_files = set(names) - files
    duplicates = {name for name in names if names.count(name) > 1}
    problems = []
    for label, values in (("configurations without manifest rows", missing_rows),
                          ("manifest rows without configurations", missing_files),
                          ("duplicate manifest rows", duplicates)):
        if values:
            problems.append(label + ": " + ", ".join(
                name + ".cfg" for name in sorted(values)))
    if problems:
        raise RuntimeError("; ".join(problems))
    rows = part(rows, os.environ.get("TLC_PART", "1/1"))
    if not rows:
        raise RuntimeError("no configurations in this part")
    RESULTS.mkdir(parents=True, exist_ok=True)
    results = [run(name, int(code), required) for name, code, required in rows]
    target = RESULTS / "model-results.json"
    target.write_text(json.dumps(results, indent=2) + "\n")
    for result in results:
        print(json.dumps(result))
    return 0 if all(r["matched"] and r["state_directory_removed"]
                    for r in results) else 1


def start(first=lambda: None):
    """Run `first`, then every configuration. SIGTERM ends the TLC process too."""
    def interrupted(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    try:
        first()
        sys.exit(main())
    except (RuntimeError, OSError, ValueError) as error:
        print(f"model check failed: {error}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    start()
