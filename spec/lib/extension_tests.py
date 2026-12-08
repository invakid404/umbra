"""Exercise the generic plug-in boundary with a disposable one-event model."""
import json
import os
from pathlib import Path
import tempfile
import unittest
from check_trace import check


class Extension(unittest.TestCase):
    def test_second_model_without_runner_edits(self):
        self.probe(terminal=True)

    def test_missing_terminal_refused(self):
        self.probe(terminal=None)

    def test_false_terminal_rejected(self):
        self.probe(terminal=False)

    def probe(self, terminal):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "manifest.json").write_text(json.dumps({
                "model": "probe", "actions": ["Observed"], "profiles": {"probe": {
                    "producers": {"p": {"role": "Harness"}}}}}))
            (root / "schema.py").write_text(
                'def validate(events, settings):\n'
                '    assert len(events) == 1 and events[0]["fields"] == {}\n'
                '    return {}\n')
            (root / "prepare.py").write_text(r'''import json
def prepare(work, trace, domains, settings):
    path = work / "Trace.cfg"
    path.write_text("INIT Init\nNEXT Next\nCHECK_DEADLOCK FALSE\n"
                    "INVARIANT NoFullTrace\nCONSTANT TraceFile=" + json.dumps(str(trace)) + "\n")
    return path
''')
            (root / "Trace.tla").write_text(r'''---- MODULE Trace ----
EXTENDS TraceValidation, TLC
VARIABLE prepared
Init == OrderInit /\ prepared = FALSE
Next == \/ /\ ~prepared /\ prepared' = TRUE
           /\ UNCHANGED <<consumedCount, pending>>
        \/ /\ prepared
           /\ \E i \in pending:
                /\ OEvents[i].action = "Observed"
                /\ Consume(i)
                /\ UNCHANGED prepared
                /\ PrintT(<<"frontier-summary", consumedCount', pending'>>)
NoFullTrace == ~AllConsumed
====
''')
            if terminal is not None:
                path = root / "Trace.tla"
                path.write_text(path.read_text().replace(
                    "NoFullTrace == ~AllConsumed",
                    "Terminal == " + ("prepared" if terminal else "FALSE") +
                    "\nNoFullTrace == ~TerminalWitness(Terminal)"))
            common = dict(pid=1, producer="p", role="Harness", run="probe", thread=1,
                          context={}, fields={})
            rows = [common | dict(model=model, action=action, seq=i, monotonic_ns=i,
                                  fields=fields) for i, (model, action, fields) in enumerate([
                ("trace", "Start", {}), ("probe", "Observed", {}),
                ("trace", "End", {"count": 2, "failures": 0})], 1)]
            trace = root / "input.ndjson"
            trace.write_text("".join(json.dumps(row) + "\n" for row in rows))
            clock = dict(run="probe", platform="synthetic", samples=[[1, 2, 3]] * 64,
                         bound_ns=2)
            output = Path(os.environ["TRACE_TEST_RESULTS"]) / self._testMethodName
            result = check(root, "probe", [trace], clock,
                           {"run": "probe", "platform": "synthetic"}, output,
                           os.environ["TLA_JAR"], os.environ["COMMUNITY_JAR"],
                           os.environ.get("JAVA", "java"), os.environ.get("JAVAC", "javac"))
            self.assertEqual(result["accepted"], terminal is True, result)
            self.assertEqual(result["consumed"], 1)


if __name__ == "__main__":
    unittest.main()
