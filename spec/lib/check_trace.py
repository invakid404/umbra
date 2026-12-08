"""Generic model plug-in runner; each model supplies schema and preparation."""
import argparse
import importlib.util
import json
from pathlib import Path
import shutil
import signal
import tempfile

from ordering import prepare, validate_clock
from trace_input import load
from tlc import run
from verdict import interpret


def plugin(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def check(model, profile, traces, clock, identity, output, tla, community, java, javac):
    manifest = json.loads((model / "manifest.json").read_text())
    settings = manifest["profiles"][profile] | {"model": manifest["model"],
                                               "actions": manifest["actions"]}
    validate_clock(clock, identity["run"], identity["platform"])
    events, problems = load(traces, settings, identity["run"])
    schema = plugin(model / "schema.py", "trace_model_schema")
    domains = schema.validate(events, settings)
    events = prepare(events)
    with tempfile.TemporaryDirectory(prefix="trace-model-") as directory:
        work = Path(directory)
        for source in model.glob("*.tla"):
            shutil.copyfile(source, work / source.name)
        shutil.copyfile(Path(__file__).with_name("TraceValidation.tla"),
                        work / "TraceValidation.tla")
        trace = work / "events.ndjson"
        trace.write_text("".join(json.dumps(e) + "\n" for e in events))
        mapping = plugin(model / "prepare.py", "trace_model_prepare")
        config = mapping.prepare(work, trace, domains, settings)
        result = run(work / "Trace.tla", config, trace, output, tla, community, java, javac)
        verdict = interpret(events, result, (output / "tlc.log").read_text())
    verdict.update(result)
    verdict["completeness_errors"] = problems
    if problems:
        verdict["accepted"] = False
        verdict["no_verdict"] = not verdict["rejected"]
    (output / "verdict.json").write_text(json.dumps(verdict, indent=2) + "\n")
    return verdict


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("model", "clock", "identity", "output", "tla", "community"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--profile", required=True)
    parser.add_argument("--java", default="java")
    parser.add_argument("--javac", default="javac")
    parser.add_argument("traces", nargs="+", type=Path)
    args = parser.parse_args()
    result = check(args.model, args.profile, args.traces,
                   json.loads(args.clock.read_text()), json.loads(args.identity.read_text()),
                   args.output, args.tla, args.community, args.java, args.javac)
    print(json.dumps(result, indent=2))
    return 0 if result["accepted"] else 1


if __name__ == "__main__":
    def interrupted(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    raise SystemExit(main())
